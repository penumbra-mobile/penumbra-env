//! Live Mattermost REST API v4 backend (`ureq` + `rustls`),
//! supporting login/PAT auth, teams, channels, DMs/group DMs, posts,
//! threads/replies, reactions, edits, deletes, typing, and file attachments.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::platform::now_epoch_secs;
use crate::protocols::profiles::{self, CachedUserProfile};
use crate::protocols::store::LocalTimelineStore;
use crate::protocols::{
    accounts_file_path, compute_initials, load_json_vec, make_thread_id, messaging_dir,
    parse_thread_id, save_json_vec, AccountConfig, DeliveryStatus, EncryptionState,
    ProtocolBackend, ProtocolKind, ReactionItem, UnifiedMessage, UnifiedThread,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct MattermostSession {
    pub account_id: String,
    pub server_url: String,
    pub user_id: String,
    pub username: String,
    pub token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct MattermostChannelMeta {
    thread_id: String,
    account_id: String,
    channel_id: String,
    team_id: String,
    name: String,
    header: String,
    channel_type: String, // "O", "P", "D", "G"
    oldest_post_id: String,
    #[serde(default)]
    has_older: bool,
    last_post_at: u64,
    last_preview: String,
    unread_count: usize,
}

static SHARED_MM_AGENT: OnceLock<ureq::Agent> = OnceLock::new();

fn http_agent() -> ureq::Agent {
    SHARED_MM_AGENT
        .get_or_init(|| {
            ureq::Agent::config_builder()
                .http_status_as_error(false)
                .timeout_connect(Some(Duration::from_secs(15)))
                .timeout_recv_response(Some(Duration::from_secs(30)))
                .timeout_recv_body(Some(Duration::from_secs(60)))
                .build()
                .into()
        })
        .clone()
}

fn mm_store() -> LocalTimelineStore {
    LocalTimelineStore::new(
        ProtocolKind::Mattermost,
        messaging_dir().join("mattermost_messages.json"),
    )
}

fn sessions_path() -> PathBuf {
    messaging_dir().join("mattermost_sessions.json")
}

fn channels_meta_path() -> PathBuf {
    messaging_dir().join("mattermost_channels.json")
}

fn normalize_server(account: &AccountConfig) -> Result<String, String> {
    let mut s = account.server.trim().trim_end_matches('/').to_string();
    if s.is_empty() {
        if let Some((_, domain)) = account.address.split_once('@') {
            s = format!("https://{domain}");
        }
    }
    if s.is_empty() {
        return Err("Mattermost server URL is required (e.g. https://chat.example.com)".into());
    }
    if !s.starts_with("http://") && !s.starts_with("https://") {
        s = format!("https://{s}");
    }
    Ok(s)
}

fn find_account(account_id: &str) -> Option<AccountConfig> {
    load_json_vec::<AccountConfig>(&accounts_file_path())
        .into_iter()
        .find(|a| a.id == account_id && a.protocol == ProtocolKind::Mattermost)
}

fn find_any_mm_account() -> Option<AccountConfig> {
    load_json_vec::<AccountConfig>(&accounts_file_path())
        .into_iter()
        .find(|a| a.protocol == ProtocolKind::Mattermost && a.enabled)
}

fn parse_mm_json(mut resp: ureq::http::Response<ureq::Body>, action: &str) -> Result<Value, String> {
    let status = resp.status().as_u16();
    let v: Value = resp
        .body_mut()
        .read_json()
        .unwrap_or_else(|_| json!({}));
    if status >= 400 {
        let msg = v["message"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("request failed");
        return Err(format!("{action} ({status}): {msg}"));
    }
    Ok(v)
}

pub(crate) fn ensure_session(account: &AccountConfig) -> Result<MattermostSession, String> {
    let server_url = normalize_server(account)?;
    let mut sessions: Vec<MattermostSession> = load_json_vec(&sessions_path());
    if let Some(existing) = sessions
        .iter()
        .find(|s| s.account_id == account.id && s.server_url == server_url && !s.token.is_empty())
    {
        return Ok(existing.clone());
    }

    if account.password.trim().is_empty() {
        return Err("Mattermost password or personal access token required".into());
    }

    let agent = http_agent();
    let login_id = account.address.trim();
    let login_url = format!("{server_url}/api/v4/users/login");
    let resp = agent
        .post(&login_url)
        .send_json(&json!({
            "login_id": login_id,
            "password": account.password,
        }))
        .map_err(|e| format!("Mattermost login failed: {e}"))?;

    let status = resp.status().as_u16();
    let token_hdr = resp
        .headers()
        .get("Token")
        .and_then(|h| h.to_str().ok())
        .map(str::to_string);

    let sess = if status < 400 {
        let token = token_hdr.ok_or_else(|| "Mattermost login missing Token header".to_string())?;
        let user_v = parse_mm_json(resp, "Mattermost login")?;
        MattermostSession {
            account_id: account.id.clone(),
            server_url,
            user_id: user_v["id"].as_str().unwrap_or("").to_string(),
            username: user_v["username"].as_str().unwrap_or(login_id).to_string(),
            token,
        }
    } else {
        // Fallback: allow using `password` directly as a Personal Access Token
        let me_url = format!("{server_url}/api/v4/users/me");
        let me_resp = agent
            .get(&me_url)
            .header("Authorization", &format!("Bearer {}", account.password.trim()))
            .call()
            .map_err(|e| format!("Mattermost auth failed: {e}"))?;
        let me_v = parse_mm_json(me_resp, "Mattermost PAT auth")?;
        MattermostSession {
            account_id: account.id.clone(),
            server_url,
            user_id: me_v["id"].as_str().unwrap_or("").to_string(),
            username: me_v["username"].as_str().unwrap_or(login_id).to_string(),
            token: account.password.trim().to_string(),
        }
    };

    sessions.retain(|s| s.account_id != account.id);
    sessions.push(sess.clone());
    save_json_vec(&sessions_path(), &sessions);
    Ok(sess)
}

pub fn logout_account(account_id: &str) {
    let mut sessions: Vec<MattermostSession> = load_json_vec(&sessions_path());
    if let Some(sess) = sessions.iter().find(|s| s.account_id == account_id) {
        let url = format!("{}/api/v4/users/logout", sess.server_url);
        let _ = http_agent()
            .post(&url)
            .header("Authorization", &format!("Bearer {}", sess.token))
            .send_json(&json!({}));
    }
    sessions.retain(|s| s.account_id != account_id);
    save_json_vec(&sessions_path(), &sessions);
}

fn cache_user_avatar(sess: &MattermostSession, user_id: &str, display_name: &str) {
    if user_id.is_empty() {
        return;
    }
    if let Some(existing) = profiles::get_cached_profile(ProtocolKind::Mattermost, user_id) {
        if !existing.local_avatar_path.is_empty()
            && std::path::Path::new(&existing.local_avatar_path).exists()
        {
            return;
        }
    }
    let dir = messaging_dir().join("media_cache");
    let _ = fs::create_dir_all(&dir);
    let url = format!("{}/api/v4/users/{user_id}/image", sess.server_url);
    if let Ok(mut resp) = http_agent()
        .get(&url)
        .header("Authorization", &format!("Bearer {}", sess.token))
        .call()
    {
        if resp.status().as_u16() < 400 {
            if let Ok(bytes) = resp.body_mut().read_to_vec() {
                if !bytes.is_empty() {
                    let ext = if bytes.starts_with(b"\xff\xd8\xff") {
                        "jpg"
                    } else if bytes.starts_with(b"GIF8") {
                        "gif"
                    } else {
                        "png"
                    };
                    let path = dir.join(format!("mm_av_{user_id}.{ext}"));
                    if fs::write(&path, &bytes).is_ok() {
                        profiles::upsert_cached_profile(CachedUserProfile {
                            protocol: ProtocolKind::Mattermost,
                            account_id: sess.account_id.clone(),
                            user_id: user_id.to_string(),
                            display_name: display_name.to_string(),
                            avatar_url: url,
                            local_avatar_path: path.to_string_lossy().to_string(),
                            status_text: String::new(),
                            is_blocked: false,
                        });
                    }
                }
            }
        }
    }
}

fn fetch_user_name(
    sess: &MattermostSession,
    user_id: &str,
    cache: &mut HashMap<String, String>,
) -> String {
    if let Some(name) = cache.get(user_id) {
        return name.clone();
    }
    if let Some(prof) = profiles::get_cached_profile(ProtocolKind::Mattermost, user_id) {
        if !prof.display_name.is_empty() {
            cache.insert(user_id.to_string(), prof.display_name.clone());
            return prof.display_name;
        }
    }
    let url = format!("{}/api/v4/users/{user_id}", sess.server_url);
    if let Ok(resp) = http_agent()
        .get(&url)
        .header("Authorization", &format!("Bearer {}", sess.token))
        .call()
    {
        if let Ok(v) = parse_mm_json(resp, "Fetch user") {
            let first = v["first_name"].as_str().unwrap_or("");
            let last = v["last_name"].as_str().unwrap_or("");
            let full = format!("{first} {last}").trim().to_string();
            let name = if !full.is_empty() {
                full
            } else {
                v["nickname"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .or_else(|| v["username"].as_str())
                    .unwrap_or(user_id)
                    .to_string()
            };
            cache.insert(user_id.to_string(), name.clone());
            cache_user_avatar(sess, user_id, &name);
            return name;
        }
    }
    user_id.to_string()
}

fn ingest_posts_json(
    sess: &MattermostSession,
    meta: &mut MattermostChannelMeta,
    v: &Value,
    msgs: &mut Vec<UnifiedMessage>,
    user_cache: &mut HashMap<String, String>,
) -> usize {
    let Some(order) = v["order"].as_array() else {
        return 0;
    };
    let Some(posts) = v["posts"].as_object() else {
        return 0;
    };
    let mut added = 0usize;
    let dir = messaging_dir().join("media_cache");
    let _ = fs::create_dir_all(&dir);

    for pid_val in order.iter().rev() {
        let Some(pid) = pid_val.as_str() else {
            continue;
        };
        let Some(p) = posts.get(pid) else {
            continue;
        };
        if p["delete_at"].as_u64().unwrap_or(0) > 0 {
            msgs.retain(|m| m.id != pid);
            continue;
        }
        let uid = p["user_id"].as_str().unwrap_or("");
        let sender_name = fetch_user_name(sess, uid, user_cache);
        let text = p["message"].as_str().unwrap_or("").to_string();
        let create_at_ms = p["create_at"].as_u64().unwrap_or(0);
        let ts = (create_at_ms / 1000).max(1);
        let edit_at = p["edit_at"].as_u64().unwrap_or(0);
        let root_id = p["root_id"].as_str().unwrap_or("").to_string();
        let reply_preview = if !root_id.is_empty() {
            posts
                .get(&root_id)
                .and_then(|rp| rp["message"].as_str())
                .unwrap_or("")
                .chars()
                .take(100)
                .collect()
        } else {
            String::new()
        };

        let mut reactions_map: HashMap<String, (u32, bool)> = HashMap::new();
        if let Some(rx_arr) = p.pointer("/metadata/reactions").and_then(|r| r.as_array()) {
            for rx in rx_arr {
                if let Some(ename) = rx["emoji_name"].as_str() {
                    let by_me = rx["user_id"].as_str() == Some(sess.user_id.as_str());
                    let entry = reactions_map.entry(format!(":{ename}:")).or_insert((0, false));
                    entry.0 += 1;
                    if by_me {
                        entry.1 = true;
                    }
                }
            }
        }
        let reactions: Vec<ReactionItem> = reactions_map
            .into_iter()
            .map(|(emoji, (count, by_me))| ReactionItem { emoji, count, by_me })
            .collect();

        let mut att_name = String::new();
        let mut att_url = String::new();
        let mut local_img = String::new();
        if let Some(files) = p.pointer("/metadata/files").and_then(|f| f.as_array()) {
            if let Some(f) = files.first() {
                let fid = f["id"].as_str().unwrap_or("");
                att_name = f["name"].as_str().unwrap_or("file").to_string();
                let mime = f["mime_type"].as_str().unwrap_or("");
                if !fid.is_empty() {
                    att_url = format!("{}/api/v4/files/{fid}", sess.server_url);
                    let ext = f["extension"].as_str().unwrap_or("png");
                    let is_img = mime.starts_with("image/")
                        || matches!(
                            ext.to_ascii_lowercase().as_str(),
                            "png" | "jpg" | "jpeg" | "gif" | "webp"
                        );
                    if is_img {
                        let img_path = dir.join(format!("mm_file_{fid}.{ext}"));
                        if !img_path.exists() {
                            if let Ok(mut f_resp) = http_agent()
                                .get(&att_url)
                                .header("Authorization", &format!("Bearer {}", sess.token))
                                .call()
                            {
                                if f_resp.status().as_u16() < 400 {
                                    if let Ok(bytes) = f_resp.body_mut().read_to_vec() {
                                        let _ = fs::write(&img_path, &bytes);
                                    }
                                }
                            }
                        }
                        if img_path.exists() {
                            local_img = img_path.to_string_lossy().to_string();
                        }
                    }
                }
            }
        }

        if meta.oldest_post_id.is_empty() {
            meta.oldest_post_id = pid.to_string();
        }
        if ts >= meta.last_post_at {
            meta.last_post_at = ts;
            meta.last_preview = if text.is_empty() && !att_name.is_empty() {
                format!("[File] {att_name}")
            } else {
                text.clone()
            };
        }

        if let Some(existing) = msgs.iter_mut().find(|m| m.id == pid) {
            existing.text = text;
            existing.edited = edit_at > create_at_ms;
            existing.reactions = reactions;
            if !att_name.is_empty() && existing.attachment_name.is_empty() {
                existing.attachment_name = att_name;
                existing.attachment_url = att_url;
                added += 1;
            }
            if !local_img.is_empty() && existing.local_image_path != local_img {
                existing.attachment_path = local_img.clone();
                existing.local_image_path = local_img;
                added += 1;
            }
        } else {
            msgs.push(UnifiedMessage {
                id: pid.to_string(),
                thread_id: meta.thread_id.clone(),
                protocol: ProtocolKind::Mattermost,
                account_id: sess.account_id.clone(),
                peer_id: meta.channel_id.clone(),
                sender_name: uid.to_string(),
                text,
                outgoing: uid == sess.user_id,
                timestamp_secs: ts,
                read: uid == sess.user_id,
                edited: edit_at > create_at_ms,
                reply_to_id: root_id,
                reply_preview,
                attachment_name: att_name,
                attachment_path: local_img.clone(),
                attachment_url: att_url,
                local_image_path: local_img,
                reactions,
                encryption: EncryptionState::None,
                delivery_status: DeliveryStatus::Sent,
                error_detail: String::new(),
                raw_encrypted_json: String::new(),
                thread_root_id: String::new(),
                poll_json: String::new(),
            });
            added += 1;
        }
        let _ = sender_name;
    }
    added
}

fn sync_remote(sess: &MattermostSession) -> Result<(), String> {
    let agent = http_agent();
    let ch_url = format!("{}/api/v4/users/me/channels", sess.server_url);
    let resp = agent
        .get(&ch_url)
        .header("Authorization", &format!("Bearer {}", sess.token))
        .call()
        .map_err(|e| format!("Mattermost channels failed: {e}"))?;
    let channels_v = parse_mm_json(resp, "Mattermost channels")?;
    let Some(channels) = channels_v.as_array() else {
        return Ok(());
    };

    let mut metas: Vec<MattermostChannelMeta> = load_json_vec(&channels_meta_path());
    let mut msgs = mm_store().load();
    let mut user_cache: HashMap<String, String> = HashMap::new();
    let mut msgs_changed = false;

    for ch in channels.iter().take(40) {
        let cid = ch["id"].as_str().unwrap_or("").to_string();
        if cid.is_empty() {
            continue;
        }
        let tid = make_thread_id(ProtocolKind::Mattermost, &sess.account_id, &cid);
        let ch_type = ch["type"].as_str().unwrap_or("O").to_string();
        let raw_name = ch["display_name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or_else(|| ch["name"].as_str())
            .unwrap_or(&cid)
            .to_string();
        let display_name = if ch_type == "D" {
            let parts: Vec<&str> = ch["name"].as_str().unwrap_or("").split("__").collect();
            if parts.len() == 2 {
                let other = if parts[0] == sess.user_id { parts[1] } else { parts[0] };
                let name = fetch_user_name(sess, other, &mut user_cache);
                if let Some(mut prof) = profiles::get_cached_profile(ProtocolKind::Mattermost, other) {
                    prof.user_id = cid.clone();
                    profiles::upsert_cached_profile(prof);
                }
                name
            } else {
                raw_name
            }
        } else {
            raw_name
        };
        let last_post_at = ch["last_post_at"].as_u64().unwrap_or(0) / 1000;

        let meta = if let Some(m) = metas.iter_mut().find(|m| m.thread_id == tid) {
            m
        } else {
            metas.push(MattermostChannelMeta {
                thread_id: tid.clone(),
                account_id: sess.account_id.clone(),
                channel_id: cid.clone(),
                ..Default::default()
            });
            metas.last_mut().expect("pushed")
        };
        meta.team_id = ch["team_id"].as_str().unwrap_or("").to_string();
        meta.name = display_name;
        meta.header = ch["header"].as_str().unwrap_or("").to_string();
        meta.channel_type = ch_type;

        if last_post_at >= meta.last_post_at || meta.last_post_at == 0 {
            let posts_url = format!("{}/api/v4/channels/{cid}/posts?per_page=25", sess.server_url);
            if let Ok(p_resp) = agent
                .get(&posts_url)
                .header("Authorization", &format!("Bearer {}", sess.token))
                .call()
            {
                if let Ok(pv) = parse_mm_json(p_resp, "Fetch posts") {
                    let count = pv["order"].as_array().map_or(0, |a| a.len());
                    if meta.oldest_post_id.is_empty() {
                        if let Some(oldest) = pv["order"]
                            .as_array()
                            .and_then(|a| a.last())
                            .and_then(|v| v.as_str())
                        {
                            meta.oldest_post_id = oldest.to_string();
                        }
                        meta.has_older = count >= 25;
                    } else if count < 25 && msgs.iter().filter(|m| m.thread_id == tid).count() < 25 {
                        meta.has_older = false;
                    }
                    if ingest_posts_json(sess, meta, &pv, &mut msgs, &mut user_cache) > 0 {
                        msgs_changed = true;
                    }
                }
            }
        }
    }

    save_json_vec(&channels_meta_path(), &metas);
    if msgs_changed {
        msgs.sort_by_key(|m| m.timestamp_secs);
        mm_store().save(&msgs);
    }
    Ok(())
}

pub fn create_or_join_channel(account_id: &str, target: &str) -> Result<String, String> {
    let acc = find_account(account_id)
        .or_else(find_any_mm_account)
        .ok_or_else(|| "No Mattermost account configured".to_string())?;
    let sess = ensure_session(&acc)?;
    let agent = http_agent();
    let trimmed = target.trim();

    let metas: Vec<MattermostChannelMeta> = load_json_vec(&channels_meta_path());
    let create_direct = |other_id: &str| -> Result<String, String> {
        let dm_url = format!("{}/api/v4/channels/direct", sess.server_url);
        let dm_resp = agent
            .post(&dm_url)
            .header("Authorization", &format!("Bearer {}", sess.token))
            .send_json(&json!([sess.user_id, other_id]))
            .map_err(|e| format!("Create DM failed: {e}"))?;
        let dv = parse_mm_json(dm_resp, "Create DM")?;
        Ok(dv["id"].as_str().unwrap_or("").to_string())
    };
    let lookup_username = |uname: &str| -> Result<String, String> {
        let u_url = format!("{}/api/v4/users/username/{uname}", sess.server_url);
        let u_resp = agent
            .get(&u_url)
            .header("Authorization", &format!("Bearer {}", sess.token))
            .call()
            .map_err(|e| format!("User lookup failed: {e}"))?;
        let uv = parse_mm_json(u_resp, "User lookup")?;
        uv["id"]
            .as_str()
            .map(|s| s.to_string())
            .ok_or_else(|| "Mattermost user not found".to_string())
    };

    let channel_id = if metas.iter().any(|m| m.channel_id == trimmed) {
        trimmed.to_string()
    } else if trimmed.starts_with('@') {
        let other_id = lookup_username(trimmed.trim_start_matches('@'))?;
        create_direct(&other_id)?
    } else if let Ok(dm_cid) = create_direct(trimmed) {
        dm_cid
    } else if let Ok(other_id) = lookup_username(trimmed) {
        create_direct(&other_id)?
    } else {
        trimmed.to_string()
    };

    if channel_id.is_empty() {
        return Err("Failed to resolve Mattermost channel".into());
    }
    let _ = sync_remote(&sess);
    Ok(make_thread_id(
        ProtocolKind::Mattermost,
        &acc.id,
        &channel_id,
    ))
}

pub fn load_older_posts(thread_id: &str) -> Result<usize, String> {
    let Some((_, acc_id, channel_id)) = parse_thread_id(thread_id) else {
        return Err("Invalid Mattermost thread".into());
    };
    let acc = find_account(&acc_id).ok_or_else(|| "Mattermost account not found".to_string())?;
    let sess = ensure_session(&acc)?;
    let mut metas: Vec<MattermostChannelMeta> = load_json_vec(&channels_meta_path());
    let Some(meta) = metas.iter_mut().find(|m| m.thread_id == thread_id) else {
        return Ok(0);
    };
    if meta.oldest_post_id.is_empty() {
        return Ok(0);
    }
    let url = format!(
        "{}/api/v4/channels/{channel_id}/posts?before={}&per_page=30",
        sess.server_url, meta.oldest_post_id
    );
    let resp = http_agent()
        .get(&url)
        .header("Authorization", &format!("Bearer {}", sess.token))
        .call()
        .map_err(|e| format!("Pagination failed: {e}"))?;
    let pv = parse_mm_json(resp, "Load older posts")?;
    let order_arr = pv["order"].as_array();
    let count = order_arr.map_or(0, |a| a.len());
    if let Some(oldest) = order_arr.and_then(|a| a.last()).and_then(|v| v.as_str()) {
        meta.oldest_post_id = oldest.to_string();
    }
    meta.has_older = count >= 30;
    let mut msgs = mm_store().load();
    let mut user_cache = HashMap::new();
    let added = ingest_posts_json(&sess, meta, &pv, &mut msgs, &mut user_cache);
    if added > 0 {
        msgs.sort_by_key(|m| m.timestamp_secs);
        mm_store().save(&msgs);
    }
    save_json_vec(&channels_meta_path(), &metas);
    Ok(added)
}

pub fn send_typing(thread_id: &str) {
    let Some((_, acc_id, channel_id)) = parse_thread_id(thread_id) else {
        return;
    };
    if let Some(acc) = find_account(&acc_id) {
        if let Ok(sess) = ensure_session(&acc) {
            let url = format!("{}/api/v4/users/me/typing", sess.server_url);
            let _ = http_agent()
                .post(&url)
                .header("Authorization", &format!("Bearer {}", sess.token))
                .send_json(&json!({ "channel_id": channel_id }));
        }
    }
}

pub struct MattermostBackend;

impl ProtocolBackend for MattermostBackend {
    fn protocol(&self) -> ProtocolKind {
        ProtocolKind::Mattermost
    }

    fn sync_account(&self, account: &mut AccountConfig) {
        match ensure_session(account).and_then(|s| {
            sync_remote(&s)?;
            Ok(s)
        }) {
            Ok(sess) => {
                account.connected = true;
                account.status_note = format!("Synced @ {}", sess.server_url);
            }
            Err(err) => {
                account.connected = false;
                account.status_note = err;
            }
        }
    }

    fn list_threads(&self, accounts: &[AccountConfig]) -> Vec<UnifiedThread> {
        let mut threads = mm_store().list_threads(accounts);
        let metas: Vec<MattermostChannelMeta> = load_json_vec(&channels_meta_path());
        for t in &mut threads {
            if let Some(m) = metas.iter().find(|m| m.thread_id == t.id) {
                if !m.name.is_empty() {
                    t.display_name = m.name.clone();
                    t.initials = compute_initials(&m.name);
                }
                t.topic = m.header.clone();
                t.is_group = m.channel_type != "D";
                t.can_load_older = m.has_older && !m.oldest_post_id.is_empty();
            }
        }
        for m in metas {
            if !threads.iter().any(|t| t.id == m.thread_id) {
                let name = if m.name.is_empty() {
                    m.channel_id.clone()
                } else {
                    m.name.clone()
                };
                threads.push(UnifiedThread {
                    id: m.thread_id,
                    protocol: ProtocolKind::Mattermost,
                    account_id: m.account_id,
                    peer_id: m.channel_id,
                    initials: compute_initials(&name),
                    display_name: name,
                    last_message: m.last_preview,
                    last_timestamp_secs: m.last_post_at.max(1),
                    unread_count: m.unread_count,
                    encryption: EncryptionState::None,
                    is_group: m.channel_type != "D",
                    is_invite: false,
                    can_send: true,
                    topic: m.header,
                    typing_label: String::new(),
                    can_load_older: m.has_older && !m.oldest_post_id.is_empty(),
                });
            }
        }
        threads
    }

    fn messages_for_thread(&self, thread_id: &str) -> Vec<UnifiedMessage> {
        mm_store().messages_for_thread(thread_id)
    }

    fn mark_thread_read(&self, thread_id: &str) {
        mm_store().mark_thread_read(thread_id);
        let Some((_, acc_id, channel_id)) = parse_thread_id(thread_id) else {
            return;
        };
        if let Some(acc) = find_account(&acc_id) {
            if let Ok(sess) = ensure_session(&acc) {
                let url = format!("{}/api/v4/channels/members/me/view", sess.server_url);
                let _ = http_agent()
                    .post(&url)
                    .header("Authorization", &format!("Bearer {}", sess.token))
                    .send_json(&json!({ "channel_id": channel_id }));
            }
        }
    }

    fn send_message(
        &self,
        account: &AccountConfig,
        peer_id: &str,
        text: &str,
        reply_to_id: Option<&str>,
        reply_preview: Option<&str>,
        attachment_path: Option<&str>,
    ) -> Result<UnifiedMessage, String> {
        let sess = match ensure_session(account) {
            Ok(s) => s,
            Err(err) => {
                return mm_store().send_message(
                    account,
                    peer_id,
                    text,
                    reply_to_id,
                    reply_preview,
                    attachment_path,
                    &err,
                );
            }
        };

        let mut file_ids: Vec<String> = Vec::new();
        if let Some(path) = attachment_path.filter(|p| !p.trim().is_empty()) {
            let bytes = fs::read(path).map_err(|e| format!("Read file failed: {e}"))?;
            let fname = std::path::Path::new(path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("attachment");
            let boundary = format!("----PenumbraMM{}", Uuid::new_v4().simple());
            let mut body_bytes = Vec::new();
            body_bytes.extend_from_slice(
                format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"channel_id\"\r\n\r\n{peer_id}\r\n"
                )
                .as_bytes(),
            );
            body_bytes.extend_from_slice(
                format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"files\"; filename=\"{fname}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
                )
                .as_bytes(),
            );
            body_bytes.extend_from_slice(&bytes);
            body_bytes.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

            let up_url = format!("{}/api/v4/files", sess.server_url);
            let up_resp = http_agent()
                .post(&up_url)
                .header("Authorization", &format!("Bearer {}", sess.token))
                .header("Content-Type", &format!("multipart/form-data; boundary={boundary}"))
                .send(&body_bytes)
                .map_err(|e| format!("File upload failed: {e}"))?;
            let uv = parse_mm_json(up_resp, "File upload")?;
            if let Some(fid) = uv.pointer("/file_infos/0/id").and_then(|i| i.as_str()) {
                file_ids.push(fid.to_string());
            }
        }

        let post_url = format!("{}/api/v4/posts", sess.server_url);
        let mut payload = json!({
            "channel_id": peer_id,
            "message": text,
        });
        if let Some(rid) = reply_to_id.filter(|s| !s.is_empty()) {
            payload["root_id"] = json!(rid);
        }
        if !file_ids.is_empty() {
            payload["file_ids"] = json!(file_ids);
        }
        let resp = http_agent()
            .post(&post_url)
            .header("Authorization", &format!("Bearer {}", sess.token))
            .send_json(&payload)
            .map_err(|e| format!("Mattermost post failed: {e}"))?;
        let pv = parse_mm_json(resp, "Mattermost post")?;
        let post_id = pv["id"]
            .as_str()
            .unwrap_or(&Uuid::new_v4().to_string())
            .to_string();

        let msg = UnifiedMessage {
            id: post_id,
            thread_id: make_thread_id(ProtocolKind::Mattermost, &sess.account_id, peer_id),
            protocol: ProtocolKind::Mattermost,
            account_id: sess.account_id,
            peer_id: peer_id.to_string(),
            sender_name: sess.user_id,
            text: text.to_string(),
            outgoing: true,
            timestamp_secs: now_epoch_secs(),
            read: true,
            edited: false,
            reply_to_id: reply_to_id.unwrap_or("").to_string(),
            reply_preview: reply_preview.unwrap_or("").to_string(),
            attachment_name: attachment_path.unwrap_or("").to_string(),
            attachment_path: attachment_path.unwrap_or("").to_string(),
            attachment_url: String::new(),
            local_image_path: attachment_path.unwrap_or("").to_string(),
            reactions: Vec::new(),
            encryption: EncryptionState::None,
            delivery_status: DeliveryStatus::Sent,
            error_detail: String::new(),
            raw_encrypted_json: String::new(),
            thread_root_id: String::new(),
            poll_json: String::new(),
        };
        let mut all = mm_store().load();
        all.push(msg.clone());
        mm_store().save(&all);
        Ok(msg)
    }

    fn edit_message(&self, thread_id: &str, msg_id: &str, new_text: &str) -> Result<(), String> {
        mm_store().edit_message(thread_id, msg_id, new_text)?;
        if let Some((_, acc_id, _)) = parse_thread_id(thread_id) {
            if let Some(acc) = find_account(&acc_id) {
                let sess = ensure_session(&acc)?;
                let url = format!("{}/api/v4/posts/{msg_id}/patch", sess.server_url);
                http_agent()
                    .put(&url)
                    .header("Authorization", &format!("Bearer {}", sess.token))
                    .send_json(&json!({ "message": new_text.trim() }))
                    .map_err(|e| format!("Mattermost edit failed: {e}"))?;
            }
        }
        Ok(())
    }

    fn toggle_reaction(&self, thread_id: &str, msg_id: &str, emoji: &str) {
        mm_store().toggle_reaction(thread_id, msg_id, emoji);
        if let Some((_, acc_id, _)) = parse_thread_id(thread_id) {
            if let Some(acc) = find_account(&acc_id) {
                if let Ok(sess) = ensure_session(&acc) {
                    let ename = emoji.trim_matches(':');
                    let url = format!("{}/api/v4/reactions", sess.server_url);
                    let _ = http_agent()
                        .post(&url)
                        .header("Authorization", &format!("Bearer {}", sess.token))
                        .send_json(&json!({
                            "user_id": sess.user_id,
                            "post_id": msg_id,
                            "emoji_name": ename,
                        }));
                }
            }
        }
    }

    fn delete_message(&self, thread_id: &str, msg_id: &str) {
        mm_store().delete_message(thread_id, msg_id);
        if let Some((_, acc_id, _)) = parse_thread_id(thread_id) {
            if let Some(acc) = find_account(&acc_id) {
                if let Ok(sess) = ensure_session(&acc) {
                    let url = format!("{}/api/v4/posts/{msg_id}", sess.server_url);
                    let _ = http_agent()
                        .delete(&url)
                        .header("Authorization", &format!("Bearer {}", sess.token))
                        .call();
                }
            }
        }
    }

    fn delete_thread(&self, thread_id: &str) {
        mm_store().delete_thread(thread_id);
        if let Some((_, acc_id, channel_id)) = parse_thread_id(thread_id) {
            if let Some(acc) = find_account(&acc_id) {
                if let Ok(sess) = ensure_session(&acc) {
                    let url = format!(
                        "{}/api/v4/channels/{channel_id}/members/me",
                        sess.server_url
                    );
                    let _ = http_agent()
                        .delete(&url)
                        .header("Authorization", &format!("Bearer {}", sess.token))
                        .call();
                }
            }
        }
        let mut metas: Vec<MattermostChannelMeta> = load_json_vec(&channels_meta_path());
        metas.retain(|m| m.thread_id != thread_id);
        save_json_vec(&channels_meta_path(), &metas);
    }
}
