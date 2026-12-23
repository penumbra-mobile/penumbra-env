use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WidgetManifest {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub subtitle: String,
    #[serde(default = "default_cols")]
    pub cols: i32,
    #[serde(default = "default_rows")]
    pub rows: i32,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub exec: String,
    #[serde(default)]
    pub on_click: String,
}

fn default_cols() -> i32 {
    2
}
fn default_rows() -> i32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlacedWidget {
    pub id: String,
    pub provider_id: String,
    pub page: i32,
    pub x: i32,
    pub y: i32,
    pub cols: i32,
    pub rows: i32,
}

fn penumbra_config_dir() -> PathBuf {
    crate::config::get_layout_config_path()
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

pub fn widgets_layout_path() -> PathBuf {
    penumbra_config_dir().join("widgets_layout.json")
}

pub fn recent_apps_path() -> PathBuf {
    penumbra_config_dir().join("recent_apps.json")
}

pub fn builtin_templates() -> Vec<WidgetManifest> {
    vec![
        WidgetManifest {
            id: "builtin:clock".into(),
            title: "Clock & Date".into(),
            subtitle: "Live time and date".into(),
            cols: 4,
            rows: 1,
            kind: "clock".into(),
            exec: String::new(),
            on_click: "penumbra-clock".into(),
        },
        WidgetManifest {
            id: "builtin:battery".into(),
            title: "Battery & Power".into(),
            subtitle: "Charge level & status".into(),
            cols: 2,
            rows: 1,
            kind: "battery".into(),
            exec: String::new(),
            on_click: "penumbra-settings".into(),
        },
        WidgetManifest {
            id: "builtin:media".into(),
            title: "Now Playing".into(),
            subtitle: "MPRIS media status".into(),
            cols: 4,
            rows: 1,
            kind: "media".into(),
            exec: String::new(),
            on_click: String::new(),
        },
    ]
}

/// Discovers built-in widgets plus community/Linux app widget JSON manifests
/// from `~/.config/penumbra/widgets/*.json` and `/usr/share/penumbra/widgets/*.json`.
pub fn discover_widget_templates() -> Vec<WidgetManifest> {
    let mut out = builtin_templates();
    let dirs = [
        penumbra_config_dir().join("widgets"),
        PathBuf::from("/usr/share/penumbra/widgets"),
    ];
    for dir in dirs {
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.extension().and_then(|e| e.to_str()) == Some("json") {
                    if let Ok(raw) = fs::read_to_string(&p) {
                        if let Ok(mut m) = serde_json::from_str::<WidgetManifest>(&raw) {
                            if m.kind.is_empty() {
                                m.kind = "custom".into();
                            }
                            if !out.iter().any(|existing| existing.id == m.id) {
                                out.push(m);
                            }
                        }
                    }
                }
            }
        }
    }
    out
}

pub fn load_placed_widgets() -> Vec<PlacedWidget> {
    let p = widgets_layout_path();
    if let Ok(raw) = fs::read_to_string(&p) {
        if let Ok(list) = serde_json::from_str::<Vec<PlacedWidget>>(&raw) {
            return list;
        }
    }
    let defaults = vec![PlacedWidget {
        id: "w-default-clock".into(),
        provider_id: "builtin:clock".into(),
        page: 0,
        x: 0,
        y: 0,
        cols: 4,
        rows: 1,
    }];
    save_placed_widgets(&defaults);
    defaults
}

pub fn save_placed_widgets(items: &[PlacedWidget]) {
    let p = widgets_layout_path();
    if let Some(parent) = p.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(items) {
        let _ = crate::ipc::write_atomic(&p, &json);
    }
}

pub fn read_battery_summary() -> (String, String) {
    if let Ok(entries) = fs::read_dir("/sys/class/power_supply") {
        for entry in entries.flatten() {
            let p = entry.path();
            let typ = fs::read_to_string(p.join("type")).unwrap_or_default();
            if typ.trim() == "Battery" {
                let cap = fs::read_to_string(p.join("capacity"))
                    .unwrap_or_else(|_| "--".into())
                    .trim()
                    .to_string();
                let status = fs::read_to_string(p.join("status"))
                    .unwrap_or_else(|_| "Unknown".into())
                    .trim()
                    .to_string();
                return (format!("{cap}%"), status);
            }
        }
    }
    ("--%".into(), "Battery".into())
}

pub fn evaluate_widget_content(
    manifest: &WidgetManifest,
    time_str: &str,
    date_str: &str,
) -> (String, String, String) {
    match manifest.kind.as_str() {
        "clock" => ("Clock".into(), date_str.to_string(), time_str.to_string()),
        "battery" => {
            let (val, st) = read_battery_summary();
            ("Battery".into(), st, val)
        }
        "media" => ("Now Playing".into(), "Tap to open player".into(), String::new()),
        _ => {
            if !manifest.exec.is_empty() {
                if let Ok(out) = Command::new("sh").args(["-c", &manifest.exec]).output() {
                    if out.status.success() {
                        let txt = String::from_utf8_lossy(&out.stdout).trim().to_string();
                        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&txt) {
                            let title = v["title"]
                                .as_str()
                                .unwrap_or(&manifest.title)
                                .to_string();
                            let subtitle = v["subtitle"]
                                .as_str()
                                .unwrap_or(&manifest.subtitle)
                                .to_string();
                            let val = v["value"].as_str().unwrap_or("").to_string();
                            return (title, subtitle, val);
                        }
                        if !txt.is_empty() {
                            return (manifest.title.clone(), manifest.subtitle.clone(), txt);
                        }
                    }
                }
            }
            (
                manifest.title.clone(),
                manifest.subtitle.clone(),
                String::new(),
            )
        }
    }
}

pub fn load_recent_apps() -> Vec<String> {
    fs::read_to_string(recent_apps_path())
        .ok()
        .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
        .unwrap_or_default()
}

pub fn record_recent_app(app_id: &str) -> Vec<String> {
    let mut list = load_recent_apps();
    list.retain(|id| id != app_id);
    list.insert(0, app_id.to_string());
    list.truncate(4);
    let p = recent_apps_path();
    if let Some(parent) = p.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(&list) {
        let _ = crate::ipc::write_atomic(&p, &json);
    }
    list
}

/// Returns lowercased app name/id -> unread notification count from `notifications.json`.
pub fn load_notification_badges() -> HashMap<String, i32> {
    let store = crate::notifications::NotificationStore::load();
    let mut counts = HashMap::new();
    for item in store.items {
        let key = item.app.trim().to_lowercase();
        if !key.is_empty() {
            *counts.entry(key).or_insert(0) += 1;
        }
    }
    counts
}

pub fn badge_count_for(badges: &HashMap<String, i32>, app_id: &str, app_name: &str) -> i32 {
    let id_low = app_id.to_lowercase();
    let name_low = app_name.to_lowercase();
    let id_tail = id_low.rsplit('.').next().unwrap_or(&id_low);
    badges
        .get(&id_low)
        .or_else(|| badges.get(&name_low))
        .or_else(|| badges.get(id_tail))
        .copied()
        .unwrap_or(0)
}
