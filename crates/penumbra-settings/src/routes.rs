//! # Settings Route & Page Navigation Architecture
//!
//! Provides the primary navigation state machine and URL/CLI routing enum for `penumbra-settings`.
//!
//! ## Architectural Role
//! `penumbra-settings` adheres to a single-window, multi-page deep-linking design.
//! Pages can be targeted directly from:
//! 1. Command-line flags (e.g. `penumbra-settings --page wifi`).
//! 2. Inter-process D-Bus calls via `org.penumbra.Settings.OpenPage("bluetooth")`.
//! 3. System chrome long-press gestures (such as Quick Settings tiles).
//!
//! [`Page`] acts as the canonical representation for all subpage targets and implements
//! lenient string parsing with alias resolution to ensure compatibility with various caller formats.

use std::fmt;
use std::str::FromStr;

/// Supported subpages and navigation targets across the settings application.
///
/// Each variant represents a distinct functional section rendered as a dedicated
/// Slint page component with slide-in navigation transitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Page {
    /// Root directory catalog containing top-level setting category cards.
    #[default]
    Main,
    /// Wireless local area network management, scanning, and connection setup.
    Wifi,
    /// Cellular modem, mobile data, roaming, APN profiles, SIM PIN, and eSIM (LPA).
    Mobile,
    /// Bluetooth adapter power toggle, active discovery, and paired device management.
    Bluetooth,
    CarProjection,
    WirelessDisplays,
    /// Screen brightness sliders, auto-brightness, dark theme, and display metrics.
    Display,
    /// Wallpaper & style, Dynamic Monet palette, themed icons, and icon shape.
    Appearance,
    /// Installed applications and default app handlers.
    Apps,
    /// Notification settings, Do Not Disturb, and recent history.
    Notifications,
    /// Mounted filesystems and disk usage.
    Storage,
    /// Date, time, timezone, and system language.
    DateTime,
    /// Battery health diagnostics, charge telemetry, and power saving modes.
    Battery,
    /// Volume channels (Media, Call, Ring) and Do Not Disturb controls.
    Sound,
    /// System details, hardware specifications, kernel release, and license info.
    About,
    /// Virtual and physical keyboard management and input methods.
    Keyboard,
    /// Mobile lockscreen, credential management, and biometrics.
    Security,
}

impl Page {
    /// Returns the canonical kebab-case string identifier exchanged with Slint UI properties.
    ///
    /// # Returns
    /// A static string slice matching the `active-page` property in `settings_window.slint`.
    pub fn as_str(&self) -> &'static str {
        match self {
            Page::Main => "main",
            Page::Wifi => "wifi",
            Page::Mobile => "mobile",
            Page::Bluetooth => "bluetooth",
            Page::CarProjection => "car-projection",
            Page::WirelessDisplays => "wireless-displays",
            Page::Display => "display",
            Page::Appearance => "appearance",
            Page::Apps => "apps",
            Page::Notifications => "notifications",
            Page::Storage => "storage",
            Page::DateTime => "datetime",
            Page::Battery => "battery",
            Page::Sound => "sound",
            Page::About => "about",
            Page::Keyboard => "keyboard",
            Page::Security => "security",
        }
    }

    /// User-facing display title formatted for top app bars and accessibility labels.
    ///
    /// # Returns
    /// An internationalized or localized static title string for the given page.
    #[allow(dead_code)]
    pub fn title(&self) -> &'static str {
        match self {
            Page::Main => "Settings",
            Page::Wifi => "Network & internet",
            Page::Mobile => "Mobile network & eSIM",
            Page::Bluetooth => "Connected devices",
            Page::CarProjection => "Car Projection",
            Page::WirelessDisplays => "Wireless displays",
            Page::Display => "Display",
            Page::Appearance => "Wallpaper & style",
            Page::Apps => "Apps",
            Page::Notifications => "Notifications",
            Page::Storage => "Storage",
            Page::DateTime => "Date, time & language",
            Page::Battery => "Battery",
            Page::Sound => "Sound & vibration",
            Page::About => "About phone",
            Page::Keyboard => "Keyboard",
            Page::Security => "Security & privacy",
        }
    }
}

impl fmt::Display for Page {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

impl FromStr for Page {
    type Err = std::convert::Infallible;

    /// Parses an incoming string into a [`Page`] variant, accepting common aliases.
    ///
    /// Unknown or empty inputs safely fall back to [`Page::Main`].
    ///
    /// # Aliases
    /// * `"wifi"`, `"wi-fi"`, `"network"`, `"internet"`, `"wlan"` $\to$ [`Page::Wifi`]
    /// * `"bluetooth"`, `"bt"` $\to$ [`Page::Bluetooth`]
    /// * `"display"`, `"brightness"`, `"screen"` $\to$ [`Page::Display`]
    /// * `"battery"`, `"power"`, `"battery_saver"` $\to$ [`Page::Battery`]
    /// * `"sound"`, `"audio"`, `"volume"` $\to$ [`Page::Sound`]
    /// * `"about"`, `"system"`, `"device"`, `"info"` $\to$ [`Page::About`]
    /// * `"keyboard"`, `"osk"`, `"input"`, `"virtualkeyboard"` $\to$ [`Page::Keyboard`]
    /// * `"security"`, `"lock"`, `"lockscreen"`, `"pin"`, `"password"`, `"fingerprint"` $\to$ [`Page::Security`]
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let normalized = s.trim().to_lowercase();
        let page = match normalized.as_str() {
            "wifi" | "wi-fi" | "network" | "internet" | "wlan" => Page::Wifi,
            "mobile" | "cellular" | "wwan" | "apn" | "sim" | "esim" | "modem" => Page::Mobile,
            "bluetooth" | "bt" => Page::Bluetooth,
            "car-projection" | "car" | "projection" => Page::CarProjection,
            "wireless-displays" | "wireless_displays" | "cast" | "miracast" => {
                Page::WirelessDisplays
            }
            "display" | "brightness" | "screen" => Page::Display,
            "appearance" | "style" | "theme" | "wallpaper" | "personalization" | "monet" => {
                Page::Appearance
            }
            "apps" | "applications" | "default_apps" => Page::Apps,
            "notifications" | "dnd" | "modes" => Page::Notifications,
            "storage" | "disk" | "disks" => Page::Storage,
            "datetime" | "time" | "date" | "clock" | "timezone" | "language" | "region" => {
                Page::DateTime
            }
            "battery" | "power" | "battery_saver" => Page::Battery,
            "sound" | "audio" | "volume" => Page::Sound,
            "about" | "system" | "device" | "info" => Page::About,
            "keyboard" | "osk" | "input" | "virtualkeyboard" => Page::Keyboard,
            "security" | "lock" | "lockscreen" | "pin" | "password" | "fingerprint" | "privacy" => {
                Page::Security
            }
            _ => Page::Main,
        };
        Ok(page)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_page_routing_aliases() {
        assert_eq!(Page::from_str("wifi").unwrap(), Page::Wifi);
        assert_eq!(Page::from_str("internet").unwrap(), Page::Wifi);
        assert_eq!(Page::from_str("bluetooth").unwrap(), Page::Bluetooth);
        assert_eq!(Page::from_str("brightness").unwrap(), Page::Display);
        assert_eq!(Page::from_str("battery_saver").unwrap(), Page::Battery);
        assert_eq!(Page::from_str("keyboard").unwrap(), Page::Keyboard);
        assert_eq!(Page::from_str("security").unwrap(), Page::Security);
        assert_eq!(Page::from_str("pin").unwrap(), Page::Security);
        assert_eq!(Page::from_str("password").unwrap(), Page::Security);
        assert_eq!(Page::from_str("fingerprint").unwrap(), Page::Security);
        assert_eq!(Page::Security.as_str(), "security");
        assert_eq!(Page::from_str("main").unwrap(), Page::Main);
        assert_eq!(Page::from_str("apps").unwrap(), Page::Apps);
        assert_eq!(Page::from_str("notifications").unwrap(), Page::Notifications);
        assert_eq!(Page::from_str("storage").unwrap(), Page::Storage);
        assert_eq!(Page::from_str("datetime").unwrap(), Page::DateTime);
        assert_eq!(Page::from_str("cast").unwrap(), Page::WirelessDisplays);
        assert_eq!(Page::from_str("car-projection").unwrap(), Page::CarProjection);
        assert_eq!(Page::from_str("unknown_foo").unwrap(), Page::Main);
    }
}
