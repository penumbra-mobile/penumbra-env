//! XMPP user profile, nickname, and XEP-0084 / vCard-temp avatar cache (Dino parity).

use std::fs;

use base64::Engine;

use crate::protocols::profiles::{
    avatar_cache_dir, avatar_cache_path, get_cached_profile, upsert_cached_profile,
    CachedUserProfile,
};
use crate::protocols::ProtocolKind;

#[allow(dead_code)]
pub fn cache_xmpp_avatar_base64(jid: &str, b64_data: &str) -> String {
    let cleaned: String = b64_data.chars().filter(|c| !c.is_whitespace()).collect();
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(cleaned) else {
        return String::new();
    };
    if bytes.is_empty() {
        return String::new();
    }
    let _ = fs::create_dir_all(avatar_cache_dir());
    let path = avatar_cache_path(&format!("xmpp:{}", jid.trim().to_ascii_lowercase()), "png");
    if fs::write(&path, &bytes).is_ok() {
        path.to_string_lossy().to_string()
    } else {
        String::new()
    }
}

pub fn record_xmpp_profile(account_id: &str, jid: &str, display_name: &str, status_text: &str) {
    let existing = get_cached_profile(ProtocolKind::Xmpp, jid);
    upsert_cached_profile(CachedUserProfile {
        protocol: ProtocolKind::Xmpp,
        account_id: account_id.to_string(),
        user_id: jid.to_string(),
        display_name: display_name.to_string(),
        avatar_url: String::new(),
        local_avatar_path: existing.map(|p| p.local_avatar_path).unwrap_or_default(),
        status_text: status_text.to_string(),
        is_blocked: false,
    });
}
