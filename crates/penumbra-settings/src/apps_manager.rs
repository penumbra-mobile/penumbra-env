use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Debug)]
pub struct InstalledApp {
    pub desktop_id: String,
    pub name: String,
    pub summary: String,
    pub exec: String,
}

#[derive(Clone, Debug, Default)]
pub struct DefaultAppsInfo {
    pub browser: String,
    pub mail: String,
    pub files: String,
    pub terminal: String,
}

fn desktop_search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(home) = std::env::var("HOME") {
        dirs.push(PathBuf::from(&home).join(".local/share/applications"));
        dirs.push(PathBuf::from(home).join(".local/share/flatpak/exports/share/applications"));
    }
    dirs.push(PathBuf::from("/usr/local/share/applications"));
    dirs.push(PathBuf::from("/usr/share/applications"));
    dirs.push(PathBuf::from("/var/lib/flatpak/exports/share/applications"));
    dirs
}

fn parse_desktop_file(path: &Path) -> Option<InstalledApp> {
    let content = fs::read_to_string(path).ok()?;
    let mut in_entry = false;
    let mut name = None;
    let mut comment = None;
    let mut generic_name = None;
    let mut exec = None;
    let mut no_display = false;
    let mut hidden = false;
    let mut app_type = String::new();

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        match k.trim() {
            "Type" => app_type = v.trim().to_string(),
            "NoDisplay" => no_display = v.trim().eq_ignore_ascii_case("true"),
            "Hidden" => hidden = v.trim().eq_ignore_ascii_case("true"),
            "Name" if name.is_none() => name = Some(v.trim().to_string()),
            "Comment" if comment.is_none() => comment = Some(v.trim().to_string()),
            "GenericName" if generic_name.is_none() => generic_name = Some(v.trim().to_string()),
            "Exec" if exec.is_none() => exec = Some(v.trim().to_string()),
            _ => {}
        }
    }

    if app_type != "Application" || no_display || hidden {
        return None;
    }
    let name = name.filter(|s| !s.is_empty())?;
    let exec = exec.filter(|s| !s.is_empty())?;
    let desktop_id = path.file_name()?.to_string_lossy().to_string();
    let summary = comment
        .or(generic_name)
        .unwrap_or_else(|| desktop_id.trim_end_matches(".desktop").to_string());

    Some(InstalledApp {
        desktop_id,
        name,
        summary,
        exec,
    })
}

pub fn list_installed_apps() -> Vec<InstalledApp> {
    let mut apps = Vec::new();
    let mut seen = HashSet::new();

    for dir in desktop_search_dirs() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("desktop") {
                continue;
            }
            if let Some(app) = parse_desktop_file(&path) {
                if seen.insert(app.desktop_id.clone()) {
                    apps.push(app);
                }
            }
        }
    }

    apps.sort_by_key(|a| a.name.to_lowercase());
    apps
}

fn query_xdg_mime(mime: &str) -> String {
    let Ok(out) = Command::new("xdg-mime")
        .args(["query", "default", mime])
        .output()
    else {
        return "System default".to_string();
    };
    if !out.status.success() {
        return "Not set".to_string();
    }
    let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if raw.is_empty() {
        "Not set".to_string()
    } else {
        raw.trim_end_matches(".desktop").to_string()
    }
}

fn detect_default_terminal() -> String {
    for bin in ["foot", "ghostty", "kitty", "alacritty", "wezterm", "gnome-terminal"] {
        if Command::new("which")
            .arg(bin)
            .output()
            .is_ok_and(|o| o.status.success())
        {
            return bin.to_string();
        }
    }
    "System terminal".to_string()
}

pub fn query_default_apps() -> DefaultAppsInfo {
    DefaultAppsInfo {
        browser: query_xdg_mime("x-scheme-handler/https"),
        mail: query_xdg_mime("x-scheme-handler/mailto"),
        files: query_xdg_mime("inode/directory"),
        terminal: detect_default_terminal(),
    }
}

pub fn launch_app(exec_line: &str) {
    let cleaned: String = exec_line
        .split_whitespace()
        .filter(|tok| !tok.starts_with('%'))
        .collect::<Vec<_>>()
        .join(" ");
    if cleaned.is_empty() {
        return;
    }
    let _ = Command::new("sh").args(["-c", &cleaned]).spawn();
}
