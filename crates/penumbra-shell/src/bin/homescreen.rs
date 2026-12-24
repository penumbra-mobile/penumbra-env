//! Standalone Penumbra Homescreen binary.
//!
//! A dedicated mobile homescreen and launcher for Penumbra Mobile DE, built with Slint and
//! `layer-shell-slint` on Wayland `zwlr_layer_shell_v1` (`Layer::Background`, fullscreen 412x915).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use chrono::Local;
use slint::{ComponentHandle, Model, ModelRc, Timer, TimerMode, VecModel};
use tracing::{info, warn, Level};
use tracing_subscriber::FmtSubscriber;

use layer_shell_slint::{Anchor, KeyboardInteractivity, Layer, LayerConfig};
use penumbra_gestures::Spring;
use penumbra_services::MonetPalette;
use penumbra_shell::apply_monet_palette;
use penumbra_shell::apps::{discover_installed_apps, find_single_app, launch_app, InstalledApp};
use penumbra_shell::config::{load_layout_config, save_layout_config, ShellLayoutConfig};
use penumbra_shell::ipc::{read_windows, send_command, PhoneMode, ShellState};
use penumbra_shell::wallpaper::{
    read_file_browser_entries, scan_wallpaper_paths_from_folders, ScannedWallpaperPath,
};

slint::include_modules!();

/// Focuses an existing application window if already open, or spawns a new process without prematurely
/// setting PhoneMode::App, ensuring that the compositor only enters App mode when the new window maps.
fn activate_or_launch_app(target_app: &InstalledApp) {
    let running_windows = read_windows();
    let target_id_clean = target_app.id.trim_end_matches(".desktop").to_lowercase();
    let target_exec_bin = std::path::Path::new(&target_app.exec)
        .file_name()
        .and_then(|f| f.to_str())
        .unwrap_or(&target_app.exec)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_lowercase();

    let existing_window = running_windows.iter().find(|win| {
        let win_app_id = win.app_id.trim_end_matches(".desktop").to_lowercase();
        let win_title = win.title.trim().to_lowercase();

        if !win_app_id.is_empty() {
            if win_app_id == target_id_clean
                || win_app_id == target_app.name.to_lowercase()
                || target_id_clean.ends_with(&format!(".{}", win_app_id))
                || (!target_exec_bin.is_empty()
                    && (win_app_id == target_exec_bin
                        || (win_app_id.len() >= 4
                            && (target_exec_bin.contains(&win_app_id)
                                || win_app_id.contains(&target_exec_bin)))))
            {
                return true;
            }
        }

        if !win_title.is_empty() && win_title.len() >= 3 {
            let target_name = target_app.name.to_lowercase();
            let target_id_spaced = target_id_clean.replace(['-', '_'], " ");
            if win_title == target_name
                || win_title == target_id_clean
                || win_title == target_id_spaced
                || (target_name.len() >= 4 && win_title.contains(&target_name))
                || (win_title.len() >= 4 && target_id_clean.contains(&win_title))
            {
                return true;
            }
        }

        false
    });

    if let Some(win) = existing_window {
        info!(
            "App '{}' is already running (task id: {}) -> switching focus",
            target_app.name, win.id
        );
        let _ = send_command(&format!("focus {}", win.id));
        let mut state = ShellState::load();
        state.mode = PhoneMode::App;
        state.drawer_open = false;
        let _ = state.save();
    } else {
        info!("Spawning new instance of app '{}'", target_app.name);
        if let Err(e) = launch_app(target_app, Some("phone")) {
            warn!("Failed to launch app '{}': {:?}", target_app.name, e);
        } else {
            // Close the drawer if open, but DO NOT set state.mode = App yet.
            // The compositor will automatically switch to PhoneMode::App when the
            // new application window actually maps, avoiding flashing old apps.
            let mut state = ShellState::load();
            state.drawer_open = false;
            let _ = state.save();
        }
    }
}

fn resolve_app_item(
    id: &str,
    apps_list: &[InstalledApp],
    badges: &std::collections::HashMap<String, i32>,
) -> AppItem {
    if id.trim().is_empty() {
        return AppItem {
            id: "".into(),
            name: "".into(),
            has_icon: false,
            icon: slint::Image::default(),
            has_badge: false,
            badge_count: 0,
        };
    }
    let app_opt = apps_list
        .iter()
        .find(|a| a.id.eq_ignore_ascii_case(id) || a.name.eq_ignore_ascii_case(id))
        .cloned()
        .or_else(|| {
            let needle = id.to_lowercase();
            apps_list
                .iter()
                .find(|a| a.id.to_lowercase().contains(&needle))
                .cloned()
        })
        .or_else(|| find_single_app(id));

    if let Some(app) = app_opt {
        let (has_icon, img) = if let Some(ref path) = app.icon_path {
            match load_app_icon(path) {
                Some(img) => (true, img),
                None => (false, slint::Image::default()),
            }
        } else {
            (false, slint::Image::default())
        };
        let count = penumbra_shell::widgets::badge_count_for(badges, &app.id, &app.name);
        AppItem {
            id: app.id.into(),
            name: app.name.into(),
            has_icon,
            icon: img,
            has_badge: count > 0,
            badge_count: count,
        }
    } else {
        let name = match id {
            "org.gnome.Calls" | "calls" => "Calls",
            "sm.puri.Chatty" | "chatty" => "Chatty",
            "org.gnome.Epiphany" | "epiphany" => "Web",
            "org.gnome.Console" | "foot" => "Console",
            _ => id.split('.').last().unwrap_or(id),
        };
        let count = penumbra_shell::widgets::badge_count_for(badges, id, name);
        AppItem {
            id: id.to_string().into(),
            name: name.to_string().into(),
            has_icon: false,
            icon: slint::Image::default(),
            has_badge: count > 0,
            badge_count: count,
        }
    }
}

/// Loads an app icon, pre-rasterizing SVGs and pre-scaling oversized raster images once
/// at load time to 72x72 so CPU software rendering does zero vector/downscale work per frame.
fn load_app_icon(path: &std::path::Path) -> Option<slint::Image> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if ext == "svg" || ext == "svgz" {
        if let Ok(data) = std::fs::read(path) {
            let opt = resvg::usvg::Options::default();
            if let Ok(tree) = resvg::usvg::Tree::from_data(&data, &opt) {
                let target = 72u32;
                let size = tree.size();
                let sx = target as f32 / size.width().max(1.0);
                let sy = target as f32 / size.height().max(1.0);
                let scale = sx.min(sy);
                if let Some(mut pixmap) = resvg::tiny_skia::Pixmap::new(target, target) {
                    let tx = (target as f32 - size.width() * scale) * 0.5;
                    let ty = (target as f32 - size.height() * scale) * 0.5;
                    let transform =
                        resvg::tiny_skia::Transform::from_scale(scale, scale).post_translate(tx, ty);
                    resvg::render(&tree, transform, &mut pixmap.as_mut());
                    let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
                        pixmap.data(),
                        target,
                        target,
                    );
                    return Some(slint::Image::from_rgba8_premultiplied(buf));
                }
            }
        }
    } else if let Ok(dyn_img) = image::open(path) {
        let max_dim = 72;
        if dyn_img.width() > max_dim || dyn_img.height() > max_dim {
            let resized = dyn_img.resize(
                max_dim,
                max_dim,
                image::imageops::FilterType::Triangle,
            );
            let rgba = resized.into_rgba8();
            let (w, h) = rgba.dimensions();
            let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
                rgba.as_raw(),
                w,
                h,
            );
            return Some(slint::Image::from_rgba8(buf));
        }
    }
    slint::Image::load_from_path(path).ok()
}

fn load_blurred_wallpaper(path: &std::path::Path) -> Option<slint::Image> {
    let dyn_img = image::open(path).ok()?;
    let rgb = dyn_img.into_rgb8();
    let (orig_w, orig_h) = rgb.dimensions();
    let down_w = (orig_w / 4).max(64);
    let down_h = (orig_h / 4).max(64);
    let downsampled = image::imageops::resize(
        &rgb,
        down_w,
        down_h,
        image::imageops::FilterType::Triangle,
    );
    let blurred = image::imageops::blur(&downsampled, 4.0);
    let (w, h) = blurred.dimensions();
    let raw = blurred.into_raw();
    let buf = slint::SharedPixelBuffer::<slint::Rgb8Pixel>::clone_from_slice(&raw, w, h);
    Some(slint::Image::from_rgb8(buf))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let subscriber = FmtSubscriber::builder()
        .with_max_level(Level::INFO)
        .finish();
    let _ = tracing::subscriber::set_global_default(subscriber);

    info!("Initializing Penumbra Homescreen via layer-shell-slint on Layer::Background...");

    // 1. Initialize Wayland Layer Shell Platform backend on Background layer.
    // Keep the logical shell layout separate from the physical output size,
    // so it scales correctly on a real mobile panel instead of assuming a nested window.
    let (logical_w, logical_h, _scale) = layer_shell_slint::mobile_output_geometry();
    let lw = logical_w as i32;
    let lh = logical_h as i32;
    let config = LayerConfig::default()
        .with_namespace("penumbra-homescreen")
        .with_layer(Layer::Background)
        .with_anchor(Anchor::Top | Anchor::Bottom | Anchor::Left | Anchor::Right)
        .with_size(logical_w, logical_h)
        .with_exclusive_zone(-1)
        .with_keyboard_interactivity(KeyboardInteractivity::OnDemand);

    layer_shell_slint::init(config)?;

    // 2. Instantiate Slint Homescreen UI + Dedicated AppDrawer Layer-Shell Window.
    let ui = HomescreenWindow::new()?;
    let ui_weak = ui.as_weak();

    let drawer_layer_config = LayerConfig::default()
        .with_namespace("penumbra-app-drawer")
        .with_layer(Layer::Bottom)
        .with_anchor(Anchor::Top | Anchor::Bottom | Anchor::Left | Anchor::Right)
        .with_size(logical_w, logical_h)
        .with_exclusive_zone(-1)
        .with_keyboard_interactivity(KeyboardInteractivity::OnDemand);
    layer_shell_slint::set_next_window_config(drawer_layer_config);
    let app_drawer = AppDrawerWindow::new()?;
    let app_drawer_weak = app_drawer.as_weak();
    layer_shell_slint::sync_input_region("penumbra-app-drawer", lw, lh, 0, false);

    let initial_dark = penumbra_services::color_scheme::read_system_dark_mode();
    let read_dock_bg = || -> bool {
        if let Ok(home) = std::env::var("HOME") {
            if let Ok(v) = std::fs::read_to_string(std::path::PathBuf::from(home).join(".config/penumbra/dock-background")) {
                return v.trim() != "0";
            }
        }
        true
    };
    let initial_dock_bg = read_dock_bg();
    let last_dark = std::rc::Rc::new(std::cell::Cell::new(initial_dark));
    ui.global::<Theme>().set_dark_mode(initial_dark);
    ui.global::<Theme>().set_show_dock_background(initial_dock_bg);
    app_drawer.global::<Theme>().set_dark_mode(initial_dark);
    let initial_palette = penumbra_shell::theme::load_current_theme();
    penumbra_shell::apply_monet_palette!(ui.global::<Theme>(), initial_palette.clone());
    penumbra_shell::apply_monet_palette!(app_drawer.global::<Theme>(), initial_palette);
    let theme_timer = slint::Timer::default();
    let ui_theme_weak = ui.as_weak();
    let drawer_theme_weak = app_drawer.as_weak();
    theme_timer.start(slint::TimerMode::Repeated, std::time::Duration::from_secs(1), move || {
        let dark = penumbra_services::color_scheme::read_system_dark_mode();
        let dock_bg = read_dock_bg();
        let changed = last_dark.get() != dark;
        if changed {
            last_dark.set(dark);
        }
        let palette = if changed {
            Some(penumbra_shell::theme::load_current_theme())
        } else {
            None
        };
        if let Some(w) = ui_theme_weak.upgrade() {
            w.global::<Theme>().set_dark_mode(dark);
            w.global::<Theme>().set_show_dock_background(dock_bg);
            if let Some(ref p) = palette {
                penumbra_shell::apply_monet_palette!(w.global::<Theme>(), p.clone());
            }
        }
        if let Some(w) = drawer_theme_weak.upgrade() {
            w.global::<Theme>().set_dark_mode(dark);
            if let Some(ref p) = palette {
                penumbra_shell::apply_monet_palette!(w.global::<Theme>(), p.clone());
            }
        }
    });

    let active_lang = penumbra_services::i18n::active_lang_code();
    let _ = slint::select_bundled_translation(if active_lang == "en" { "" } else { &active_lang });

    // Initialize Monet dynamic theme & icon preferences on both surfaces
    let initial_palette = penumbra_shell::theme::load_current_theme();
    let initial_disp_cfg = penumbra_services::display::DisplayConfig::load();
    ui.set_rotation_deg(initial_disp_cfg.rotation_deg);
    {
        let theme = Theme::get(&ui);
        theme.set_themed_icons(initial_disp_cfg.themed_icons);
        theme.set_icon_shape(initial_disp_cfg.icon_shape.clone().into());
        apply_monet_palette!(theme, initial_palette.clone());
        let drawer_theme = Theme::get(&app_drawer);
        drawer_theme.set_themed_icons(initial_disp_cfg.themed_icons);
        drawer_theme.set_icon_shape(initial_disp_cfg.icon_shape.into());
        apply_monet_palette!(drawer_theme, initial_palette);
    }

    // Channel for background threads to dispatch updates onto the layer-shell-slint main loop
    // (layer-shell-slint does not implement EventLoopProxy, so slint::invoke_from_event_loop is a no-op).
    enum HomescreenBgMsg {
        MonetPalette(MonetPalette),
        WallpapersScanned(Vec<String>, Vec<ScannedWallpaperPath>),
        PickedWallpaper(String),
        PickedFolder(String),
    }
    let (bg_tx, bg_rx) = std::sync::mpsc::channel::<HomescreenBgMsg>();
    let bg_poll_timer = Timer::default();
    {
        let ui_weak = ui_weak.clone();
        let app_drawer_weak = app_drawer_weak.clone();
        bg_poll_timer.start(TimerMode::Repeated, Duration::from_millis(80), move || {
            while let Ok(msg) = bg_rx.try_recv() {
                match msg {
                    HomescreenBgMsg::MonetPalette(palette) => {
                        if let Some(ui) = ui_weak.upgrade() {
                            let theme = Theme::get(&ui);
                            apply_monet_palette!(theme, palette.clone());
                        }
                        if let Some(drawer) = app_drawer_weak.upgrade() {
                            let theme = Theme::get(&drawer);
                            apply_monet_palette!(theme, palette);
                        }
                    }
                    HomescreenBgMsg::WallpapersScanned(folders, scanned_paths) => {
                        if let Some(ui) = ui_weak.upgrade() {
                            let folder_models = Rc::new(VecModel::default());
                            for f in &folders {
                                folder_models.push(FolderItem {
                                    path: f.clone().into(),
                                    is_custom: true,
                                });
                            }
                            ui.set_wallpaper_folders(ModelRc::from(folder_models));

                            let wp_models = Rc::new(VecModel::default());
                            for p in scanned_paths {
                                if let Ok(img) =
                                    slint::Image::load_from_path(std::path::Path::new(&p.path))
                                {
                                    wp_models.push(WallpaperItem {
                                        path: p.path.into(),
                                        name: p.name.into(),
                                        folder: p.folder.into(),
                                        thumbnail: img,
                                    });
                                }
                            }
                            ui.set_wallpapers(ModelRc::from(wp_models));
                        }
                    }
                    HomescreenBgMsg::PickedWallpaper(chosen) => {
                        if let Some(ui) = ui_weak.upgrade() {
                            ui.invoke_select_wallpaper(chosen.into());
                            ui.set_show_context_menu(false);
                        }
                    }
                    HomescreenBgMsg::PickedFolder(chosen) => {
                        if let Some(ui) = ui_weak.upgrade() {
                            ui.invoke_add_scan_folder(chosen.into());
                        }
                    }
                }
            }
        });
    }

    // Helper to dynamically extract Monet palette and sync to IPC + Theme
    let sync_monet_theme = {
        let bg_tx = bg_tx.clone();
        move |wallpaper_path: Option<std::path::PathBuf>| {
            let bg_tx = bg_tx.clone();
            std::thread::spawn(move || {
                let palette = match wallpaper_path {
                    Some(ref p) if p.exists() => MonetPalette::from_image_path(p)
                        .unwrap_or_else(|_| MonetPalette::default_dark()),
                    _ => MonetPalette::default_dark(),
                };
                let ipc_path = MonetPalette::default_ipc_path();
                let _ = palette.save_to_ipc_path(&ipc_path);
                let _ = bg_tx.send(HomescreenBgMsg::MonetPalette(palette));
            });
        }
    };

    // 3. Telemetry Clock (updates every second)
    let clock_timer = Timer::default();
    {
        let ui_weak = ui_weak.clone();
        let mut last_lang = penumbra_services::i18n::active_lang_code();
        let mut update_time = move || {
            let cur_lang = penumbra_services::i18n::active_lang_code();
            if cur_lang != last_lang {
                let _ = slint::select_bundled_translation(if cur_lang == "en" { "" } else { &cur_lang });
                last_lang = cur_lang;
            }
            let now = Local::now();
            let time_str = now.format("%H:%M").to_string();
            let date_str = penumbra_services::i18n::format_system_date(
                chrono::Datelike::year(&now),
                chrono::Datelike::month(&now) as usize,
                chrono::Datelike::day(&now),
                chrono::Datelike::weekday(&now).num_days_from_monday() as usize,
                false,
                &last_lang,
            );
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_time_str(time_str.into());
                ui.set_date_str(date_str.into());
            }
        };
        update_time();
        clock_timer.start(
            TimerMode::Repeated,
            Duration::from_millis(1000),
            update_time,
        );
    }

    // 4. Load persisted Layout Config
    let layout_config = Rc::new(RefCell::new(load_layout_config(&[])));
    ui.set_clock_widget_container(layout_config.borrow().clock_widget_container);
    let apps_list: Arc<RwLock<Vec<InstalledApp>>> = Arc::new(RwLock::new(Vec::new()));

    // Initial Wallpaper Load
    {
        let cfg = layout_config.borrow();
        let mut loaded = false;
        if !cfg.wallpaper_path.is_empty() {
            let wp_path = std::path::Path::new(&cfg.wallpaper_path);
            if wp_path.exists() {
                if let Ok(img) = slint::Image::load_from_path(wp_path) {
                    ui.set_has_wallpaper(true);
                    ui.set_wallpaper_image(img);
                    ui.set_current_wallpaper_path(cfg.wallpaper_path.clone().into());
                    if let Some(blurred_img) = load_blurred_wallpaper(wp_path) {
                        ui.set_has_blurred_wallpaper(true);
                        ui.set_wallpaper_blurred_image(blurred_img);
                    } else {
                        ui.set_has_blurred_wallpaper(false);
                    }
                    sync_monet_theme(Some(wp_path.to_path_buf()));
                    loaded = true;
                }
            }
        }
        if !loaded {
            let default_candidates = [
                "/usr/share/penumbra/assets/wallpaper.jpg",
                "assets/wallpaper.jpg",
                "/usr/share/wallpapers/penumbra/wallpaper.jpg",
            ];
            for cand in default_candidates {
                let p = std::path::Path::new(cand);
                if p.exists() {
                    if let Ok(img) = slint::Image::load_from_path(p) {
                        info!("Loaded default Penumbra wallpaper: {}", cand);
                        ui.set_has_wallpaper(true);
                        ui.set_wallpaper_image(img);
                        ui.set_current_wallpaper_path(cand.into());
                        if let Some(blurred_img) = load_blurred_wallpaper(p) {
                            ui.set_has_blurred_wallpaper(true);
                            ui.set_wallpaper_blurred_image(blurred_img);
                        } else {
                            ui.set_has_blurred_wallpaper(false);
                        }
                        sync_monet_theme(Some(p.to_path_buf()));
                        break;
                    }
                }
            }
        }
    }
    // Synchronous initial app discovery (~60ms) to guarantee apps are available on first frame
    let discovered = discover_installed_apps();
    info!("Synchronously loaded {} installed XDG applications", discovered.len());
    let initial_badges = penumbra_shell::widgets::load_notification_badges();
    let mut initial_slint_items = Vec::with_capacity(discovered.len());
    for app in discovered.iter() {
        let (has_icon, img) = if let Some(ref path) = app.icon_path {
            match load_app_icon(path) {
                Some(img) => (true, img),
                None => (false, slint::Image::default()),
            }
        } else {
            (false, slint::Image::default())
        };
        let count = penumbra_shell::widgets::badge_count_for(
            &initial_badges,
            &app.id,
            &app.name,
        );
        initial_slint_items.push(AppItem {
            id: app.id.clone().into(),
            name: app.name.clone().into(),
            has_icon,
            icon: img,
            has_badge: count > 0,
            badge_count: count,
        });
    }
    *apps_list.write().unwrap() = discovered;
    let initial_apps_rc = ModelRc::from(Rc::new(VecModel::from(initial_slint_items.clone())));
    ui.set_installed_apps(initial_apps_rc.clone());
    app_drawer.set_installed_apps(initial_apps_rc);
    let cached_all_apps = Rc::new(initial_slint_items);

    let refresh_recent_apps = {
        let app_drawer_weak = app_drawer_weak.clone();
        let cached_all_apps = Rc::clone(&cached_all_apps);
        Rc::new(move || {
            let recent_ids = penumbra_shell::widgets::load_recent_apps();
            let recent_items: Vec<AppItem> = recent_ids
                .iter()
                .filter_map(|rid| cached_all_apps.iter().find(|a| a.id.as_str() == rid).cloned())
                .take(4)
                .collect();
            if let Some(drawer) = app_drawer_weak.upgrade() {
                drawer.set_recent_apps(ModelRc::from(Rc::new(VecModel::from(recent_items))));
            }
        })
    };
    refresh_recent_apps();

    // Homescreen Widgets (built-in + community/Linux app JSON manifests)
    let widget_templates = Rc::new(penumbra_shell::widgets::discover_widget_templates());
    let placed_widgets = Rc::new(RefCell::new(penumbra_shell::widgets::load_placed_widgets()));
    {
        let tmpl_items: Vec<WidgetTemplateItem> = widget_templates
            .iter()
            .map(|t| WidgetTemplateItem {
                provider_id: t.id.clone().into(),
                title: t.title.clone().into(),
                subtitle: t.subtitle.clone().into(),
                kind: t.kind.clone().into(),
                cols: t.cols,
                rows: t.rows,
            })
            .collect();
        ui.set_widget_templates(ModelRc::from(Rc::new(VecModel::from(tmpl_items))));
    }
    let refresh_widgets = {
        let ui_weak = ui_weak.clone();
        let placed_widgets = Rc::clone(&placed_widgets);
        let widget_templates = Rc::clone(&widget_templates);
        Rc::new(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let time_str = ui.get_time_str().to_string();
                let date_str = ui.get_date_str().to_string();
                let items: Vec<WidgetItem> = placed_widgets
                    .borrow()
                    .iter()
                    .map(|pw| {
                        let tmpl = widget_templates
                            .iter()
                            .find(|t| t.id == pw.provider_id)
                            .cloned()
                            .unwrap_or(penumbra_shell::widgets::WidgetManifest {
                                id: pw.provider_id.clone(),
                                title: "Widget".into(),
                                subtitle: String::new(),
                                cols: pw.cols,
                                rows: pw.rows,
                                kind: "custom".into(),
                                exec: String::new(),
                                on_click: String::new(),
                            });
                        let (title, subtitle, value) =
                            penumbra_shell::widgets::evaluate_widget_content(
                                &tmpl, &time_str, &date_str,
                            );
                        WidgetItem {
                            id: pw.id.clone().into(),
                            provider_id: pw.provider_id.clone().into(),
                            title: title.into(),
                            subtitle: subtitle.into(),
                            value: value.into(),
                            kind: tmpl.kind.into(),
                            page: pw.page,
                            x: pw.x,
                            y: pw.y,
                            cols: pw.cols,
                            rows: pw.rows,
                            action_exec: tmpl.on_click.into(),
                        }
                    })
                    .collect();
                ui.set_widgets(ModelRc::from(Rc::new(VecModel::from(items))));
            }
        })
    };
    refresh_widgets();

    // Helper closure to synchronize Slint models with LayoutConfig
    let update_layout_models = {
        let ui_weak = ui_weak.clone();
        let apps_list = Arc::clone(&apps_list);
        let layout_config = Rc::clone(&layout_config);
        let placed_widgets = Rc::clone(&placed_widgets);
        Rc::new(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let cfg = layout_config.borrow();
                let apps = apps_list.read().unwrap();
                let badges = penumbra_shell::widgets::load_notification_badges();
                let dock_model = Rc::new(VecModel::default());
                for id in cfg.dock_apps.iter().take(4) {
                    dock_model.push(resolve_app_item(id, &apps, &badges));
                }
                ui.set_dock_apps(ModelRc::from(dock_model));

                let s = ui.window().scale_factor().max(1.0);
                let sz = ui.window().size();
                let cur_lw = (sz.width as f32 / s).max(1.0);
                let cur_lh = (sz.height as f32 / s).max(1.0);
                let is_landscape = cur_lw > cur_lh;
                let (l_cols, l_rows, _, _) = ShellLayoutConfig::grid_dimensions_for_viewport(
                    cur_lw, cur_lh, is_landscape,
                );
                let mut occupied: std::collections::HashSet<(i32, i32, i32)> =
                    std::collections::HashSet::new();
                if is_landscape {
                    for w in placed_widgets.borrow().iter() {
                        for cx in w.x..(w.x + w.cols) {
                            for cy in w.y..(w.y + w.rows) {
                                occupied.insert((w.page, cx, cy));
                            }
                        }
                    }
                }
                let mut alloc_landscape_cell = |page: i32, px: i32, py: i32| -> (i32, i32) {
                    if !is_landscape {
                        return (px, py);
                    }
                    if px >= 0 && px < l_cols && py >= 0 && py < l_rows && occupied.insert((page, px, py)) {
                        return (px, py);
                    }
                    // Prefer spacious right-side columns first, then any free cell
                    for cx in (4..l_cols).chain(0..4) {
                        for cy in 0..l_rows {
                            if occupied.insert((page, cx, cy)) {
                                return (cx, cy);
                            }
                        }
                    }
                    (px.clamp(0, l_cols - 1), py.clamp(0, l_rows - 1))
                };

                let home_model = Rc::new(VecModel::default());
                for entry in cfg.homescreen_apps.iter() {
                    let app_item = resolve_app_item(&entry.id, &apps, &badges);
                    let (ax, ay) = alloc_landscape_cell(entry.page, entry.x, entry.y);
                    home_model.push(HomescreenItem {
                        id: app_item.id.clone(),
                        name: app_item.name.clone(),
                        is_folder: false,
                        folder_id: "".into(),
                        page: entry.page,
                        x: ax,
                        y: ay,
                        has_icon: app_item.has_icon,
                        icon: app_item.icon.clone(),
                        folder_count: 0,
                        has_prev_1: false,
                        preview_1: slint::Image::default(),
                        has_prev_2: false,
                        preview_2: slint::Image::default(),
                        has_prev_3: false,
                        preview_3: slint::Image::default(),
                        has_prev_4: false,
                        preview_4: slint::Image::default(),
                        has_badge: app_item.has_badge,
                        badge_count: app_item.badge_count,
                    });
                }
                for folder in cfg.folders.iter() {
                    let p1 = folder.app_ids.first().map(|id| resolve_app_item(id, &apps, &badges));
                    let p2 = folder.app_ids.get(1).map(|id| resolve_app_item(id, &apps, &badges));
                    let p3 = folder.app_ids.get(2).map(|id| resolve_app_item(id, &apps, &badges));
                    let p4 = folder.app_ids.get(3).map(|id| resolve_app_item(id, &apps, &badges));
                    let folder_badge = p1.as_ref().map_or(0, |p| p.badge_count)
                        + p2.as_ref().map_or(0, |p| p.badge_count)
                        + p3.as_ref().map_or(0, |p| p.badge_count)
                        + p4.as_ref().map_or(0, |p| p.badge_count);

                    let (fx, fy) = alloc_landscape_cell(folder.page, folder.x, folder.y);
                    home_model.push(HomescreenItem {
                        id: folder.id.clone().into(),
                        name: folder.name.clone().into(),
                        is_folder: true,
                        folder_id: folder.id.clone().into(),
                        page: folder.page,
                        x: fx,
                        y: fy,
                        has_icon: false,
                        icon: slint::Image::default(),
                        folder_count: folder.app_ids.len() as i32,
                        has_prev_1: p1.as_ref().map_or(false, |p| p.has_icon),
                        preview_1: p1.map_or_else(slint::Image::default, |p| p.icon),
                        has_prev_2: p2.as_ref().map_or(false, |p| p.has_icon),
                        preview_2: p2.map_or_else(slint::Image::default, |p| p.icon),
                        has_prev_3: p3.as_ref().map_or(false, |p| p.has_icon),
                        preview_3: p3.map_or_else(slint::Image::default, |p| p.icon),
                        has_prev_4: p4.as_ref().map_or(false, |p| p.has_icon),
                        preview_4: p4.map_or_else(slint::Image::default, |p| p.icon),
                        has_badge: folder_badge > 0,
                        badge_count: folder_badge,
                    });
                }
                ui.set_homescreen_items(ModelRc::from(home_model));
                ui.set_num_pages(cfg.num_pages);
            }
        })
    };

    update_layout_models();

    let last_preview_key: Rc<RefCell<Option<(i32, i32, i32, bool, bool)>>> = Rc::new(RefCell::new(None));
    let reflow_engaged_cell: Rc<RefCell<Option<(i32, i32, i32)>>> = Rc::new(RefCell::new(None));

    let restore_homescreen_positions = {
        let ui_weak = ui_weak.clone();
        let layout_config = Rc::clone(&layout_config);
        let last_preview_key = Rc::clone(&last_preview_key);
        let reflow_engaged_cell = Rc::clone(&reflow_engaged_cell);
        Rc::new(move || {
            *last_preview_key.borrow_mut() = None;
            *reflow_engaged_cell.borrow_mut() = None;
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_drag_merge_active(false);
                let cfg = layout_config.borrow();
                let items_rc = ui.get_homescreen_items();
                if let Some(vec_model) = items_rc.as_any().downcast_ref::<VecModel<HomescreenItem>>() {
                    for i in 0..vec_model.row_count() {
                        if let Some(mut item) = vec_model.row_data(i) {
                            let id_str = item.id.as_str();
                            let orig = if item.is_folder {
                                cfg.folders.iter().find(|f| f.id == id_str).map(|f| (f.x, f.y))
                            } else {
                                cfg.homescreen_apps.iter().find(|a| a.id == id_str).map(|a| (a.x, a.y))
                            };
                            if let Some((ox, oy)) = orig {
                                if item.x != ox || item.y != oy {
                                    item.x = ox;
                                    item.y = oy;
                                    vec_model.set_row_data(i, item);
                                }
                            }
                        }
                    }
                }
            }
        })
    };

    let apply_drag_preview = {
        let ui_weak = ui_weak.clone();
        let layout_config = Rc::clone(&layout_config);
        let placed_widgets = Rc::clone(&placed_widgets);
        let last_preview_key = Rc::clone(&last_preview_key);
        let reflow_engaged_cell = Rc::clone(&reflow_engaged_cell);
        let restore = Rc::clone(&restore_homescreen_positions);
        Rc::new(move |dragged_id: &str, page: i32, sx: f32, sy: f32, allow_reflow: bool| {
            let (cur_lw, cur_lh, is_landscape) = ui_weak
                .upgrade()
                .map(|ui| {
                    let s = ui.window().scale_factor().max(1.0);
                    let sz = ui.window().size();
                    let w = (sz.width as f32 / s).max(1.0);
                    let h = (sz.height as f32 / s).max(1.0);
                    (w, h, w > h)
                })
                .unwrap_or((lw as f32, lh as f32, false));
            let in_dock = if is_landscape { sx >= cur_lw - 104.0 } else { sy >= cur_lh - 138.0 };
            let over_clock = !is_landscape && page == 0 && sy < 145.0;
            if in_dock || over_clock {
                restore();
                return;
            }
            let (col, row, is_merge_zone) = ShellLayoutConfig::cell_from_coords_for_viewport(
                page, sx, sy, cur_lw, cur_lh, is_landscape,
            );
            let widget_blocked: Vec<(i32, i32)> = placed_widgets
                .borrow()
                .iter()
                .filter(|w| w.page == page)
                .flat_map(|w| (w.x..w.x + w.cols).flat_map(move |cx| (w.y..w.y + w.rows).map(move |cy| (cx, cy))))
                .collect();
            if widget_blocked.contains(&(col, row)) {
                *reflow_engaged_cell.borrow_mut() = None;
                restore();
                return;
            }
            let cfg = layout_config.borrow();
            let occupied_by_other = cfg
                .homescreen_apps
                .iter()
                .any(|a| a.page == page && a.x == col && a.y == row && a.id != dragged_id)
                || cfg
                    .folders
                    .iter()
                    .any(|f| f.page == page && f.x == col && f.y == row && f.id != dragged_id);
            let effective_merge = occupied_by_other && is_merge_zone;
            let should_reflow = occupied_by_other
                && !effective_merge
                && (allow_reflow || *reflow_engaged_cell.borrow() == Some((page, col, row)));
            if should_reflow {
                *reflow_engaged_cell.borrow_mut() = Some((page, col, row));
            } else {
                *reflow_engaged_cell.borrow_mut() = None;
            }
            let key = (page, col, row, effective_merge, should_reflow);
            if *last_preview_key.borrow() == Some(key) {
                return;
            }
            *last_preview_key.borrow_mut() = Some(key);

            if let Some(ui) = ui_weak.upgrade() {
                ui.set_drag_merge_active(effective_merge);
                let reflow = if should_reflow {
                    Some(cfg.compute_reflow_positions_excluding(
                        dragged_id,
                        page,
                        col,
                        row,
                        &widget_blocked,
                    ))
                } else {
                    None
                };
                let items_rc = ui.get_homescreen_items();
                if let Some(vec_model) = items_rc.as_any().downcast_ref::<VecModel<HomescreenItem>>() {
                    for i in 0..vec_model.row_count() {
                        if let Some(mut item) = vec_model.row_data(i) {
                            if item.page != page || item.id.as_str() == dragged_id {
                                continue;
                            }
                            let id_str = item.id.as_str();
                            let target = if let Some(ref map) = reflow {
                                map.get(id_str).copied()
                            } else if item.is_folder {
                                cfg.folders.iter().find(|f| f.id == id_str).map(|f| (f.x, f.y))
                            } else {
                                cfg.homescreen_apps.iter().find(|a| a.id == id_str).map(|a| (a.x, a.y))
                            };
                            if let Some((nx, ny)) = target {
                                if item.x != nx || item.y != ny {
                                    item.x = nx;
                                    item.y = ny;
                                    vec_model.set_row_data(i, item);
                                }
                            }
                        }
                    }
                }
            }
        })
    };

    {
        let apply = Rc::clone(&apply_drag_preview);
        ui.on_drag_preview_updated(move |id, page, sx, sy, allow_reflow| {
            apply(id.as_str(), page, sx, sy, allow_reflow);
        });
    }
    {
        let restore = Rc::clone(&restore_homescreen_positions);
        ui.on_drag_preview_cleared(move || {
            restore();
        });
    }

    // Wallpaper Refresh Helper
    let refresh_wallpapers = {
        let bg_tx = bg_tx.clone();
        let layout_config = Rc::clone(&layout_config);
        Rc::new(move || {
            let folders = layout_config.borrow().wallpaper_folders.clone();
            let bg_tx = bg_tx.clone();
            std::thread::spawn(move || {
                let scanned_paths = scan_wallpaper_paths_from_folders(&folders);
                let _ = bg_tx.send(HomescreenBgMsg::WallpapersScanned(folders, scanned_paths));
            });
        })
    };

    refresh_wallpapers();

    // Default browse path for file picker
    let default_browse = std::env::var("HOME").unwrap_or_else(|_| "/home/nyl".to_string());
    ui.set_current_browse_path(default_browse.into());

    // 5. Initial App Models Synced

    // 6. App Click / Launching
    {
        let apps_list = Arc::clone(&apps_list);
        let refresh_recent = Rc::clone(&refresh_recent_apps);
        ui.on_app_clicked(move |app_id_slint| {
            let path = penumbra_shell::ipc::runtime_path("penumbra-keyboard-cmd");
            let _ = std::fs::write(path, "hide");
            let app_id = app_id_slint.as_str();
            info!("Launching application from homescreen: '{}'", app_id);
            let app_opt = {
                let apps = apps_list.read().unwrap();
                apps.iter()
                    .find(|a| {
                        a.id.eq_ignore_ascii_case(app_id) || a.name.eq_ignore_ascii_case(app_id)
                    })
                    .cloned()
            }
            .or_else(|| find_single_app(app_id));

            if let Some(ref target_app) = app_opt {
                penumbra_shell::widgets::record_recent_app(&target_app.id);
                refresh_recent();
                activate_or_launch_app(target_app);
            } else {
                warn!("Could not resolve app '{}' to launch", app_id);
            }
        });
    }

    // Widget Add / Remove / Click Handlers
    {
        let ui_weak = ui_weak.clone();
        let placed_widgets = Rc::clone(&placed_widgets);
        let widget_templates = Rc::clone(&widget_templates);
        let refresh_w = Rc::clone(&refresh_widgets);
        ui.on_add_widget(move |provider_id| {
            let pid = provider_id.as_str();
            if let Some(tmpl) = widget_templates.iter().find(|t| t.id == pid) {
                let page = ui_weak.upgrade().map(|u| u.get_current_page()).unwrap_or(0);
                let mut list = placed_widgets.borrow_mut();
                let next_y = list
                    .iter()
                    .filter(|w| w.page == page)
                    .map(|w| w.y + w.rows)
                    .max()
                    .unwrap_or(0)
                    .min(4);
                let id = format!(
                    "w-{}-{}",
                    pid.replace(':', "-"),
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_millis())
                        .unwrap_or(0)
                );
                list.push(penumbra_shell::widgets::PlacedWidget {
                    id,
                    provider_id: pid.to_string(),
                    page,
                    x: 0,
                    y: next_y,
                    cols: tmpl.cols,
                    rows: tmpl.rows,
                });
                penumbra_shell::widgets::save_placed_widgets(&list);
                drop(list);
                refresh_w();
            }
        });
    }
    {
        let placed_widgets = Rc::clone(&placed_widgets);
        let refresh_w = Rc::clone(&refresh_widgets);
        ui.on_remove_widget(move |widget_id| {
            let mut list = placed_widgets.borrow_mut();
            list.retain(|w| w.id != widget_id.as_str());
            penumbra_shell::widgets::save_placed_widgets(&list);
            drop(list);
            refresh_w();
        });
    }
    {
        let placed_widgets = Rc::clone(&placed_widgets);
        let refresh_w = Rc::clone(&refresh_widgets);
        ui.on_move_widget(move |widget_id, nx, ny| {
            let mut list = placed_widgets.borrow_mut();
            if let Some(w) = list.iter_mut().find(|w| w.id == widget_id.as_str()) {
                w.x = nx.max(0);
                w.y = ny.max(0);
            }
            penumbra_shell::widgets::save_placed_widgets(&list);
            drop(list);
            refresh_w();
        });
    }
    {
        let placed_widgets = Rc::clone(&placed_widgets);
        let refresh_w = Rc::clone(&refresh_widgets);
        ui.on_resize_widget(move |widget_id, nx, ny, nc, nr| {
            let mut list = placed_widgets.borrow_mut();
            if let Some(w) = list.iter_mut().find(|w| w.id == widget_id.as_str()) {
                w.x = nx.max(0);
                w.y = ny.max(0);
                w.cols = nc.max(1);
                w.rows = nr.max(1);
            }
            penumbra_shell::widgets::save_placed_widgets(&list);
            drop(list);
            refresh_w();
        });
    }
    {
        let placed_widgets = Rc::clone(&placed_widgets);
        let widget_templates = Rc::clone(&widget_templates);
        let ui_weak = ui_weak.clone();
        ui.on_widget_clicked(move |widget_id| {
            let wid = widget_id.as_str();
            if let Some(pw) = placed_widgets.borrow().iter().find(|w| w.id == wid) {
                if let Some(tmpl) = widget_templates.iter().find(|t| t.id == pw.provider_id) {
                    if !tmpl.on_click.is_empty() {
                        if let Some(ui) = ui_weak.upgrade() {
                            ui.invoke_app_clicked(tmpl.on_click.clone().into());
                        }
                    }
                }
            }
        });
    }

    // Pulldown gesture on homescreen is managed strictly at compositor level (Phase 7)
    ui.on_homescreen_pulled_down(|_| {});
    ui.on_homescreen_pull_released(|| {});

    // 7. Dock & Homescreen Drag-and-Drop Handlers
    {
        let ui_weak = ui_weak.clone();
        let layout_config = Rc::clone(&layout_config);
        let update_ui = update_layout_models.clone();
        let reject_timer = Rc::new(Timer::default());

        ui.on_app_pinned_to_dock(move |app_id_slint| {
            let app_id = app_id_slint.as_str().to_string();
            if app_id.trim().is_empty() {
                update_ui();
                return;
            }
            let mut cfg = layout_config.borrow_mut();
            if cfg.dock_apps.len() >= 4 {
                info!("Bottom Dock is full! Rejecting pin for '{}'", app_id);
                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_reject_dock_drop(true);
                    let ui_weak = ui_weak.clone();
                    let reject_timer = reject_timer.clone();
                    reject_timer.start(
                        TimerMode::SingleShot,
                        Duration::from_millis(600),
                        move || {
                            if let Some(ui) = ui_weak.upgrade() {
                                ui.set_reject_dock_drop(false);
                            }
                        },
                    );
                }
            } else if !cfg.dock_apps.contains(&app_id) {
                info!("Pinning app '{}' to bottom dock", app_id);
                cfg.dock_apps.push(app_id.clone());
                cfg.homescreen_apps.retain(|e| e.id != app_id);
                for folder in cfg.folders.iter_mut() {
                    folder.app_ids.retain(|id| id != &app_id);
                }
                cfg.folders.retain(|f| !f.app_ids.is_empty());
                save_layout_config(&cfg);
                drop(cfg);
                update_ui();
            }
        });
    }

    {
        let layout_config = Rc::clone(&layout_config);
        let update_ui = update_layout_models.clone();
        let ui_weak_dock = ui_weak.clone();
        ui.on_app_reordered_in_dock(move |app_id_slint, pos| {
            let app_id = app_id_slint.as_str().to_string();
            if app_id.trim().is_empty() {
                update_ui();
                return;
            }
            let (cur_lw, cur_lh, is_landscape) = ui_weak_dock
                .upgrade()
                .map(|ui| {
                    let s = ui.window().scale_factor().max(1.0);
                    let sz = ui.window().size();
                    let w = (sz.width as f32 / s).max(1.0);
                    let h = (sz.height as f32 / s).max(1.0);
                    (w, h, w > h)
                })
                .unwrap_or((lw as f32, lh as f32, false));
            let mut cfg = layout_config.borrow_mut();
            let n = cfg.dock_apps.len();
            if n > 1 {
                if let Some(old_idx) = cfg.dock_apps.iter().position(|id| id == &app_id) {
                    let (start, span) = if is_landscape {
                        let dock_h = (cur_lh - 80.0).min(328.0);
                        let dock_y = 44.0 + (cur_lh - 76.0 - dock_h) * 0.5 + 16.0;
                        (dock_y, (dock_h - 32.0).max(1.0))
                    } else {
                        let dock_w = (cur_lw - 24.0).min(400.0);
                        let dock_x = (cur_lw - dock_w) * 0.5 + 12.0;
                        (dock_x, (dock_w - 24.0).max(1.0))
                    };
                    let slot_span = span / (n as f32);
                    let target_idx = (((pos - start) / slot_span).floor() as isize)
                        .clamp(0, (n as isize) - 1) as usize;
                    if old_idx != target_idx {
                        let item = cfg.dock_apps.remove(old_idx);
                        cfg.dock_apps.insert(target_idx, item);
                        cfg.sanitize();
                        save_layout_config(&cfg);
                    }
                }
            }
            drop(cfg);
            update_ui();
        });
    }

    {
        let layout_config = Rc::clone(&layout_config);
        let placed_widgets = Rc::clone(&placed_widgets);
        let update_ui = update_layout_models.clone();
        let last_preview_key = Rc::clone(&last_preview_key);
        let reflow_engaged_cell = Rc::clone(&reflow_engaged_cell);
        let ui_weak = ui_weak.clone();
        ui.on_app_dropped_on_homescreen(move |app_id_slint, page, sx, sy| {
            *last_preview_key.borrow_mut() = None;
            let was_reflow_engaged = reflow_engaged_cell.borrow_mut().take();
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_drag_merge_active(false);
            }
            let app_id = app_id_slint.as_str().to_string();
            if app_id.trim().is_empty() {
                update_ui();
                return;
            }
            let mut cfg = layout_config.borrow_mut();
            let (cur_lw, cur_lh, is_landscape) = ui_weak
                .upgrade()
                .map(|ui| {
                    let s = ui.window().scale_factor().max(1.0);
                    let sz = ui.window().size();
                    let w = (sz.width as f32 / s).max(1.0);
                    let h = (sz.height as f32 / s).max(1.0);
                    (w, h, w > h)
                })
                .unwrap_or((lw as f32, lh as f32, false));
            let (col, row, is_merge_zone) = ShellLayoutConfig::cell_from_coords_for_viewport(
                page, sx, sy, cur_lw, cur_lh, is_landscape,
            );
            let widget_blocked: Vec<(i32, i32)> = placed_widgets
                .borrow()
                .iter()
                .filter(|w| w.page == page)
                .flat_map(|w| (w.x..w.x + w.cols).flat_map(move |cx| (w.y..w.y + w.rows).map(move |cy| (cx, cy))))
                .collect();
            if widget_blocked.contains(&(col, row)) {
                info!(
                    "Ignoring drop of '{}' at page={}, cell=({}, {}) inside widget boundary",
                    app_id, page, col, row
                );
                drop(cfg);
                update_ui();
                return;
            }
            // If dragged from the dock onto the homescreen, move it out of the dock.
            cfg.dock_apps.retain(|d| d != &app_id);

            let existing_folder = cfg
                .folders
                .iter()
                .find(|f| f.page == page && f.x == col && f.y == row)
                .cloned();
            let existing_app = cfg
                .homescreen_apps
                .iter()
                .find(|e| e.page == page && e.x == col && e.y == row)
                .cloned();
            let is_folder = cfg.folders.iter().any(|f| f.id == app_id);

            if is_folder {
                info!(
                    "Moving folder '{}' to page={}, cell=({}, {}), merge={}",
                    app_id, page, col, row, is_merge_zone
                );
                if let Some(target_folder) = existing_folder {
                    if target_folder.id != app_id && is_merge_zone {
                        // Merging into another folder: transfer app_ids and remove dragged folder
                        let source_apps = cfg
                            .folders
                            .iter()
                            .find(|f| f.id == app_id)
                            .map(|f| f.app_ids.clone())
                            .unwrap_or_default();
                        if let Some(tf) = cfg.folders.iter_mut().find(|f| f.id == target_folder.id)
                        {
                            for aid in source_apps {
                                if !tf.app_ids.contains(&aid) {
                                    tf.app_ids.push(aid);
                                }
                            }
                        }
                        cfg.folders.retain(|f| f.id != app_id);
                    } else {
                        cfg.make_room_at_excluding(&app_id, page, col, row, &widget_blocked);
                        cfg.place_or_move_folder(&app_id, page, col, row);
                    }
                } else if let Some(target_app) = existing_app {
                    if is_merge_zone {
                        // Dropped folder onto an existing app center: merge app into folder
                        if let Some(f) = cfg.folders.iter_mut().find(|f| f.id == app_id) {
                            if !f.app_ids.contains(&target_app.id) {
                                f.app_ids.push(target_app.id.clone());
                            }
                        }
                        cfg.homescreen_apps.retain(|e| e.id != target_app.id);
                    } else {
                        cfg.make_room_at_excluding(&app_id, page, col, row, &widget_blocked);
                    }
                    cfg.place_or_move_folder(&app_id, page, col, row);
                } else {
                    // Empty space: simply move the folder!
                    cfg.place_or_move_folder(&app_id, page, col, row);
                }
            } else {
                // Dragged item is an application
                let reflow_here = was_reflow_engaged == Some((page, col, row));
                if let Some(folder) = existing_folder {
                    if !reflow_here && is_merge_zone && folder.id != app_id {
                        info!("Adding app '{}' to folder '{}'", app_id, folder.id);
                        cfg.add_to_folder(&folder.id, &app_id);
                    } else {
                        cfg.make_room_at_excluding(&app_id, page, col, row, &widget_blocked);
                        cfg.place_or_move_app(&app_id, page, col, row);
                    }
                } else if let Some(target_app) = existing_app {
                    if !reflow_here && is_merge_zone && target_app.id != app_id {
                        info!(
                            "Merging apps '{}' and '{}' into new folder",
                            target_app.id, app_id
                        );
                        cfg.merge_into_folder(&target_app.id, &app_id, page, col, row);
                    } else {
                        cfg.make_room_at_excluding(&app_id, page, col, row, &widget_blocked);
                        cfg.place_or_move_app(&app_id, page, col, row);
                    }
                } else {
                    cfg.place_or_move_app(&app_id, page, col, row);
                }
            }

            cfg.sanitize();
            save_layout_config(&cfg);
            drop(cfg);
            update_ui();
        });
    }

    {
        let layout_config = Rc::clone(&layout_config);
        let update_ui = update_layout_models.clone();
        ui.on_app_removed_from_dock(move |app_id_slint| {
            let app_id = app_id_slint.as_str();
            let mut cfg = layout_config.borrow_mut();
            cfg.dock_apps.retain(|id| id != app_id);
            save_layout_config(&cfg);
            drop(cfg);
            update_ui();
        });
    }

    {
        let layout_config = Rc::clone(&layout_config);
        let update_ui = update_layout_models.clone();
        ui.on_app_removed_from_homescreen(move |app_id_slint| {
            let app_id = app_id_slint.as_str();
            let mut cfg = layout_config.borrow_mut();
            cfg.homescreen_apps.retain(|e| e.id != app_id);
            cfg.folders.retain(|f| f.id != app_id);
            save_layout_config(&cfg);
            drop(cfg);
            update_ui();
        });
    }

    {
        let layout_config = Rc::clone(&layout_config);
        let update_ui = update_layout_models.clone();
        ui.on_folder_renamed(move |fid_slint, name_slint| {
            let fid = fid_slint.as_str();
            let name = name_slint.as_str();
            let mut cfg = layout_config.borrow_mut();
            if let Some(f) = cfg.folders.iter_mut().find(|f| f.id == fid) {
                f.name = name.to_string();
                save_layout_config(&cfg);
            }
            drop(cfg);
            update_ui();
        });
    }

    // 8. Folders: Open and remove items
    {
        let ui_weak = ui_weak.clone();
        let layout_config = Rc::clone(&layout_config);
        let apps_list = Arc::clone(&apps_list);
        ui.on_open_folder_requested(move |folder_id_slint| {
            let folder_id = folder_id_slint.as_str();
            if let Some(ui) = ui_weak.upgrade() {
                let cfg = layout_config.borrow();
                if let Some(folder) = cfg.folders.iter().find(|f| f.id == folder_id) {
                    let folder_apps = Rc::new(VecModel::default());
                    let apps = apps_list.read().unwrap();
                    let badges = penumbra_shell::widgets::load_notification_badges();
                    for id in &folder.app_ids {
                        folder_apps.push(resolve_app_item(id, &apps, &badges));
                    }
                    ui.set_open_folder_id(folder.id.clone().into());
                    ui.set_open_folder_name(folder.name.clone().into());
                    ui.set_open_folder_apps(ModelRc::from(folder_apps));
                    ui.set_is_folder_open(true);
                }
            }
        });
    }

    {
        let ui_weak = ui_weak.clone();
        let layout_config = Rc::clone(&layout_config);
        let apps_list = Arc::clone(&apps_list);
        let update_ui = update_layout_models.clone();
        ui.on_folder_item_removed(move |folder_id_slint, app_id_slint| {
            let folder_id = folder_id_slint.as_str();
            let app_id = app_id_slint.as_str();
            let mut cfg = layout_config.borrow_mut();
            if let Some(folder) = cfg.folders.iter_mut().find(|f| f.id == folder_id) {
                folder.app_ids.retain(|id| id != app_id);
                if folder.app_ids.is_empty() {
                    let fid = folder.id.clone();
                    cfg.folders.retain(|f| f.id != fid);
                }
                save_layout_config(&cfg);
            }

            if let Some(ui) = ui_weak.upgrade() {
                if let Some(folder) = cfg.folders.iter().find(|f| f.id == folder_id) {
                    let folder_apps = Rc::new(VecModel::default());
                    let apps = apps_list.read().unwrap();
                    let badges = penumbra_shell::widgets::load_notification_badges();
                    for id in &folder.app_ids {
                        folder_apps.push(resolve_app_item(id, &apps, &badges));
                    }
                    ui.set_open_folder_apps(ModelRc::from(folder_apps));
                } else {
                    ui.set_is_folder_open(false);
                }
            }
            drop(cfg);
            update_ui();
        });
    }

    {
        let ui_weak = ui_weak.clone();
        let layout_config = Rc::clone(&layout_config);
        let apps_list = Arc::clone(&apps_list);
        let update_ui = update_layout_models.clone();
        ui.on_folder_apps_reordered(move |folder_id_slint, from_idx_slint, to_idx_slint| {
            let folder_id = folder_id_slint.as_str();
            let from_idx = from_idx_slint as usize;
            let to_idx = to_idx_slint as usize;
            let mut cfg = layout_config.borrow_mut();
            if cfg.reorder_folder_apps(folder_id, from_idx, to_idx) {
                save_layout_config(&cfg);
                if let Some(ui) = ui_weak.upgrade() {
                    if let Some(folder) = cfg.folders.iter().find(|f| f.id == folder_id) {
                        let folder_apps = Rc::new(VecModel::default());
                        let apps = apps_list.read().unwrap();
                        let badges = penumbra_shell::widgets::load_notification_badges();
                        for id in &folder.app_ids {
                            folder_apps.push(resolve_app_item(id, &apps, &badges));
                        }
                        ui.set_open_folder_apps(ModelRc::from(folder_apps));
                    }
                }
                drop(cfg);
                update_ui();
            }
        });
    }

    // 9. Search query filtering & Accepted launch (Instant In-Memory Filter)
    {
        let ui_weak = ui_weak.clone();
        let cached_all_apps = Rc::clone(&cached_all_apps);
        ui.on_app_search_query_changed(move |query_slint| {
            let path = penumbra_shell::ipc::runtime_path("penumbra-keyboard-cmd");
            let _ = std::fs::write(path, "show");
            let query = query_slint.as_str().trim().to_lowercase();
            if let Some(ui) = ui_weak.upgrade() {
                let filtered: Vec<AppItem> = if query.is_empty() {
                    cached_all_apps.as_ref().clone()
                } else {
                    cached_all_apps
                        .iter()
                        .filter(|a| {
                            a.name.to_lowercase().contains(&query)
                                || a.id.to_lowercase().contains(&query)
                        })
                        .cloned()
                        .collect()
                };
                ui.set_installed_apps(ModelRc::from(Rc::new(VecModel::from(filtered))));
            }
        });

        ui.on_app_search_focused(|| {
            let path = penumbra_shell::ipc::runtime_path("penumbra-keyboard-cmd");
            let _ = std::fs::write(path, "show");
            let _ = std::process::Command::new("gdbus")
                .args([
                    "call", "--session",
                    "--dest", "sm.puri.OSK0",
                    "--object-path", "/sm/puri/OSK0",
                    "--method", "sm.puri.OSK0.SetVisible",
                    "true",
                ])
                .spawn();
            info!("Search input focused in homescreen -> showing virtual keyboard");
        });
    }

    {
        let apps_list = Arc::clone(&apps_list);
        ui.on_app_search_accepted(move |query_slint| {
            let query = query_slint.as_str().trim().to_lowercase();
            if query.is_empty() {
                return;
            }
            let app_opt = {
                let apps = apps_list.read().unwrap();
                apps.iter()
                    .find(|a| {
                        a.name.to_lowercase().starts_with(&query)
                            || a.id.to_lowercase().contains(&query)
                    })
                    .cloned()
            };
            if let Some(target) = app_opt {
                info!("Launching search match '{}'", target.name);
                activate_or_launch_app(&target);
            }
        });
    }

    // 10. Wallpaper Callbacks
    {
        let ui_weak = ui_weak.clone();
        let layout_config = Rc::clone(&layout_config);
        let sync_theme = sync_monet_theme.clone();
        ui.on_select_wallpaper(move |path_slint| {
            let path_str = path_slint.as_str().to_string();
            let path = std::path::Path::new(&path_str);
            if path.exists() {
                if let Ok(img) = slint::Image::load_from_path(path) {
                    if let Some(ui) = ui_weak.upgrade() {
                        ui.set_has_wallpaper(true);
                        ui.set_wallpaper_image(img);
                        ui.set_current_wallpaper_path(path_str.clone().into());
                        if let Some(blurred_img) = load_blurred_wallpaper(path) {
                            ui.set_has_blurred_wallpaper(true);
                            ui.set_wallpaper_blurred_image(blurred_img);
                        } else {
                            ui.set_has_blurred_wallpaper(false);
                        }
                    }
                    let mut cfg = layout_config.borrow_mut();
                    cfg.set_wallpaper(&path_str);
                    save_layout_config(&cfg);
                    info!("Wallpaper updated and saved: {}", path_str);
                    sync_theme(Some(path.to_path_buf()));
                }
            }
        });
    }

    {
        let ui_weak = ui_weak.clone();
        let layout_config = Rc::clone(&layout_config);
        let sync_theme = sync_monet_theme.clone();
        ui.on_clear_wallpaper(move || {
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_has_wallpaper(false);
                ui.set_has_blurred_wallpaper(false);
                ui.set_current_wallpaper_path("".into());
            }
            let mut cfg = layout_config.borrow_mut();
            cfg.set_wallpaper("");
            save_layout_config(&cfg);
            info!("Wallpaper cleared");
            sync_theme(None);
        });
    }

    {
        let ui_weak = ui_weak.clone();
        ui.on_browse_to(move |target_slint| {
            if let Some(ui) = ui_weak.upgrade() {
                let target = target_slint.as_str();
                let current = ui.get_current_browse_path();
                let next_path = if target == ".." {
                    std::path::Path::new(current.as_str())
                        .parent()
                        .map(|p| p.to_path_buf())
                        .unwrap_or_else(|| std::path::PathBuf::from("/"))
                } else {
                    std::path::PathBuf::from(target)
                };

                if next_path.is_dir() {
                    let path_str = next_path.to_string_lossy().to_string();
                    ui.set_current_browse_path(path_str.into());
                    let raw_entries = read_file_browser_entries(&next_path);
                    let entries: Vec<FileEntry> = raw_entries
                        .into_iter()
                        .map(|e| FileEntry {
                            name: e.name.into(),
                            path: e.path.into(),
                            is_dir: e.is_dir,
                            is_image: e.is_image,
                            size_str: e.size_str.into(),
                        })
                        .collect();
                    ui.set_file_entries(ModelRc::from(Rc::new(VecModel::from(entries))));
                }
            }
        });
    }

    {
        let layout_config = Rc::clone(&layout_config);
        let refresh_wp = refresh_wallpapers.clone();
        ui.on_add_scan_folder(move |folder_slint| {
            let folder_str = folder_slint.as_str().to_string();
            let path = std::path::Path::new(&folder_str);
            if path.is_dir() {
                let mut cfg = layout_config.borrow_mut();
                cfg.add_wallpaper_folder(&folder_str);
                save_layout_config(&cfg);
                drop(cfg);
                info!("Added custom wallpaper directory: {}", folder_str);
                refresh_wp();
            }
        });
    }

    {
        let layout_config = Rc::clone(&layout_config);
        let refresh_wp = refresh_wallpapers.clone();
        ui.on_remove_scan_folder(move |folder_slint| {
            let folder_str = folder_slint.as_str();
            let mut cfg = layout_config.borrow_mut();
            cfg.remove_wallpaper_folder(folder_str);
            save_layout_config(&cfg);
            drop(cfg);
            info!("Removed wallpaper directory: {}", folder_str);
            refresh_wp();
        });
    }

    {
        let refresh_wp = refresh_wallpapers.clone();
        let layout_config = Rc::clone(&layout_config);
        ui.on_rescan_wallpapers(move || {
            info!("Rescanning wallpaper directories...");
            let disk_cfg = load_layout_config(&[]);
            {
                let mut cur = layout_config.borrow_mut();
                if disk_cfg.wallpaper_folders != cur.wallpaper_folders {
                    cur.wallpaper_folders = disk_cfg.wallpaper_folders;
                }
            }
            refresh_wp();
        });
    }

    {
        let bg_tx = bg_tx.clone();
        ui.on_pick_wallpaper_via_portal(move || {
            let bg_tx = bg_tx.clone();
            let wayland_display = std::env::var("WAYLAND_DISPLAY")
                .unwrap_or_else(|_| "wayland-penumbra-0".to_string());
            std::thread::spawn(move || {
                match std::process::Command::new("penumbra-files")
                    .args(["--chooser", "open", "--title", "Choose Wallpaper"])
                    .env("WAYLAND_DISPLAY", &wayland_display)
                    .output()
                {
                    Ok(o) if o.status.success() => {
                        let chosen = String::from_utf8_lossy(&o.stdout)
                            .lines()
                            .last()
                            .map(|s| s.trim().to_string())
                            .unwrap_or_default();
                        if !chosen.is_empty() {
                            let _ = bg_tx.send(HomescreenBgMsg::PickedWallpaper(chosen));
                        }
                    }
                    Ok(o) => {
                        warn!(
                            "Wallpaper chooser exited with {}: {}",
                            o.status,
                            String::from_utf8_lossy(&o.stderr).trim()
                        );
                    }
                    Err(e) => {
                        warn!("Failed to spawn penumbra-files wallpaper chooser: {}", e);
                    }
                }
            });
        });
    }

    {
        let bg_tx = bg_tx.clone();
        ui.on_add_folder_via_portal(move || {
            let bg_tx = bg_tx.clone();
            let wayland_display = std::env::var("WAYLAND_DISPLAY")
                .unwrap_or_else(|_| "wayland-penumbra-0".to_string());
            std::thread::spawn(move || {
                match std::process::Command::new("penumbra-files")
                    .args(["--chooser", "folder", "--title", "Select Wallpaper Folder"])
                    .env("WAYLAND_DISPLAY", &wayland_display)
                    .output()
                {
                    Ok(o) if o.status.success() => {
                        let chosen = String::from_utf8_lossy(&o.stdout)
                            .lines()
                            .last()
                            .map(|s| s.trim().to_string())
                            .unwrap_or_default();
                        info!("Folder chooser returned: {:?}", chosen);
                        if !chosen.is_empty() {
                            let _ = bg_tx.send(HomescreenBgMsg::PickedFolder(chosen));
                        }
                    }
                    Ok(o) => {
                        warn!(
                            "Folder chooser exited with {}: {}",
                            o.status,
                            String::from_utf8_lossy(&o.stderr).trim()
                        );
                    }
                    Err(e) => {
                        warn!("Failed to spawn penumbra-files folder chooser: {}", e);
                    }
                }
            });
        });
    }

    {
        let ui_weak = ui_weak.clone();
        let layout_config = Rc::clone(&layout_config);
        ui.on_toggle_clock_widget_container(move |enabled| {
            {
                let mut cfg = layout_config.borrow_mut();
                cfg.clock_widget_container = enabled;
                save_layout_config(&cfg);
            }
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_clock_widget_container(enabled);
            }
        });
    }

    // Watch layout.json for external wallpaper/folder updates from Penumbra Settings
    let layout_sync_timer = Timer::default();
    {
        let ui_weak = ui_weak.clone();
        let layout_config = Rc::clone(&layout_config);
        let refresh_wp = refresh_wallpapers.clone();
        let sync_theme = sync_monet_theme.clone();
        let cfg_path = penumbra_shell::config::get_layout_config_path();
        let mut last_mtime = std::fs::metadata(&cfg_path).and_then(|m| m.modified()).ok();
        layout_sync_timer.start(TimerMode::Repeated, Duration::from_millis(1000), move || {
            let cur_mtime = std::fs::metadata(&cfg_path).and_then(|m| m.modified()).ok();
            if cur_mtime == last_mtime {
                return;
            }
            last_mtime = cur_mtime;
            let disk_cfg = load_layout_config(&[]);
            let mut cur_cfg = layout_config.borrow_mut();
            let wp_changed = disk_cfg.wallpaper_path != cur_cfg.wallpaper_path;
            let folders_changed = disk_cfg.wallpaper_folders != cur_cfg.wallpaper_folders;
            let clock_container_changed =
                disk_cfg.clock_widget_container != cur_cfg.clock_widget_container;
            if wp_changed {
                cur_cfg.wallpaper_path = disk_cfg.wallpaper_path.clone();
            }
            if folders_changed {
                cur_cfg.wallpaper_folders = disk_cfg.wallpaper_folders.clone();
            }
            if clock_container_changed {
                cur_cfg.clock_widget_container = disk_cfg.clock_widget_container;
            }
            drop(cur_cfg);
            if clock_container_changed {
                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_clock_widget_container(disk_cfg.clock_widget_container);
                }
            }

            if wp_changed {
                let wp_str = disk_cfg.wallpaper_path;
                let wp_path = std::path::Path::new(&wp_str);
                if !wp_str.is_empty() && wp_path.exists() {
                    if let Ok(img) = slint::Image::load_from_path(wp_path) {
                        if let Some(ui) = ui_weak.upgrade() {
                            ui.set_has_wallpaper(true);
                            ui.set_wallpaper_image(img);
                            ui.set_current_wallpaper_path(wp_str.clone().into());
                            if let Some(blurred) = load_blurred_wallpaper(wp_path) {
                                ui.set_has_blurred_wallpaper(true);
                                ui.set_wallpaper_blurred_image(blurred);
                            } else {
                                ui.set_has_blurred_wallpaper(false);
                            }
                        }
                        sync_theme(Some(wp_path.to_path_buf()));
                    }
                } else {
                    if let Some(ui) = ui_weak.upgrade() {
                        ui.set_has_wallpaper(false);
                        ui.set_has_blurred_wallpaper(false);
                        ui.set_current_wallpaper_path("".into());
                    }
                    sync_theme(None);
                }
            }
            if folders_changed {
                refresh_wp();
            }
        });
    }

    // 11. Tasks & Overview synchronization
    {
        ui.on_select_task(move |task_id| {
            info!("Overview: Focusing task {}", task_id);
            let _ = send_command(&format!("focus {}", task_id));
            let mut state = ShellState::load();
            state.mode = PhoneMode::App;
            let _ = state.save();
        });
    }

    {
        ui.on_close_task(move |task_id| {
            info!("Overview: Closing task {}", task_id);
            let _ = send_command(&format!("close {}", task_id));
        });
    }

    {
        ui.on_clear_all_recents(move || {
            info!("Overview: Closing all tasks");
            let _ = send_command("close-all");
            let mut state = ShellState::load();
            state.mode = PhoneMode::Home;
            let _ = state.save();
        });
    }

    {
        ui.on_resume_active_task(move || {
            let mut state = ShellState::load();
            state.mode = PhoneMode::App;
            let _ = state.save();
        });
    }

    // 11. Spring physics engine for overview carousel flick momentum & magnetic snap
    // Underdamped spring-damper system: stiffness 280.0, damping: 26.0 (F = -k*(x - target) - c*v)
    let spring_state = Rc::new(RefCell::new(Spring::from_physics(680.0, 44.0, 1.0)));
    let spring_timer = Rc::new(RefCell::new(Timer::default()));
    let last_spring_time = Rc::new(RefCell::new(Instant::now()));

    {
        let spring_timer = Rc::clone(&spring_timer);
        ui.on_overview_scroll_changed(move |scroll, is_dragging| {
            if is_dragging {
                spring_timer.borrow().stop();
            }
            let mut state = ShellState::load();
            state.overview_scroll = scroll as f64;
            state.overview_index = (scroll.round().max(0.0)) as usize;
            state.is_dragging = is_dragging;
            let _ = state.save();
        });
    }

    {
        let ui_weak = ui_weak.clone();
        let spring_state = Rc::clone(&spring_state);
        let spring_timer = Rc::clone(&spring_timer);
        let last_spring_time = Rc::clone(&last_spring_time);

        ui.on_overview_drag_released(move |current_scroll, velocity_px_s| {
            let release_scroll = current_scroll as f64;
            // 341px per card step (321px width + 20px gap):
            let step = 341.0;
            // velocity_px_s is positive when dragging right (scroll increases towards older tasks),
            // negative when dragging left (scroll decreases towards newer tasks).
            let v_scroll = velocity_px_s as f64 / step;

            let windows = read_windows();
            let max_idx = (windows.len().saturating_sub(1)) as f64;

            // Evaluate velocity and distance to automatically snap the nearest card:
            let target = if v_scroll.abs() > 0.8 {
                let projected = release_scroll + (v_scroll * 0.22);
                projected.round().clamp(0.0, max_idx)
            } else {
                release_scroll.round().clamp(0.0, max_idx)
            };

            {
                let mut sp = spring_state.borrow_mut();
                sp.position = release_scroll;
                sp.velocity = v_scroll;
                sp.target = target;
            }
            *last_spring_time.borrow_mut() = Instant::now();

            let ui_weak = ui_weak.clone();
            let spring_state = Rc::clone(&spring_state);
            let spring_timer_inner = Rc::clone(&spring_timer);
            let last_spring_time = Rc::clone(&last_spring_time);

            spring_timer.borrow().start(
                TimerMode::Repeated,
                Duration::from_millis(16),
                move || {
                    let dt = {
                        let mut t = last_spring_time.borrow_mut();
                        let elapsed = t.elapsed().as_secs_f64().clamp(0.001, 0.05);
                        *t = Instant::now();
                        elapsed
                    };

                    let mut sp = spring_state.borrow_mut();
                    let new_pos = sp.step(dt);

                    if let Some(ui) = ui_weak.upgrade() {
                        ui.set_overview_scroll(new_pos as f32);
                    }

                    let mut state = ShellState::load();
                    state.overview_scroll = new_pos;
                    state.is_dragging = false;

                    if sp.snap_if_settled(0.002, 0.02) {
                        spring_timer_inner.borrow().stop();
                        let final_idx = sp.target as usize;
                        state.overview_scroll = sp.target;
                        state.overview_index = final_idx;
                        let _ = state.save();
                        if let Some(ui) = ui_weak.upgrade() {
                            ui.set_overview_scroll(sp.target as f32);
                            ui.set_overview_index(final_idx as i32);
                        }
                    } else {
                        let _ = state.save();
                    }
                },
            );
        });
    }

    {
        ui.on_overview_index_changed(move |idx| {
            let mut state = ShellState::load();
            state.overview_index = idx as usize;
            state.overview_scroll = idx as f64;
            state.is_dragging = false;
            let _ = state.save();
        });
    }

    {
        ui.on_active_card_dy_changed(move |dy| {
            let mut state = ShellState::load();
            state.active_card_dy = dy as f64;
            let _ = state.save();
        });
    }

    {
        ui.on_exit_overview(move || {
            info!("Overview: Exiting to Home");
            let mut state = ShellState::load();
            state.mode = PhoneMode::Home;
            state.active_card_dy = 0.0;
            let _ = state.save();
        });
    }

    // 12. Spring physics engine for App Drawer deployment (Fluid Material 3 dynamics)
    // Snappy Material 3 Expressive spatial spring: stiffness: 720.0, damping: 44.0
    let drawer_spring = Rc::new(RefCell::new(
        Spring::from_physics(720.0, 44.0, 1.0)
            .with_position(0.0)
            .with_target(0.0),
    ));
    let drawer_spring_timer = Rc::new(RefCell::new(Timer::default()));
    let last_drawer_spring_time = Rc::new(RefCell::new(Instant::now()));

    let drawer_progress_path = penumbra_shell::ipc::runtime_path("penumbra-app-drawer-progress");
    let _ = std::fs::write(&drawer_progress_path, "0.0");

    let animate_drawer_to = {
        let drawer_spring = Rc::clone(&drawer_spring);
        let drawer_spring_timer = Rc::clone(&drawer_spring_timer);
        let last_drawer_spring_time = Rc::clone(&last_drawer_spring_time);
        let ui_weak = ui_weak.clone();
        let app_drawer_weak = app_drawer_weak.clone();
        let cached_all_apps = Rc::clone(&cached_all_apps);
        let drawer_progress_path = drawer_progress_path.clone();

        move |target: f64, initial_vel: f64| {
            if target > 0.5 {
                layer_shell_slint::sync_input_region("penumbra-app-drawer", lw, lh, 42, true);
            } else {
                let path = penumbra_shell::ipc::runtime_path("penumbra-keyboard-cmd");
                let _ = std::fs::write(path, "hide");
            }
            {
                let mut sp = drawer_spring.borrow_mut();
                sp.target = target;
                sp.velocity = initial_vel;
            }
            *last_drawer_spring_time.borrow_mut() = Instant::now();

            let drawer_spring = Rc::clone(&drawer_spring);
            let drawer_spring_timer_inner = Rc::clone(&drawer_spring_timer);
            let last_drawer_spring_time = Rc::clone(&last_drawer_spring_time);
            let ui_weak = ui_weak.clone();
            let app_drawer_weak = app_drawer_weak.clone();
            let cached_all_apps = Rc::clone(&cached_all_apps);
            let drawer_progress_path = drawer_progress_path.clone();

            drawer_spring_timer.borrow().start(
                TimerMode::Repeated,
                Duration::from_millis(16),
                move || {
                    let dt = {
                        let mut t = last_drawer_spring_time.borrow_mut();
                        let elapsed = t.elapsed().as_secs_f64().clamp(0.001, 0.05);
                        *t = Instant::now();
                        elapsed
                    };

                    let mut sp = drawer_spring.borrow_mut();
                    let new_prog = sp.step(dt);
                    let clamped = new_prog.clamp(0.0, 1.0);

                    let _ = std::fs::write(&drawer_progress_path, format!("{:.4}", clamped));
                    if let Some(drawer) = app_drawer_weak.upgrade() {
                        drawer.set_drawer_progress(clamped as f32);
                    }

                    if sp.snap_if_settled(0.002, 0.01) || (sp.target <= 0.0 && new_prog <= 0.002) {
                        drawer_spring_timer_inner.borrow().stop();
                        let target = sp.target;
                        let _ = std::fs::write(&drawer_progress_path, format!("{:.4}", target));
                        if let Some(ui) = ui_weak.upgrade() {
                            ui.set_active_mode(if target > 0.5 { 2 } else { 0 });
                            if target <= 0.0 {
                                ui.set_app_search_query("".into());
                            }
                        }
                        if let Some(drawer) = app_drawer_weak.upgrade() {
                            drawer.set_drawer_progress(target as f32);
                            if target <= 0.0 {
                                drawer.set_search_query("".into());
                                drawer.set_installed_apps(ModelRc::from(Rc::new(VecModel::from(
                                    cached_all_apps.as_ref().clone(),
                                ))));
                            }
                        }
                        if target <= 0.0 {
                            layer_shell_slint::sync_input_region("penumbra-app-drawer", lw, lh, 0, false);
                        }
                    }
                },
            );
        }
    };
    let animate_drawer_to = Rc::new(animate_drawer_to);

    let drawer_drag_velocity = Rc::new(RefCell::new(0.0f64));
    let last_drawer_drag_time = Rc::new(RefCell::new(Instant::now()));

    let handle_drawer_drag_delta = {
        let drawer_spring_timer = Rc::clone(&drawer_spring_timer);
        let drawer_spring = Rc::clone(&drawer_spring);
        let app_drawer_weak = app_drawer_weak.clone();
        let drawer_drag_velocity = Rc::clone(&drawer_drag_velocity);
        let last_drawer_drag_time = Rc::clone(&last_drawer_drag_time);
        let drawer_progress_path = drawer_progress_path.clone();

        Rc::new(move |delta_prog: f32| {
            drawer_spring_timer.borrow().stop();
            layer_shell_slint::sync_input_region("penumbra-app-drawer", lw, lh, 42, true);
            let elapsed = last_drawer_drag_time.borrow().elapsed().as_secs_f64();
            *last_drawer_drag_time.borrow_mut() = Instant::now();
            if elapsed >= 0.08 {
                // Start of a new drag gesture: reset stale velocity
                *drawer_drag_velocity.borrow_mut() = 0.0;
            } else {
                let dt = elapsed.clamp(0.008, 0.08);
                let instant_v = (delta_prog as f64) / dt;
                let prev_v = *drawer_drag_velocity.borrow();
                *drawer_drag_velocity.borrow_mut() = prev_v * 0.7 + instant_v * 0.3;
            }

            let (cur, new_prog) = {
                let mut sp = drawer_spring.borrow_mut();
                let cur = sp.position;
                let new_prog = (cur + delta_prog as f64).clamp(0.0, 1.0);
                sp.position = new_prog;
                sp.velocity = 0.0;
                (cur, new_prog)
            };
            let _ = std::fs::write(&drawer_progress_path, format!("{:.4}", new_prog));
            if let Some(drawer) = app_drawer_weak.upgrade() {
                drawer.set_drawer_progress(new_prog as f32);
            }
            if new_prog < 0.85 && cur >= 0.85 {
                let path = penumbra_shell::ipc::runtime_path("penumbra-keyboard-cmd");
                let _ = std::fs::write(path, "hide");
            }
        })
    };

    let handle_drawer_drag_released = {
        let animate_drawer_to = Rc::clone(&animate_drawer_to);
        let drawer_spring = Rc::clone(&drawer_spring);
        let drawer_drag_velocity = Rc::clone(&drawer_drag_velocity);
        Rc::new(move |_velocity: f32| {
            let cur = drawer_spring.borrow().position;
            let vel = *drawer_drag_velocity.borrow();
            *drawer_drag_velocity.borrow_mut() = 0.0;
            let target = if vel > 1.8 {
                1.0
            } else if vel < -1.8 {
                0.0
            } else if cur > 0.5 {
                1.0
            } else {
                0.0
            };
            animate_drawer_to(target, vel);
        })
    };

    {
        let cb = Rc::clone(&handle_drawer_drag_delta);
        ui.on_drawer_drag_delta(move |d| cb(d));
    }
    {
        let cb = Rc::clone(&handle_drawer_drag_delta);
        app_drawer.on_drawer_drag_delta(move |d| cb(d));
    }

    {
        let cb = Rc::clone(&handle_drawer_drag_released);
        ui.on_drawer_drag_released(move |v| cb(v));
    }
    {
        let cb = Rc::clone(&handle_drawer_drag_released);
        app_drawer.on_drawer_drag_released(move |v| cb(v));
    }

    {
        let animate_drawer_to = Rc::clone(&animate_drawer_to);
        ui.on_drawer_open_requested(move || {
            animate_drawer_to(1.0, 1.5);
        });
    }

    {
        let animate_drawer_to = Rc::clone(&animate_drawer_to);
        ui.on_drawer_close_requested(move || {
            let path = penumbra_shell::ipc::runtime_path("penumbra-keyboard-cmd");
            let _ = std::fs::write(path, "hide");
            animate_drawer_to(0.0, -1.5);
        });
    }

    {
        let animate_drawer_to = Rc::clone(&animate_drawer_to);
        let app_drawer_weak = app_drawer_weak.clone();
        let cached_all_apps = Rc::clone(&cached_all_apps);
        app_drawer.on_close_requested(move || {
            if let Some(drawer) = app_drawer_weak.upgrade() {
                drawer.set_search_query("".into());
                drawer.set_installed_apps(ModelRc::from(Rc::new(VecModel::from(
                    cached_all_apps.as_ref().clone(),
                ))));
            }
            let path = penumbra_shell::ipc::runtime_path("penumbra-keyboard-cmd");
            let _ = std::fs::write(path, "hide");
            animate_drawer_to(0.0, -1.5);
        });
    }

    {
        let ui_weak = ui_weak.clone();
        let app_drawer_weak = app_drawer_weak.clone();
        let cached_all_apps = Rc::clone(&cached_all_apps);
        let animate_drawer_to = Rc::clone(&animate_drawer_to);
        app_drawer.on_app_clicked(move |id| {
            let path = penumbra_shell::ipc::runtime_path("penumbra-keyboard-cmd");
            let _ = std::fs::write(path, "hide");
            let _ = std::process::Command::new("gdbus")
                .args([
                    "call", "--session",
                    "--dest", "sm.puri.OSK0",
                    "--object-path", "/sm/puri/OSK0",
                    "--method", "sm.puri.OSK0.SetVisible",
                    "false",
                ])
                .spawn();
            if let Some(ui) = ui_weak.upgrade() {
                ui.invoke_app_clicked(id);
                ui.set_app_search_query("".into());
            }
            if let Some(drawer) = app_drawer_weak.upgrade() {
                drawer.set_search_query("".into());
                drawer.set_installed_apps(ModelRc::from(Rc::new(VecModel::from(
                    cached_all_apps.as_ref().clone(),
                ))));
            }
            animate_drawer_to(0.0, -2.0);
        });
    }

    {
        let ui_weak = ui_weak.clone();
        let app_drawer_weak = app_drawer_weak.clone();
        let cached_all_apps = Rc::clone(&cached_all_apps);
        app_drawer.on_search_query_changed(move |query_slint| {
            let query = query_slint.as_str().trim().to_lowercase();
            if !query.is_empty() {
                let path = penumbra_shell::ipc::runtime_path("penumbra-keyboard-cmd");
                let _ = std::fs::write(path, "show");
            }
            let filtered: Vec<AppItem> = if query.is_empty() {
                cached_all_apps.as_ref().clone()
            } else {
                cached_all_apps
                    .iter()
                    .filter(|a| {
                        a.name.to_lowercase().contains(&query)
                            || a.id.to_lowercase().contains(&query)
                    })
                    .cloned()
                    .collect()
            };
            if let Some(drawer) = app_drawer_weak.upgrade() {
                drawer.set_installed_apps(ModelRc::from(Rc::new(VecModel::from(filtered))));
            }
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_app_search_query(query_slint);
            }
        });
    }

    {
        let ui_weak = ui_weak.clone();
        app_drawer.on_search_focused(move || {
            if let Some(ui) = ui_weak.upgrade() {
                ui.invoke_app_search_focused();
            }
        });
    }

    {
        let app_drawer_weak = app_drawer_weak.clone();
        let cached_all_apps = Rc::clone(&cached_all_apps);
        app_drawer.on_fast_scroll_index(move |idx| {
            if let Some(drawer) = app_drawer_weak.upgrade() {
                let model = drawer.get_installed_apps();
                let letter = model
                    .row_data(idx as usize)
                    .or_else(|| cached_all_apps.get(idx as usize).cloned())
                    .and_then(|a| a.name.chars().next())
                    .map(|c| c.to_uppercase().to_string())
                    .unwrap_or_default();
                drawer.set_fast_scroll_letter(letter.into());
            }
        });
    }

    {
        let ui_weak = ui_weak.clone();
        app_drawer.on_search_accepted(move |q| {
            if let Some(ui) = ui_weak.upgrade() {
                ui.invoke_app_search_accepted(q);
            }
        });
    }

    {
        let ui_weak = ui_weak.clone();
        app_drawer.on_dismiss_keyboard(move || {
            if let Some(ui) = ui_weak.upgrade() {
                ui.invoke_drawer_dismiss_keyboard();
            }
        });
    }

    {
        let ui_weak = ui_weak.clone();
        let app_drawer_weak = app_drawer_weak.clone();
        let drawer_progress_path = drawer_progress_path.clone();
        let drawer_spring_timer = Rc::clone(&drawer_spring_timer);
        let drawer_spring = Rc::clone(&drawer_spring);
        app_drawer.on_start_drag(move |_id, item, sx, sy| {
            drawer_spring_timer.borrow().stop();
            {
                let mut sp = drawer_spring.borrow_mut();
                sp.position = 0.0;
                sp.target = 0.0;
                sp.velocity = 0.0;
            }
            let _ = std::fs::write(&drawer_progress_path, "0.0");
            if let Some(drawer) = app_drawer_weak.upgrade() {
                drawer.set_is_dragging_app(true);
                drawer.set_drawer_progress(0.0);
            }
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_is_dragging_app(true);
                ui.set_dragging_app_item(item);
                ui.set_drag_x(sx);
                ui.set_drag_y(sy);
            }
        });
    }

    {
        let ui_weak = ui_weak.clone();
        let apply = Rc::clone(&apply_drag_preview);
        app_drawer.on_drag_moved(move |sx, sy| {
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_drag_x(sx);
                ui.set_drag_y(sy);
                let page = ui.get_current_page();
                let id = ui.get_dragging_app_item().id;
                apply(id.as_str(), page, sx, sy, false);
            }
        });
    }

    {
        let ui_weak = ui_weak.clone();
        let app_drawer_weak = app_drawer_weak.clone();
        let drawer_spring_timer = Rc::clone(&drawer_spring_timer);
        let drawer_spring = Rc::clone(&drawer_spring);
        let drawer_progress_path = drawer_progress_path.clone();
        app_drawer.on_drag_ended(move |id, sx, sy| {
            drawer_spring_timer.borrow().stop();
            let _ = std::fs::write(&drawer_progress_path, "0.0");
            {
                let mut sp = drawer_spring.borrow_mut();
                sp.position = 0.0;
                sp.target = 0.0;
                sp.velocity = 0.0;
            }
            if let Some(drawer) = app_drawer_weak.upgrade() {
                drawer.set_is_dragging_app(false);
                drawer.set_drawer_progress(0.0);
            }
            layer_shell_slint::sync_input_region("penumbra-app-drawer", lw, lh, 0, false);
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_is_dragging_app(false);
                ui.set_active_mode(0);
                ui.set_drawer_progress(0.0);
                let resolved_id = if id.is_empty() {
                    ui.get_dragging_app_item().id
                } else {
                    id
                };
                if resolved_id.is_empty() {
                    return;
                }
                let s = ui.window().scale_factor().max(1.0);
                let sz = ui.window().size();
                let cur_lw = (sz.width as f32 / s).max(1.0);
                let cur_lh = (sz.height as f32 / s).max(1.0);
                let is_landscape = cur_lw > cur_lh;
                let in_dock = if is_landscape { sx >= cur_lw - 104.0 } else { sy >= cur_lh - 138.0 };
                if in_dock {
                    ui.invoke_app_pinned_to_dock(resolved_id);
                } else {
                    let page = ui.get_current_page();
                    let clamped_sy = if !is_landscape && page == 0 && sy < 145.0 { 151.0 } else { sy };
                    ui.invoke_app_dropped_on_homescreen(resolved_id, page, sx, clamped_sy);
                }
            }
        });
    }

    {
        let ui_weak = ui_weak.clone();
        let app_drawer_weak = app_drawer_weak.clone();
        let drawer_spring_timer = Rc::clone(&drawer_spring_timer);
        let drawer_spring = Rc::clone(&drawer_spring);
        let drawer_progress_path = drawer_progress_path.clone();
        let restore = Rc::clone(&restore_homescreen_positions);
        app_drawer.on_cancel_drag(move || {
            drawer_spring_timer.borrow().stop();
            let _ = std::fs::write(&drawer_progress_path, "0.0");
            {
                let mut sp = drawer_spring.borrow_mut();
                sp.position = 0.0;
                sp.target = 0.0;
                sp.velocity = 0.0;
            }
            if let Some(drawer) = app_drawer_weak.upgrade() {
                drawer.set_is_dragging_app(false);
                drawer.set_drawer_progress(0.0);
            }
            layer_shell_slint::sync_input_region("penumbra-app-drawer", lw, lh, 0, false);
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_is_dragging_app(false);
                ui.set_active_mode(0);
                ui.set_drawer_progress(0.0);
            }
            restore();
        });
    }

    ui.on_drawer_dismiss_keyboard(|| {
        let path = penumbra_shell::ipc::runtime_path("penumbra-keyboard-cmd");
        let _ = std::fs::write(path, "hide");
        let _ = std::process::Command::new("gdbus")
            .args([
                "call", "--session",
                "--dest", "sm.puri.OSK0",
                "--object-path", "/sm/puri/OSK0",
                "--method", "sm.puri.OSK0.SetVisible",
                "false",
            ])
            .spawn();
    });

    // 13. Periodic Task List & ShellState synchronization
    let task_timer = Timer::default();
    {
        let ui_weak = ui_weak.clone();
        let app_drawer_weak = app_drawer_weak.clone();
        let apps_list = Arc::clone(&apps_list);
        let layout_config = Rc::clone(&layout_config);
        let animate_drawer_to = Rc::clone(&animate_drawer_to);
        let last_window_sig = Rc::new(RefCell::new(Vec::<(u32, String, String)>::new()));
        let disp_cfg_path = penumbra_services::display::DisplayConfig::config_path();
        let last_disp_mtime = Rc::new(RefCell::new(
            std::fs::metadata(&disp_cfg_path).and_then(|m| m.modified()).ok(),
        ));
        let layout_cfg_path = penumbra_shell::config::get_layout_config_path();
        let last_layout_mtime = Rc::new(RefCell::new(
            std::fs::metadata(&layout_cfg_path).and_then(|m| m.modified()).ok(),
        ));
        let sync_monet_theme_watch = sync_monet_theme.clone();
        task_timer.start(TimerMode::Repeated, Duration::from_millis(100), move || {
            if let Ok(Ok(mtime)) = std::fs::metadata(&layout_cfg_path).map(|m| m.modified()) {
                let changed = last_layout_mtime.borrow().map_or(true, |prev| prev != mtime);
                if changed {
                    *last_layout_mtime.borrow_mut() = Some(mtime);
                    let disk_cfg = std::fs::read_to_string(&layout_cfg_path)
                        .ok()
                        .and_then(|s| serde_json::from_str::<penumbra_shell::config::ShellLayoutConfig>(&s).ok())
                        .unwrap_or_default();
                    let cur_wp = ui_weak
                        .upgrade()
                        .map(|u| u.get_current_wallpaper_path().to_string())
                        .unwrap_or_default();
                    if disk_cfg.wallpaper_path != cur_wp {
                        layout_config.borrow_mut().wallpaper_path = disk_cfg.wallpaper_path.clone();
                        layout_config.borrow_mut().wallpaper_folders = disk_cfg.wallpaper_folders.clone();
                        if let Some(ui) = ui_weak.upgrade() {
                            if disk_cfg.wallpaper_path.is_empty() {
                                ui.set_has_wallpaper(false);
                                ui.set_has_blurred_wallpaper(false);
                                ui.set_current_wallpaper_path("".into());
                                sync_monet_theme_watch(None);
                            } else {
                                let p = std::path::Path::new(&disk_cfg.wallpaper_path);
                                if let Ok(img) = slint::Image::load_from_path(p) {
                                    ui.set_has_wallpaper(true);
                                    ui.set_wallpaper_image(img);
                                    ui.set_current_wallpaper_path(disk_cfg.wallpaper_path.clone().into());
                                    if let Some(blurred) = load_blurred_wallpaper(p) {
                                        ui.set_has_blurred_wallpaper(true);
                                        ui.set_wallpaper_blurred_image(blurred);
                                    } else {
                                        ui.set_has_blurred_wallpaper(false);
                                    }
                                    sync_monet_theme_watch(Some(p.to_path_buf()));
                                }
                            }
                        }
                    }
                }
            }
            if let Ok(Ok(mtime)) = std::fs::metadata(&disp_cfg_path).map(|m| m.modified()) {
                let changed = last_disp_mtime.borrow().map_or(true, |prev| prev != mtime);
                if changed {
                    *last_disp_mtime.borrow_mut() = Some(mtime);
                    let cfg = penumbra_services::display::DisplayConfig::load();
                    if let Some(ui) = ui_weak.upgrade() {
                        ui.set_rotation_deg(cfg.rotation_deg);
                        let theme = Theme::get(&ui);
                        theme.set_themed_icons(cfg.themed_icons);
                        theme.set_icon_shape(cfg.icon_shape.clone().into());
                    }
                    if let Some(drawer) = app_drawer_weak.upgrade() {
                        let theme = Theme::get(&drawer);
                        theme.set_themed_icons(cfg.themed_icons);
                        theme.set_icon_shape(cfg.icon_shape.into());
                    }
                }
            }
            let state = ShellState::load();
            if let Some(ui) = ui_weak.upgrade() {
                if std::path::Path::new("/tmp/open_drawer").exists() {
                    let _ = std::fs::remove_file("/tmp/open_drawer");
                    animate_drawer_to(1.0, 1.5);
                }
                if std::path::Path::new("/tmp/close_drawer").exists() {
                    let _ = std::fs::remove_file("/tmp/close_drawer");
                    animate_drawer_to(0.0, -1.5);
                }
                if std::path::Path::new("/tmp/open_folder").exists() {
                    let _ = std::fs::remove_file("/tmp/open_folder");
                    let cfg = layout_config.borrow();
                    if let Some(folder) = cfg.folders.first() {
                        let folder_apps = Rc::new(VecModel::default());
                        let apps = apps_list.read().unwrap();
                        let badges = penumbra_shell::widgets::load_notification_badges();
                        for id in &folder.app_ids {
                            folder_apps.push(resolve_app_item(id, &apps, &badges));
                        }
                        ui.set_open_folder_id(folder.id.clone().into());
                        ui.set_open_folder_name(folder.name.clone().into());
                        ui.set_open_folder_apps(ModelRc::from(folder_apps));
                        ui.set_is_folder_open(true);
                    }
                }
                if std::path::Path::new("/tmp/close_folder").exists() {
                    let _ = std::fs::remove_file("/tmp/close_folder");
                    ui.set_is_folder_open(false);
                }

                let current_mode = ui.get_active_mode();
                let target_mode = match state.mode {
                    PhoneMode::Home => {
                        if current_mode == 2 {
                            2 // preserve local app drawer open
                        } else {
                            0
                        }
                    }
                    PhoneMode::Overview => 0,
                    PhoneMode::App => 0,
                };

                if current_mode != target_mode {
                    info!(
                        "Homescreen sync active_mode: {} -> {}",
                        current_mode, target_mode
                    );
                    ui.set_active_mode(target_mode);
                }


                let windows = read_windows();
                let window_sig: Vec<(u32, String, String)> = windows
                    .iter()
                    .map(|w| (w.id, w.app_id.clone(), w.title.clone()))
                    .collect();
                if *last_window_sig.borrow() == window_sig {
                    return;
                }
                *last_window_sig.borrow_mut() = window_sig;

                let apps = apps_list.read().unwrap();
                let tasks_model = Rc::new(VecModel::default());
                for win in windows {
                    let (name, has_icon, icon) = if let Some(app) = apps.iter().find(|a| {
                        a.id.eq_ignore_ascii_case(&win.app_id)
                            || a.name.eq_ignore_ascii_case(&win.app_id)
                    }) {
                        let (has_icon, img) = if let Some(ref path) = app.icon_path {
                            match slint::Image::load_from_path(path) {
                                Ok(img) => (true, img),
                                Err(_) => (false, slint::Image::default()),
                            }
                        } else {
                            (false, slint::Image::default())
                        };
                        (app.name.clone(), has_icon, img)
                    } else {
                        let display = if !win.title.is_empty() {
                            win.title.clone()
                        } else {
                            win.app_id.clone()
                        };
                        (display, false, slint::Image::default())
                    };

                    tasks_model.push(AppCardData {
                        id: win.id as i32,
                        app_id: win.app_id.into(),
                        name: name.into(),
                        has_icon,
                        icon,
                    });
                }
                ui.set_running_tasks(ModelRc::from(tasks_model));
            }
        });
    }

    info!("Penumbra Homescreen running event loop on Layer::Background...");
    ui.run()?;
    Ok(())
}
