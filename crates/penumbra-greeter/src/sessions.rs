use std::fs;
use std::path::Path;

#[derive(Clone, Debug)]
pub struct WaylandSession {
    pub id: String,
    pub name: String,
    pub comment: String,
    pub exec: Vec<String>,
}

pub fn get_available_sessions() -> Vec<WaylandSession> {
    let mut sessions = Vec::new();
    let dir_path = Path::new("/usr/share/wayland-sessions");

    if dir_path.is_dir() {
        if let Ok(entries) = fs::read_dir(dir_path) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|ext| ext.to_str()) == Some("desktop") {
                    if let Ok(content) = fs::read_to_string(&path) {
                        let id = path
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or("unknown")
                            .to_string();

                        let mut name = id.clone();
                        let mut comment = String::new();
                        let mut exec_cmd = String::new();
                        let mut in_desktop_entry = false;

                        for line in content.lines() {
                            let line = line.trim();
                            if line.starts_with('[') && line.ends_with(']') {
                                in_desktop_entry = line == "[Desktop Entry]";
                                continue;
                            }
                            if !in_desktop_entry {
                                continue;
                            }

                            if let Some(val) = line.strip_prefix("Name=") {
                                name = val.trim().to_string();
                            } else if let Some(val) = line.strip_prefix("Comment=") {
                                comment = val.trim().to_string();
                            } else if let Some(val) = line.strip_prefix("Exec=") {
                                exec_cmd = val.trim().to_string();
                            }
                        }

                        if !exec_cmd.is_empty() {
                            let exec_parts = shlex_split(&exec_cmd);
                            sessions.push(WaylandSession {
                                id,
                                name,
                                comment,
                                exec: exec_parts,
                            });
                        }
                    }
                }
            }
        }
    }

    // Ensure deterministic ordering: GPU-accelerated Penumbra Mobile first,
    // explicit software fallback second, then other sessions alphabetically.
    sessions.sort_by(|a, b| {
        let rank = |id: &str| -> u8 {
            match id {
                "penumbra" => 0,
                "penumbra-software" => 1,
                _ => 2,
            }
        };
        rank(&a.id)
            .cmp(&rank(&b.id))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    if !sessions.iter().any(|s| s.id == "penumbra") {
        let default_penumbra = WaylandSession {
            id: "penumbra".to_string(),
            name: "Penumbra Mobile".to_string(),
            comment: "Adaptive Mobile Wayland Compositor".to_string(),
            exec: vec!["/usr/local/bin/penumbra-native-session".to_string()],
        };
        sessions.insert(0, default_penumbra);
    }

    sessions
}

fn greeter_state_file() -> std::path::PathBuf {
    let sys_dir = Path::new("/var/lib/penumbra-greeter");
    if sys_dir.is_dir() {
        return sys_dir.join("last_session");
    }
    if let Ok(state) = std::env::var("XDG_STATE_HOME") {
        if !state.is_empty() {
            return Path::new(&state).join("penumbra-greeter").join("last_session");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() {
            return Path::new(&home)
                .join(".local/state/penumbra-greeter/last_session");
        }
    }
    Path::new("/tmp/penumbra-greeter-last-session").to_path_buf()
}

pub fn load_last_session() -> Option<String> {
    let path = greeter_state_file();
    fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn save_last_session(session_id: &str) {
    let path = greeter_state_file();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(path, session_id);
}

fn shlex_split(input: &str) -> Vec<String> {
    // Simple command-line splitting handling basic spaces
    input
        .split_whitespace()
        .map(|s| s.to_string())
        .collect()
}
