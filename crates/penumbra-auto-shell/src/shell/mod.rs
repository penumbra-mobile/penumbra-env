use std::path::PathBuf;

/// Installed XDG desktop application entry for the automotive app grid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledApp {
    pub name: String,
    pub exec: String,
    pub badge: String,
}

/// Scans standard XDG application directories (`/usr/share/applications` and
/// `~/.local/share/applications`) for launchable `.desktop` entries.
pub fn scan_installed_apps() -> Vec<InstalledApp> {
    let mut dirs = vec![PathBuf::from("/usr/share/applications")];
    if let Ok(home) = std::env::var("HOME") {
        dirs.push(PathBuf::from(home).join(".local/share/applications"));
    }

    let mut apps = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
                continue;
            }
            if let Ok(content) = std::fs::read_to_string(&path) {
                if let Some(app) = parse_desktop_entry(&content) {
                    apps.push(app);
                }
            }
        }
    }
    apps.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    apps
}

fn parse_desktop_entry(content: &str) -> Option<InstalledApp> {
    let mut in_desktop_entry = false;
    let mut name = None;
    let mut exec = None;
    let mut no_display = false;

    for line in content.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_desktop_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_desktop_entry || line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(val) = line.strip_prefix("Name=") {
            if name.is_none() {
                name = Some(val.to_string());
            }
        } else if let Some(val) = line.strip_prefix("Exec=") {
            // Strip freedesktop field codes (%u, %U, %f, %F, etc.)
            let cleaned: String = val
                .split_whitespace()
                .filter(|tok| !tok.starts_with('%'))
                .collect::<Vec<_>>()
                .join(" ");
            exec = Some(cleaned);
        } else if line == "NoDisplay=true" || line == "Hidden=true" {
            no_display = true;
        }
    }

    if no_display {
        return None;
    }

    let name = name?;
    let exec = exec?;
    let badge = name
        .chars()
        .next()
        .unwrap_or('A')
        .to_uppercase()
        .to_string();

    Some(InstalledApp { name, exec, badge })
}
