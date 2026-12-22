use std::fs::{self, OpenOptions};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tracing::{debug, info};

use crate::GreeterWindow;

fn find_backlight_dir() -> Option<std::path::PathBuf> {
    let entries = fs::read_dir("/sys/class/backlight").ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.join("brightness").exists() {
            return Some(p);
        }
    }
    None
}

fn read_max_brightness() -> u32 {
    find_backlight_dir()
        .and_then(|dir| fs::read_to_string(dir.join("max_brightness")).ok())
        .and_then(|s| s.trim().parse().ok())
        .filter(|&v: &u32| v > 0)
        .unwrap_or(1023)
}

fn read_current_brightness() -> u32 {
    find_backlight_dir()
        .and_then(|dir| fs::read_to_string(dir.join("brightness")).ok())
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or_else(read_max_brightness)
}

fn write_brightness(val: u32) {
    let Some(dir) = find_backlight_dir() else {
        debug!("No backlight device found under /sys/class/backlight");
        return;
    };
    if val == 0 {
        let _ = fs::write(dir.join("bl_power"), "4");
    } else {
        let _ = fs::write(dir.join("bl_power"), "0");
    }
    if let Err(e) = fs::write(dir.join("brightness"), val.to_string()) {
        debug!("Failed to write brightness {}: {}", val, e);
    }
}

pub fn has_hardware_keyboard() -> bool {
    let Ok(entries) = fs::read_dir("/sys/class/input") else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if !name_str.starts_with("input") {
            continue;
        }
        let dev_path = entry.path();
        let key_caps = match fs::read_to_string(dev_path.join("capabilities/key")) {
            Ok(s) => s,
            Err(_) => continue,
        };
        // Ignore virtual keyboards created by uinput / wayland
        let dev_name = fs::read_to_string(dev_path.join("name"))
            .unwrap_or_default()
            .to_lowercase();
        if dev_name.contains("penumbra") || dev_name.contains("virtual") || dev_name.contains("squeekboard") {
            continue;
        }
        // In Linux input bitmasks, the last hex word covers keys 0..63 (KEY_Q=16..KEY_P=25 -> bits 16..25 = 0x03ff0000).
        if let Some(low_word_hex) = key_caps.split_whitespace().last() {
            if let Ok(low_word) = u64::from_str_radix(low_word_hex.trim(), 16) {
                if (low_word & 0x03ff_0000) == 0x03ff_0000 {
                    return true;
                }
            }
        }
    }
    false
}

pub fn get_brightness_ratio() -> f32 {
    let max_b = read_max_brightness() as f32;
    let cur = read_current_brightness() as f32;
    (cur / max_b).clamp(0.0, 1.0)
}

pub fn set_brightness_ratio(ratio: f32) {
    let max_b = read_max_brightness();
    let val = ((ratio.clamp(0.02, 1.0)) * (max_b as f32)).round() as u32;
    write_brightness(val.clamp(1, max_b));
}

pub fn blank_screen() {
    write_brightness(0);
}

pub fn set_volume_pct(pct: i32) {
    let clamped = pct.clamp(0, 100);
    let _ = Command::new("amixer")
        .args(["set", "Master", &format!("{}%", clamped)])
        .output();
    let _ = Command::new("wpctl")
        .args(["set-volume", "@DEFAULT_AUDIO_SINK@", &format!("{:.2}", clamped as f32 / 100.0)])
        .output();
}

pub fn get_initial_volume() -> i32 {
    if let Ok(output) = Command::new("amixer").args(["get", "Master"]).output() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        if let Some(pct) = parse_volume_percentage(&stdout) {
            return pct;
        }
    }
    50
}

pub fn adjust_volume(step: &str) -> Option<i32> {
    if let Ok(output) = Command::new("amixer")
        .args(["set", "Master", step])
        .output()
    {
        let stdout = String::from_utf8_lossy(&output.stdout);
        if let Some(pct) = parse_volume_percentage(&stdout) {
            return Some(pct);
        }
    }

    let wp_step = if step.contains('+') { "5%+" } else { "5%-" };
    let _ = Command::new("wpctl")
        .args(["set-volume", "@DEFAULT_AUDIO_SINK@", wp_step])
        .output();
    None
}

fn parse_volume_percentage(output: &str) -> Option<i32> {
    for line in output.lines() {
        if line.contains("Playback") && line.contains('[') && line.contains("%]") {
            if let Some(start) = line.find('[') {
                if let Some(end) = line[start..].find("%]") {
                    let num_str = &line[start + 1..start + end];
                    if let Ok(val) = num_str.trim().parse::<i32>() {
                        return Some(val);
                    }
                }
            }
        }
    }
    None
}

pub fn start_button_listener(ui_weak: slint::Weak<GreeterWindow>) {
    thread::spawn(move || {
        info!("Starting hardware button event listener thread...");

        let mut power_press_start: Option<Instant> = None;
        let mut is_screen_blanked = false;
        let max_b = read_max_brightness();
        let mut saved_brightness = read_current_brightness().min(max_b);
        if saved_brightness == 0 {
            saved_brightness = (max_b / 2).max(1);
        }

        let volume_hud_epoch = Arc::new(Mutex::new(0u64));

        loop {
            // Find all /dev/input/event* devices
            let mut event_files = Vec::new();
            if let Ok(entries) = fs::read_dir("/dev/input") {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                        if name.starts_with("event") {
                            event_files.push(path);
                        }
                    }
                }
            }

            if event_files.is_empty() {
                thread::sleep(Duration::from_secs(2));
                continue;
            }

            let mut fds = Vec::new();
            let mut opened_files = Vec::new();

            for path in event_files {
                match OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NONBLOCK)
                    .open(&path)
                {
                    Ok(file) => {
                        fds.push(libc::pollfd {
                            fd: file.as_raw_fd(),
                            events: libc::POLLIN,
                            revents: 0,
                        });
                        opened_files.push(file);
                    }
                    Err(_) => {}
                }
            }

            if fds.is_empty() {
                thread::sleep(Duration::from_secs(2));
                continue;
            }

            info!("Monitoring {} input devices for hardware keys", fds.len());

            'poll_loop: loop {
                let ret = unsafe {
                    libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, 250)
                };

                if ret < 0 {
                    let err = std::io::Error::last_os_error();
                    if err.raw_os_error() == Some(libc::EINTR) {
                        continue;
                    }
                    break 'poll_loop;
                }

                if ret == 0 {
                    // Check if power button was held down for >= 500ms
                    if let Some(start) = power_press_start {
                        if start.elapsed() >= Duration::from_millis(500) {
                            power_press_start = None;
                            if is_screen_blanked {
                                write_brightness(saved_brightness);
                                is_screen_blanked = false;
                            }
                            info!("Power button long-press detected -> Toggle Power Dialog");
                            let ui_handle = ui_weak.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(ui) = ui_handle.upgrade() {
                                    let curr = ui.get_is_power_dialog_visible();
                                    ui.set_is_power_dialog_visible(!curr);
                                }
                            });
                        }
                    }
                    continue;
                }

                for (idx, poll_fd) in fds.iter_mut().enumerate() {
                    if (poll_fd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
                        // Device disconnected or changed
                        break 'poll_loop;
                    }

                    if (poll_fd.revents & libc::POLLIN) != 0 {
                        let mut buf = [0u8; 24]; // 24 bytes for 64-bit input_event
                        let file = &mut opened_files[idx];

                        while let Ok(n) = file.read(&mut buf) {
                            if n == 24 {
                                // Extract type, code, value
                                let type_ = u16::from_ne_bytes([buf[16], buf[17]]);
                                let code = u16::from_ne_bytes([buf[18], buf[19]]);
                                let value = i32::from_ne_bytes([buf[20], buf[21], buf[22], buf[23]]);

                                if type_ == 1 { // EV_KEY
                                    match code {
                                        115 => { // KEY_VOLUMEUP
                                            if !is_screen_blanked && (value == 1 || value == 2) {
                                                info!("Physical Volume UP pressed");
                                                let new_vol = adjust_volume("5%+");
                                                let ui_handle = ui_weak.clone();
                                                let epoch_clone = volume_hud_epoch.clone();
                                                let cur_epoch = {
                                                    let mut ep = epoch_clone.lock().unwrap();
                                                    *ep += 1;
                                                    *ep
                                                };

                                                let _ = slint::invoke_from_event_loop(move || {
                                                    if let Some(ui) = ui_handle.upgrade() {
                                                        if let Some(vol) = new_vol {
                                                            ui.set_volume_level(vol);
                                                        } else {
                                                            let v = (ui.get_volume_level() + 5).min(100);
                                                            ui.set_volume_level(v);
                                                        }
                                                        ui.set_is_volume_hud_visible(true);
                                                    }
                                                });

                                                let ui_hide = ui_weak.clone();
                                                let epoch_check = volume_hud_epoch.clone();
                                                thread::spawn(move || {
                                                    thread::sleep(Duration::from_millis(2000));
                                                    let ep = *epoch_check.lock().unwrap();
                                                    if ep == cur_epoch {
                                                        let _ = slint::invoke_from_event_loop(move || {
                                                            if let Some(ui) = ui_hide.upgrade() {
                                                                ui.set_is_volume_hud_visible(false);
                                                            }
                                                        });
                                                    }
                                                });
                                            }
                                        }
                                        114 => { // KEY_VOLUMEDOWN
                                            if !is_screen_blanked && (value == 1 || value == 2) {
                                                info!("Physical Volume DOWN pressed");
                                                let new_vol = adjust_volume("5%-");
                                                let ui_handle = ui_weak.clone();
                                                let epoch_clone = volume_hud_epoch.clone();
                                                let cur_epoch = {
                                                    let mut ep = epoch_clone.lock().unwrap();
                                                    *ep += 1;
                                                    *ep
                                                };

                                                let _ = slint::invoke_from_event_loop(move || {
                                                    if let Some(ui) = ui_handle.upgrade() {
                                                        if let Some(vol) = new_vol {
                                                            ui.set_volume_level(vol);
                                                        } else {
                                                            let v = (ui.get_volume_level() - 5).max(0);
                                                            ui.set_volume_level(v);
                                                        }
                                                        ui.set_is_volume_hud_visible(true);
                                                    }
                                                });

                                                let ui_hide = ui_weak.clone();
                                                let epoch_check = volume_hud_epoch.clone();
                                                thread::spawn(move || {
                                                    thread::sleep(Duration::from_millis(2000));
                                                    let ep = *epoch_check.lock().unwrap();
                                                    if ep == cur_epoch {
                                                        let _ = slint::invoke_from_event_loop(move || {
                                                            if let Some(ui) = ui_hide.upgrade() {
                                                                ui.set_is_volume_hud_visible(false);
                                                            }
                                                        });
                                                    }
                                                });
                                            }
                                        }
                                        116 | 356 => { // KEY_POWER
                                            if value == 1 {
                                                power_press_start = Some(Instant::now());
                                            } else if value == 0 {
                                                if let Some(start) = power_press_start.take() {
                                                    let elapsed = start.elapsed();
                                                    if elapsed >= Duration::from_millis(500) {
                                                        info!(elapsed_ms = elapsed.as_millis(), "Power button long-press -> Toggle Power Dialog");
                                                        let ui_handle = ui_weak.clone();
                                                        let _ = slint::invoke_from_event_loop(move || {
                                                            if let Some(ui) = ui_handle.upgrade() {
                                                                let curr = ui.get_is_power_dialog_visible();
                                                                ui.set_is_power_dialog_visible(!curr);
                                                            }
                                                        });
                                                    } else {
                                                        info!("Power button short-press -> Toggle Screen Blanking");
                                                        let ui_handle = ui_weak.clone();
                                                        let dialog_dismissed = Arc::new(AtomicBool::new(false));
                                                        let dd = dialog_dismissed.clone();
                                                        let _ = slint::invoke_from_event_loop(move || {
                                                            if let Some(ui) = ui_handle.upgrade() {
                                                                if ui.get_is_power_dialog_visible() {
                                                                    ui.set_is_power_dialog_visible(false);
                                                                    dd.store(true, Ordering::SeqCst);
                                                                }
                                                            }
                                                        });

                                                        thread::sleep(Duration::from_millis(20));
                                                        if !dialog_dismissed.load(Ordering::SeqCst) {
                                                            let curr_b = read_current_brightness();
                                                            if !is_screen_blanked && curr_b > 0 {
                                                                saved_brightness = curr_b;
                                                                write_brightness(0);
                                                                is_screen_blanked = true;
                                                                info!("Screen blanked (saved brightness {})", saved_brightness);
                                                            } else {
                                                                let max_b = read_max_brightness();
                                                                if saved_brightness == 0 || saved_brightness > max_b {
                                                                    saved_brightness = (max_b / 2).max(1);
                                                                }
                                                                write_brightness(saved_brightness);
                                                                is_screen_blanked = false;
                                                                info!("Screen unblanked (restored brightness {})", saved_brightness);
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                            } else {
                                break;
                            }
                        }
                    }
                }
            }

            thread::sleep(Duration::from_millis(500));
        }
    });
}
