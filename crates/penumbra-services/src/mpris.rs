//! MPRIS2 (`org.mpris.MediaPlayer2.*`) session D-Bus client for real media playback
//! control and metadata (Firefox, Spotify, Chromium, VLC, MPV, etc.).

use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::PathBuf;

use zbus::{
    zvariant::{ObjectPath, OwnedValue},
    Connection, Proxy,
};

#[derive(Debug, Clone, PartialEq)]
pub struct MprisMediaState {
    pub bus_name: String,
    pub player_name: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub art_path: Option<String>,
    pub track_id: String,
    pub length_us: i64,
    pub position_us: i64,
    pub position_text: String,
    pub duration_text: String,
    pub is_playing: bool,
    pub progress: f32,
}

fn format_duration(us: i64) -> String {
    if us <= 0 {
        return "0:00".to_string();
    }
    let total_secs = us / 1_000_000;
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}")
    } else {
        format!("{mins}:{secs:02}")
    }
}

fn resolve_art_path(art_url: &str) -> Option<String> {
    let trimmed = art_url.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(path) = trimmed.strip_prefix("file://") {
        let decoded = path.replace("%20", " ");
        let p = PathBuf::from(&decoded);
        if p.exists() {
            return Some(decoded);
        }
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix("data:image/") {
        if let Some((_, b64)) = rest.split_once(";base64,") {
            let mut hasher = Sha256::new();
            hasher.update(trimmed.as_bytes());
            let hash = hex::encode(hasher.finalize());
            let runtime_dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".to_string());
            let cache_path = PathBuf::from(runtime_dir).join(format!("penumbra-mpris-art-{}.img", &hash[..16]));
            if cache_path.exists() {
                return Some(cache_path.to_string_lossy().to_string());
            }
            if let Some(bytes) = decode_base64(b64) {
                if std::fs::write(&cache_path, bytes).is_ok() {
                    return Some(cache_path.to_string_lossy().to_string());
                }
            }
        }
        return None;
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        let mut hasher = Sha256::new();
        hasher.update(trimmed.as_bytes());
        let hash = hex::encode(hasher.finalize());
        let runtime_dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".to_string());
        let cache_path = PathBuf::from(runtime_dir).join(format!("penumbra-mpris-art-{}.img", &hash[..16]));
        if cache_path.exists() {
            return Some(cache_path.to_string_lossy().to_string());
        }
        let ok = std::process::Command::new("curl")
            .args(["-fsSL", "--max-time", "3", "-o"])
            .arg(&cache_path)
            .arg(trimmed)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok && cache_path.exists() {
            return Some(cache_path.to_string_lossy().to_string());
        }
    }
    None
}

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;
    for b in input.bytes() {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\n' | b'\r' | b' ' | b'\t' => continue,
            _ => return None,
        };
        buf = (buf << 6) | (val as u32);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    Some(out)
}

fn friendly_player_name(bus_name: &str, identity: Option<String>) -> String {
    if let Some(id) = identity {
        let trimmed = id.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    let short = bus_name
        .strip_prefix("org.mpris.MediaPlayer2.")
        .unwrap_or(bus_name)
        .split('.')
        .next()
        .unwrap_or("Media");
    let mut chars = short.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => "Media".to_string(),
    }
}

fn value_to_string(val: &OwnedValue) -> Option<String> {
    if let Ok(s) = <&str>::try_from(val) {
        return Some(s.to_string());
    }
    if let Ok(arr) = <Vec<String>>::try_from(val.clone()) {
        let joined = arr.join(", ");
        if !joined.is_empty() {
            return Some(joined);
        }
    }
    None
}

fn value_to_i64(val: &OwnedValue) -> Option<i64> {
    i64::try_from(val)
        .ok()
        .or_else(|| u64::try_from(val).ok().map(|v| v as i64))
}

async fn read_player_state(conn: &Connection, bus_name: &str) -> Option<MprisMediaState> {
    let player_proxy = Proxy::new(
        conn,
        bus_name,
        "/org/mpris/MediaPlayer2",
        "org.mpris.MediaPlayer2.Player",
    )
    .await
    .ok()?;

    let status: String = player_proxy
        .get_property("PlaybackStatus")
        .await
        .unwrap_or_else(|_| "Stopped".to_string());
    let is_playing = status.eq_ignore_ascii_case("Playing");

    let metadata: HashMap<String, OwnedValue> = player_proxy
        .get_property("Metadata")
        .await
        .unwrap_or_default();

    let title = metadata
        .get("xesam:title")
        .and_then(value_to_string)
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let artist = metadata
        .get("xesam:artist")
        .and_then(value_to_string)
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let album = metadata
        .get("xesam:album")
        .and_then(value_to_string)
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let art_url = metadata
        .get("mpris:artUrl")
        .and_then(value_to_string)
        .unwrap_or_default();
    let track_id = metadata
        .get("mpris:trackid")
        .and_then(value_to_string)
        .unwrap_or_default();

    if status.eq_ignore_ascii_case("Stopped") && title.is_empty() {
        return None;
    }

    let length_us = metadata.get("mpris:length").and_then(value_to_i64).unwrap_or(0);
    let position_us: i64 = player_proxy.get_property("Position").await.unwrap_or(0);
    let progress = if length_us > 0 && position_us >= 0 {
        (position_us as f64 / length_us as f64).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    let art_path = if art_url.is_empty() {
        None
    } else {
        tokio::task::spawn_blocking(move || resolve_art_path(&art_url))
            .await
            .ok()
            .flatten()
    };

    let root_proxy = Proxy::new(
        conn,
        bus_name,
        "/org/mpris/MediaPlayer2",
        "org.mpris.MediaPlayer2",
    )
    .await
    .ok();
    let identity: Option<String> = match root_proxy {
        Some(p) => p.get_property("Identity").await.ok(),
        None => None,
    };

    let player_name = friendly_player_name(bus_name, identity);
    let display_title = if title.is_empty() {
        player_name.clone()
    } else {
        title
    };
    let display_artist = if artist.is_empty() {
        if album.is_empty() {
            player_name.clone()
        } else {
            album.clone()
        }
    } else if !album.is_empty() && album != artist {
        format!("{artist} · {album}")
    } else {
        artist
    };

    Some(MprisMediaState {
        bus_name: bus_name.to_string(),
        player_name,
        title: display_title,
        artist: display_artist,
        album,
        art_path,
        track_id,
        length_us,
        position_us,
        position_text: format_duration(position_us),
        duration_text: format_duration(length_us),
        is_playing,
        progress,
    })
}

/// Polls session D-Bus for an active `org.mpris.MediaPlayer2.*` player,
/// prioritizing any player currently in `Playing` state.
pub async fn poll_active_media() -> Option<MprisMediaState> {
    let conn = Connection::session().await.ok()?;
    let dbus_proxy = Proxy::new(
        &conn,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
    )
    .await
    .ok()?;
    let names: Vec<String> = dbus_proxy.call("ListNames", &()).await.ok()?;

    let mut fallback: Option<MprisMediaState> = None;
    for name in names {
        if !name.starts_with("org.mpris.MediaPlayer2.") {
            continue;
        }
        if let Some(state) = read_player_state(&conn, &name).await {
            if state.is_playing {
                return Some(state);
            }
            if fallback.is_none() {
                fallback = Some(state);
            }
        }
    }
    fallback
}

/// Calls an MPRIS2 `org.mpris.MediaPlayer2.Player` method (`PlayPause`, `Next`, `Previous`).
pub async fn send_player_command(bus_name: &str, method: &str) {
    let Ok(conn) = Connection::session().await else {
        return;
    };
    let Ok(proxy) = Proxy::new(
        &conn,
        bus_name,
        "/org/mpris/MediaPlayer2",
        "org.mpris.MediaPlayer2.Player",
    )
    .await
    else {
        return;
    };
    let _: Result<(), _> = proxy.call(method, &()).await;
}

/// Seeks the active MPRIS2 player by `offset_us` microseconds (e.g. `-10_000_000` or `+10_000_000`).
pub async fn send_player_seek(bus_name: &str, offset_us: i64) {
    let Ok(conn) = Connection::session().await else {
        return;
    };
    let Ok(proxy) = Proxy::new(
        &conn,
        bus_name,
        "/org/mpris/MediaPlayer2",
        "org.mpris.MediaPlayer2.Player",
    )
    .await
    else {
        return;
    };
    let _: Result<(), _> = proxy.call("Seek", &(offset_us,)).await;
}

/// Seeks the active MPRIS2 player to an absolute position (`SetPosition`), falling back to relative `Seek`.
pub async fn send_player_set_position(
    bus_name: &str,
    track_id: &str,
    current_us: i64,
    target_us: i64,
) {
    let Ok(conn) = Connection::session().await else {
        return;
    };
    let Ok(proxy) = Proxy::new(
        &conn,
        bus_name,
        "/org/mpris/MediaPlayer2",
        "org.mpris.MediaPlayer2.Player",
    )
    .await
    else {
        return;
    };
    let path_str = if track_id.starts_with('/') {
        track_id
    } else {
        "/org/mpris/MediaPlayer2/TrackList/NoTrack"
    };
    if let Ok(obj_path) = ObjectPath::try_from(path_str) {
        if proxy.call::<_, _, ()>("SetPosition", &(obj_path, target_us)).await.is_ok() {
            return;
        }
    }
    let delta = target_us - current_us;
    let _: Result<(), _> = proxy.call("Seek", &(delta,)).await;
}

