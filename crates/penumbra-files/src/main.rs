mod fs_ops;
mod portal;

use clap::Parser;
use fs_ops::{FileEntryInfo, SortBy};
use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use tracing::Level;
use tracing_subscriber::FmtSubscriber;

slint::include_modules!();

#[derive(Parser, Debug)]
#[command(name = "penumbra-files", about = "Penumbra File Manager & FileChooser Portal")]
struct Args {
    /// Initial directory or file URI to open
    path: Option<String>,

    /// Run as xdg-desktop-portal FileChooser D-Bus backend
    #[arg(long, default_value_t = false)]
    portal: bool,

    /// Run in modal FileChooser mode ("open", "save", or "folder")
    #[arg(long, default_value = "")]
    chooser: String,

    /// Window title override in chooser mode
    #[arg(long, default_value = "")]
    title: String,

    /// Default filename in save chooser mode
    #[arg(long, default_value = "")]
    default_name: String,
}

#[derive(Clone)]
struct ClipboardItem {
    paths: Vec<PathBuf>,
    is_cut: bool,
}

struct AppState {
    current_dir: PathBuf,
    history: Vec<PathBuf>,
    show_hidden: bool,
    sort_by: SortBy,
    search_query: String,
    entries: Vec<FileEntryInfo>,
    selected_indices: std::collections::BTreeSet<usize>,
    clipboard: Option<ClipboardItem>,
}

fn to_slint_entries(
    entries: &[FileEntryInfo],
    selected: &std::collections::BTreeSet<usize>,
) -> slint::ModelRc<FileItemData> {
    let model: Vec<FileItemData> = entries
        .iter()
        .enumerate()
        .map(|(i, e)| FileItemData {
            name: e.name.clone().into(),
            path: e.path.clone().into(),
            is_dir: e.is_dir,
            size_text: e.size_text.clone().into(),
            modified_text: e.modified_text.clone().into(),
            icon_kind: e.icon_kind.clone().into(),
            trash_original_path: e.trash_original_path.clone().into(),
            selected: selected.contains(&i),
        })
        .collect();
    slint::ModelRc::new(slint::VecModel::from(model))
}

fn sync_selection_ui(ui: &FilesWindow, state: &AppState) {
    let count = state.selected_indices.len();
    ui.set_selection_count(count as i32);
    ui.set_selection_mode(count > 0);
    ui.set_selected_index(if count == 1 {
        state.selected_indices.iter().next().copied().map(|i| i as i32).unwrap_or(-1)
    } else {
        -1
    });
    ui.set_entries(to_slint_entries(&state.entries, &state.selected_indices));
}

fn refresh_view(ui: &FilesWindow, state: &mut AppState) {
    let list = fs_ops::list_directory(
        &state.current_dir,
        state.show_hidden,
        &state.search_query,
        state.sort_by,
    )
    .unwrap_or_default();
    state.entries = list;
    state.selected_indices.clear();

    let path_str = state.current_dir.to_string_lossy().to_string();
    let is_trash = path_str == "trash://";
    let title = if is_trash {
        "Trash".to_string()
    } else if state.current_dir == Path::new("/") {
        "Filesystem".to_string()
    } else {
        state
            .current_dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("Files")
            .to_string()
    };

    ui.set_current_path(path_str.into());
    ui.set_current_title(title.into());
    ui.set_is_trash(is_trash);
    ui.set_can_go_back(!state.history.is_empty());
    ui.set_can_go_up(!is_trash && state.current_dir.parent().is_some());
    sync_selection_ui(ui, state);
    ui.set_sort_label(match state.sort_by {
        SortBy::Name => "Name".into(),
        SortBy::Size => "Size".into(),
        SortBy::Modified => "Date".into(),
    });
    let clip_lbl = match &state.clipboard {
        Some(c) if c.paths.len() == 1 => format!(
            "{}: {}",
            if c.is_cut { "Cut" } else { "Copied" },
            c.paths[0].file_name().and_then(|n| n.to_str()).unwrap_or("")
        ),
        Some(c) => format!(
            "{}: {} items",
            if c.is_cut { "Cut" } else { "Copied" },
            c.paths.len()
        ),
        None => String::new(),
    };
    ui.set_clipboard_label(clip_lbl.into());
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    let subscriber = FmtSubscriber::builder()
        .with_max_level(Level::INFO)
        .with_writer(std::io::stderr)
        .finish();
    let _ = tracing::subscriber::set_global_default(subscriber);

    if args.portal {
        let rt = tokio::runtime::Runtime::new()?;
        rt.block_on(portal::run_portal_daemon())?;
        return Ok(());
    }

    let initial_dir = args
        .path
        .as_deref()
        .map(|raw| raw.strip_prefix("file://").unwrap_or(raw))
        .map(PathBuf::from)
        .filter(|p| p.exists())
        .map(|p| if p.is_file() { p.parent().unwrap_or(Path::new("/")).to_path_buf() } else { p })
        .unwrap_or_else(fs_ops::home_dir);

    let active_lang = penumbra_services::i18n::active_lang_code();
    let _ = slint::select_bundled_translation(if active_lang == "en" { "" } else { &active_lang });

    let ui = FilesWindow::new()?;
    let last_theme = std::rc::Rc::new(std::cell::Cell::new(apply_monet_theme(&ui, None)));

    // Watch Monet IPC palette & FreeDesktop color-scheme changes live
    let ui_theme_weak = ui.as_weak();
    let last_theme_watch = std::rc::Rc::clone(&last_theme);
    let _theme_timer = slint::Timer::default();
    _theme_timer.start(
        slint::TimerMode::Repeated,
        std::time::Duration::from_secs(2),
        move || {
            if let Some(ui) = ui_theme_weak.upgrade() {
                let next = apply_monet_theme(&ui, Some(last_theme_watch.get()));
                last_theme_watch.set(next);
            }
        },
    );

    if !args.chooser.is_empty() {
        ui.set_chooser_mode(args.chooser.clone().into());
        ui.set_chooser_title(args.title.clone().into());
        ui.set_chooser_filename(args.default_name.clone().into());
    }

    let places: Vec<PlaceItemData> = fs_ops::xdg_places()
        .into_iter()
        .map(|p| PlaceItemData {
            id: p.id.into(),
            label: p.label.into(),
            path: p.path.into(),
            icon: p.icon.into(),
        })
        .collect();
    ui.set_places(slint::ModelRc::new(slint::VecModel::from(places)));

    let state = Rc::new(RefCell::new(AppState {
        current_dir: initial_dir,
        history: Vec::new(),
        show_hidden: false,
        sort_by: SortBy::Name,
        search_query: String::new(),
        entries: Vec::new(),
        selected_indices: std::collections::BTreeSet::new(),
        clipboard: None,
    }));

    refresh_view(&ui, &mut state.borrow_mut());

    // Navigation
    {
        let ui_weak = ui.as_weak();
        let st = Rc::clone(&state);
        ui.on_navigate_to(move |target| {
            if let Some(ui) = ui_weak.upgrade() {
                let mut s = st.borrow_mut();
                let next = PathBuf::from(target.as_str());
                if next != s.current_dir {
                    let prev = s.current_dir.clone();
                    s.history.push(prev);
                    s.current_dir = next;
                    s.search_query.clear();
                    ui.set_search_query("".into());
                    refresh_view(&ui, &mut s);
                }
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let st = Rc::clone(&state);
        ui.on_go_back(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let mut s = st.borrow_mut();
                if let Some(prev) = s.history.pop() {
                    s.current_dir = prev;
                    refresh_view(&ui, &mut s);
                }
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let st = Rc::clone(&state);
        ui.on_go_up(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let mut s = st.borrow_mut();
                if let Some(parent) = s.current_dir.parent().map(|p| p.to_path_buf()) {
                    let prev = s.current_dir.clone();
                    s.history.push(prev);
                    s.current_dir = parent;
                    refresh_view(&ui, &mut s);
                }
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let st = Rc::clone(&state);
        ui.on_open_entry(move |idx| {
            if let Some(ui) = ui_weak.upgrade() {
                let mut s = st.borrow_mut();
                if let Some(item) = s.entries.get(idx as usize).cloned() {
                    if item.is_dir && s.current_dir != Path::new("trash://") {
                        let prev = s.current_dir.clone();
                        s.history.push(prev);
                        s.current_dir = PathBuf::from(&item.path);
                        s.search_query.clear();
                        ui.set_search_query("".into());
                        refresh_view(&ui, &mut s);
                    } else if s.current_dir != Path::new("trash://") {
                        fs_ops::open_with_default_app(Path::new(&item.path));
                    }
                }
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let st = Rc::clone(&state);
        ui.on_select_entry(move |idx| {
            if let Some(ui) = ui_weak.upgrade() {
                let s = st.borrow();
                if let Some(item) = s.entries.get(idx as usize) {
                    if ui.get_chooser_mode() == "save" && !item.is_dir {
                        ui.set_chooser_filename(item.name.clone().into());
                    }
                }
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let st = Rc::clone(&state);
        ui.on_toggle_select_entry(move |idx| {
            if let Some(ui) = ui_weak.upgrade() {
                if idx >= 0 {
                    let mut s = st.borrow_mut();
                    let u = idx as usize;
                    if u < s.entries.len() {
                        if !s.selected_indices.remove(&u) {
                            s.selected_indices.insert(u);
                        }
                        sync_selection_ui(&ui, &s);
                    }
                }
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let st = Rc::clone(&state);
        ui.on_select_all(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let mut s = st.borrow_mut();
                if s.selected_indices.len() == s.entries.len() {
                    s.selected_indices.clear();
                } else {
                    s.selected_indices = (0..s.entries.len()).collect();
                }
                sync_selection_ui(&ui, &s);
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let st = Rc::clone(&state);
        ui.on_clear_selection(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let mut s = st.borrow_mut();
                s.selected_indices.clear();
                sync_selection_ui(&ui, &s);
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        ui.on_toggle_grid(move || {
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_grid_mode(!ui.get_grid_mode());
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let st = Rc::clone(&state);
        ui.on_toggle_hidden(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let mut s = st.borrow_mut();
                s.show_hidden = !s.show_hidden;
                ui.set_show_hidden(s.show_hidden);
                refresh_view(&ui, &mut s);
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let st = Rc::clone(&state);
        ui.on_cycle_sort(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let mut s = st.borrow_mut();
                s.sort_by = match s.sort_by {
                    SortBy::Name => SortBy::Size,
                    SortBy::Size => SortBy::Modified,
                    SortBy::Modified => SortBy::Name,
                };
                refresh_view(&ui, &mut s);
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let st = Rc::clone(&state);
        ui.on_search_changed(move |q| {
            if let Some(ui) = ui_weak.upgrade() {
                let mut s = st.borrow_mut();
                s.search_query = q.to_string();
                refresh_view(&ui, &mut s);
            }
        });
    }

    // File operations
    {
        let ui_weak = ui.as_weak();
        let st = Rc::clone(&state);
        ui.on_create_folder(move |name| {
            if let Some(ui) = ui_weak.upgrade() {
                let trimmed = name.trim();
                if !trimmed.is_empty() {
                    let mut s = st.borrow_mut();
                    let target = s.current_dir.join(trimmed);
                    match fs::create_dir_all(&target) {
                        Ok(_) => ui.set_status_message("".into()),
                        Err(e) => ui.set_status_message(format!("Error: {e}").into()),
                    }
                    refresh_view(&ui, &mut s);
                }
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let st = Rc::clone(&state);
        ui.on_rename_selected(move |new_name| {
            if let Some(ui) = ui_weak.upgrade() {
                let idx = ui.get_selected_index();
                let trimmed = new_name.trim();
                if idx >= 0 && !trimmed.is_empty() {
                    let mut s = st.borrow_mut();
                    if let Some(item) = s.entries.get(idx as usize).cloned() {
                        let old_p = PathBuf::from(&item.path);
                        let new_p = old_p.parent().unwrap_or(Path::new("/")).join(trimmed);
                        match fs::rename(&old_p, &new_p) {
                            Ok(_) => ui.set_status_message("".into()),
                            Err(e) => ui.set_status_message(format!("Rename failed: {e}").into()),
                        }
                        refresh_view(&ui, &mut s);
                    }
                }
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let st = Rc::clone(&state);
        ui.on_copy_selected(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let mut s = st.borrow_mut();
                let paths: Vec<PathBuf> = s
                    .selected_indices
                    .iter()
                    .filter_map(|&i| s.entries.get(i).map(|e| PathBuf::from(&e.path)))
                    .collect();
                if !paths.is_empty() {
                    s.clipboard = Some(ClipboardItem { paths, is_cut: false });
                    refresh_view(&ui, &mut s);
                }
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let st = Rc::clone(&state);
        ui.on_cut_selected(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let mut s = st.borrow_mut();
                let paths: Vec<PathBuf> = s
                    .selected_indices
                    .iter()
                    .filter_map(|&i| s.entries.get(i).map(|e| PathBuf::from(&e.path)))
                    .collect();
                if !paths.is_empty() {
                    s.clipboard = Some(ClipboardItem { paths, is_cut: true });
                    refresh_view(&ui, &mut s);
                }
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let st = Rc::clone(&state);
        ui.on_paste_here(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let mut s = st.borrow_mut();
                if let Some(clip) = s.clipboard.clone() {
                    let mut last_err = None;
                    for src in &clip.paths {
                        if let Some(fname) = src.file_name() {
                            let dst = s.current_dir.join(fname);
                            let res = if clip.is_cut {
                                fs::rename(src, &dst).or_else(|_| {
                                    fs_ops::copy_recursive(src, &dst)?;
                                    fs_ops::remove_recursive(src)
                                })
                            } else {
                                fs_ops::copy_recursive(src, &dst)
                            };
                            if let Err(e) = res {
                                last_err = Some(e);
                            }
                        }
                    }
                    match last_err {
                        None => {
                            if clip.is_cut {
                                s.clipboard = None;
                            }
                            ui.set_status_message("".into());
                        }
                        Some(e) => ui.set_status_message(format!("Paste failed: {e}").into()),
                    }
                    refresh_view(&ui, &mut s);
                }
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let st = Rc::clone(&state);
        ui.on_trash_selected(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let mut s = st.borrow_mut();
                let paths: Vec<String> = s
                    .selected_indices
                    .iter()
                    .filter_map(|&i| s.entries.get(i).map(|e| e.path.clone()))
                    .collect();
                if !paths.is_empty() {
                    let mut last_err = None;
                    for p in &paths {
                        if let Err(e) = fs_ops::move_to_trash(Path::new(p)) {
                            last_err = Some(e);
                        }
                    }
                    match last_err {
                        None => ui.set_status_message(format!("Moved {} to Trash", paths.len()).into()),
                        Some(e) => ui.set_status_message(format!("Trash failed: {e}").into()),
                    }
                    refresh_view(&ui, &mut s);
                }
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let st = Rc::clone(&state);
        ui.on_restore_selected(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let mut s = st.borrow_mut();
                let paths: Vec<String> = s
                    .selected_indices
                    .iter()
                    .filter_map(|&i| s.entries.get(i).map(|e| e.path.clone()))
                    .collect();
                if !paths.is_empty() {
                    let mut last_err = None;
                    for p in &paths {
                        if let Err(e) = fs_ops::restore_from_trash(Path::new(p)) {
                            last_err = Some(e);
                        }
                    }
                    match last_err {
                        None => ui.set_status_message(format!("Restored {}", paths.len()).into()),
                        Some(e) => ui.set_status_message(format!("Restore failed: {e}").into()),
                    }
                    refresh_view(&ui, &mut s);
                }
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let st = Rc::clone(&state);
        ui.on_empty_trash(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let mut s = st.borrow_mut();
                let _ = fs_ops::empty_trash();
                ui.set_status_message("Trash emptied".into());
                refresh_view(&ui, &mut s);
            }
        });
    }

    // Chooser portal confirmation
    {
        let ui_weak = ui.as_weak();
        let st = Rc::clone(&state);
        ui.on_chooser_confirm(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let mode = ui.get_chooser_mode().to_string();
                let s = st.borrow();
                let chosen = if mode == "save" {
                    let fname = ui.get_chooser_filename().trim().to_string();
                    if fname.is_empty() {
                        return;
                    }
                    s.current_dir.join(fname).to_string_lossy().to_string()
                } else if mode == "folder" {
                    let idx = ui.get_selected_index();
                    if idx >= 0 {
                        if let Some(item) = s.entries.get(idx as usize) {
                            if item.is_dir {
                                item.path.clone()
                            } else {
                                s.current_dir.to_string_lossy().to_string()
                            }
                        } else {
                            s.current_dir.to_string_lossy().to_string()
                        }
                    } else {
                        s.current_dir.to_string_lossy().to_string()
                    }
                } else {
                    let idx = ui.get_selected_index();
                    let Some(item) = s.entries.get(idx as usize) else {
                        return;
                    };
                    item.path.clone()
                };
                println!("{}", chosen);
                let _ = <std::io::Stdout as std::io::Write>::flush(&mut std::io::stdout());
                std::process::exit(0);
            }
        });
    }

    ui.on_chooser_cancel(|| {
        std::process::exit(1);
    });

    let lang_timer = slint::Timer::default();
    {
        let mut last_lang = active_lang;
        lang_timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(1500), move || {
            let cur = penumbra_services::i18n::active_lang_code();
            if cur != last_lang {
                let _ = slint::select_bundled_translation(if cur == "en" { "" } else { &cur });
                last_lang = cur;
            }
        });
    }

    ui.run()?;
    Ok(())
}

fn hex_to_slint_color(hex: &str) -> slint::Color {
    let clean = hex.trim_start_matches('#');
    if clean.len() == 6 {
        let r = u8::from_str_radix(&clean[0..2], 16).unwrap_or(0);
        let g = u8::from_str_radix(&clean[2..4], 16).unwrap_or(0);
        let b = u8::from_str_radix(&clean[4..6], 16).unwrap_or(0);
        slint::Color::from_argb_u8(255, r, g, b)
    } else if clean.len() == 8 {
        let r = u8::from_str_radix(&clean[0..2], 16).unwrap_or(0);
        let g = u8::from_str_radix(&clean[2..4], 16).unwrap_or(0);
        let b = u8::from_str_radix(&clean[4..6], 16).unwrap_or(0);
        let a = u8::from_str_radix(&clean[6..8], 16).unwrap_or(255);
        slint::Color::from_argb_u8(a, r, g, b)
    } else {
        slint::Color::from_argb_u8(255, 0, 0, 0)
    }
}

/// Checks Penumbra's persisted color-scheme first, then falls back to FreeDesktop/GNOME `gsettings`.
fn read_effective_dark_mode() -> bool {
    if let Some(dir) = penumbra_services::color_scheme::xdg_penumbra_config_dir() {
        if let Ok(val) = std::fs::read_to_string(dir.join("color-scheme")) {
            return val.trim() != "prefer-light";
        }
    }
    if let Ok(out) = std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "color-scheme"])
        .output()
    {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout);
            if s.contains("prefer-light") {
                return false;
            }
            if s.contains("prefer-dark") {
                return true;
            }
        }
    }
    penumbra_services::color_scheme::read_system_dark_mode()
}

fn apply_monet_theme(
    ui: &FilesWindow,
    prev: Option<(bool, [u8; 3])>,
) -> (bool, [u8; 3]) {
    let dark = read_effective_dark_mode();
    let ipc_path = penumbra_services::MonetPalette::default_ipc_path();
    let base = penumbra_services::MonetPalette::load_from_ipc_path(&ipc_path)
        .unwrap_or_else(|_| penumbra_services::MonetPalette::default_dark());
    let current = (dark, base.seed_rgb);
    if prev == Some(current) {
        return current;
    }
    let [r, g, b] = base.seed_rgb;
    let p = penumbra_services::MonetPalette::from_seed_rgb_with_mode(r, g, b, dark);

    let t = ui.global::<Theme>();
    t.set_dark_mode(dark);
    t.set_surface(hex_to_slint_color(&p.surface));
    t.set_surface_lowest(hex_to_slint_color(&p.surface_container_lowest));
    t.set_surface_low(hex_to_slint_color(&p.surface_container_low));
    t.set_surface_container(hex_to_slint_color(&p.surface_container));
    t.set_surface_high(hex_to_slint_color(&p.surface_container_high));
    t.set_surface_highest(hex_to_slint_color(&p.surface_container_highest));
    t.set_primary(hex_to_slint_color(&p.primary));
    t.set_on_primary(hex_to_slint_color(&p.on_primary));
    t.set_primary_container(hex_to_slint_color(&p.primary_container));
    t.set_on_primary_container(hex_to_slint_color(&p.on_primary_container));
    t.set_secondary_container(hex_to_slint_color(&p.secondary_container));
    t.set_on_secondary_container(hex_to_slint_color(&p.on_secondary_container));
    t.set_on_surface(hex_to_slint_color(&p.on_surface));
    t.set_on_surface_variant(hex_to_slint_color(&p.on_surface_variant));
    t.set_outline(hex_to_slint_color(&p.outline));
    if dark {
        t.set_error_container(hex_to_slint_color("#93000A"));
        t.set_on_error_container(hex_to_slint_color("#FFDAD6"));
    } else {
        t.set_error_container(hex_to_slint_color("#FFDAD6"));
        t.set_on_error_container(hex_to_slint_color("#410002"));
    }
    current
}
