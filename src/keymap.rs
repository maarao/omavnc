//! Local keys to X11 keysyms for RFB, and the bookkeeping that makes sure
//! every key sent down is also sent up.
//!
//! GPUI names keys (`"enter"`, `"f5"`, `"a"`) and gives the typed character
//! separately (`key_char`). Modifier keys never arrive as key events on
//! Wayland, only as modifier-state changes, so they are tracked by diffing.

use rfb::{char_keysym, keysym};

/// Keysyms the contract doesn't name.
pub mod extra {
    pub const PRINT: u32 = 0xff61;
    pub const PAUSE: u32 = 0xff13;
    pub const SCROLL_LOCK: u32 = 0xff14;
    pub const NUM_LOCK: u32 = 0xff7f;
    pub const KP_ENTER: u32 = 0xff8d;
    /// F35 is the last function key X11 has.
    pub const MAX_FUNCTION_KEY: u32 = 35;
}

/// The keysym for a non-printable key name, if it is one.
fn named_keysym(key: &str) -> Option<u32> {
    use keysym::*;
    Some(match key {
        "enter" | "return" => RETURN,
        "kp_enter" => extra::KP_ENTER,
        "backspace" => BACKSPACE,
        "tab" => TAB,
        "escape" => ESCAPE,
        "delete" => DELETE,
        "insert" => INSERT,
        "home" => HOME,
        "end" => END,
        "pageup" => PAGE_UP,
        "pagedown" => PAGE_DOWN,
        "left" => LEFT,
        "right" => RIGHT,
        "up" => UP,
        "down" => DOWN,
        "menu" => MENU,
        "space" => 0x20,
        "shift" => SHIFT_L,
        "control" | "ctrl" => CONTROL_L,
        "alt" => ALT_L,
        "super" | "platform" | "cmd" => SUPER_L,
        "capslock" | "caps_lock" => CAPS_LOCK,
        "print" | "printscreen" => extra::PRINT,
        "pause" => extra::PAUSE,
        "scrolllock" | "scroll_lock" => extra::SCROLL_LOCK,
        "numlock" | "num_lock" => extra::NUM_LOCK,
        _ => {
            let n: u32 = key.strip_prefix('f')?.parse().ok()?;
            if !(1..=extra::MAX_FUNCTION_KEY).contains(&n) {
                return None;
            }
            F1 + n - 1
        }
    })
}

/// The keysym to send for a key press. `key` is GPUI's key name, `key_char`
/// the character it would type (absent with Ctrl held or for control keys).
pub fn keysym_for(key: &str, key_char: Option<&str>, shift: bool) -> Option<u32> {
    if let Some(sym) = named_keysym(key) {
        return Some(sym);
    }
    let single = |s: &str| {
        let mut chars = s.chars();
        let c = chars.next()?;
        chars.next().is_none().then_some(c)
    };
    if let Some(c) = key_char.and_then(single).filter(|c| !c.is_control()) {
        return Some(char_keysym(c));
    }
    // Ctrl+letter and friends: GPUI gives the unshifted key name.
    let c = single(key)?;
    if c.is_control() {
        return None;
    }
    let c = if shift {
        c.to_uppercase().next().unwrap_or(c)
    } else {
        c
    };
    Some(char_keysym(c))
}

/// Which modifiers are held. Left and right aren't told apart by GPUI, so
/// they are sent as the left-hand keys.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub shift: bool,
    pub control: bool,
    pub alt: bool,
    pub super_: bool,
}

impl Mods {
    fn list(self) -> [(bool, u32); 4] {
        [
            (self.control, keysym::CONTROL_L),
            (self.shift, keysym::SHIFT_L),
            (self.alt, keysym::ALT_L),
            (self.super_, keysym::SUPER_L),
        ]
    }
}

#[derive(Debug)]
struct Held {
    key: String,
    keysym: u32,
    shift: bool,
}

/// Remembers what was sent down, so ups match downs and everything can be
/// released when the window loses focus.
#[derive(Debug, Default)]
pub struct KeyTracker {
    held: Vec<Held>,
    mods: Mods,
}

impl KeyTracker {
    /// A key went down; returns the keysym to send down. A repeat of a held
    /// key sends its keysym again, which X servers treat as autorepeat.
    pub fn down(&mut self, key: &str, key_char: Option<&str>) -> Option<u32> {
        if let Some(h) = self.held.iter().find(|h| h.key == key) {
            return Some(h.keysym);
        }
        let sym = keysym_for(key, key_char, self.mods.shift)?;
        self.held.push(Held {
            key: key.to_string(),
            keysym: sym,
            shift: self.mods.shift,
        });
        Some(sym)
    }

    /// A key went up; returns the keysym to send up: the one that went down.
    pub fn up(&mut self, key: &str) -> Option<u32> {
        let index = self.held.iter().position(|h| h.key == key).or_else(|| {
            // Its name changed with Shift (`!` went down, `1` comes up):
            // release the latest key pressed under the other Shift state.
            self.held.iter().rposition(|h| h.shift != self.mods.shift)
        })?;
        Some(self.held.remove(index).keysym)
    }

    /// New modifier state; returns `(keysym, down)` events for what changed.
    pub fn set_mods(&mut self, new: Mods) -> Vec<(u32, bool)> {
        let old = self.mods;
        self.mods = new;
        old.list()
            .into_iter()
            .zip(new.list())
            .filter(|((was, _), (is, _))| was != is)
            .map(|(_, (is, sym))| (sym, is))
            .collect()
    }

    /// Everything held, to send up (keys first, then modifiers); forgets it all.
    pub fn release_all(&mut self) -> Vec<u32> {
        let mut out: Vec<u32> = self.held.drain(..).rev().map(|h| h.keysym).collect();
        out.extend(
            self.mods
                .list()
                .into_iter()
                .filter(|(held, _)| *held)
                .map(|(_, sym)| sym),
        );
        self.mods = Mods::default();
        out
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.held.is_empty() && self.mods == Mods::default()
    }
}

/// Ctrl+Alt+Del as `(keysym, down)` events.
pub fn ctrl_alt_del() -> [(u32, bool); 6] {
    use keysym::*;
    [
        (CONTROL_L, true),
        (ALT_L, true),
        (DELETE, true),
        (DELETE, false),
        (ALT_L, false),
        (CONTROL_L, false),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use keysym::*;

    #[test]
    fn printable_characters() {
        assert_eq!(keysym_for("a", Some("a"), false), Some(0x61));
        assert_eq!(keysym_for("a", Some("A"), true), Some(0x41));
        assert_eq!(keysym_for("1", Some("1"), false), Some(0x31));
        assert_eq!(keysym_for("!", Some("!"), true), Some(0x21));
        assert_eq!(keysym_for("space", Some(" "), false), Some(0x20));
        assert_eq!(
            keysym_for("eacute", Some("é"), false),
            Some(0xe9),
            "Latin-1 maps to itself"
        );
        assert_eq!(
            keysym_for("x", Some("€"), false),
            Some(0x0100_20ac),
            "Unicode beyond Latin-1"
        );
    }

    #[test]
    fn control_combinations_use_the_key_name() {
        // Ctrl+C: no key_char.
        assert_eq!(keysym_for("c", None, false), Some(0x63));
        // Ctrl+Shift+C sends uppercase like X11 does.
        assert_eq!(keysym_for("c", None, true), Some(0x43));
        assert_eq!(keysym_for("[", None, false), Some(0x5b));
    }

    #[test]
    fn named_keys() {
        assert_eq!(keysym_for("enter", None, false), Some(RETURN));
        assert_eq!(keysym_for("backspace", None, false), Some(BACKSPACE));
        assert_eq!(keysym_for("tab", None, true), Some(TAB));
        assert_eq!(keysym_for("escape", None, false), Some(ESCAPE));
        assert_eq!(keysym_for("delete", None, false), Some(DELETE));
        assert_eq!(keysym_for("insert", None, false), Some(INSERT));
        assert_eq!(keysym_for("home", None, false), Some(HOME));
        assert_eq!(keysym_for("end", None, false), Some(END));
        assert_eq!(keysym_for("pageup", None, false), Some(PAGE_UP));
        assert_eq!(keysym_for("pagedown", None, false), Some(PAGE_DOWN));
        assert_eq!(keysym_for("left", None, false), Some(LEFT));
        assert_eq!(keysym_for("right", None, false), Some(RIGHT));
        assert_eq!(keysym_for("up", None, false), Some(UP));
        assert_eq!(keysym_for("down", None, false), Some(DOWN));
        assert_eq!(keysym_for("menu", None, false), Some(MENU));
        assert_eq!(keysym_for("print", None, false), Some(extra::PRINT));
    }

    #[test]
    fn function_keys() {
        assert_eq!(keysym_for("f1", None, false), Some(F1));
        assert_eq!(keysym_for("f2", None, false), Some(0xffbf));
        assert_eq!(keysym_for("f12", None, false), Some(0xffc9));
        assert_eq!(keysym_for("f24", None, false), Some(0xffd5));
        assert_eq!(keysym_for("f35", None, false), Some(0xffe0));
        assert_eq!(keysym_for("f36", None, false), None);
        assert_eq!(keysym_for("f0", None, false), None);
        assert_eq!(
            keysym_for("f", Some("f"), false),
            Some(0x66),
            "plain f is a letter"
        );
    }

    #[test]
    fn unknown_keys_are_dropped() {
        assert_eq!(keysym_for("xf86audioraisevolume", None, false), None);
        assert_eq!(keysym_for("", None, false), None);
    }

    #[test]
    fn modifiers_go_down_and_up_on_their_own() {
        let mut t = KeyTracker::default();
        assert_eq!(
            t.set_mods(Mods {
                control: true,
                ..Default::default()
            }),
            vec![(CONTROL_L, true)]
        );
        assert_eq!(
            t.set_mods(Mods {
                control: true,
                shift: true,
                alt: true,
                super_: true
            }),
            vec![(SHIFT_L, true), (ALT_L, true), (SUPER_L, true)]
        );
        assert_eq!(
            t.set_mods(Mods {
                shift: true,
                ..Default::default()
            }),
            vec![(CONTROL_L, false), (ALT_L, false), (SUPER_L, false)]
        );
        assert_eq!(
            t.set_mods(Mods {
                shift: true,
                ..Default::default()
            }),
            vec![],
            "no change, no events"
        );
    }

    #[test]
    fn ups_match_downs() {
        let mut t = KeyTracker::default();
        assert_eq!(t.down("a", Some("a")), Some(0x61));
        assert_eq!(t.down("a", Some("a")), Some(0x61), "repeat");
        assert_eq!(t.up("a"), Some(0x61));
        assert_eq!(t.up("a"), None, "already up");
        assert!(t.is_empty());
    }

    #[test]
    fn up_after_shift_changed_releases_the_shifted_key() {
        let mut t = KeyTracker::default();
        t.set_mods(Mods {
            shift: true,
            ..Default::default()
        });
        assert_eq!(t.down("!", Some("!")), Some(0x21));
        t.set_mods(Mods::default());
        assert_eq!(t.up("1"), Some(0x21), "the key that went down comes up");
        assert!(t.is_empty());
    }

    #[test]
    fn release_all_lets_go_of_everything() {
        let mut t = KeyTracker::default();
        t.set_mods(Mods {
            control: true,
            alt: true,
            ..Default::default()
        });
        t.down("left", None);
        t.down("x", None);
        assert_eq!(t.release_all(), vec![0x78, LEFT, CONTROL_L, ALT_L]);
        assert!(t.is_empty());
        assert_eq!(t.release_all(), Vec::<u32>::new());
    }

    #[test]
    fn ctrl_alt_del_is_balanced() {
        let events = ctrl_alt_del();
        for (sym, _) in events {
            let downs = events.iter().filter(|(s, d)| *s == sym && *d).count();
            let ups = events.iter().filter(|(s, d)| *s == sym && !*d).count();
            assert_eq!(downs, ups);
        }
        assert_eq!(events[2], (DELETE, true));
    }
}
