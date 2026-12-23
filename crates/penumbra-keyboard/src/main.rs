//! # Penumbra On-Screen Virtual Keyboard (`penumbra-keyboard`)
//!
//! A standalone Wayland layer-shell on-screen virtual keyboard for Penumbra Mobile DE,
//! designed in Rust and Slint according to Android 17 / Pixel Material You specifications.
//!
//! ## Architectural Overview
//! 1. **Wayland Layer-Shell Placement:**
//!    - Renders as a dedicated overlay surface anchored to `Bottom | Left | Right`.
//!    - Uses `KeyboardInteractivity::None` so that tapping keys on the virtual keyboard
//!      does NOT steal input focus from the active client (e.g. terminal, browser, search bar).
//! 2. **Hardware Kernel Integration (`/dev/uinput`):**
//!    - Generates genuine Linux kernel key events (`EV_KEY`, `EV_SYN`) via `/dev/uinput`.
//!    - Emits standard scancodes with hardware shift and repeat semantics.
//! 3. **Physical Keyboard Coexistence:**
//!    - Actively detects connected physical keyboards from `/proc/bus/input/devices`.
//!    - Automatically hides and suspends the on-screen keyboard when a physical typing
//!      keyboard is detected.
//! 4. **CLI and IPC Remote Control:**
//!    - Running `penumbra-keyboard --toggle`, `--show`, or `--hide` sends commands to
//!      the active session daemon via `$XDG_RUNTIME_DIR/penumbra-keyboard-cmd`.

pub mod features;
pub mod ipc;
pub mod physical_detector;
pub mod uinput;

use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use slint::{ComponentHandle, Timer, TimerMode};
use tracing::{info, Level};
use tracing_subscriber::FmtSubscriber;

use layer_shell_slint::{Anchor, KeyboardInteractivity, Layer, LayerConfig};
use physical_detector::detect_active_physical_keyboard;
use uinput::{
    UInputKeyboard, KEY_A, KEY_BACKSPACE, KEY_C, KEY_DELETE, KEY_DOWN, KEY_END, KEY_ENTER,
    KEY_ESC, KEY_F1, KEY_F10, KEY_F11, KEY_F12, KEY_F2, KEY_F3, KEY_F4, KEY_F5, KEY_F6, KEY_F7,
    KEY_F8, KEY_F9, KEY_HOME, KEY_INSERT, KEY_LEFT, KEY_MENU, KEY_PAGEDOWN, KEY_PAGEUP,
    KEY_PAUSE, KEY_RIGHT, KEY_SPACE, KEY_TAB, KEY_UP, KEY_V, KEY_Z,
};

slint::include_modules!();

fn print_usage() {
    println!(
        "Usage: penumbra-keyboard [OPTIONS]\n\n\
        Options:\n  \
          --show        Show the on-screen keyboard\n  \
          --hide        Hide the on-screen keyboard\n  \
          --toggle      Toggle visibility of the on-screen keyboard\n  \
          -h, --help    Display this help message\n"
    );
}

fn handle_cli_args() -> bool {
    let args: Vec<String> = std::env::args().collect();
    if args.len() <= 1 {
        return false;
    }

    match args[1].as_str() {
        "--show" | "-s" => {
            let path = ipc::runtime_path(ipc::KEYBOARD_CMD_FILE);
            let _ = std::fs::write(path, "show");
            info!("Sent 'show' command to running penumbra-keyboard daemon");
            true
        }
        "--hide" | "-c" => {
            let path = ipc::runtime_path(ipc::KEYBOARD_CMD_FILE);
            let _ = std::fs::write(path, "hide");
            info!("Sent 'hide' command to running penumbra-keyboard daemon");
            true
        }
        "--toggle" | "-t" => {
            let path = ipc::runtime_path(ipc::KEYBOARD_CMD_FILE);
            let _ = std::fs::write(path, "toggle");
            info!("Sent 'toggle' command to running penumbra-keyboard daemon");
            true
        }
        "-h" | "--help" => {
            print_usage();
            true
        }
        _ => false,
    }
}

fn send_key_with_ui_modifiers(
    uinput: &UInputKeyboard,
    ui_weak: &slint::Weak<KeyboardWindow>,
    code: u16,
) {
    if let Some(ui) = ui_weak.upgrade() {
        let ctrl = ui.get_ctrl_active();
        let alt = ui.get_alt_active();
        let meta = ui.get_super_active();
        uinput.click_with_modifiers(code, ctrl, alt, false, meta);
        if ctrl {
            ui.set_ctrl_active(false);
        }
        if alt {
            ui.set_alt_active(false);
        }
        if meta {
            ui.set_super_active(false);
        }
    } else {
        uinput.click_key(code);
    }
}

fn parse_hex_color(hex: &str, fallback: slint::Color) -> slint::Color {
    let h = hex.trim().trim_start_matches('#');
    if h.len() == 6 {
        if let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&h[0..2], 16),
            u8::from_str_radix(&h[2..4], 16),
            u8::from_str_radix(&h[4..6], 16),
        ) {
            return slint::Color::from_rgb_u8(r, g, b);
        }
    }
    fallback
}

fn apply_ktheme(ui: &KeyboardWindow) {
    let pal = penumbra_services::theme::MonetPalette::load_current_with_system_mode();
    let kt = ui.global::<KTheme>();
    kt.set_surface_bg(parse_hex_color(&pal.surface_container_lowest, kt.get_surface_bg()));
    kt.set_console_bg(parse_hex_color(&pal.surface_container_low, kt.get_console_bg()));
    kt.set_func_bg(parse_hex_color(&pal.surface_container, kt.get_func_bg()));
    kt.set_key_bg(parse_hex_color(&pal.surface_container_high, kt.get_key_bg()));
    kt.set_key_pressed_bg(parse_hex_color(&pal.surface_container_highest, kt.get_key_pressed_bg()));
    kt.set_popup_bg(parse_hex_color(&pal.surface_container_highest, kt.get_popup_bg()));
    kt.set_accent_bg(parse_hex_color(&pal.primary, kt.get_accent_bg()));
    kt.set_on_accent(parse_hex_color(&pal.on_primary, kt.get_on_accent()));
    kt.set_on_surface(parse_hex_color(&pal.on_surface, kt.get_on_surface()));
    kt.set_hint_color(parse_hex_color(&pal.on_surface_variant, kt.get_hint_color()));
}

fn sync_keyboard_state(ui: &KeyboardWindow) {
    let eff_open = ui.get_is_open() && !ui.get_physical_keyboard_connected();
    ipc::write_keyboard_state(eff_open, ui.get_content_height_px());
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let subscriber = FmtSubscriber::builder()
        .with_max_level(Level::INFO)
        .finish();
    let _ = tracing::subscriber::set_global_default(subscriber);

    if handle_cli_args() {
        return Ok(());
    }

    info!("Initializing Penumbra Keyboard via layer-shell-slint...");

    let (logical_w, _logical_h, _scale) = layer_shell_slint::mobile_output_geometry();
    let config = LayerConfig::default()
        .with_namespace("penumbra-keyboard")
        .with_layer(Layer::Top)
        .with_anchor(Anchor::Bottom | Anchor::Left | Anchor::Right)
        .with_size(logical_w, 380)
        .with_exclusive_zone(0)
        .with_keyboard_interactivity(KeyboardInteractivity::None);

    layer_shell_slint::init(config)?;

    let keyboard_window = KeyboardWindow::new()?;
    let ui_weak = keyboard_window.as_weak();
    let uinput = Arc::new(UInputKeyboard::new());
    let word_engine = Rc::new(features::WordEngine::new());
    let current_word = Rc::new(std::cell::RefCell::new(String::new()));
    let clipboard_history = Rc::new(std::cell::RefCell::new(features::ClipboardHistory::new(12)));

    let update_suggestions = {
        let word_engine = Rc::clone(&word_engine);
        move |ui: &KeyboardWindow, word: &str| {
            let lang: String = ui.get_active_language().into();
            let list: Vec<slint::SharedString> = word_engine
                .suggest(&lang, word)
                .into_iter()
                .map(slint::SharedString::from)
                .collect();
            ui.set_suggestions(slint::ModelRc::new(slint::VecModel::from(list)));
        }
    };

    keyboard_window.on_key_haptic(|| {
        features::trigger_haptic_pulse();
    });

    {
        let uinput = Arc::clone(&uinput);
        let ui_weak_k = ui_weak.clone();
        let current_word = Rc::clone(&current_word);
        let update_suggestions = update_suggestions.clone();
        keyboard_window.on_key_clicked(move |text| {
            let s = text.as_str();
            if let Some(ui) = ui_weak_k.upgrade() {
                let ctrl = ui.get_ctrl_active();
                let alt = ui.get_alt_active();
                let meta = ui.get_super_active();
                uinput.send_text_with_modifiers(s, ctrl, alt, meta);
                if !ctrl && !alt && !meta && s.chars().all(|c| c.is_alphabetic()) {
                    let mut cw = current_word.borrow_mut();
                    cw.push_str(s);
                    update_suggestions(&ui, &cw);
                } else {
                    current_word.borrow_mut().clear();
                    update_suggestions(&ui, "");
                }
                if ctrl {
                    ui.set_ctrl_active(false);
                }
                if alt {
                    ui.set_alt_active(false);
                }
                if meta {
                    ui.set_super_active(false);
                }
                if ui.get_layout_mode() == 1 {
                    ui.set_layout_mode(0);
                }
            } else {
                uinput.send_text(s);
            }
        });
    }

    {
        let uinput = Arc::clone(&uinput);
        let ui_weak_sg = ui_weak.clone();
        let current_word = Rc::clone(&current_word);
        let update_suggestions = update_suggestions.clone();
        keyboard_window.on_suggestion_clicked(move |word| {
            let prefix_len = current_word.borrow().chars().count();
            for _ in 0..prefix_len {
                uinput.click_key(KEY_BACKSPACE);
            }
            uinput.send_text(word.as_str());
            uinput.click_key(KEY_SPACE);
            current_word.borrow_mut().clear();
            if let Some(ui) = ui_weak_sg.upgrade() {
                update_suggestions(&ui, "");
            }
        });
    }

    {
        let uinput = Arc::clone(&uinput);
        keyboard_window.on_paste_clipboard_item(move |item| {
            uinput.send_text(item.as_str());
        });
    }

    {
        let uinput = Arc::clone(&uinput);
        let ui_weak_s = ui_weak.clone();
        keyboard_window.on_special_key_clicked(move |key_name| {
            let code = match key_name.as_str() {
                "esc" => KEY_ESC,
                "tab" => KEY_TAB,
                "left" => KEY_LEFT,
                "down" => KEY_DOWN,
                "up" => KEY_UP,
                "right" => KEY_RIGHT,
                "home" => KEY_HOME,
                "end" => KEY_END,
                "pgup" => KEY_PAGEUP,
                "pgdn" => KEY_PAGEDOWN,
                "ins" => KEY_INSERT,
                "del" => KEY_DELETE,
                "menu" => KEY_MENU,
                "pause" => KEY_PAUSE,
                "f1" => KEY_F1,
                "f2" => KEY_F2,
                "f3" => KEY_F3,
                "f4" => KEY_F4,
                "f5" => KEY_F5,
                "f6" => KEY_F6,
                "f7" => KEY_F7,
                "f8" => KEY_F8,
                "f9" => KEY_F9,
                "f10" => KEY_F10,
                "f11" => KEY_F11,
                "f12" => KEY_F12,
                _ => return,
            };
            send_key_with_ui_modifiers(&uinput, &ui_weak_s, code);
        });
    }

    {
        let uinput = Arc::clone(&uinput);
        keyboard_window.on_shortcut_clicked(move |action| {
            let code = match action.as_str() {
                "undo" => KEY_Z,
                "select_all" => KEY_A,
                "copy" => KEY_C,
                "paste" => KEY_V,
                _ => return,
            };
            uinput.click_with_modifiers(code, true, false, false, false);
        });
    }

    {
        let uinput = Arc::clone(&uinput);
        let ui_weak_b = ui_weak.clone();
        let current_word = Rc::clone(&current_word);
        let update_suggestions = update_suggestions.clone();
        keyboard_window.on_backspace_clicked(move || {
            send_key_with_ui_modifiers(&uinput, &ui_weak_b, KEY_BACKSPACE);
            let mut cw = current_word.borrow_mut();
            cw.pop();
            if let Some(ui) = ui_weak_b.upgrade() {
                update_suggestions(&ui, &cw);
            }
        });
    }

    {
        let uinput = Arc::clone(&uinput);
        let ui_weak_wb = ui_weak.clone();
        let current_word = Rc::clone(&current_word);
        let update_suggestions = update_suggestions.clone();
        keyboard_window.on_word_backspace_clicked(move || {
            uinput.click_with_modifiers(KEY_BACKSPACE, true, false, false, false);
            current_word.borrow_mut().clear();
            if let Some(ui) = ui_weak_wb.upgrade() {
                update_suggestions(&ui, "");
            }
        });
    }

    {
        let uinput = Arc::clone(&uinput);
        keyboard_window.on_cursor_slide(move |dir| {
            let code = if dir < 0 { KEY_LEFT } else { KEY_RIGHT };
            uinput.click_key(code);
        });
    }

    {
        let uinput = Arc::clone(&uinput);
        let ui_weak_sp = ui_weak.clone();
        let current_word = Rc::clone(&current_word);
        let update_suggestions = update_suggestions.clone();
        keyboard_window.on_space_clicked(move || {
            send_key_with_ui_modifiers(&uinput, &ui_weak_sp, KEY_SPACE);
            current_word.borrow_mut().clear();
            if let Some(ui) = ui_weak_sp.upgrade() {
                update_suggestions(&ui, "");
            }
        });
    }

    {
        let uinput = Arc::clone(&uinput);
        let ui_weak_e = ui_weak.clone();
        let current_word = Rc::clone(&current_word);
        let update_suggestions = update_suggestions.clone();
        keyboard_window.on_enter_clicked(move || {
            send_key_with_ui_modifiers(&uinput, &ui_weak_e, KEY_ENTER);
            current_word.borrow_mut().clear();
            if let Some(ui) = ui_weak_e.upgrade() {
                update_suggestions(&ui, "");
            }
        });
    }

    {
        let ui_weak = ui_weak.clone();
        keyboard_window.on_toggle_hide(move || {
            if let Some(ui) = ui_weak.upgrade() {
                sync_keyboard_state(&ui);
            }
        });
    }

    {
        let ui_weak = ui_weak.clone();
        keyboard_window.on_layout_height_changed(move |_h| {
            if let Some(ui) = ui_weak.upgrade() {
                sync_keyboard_state(&ui);
            }
        });
    }

    let initial_physical = detect_active_physical_keyboard();
    if let Some(ref name) = initial_physical {
        info!(
            "Physical keyboard detected on startup ('{}'); hiding on-screen keyboard",
            name
        );
        keyboard_window.set_physical_keyboard_connected(true);
        keyboard_window.set_physical_keyboard_name(name.clone().into());
    } else {
        keyboard_window.set_physical_keyboard_connected(false);
        keyboard_window.set_physical_keyboard_name("".into());
    }
    keyboard_window.set_is_open(false);
    apply_ktheme(&keyboard_window);
    let initial_lang_cfg = penumbra_services::osk::InputLanguageConfig::load();
    keyboard_window.set_active_language(initial_lang_cfg.active.clone().into());
    keyboard_window.set_has_multiple_languages(initial_lang_cfg.enabled.len() > 1);
    sync_keyboard_state(&keyboard_window);

    {
        let ui_weak_lang = ui_weak.clone();
        keyboard_window.on_cycle_language(move || {
            let mut cfg = penumbra_services::osk::InputLanguageConfig::load();
            let next = cfg.cycle_active();
            if let Some(ui) = ui_weak_lang.upgrade() {
                ui.set_active_language(next.into());
                ui.set_has_multiple_languages(cfg.enabled.len() > 1);
                ui.set_layout_mode(0);
            }
        });
    }

    let poll_timer = Timer::default();
    let last_known_physical = Rc::new(std::cell::RefCell::new(initial_physical));
    let lang_cfg_path = penumbra_services::osk::InputLanguageConfig::config_path();
    let last_lang_mtime = Rc::new(std::cell::RefCell::new(
        std::fs::metadata(&lang_cfg_path).and_then(|m| m.modified()).ok(),
    ));
    let theme_cfg_path = penumbra_services::theme::MonetPalette::default_ipc_path();
    let last_theme_mtime = Rc::new(std::cell::RefCell::new(
        std::fs::metadata(&theme_cfg_path).and_then(|m| m.modified()).ok(),
    ));
    let ctx_path = ipc::runtime_path("penumbra-keyboard-context");
    let last_ctx_mtime = Rc::new(std::cell::RefCell::new(
        std::fs::metadata(&ctx_path).and_then(|m| m.modified()).ok(),
    ));
    let poll_tick = Rc::new(std::cell::Cell::new(0u32));

    {
        let ui_weak = ui_weak.clone();
        let last_known = Rc::clone(&last_known_physical);
        let lang_cfg_path = lang_cfg_path.clone();
        let last_lang_mtime = Rc::clone(&last_lang_mtime);
        let theme_cfg_path = theme_cfg_path.clone();
        let last_theme_mtime = Rc::clone(&last_theme_mtime);
        let ctx_path = ctx_path.clone();
        let last_ctx_mtime = Rc::clone(&last_ctx_mtime);
        let clipboard_history = Rc::clone(&clipboard_history);
        let poll_tick = Rc::clone(&poll_tick);

        poll_timer.start(TimerMode::Repeated, Duration::from_millis(200), move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };

            let tick = poll_tick.get().wrapping_add(1);
            poll_tick.set(tick);
            if tick % 5 == 0 && clipboard_history.borrow_mut().poll() {
                let items: Vec<slint::SharedString> = clipboard_history
                    .borrow()
                    .items()
                    .into_iter()
                    .map(slint::SharedString::from)
                    .collect();
                ui.set_clipboard_items(slint::ModelRc::new(slint::VecModel::from(items)));
            }

            let cur_ctx_mtime = std::fs::metadata(&ctx_path).and_then(|m| m.modified()).ok();
            if cur_ctx_mtime != *last_ctx_mtime.borrow() {
                *last_ctx_mtime.borrow_mut() = cur_ctx_mtime;
                if let Ok(text) = std::fs::read_to_string(&ctx_path) {
                    for line in text.lines() {
                        if let Some(p) = line.strip_prefix("purpose=") {
                            let purpose = p.trim();
                            ui.set_input_purpose(purpose.into());
                            match purpose {
                                "terminal" => ui.set_terminal_bar_visible(true),
                                "phone" | "number" => ui.set_layout_mode(6),
                                _ => {
                                    if ui.get_layout_mode() == 6 {
                                        ui.set_layout_mode(0);
                                    }
                                }
                            }
                        }
                    }
                }
            }

            let cur_theme_mtime = std::fs::metadata(&theme_cfg_path)
                .and_then(|m| m.modified())
                .ok();
            if cur_theme_mtime != *last_theme_mtime.borrow() {
                *last_theme_mtime.borrow_mut() = cur_theme_mtime;
                apply_ktheme(&ui);
            }

            let cur_lang_mtime = std::fs::metadata(&lang_cfg_path)
                .and_then(|m| m.modified())
                .ok();
            if cur_lang_mtime != *last_lang_mtime.borrow() {
                *last_lang_mtime.borrow_mut() = cur_lang_mtime;
                let cfg = penumbra_services::osk::InputLanguageConfig::load();
                ui.set_active_language(cfg.active.into());
                ui.set_has_multiple_languages(cfg.enabled.len() > 1);
            }

            if ipc::is_drawer_or_dialog_open() && ui.get_is_open() {
                ui.set_is_open(false);
            }

            let current_physical = detect_active_physical_keyboard();
            let mut last = last_known.borrow_mut();

            if current_physical != *last {
                if let Some(ref name) = current_physical {
                    info!(
                        "Physical keyboard detected ('{}') -> auto-hiding on-screen keyboard",
                        name
                    );
                    ui.set_physical_keyboard_connected(true);
                    ui.set_physical_keyboard_name(name.clone().into());
                    ui.set_is_open(false);
                } else {
                    info!("Physical keyboard disconnected -> enabling on-screen keyboard");
                    ui.set_physical_keyboard_connected(false);
                    ui.set_physical_keyboard_name("".into());
                    ui.set_is_open(true);
                }
                *last = current_physical;
            }

            if let Some(cmd) = ipc::poll_pending_command() {
                match cmd {
                    ipc::KeyboardCommand::Show => {
                        if !ui.get_physical_keyboard_connected() {
                            ui.set_is_open(true);
                        }
                    }
                    ipc::KeyboardCommand::Hide => {
                        ui.set_is_open(false);
                    }
                    ipc::KeyboardCommand::Toggle => {
                        if !ui.get_physical_keyboard_connected() {
                            let curr = ui.get_is_open();
                            ui.set_is_open(!curr);
                        }
                    }
                }
            }

            sync_keyboard_state(&ui);
        });
    }

    keyboard_window.run()?;

    info!("Penumbra Keyboard exited cleanly");
    Ok(())
}
