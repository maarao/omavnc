//! Follows the Omarchy theme live: the palette from `colors.toml`, the text
//! size from the shell's `[font] base-size`, and corners from Hyprland's
//! `decoration:rounding`. Everything is event-driven: inotify (via `notify`)
//! for the files, Hyprland's event socket for the rounding.

use std::{
    io::{BufRead, BufReader},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use gpui::{App, Global, Hsla, Pixels, Rgba, SharedString, px};
use gpui_component::{Theme, ThemeMode};
use notify::Watcher;

use crate::{
    foot::Background,
    palette::{self, Palette, Rgb},
    paths::Paths,
};

/// What the app draws with, beyond what gpui-component's `Theme` covers.
#[derive(Clone)]
pub struct Look {
    pub palette: Palette,
    pub background: Background,
    /// Hyprland's window rounding, in px. 0 means square.
    pub rounding: f32,
    pub text_size: f32,
    pub font: SharedString,
}

impl Global for Look {}

impl Look {
    pub fn get(cx: &App) -> &Look {
        cx.global::<Look>()
    }

    /// Radius for panels and cards: the window rounding.
    pub fn radius(&self) -> Pixels {
        px(self.rounding)
    }

    /// Radius for small things (buttons, chips): at most 4 px.
    pub fn radius_sm(&self) -> Pixels {
        px(self.rounding.min(4.0))
    }

    /// Body text.
    pub fn text(&self) -> Pixels {
        px(self.text_size)
    }

    /// `text_size` scaled, rounded to whole pixels.
    pub fn text_scaled(&self, factor: f32) -> Pixels {
        px((self.text_size * factor).round())
    }

    pub fn surface(&self, rgb: Rgb) -> Hsla {
        with_alpha(self.c(rgb), self.background.alpha)
    }

    pub fn c(&self, rgb: Rgb) -> Hsla {
        hsla(rgb)
    }
}

pub fn hsla(rgb: Rgb) -> Hsla {
    Rgba {
        r: (rgb.0 >> 16 & 0xff) as f32 / 255.0,
        g: (rgb.0 >> 8 & 0xff) as f32 / 255.0,
        b: (rgb.0 & 0xff) as f32 / 255.0,
        a: 1.0,
    }
    .into()
}

pub fn with_alpha(c: Hsla, a: f32) -> Hsla {
    Hsla { a, ..c }
}

/// The family `monospace` resolves to: Omarchy sets it to the desktop font.
fn desktop_font() -> Option<String> {
    let out = Command::new("fc-match")
        .args(["-f", "%{family[0]}", "monospace"])
        .output()
        .ok()?;
    let family = String::from_utf8(out.stdout).ok()?.trim().to_string();
    (out.status.success() && !family.is_empty()).then_some(family)
}

fn query_rounding() -> Option<f32> {
    std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE")?;
    let out = Command::new("hyprctl")
        .args(["-j", "getoption", "decoration:rounding"])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| palette::parse_rounding(&String::from_utf8_lossy(&out.stdout)))
        .flatten()
}

fn read_text_size(paths: &Paths) -> f32 {
    palette::text_size(
        std::fs::read_to_string(&paths.omarchy_shell)
            .ok()
            .as_deref(),
    )
}

/// Sets up the look and keeps it in step with the desktop.
pub fn init(paths: &Paths, cx: &mut App) {
    let look = Look {
        palette: Palette::load(&paths.theme_colors()),
        background: Background::load(paths),
        rounding: query_rounding().unwrap_or(0.0),
        text_size: read_text_size(paths),
        font: desktop_font().unwrap_or_else(|| "monospace".into()).into(),
    };
    apply(look, cx);

    let (tx, rx) = async_channel::unbounded::<Signal>();
    spawn_file_watcher(paths, tx.clone());
    spawn_hyprland_listener(tx);
    let paths = paths.clone();
    cx.spawn(async move |cx| {
        while let Ok(signal) = rx.recv().await {
            let paths = paths.clone();
            cx.update(|cx| {
                let mut look = Look::get(cx).clone();
                match signal {
                    Signal::Files => {
                        look.palette = Palette::load(&paths.theme_colors());
                        look.text_size = read_text_size(&paths);
                        look.background = Background::load(&paths);
                    }
                    Signal::Rounding(r) => look.rounding = r,
                }
                let old = Look::get(cx);
                if old.palette != look.palette
                    || old.background != look.background
                    || old.rounding != look.rounding
                    || old.text_size != look.text_size
                {
                    log::info!(
                        "theme changed: light={} rounding={} text={} background={:?}",
                        look.palette.light,
                        look.rounding,
                        look.text_size,
                        look.background
                    );
                    apply(look, cx);
                }
            });
        }
    })
    .detach();
}

/// Maps the palette onto gpui-component's theme so every control follows it.
fn apply(look: Look, cx: &mut App) {
    let p = look.palette.clone();
    let mode = if p.light {
        ThemeMode::Light
    } else {
        ThemeMode::Dark
    };
    if !cx.has_global::<Theme>() || Theme::global(cx).mode != mode {
        Theme::change(mode, None, cx);
    }
    let c = hsla;
    let tint = |base: Rgb, toward: Rgb, t: f32| c(base.mix(toward, t));
    let (fg, bg) = (p.foreground, p.background);
    let font = look.font.clone();
    let text = look.text_size;
    let rounding = look.rounding;
    Theme::update(cx, move |t| {
        t.font_family = font.clone();
        t.mono_font_family = font;
        t.font_size = px(text);
        t.mono_font_size = px(text);
        t.radius = px(rounding.min(4.0));
        t.radius_lg = px(rounding);
        t.window_radius = px(0.0);
        t.shadow = false;

        let k = &mut t.colors;
        k.background = c(bg);
        k.foreground = c(fg);
        k.border = c(p.selection);
        k.input = c(p.selection.mix(p.muted, 0.5));
        k.ring = c(p.accent);
        k.caret = c(p.accent);
        k.selection = with_alpha(c(p.accent), 0.3);
        k.link = c(p.accent);
        k.link_hover = tint(p.accent, fg, 0.2);
        k.link_active = tint(p.accent, bg, 0.2);

        k.primary = c(p.accent);
        k.primary_hover = tint(p.accent, fg, 0.12);
        k.primary_active = tint(p.accent, bg, 0.15);
        k.primary_foreground = c(p.accent_foreground);
        k.secondary = c(p.lighter_background);
        k.secondary_hover = c(p.selection);
        k.secondary_active = tint(p.selection, p.muted, 0.4);
        k.secondary_foreground = c(fg);
        k.accent = c(p.selection);
        k.accent_foreground = c(p.bright_foreground);
        k.muted = c(p.lighter_background);
        k.muted_foreground = c(p.dark_foreground);
        k.popover = c(p.dark_background);
        k.popover_foreground = c(fg);

        k.danger = c(p.red);
        k.danger_hover = tint(p.red, fg, 0.12);
        k.danger_active = tint(p.red, bg, 0.15);
        k.danger_foreground = c(p.red.readable_on());
        k.success = c(p.green);
        k.success_hover = tint(p.green, fg, 0.12);
        k.success_active = tint(p.green, bg, 0.15);
        k.success_foreground = c(p.green.readable_on());
        k.warning = c(p.yellow);
        k.warning_hover = tint(p.yellow, fg, 0.12);
        k.warning_active = tint(p.yellow, bg, 0.15);
        k.warning_foreground = c(p.yellow.readable_on());
        k.info = c(p.blue);
        k.info_hover = tint(p.blue, fg, 0.12);
        k.info_active = tint(p.blue, bg, 0.15);
        k.info_foreground = c(p.blue.readable_on());

        k.button = c(p.lighter_background);
        k.button_hover = c(p.selection);
        k.button_active = tint(p.selection, p.muted, 0.4);
        k.button_foreground = c(fg);
        k.button_primary = k.primary;
        k.button_primary_hover = k.primary_hover;
        k.button_primary_active = k.primary_active;
        k.button_primary_foreground = k.primary_foreground;
        k.button_secondary = k.secondary;
        k.button_secondary_hover = k.secondary_hover;
        k.button_secondary_active = k.secondary_active;
        k.button_secondary_foreground = k.secondary_foreground;
        k.button_danger = k.danger;
        k.button_danger_hover = k.danger_hover;
        k.button_danger_active = k.danger_active;
        k.button_danger_foreground = k.danger_foreground;

        k.switch = c(p.muted);
        k.switch_thumb = c(if p.light {
            p.background
        } else {
            p.bright_foreground
        });
        k.list = c(bg);
        k.list_even = c(bg);
        k.list_head = c(p.dark_background);
        k.list_hover = c(p.selection);
        k.list_active = c(p.selection);
        k.list_active_border = c(p.accent);
        k.scrollbar = with_alpha(c(bg), 0.0);
        k.scrollbar_thumb = c(p.muted);
        k.scrollbar_thumb_hover = c(p.dark_foreground);
        k.overlay = with_alpha(c(p.darker_background), 0.7);
        k.title_bar = c(p.dark_background);
        k.title_bar_border = c(p.selection);
        k.window_border = c(p.selection);
        k.sidebar = c(p.dark_background);
        k.sidebar_foreground = c(fg);
        k.sidebar_border = c(p.selection);
        k.sidebar_accent = c(p.selection);
        k.sidebar_accent_foreground = c(p.bright_foreground);
        k.sidebar_primary = c(p.accent);
        k.sidebar_primary_foreground = c(p.accent_foreground);
        k.skeleton = c(p.lighter_background);
        k.progress_bar = c(p.accent);
        k.slider_bar = c(p.accent);
        k.slider_thumb = c(p.bright_foreground);

        k.red = c(p.red);
        k.red_light = tint(p.red, bg, 0.6);
        k.green = c(p.green);
        k.green_light = tint(p.green, bg, 0.6);
        k.blue = c(p.blue);
        k.blue_light = tint(p.blue, bg, 0.6);
        k.yellow = c(p.yellow);
        k.yellow_light = tint(p.yellow, bg, 0.6);
        k.magenta = c(p.magenta);
        k.magenta_light = tint(p.magenta, bg, 0.6);
        k.cyan = c(p.cyan);
        k.cyan_light = tint(p.cyan, bg, 0.6);
    });
    cx.set_global(look);
    cx.refresh_windows();
}

enum Signal {
    Files,
    Rounding(f32),
}

fn nearest_existing(path: &Path) -> PathBuf {
    let mut p = path.to_path_buf();
    while !p.exists() {
        match p.parent() {
            Some(parent) => p = parent.to_path_buf(),
            None => break,
        }
    }
    p
}

/// What to watch for the theme and the shell config. Theme switches replace
/// files and symlinks, so the directories above are watched too, and when
/// Omarchy isn't there yet the nearest existing ancestor stands in.
fn watch_targets(paths: &Paths) -> Vec<PathBuf> {
    let current = &paths.omarchy_current;
    let ancestor = nearest_existing(current);
    let mut targets = vec![ancestor.clone()];
    if let Some(parent) = ancestor.parent() {
        targets.push(parent.to_path_buf());
    }
    targets.push(current.clone());
    targets.push(current.join("theme"));
    for config in [&paths.omarchy_shell, &paths.foot_config] {
        if let Some(dir) = config.parent() {
            targets.push(nearest_existing(dir));
        }
    }
    let mut out: Vec<PathBuf> = Vec::new();
    for t in targets {
        if t.exists() && !out.contains(&t) {
            out.push(t);
        }
    }
    out
}

fn spawn_file_watcher(paths: &Paths, tx: async_channel::Sender<Signal>) {
    let paths = paths.clone();
    let spawned = std::thread::Builder::new()
        .name("theme-watch".into())
        .spawn(move || {
            let (raw_tx, raw_rx) = std::sync::mpsc::channel();
            let mut watcher = match notify::recommended_watcher(move |event| {
                let _ = raw_tx.send(event);
            }) {
                Ok(w) => w,
                Err(e) => {
                    log::warn!("can't watch the theme: {e}");
                    return;
                }
            };
            loop {
                // Re-arm on every change: a replaced directory or symlink needs a
                // fresh watch, and a newly created one can now be watched.
                let watched: Vec<PathBuf> = watch_targets(&paths)
                    .into_iter()
                    .filter(|p| {
                        watcher
                            .watch(p, notify::RecursiveMode::NonRecursive)
                            .is_ok()
                    })
                    .collect();
                if raw_rx.recv().is_err() {
                    return;
                }
                // Debounce: a theme switch is a burst of changes.
                while raw_rx.recv_timeout(Duration::from_millis(80)).is_ok() {}
                for p in &watched {
                    let _ = watcher.unwatch(p);
                }
                if tx.send_blocking(Signal::Files).is_err() {
                    return;
                }
            }
        });
    if let Err(e) = spawned {
        log::warn!("can't start the theme watcher: {e}");
    }
}

/// Listens on Hyprland's event socket and re-reads the rounding on
/// `configreloaded`, and on every (re)connection in case one was missed.
fn spawn_hyprland_listener(tx: async_channel::Sender<Signal>) {
    let (Some(runtime), Some(signature)) = (
        std::env::var_os("XDG_RUNTIME_DIR"),
        std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE"),
    ) else {
        return;
    };
    let socket = PathBuf::from(runtime)
        .join("hypr")
        .join(signature)
        .join(".socket2.sock");
    let _ = std::thread::Builder::new()
        .name("hypr-events".into())
        .spawn(move || {
            let mut backoff = Duration::from_secs(1);
            loop {
                if let Ok(stream) = UnixStream::connect(&socket) {
                    backoff = Duration::from_secs(1);
                    let send = |tx: &async_channel::Sender<Signal>| match query_rounding() {
                        Some(r) => tx.send_blocking(Signal::Rounding(r)).is_ok(),
                        None => !tx.is_closed(),
                    };
                    if !send(&tx) {
                        return;
                    }
                    for line in BufReader::new(stream).lines() {
                        let Ok(line) = line else { break };
                        if line.starts_with("configreloaded>>") && !send(&tx) {
                            return;
                        }
                    }
                }
                if tx.is_closed() {
                    return;
                }
                // The socket is gone (Hyprland restarting): try again, less often each time.
                std::thread::sleep(backoff);
                backoff = (backoff * 2).min(Duration::from_secs(60));
            }
        });
}
