use std::path::PathBuf;
use std::process::Command;

/// Freedesktop `org.freedesktop.appearance.color-scheme` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorScheme {
    NoPreference = 0,
    PreferDark = 1,
    PreferLight = 2,
}

impl ColorScheme {
    pub fn from_dark_mode(dark: bool) -> Self {
        if dark {
            Self::PreferDark
        } else {
            Self::PreferLight
        }
    }

    pub fn gsettings_value(self) -> &'static str {
        match self {
            Self::NoPreference => "default",
            Self::PreferDark => "prefer-dark",
            Self::PreferLight => "prefer-light",
        }
    }
}

/// Returns `$XDG_CONFIG_HOME/penumbra` (falling back to `$HOME/.config/penumbra`).
pub fn xdg_penumbra_config_dir() -> Option<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return Some(PathBuf::from(xdg).join("penumbra"));
        }
    }
    std::env::var("HOME")
        .ok()
        .map(|h| PathBuf::from(h).join(".config/penumbra"))
}

/// Applies the system color scheme for GTK/GNOME/Qt/Electron apps via `gsettings`
/// and persists `$XDG_CONFIG_HOME/penumbra/color-scheme`.
pub fn apply_system_color_scheme(scheme: ColorScheme) {
    let _ = Command::new("gsettings")
        .args([
            "set",
            "org.gnome.desktop.interface",
            "color-scheme",
            scheme.gsettings_value(),
        ])
        .spawn();

    if let Some(dir) = xdg_penumbra_config_dir() {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join("color-scheme"), scheme.gsettings_value());
    }
}

/// Reads the persisted system color scheme (`prefer-light` -> `false`, otherwise `true`).
pub fn read_system_dark_mode() -> bool {
    if let Some(dir) = xdg_penumbra_config_dir() {
        if let Ok(val) = std::fs::read_to_string(dir.join("color-scheme")) {
            return val.trim() != "prefer-light";
        }
    }
    true
}

/// Applies freedesktop/GNOME `text-scaling-factor` (`gsettings`) and persists
/// `$XDG_CONFIG_HOME/penumbra/scale-factor` relative to the 2.0x mobile baseline.
pub fn apply_system_scale_factor(display_scale: f64) {
    let factor = (display_scale / 2.0).clamp(0.75, 2.0);
    let factor_str = format!("{factor:.2}");
    let _ = Command::new("gsettings")
        .args([
            "set",
            "org.gnome.desktop.interface",
            "text-scaling-factor",
            &factor_str,
        ])
        .spawn();

    if let Some(dir) = xdg_penumbra_config_dir() {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join("scale-factor"), &factor_str);
    }
}
