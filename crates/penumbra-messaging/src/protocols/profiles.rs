//! Shared user profile, display name, and avatar cache across SMS, XMPP, and Matrix.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::protocols::{messaging_dir, ProtocolKind};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedUserProfile {
    pub protocol: ProtocolKind,
    pub account_id: String,
    pub user_id: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub avatar_url: String,
    #[serde(default)]
    pub local_avatar_path: String,
    #[serde(default)]
    pub status_text: String,
    #[serde(default)]
    pub is_blocked: bool,
}

fn profiles_file_path() -> PathBuf {
    messaging_dir().join("profiles.json")
}

pub fn avatar_cache_dir() -> PathBuf {
    let base = std::env::var("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string())).join(".cache")
        });
    base.join("penumbra").join("messaging").join("avatars")
}

pub fn avatar_cache_path(key: &str, ext: &str) -> PathBuf {
    let mut hasher = Sha256::new();
    hasher.update(key.as_bytes());
    let digest = hex::encode(hasher.finalize());
    avatar_cache_dir().join(format!("{}.{}", &digest[..24], ext))
}

static PROFILE_MEM_CACHE: std::sync::OnceLock<std::sync::Mutex<Option<HashMap<String, CachedUserProfile>>>> =
    std::sync::OnceLock::new();

fn cache_lock() -> &'static std::sync::Mutex<Option<HashMap<String, CachedUserProfile>>> {
    PROFILE_MEM_CACHE.get_or_init(|| std::sync::Mutex::new(None))
}

pub fn load_profiles_map() -> HashMap<String, CachedUserProfile> {
    if let Ok(guard) = cache_lock().lock() {
        if let Some(map) = guard.as_ref() {
            return map.clone();
        }
    }
    let map = if let Ok(raw) = fs::read_to_string(profiles_file_path()) {
        serde_json::from_str::<HashMap<String, CachedUserProfile>>(&raw).unwrap_or_default()
    } else {
        HashMap::new()
    };
    if let Ok(mut guard) = cache_lock().lock() {
        *guard = Some(map.clone());
    }
    map
}

pub fn save_profiles_map(map: &HashMap<String, CachedUserProfile>) {
    if let Ok(mut guard) = cache_lock().lock() {
        *guard = Some(map.clone());
    }
    let path = profiles_file_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(map) {
        let _ = fs::write(path, json);
    }
}

pub fn profile_key(protocol: ProtocolKind, user_id: &str) -> String {
    format!("{}:{}", protocol.as_str(), user_id.trim().to_ascii_lowercase())
}

pub fn get_cached_profile(protocol: ProtocolKind, user_id: &str) -> Option<CachedUserProfile> {
    let key = profile_key(protocol, user_id);
    let mut guard = cache_lock().lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        drop(guard);
        let _ = load_profiles_map();
        guard = cache_lock().lock().unwrap_or_else(|e| e.into_inner());
    }
    guard.as_ref().and_then(|m| m.get(&key).cloned())
}

pub fn upsert_cached_profile(profile: CachedUserProfile) {
    let mut map = load_profiles_map();
    let key = profile_key(profile.protocol, &profile.user_id);
    if let Some(existing) = map.get_mut(&key) {
        let unchanged = (profile.display_name.is_empty() || profile.display_name == existing.display_name)
            && (profile.avatar_url.is_empty() || profile.avatar_url == existing.avatar_url)
            && (profile.local_avatar_path.is_empty()
                || profile.local_avatar_path == existing.local_avatar_path)
            && (profile.status_text.is_empty() || profile.status_text == existing.status_text)
            && (profile.account_id.is_empty() || profile.account_id == existing.account_id)
            && profile.is_blocked == existing.is_blocked;
        if unchanged {
            return;
        }
        if !profile.display_name.is_empty() {
            existing.display_name = profile.display_name;
        }
        if !profile.avatar_url.is_empty() {
            existing.avatar_url = profile.avatar_url;
        }
        if !profile.local_avatar_path.is_empty() {
            existing.local_avatar_path = profile.local_avatar_path;
        }
        if !profile.status_text.is_empty() {
            existing.status_text = profile.status_text;
        }
        if !profile.account_id.is_empty() {
            existing.account_id = profile.account_id;
        }
        existing.is_blocked = profile.is_blocked;
    } else {
        map.insert(key, profile);
    }
    save_profiles_map(&map);
}
