//! Matrix user profile, displayname, and mxc:// avatar caching (Element X parity).

use std::fs;
use std::io::Read;

use serde_json::Value;

use crate::protocols::matrix::{
    encode_path_component, ensure_session, find_account, http_agent,
};
use crate::protocols::profiles::{
    avatar_cache_dir, avatar_cache_path, get_cached_profile, upsert_cached_profile,
    CachedUserProfile,
};
use crate::protocols::ProtocolKind;

pub fn cache_mxc_avatar(homeserver: &str, token: &str, mxc_url: &str) -> String {
    let Some(rest) = mxc_url.strip_prefix("mxc://") else {
        return String::new();
    };
    let Some((server, media_id)) = rest.split_once('/') else {
        return String::new();
    };
    for ext in ["png", "jpg", "gif", "webp"] {
        let candidate = avatar_cache_path(mxc_url, ext);
        if candidate.exists() {
            return candidate.to_string_lossy().to_string();
        }
    }
    let _ = fs::create_dir_all(avatar_cache_dir());
    let endpoints = [
        format!(
            "{}/_matrix/client/v1/media/download/{}/{}",
            homeserver.trim_end_matches('/'),
            server,
            media_id
        ),
        format!(
            "{}/_matrix/media/v3/download/{}/{}",
            homeserver.trim_end_matches('/'),
            server,
            media_id
        ),
    ];
    let agent = http_agent();
    for url in endpoints {
        if let Ok(resp) = agent
            .get(&url)
            .header("Authorization", &format!("Bearer {}", token))
            .call()
        {
            if resp.status().as_u16() < 400 {
                let mut bytes = Vec::new();
                if resp.into_body().into_reader().read_to_end(&mut bytes).is_ok()
                    && !bytes.is_empty()
                {
                    let ext = crate::protocols::matrix::detect_image_ext(&bytes);
                    let path = avatar_cache_path(mxc_url, ext);
                    if fs::write(&path, &bytes).is_ok() {
                        return path.to_string_lossy().to_string();
                    }
                }
            }
        }
    }
    String::new()
}

pub fn fetch_user_profile(account_id: &str, user_id: &str) -> Result<CachedUserProfile, String> {
    if let Some(cached) = get_cached_profile(ProtocolKind::Matrix, user_id) {
        if !cached.local_avatar_path.is_empty() || !cached.display_name.is_empty() {
            return Ok(cached);
        }
    }
    let acc = find_account(account_id)
        .ok_or_else(|| "Matrix account not found".to_string())?;
    let sess = ensure_session(&acc)?;
    let url = format!(
        "{}/_matrix/client/v3/profile/{}",
        sess.homeserver.trim_end_matches('/'),
        encode_path_component(user_id)
    );
    let resp = http_agent()
        .get(&url)
        .header("Authorization", &format!("Bearer {}", sess.access_token))
        .call()
        .map_err(|e| format!("Profile fetch failed: {e}"))?;
    let body: Value = resp
        .into_body()
        .read_json()
        .map_err(|e| format!("Invalid profile JSON: {e}"))?;
    let display_name = body
        .get("displayname")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let avatar_url = body
        .get("avatar_url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let local_avatar_path = if !avatar_url.is_empty() {
        cache_mxc_avatar(&sess.homeserver, &sess.access_token, &avatar_url)
    } else {
        String::new()
    };
    let prof = CachedUserProfile {
        protocol: ProtocolKind::Matrix,
        account_id: account_id.to_string(),
        user_id: user_id.to_string(),
        display_name,
        avatar_url,
        local_avatar_path,
        status_text: "Matrix".to_string(),
        is_blocked: false,
    };
    upsert_cached_profile(prof.clone());
    Ok(prof)
}
