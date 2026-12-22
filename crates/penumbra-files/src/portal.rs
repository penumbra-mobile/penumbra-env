use std::collections::HashMap;
use std::process::Command;
use tracing::{error, info};
use zbus::zvariant::{ObjectPath, OwnedValue, Value};

pub struct PenumbraFileChooserPortal;

fn extract_str(options: &HashMap<String, OwnedValue>, key: &str) -> Option<String> {
    options.get(key).and_then(|v| match &**v {
        Value::Str(s) => Some(s.to_string()),
        Value::Array(arr) => {
            // Byte-string (ay) path options in xdg-desktop-portal (e.g. current_folder)
            let bytes: Vec<u8> = arr
                .iter()
                .filter_map(|el| match el {
                    Value::U8(b) => Some(*b),
                    _ => None,
                })
                .collect();
            let trimmed = bytes.split(|&b| b == 0).next().unwrap_or(&bytes);
            String::from_utf8(trimmed.to_vec()).ok()
        }
        _ => None,
    })
}

fn extract_bool(options: &HashMap<String, OwnedValue>, key: &str) -> bool {
    options
        .get(key)
        .and_then(|v| match &**v {
            Value::Bool(b) => Some(*b),
            _ => None,
        })
        .unwrap_or(false)
}

async fn run_chooser_process(
    mode: &str,
    title: &str,
    initial_dir: Option<String>,
    initial_name: Option<String>,
) -> (u32, HashMap<String, OwnedValue>) {
    let exe = std::env::current_exe().unwrap_or_else(|_| "penumbra-files".into());
    let mut cmd = Command::new(exe);
    if std::env::var_os("SLINT_BACKEND").is_none() {
        cmd.env("SLINT_BACKEND", "winit-software");
    }
    cmd.arg("--chooser").arg(mode).arg("--title").arg(title);
    if let Some(dir) = initial_dir {
        if !dir.is_empty() {
            cmd.arg(dir);
        }
    }
    if let Some(name) = initial_name {
        if !name.is_empty() {
            cmd.arg("--default-name").arg(name);
        }
    }

    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let _ = tx.send(cmd.output());
    });
    let result = rx.await;
    match result {
        Ok(Ok(out)) if out.status.success() => {
            let uris: Vec<String> = String::from_utf8_lossy(&out.stdout)
                .lines()
                .map(|l| l.trim())
                .filter(|l| !l.is_empty())
                .map(|p| {
                    if p.starts_with("file://") {
                        p.to_string()
                    } else {
                        format!("file://{}", p)
                    }
                })
                .collect();
            if uris.is_empty() {
                return (1, HashMap::new());
            }
            let mut map = HashMap::new();
            if let Ok(val) = OwnedValue::try_from(Value::from(uris)) {
                map.insert("uris".to_string(), val);
            }
            (0, map)
        }
        Ok(Ok(_)) => (1, HashMap::new()),
        Ok(Err(e)) => {
            error!("Failed to spawn chooser UI: {}", e);
            (2, HashMap::new())
        }
        Err(e) => {
            error!("Chooser task join error: {}", e);
            (2, HashMap::new())
        }
    }
}

#[zbus::interface(name = "org.freedesktop.impl.portal.FileChooser")]
impl PenumbraFileChooserPortal {
    async fn open_file(
        &self,
        _handle: ObjectPath<'_>,
        _app_id: &str,
        _parent_window: &str,
        title: &str,
        options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let dir_mode = extract_bool(&options, "directory");
        let mode = if dir_mode { "folder" } else { "open" };
        let initial_dir = extract_str(&options, "current_folder");
        run_chooser_process(mode, title, initial_dir, None).await
    }

    async fn save_file(
        &self,
        _handle: ObjectPath<'_>,
        _app_id: &str,
        _parent_window: &str,
        title: &str,
        options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let initial_dir = extract_str(&options, "current_folder");
        let initial_name = extract_str(&options, "current_name");
        run_chooser_process("save", title, initial_dir, initial_name).await
    }

    async fn save_files(
        &self,
        _handle: ObjectPath<'_>,
        _app_id: &str,
        _parent_window: &str,
        title: &str,
        options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let initial_dir = extract_str(&options, "current_folder");
        run_chooser_process("folder", title, initial_dir, None).await
    }
}

/// FreeDesktop `org.freedesktop.impl.portal.Settings` backend exposing Penumbra's
/// `color-scheme` and dynamic Monet `accent-color` under `org.freedesktop.appearance`.
struct PenumbraSettingsPortal;

fn appearance_color_scheme() -> u32 {
    if penumbra_services::color_scheme::read_system_dark_mode() {
        1 // PreferDark
    } else {
        2 // PreferLight
    }
}

fn appearance_accent_color() -> (f64, f64, f64) {
    let path = penumbra_services::MonetPalette::default_ipc_path();
    let palette = penumbra_services::MonetPalette::load_from_ipc_path(&path)
        .unwrap_or_else(|_| penumbra_services::MonetPalette::default_dark());
    let [r, g, b] = palette.seed_rgb;
    (r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0)
}

#[zbus::interface(name = "org.freedesktop.impl.portal.Settings")]
impl PenumbraSettingsPortal {
    async fn read_all(
        &self,
        namespaces: Vec<String>,
    ) -> HashMap<String, HashMap<String, OwnedValue>> {
        let mut out = HashMap::new();
        let wants_appearance = namespaces.is_empty()
            || namespaces
                .iter()
                .any(|n| n == "org.freedesktop.appearance" || n == "org.freedesktop.*");
        if wants_appearance {
            let mut map = HashMap::new();
            if let Ok(v) = OwnedValue::try_from(zbus::zvariant::Value::U32(appearance_color_scheme())) {
                map.insert("color-scheme".to_string(), v);
            }
            if let Ok(v) = OwnedValue::try_from(zbus::zvariant::Value::from(appearance_accent_color())) {
                map.insert("accent-color".to_string(), v);
            }
            out.insert("org.freedesktop.appearance".to_string(), map);
        }
        out
    }

    async fn read_one(&self, namespace: &str, key: &str) -> zbus::fdo::Result<OwnedValue> {
        if namespace == "org.freedesktop.appearance" {
            match key {
                "color-scheme" => {
                    return OwnedValue::try_from(zbus::zvariant::Value::U32(appearance_color_scheme()))
                        .map_err(|e| zbus::fdo::Error::Failed(e.to_string()));
                }
                "accent-color" => {
                    return OwnedValue::try_from(zbus::zvariant::Value::from(appearance_accent_color()))
                        .map_err(|e| zbus::fdo::Error::Failed(e.to_string()));
                }
                _ => {}
            }
        }
        Err(zbus::fdo::Error::Failed(format!("Setting not found: {namespace}.{key}")))
    }

    async fn read(&self, namespace: &str, key: &str) -> zbus::fdo::Result<OwnedValue> {
        self.read_one(namespace, key).await
    }
}

pub async fn run_portal_daemon() -> Result<(), Box<dyn std::error::Error>> {
    let conn = zbus::connection::Builder::session()?
        .name("org.freedesktop.impl.portal.desktop.penumbra")?
        .serve_at("/org/freedesktop/portal/desktop", PenumbraFileChooserPortal)?
        .serve_at("/org/freedesktop/portal/desktop", PenumbraSettingsPortal)?
        .build()
        .await?;

    info!("Penumbra FileChooser & Settings portal listening on org.freedesktop.impl.portal.desktop.penumbra");
    let _ = conn;
    std::future::pending::<()>().await;
    Ok(())
}
