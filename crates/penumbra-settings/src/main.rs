//! # Penumbra Settings Binary
//!
//! A standalone Material 3 Expressive settings application for the Penumbra Mobile Desktop Environment.
//!
//! ## Architecture Overview
//! * **UI Framework:** Slint declarative UI compiled via `slint_build` and executed on the main thread
//!   via `i-slint-backend-winit`.
//! * **Single-Instance Enforcement:** Claims the session D-Bus bus name `org.penumbra.Settings`.
//!   If an instance is already running, secondary launches route the target page via D-Bus IPC
//!   and terminate immediately without spawning redundant windows.
//! * **Hardware Daemons:** Communicates with standard Linux system services (NetworkManager, BlueZ,
//!   UPower) via asynchronous `zbus` proxies.
//!
//! ## Command-Line Usage
//! ```bash
//! # Launch root settings directory
//! penumbra-settings
//!
//! # Direct deep-link navigation to the Wi-Fi management subpage
//! penumbra-settings --page wifi
//!
//! # Direct deep-link navigation to Bluetooth accessories
//! penumbra-settings --page bluetooth
//! ```

mod app;
mod apps_manager;
mod dbus;
pub mod esim;
pub mod keyboard_backend;
mod routes;
mod search;
mod system_extra;
mod system_info;
mod wallpaper;

use std::str::FromStr;
use std::sync::Arc;
use clap::Parser;
use slint::ComponentHandle;
use tracing::{info, Level};
use tracing_subscriber::FmtSubscriber;

use crate::dbus::{BluetoothBackend, NetworkBackend, PowerBackend};
use crate::routes::Page;

slint::include_modules!();

/// Command-line arguments for the `penumbra-settings` application.
#[derive(Parser, Debug)]
#[command(name = "penumbra-settings", about = "Penumbra Mobile Settings")]
struct Args {
    /// Target subpage to open directly upon launch.
    ///
    /// Available options: `"main"`, `"wifi"`, `"bluetooth"`, `"display"`, `"battery"`, `"sound"`, `"about"`.
    /// Also accepts common aliases such as `"internet"`, `"bt"`, `"screen"`, `"power"`.
    #[arg(short, long, default_value = "main")]
    page: String,
}

/// Application entry point.
///
/// # Errors
/// Returns an error if Tokio runtime construction fails or the Slint event loop terminates abnormally.
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let subscriber = FmtSubscriber::builder()
        .with_max_level(Level::INFO)
        .finish();
    let _ = tracing::subscriber::set_global_default(subscriber);

    let args = Args::parse();
    let initial_page = Page::from_str(&args.page).unwrap_or(Page::Main);
    info!("Starting penumbra-settings with target page: {initial_page}");

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    // Single-Instance Check via D-Bus:
    // If an instance is already running, route the requested page to it and exit cleanly.
    let already_running = rt.block_on(async {
        dbus::try_activate_existing(initial_page.as_str()).await
    });

    if already_running {
        info!("Successfully routed page to running Settings instance. Exiting secondary process.");
        return Ok(());
    }

    // Primary Instance Setup:
    // Claim org.penumbra.Settings on the user session bus and listen for incoming runtime activations.
    let (page_tx, mut page_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let _dbus_conn = rt.block_on(async { dbus::start_service(page_tx).await });

    // Initialize Hardware Backends
    let (net_backend, bt_backend, power_backend) = rt.block_on(async {
        (
            Arc::new(NetworkBackend::new().await),
            Arc::new(BluetoothBackend::new().await),
            Arc::new(PowerBackend::new().await),
        )
    });

    // Instantiate Slint SettingsWindow
    let window = SettingsWindow::new()?;
    window.window().set_size(slint::LogicalSize::new(412.0, 841.0));
    let ui_weak = window.as_weak();

    // Set initial page from CLI argument
    window.set_active_page(initial_page.as_str().into());
    let dark_mode = penumbra_services::color_scheme::read_system_dark_mode();
    window.set_dark_theme(dark_mode);
    window.global::<Theme>().set_dark_mode(dark_mode);

    // Connect App Controller & Hardware Reactivity
    app::setup_app(
        &window,
        net_backend,
        bt_backend,
        power_backend,
        rt.handle().clone(),
    );

    // Wireless Displays scan (mDNS via avahi-browse)
    let scan_weak = ui_weak.clone();
    window.on_scan_wireless_displays(move || {
        if let Some(w) = scan_weak.upgrade() {
            w.set_wireless_scanning(true);
        }
        let weak = scan_weak.clone();
        std::thread::spawn(move || {
            let mut sinks = Vec::new();
            if let Ok(out) = std::process::Command::new("avahi-browse")
                .args(["-rtpk", "_googlecast._tcp"])
                .output()
            {
                let stdout = String::from_utf8_lossy(&out.stdout);
                for line in stdout.lines() {
                    // Format: =;iface;IPv4;Name;_googlecast._tcp;local;host;ip;port;txt
                    let parts: Vec<&str> = line.split(';').collect();
                    if parts.first() == Some(&"=") && parts.len() >= 9 {
                        let name = parts[3].to_string();
                        let ip = parts[7].to_string();
                        let port = parts[8].to_string();
                        sinks.push(WirelessDisplaySink {
                            id: format!("{ip}:{port}").into(),
                            name: name.into(),
                            protocol: "Chromecast".into(),
                            address: format!("{ip}:{port}").into(),
                            attached: false,
                        });
                    }
                }
            }
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(w) = weak.upgrade() {
                    w.set_wireless_sinks(std::rc::Rc::new(slint::VecModel::from(sinks)).into());
                    w.set_wireless_scanning(false);
                }
            });
        });
    });

    // Car Projection UDS control (/run/penumbra-auto-shell.sock)
    window.on_car_projection_toggle(|mode, transport| {
        let mode_str = mode.to_string();
        let transport_str = transport.to_string();
        std::thread::spawn(move || {
            use std::io::Write;
            if let Ok(mut sock) = std::os::unix::net::UnixStream::connect("/run/penumbra-auto-shell.sock") {
                let _ = writeln!(sock, r#"{{"cmd":"set-mode","mode":{{"protocol":"{mode_str}"}}}}"#);
                let _ = writeln!(sock, r#"{{"cmd":"set-transport","transport":"{transport_str}"}}"#);
                let _ = writeln!(sock, r#"{{"cmd":"connect"}}"#);
            }
        });
    });

    // Dark / Light mode toggle is handled in app::setup_app

    // Dock background visibility toggle
    window.on_toggle_dock_background(|show| {
        if let Ok(home) = std::env::var("HOME") {
            let dir = std::path::PathBuf::from(home).join(".config/penumbra");
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::fs::write(dir.join("dock-background"), if show { "1" } else { "0" });
        }
    });

    // Handle runtime D-Bus activation requests from subsequent CLI launches or quick settings
    let weak = ui_weak.clone();
    rt.spawn(async move {
        while let Some(requested_page_str) = page_rx.recv().await {
            info!("Received runtime activation to navigate to '{requested_page_str}'");
            let page = Page::from_str(&requested_page_str).unwrap_or(Page::Main);
            let w = weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = w.upgrade() {
                    ui.set_active_page(page.as_str().into());
                    let _ = ui.window().show();
                }
            });
        }
    });

    info!("Entering Penumbra Settings UI event loop");
    window.run()?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::Model;

    #[test]
    fn test_window_geometry_and_displays_model() {
        let Ok(window) = SettingsWindow::new() else {
            // In headless/CI environments where Winit cannot acquire a display connection, skip gracefully
            eprintln!("Skipping GUI window test: No display backend available in test environment");
            return;
        };

        // Mobile phone geometry test (< 720px)
        window.window().set_size(slint::LogicalSize::new(412.0, 841.0));
        assert!(window.window().size().width < 720);

        // Desktop external display geometry test (>= 720px)
        window.window().set_size(slint::LogicalSize::new(960.0, 680.0));
        assert!(window.window().size().width >= 720);

        // Displays model binding test
        let displays = vec![
            DisplayItemData {
                id: "DSI-1".into(),
                name: "Phone".into(),
                connector: "DSI-1".into(),
                width: 1080,
                height: 2340,
                refresh_rate: 60,
                scale_pct: 262,
                pos_x: 0,
                pos_y: 0,
                is_primary: true,
                enabled: true,
            },
            DisplayItemData {
                id: "DP-1".into(),
                name: "TV Monitor".into(),
                connector: "DP-1".into(),
                width: 1920,
                height: 1080,
                refresh_rate: 60,
                scale_pct: 100,
                pos_x: 1080,
                pos_y: 0,
                is_primary: false,
                enabled: true,
            },
        ];
        window.set_displays(slint::ModelRc::from(std::rc::Rc::new(slint::VecModel::from(displays))));
        assert_eq!(window.get_displays().row_count(), 2);
    }
}
