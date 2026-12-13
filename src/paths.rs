//! Where things live on disk, following the XDG base directory spec.

use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct Paths {
    /// `$XDG_CONFIG_HOME/omavnc`
    pub config_dir: PathBuf,
    /// `$XDG_STATE_HOME/tigervnc/tigervnc.history`
    pub tigervnc_history: PathBuf,
    /// `$XDG_STATE_HOME/omarchy/current`, whose `theme/colors.toml` is the palette.
    pub omarchy_current: PathBuf,
    /// `$XDG_CONFIG_HOME/omarchy/shell.toml`, for the UI text size.
    pub omarchy_shell: PathBuf,
    pub foot_config: PathBuf,
}

impl Paths {
    pub fn from_env() -> Self {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));
        let xdg = |var: &str, fallback: &str| {
            std::env::var_os(var)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| home.join(fallback))
        };
        let config = xdg("XDG_CONFIG_HOME", ".config");
        let state = xdg("XDG_STATE_HOME", ".local/state");
        Self {
            config_dir: config.join("omavnc"),
            foot_config: config.join("foot/foot.ini"),
            tigervnc_history: state.join("tigervnc/tigervnc.history"),
            omarchy_current: state.join("omarchy/current"),
            omarchy_shell: config.join("omarchy/shell.toml"),
        }
    }

    pub fn connections_file(&self) -> PathBuf {
        self.config_dir.join("connections.toml")
    }

    pub fn theme_colors(&self) -> PathBuf {
        self.omarchy_current.join("theme/colors.toml")
    }
}
