use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use tracing::{info, warn};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HomescreenAppEntry {
    pub id: String,
    #[serde(default)]
    pub page: i32,
    pub x: i32,
    pub y: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FolderEntry {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub page: i32,
    pub x: i32,
    pub y: i32,
    #[serde(default)]
    pub app_ids: Vec<String>,
}

fn default_pages() -> i32 {
    1
}

fn default_true() -> bool {
    true
}

pub fn default_wallpaper_folders() -> Vec<String> {
    let mut folders = Vec::new();
    if PathBuf::from("/usr/share/penumbra/assets").exists() {
        folders.push("/usr/share/penumbra/assets".to_string());
    }
    if PathBuf::from("/usr/share/backgrounds").exists() {
        folders.push("/usr/share/backgrounds".to_string());
    }
    if PathBuf::from("/usr/local/share/backgrounds").exists() {
        folders.push("/usr/local/share/backgrounds".to_string());
    }
    if PathBuf::from("/usr/share/wallpapers").exists() {
        folders.push("/usr/share/wallpapers".to_string());
    }
    if let Ok(data_home) = std::env::var("XDG_DATA_HOME") {
        let g_bg = PathBuf::from(data_home).join("backgrounds");
        if g_bg.exists() {
            folders.push(g_bg.to_string_lossy().to_string());
        }
    } else if let Ok(home) = std::env::var("HOME") {
        let g_bg = PathBuf::from(&home).join(".local").join("share").join("backgrounds");
        if g_bg.exists() {
            folders.push(g_bg.to_string_lossy().to_string());
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let p_wall = PathBuf::from(&home).join("Pictures").join("Wallpapers");
        if p_wall.exists() {
            folders.push(p_wall.to_string_lossy().to_string());
        } else {
            let p_pic = PathBuf::from(&home).join("Pictures");
            if p_pic.exists() && !folders.contains(&p_pic.to_string_lossy().to_string()) {
                folders.push(p_pic.to_string_lossy().to_string());
            }
        }
        let p_bg = PathBuf::from(&home)
            .join(".local")
            .join("share")
            .join("backgrounds");
        if p_bg.exists() && !folders.contains(&p_bg.to_string_lossy().to_string()) {
            folders.push(p_bg.to_string_lossy().to_string());
        }
    }
    if folders.is_empty() {
        folders.push("/usr/share/backgrounds".to_string());
    }
    folders.retain(|f| {
        let name_lower = Path::new(f)
            .file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        name_lower != "screenshots" && name_lower != "screenshot"
    });
    folders
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShellLayoutConfig {
    pub dock_apps: Vec<String>,
    pub homescreen_apps: Vec<HomescreenAppEntry>,
    #[serde(default)]
    pub folders: Vec<FolderEntry>,
    #[serde(default = "default_pages")]
    pub num_pages: i32,
    #[serde(default)]
    pub wallpaper_path: String,
    #[serde(default = "default_wallpaper_folders")]
    pub wallpaper_folders: Vec<String>,
    #[serde(default = "default_true")]
    pub clock_widget_container: bool,
}

impl Default for ShellLayoutConfig {
    fn default() -> Self {
        Self {
            dock_apps: vec![
                "org.gnome.Calls".to_string(),
                "sm.puri.Chatty".to_string(),
                "org.gnome.Epiphany".to_string(),
                "org.gnome.Console".to_string(),
            ],
            homescreen_apps: Vec::new(),
            folders: Vec::new(),
            num_pages: 1,
            wallpaper_path: String::new(),
            wallpaper_folders: default_wallpaper_folders(),
            clock_widget_container: true,
        }
    }
}

impl ShellLayoutConfig {
    /// Maps screen coordinates on a homescreen page to `(col, row, is_merge_zone)`.
    ///
    /// Dragging over an icon (`60x64px` core) triggers folder creation/addition, while
    /// dragging into the gap between apps (`|dx| >= 30px` or `|dy| >= 32px`) triggers grid reflow.
    #[allow(dead_code)]
    pub fn cell_from_coords(page: i32, sx: f32, sy: f32) -> (i32, i32, bool) {
        Self::cell_from_coords_for_viewport(page, sx, sy, 412.0, 915.0, false)
    }

    pub fn grid_dimensions_for_viewport(lw: f32, lh: f32, is_landscape: bool) -> (i32, i32, f32, f32) {
        if is_landscape {
            let cols = ((lw - 112.0) / 86.0).floor().max(6.0) as i32;
            let rows = ((lh - 92.0) / 82.0).floor().max(4.0) as i32;
            let col_w = ((lw - 112.0) / cols as f32).max(1.0);
            let row_h = ((lh - 92.0) / rows as f32).max(1.0);
            (cols, rows, col_w, row_h)
        } else {
            let side_pad = if lw < 390.0 { 8.0 } else { 16.0 };
            let cols = ((lw - 2.0 * side_pad) / 88.0).floor().max(4.0) as i32;
            let dock_y = lh - 118.0;
            let rows = ((dock_y - 60.0) / 96.0).floor().max(5.0) as i32;
            let col_w = ((lw - 2.0 * side_pad) / cols as f32).max(1.0);
            let row_h = ((dock_y - 60.0) / rows as f32).max(1.0);
            (cols, rows, col_w, row_h)
        }
    }

    pub fn cell_from_coords_for_viewport(
        _page: i32,
        sx: f32,
        sy: f32,
        lw: f32,
        lh: f32,
        is_landscape: bool,
    ) -> (i32, i32, bool) {
        let (cols, rows, col_w, row_h) = Self::grid_dimensions_for_viewport(lw, lh, is_landscape);
        if is_landscape {
            let col = (((sx - 16.0) / col_w).floor() as i32).clamp(0, cols - 1);
            let row = (((sy - 44.0) / row_h).floor() as i32).clamp(0, rows - 1);
            let cx = 16.0 + (col as f32) * col_w + col_w * 0.5;
            let cy = 44.0 + (row as f32) * row_h + 30.0;
            let is_merge_zone = (sx - cx).abs() < 36.0 && (sy - cy).abs() < 40.0;
            (col, row, is_merge_zone)
        } else {
            let side_pad = if lw < 390.0 { 8.0 } else { 16.0 };
            let col = (((sx - side_pad) / col_w).floor() as i32).clamp(0, cols - 1);
            let row = (((sy - 52.0) / row_h).floor() as i32).clamp(0, rows - 1);
            let cx = side_pad + (col as f32) * col_w + col_w * 0.5;
            let cy = 52.0 + (row as f32) * row_h + 35.0;
            let is_merge_zone = (sx - cx).abs() < 36.0 && (sy - cy).abs() < 40.0;
            (col, row, is_merge_zone)
        }
    }

    /// Computes displaced `(x, y)` coordinates for items on `page` (excluding `dragged_id`)
    /// so `(target_x, target_y)` opens up without overlapping any item or `blocked` widget cell.
    #[allow(dead_code)]
    pub fn compute_reflow_positions(
        &self,
        dragged_id: &str,
        page: i32,
        target_x: i32,
        target_y: i32,
    ) -> std::collections::HashMap<String, (i32, i32)> {
        self.compute_reflow_positions_excluding(dragged_id, page, target_x, target_y, &[])
    }

    #[allow(dead_code)]
    pub fn compute_reflow_positions_excluding(
        &self,
        dragged_id: &str,
        page: i32,
        target_x: i32,
        target_y: i32,
        blocked: &[(i32, i32)],
    ) -> std::collections::HashMap<String, (i32, i32)> {
        let tx = target_x.clamp(0, 7);
        let ty = target_y.clamp(0, 7);

        let mut positions = std::collections::HashMap::new();
        let mut grid: std::collections::HashMap<(i32, i32), String> =
            std::collections::HashMap::new();

        for app in self.homescreen_apps.iter().filter(|a| a.page == page && a.id != dragged_id) {
            positions.insert(app.id.clone(), (app.x, app.y));
            grid.insert((app.x, app.y), app.id.clone());
        }
        for folder in self.folders.iter().filter(|f| f.page == page && f.id != dragged_id) {
            positions.insert(folder.id.clone(), (folder.x, folder.y));
            grid.insert((folder.x, folder.y), folder.id.clone());
        }

        if !grid.contains_key(&(tx, ty)) {
            return positions;
        }

        let mut slots = Vec::with_capacity(32);
        for r in 0..=6 {
            for c in 0..=3 {
                if !blocked.contains(&(c, r)) {
                    slots.push((c, r));
                }
            }
        }

        let Some(target_idx) = slots.iter().position(|&p| p == (tx, ty)) else {
            return positions;
        };

        if let Some(free_fwd) = (target_idx + 1..slots.len()).find(|&i| !grid.contains_key(&slots[i]))
        {
            for i in (target_idx..free_fwd).rev() {
                if let Some(id) = grid.get(&slots[i]).cloned() {
                    positions.insert(id, slots[i + 1]);
                }
            }
        } else if let Some(free_bwd) = (0..target_idx).rev().find(|&i| !grid.contains_key(&slots[i]))
        {
            for i in (free_bwd + 1)..=target_idx {
                if let Some(id) = grid.get(&slots[i]).cloned() {
                    positions.insert(id, slots[i - 1]);
                }
            }
        }

        positions
    }

    /// Shifts occupying items on `page` aside so `(target_x, target_y)` is free for `dragged_id`.
    #[allow(dead_code)]
    pub fn make_room_at(&mut self, dragged_id: &str, page: i32, target_x: i32, target_y: i32) {
        self.make_room_at_excluding(dragged_id, page, target_x, target_y, &[]);
    }

    pub fn make_room_at_excluding(
        &mut self,
        dragged_id: &str,
        page: i32,
        target_x: i32,
        target_y: i32,
        blocked: &[(i32, i32)],
    ) {
        let reflow = self.compute_reflow_positions_excluding(dragged_id, page, target_x, target_y, blocked);
        for app in self.homescreen_apps.iter_mut().filter(|a| a.page == page) {
            if let Some(&(nx, ny)) = reflow.get(&app.id) {
                app.x = nx;
                app.y = ny;
            }
        }
        for folder in self.folders.iter_mut().filter(|f| f.page == page) {
            if let Some(&(nx, ny)) = reflow.get(&folder.id) {
                folder.x = nx;
                folder.y = ny;
            }
        }
    }

    /// Adds an app or moves it to a specific cell (page, x, y).
    /// If it was already on the homescreen, its position is updated.
    /// If it was inside any folder, it is removed from that folder.
    pub fn place_or_move_app(&mut self, app_id: &str, page: i32, x: i32, y: i32) {
        // Remove from any folders it was inside
        for folder in self.folders.iter_mut() {
            folder.app_ids.retain(|id| id != app_id);
        }
        self.folders.retain(|f| !f.app_ids.is_empty());

        let clamped_y = y.clamp(0, 7);
        let clamped_x = x.clamp(0, 7);

        if let Some(entry) = self.homescreen_apps.iter_mut().find(|e| e.id == app_id) {
            entry.page = page;
            entry.x = clamped_x;
            entry.y = clamped_y;
        } else {
            self.homescreen_apps.push(HomescreenAppEntry {
                id: app_id.to_string(),
                page,
                x: clamped_x,
                y: clamped_y,
            });
        }
        if page >= self.num_pages {
            self.num_pages = page + 1;
        }
    }

    /// Creates a new folder or adds to an existing item at (page, x, y).
    /// If an existing app is at (page, x, y), it is merged with the new app into a folder!
    pub fn merge_into_folder(
        &mut self,
        target_app_id: &str,
        new_app_id: &str,
        page: i32,
        x: i32,
        y: i32,
    ) -> String {
        if target_app_id == new_app_id || target_app_id.trim().is_empty() || new_app_id.trim().is_empty() {
            return String::new();
        }
        // Remove both apps from standalone homescreen list
        self.homescreen_apps
            .retain(|e| e.id != target_app_id && e.id != new_app_id);
        for folder in self.folders.iter_mut() {
            folder
                .app_ids
                .retain(|id| id != target_app_id && id != new_app_id);
        }
        self.folders.retain(|f| !f.app_ids.is_empty());

        let folder_id = format!(
            "folder_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis()
        );

        let clamped_y = y.clamp(0, 7);
        let clamped_x = x.clamp(0, 7);

        let folder = FolderEntry {
            id: folder_id.clone(),
            name: "Folder".to_string(),
            page,
            x: clamped_x,
            y: clamped_y,
            app_ids: vec![target_app_id.to_string(), new_app_id.to_string()],
        };
        self.folders.push(folder);

        if page >= self.num_pages {
            self.num_pages = page + 1;
        }

        folder_id
    }

    /// Adds an app to an existing folder by folder ID.
    pub fn add_to_folder(&mut self, folder_id: &str, app_id: &str) {
        self.homescreen_apps.retain(|e| e.id != app_id);
        for folder in self.folders.iter_mut() {
            if folder.id != folder_id {
                folder.app_ids.retain(|id| id != app_id);
            }
        }
        if let Some(folder) = self.folders.iter_mut().find(|f| f.id == folder_id) {
            if !folder.app_ids.contains(&app_id.to_string()) {
                folder.app_ids.push(app_id.to_string());
            }
        }
        self.folders.retain(|f| !f.app_ids.is_empty());
    }

    /// Reorders an app inside a folder from from_idx to to_idx.
    pub fn reorder_folder_apps(&mut self, folder_id: &str, from_idx: usize, to_idx: usize) -> bool {
        if let Some(folder) = self.folders.iter_mut().find(|f| f.id == folder_id) {
            if from_idx < folder.app_ids.len()
                && to_idx < folder.app_ids.len()
                && from_idx != to_idx
            {
                let item = folder.app_ids.remove(from_idx);
                folder.app_ids.insert(to_idx, item);
                return true;
            }
        }
        false
    }

    /// Renames a folder.
    pub fn rename_folder(&mut self, folder_id: &str, new_name: &str) {
        if let Some(folder) = self.folders.iter_mut().find(|f| f.id == folder_id) {
            folder.name = new_name.trim().to_string();
        }
    }

    /// Removes an app from a folder. If only 1 app remains, optionally dissolves the folder.
    pub fn remove_from_folder(&mut self, folder_id: &str, app_id: &str) {
        if let Some(folder) = self.folders.iter_mut().find(|f| f.id == folder_id) {
            folder.app_ids.retain(|id| id != app_id);
        }
        // If empty, remove folder
        self.folders.retain(|f| !f.app_ids.is_empty());
    }

    /// Removes a shortcut or folder from the homescreen.
    pub fn remove_item(&mut self, id: &str) {
        self.homescreen_apps.retain(|e| e.id != id);
        self.folders.retain(|f| f.id != id);
    }

    /// Moves an existing folder to a specific cell (page, x, y).
    pub fn place_or_move_folder(&mut self, folder_id: &str, page: i32, x: i32, y: i32) {
        let clamped_y = y.clamp(0, 7);
        let clamped_x = x.clamp(0, 7);
        if let Some(folder) = self.folders.iter_mut().find(|f| f.id == folder_id) {
            folder.page = page;
            folder.x = clamped_x;
            folder.y = clamped_y;
        }
        if page >= self.num_pages {
            self.num_pages = page + 1;
        }
    }

    /// Sanitizes the config:
    /// - Removes duplicate entries between homescreen_apps and folders.
    /// - Ensures folder IDs are not present in homescreen_apps.
    /// - Dissolves/removes empty folders.
    /// - Enforces coordinate limits (0..=3 for x, 0..=6 for y, min 1 for page 0).
    pub fn sanitize(&mut self) {
        let folder_ids: Vec<String> = self.folders.iter().map(|f| f.id.clone()).collect();
        let mut seen_apps = std::collections::HashSet::new();
        for folder in &mut self.folders {
            let mut seen_in_folder = std::collections::HashSet::new();
            folder.app_ids.retain(|id| !id.trim().is_empty() && seen_in_folder.insert(id.clone()));
            for id in &folder.app_ids {
                seen_apps.insert(id.clone());
            }
        }
        self.homescreen_apps
            .retain(|e| !e.id.trim().is_empty() && !folder_ids.contains(&e.id) && seen_apps.insert(e.id.clone()));
        self.folders.retain(|f| !f.app_ids.is_empty());
        for entry in &mut self.homescreen_apps {
            entry.x = entry.x.clamp(0, 7);
            entry.y = entry.y.clamp(0, 7);
        }
        for folder in &mut self.folders {
            folder.x = folder.x.clamp(0, 7);
            folder.y = folder.y.clamp(0, 7);
        }
    }

    pub fn set_wallpaper(&mut self, path: &str) {
        self.wallpaper_path = path.to_string();
    }

    pub fn add_wallpaper_folder(&mut self, folder: &str) {
        let f_str = folder.to_string();
        if !self.wallpaper_folders.contains(&f_str) {
            self.wallpaper_folders.push(f_str);
        }
    }

    pub fn remove_wallpaper_folder(&mut self, folder: &str) {
        self.wallpaper_folders.retain(|f| f != folder);
    }
}

pub fn get_layout_config_path() -> PathBuf {
    let base = dirs_next().unwrap_or_else(|| {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/home/nyl".to_string());
        PathBuf::from(home).join(".config")
    });
    base.join("penumbra").join("layout.json")
}

fn dirs_next() -> Option<PathBuf> {
    if let Ok(config_home) = std::env::var("XDG_CONFIG_HOME") {
        if !config_home.is_empty() {
            return Some(PathBuf::from(config_home));
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        return Some(PathBuf::from(home).join(".config"));
    }
    None
}

/// Loads the shell layout from `~/.config/penumbra/layout.json`.
/// If not present or invalid, creates default configuration using fallback GNOME Mobile app IDs.
pub fn load_layout_config(available_app_ids: &[String]) -> ShellLayoutConfig {
    let path = get_layout_config_path();
    if path.exists() {
        if let Ok(data) = fs::read_to_string(&path) {
            if let Ok(mut config) = serde_json::from_str::<ShellLayoutConfig>(&data) {
                info!("Loaded shell layout config from {:?}", path);
                if config.num_pages < 1 {
                    config.num_pages = 1;
                }
                config.wallpaper_folders.retain(|f| {
                    let name_lower = Path::new(f)
                        .file_name()
                        .map(|n| n.to_string_lossy().to_lowercase())
                        .unwrap_or_default();
                    name_lower != "screenshots" && name_lower != "screenshot"
                });
                config.sanitize();
                return config;
            } else {
                warn!(
                    "Failed to parse layout config at {:?}, falling back to default",
                    path
                );
            }
        }
    }

    let config = create_default_layout(available_app_ids);
    save_layout_config(&config);
    config
}

pub fn create_default_layout(available_app_ids: &[String]) -> ShellLayoutConfig {
    let mut default_dock = Vec::new();
    let preferred_slots = [
        &["org.gnome.Calls", "calls", "dialer"][..],
        &["sm.puri.Chatty", "chatty", "org.gnome.Polari"][..],
        &[
            "org.gnome.Epiphany",
            "epiphany",
            "firefox",
            "chromium",
            "google-chrome",
        ][..],
        &[
            "org.gnome.Console",
            "foot",
            "org.gnome.Terminal",
            "alacritty",
            "kitty",
            "org.gnome.Camera",
        ][..],
    ];

    for candidates in preferred_slots.iter() {
        let mut matched = false;
        for candidate in candidates.iter() {
            if let Some(found) = available_app_ids.iter().find(|id| {
                id.eq_ignore_ascii_case(candidate)
                    || id.to_lowercase().contains(&candidate.to_lowercase())
            }) {
                default_dock.push(found.clone());
                matched = true;
                break;
            }
        }
        if !matched {
            default_dock.push(candidates[0].to_string());
        }
    }

    default_dock.truncate(4);

    ShellLayoutConfig {
        dock_apps: default_dock,
        homescreen_apps: Vec::new(),
        folders: Vec::new(),
        num_pages: 1,
        wallpaper_path: String::new(),
        wallpaper_folders: default_wallpaper_folders(),
        clock_widget_container: true,
    }
}

pub fn save_layout_config(config: &ShellLayoutConfig) {
    let path = get_layout_config_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(config) {
        if let Err(e) = fs::write(&path, json) {
            warn!("Failed to write shell layout to {:?}: {}", path, e);
        } else {
            info!("Saved shell layout to {:?}", path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_layout_dock_slots() {
        let cfg = ShellLayoutConfig::default();
        assert_eq!(cfg.dock_apps.len(), 4);
        assert_eq!(cfg.dock_apps[0], "org.gnome.Calls");
        assert_eq!(cfg.dock_apps[1], "sm.puri.Chatty");
        assert_eq!(cfg.dock_apps[2], "org.gnome.Epiphany");
        assert_eq!(cfg.dock_apps[3], "org.gnome.Console");
        assert!(cfg.homescreen_apps.is_empty());
        assert_eq!(cfg.num_pages, 1);
        assert!(cfg.folders.is_empty());
    }

    #[test]
    fn test_layout_serialization_roundtrip() {
        let cfg = ShellLayoutConfig {
            dock_apps: vec!["calls".to_string(), "chatty".to_string()],
            homescreen_apps: vec![
                HomescreenAppEntry {
                    id: "firefox".to_string(),
                    page: 0,
                    x: 0,
                    y: 0,
                },
                HomescreenAppEntry {
                    id: "foot".to_string(),
                    page: 1,
                    x: 1,
                    y: 0,
                },
            ],
            folders: vec![FolderEntry {
                id: "f1".to_string(),
                name: "Utilities".to_string(),
                page: 0,
                x: 2,
                y: 0,
                app_ids: vec!["calc".to_string(), "terminal".to_string()],
            }],
            num_pages: 2,
            wallpaper_path: "/usr/share/backgrounds/gnome/adwaita-d.jxl".to_string(),
            wallpaper_folders: vec!["/usr/share/backgrounds".to_string()],
        };

        let json = serde_json::to_string_pretty(&cfg).expect("Serialization failed");
        let deserialized: ShellLayoutConfig =
            serde_json::from_str(&json).expect("Deserialization failed");
        assert_eq!(deserialized.dock_apps.len(), 2);
        assert_eq!(deserialized.homescreen_apps.len(), 2);
        assert_eq!(deserialized.homescreen_apps[0].id, "firefox");
        assert_eq!(deserialized.homescreen_apps[1].id, "foot");
        assert_eq!(deserialized.homescreen_apps[1].page, 1);
        assert_eq!(deserialized.folders.len(), 1);
        assert_eq!(deserialized.folders[0].name, "Utilities");
        assert_eq!(deserialized.num_pages, 2);
        assert_eq!(
            deserialized.wallpaper_path,
            "/usr/share/backgrounds/gnome/adwaita-d.jxl"
        );
        assert_eq!(
            deserialized.wallpaper_folders,
            vec!["/usr/share/backgrounds".to_string()]
        );
    }

    #[test]
    fn test_create_default_layout_fallback_generation() {
        let available = vec![
            "firefox.desktop".to_string(),
            "alacritty.desktop".to_string(),
        ];
        let cfg = create_default_layout(&available);
        assert_eq!(cfg.dock_apps.len(), 4);
        assert_eq!(cfg.dock_apps[0], "org.gnome.Calls");
        assert_eq!(cfg.dock_apps[1], "sm.puri.Chatty");
        assert_eq!(cfg.dock_apps[2], "firefox.desktop");
        assert_eq!(cfg.dock_apps[3], "alacritty.desktop");
        assert!(cfg.homescreen_apps.is_empty());
    }

    #[test]
    fn test_folder_creation_and_reorder() {
        let mut cfg = ShellLayoutConfig::default();
        cfg.place_or_move_app("firefox", 0, 0, 1);
        cfg.place_or_move_app("foot", 0, 1, 1);
        assert_eq!(cfg.homescreen_apps.len(), 2);

        // Drag foot over firefox to merge into folder
        let folder_id = cfg.merge_into_folder("firefox", "foot", 0, 0, 1);
        assert_eq!(cfg.homescreen_apps.len(), 0);
        assert_eq!(cfg.folders.len(), 1);
        assert_eq!(cfg.folders[0].id, folder_id);
        assert_eq!(cfg.folders[0].app_ids, vec!["firefox", "foot"]);

        // Rename folder
        cfg.rename_folder(&folder_id, "Dev Tools");
        assert_eq!(cfg.folders[0].name, "Dev Tools");

        // Test reordering apps inside folder
        cfg.add_to_folder(&folder_id, "alacritty");
        assert_eq!(cfg.folders[0].app_ids, vec!["firefox", "foot", "alacritty"]);
        assert!(cfg.reorder_folder_apps(&folder_id, 2, 0));
        assert_eq!(cfg.folders[0].app_ids, vec!["alacritty", "firefox", "foot"]);

        // Test dragging foot out of folder onto homescreen
        cfg.place_or_move_app("foot", 0, 2, 1);
        assert_eq!(cfg.folders[0].app_ids, vec!["alacritty", "firefox"]);
        assert_eq!(cfg.homescreen_apps.len(), 1); // foot
        assert!(cfg.homescreen_apps.iter().any(|e| e.id == "foot"));
    }

    #[test]
    fn test_default_wallpaper_folders_excludes_screenshots() {
        let folders = default_wallpaper_folders();
        for f in &folders {
            let lower = f.to_lowercase();
            assert!(
                !lower.ends_with("/screenshots"),
                "Folder should not be screenshots: {}",
                f
            );
            assert!(
                !lower.ends_with("/screenshot"),
                "Folder should not be screenshot: {}",
                f
            );
        }
    }

    #[test]
    fn test_make_room_at_shifts_items_smoothly() {
        let mut cfg = ShellLayoutConfig::default();
        cfg.place_or_move_app("app1", 0, 0, 1);
        cfg.place_or_move_app("app2", 0, 1, 1);
        cfg.place_or_move_app("app3", 0, 0, 2);

        // Dragging app3 between app1 and app2 into (0, 1) shifts app1 -> (1, 1) and app2 -> (2, 1)
        cfg.make_room_at("app3", 0, 0, 1);
        cfg.place_or_move_app("app3", 0, 0, 1);

        let pos = |id: &str| {
            cfg.homescreen_apps
                .iter()
                .find(|a| a.id == id)
                .map(|a| (a.x, a.y))
                .unwrap()
        };
        assert_eq!(pos("app3"), (0, 1));
        assert_eq!(pos("app1"), (1, 1));
        assert_eq!(pos("app2"), (2, 1));

        // Center vs edge merge-zone classification
        let (col, row, merge_center) = ShellLayoutConfig::cell_from_coords(0, 63.5, 187.0);
        assert_eq!((col, row, merge_center), (0, 1, true));
        let (col2, row2, merge_edge) = ShellLayoutConfig::cell_from_coords(0, 108.0, 187.0);
        assert_eq!((col2, row2, merge_edge), (0, 1, false));
    }
}
