//! Only the background options from Foot's startup color theme. Omarchy
//! supplies blur through its generated include and the user can override it.
use gpui::WindowBackgroundAppearance;

use crate::paths::Paths;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Background {
    pub alpha: f32,
    blur: bool,
}

impl Default for Background {
    fn default() -> Self {
        Self {
            alpha: 1.0,
            blur: false,
        }
    }
}

impl Background {
    pub fn load(paths: &Paths) -> Self {
        let Ok(config) = std::fs::read_to_string(&paths.foot_config) else {
            return Self::default();
        };
        let theme = paths.omarchy_current.join("theme/foot.ini");
        let mut settings = Settings::default();
        settings.read(&config, Some(&theme));
        if settings.light_first {
            settings.light
        } else {
            settings.dark
        }
    }

    pub fn appearance(self) -> WindowBackgroundAppearance {
        if self.alpha == 1.0 {
            WindowBackgroundAppearance::Opaque
        } else if self.blur {
            WindowBackgroundAppearance::Blurred
        } else {
            WindowBackgroundAppearance::Transparent
        }
    }
}

#[derive(Default)]
struct Settings {
    dark: Background,
    light: Background,
    light_first: bool,
}

impl Settings {
    fn read(&mut self, config: &str, theme: Option<&std::path::Path>) {
        let mut section = "main";
        for line in config.lines() {
            let line = line.split('#').next().unwrap_or_default().trim();
            if let Some(name) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                section = name;
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let (key, value) = (key.trim(), value.trim());
            let bg = match section {
                "main" => {
                    match key {
                        "initial-color-theme" => self.light_first = value == "light",
                        // Follow the stock Omarchy include in place, without
                        // opening unrelated files or recursing on nested includes.
                        "include"
                            if let Some(path) = theme
                                && (value == "~/.local/state/omarchy/current/theme/foot.ini"
                                    || std::path::Path::new(value) == path)
                                && let Ok(text) = std::fs::read_to_string(path) =>
                        {
                            self.read(&text, None);
                        }
                        _ => {}
                    }
                    continue;
                }
                "colors-dark" | "colors" => &mut self.dark,
                "colors-light" => &mut self.light,
                _ => continue,
            };
            match key {
                "alpha"
                    if let Ok(a) = value.parse::<f32>()
                        && (0.0..=1.0).contains(&a) =>
                {
                    bg.alpha = a
                }
                "blur" => match value {
                    "yes" | "true" | "on" | "1" => bg.blur = true,
                    "no" | "false" | "off" | "0" => bg.blur = false,
                    _ => {}
                },
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn omarchy_blur_and_user_alpha_follow_foot() {
        let dir = tempfile::tempdir().unwrap();
        let mut paths = Paths::from_env();
        paths.omarchy_current = dir.path().to_owned();
        paths.foot_config = dir.path().join("foot.ini");
        assert_eq!(
            Background::load(&paths).appearance(),
            WindowBackgroundAppearance::Opaque
        );
        std::fs::create_dir(dir.path().join("theme")).unwrap();
        std::fs::write(
            dir.path().join("theme/foot.ini"),
            "[colors-dark]\nblur=yes\n",
        )
        .unwrap();
        let config = "[main]\ninclude=~/.local/state/omarchy/current/theme/foot.ini\n[colors-dark]\nalpha = 0.85 # opacity\n";
        std::fs::write(&paths.foot_config, config).unwrap();
        let bg = Background::load(&paths);
        assert_eq!(bg.alpha, 0.85);
        assert_eq!(bg.appearance(), WindowBackgroundAppearance::Blurred);
        std::fs::write(&paths.foot_config, format!("{config}blur=no\n")).unwrap();
        assert_eq!(
            Background::load(&paths).appearance(),
            WindowBackgroundAppearance::Transparent
        );
    }

    #[test]
    fn startup_theme_and_invalid_values() {
        let mut settings = Settings::default();
        settings.read("initial-color-theme=light\n[colors-light]\nalpha=0.6\n[colors-dark]\nalpha=NaN\nalpha=-1\nalpha=2\n[other]\nalpha=0", None);
        assert!(settings.light_first);
        assert_eq!(settings.light.alpha, 0.6);
        assert_eq!(settings.dark, Background::default());
    }
}
