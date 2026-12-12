//! Reading Omarchy's theme: `colors.toml`, the shell's text size and
//! Hyprland's rounding. Pure parsing, no GPUI, so it's easy to test.

use std::{collections::HashMap, path::Path};

/// An sRGB color, `0xRRGGBB`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb(pub u32);

impl Rgb {
    fn channels(self) -> [f32; 3] {
        [
            (self.0 >> 16 & 0xff) as f32,
            (self.0 >> 8 & 0xff) as f32,
            (self.0 & 0xff) as f32,
        ]
    }

    /// `self` moved `t` of the way towards `other`.
    pub fn mix(self, other: Rgb, t: f32) -> Rgb {
        let (a, b) = (self.channels(), other.channels());
        let c = |i: usize| ((a[i] + (b[i] - a[i]) * t).round().clamp(0.0, 255.0)) as u32;
        Rgb(c(0) << 16 | c(1) << 8 | c(2))
    }

    /// WCAG relative luminance.
    pub fn luminance(self) -> f32 {
        let lin = |v: f32| {
            let v = v / 255.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        let [r, g, b] = self.channels();
        0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
    }

    /// Black or white, whichever reads on this color.
    pub fn readable_on(self) -> Rgb {
        if self.luminance() > 0.179 {
            Rgb(0x000000)
        } else {
            Rgb(0xffffff)
        }
    }

    fn parse(text: &str) -> Option<Rgb> {
        let hex = text
            .strip_prefix('#')
            .or_else(|| text.strip_prefix("0x"))
            .unwrap_or(text);
        if !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let v = u32::from_str_radix(hex, 16).ok()?;
        match hex.len() {
            3 => {
                let (r, g, b) = (v >> 8 & 0xf, v >> 4 & 0xf, v & 0xf);
                Some(Rgb((r * 0x11) << 16 | (g * 0x11) << 8 | (b * 0x11)))
            }
            6 => Some(Rgb(v)),
            8 => Some(Rgb(v >> 8)), // #rrggbbaa: drop alpha
            _ => None,
        }
    }
}

/// `key = value` pairs from a TOML-ish file, taking values quoted, bare, or
/// followed by a `# comment`. Tables are flattened with dotted keys
/// (`[font] base-size` becomes `font.base-size`).
pub fn read_pairs(text: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut table = String::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.split(']').next()) {
            table = name.trim().to_string();
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim().trim_matches(|c| c == '"' || c == '\'');
        let value = value.trim();
        let value = match value.chars().next() {
            Some(q @ ('"' | '\'')) => match value[1..].find(q) {
                Some(end) => &value[1..1 + end],
                None => continue,
            },
            // Bare: the first word. A `#` starts a comment only after
            // whitespace, so a bare `#7aa2f7` is the value.
            _ => value.split_whitespace().next().unwrap_or(""),
        };
        let key = if table.is_empty() {
            key.to_string()
        } else {
            format!("{table}.{key}")
        };
        out.insert(key, value.to_string());
    }
    out
}

#[derive(Clone, Debug, PartialEq)]
pub struct Palette {
    pub light: bool,
    /// Whether this came from an Omarchy theme rather than the fallback.
    pub from_omarchy: bool,
    pub accent: Rgb,
    pub accent_foreground: Rgb,
    pub selection: Rgb,
    pub muted: Rgb,
    pub background: Rgb,
    pub dark_background: Rgb,
    pub darker_background: Rgb,
    pub lighter_background: Rgb,
    pub foreground: Rgb,
    pub dark_foreground: Rgb,
    pub light_foreground: Rgb,
    pub bright_foreground: Rgb,
    pub red: Rgb,
    pub yellow: Rgb,
    pub orange: Rgb,
    pub green: Rgb,
    pub blue: Rgb,
    pub cyan: Rgb,
    pub magenta: Rgb,
}

/// Older and hand-made themes name some colors differently; each key takes
/// the first alias the theme has (the order Omarchy's resolver uses).
const ALIASES: &[(&str, &[&str])] = &[
    ("background", &["bg", "color0"]),
    ("foreground", &["fg", "color7"]),
    ("red", &["color1"]),
    ("green", &["color2"]),
    ("yellow", &["color3"]),
    ("blue", &["color4"]),
    ("magenta", &["color5", "purple"]),
    ("cyan", &["color6"]),
    ("muted", &["color8", "dark_foreground"]),
    ("selection", &["selection_background", "color8"]),
    ("orange", &["yellow"]),
];

impl Palette {
    /// Without Omarchy: a dark surface and Omarchy's fallback yellow.
    pub fn fallback() -> Self {
        Self::resolve(&HashMap::new(), None, false)
    }

    /// Parses `colors.toml` at `path`. A missing or empty file gives the fallback.
    pub fn load(path: &Path) -> Self {
        let Ok(text) = std::fs::read_to_string(path) else {
            return Self::fallback();
        };
        let light_file = path.parent().is_some_and(|d| d.join("light.mode").exists());
        Self::parse(&text, light_file)
    }

    pub fn parse(text: &str, light_mode_file: bool) -> Self {
        let pairs = read_pairs(text);
        let mut colors: HashMap<&str, Rgb> = HashMap::new();
        for (k, v) in &pairs {
            if let Some(c) = Rgb::parse(v) {
                colors.insert(k.as_str(), c);
            }
        }
        if colors.is_empty() {
            return Self::fallback();
        }
        for (key, aliases) in ALIASES {
            if !colors.contains_key(key)
                && let Some(c) = aliases.iter().find_map(|a| colors.get(a).copied())
            {
                colors.insert(key, c);
            }
        }
        let mode = pairs
            .get("mode")
            .or_else(|| pairs.get("theme_type"))
            .map(|m| m.to_ascii_lowercase());
        let light = match mode.as_deref() {
            Some("light") => Some(true),
            Some("dark") => Some(false),
            _ if light_mode_file => Some(true),
            _ => None,
        };
        let owned: HashMap<String, Rgb> = colors
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        Self::resolve(&owned, light, true)
    }

    fn resolve(colors: &HashMap<String, Rgb>, light: Option<bool>, from_omarchy: bool) -> Self {
        let get = |k: &str| colors.get(k).copied();
        let background = get("background").unwrap_or(Rgb(0x0e0e10));
        let light = light.unwrap_or_else(|| {
            let [r, g, b] = background.channels();
            r + g + b > 382.0
        });
        let foreground =
            get("foreground").unwrap_or(if light { Rgb(0x1f1f24) } else { Rgb(0xe6e6e9) });
        let accent = get("accent").or(get("blue")).unwrap_or(Rgb(0xffd60a));
        let black = Rgb(0);
        let (dark_t, darker_t) = if light { (0.04, 0.08) } else { (0.18, 0.32) };
        Self {
            light,
            from_omarchy,
            accent,
            accent_foreground: accent.readable_on(),
            selection: get("selection").unwrap_or(background.mix(foreground, 0.16)),
            muted: get("muted").unwrap_or(background.mix(foreground, 0.35)),
            background,
            dark_background: get("dark_background").unwrap_or(background.mix(black, dark_t)),
            darker_background: get("darker_background").unwrap_or(background.mix(black, darker_t)),
            lighter_background: get("lighter_background")
                .unwrap_or(background.mix(foreground, 0.07)),
            foreground,
            dark_foreground: get("dark_foreground")
                .unwrap_or(foreground.mix(background, 0.45))
                .mix(foreground, 0.45),
            light_foreground: get("light_foreground").unwrap_or(foreground),
            bright_foreground: get("bright_foreground").unwrap_or(foreground),
            red: get("red").unwrap_or(Rgb(0xf7768e)),
            yellow: get("yellow").unwrap_or(Rgb(0xe0af68)),
            orange: get("orange").unwrap_or(Rgb(0xff9e64)),
            green: get("green").unwrap_or(Rgb(0x9ece6a)),
            blue: get("blue").unwrap_or(Rgb(0x7aa2f7)),
            cyan: get("cyan").unwrap_or(Rgb(0x7dcfff)),
            magenta: get("magenta").unwrap_or(Rgb(0xbb9af7)),
        }
    }
}

pub const DEFAULT_TEXT_SIZE: f32 = 12.0;

/// `[font] base-size` from Omarchy's `shell.toml`, 12 px when absent.
pub fn text_size(shell_toml: Option<&str>) -> f32 {
    shell_toml
        .map(read_pairs)
        .and_then(|p| p.get("font.base-size").and_then(|v| v.parse::<f32>().ok()))
        .filter(|v| (6.0..=48.0).contains(v))
        .unwrap_or(DEFAULT_TEXT_SIZE)
}

/// `hyprctl getoption decoration:rounding -j` output: `{"int": 0, ...}`.
pub fn parse_rounding(json: &str) -> Option<f32> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let n = v.get("int")?.as_i64()?;
    (n >= 0).then_some(n as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKYO: &str = r##"mode = "dark"

accent = "#7aa2f7"
selection = "#292e42"
muted = "#414868"
background = "#1a1b26"
foreground = "#a9b1d6"
red = "#f7768e"
"##;

    #[test]
    fn parses_quoted_values() {
        let p = Palette::parse(TOKYO, false);
        assert!(!p.light);
        assert!(p.from_omarchy);
        assert_eq!(p.accent, Rgb(0x7aa2f7));
        assert_eq!(p.background, Rgb(0x1a1b26));
        assert_eq!(p.red, Rgb(0xf7768e));
        assert_eq!(p.selection, Rgb(0x292e42));
    }

    #[test]
    fn parses_bare_values_and_comments() {
        let text = "mode = light # a comment\naccent = #1e66f5 # blue\nbackground = '#eff1f5'\nforeground=#4c4f69\n# accent = \"#ff0000\"\nred = \"#d20f39\" # trailing\n";
        let p = Palette::parse(text, false);
        assert!(p.light);
        assert_eq!(p.accent, Rgb(0x1e66f5));
        assert_eq!(p.background, Rgb(0xeff1f5));
        assert_eq!(p.foreground, Rgb(0x4c4f69));
        assert_eq!(p.red, Rgb(0xd20f39));
    }

    #[test]
    fn light_mode_from_file_or_background() {
        let text = "background = \"#fafafa\"\nforeground = \"#222222\"\n";
        assert!(
            Palette::parse(text, false).light,
            "bright background means light"
        );
        let dark_bg = "background = \"#101010\"\n";
        assert!(!Palette::parse(dark_bg, false).light);
        assert!(
            Palette::parse(dark_bg, true).light,
            "light.mode wins over the background guess"
        );
        assert!(
            !Palette::parse("mode = \"dark\"\nbackground = \"#fafafa\"\n", true).light,
            "mode key wins"
        );
    }

    #[test]
    fn light_theme_derives_readable_colors() {
        let p = Palette::parse(
            "mode = \"light\"\naccent = \"#ffd60a\"\nbackground = \"#ffffff\"\nforeground = \"#111111\"\n",
            false,
        );
        assert_eq!(p.accent_foreground, Rgb(0x000000), "black on yellow");
        assert!(p.dark_background.luminance() < p.background.luminance());
        assert!(
            p.dark_foreground.luminance() > p.foreground.luminance(),
            "dim text is lighter on light themes"
        );
        let dark = Palette::parse("accent = \"#1e3a8a\"\nbackground = \"#000000\"\n", false);
        assert_eq!(dark.accent_foreground, Rgb(0xffffff));
    }

    #[test]
    fn missing_file_falls_back() {
        let p = Palette::load(Path::new("/definitely/not/here/colors.toml"));
        assert_eq!(p, Palette::fallback());
        assert!(!p.light);
        assert!(!p.from_omarchy);
        assert_eq!(p.accent, Rgb(0xffd60a));
        assert_eq!(Palette::parse("# nothing\n", false), Palette::fallback());
    }

    #[test]
    fn loads_from_disk_with_light_mode_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("colors.toml"), "background = \"#202020\"\n").unwrap();
        assert!(!Palette::load(&dir.path().join("colors.toml")).light);
        std::fs::write(dir.path().join("light.mode"), "").unwrap();
        assert!(Palette::load(&dir.path().join("colors.toml")).light);
    }

    #[test]
    fn aliases_fill_missing_keys() {
        let p = Palette::parse(
            "color0 = \"#000000\"\ncolor7 = \"#cccccc\"\ncolor1 = \"#ff0000\"\n",
            false,
        );
        assert_eq!(p.background, Rgb(0));
        assert_eq!(p.foreground, Rgb(0xcccccc));
        assert_eq!(p.red, Rgb(0xff0000));
    }

    #[test]
    fn short_and_alpha_hex() {
        assert_eq!(Rgb::parse("#fff"), Some(Rgb(0xffffff)));
        assert_eq!(Rgb::parse("#11223344"), Some(Rgb(0x112233)));
        assert_eq!(Rgb::parse("dark"), None);
        assert_eq!(Rgb::parse("#12345"), None);
    }

    #[test]
    fn text_size_from_shell_toml() {
        assert_eq!(text_size(None), 12.0);
        assert_eq!(text_size(Some("[font]\nbase-size = 14\n")), 14.0);
        assert_eq!(
            text_size(Some("[font]\nbase-size = \"13.5\" # big\n")),
            13.5
        );
        assert_eq!(text_size(Some("[other]\nbase-size = 20\n")), 12.0);
        assert_eq!(text_size(Some("[font]\nbase-size = 0\n")), 12.0);
    }

    #[test]
    fn rounding_from_hyprctl() {
        assert_eq!(
            parse_rounding(r#"{"option": "decoration:rounding", "int": 0, "set": true }"#),
            Some(0.0)
        );
        assert_eq!(parse_rounding(r#"{"int": 8}"#), Some(8.0));
        assert_eq!(parse_rounding("garbage"), None);
        assert_eq!(parse_rounding(r#"{"int": -1}"#), None);
    }
}
