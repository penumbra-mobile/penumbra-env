use chrono::{DateTime, Local};
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortBy {
    Name,
    Size,
    Modified,
}

#[derive(Debug, Clone)]
pub struct FileEntryInfo {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size_bytes: u64,
    pub size_text: String,
    pub modified_secs: i64,
    pub modified_text: String,
    pub icon_kind: String,
    pub trash_original_path: String,
}

#[derive(Debug, Clone)]
pub struct PlaceInfo {
    pub id: String,
    pub label: String,
    pub path: String,
    pub icon: String,
}

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

pub fn trash_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".local/share"))
        .join("Trash")
}

/// Resolves standard XDG user directories from `~/.config/user-dirs.dirs` with sensible fallbacks.
pub fn xdg_places() -> Vec<PlaceInfo> {
    let home = home_dir();
    let config_dir = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    let user_dirs_file = config_dir.join("user-dirs.dirs");

    let mut overrides: HashMap<String, PathBuf> = HashMap::new();
    if let Ok(content) = fs::read_to_string(&user_dirs_file) {
        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with('#') || trimmed.is_empty() {
                continue;
            }
            if let Some((k, v)) = trimmed.split_once('=') {
                let val = v.trim().trim_matches('"');
                let resolved = if let Some(rest) = val.strip_prefix("$HOME/") {
                    home.join(rest)
                } else if val == "$HOME" {
                    home.clone()
                } else {
                    PathBuf::from(val)
                };
                overrides.insert(k.trim().to_string(), resolved);
            }
        }
    }

    let resolve = |key: &str, fallback: &str| -> String {
        overrides
            .get(key)
            .cloned()
            .unwrap_or_else(|| home.join(fallback))
            .to_string_lossy()
            .to_string()
    };

    vec![
        PlaceInfo {
            id: "home".into(),
            label: "Home".into(),
            path: home.to_string_lossy().to_string(),
            icon: "home".into(),
        },
        PlaceInfo {
            id: "downloads".into(),
            label: "Downloads".into(),
            path: resolve("XDG_DOWNLOAD_DIR", "Downloads"),
            icon: "download".into(),
        },
        PlaceInfo {
            id: "documents".into(),
            label: "Documents".into(),
            path: resolve("XDG_DOCUMENTS_DIR", "Documents"),
            icon: "description".into(),
        },
        PlaceInfo {
            id: "pictures".into(),
            label: "Pictures".into(),
            path: resolve("XDG_PICTURES_DIR", "Pictures"),
            icon: "image".into(),
        },
        PlaceInfo {
            id: "music".into(),
            label: "Music".into(),
            path: resolve("XDG_MUSIC_DIR", "Music"),
            icon: "audio".into(),
        },
        PlaceInfo {
            id: "videos".into(),
            label: "Videos".into(),
            path: resolve("XDG_VIDEOS_DIR", "Videos"),
            icon: "video".into(),
        },
        PlaceInfo {
            id: "trash".into(),
            label: "Trash".into(),
            path: "trash://".into(),
            icon: "trash".into(),
        },
        PlaceInfo {
            id: "root".into(),
            label: "Filesystem".into(),
            path: "/".into(),
            icon: "drive".into(),
        },
    ]
}

pub fn format_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;
    if bytes >= GB {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.1} KB", bytes as f64 / KB as f64)
    } else {
        format!("{} B", bytes)
    }
}

pub fn classify_icon(name: &str, is_dir: bool) -> String {
    if is_dir {
        return "folder".to_string();
    }
    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "svg" | "bmp" | "avif" => "image".into(),
        "mp4" | "mkv" | "webm" | "avi" | "mov" => "video".into(),
        "mp3" | "flac" | "ogg" | "wav" | "m4a" | "opus" => "audio".into(),
        "zip" | "tar" | "gz" | "xz" | "zst" | "7z" | "rar" => "archive".into(),
        _ => "file".into(),
    }
}

pub fn list_directory(
    dir: &Path,
    show_hidden: bool,
    query: &str,
    sort_by: SortBy,
) -> io::Result<Vec<FileEntryInfo>> {
    if dir == Path::new("trash://") {
        return Ok(list_trash(query));
    }

    let q = query.trim().to_lowercase();
    let mut entries = Vec::new();

    for item in fs::read_dir(dir)? {
        let Ok(entry) = item else { continue };
        let name = entry.file_name().to_string_lossy().to_string();
        if !show_hidden && name.starts_with('.') {
            continue;
        }
        if !q.is_empty() && !name.to_lowercase().contains(&q) {
            continue;
        }
        let path = entry.path();
        let meta = fs::metadata(&path).or_else(|_| fs::symlink_metadata(&path));
        let (is_dir, size_bytes, modified_secs, modified_text) = match meta {
            Ok(m) => {
                let is_d = m.is_dir();
                let sz = if is_d { 0 } else { m.len() };
                let (secs, mtext) = m
                    .modified()
                    .ok()
                    .map(|t| {
                        let dt: DateTime<Local> = t.into();
                        (dt.timestamp(), dt.format("%Y-%m-%d %H:%M").to_string())
                    })
                    .unwrap_or((0, String::new()));
                (is_d, sz, secs, mtext)
            }
            Err(_) => (path.is_dir(), 0, 0, String::new()),
        };

        entries.push(FileEntryInfo {
            icon_kind: classify_icon(&name, is_dir),
            size_text: if is_dir {
                "Folder".to_string()
            } else {
                format_size(size_bytes)
            },
            name,
            path: path.to_string_lossy().to_string(),
            is_dir,
            size_bytes,
            modified_secs,
            modified_text,
            trash_original_path: String::new(),
        });
    }

    entries.sort_by(|a, b| {
        b.is_dir.cmp(&a.is_dir).then_with(|| match sort_by {
            SortBy::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
            SortBy::Size => b.size_bytes.cmp(&a.size_bytes),
            SortBy::Modified => b.modified_secs.cmp(&a.modified_secs),
        })
    });

    Ok(entries)
}

fn percent_encode_path(p: &str) -> String {
    let mut out = String::with_capacity(p.len());
    for b in p.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(*b as char)
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex_str, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

pub fn list_trash(query: &str) -> Vec<FileEntryInfo> {
    let files_dir = trash_dir().join("files");
    let info_dir = trash_dir().join("info");
    let Ok(rd) = fs::read_dir(&files_dir) else {
        return Vec::new();
    };
    let q = query.trim().to_lowercase();
    let mut out = Vec::new();

    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !q.is_empty() && !name.to_lowercase().contains(&q) {
            continue;
        }
        let path = entry.path();
        let is_dir = path.is_dir();
        let size_bytes = fs::metadata(&path).map(|m| if is_dir { 0 } else { m.len() }).unwrap_or(0);
        let info_file = info_dir.join(format!("{name}.trashinfo"));
        let mut orig_path = String::new();
        let mut del_date = String::new();
        if let Ok(info) = fs::read_to_string(info_file) {
            for line in info.lines() {
                if let Some(p) = line.strip_prefix("Path=") {
                    orig_path = percent_decode(p.trim());
                } else if let Some(d) = line.strip_prefix("DeletionDate=") {
                    del_date = d.trim().replace('T', " ");
                }
            }
        }
        out.push(FileEntryInfo {
            icon_kind: classify_icon(&name, is_dir),
            size_text: if is_dir { "Folder".into() } else { format_size(size_bytes) },
            name,
            path: path.to_string_lossy().to_string(),
            is_dir,
            size_bytes,
            modified_secs: 0,
            modified_text: del_date,
            trash_original_path: orig_path,
        });
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}

/// Moves a file or directory to FreeDesktop Trash (`~/.local/share/Trash`).
pub fn move_to_trash(src: &Path) -> io::Result<()> {
    let tdir = trash_dir();
    let files_dir = tdir.join("files");
    let info_dir = tdir.join("info");
    fs::create_dir_all(&files_dir)?;
    fs::create_dir_all(&info_dir)?;

    let base_name = src
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Invalid file name"))?;

    let mut dest_name = base_name.to_string();
    let mut counter = 1u32;
    while files_dir.join(&dest_name).exists() || info_dir.join(format!("{dest_name}.trashinfo")).exists() {
        dest_name = format!("{base_name}.{counter}");
        counter += 1;
    }

    let abs_src = fs::canonicalize(src).unwrap_or_else(|_| src.to_path_buf());
    let now = Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
    let trash_info = format!(
        "[Trash Info]\nPath={}\nDeletionDate={}\n",
        percent_encode_path(&abs_src.to_string_lossy()),
        now
    );

    fs::write(info_dir.join(format!("{dest_name}.trashinfo")), trash_info)?;
    let dest = files_dir.join(&dest_name);
    if fs::rename(src, &dest).is_err() {
        copy_recursive(src, &dest)?;
        remove_recursive(src)?;
    }
    Ok(())
}

pub fn restore_from_trash(trash_item_path: &Path) -> io::Result<()> {
    let name = trash_item_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Invalid trash item"))?;
    let info_path = trash_dir().join("info").join(format!("{name}.trashinfo"));
    let info_text = fs::read_to_string(&info_path)?;
    let orig = info_text
        .lines()
        .find_map(|l| l.strip_prefix("Path="))
        .map(|p| PathBuf::from(percent_decode(p.trim())))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Missing Path in trashinfo"))?;

    if let Some(parent) = orig.parent() {
        fs::create_dir_all(parent)?;
    }
    if fs::rename(trash_item_path, &orig).is_err() {
        copy_recursive(trash_item_path, &orig)?;
        remove_recursive(trash_item_path)?;
    }
    let _ = fs::remove_file(info_path);
    Ok(())
}

pub fn empty_trash() -> io::Result<()> {
    let files_dir = trash_dir().join("files");
    let info_dir = trash_dir().join("info");
    if files_dir.exists() {
        for e in fs::read_dir(&files_dir)?.flatten() {
            let _ = remove_recursive(&e.path());
        }
    }
    if info_dir.exists() {
        for e in fs::read_dir(&info_dir)?.flatten() {
            let _ = fs::remove_file(e.path());
        }
    }
    Ok(())
}

pub fn copy_recursive(src: &Path, dst: &Path) -> io::Result<()> {
    if src.is_dir() {
        fs::create_dir_all(dst)?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            copy_recursive(&entry.path(), &dst.join(entry.file_name()))?;
        }
    } else {
        if let Some(p) = dst.parent() {
            fs::create_dir_all(p)?;
        }
        fs::copy(src, dst)?;
    }
    Ok(())
}

pub fn remove_recursive(path: &Path) -> io::Result<()> {
    if path.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

pub fn open_with_default_app(path: &Path) {
    let _ = Command::new("xdg-open").arg(path).spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_format_size_and_classify() {
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(2048), "2.0 KB");
        assert_eq!(classify_icon("photo.png", false), "image");
        assert_eq!(classify_icon("movie.mkv", false), "video");
        assert_eq!(classify_icon("archive.tar.gz", false), "archive");
        assert_eq!(classify_icon("docs", true), "folder");
    }

    #[test]
    fn test_percent_roundtrip() {
        let orig = "/home/user/My Downloads/test file (1).pdf";
        let enc = percent_encode_path(orig);
        assert_eq!(percent_decode(&enc), orig);
    }
}
