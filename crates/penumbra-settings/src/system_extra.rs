use std::ffi::CString;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug)]
pub struct StorageMountInfo {
    pub mount_point: String,
    pub device: String,
    pub fs_type: String,
    pub used_label: String,
    pub total_label: String,
    pub free_label: String,
    pub used_ratio: f32,
}

fn format_bytes(bytes: u64) -> String {
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    if bytes as f64 >= GB {
        format!("{:.1} GB", bytes as f64 / GB)
    } else {
        format!("{:.0} MB", bytes as f64 / MB)
    }
}

pub fn list_storage_mounts() -> Vec<StorageMountInfo> {
    let Ok(mounts) = fs::read_to_string("/proc/mounts") else {
        return Vec::new();
    };
    let mut results = Vec::new();
    let mut seen_mounts = std::collections::HashSet::new();

    for line in mounts.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 3 {
            continue;
        }
        let device = parts[0];
        let mount_point = parts[1];
        let fs_type = parts[2];

        // Keep real block/user filesystems and skip kernel/virtual mounts.
        if !device.starts_with('/') && fs_type != "zfs" && fs_type != "btrfs" {
            continue;
        }
        if matches!(
            fs_type,
            "squashfs" | "tmpfs" | "devtmpfs" | "proc" | "sysfs" | "overlay" | "fuse.portal"
        ) {
            continue;
        }
        if mount_point.starts_with("/snap") || mount_point.starts_with("/var/lib/docker") {
            continue;
        }
        if !seen_mounts.insert(mount_point.to_string()) {
            continue;
        }

        let Ok(c_path) = CString::new(mount_point) else {
            continue;
        };
        let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
        if rc != 0 || stat.f_blocks == 0 {
            continue;
        }

        let block_size = stat.f_frsize as u64;
        let total = (stat.f_blocks as u64).saturating_mul(block_size);
        let free = (stat.f_bavail as u64).saturating_mul(block_size);
        let used = total.saturating_sub((stat.f_bfree as u64).saturating_mul(block_size));
        let used_ratio = if total > 0 {
            (used as f64 / total as f64).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };

        results.push(StorageMountInfo {
            mount_point: mount_point.to_string(),
            device: device.to_string(),
            fs_type: fs_type.to_string(),
            used_label: format_bytes(used),
            total_label: format_bytes(total),
            free_label: format_bytes(free),
            used_ratio,
        });
    }

    results.sort_by_key(|m| if m.mount_point == "/" { 0 } else { 1 });
    results
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DateTimePrefs {
    pub use_24h: bool,
    #[serde(default)]
    pub auto_timezone: bool,
}

impl Default for DateTimePrefs {
    fn default() -> Self {
        Self {
            use_24h: true,
            auto_timezone: false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct DateTimeState {
    pub current_time: String,
    pub current_date: String,
    pub timezone: String,
    pub dst_label: String,
    pub ntp_enabled: bool,
    pub auto_timezone: bool,
    pub use_24h: bool,
}

fn datetime_prefs_path() -> PathBuf {
    let base = std::env::var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into())).join(".config")
        });
    base.join("penumbra/datetime.json")
}

pub fn load_datetime_prefs() -> DateTimePrefs {
    fs::read_to_string(datetime_prefs_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_datetime_prefs(prefs: &DateTimePrefs) {
    let path = datetime_prefs_path();
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    if let Ok(json) = serde_json::to_string_pretty(prefs) {
        let _ = fs::write(path, json);
    }
}

fn read_timezone_fallback() -> String {
    if let Ok(target) = fs::read_link("/etc/localtime") {
        let s = target.to_string_lossy();
        if let Some((_, tz)) = s.split_once("zoneinfo/") {
            return tz.to_string();
        }
    }
    if let Ok(tz) = fs::read_to_string("/etc/timezone") {
        let t = tz.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    "UTC".to_string()
}

pub fn read_datetime_state() -> DateTimeState {
    let prefs = load_datetime_prefs();
    let time_fmt = if prefs.use_24h { "+%H:%M" } else { "+%I:%M %p" };

    let current_time = Command::new("date")
        .arg(time_fmt)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "--:--".to_string());

    let current_date = Command::new("date")
        .arg("+%Y-%m-%d-%u")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| {
            let s = String::from_utf8_lossy(&o.stdout);
            let mut p = s.trim().split('-');
            let y: i32 = p.next()?.parse().ok()?;
            let m: usize = p.next()?.parse().ok()?;
            let d: u32 = p.next()?.parse().ok()?;
            let u: usize = p.next()?.parse().ok()?;
            let lang = penumbra_services::i18n::active_lang_code();
            Some(penumbra_services::i18n::format_system_date(y, m, d, u.saturating_sub(1), false, &lang))
        })
        .unwrap_or_else(|| "Today".to_string());

    let mut timezone = read_timezone_fallback();
    let mut ntp_enabled = false;

    if let Ok(conn) = zbus::blocking::Connection::system() {
        if let Ok(proxy) = zbus::blocking::Proxy::new(
            &conn,
            "org.freedesktop.timedate1",
            "/org/freedesktop/timedate1",
            "org.freedesktop.timedate1",
        ) {
            if let Ok(tz) = proxy.get_property::<String>("Timezone") {
                if !tz.is_empty() {
                    timezone = tz;
                }
            }
            if let Ok(ntp) = proxy.get_property::<bool>("NTP") {
                ntp_enabled = ntp;
            }
        }
    }

    let dst_label = Command::new("date")
        .arg("+%Z %:z")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "UTC +00:00".to_string());

    DateTimeState {
        current_time,
        current_date,
        timezone,
        dst_label,
        ntp_enabled,
        auto_timezone: prefs.auto_timezone,
        use_24h: prefs.use_24h,
    }
}

pub fn set_ntp_enabled(enabled: bool) {
    if let Ok(conn) = zbus::blocking::Connection::system() {
        if let Ok(proxy) = zbus::blocking::Proxy::new(
            &conn,
            "org.freedesktop.timedate1",
            "/org/freedesktop/timedate1",
            "org.freedesktop.timedate1",
        ) {
            let _ = proxy.call::<_, _, ()>("SetNTP", &(enabled, false));
        }
    }
}

pub fn set_timezone(tz: &str) {
    let tz = tz.trim();
    if tz.is_empty() {
        return;
    }
    let mut set_ok = false;
    if let Ok(conn) = zbus::blocking::Connection::system() {
        if let Ok(proxy) = zbus::blocking::Proxy::new(
            &conn,
            "org.freedesktop.timedate1",
            "/org/freedesktop/timedate1",
            "org.freedesktop.timedate1",
        ) {
            if proxy.call::<_, _, ()>("SetTimezone", &(tz, false)).is_ok() {
                set_ok = true;
            }
        }
    }
    if !set_ok {
        let _ = Command::new("timedatectl")
            .args(["set-timezone", tz])
            .status();
    }
}

/// Detects the current IANA timezone via IP geolocation and applies it.
pub fn detect_and_apply_timezone() -> Option<String> {
    for url in [
        "https://ipapi.co/timezone",
        "http://ip-api.com/line/?fields=timezone",
    ] {
        if let Ok(out) = Command::new("curl")
            .args(["-fsSL", "--max-time", "4", url])
            .output()
        {
            if out.status.success() {
                let tz = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !tz.is_empty()
                    && !tz.contains('<')
                    && PathBuf::from("/usr/share/zoneinfo").join(&tz).exists()
                {
                    set_timezone(&tz);
                    return Some(tz);
                }
            }
        }
    }
    None
}

pub fn list_available_timezones(query: &str) -> Vec<String> {
    let mut zones: Vec<String> = if let Ok(raw) = fs::read_to_string("/usr/share/zoneinfo/zone1970.tab") {
        raw.lines()
            .filter(|l| !l.trim_start().starts_with('#') && !l.trim().is_empty())
            .filter_map(|l| l.split('\t').nth(2).map(|z| z.trim().to_string()))
            .collect()
    } else {
        vec![
            "UTC",
            "Europe/London",
            "Europe/Paris",
            "Europe/Berlin",
            "Europe/Rome",
            "Europe/Madrid",
            "Europe/Bucharest",
            "Europe/Athens",
            "Europe/Istanbul",
            "Europe/Moscow",
            "Africa/Cairo",
            "Africa/Casablanca",
            "Asia/Riyadh",
            "Asia/Dubai",
            "Asia/Jerusalem",
            "Asia/Kolkata",
            "Asia/Bangkok",
            "Asia/Singapore",
            "Asia/Tokyo",
            "Asia/Seoul",
            "Australia/Sydney",
            "America/New_York",
            "America/Chicago",
            "America/Denver",
            "America/Los_Angeles",
            "America/Toronto",
            "America/Sao_Paulo",
        ]
        .into_iter()
        .map(String::from)
        .collect()
    };
    zones.sort();
    zones.dedup();
    let q = query.trim().to_lowercase();
    if !q.is_empty() {
        zones.retain(|z| z.to_lowercase().contains(&q));
    }
    zones.truncate(60);
    zones
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct StoredNotification {
    #[serde(default)]
    pub app_name: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub timestamp: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct StoredNotificationStore {
    #[serde(default)]
    items: Vec<StoredNotification>,
}

fn notifications_path() -> PathBuf {
    let base = std::env::var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into())).join(".config")
        });
    base.join("penumbra/notifications.json")
}

pub fn load_notifications() -> Vec<StoredNotification> {
    fs::read_to_string(notifications_path())
        .ok()
        .and_then(|s| serde_json::from_str::<StoredNotificationStore>(&s).ok())
        .map(|s| s.items)
        .unwrap_or_default()
}

pub fn clear_notifications() {
    let path = notifications_path();
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    if let Ok(json) = serde_json::to_string_pretty(&StoredNotificationStore::default()) {
        let _ = fs::write(path, json);
    }
}
