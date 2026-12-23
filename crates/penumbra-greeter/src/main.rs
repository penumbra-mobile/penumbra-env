mod buttons;
mod connectivity;
mod greetd;
mod power;
mod sessions;
mod users;

use clap::Parser;
use std::env;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use tracing::{info, Level};
use tracing_subscriber::FmtSubscriber;

slint::include_modules!();

#[derive(Parser, Debug)]
#[command(
    name = "penumbra-greeter",
    about = "Penumbra's mobile-first greetd login frontend",
    version
)]
struct CliArgs {
    /// Run in test/mock mode without requiring a greetd daemon socket
    #[arg(long, default_value_t = false)]
    test: bool,
}

fn read_battery_percentage() -> Option<i32> {
    let power_supply = Path::new("/sys/class/power_supply");
    if let Ok(entries) = fs::read_dir(power_supply) {
        for entry in entries.flatten() {
            let path = entry.path();
            // Check if power supply is a battery (either type=Battery or known battery/gauge controller)
            let is_battery = fs::read_to_string(path.join("type"))
                .map(|t| t.trim().eq_ignore_ascii_case("Battery"))
                .unwrap_or(false);

            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if is_battery || name.contains("battery") || name.contains("qg") || name.contains("bms") || name.contains("BAT") {
                let cap_file = path.join("capacity");
                if let Ok(content) = fs::read_to_string(cap_file) {
                    if let Ok(val) = content.trim().parse::<i32>() {
                        return Some(val);
                    }
                }
            }
        }
    }
    None
}

fn is_wifi_connected() -> bool {
    let net = Path::new("/sys/class/net");
    if let Ok(entries) = fs::read_dir(net) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("wl") {
                let carrier = fs::read_to_string(entry.path().join("carrier"))
                    .map(|c| c.trim() == "1")
                    .unwrap_or(false);
                let operstate = fs::read_to_string(entry.path().join("operstate"))
                    .map(|s| s.trim() == "up")
                    .unwrap_or(false);
                if carrier || operstate {
                    return true;
                }
            }
        }
    }
    false
}

fn detect_and_apply_network_timezone() {
    thread::spawn(|| {
        let mut detected_tz: Option<String> = None;

        // 1. Try detecting from Modem MCC (Mobile Country Code) via mmcli
        if let Ok(output) = std::process::Command::new("mmcli")
            .args(["-m", "any"])
            .output()
        {
            let text = String::from_utf8_lossy(&output.stdout);
            for line in text.lines() {
                if line.contains("operator id") {
                    let id = line.split(':').nth(1).unwrap_or("").trim();
                    if id.len() >= 3 {
                        let mcc = &id[..3];
                        match mcc {
                            "226" => detected_tz = Some("Europe/Bucharest".into()),
                            "262" => detected_tz = Some("Europe/Berlin".into()),
                            "208" => detected_tz = Some("Europe/Paris".into()),
                            "234" | "235" => detected_tz = Some("Europe/London".into()),
                            "222" => detected_tz = Some("Europe/Rome".into()),
                            "214" => detected_tz = Some("Europe/Madrid".into()),
                            "204" => detected_tz = Some("Europe/Amsterdam".into()),
                            "206" => detected_tz = Some("Europe/Brussels".into()),
                            "260" => detected_tz = Some("Europe/Warsaw".into()),
                            "216" => detected_tz = Some("Europe/Budapest".into()),
                            "284" => detected_tz = Some("Europe/Sofia".into()),
                            "202" => detected_tz = Some("Europe/Athens".into()),
                            _ => {}
                        }
                    }
                    if detected_tz.is_some() {
                        break;
                    }
                }
            }
        }

        // 2. Query IP geolocation via wget (works over WiFi and cellular data)
        if detected_tz.is_none() {
            if let Ok(output) = std::process::Command::new("wget")
                .args(["-qO-", "http://ip-api.com/json"])
                .output()
            {
                let text = String::from_utf8_lossy(&output.stdout);
                if let Some(pos) = text.find("\"timezone\":\"") {
                    let rest = &text[pos + 12..];
                    if let Some(end) = rest.find('"') {
                        let tz = &rest[..end];
                        if !tz.is_empty() {
                            detected_tz = Some(tz.to_string());
                        }
                    }
                }
            }
        }

        // 3. If a timezone was discovered, update system timezone
        if let Some(tz) = detected_tz {
            info!("Detected local timezone from modem/network: {}", tz);
            let _ = std::process::Command::new("timedatectl")
                .args(["set-timezone", &tz])
                .status();
            let zoneinfo = format!("/usr/share/zoneinfo/{}", tz);
            if Path::new(&zoneinfo).exists() {
                let _ = std::fs::remove_file("/etc/localtime");
                let _ = std::os::unix::fs::symlink(&zoneinfo, "/etc/localtime");
            }
        }
    });
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = CliArgs::parse();

    let subscriber = FmtSubscriber::builder()
        .with_max_level(Level::DEBUG)
        .finish();
    let _ = tracing::subscriber::set_global_default(subscriber);

    info!("Starting Penumbra Greeter (test mode: {})", args.test);

    // Auto-detect and sync local timezone in background
    detect_and_apply_network_timezone();

    // Enumerate users and sessions
    let available_users = users::get_available_users();
    let available_sessions = sessions::get_available_sessions();

    info!(
        "Discovered {} user(s), {} session(s)",
        available_users.len(),
        available_sessions.len()
    );

    let lang = penumbra_services::i18n::active_lang_code();
    let _ = slint::select_bundled_translation(if lang == "en" { "" } else { &lang });

    // Initialize Slint UI
    let ui = GreeterWindow::new()?;

    // Populate Users Model
    let user_models: Vec<UserInfo> = available_users
        .iter()
        .map(|u| UserInfo {
            username: u.username.clone().into(),
            display_name: u.display_name.clone().into(),
            uid: u.uid,
        })
        .collect();
    ui.set_users(slint::ModelRc::new(slint::VecModel::from(user_models)));

    if let Some(first_user) = available_users.first() {
        ui.set_current_username(first_user.username.clone().into());
        ui.set_current_display_name(first_user.display_name.clone().into());
        ui.set_selected_user_index(0);
    }

    // Populate Sessions Model
    let session_models: Vec<SessionInfo> = available_sessions
        .iter()
        .map(|s| SessionInfo {
            id: s.id.clone().into(),
            name: s.name.clone().into(),
            comment: s.comment.clone().into(),
        })
        .collect();
    ui.set_sessions(slint::ModelRc::new(slint::VecModel::from(session_models)));

    let initial_idx = sessions::load_last_session()
        .and_then(|last_id| available_sessions.iter().position(|s| s.id == last_id))
        .unwrap_or(0);
    if let Some(sess) = available_sessions.get(initial_idx) {
        ui.set_current_session_name(sess.name.clone().into());
        ui.set_selected_session_index(initial_idx as i32);
    }

    // Dynamic wallpaper resolution
    for candidate in &[
        "/usr/share/penumbra/assets/wallpaper_hires.jpg",
        "/usr/share/penumbra/assets/wallpaper.jpg",
        "assets/wallpaper_hires.jpg",
        "assets/wallpaper.jpg",
    ] {
        if Path::new(candidate).exists() {
            if let Ok(img) = slint::Image::load_from_path(Path::new(candidate)) {
                info!("Loaded wallpaper from {}", candidate);
                ui.set_background_image(img);
                break;
            }
        }
    }

    // Update initial time and status
    let now = chrono::Local::now();
    let cur_lang = penumbra_services::i18n::active_lang_code();
    ui.set_time_text(now.format("%H:%M").to_string().into());
    ui.set_date_text(
        penumbra_services::i18n::format_system_date(
            chrono::Datelike::year(&now),
            chrono::Datelike::month(&now) as usize,
            chrono::Datelike::day(&now),
            chrono::Datelike::weekday(&now).num_days_from_monday() as usize,
            true,
            &cur_lang,
        )
        .into(),
    );

    if let Some(bat) = read_battery_percentage() {
        ui.set_battery_text(format!("{}%", bat).into());
        ui.set_has_battery(true);
    } else {
        ui.set_battery_text("".into());
        ui.set_has_battery(false);
    }
    ui.set_has_wifi(is_wifi_connected());
    let (wifi_en, wifi_ssid) = connectivity::get_wifi_status();
    ui.set_wifi_enabled(wifi_en);
    ui.set_wifi_ssid(wifi_ssid.into());
    ui.set_bt_enabled(connectivity::is_bluetooth_powered());
    ui.set_has_hardware_keyboard(buttons::has_hardware_keyboard());

    // Setup periodic timer for Clock and Telemetry (every 1 second)
    let ui_weak = ui.as_weak();
    let clock_timer = slint::Timer::default();
    clock_timer.start(
        slint::TimerMode::Repeated,
        Duration::from_secs(1),
        move || {
            if let Some(ui) = ui_weak.upgrade() {
                let now = chrono::Local::now();
                let cur_lang = penumbra_services::i18n::active_lang_code();
                ui.set_time_text(now.format("%H:%M").to_string().into());
                ui.set_date_text(
                    penumbra_services::i18n::format_system_date(
                        chrono::Datelike::year(&now),
                        chrono::Datelike::month(&now) as usize,
                        chrono::Datelike::day(&now),
                        chrono::Datelike::weekday(&now).num_days_from_monday() as usize,
                        true,
                        &cur_lang,
                    )
                    .into(),
                );

                if let Some(bat) = read_battery_percentage() {
                    ui.set_battery_text(format!("{}%", bat).into());
                    ui.set_has_battery(true);
                } else {
                    ui.set_has_battery(false);
                }
                ui.set_has_wifi(is_wifi_connected());
                ui.set_bt_enabled(connectivity::is_bluetooth_powered());
                let has_hw_kb = buttons::has_hardware_keyboard();
                if has_hw_kb && !ui.get_has_hardware_keyboard() {
                    ui.set_is_keyboard_visible(false);
                }
                ui.set_has_hardware_keyboard(has_hw_kb);
            }
        },
    );

    // Hardware physical buttons listener (Power, Vol Up, Vol Down)
    ui.set_volume_level(buttons::get_initial_volume());
    ui.set_brightness_level(buttons::get_brightness_ratio());
    buttons::start_button_listener(ui.as_weak());

    ui.on_brightness_changed(|ratio| {
        buttons::set_brightness_ratio(ratio);
    });
    ui.on_volume_changed(|pct| {
        buttons::set_volume_pct(pct);
    });
    ui.on_blank_screen_requested(|| {
        buttons::blank_screen();
    });

    // Connectivity: Wi-Fi & Bluetooth in Quick Settings
    let refresh_wifi = {
        let ui_weak = ui.as_weak();
        move || {
            let ui_weak = ui_weak.clone();
            thread::spawn(move || {
                let (en, ssid) = connectivity::get_wifi_status();
                let nets = if en { connectivity::scan_wifi_networks() } else { Vec::new() };
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_weak.upgrade() {
                        ui.set_wifi_enabled(en);
                        ui.set_wifi_ssid(ssid.into());
                        let items: Vec<WifiNetworkItem> = nets
                            .into_iter()
                            .map(|n| WifiNetworkItem {
                                ssid: n.ssid.into(),
                                signal: n.signal,
                                secured: n.secured,
                                connected: n.connected,
                            })
                            .collect();
                        ui.set_wifi_networks(slint::ModelRc::new(slint::VecModel::from(items)));
                    }
                });
            });
        }
    };

    let refresh_bt = {
        let ui_weak = ui.as_weak();
        move || {
            let ui_weak = ui_weak.clone();
            thread::spawn(move || {
                let en = connectivity::is_bluetooth_powered();
                let devs = if en { connectivity::list_bluetooth_devices() } else { Vec::new() };
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_weak.upgrade() {
                        ui.set_bt_enabled(en);
                        let items: Vec<BtDeviceItem> = devs
                            .into_iter()
                            .map(|d| BtDeviceItem {
                                address: d.address.into(),
                                name: d.name.into(),
                                connected: d.connected,
                                paired: d.paired,
                            })
                            .collect();
                        ui.set_bt_devices(slint::ModelRc::new(slint::VecModel::from(items)));
                    }
                });
            });
        }
    };

    {
        let refresh = refresh_wifi.clone();
        ui.on_wifi_refresh_requested(move || refresh());
    }
    {
        let refresh = refresh_wifi.clone();
        let ui_weak = ui.as_weak();
        ui.on_wifi_toggled(move |en| {
            let refresh = refresh.clone();
            let ui_weak = ui_weak.clone();
            thread::spawn(move || {
                connectivity::set_wifi_enabled(en);
                thread::sleep(Duration::from_millis(300));
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_weak.upgrade() {
                        ui.set_wifi_enabled(en);
                    }
                    refresh();
                });
            });
        });
    }
    {
        let refresh = refresh_wifi.clone();
        let ui_weak = ui.as_weak();
        ui.on_wifi_connect_requested(move |ssid, pass| {
            let ssid = ssid.to_string();
            let pass = pass.to_string();
            let refresh = refresh.clone();
            let ui_weak = ui_weak.clone();
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_net_status_msg(format!("Connecting to {}...", ssid).into());
            }
            thread::spawn(move || {
                let res = connectivity::connect_wifi(&ssid, Some(&pass));
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_weak.upgrade() {
                        match res {
                            Ok(()) => ui.set_net_status_msg(format!("Connected to {}", ssid).into()),
                            Err(e) => ui.set_net_status_msg(e.into()),
                        }
                    }
                    refresh();
                });
            });
        });
    }
    {
        let refresh = refresh_bt.clone();
        ui.on_bt_refresh_requested(move || refresh());
    }
    {
        let refresh = refresh_bt.clone();
        let ui_weak = ui.as_weak();
        ui.on_bt_toggled(move |en| {
            let refresh = refresh.clone();
            let ui_weak = ui_weak.clone();
            thread::spawn(move || {
                connectivity::set_bluetooth_powered(en);
                thread::sleep(Duration::from_millis(300));
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_weak.upgrade() {
                        ui.set_bt_enabled(en);
                    }
                    refresh();
                });
            });
        });
    }
    {
        let refresh = refresh_bt.clone();
        let ui_weak = ui.as_weak();
        ui.on_bt_device_toggled(move |addr, connect| {
            let addr = addr.to_string();
            let refresh = refresh.clone();
            let ui_weak = ui_weak.clone();
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_net_status_msg(if connect { "Connecting..." } else { "Disconnecting..." }.into());
            }
            thread::spawn(move || {
                let res = connectivity::toggle_bluetooth_device(&addr, connect);
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_weak.upgrade() {
                        match res {
                            Ok(()) => ui.set_net_status_msg("".into()),
                            Err(e) => ui.set_net_status_msg(e.into()),
                        }
                    }
                    refresh();
                });
            });
        });
    }

    // Callbacks
    // 1. Backspace from virtual keyboard
    let ui_weak = ui.as_weak();
    ui.on_backspace_requested(move || {
        if let Some(ui) = ui_weak.upgrade() {
            if ui.get_focused_field() == "username" {
                let mut u = ui.get_current_username().to_string();
                u.pop();
                ui.set_current_username(u.into());
            } else {
                let mut pw = ui.get_password_input().to_string();
                pw.pop();
                ui.set_password_input(pw.into());
                ui.set_error_message("".into());
            }
        }
    });

    // 2. User selection
    let ui_weak = ui.as_weak();
    let users_for_select = available_users.clone();
    ui.on_user_selected(move |idx| {
        if let Some(ui) = ui_weak.upgrade() {
            if let Some(user) = users_for_select.get(idx as usize) {
                ui.set_selected_user_index(idx);
                ui.set_current_username(user.username.clone().into());
                ui.set_current_display_name(user.display_name.clone().into());
                ui.set_password_input("".into());
                ui.set_error_message("".into());
            }
        }
    });

    // 3. Session selection
    let ui_weak = ui.as_weak();
    let sess_for_select = available_sessions.clone();
    ui.on_session_selected(move |idx| {
        if let Some(ui) = ui_weak.upgrade() {
            if let Some(sess) = sess_for_select.get(idx as usize) {
                ui.set_selected_session_index(idx);
                ui.set_current_session_name(sess.name.clone().into());
                sessions::save_last_session(&sess.id);
            }
        }
    });

    // 4. Power actions
    ui.on_poweroff_requested(|| {
        power::poweroff();
    });
    ui.on_reboot_requested(|| {
        power::reboot();
    });
    ui.on_suspend_requested(|| {
        power::suspend();
    });

    // 5. Login action
    let ui_weak = ui.as_weak();
    let sessions_for_login = Arc::new(Mutex::new(available_sessions));
    let test_mode = args.test;

    ui.on_login_requested(move |username, password| {
        let ui_handle = match ui_weak.upgrade() {
            Some(u) => u,
            None => return,
        };

        ui_handle.set_is_authenticating(true);
        ui_handle.set_error_message("".into());

        let username = username.to_string();
        let password = password.to_string();
        let selected_sess_idx = ui_handle.get_selected_session_index() as usize;

        let (sess_id, sess_cmd) = {
            let sessions = sessions_for_login.lock().unwrap();
            sessions
                .get(selected_sess_idx)
                .map(|s| (s.id.clone(), s.exec.clone()))
                .unwrap_or_else(|| {
                    (
                        "penumbra".to_string(),
                        vec!["/usr/local/bin/penumbra-session".to_string()],
                    )
                })
        };
        sessions::save_last_session(&sess_id);

        let ui_for_thread = ui_weak.clone();
        let greetd_sock = env::var("GREETD_SOCK").ok();

        thread::spawn(move || {
            let result = greetd::authenticate_and_start(
                greetd_sock.as_deref(),
                &username,
                &password,
                &sess_cmd,
                test_mode,
            );

            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = ui_for_thread.upgrade() {
                    match result {
                        greetd::AuthResult::Success => {
                            info!("Authentication successful!");
                            if test_mode {
                                ui.set_is_authenticating(false);
                                ui.set_error_message("".into());
                                info!("Mock session started successfully!");
                            } else {
                                // Clear tty1 before exiting cage so fbcon never flashes console text,
                                // write the shared splash epoch timestamp, and animate the eclipse
                                // for ~140ms before handing off to penumbra-native-session.
                                if let Ok(mut tty) = std::fs::OpenOptions::new().write(true).open("/dev/tty1") {
                                    use std::io::Write;
                                    let _ = tty.write_all(b"\x1b[2J\x1b[H\x1b[?25l");
                                    let _ = tty.flush();
                                }
                                let epoch_ms = std::time::SystemTime::now()
                                    .duration_since(std::time::UNIX_EPOCH)
                                    .map(|d| d.as_millis())
                                    .unwrap_or(0);
                                {
                                    use std::os::unix::fs::PermissionsExt;
                                    let _ = std::fs::write("/dev/shm/penumbra-splash-epoch", epoch_ms.to_string());
                                    let _ = std::fs::set_permissions(
                                        "/dev/shm/penumbra-splash-epoch",
                                        std::fs::Permissions::from_mode(0o666),
                                    );
                                }

                                let base_rgba: Vec<u8> = match image::load_from_memory(include_bytes!("../assets/boot_logo.png")) {
                                    Ok(img) => {
                                        let (w, h) = (img.width(), img.height());
                                        let side = 200u32.min(w).min(h);
                                        let cropped = img.crop_imm((w - side) / 2, (h - side) / 2, side, side);
                                        cropped
                                            .resize_exact(240, 240, image::imageops::FilterType::Lanczos3)
                                            .to_rgba8()
                                            .into_raw()
                                    }
                                    Err(_) => Vec::new(),
                                };
                                let mut frame_rgba = base_rgba.clone();

                                let update_splash_frame = move |ui_ref: &GreeterWindow, base: &[u8], out: &mut [u8]| {
                                    if base.is_empty() {
                                        return;
                                    }
                                    out.copy_from_slice(base);
                                    let now_ms = std::time::SystemTime::now()
                                        .duration_since(std::time::UNIX_EPOCH)
                                        .map(|d| d.as_millis())
                                        .unwrap_or(epoch_ms);
                                    let t = (now_ms.saturating_sub(epoch_ms)) as f32 / 1000.0;
                                    let angle_head = t * 2.8;
                                    let (cx, cy, ring_r) = (124.0f32, 104.0f32, 35.0f32);
                                    for y in 60..148usize {
                                        let dy = y as f32 - cy;
                                        for x in 80..168usize {
                                            let dx = x as f32 - cx;
                                            let radial_diff = ((dx * dx + dy * dy).sqrt() - ring_r).abs();
                                            if radial_diff > 7.5 {
                                                continue;
                                            }
                                            let radial = (-radial_diff * radial_diff / 9.0).exp();
                                            let mut diff = (dy.atan2(dx) - angle_head).rem_euclid(std::f32::consts::TAU);
                                            if diff > std::f32::consts::PI {
                                                diff -= std::f32::consts::TAU;
                                            }
                                            let angular = if diff <= 0.0 {
                                                (-diff * diff / 1.4).exp()
                                            } else {
                                                (-diff * diff / 0.25).exp()
                                            };
                                            let glow = radial * angular;
                                            if glow < 0.02 {
                                                continue;
                                            }
                                            let idx = (y * 240 + x) * 4;
                                            out[idx] = (out[idx] as u16 + (glow * 255.0) as u16).min(255) as u8;
                                            out[idx + 1] = (out[idx + 1] as u16 + (glow * 198.0) as u16).min(255) as u8;
                                            out[idx + 2] = (out[idx + 2] as u16 + (glow * 96.0) as u16).min(255) as u8;
                                            out[idx + 3] = (out[idx + 3] as u16 + (glow * 230.0) as u16).min(255) as u8;
                                        }
                                    }
                                    let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(out, 240, 240);
                                    ui_ref.set_launch_splash_image(slint::Image::from_rgba8(buf));
                                };

                                update_splash_frame(&ui, &base_rgba, &mut frame_rgba);
                                ui.set_is_launching(true);

                                let splash_timer = slint::Timer::default();
                                let ui_splash = ui_for_thread.clone();
                                splash_timer.start(
                                    slint::TimerMode::Repeated,
                                    std::time::Duration::from_millis(16),
                                    move || {
                                        if let Some(u) = ui_splash.upgrade() {
                                            update_splash_frame(&u, &base_rgba, &mut frame_rgba);
                                        }
                                    },
                                );
                                slint::Timer::single_shot(
                                    std::time::Duration::from_millis(160),
                                    move || {
                                        drop(splash_timer);
                                        std::process::exit(0);
                                    },
                                );
                            }
                        }
                        greetd::AuthResult::Failed(err) => {
                            ui.set_is_authenticating(false);
                            ui.set_error_message(err.into());
                            ui.set_password_input("".into());
                        }
                    }
                }
            });
        });
    });

    // Show and run UI event loop
    ui.run()?;
    Ok(())
}
