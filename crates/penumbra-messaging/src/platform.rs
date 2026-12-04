//! Shell-agnostic platform helpers (theme fallback, contacts lookup, URI/clipboard dispatch).
//! Works standalone on Phosh, GNOME, KDE, Sway, or Penumbra without requiring penumbra-shell.

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use slint::Color;

#[derive(Debug, Clone)]
pub struct Palette {
    pub bg: Color,
    pub surface_low: Color,
    pub surface_high: Color,
    pub primary: Color,
    pub on_primary: Color,
    pub primary_container: Color,
    pub on_primary_container: Color,
    pub on_surface: Color,
    pub on_surface_variant: Color,
}

#[derive(Deserialize)]
struct MonetJson {
    #[serde(default)]
    surface_container_lowest: String,
    #[serde(default)]
    surface_container_low: String,
    #[serde(default)]
    surface_container_high: String,
    #[serde(default)]
    primary: String,
    #[serde(default)]
    on_primary: String,
    #[serde(default)]
    primary_container: String,
    #[serde(default)]
    on_primary_container: String,
    #[serde(default)]
    on_surface: String,
    #[serde(default)]
    on_surface_variant: String,
}

fn hex_to_color(hex: &str, fallback: Color) -> Color {
    let s = hex.trim_start_matches('#');
    if s.len() >= 6 {
        if let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&s[0..2], 16),
            u8::from_str_radix(&s[2..4], 16),
            u8::from_str_radix(&s[4..6], 16),
        ) {
            return Color::from_rgb_u8(r, g, b);
        }
    }
    fallback
}

fn palette_from_accent_rgb(pal: &mut Palette, r: u8, g: u8, b: u8) {
    let mix = |a: u8, b: u8, t: f32| -> u8 {
        ((a as f32) * (1.0 - t) + (b as f32) * t).round().clamp(0.0, 255.0) as u8
    };
    // Light pastel primary for dark surface, darker saturated container for M3 dark
    let pr = mix(r, 245, 0.42);
    let pg = mix(g, 245, 0.42);
    let pb = mix(b, 245, 0.42);
    pal.primary = Color::from_rgb_u8(pr, pg, pb);
    pal.on_primary = Color::from_rgb_u8(mix(r, 0, 0.72), mix(g, 0, 0.72), mix(b, 0, 0.72));
    pal.primary_container = Color::from_rgb_u8(mix(r, 0, 0.45), mix(g, 0, 0.45), mix(b, 0, 0.45));
    pal.on_primary_container = Color::from_rgb_u8(mix(r, 255, 0.78), mix(g, 255, 0.78), mix(b, 255, 0.78));
}

fn detect_portal_accent_rgb() -> Option<(u8, u8, u8)> {
    if let Ok(conn) = zbus::blocking::Connection::session() {
        if let Ok(proxy) = zbus::blocking::Proxy::new(
            &conn,
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.Settings",
        ) {
            if let Ok(val) = proxy.call::<_, _, zbus::zvariant::OwnedValue>(
                "Read",
                &("org.freedesktop.appearance", "accent-color"),
            ) {
                if let Ok((r, g, b)) = <(f64, f64, f64)>::try_from(val) {
                    if (0.0..=1.0).contains(&r) && (0.0..=1.0).contains(&g) && (0.0..=1.0).contains(&b) {
                        return Some(((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8));
                    }
                }
            }
        }
    }
    if let Ok(out) = std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "accent-color"])
        .output()
    {
        if out.status.success() {
            let name = String::from_utf8_lossy(&out.stdout).trim().trim_matches('\'').to_string();
            return match name.as_str() {
                "blue" => Some((53, 132, 228)),
                "teal" => Some((33, 144, 164)),
                "green" => Some((58, 148, 74)),
                "yellow" => Some((200, 136, 0)),
                "orange" => Some((237, 91, 0)),
                "red" => Some((230, 45, 66)),
                "pink" => Some((213, 97, 153)),
                "purple" => Some((145, 65, 172)),
                "slate" => Some((111, 131, 150)),
                _ => None,
            };
        }
    }
    None
}

pub fn penumbra_theme_mtime() -> Option<std::time::SystemTime> {
    let runtime = std::env::var("XDG_RUNTIME_DIR").ok().map(PathBuf::from);
    let paths = [
        runtime.as_ref().map(|r| r.join("penumbra-theme.json")),
        runtime.as_ref().map(|r| r.join("penumbra-monet-palette.json")),
    ];
    for p in paths.into_iter().flatten() {
        if let Ok(meta) = fs::metadata(&p) {
            if let Ok(m) = meta.modified() {
                return Some(m);
            }
        }
    }
    None
}

pub fn load_palette() -> Palette {
    let mut pal = Palette {
        bg: Color::from_rgb_u8(11, 10, 14),
        surface_low: Color::from_rgb_u8(23, 21, 29),
        surface_high: Color::from_rgb_u8(39, 35, 46),
        primary: Color::from_rgb_u8(208, 188, 255),
        on_primary: Color::from_rgb_u8(56, 30, 114),
        primary_container: Color::from_rgb_u8(79, 55, 139),
        on_primary_container: Color::from_rgb_u8(234, 221, 255),
        on_surface: Color::from_rgb_u8(230, 225, 229),
        on_surface_variant: Color::from_rgb_u8(202, 196, 208),
    };

    let runtime = std::env::var("XDG_RUNTIME_DIR").ok().map(PathBuf::from);
    let config_dir = std::env::var("XDG_CONFIG_HOME")
        .ok()
        .map(PathBuf::from)
        .or_else(|| std::env::var("HOME").ok().map(|h| PathBuf::from(h).join(".config")));
    let is_light = config_dir
        .as_ref()
        .and_then(|c| fs::read_to_string(c.join("penumbra/color-scheme")).ok())
        .map(|v| v.trim() == "prefer-light")
        .unwrap_or(false);

    if is_light {
        let m = penumbra_services::theme::MonetPalette::load_current_with_system_mode();
        return Palette {
            bg: hex_to_color(&m.surface_container_lowest, pal.bg),
            surface_low: hex_to_color(&m.surface_container_low, pal.surface_low),
            surface_high: hex_to_color(&m.surface_container_high, pal.surface_high),
            primary: hex_to_color(&m.primary, pal.primary),
            on_primary: hex_to_color(&m.on_primary, pal.on_primary),
            primary_container: hex_to_color(&m.primary_container, pal.primary_container),
            on_primary_container: hex_to_color(&m.on_primary_container, pal.on_primary_container),
            on_surface: hex_to_color(&m.on_surface, pal.on_surface),
            on_surface_variant: hex_to_color(&m.on_surface_variant, pal.on_surface_variant),
        };
    }
    let candidates = [
        runtime.as_ref().map(|r| r.join("penumbra-theme.json")),
        runtime.as_ref().map(|r| r.join("penumbra-monet-palette.json")),
        config_dir.as_ref().map(|c| c.join("penumbra/theme.json")),
        Some(data_dir().join("monet_palette.json")),
    ];

    for cand in candidates.into_iter().flatten() {
        if let Ok(raw) = fs::read_to_string(&cand) {
            if let Ok(m) = serde_json::from_str::<MonetJson>(&raw) {
                pal.bg = hex_to_color(&m.surface_container_lowest, pal.bg);
                pal.surface_low = hex_to_color(&m.surface_container_low, pal.surface_low);
                pal.surface_high = hex_to_color(&m.surface_container_high, pal.surface_high);
                pal.primary = hex_to_color(&m.primary, pal.primary);
                pal.on_primary = hex_to_color(&m.on_primary, pal.on_primary);
                pal.primary_container = hex_to_color(&m.primary_container, pal.primary_container);
                pal.on_primary_container =
                    hex_to_color(&m.on_primary_container, pal.on_primary_container);
                pal.on_surface = hex_to_color(&m.on_surface, pal.on_surface);
                pal.on_surface_variant =
                    hex_to_color(&m.on_surface_variant, pal.on_surface_variant);
                return pal;
            }
        }
    }

    if let Some((r, g, b)) = detect_portal_accent_rgb() {
        palette_from_accent_rgb(&mut pal, r, g, b);
    }
    pal
}

pub fn active_lang_code() -> String {
    for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(val) = std::env::var(var) {
            let code = val.split(['.', '_', '@']).next().unwrap_or("").trim();
            if !code.is_empty() && code != "C" && code != "POSIX" {
                return code.to_lowercase();
            }
        }
    }
    "en".to_string()
}

pub fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn data_dir() -> PathBuf {
    if let Ok(data) = std::env::var("XDG_DATA_HOME") {
        PathBuf::from(data).join("penumbra")
    } else if let Ok(home) = std::env::var("HOME") {
        PathBuf::from(home).join(".local").join("share").join("penumbra")
    } else {
        PathBuf::from("/tmp/penumbra-data")
    }
}

pub fn normalize_phone(raw: &str) -> String {
    let trimmed = raw.trim();
    let plus = trimmed.starts_with('+');
    let digits: String = trimmed.chars().filter(|c| c.is_ascii_digit()).collect();
    if plus && !digits.is_empty() {
        format!("+{digits}")
    } else {
        digits
    }
}

pub fn phone_matches(a: &str, b: &str) -> bool {
    let da: String = a.chars().filter(|c| c.is_ascii_digit()).collect();
    let db: String = b.chars().filter(|c| c.is_ascii_digit()).collect();
    if da.is_empty() || db.is_empty() {
        return false;
    }
    if da == db {
        return true;
    }
    let min_len = da.len().min(db.len());
    min_len >= 7 && (da.ends_with(&db[db.len() - 7..]) && db.ends_with(&da[da.len() - 7..]))
}

#[derive(Debug, Clone, Deserialize)]
pub struct SimpleContact {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub phone: String,
}

impl SimpleContact {
    pub fn initials(&self) -> String {
        let letters: String = self
            .name
            .split_whitespace()
            .filter_map(|w| w.chars().next())
            .take(2)
            .collect::<String>()
            .to_uppercase();
        if letters.is_empty() {
            "?".to_string()
        } else {
            letters
        }
    }
}

pub fn load_contacts() -> Vec<SimpleContact> {
    let path = data_dir().join("contacts.json");
    if let Ok(raw) = fs::read_to_string(path) {
        if let Ok(list) = serde_json::from_str::<Vec<SimpleContact>>(&raw) {
            return list;
        }
    }
    Vec::new()
}

pub fn resolve_contact_name(number: &str) -> Option<String> {
    load_contacts()
        .into_iter()
        .find(|c| phone_matches(&c.phone, number))
        .map(|c| c.name)
        .filter(|n| !n.is_empty())
}

pub fn copy_to_clipboard(text: &str) {
    for (bin, args) in [
        ("wl-copy", &[][..]),
        ("xclip", &["-selection", "clipboard"][..]),
        ("xsel", &["--clipboard", "--input"][..]),
    ] {
        if let Ok(mut child) = Command::new(bin).args(args).stdin(Stdio::piped()).spawn() {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            if child.wait().is_ok_and(|s| s.success()) {
                return;
            }
        }
    }
}

pub fn dial_number(number: &str) {
    if Command::new("penumbra-calls").args(["--dial", number]).spawn().is_ok() {
        return;
    }
    let _ = Command::new("xdg-open").arg(format!("tel:{number}")).spawn();
}

pub fn add_contact_number(number: &str) {
    if Command::new("penumbra-contacts")
        .args(["--add-number", number])
        .spawn()
        .is_ok()
    {
        return;
    }
    open_contacts();
}

pub fn open_contacts() {
    for bin in ["penumbra-contacts", "gnome-contacts", "kaddressbook"] {
        if Command::new(bin).spawn().is_ok() {
            return;
        }
    }
    let _ = Command::new("xdg-open").arg("contacts://").spawn();
}

pub fn pick_attachment_file() -> Option<String> {
    for (bin, args) in [
        ("zenity", &["--file-selection", "--title=Select attachment"][..]),
        ("kdialog", &["--getopenfilename", "."][..]),
        ("yad", &["--file", "--title=Select attachment"][..]),
    ] {
        if let Ok(out) = Command::new(bin).args(args).output() {
            if out.status.success() {
                let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !path.is_empty() {
                    return Some(path);
                }
            }
            return None;
        }
    }
    None
}

/// List recent photos, screenshots, and files from standard user directories for in-app attachment picking.
pub fn list_recent_attachments() -> Vec<(String, String)> {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    let home_path = std::path::PathBuf::from(&home);
    let dirs = [
        home_path.join("Pictures/Screenshots"),
        home_path.join("Pictures"),
        home_path.join("Downloads"),
        home_path,
    ];
    let mut found: Vec<(std::time::SystemTime, String, String)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for dir in dirs {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            let full = path.to_string_lossy().to_string();
            if !seen.insert(full.clone()) {
                continue;
            }
            let mtime = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            found.push((mtime, name.to_string(), full));
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found
        .into_iter()
        .take(30)
        .map(|(_, name, full)| (name, full))
        .collect()
}
