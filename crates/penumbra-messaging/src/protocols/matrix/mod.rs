//! Live Matrix Client-Server API backend (`ureq` + `rustls`),
//! supporting MSC4186 Simplified Sliding Sync, `/v3/sync` fallback, rooms/DMs/invites,
//! pagination, typing indicators, media upload/download, replies, edits, reactions, and redaction.

pub mod backup;
pub mod calls;
pub mod crypto;
pub mod profile;
pub mod verification;

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

use aes::cipher::{BlockCipherEncrypt, KeyInit};
use aes::Aes256;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::platform::now_epoch_secs;
use crate::protocols::store::LocalTimelineStore;
use crate::protocols::{
    accounts_file_path, compute_initials, load_json_vec, make_thread_id, merge_discovered_devices,
    messaging_dir, parse_thread_id, save_json_vec, thread_encryption_state, AccountConfig,
    DeliveryStatus, DeviceIdentity, EncryptionState, ProtocolBackend, ProtocolKind, PublicRoomRow,
    ReactionItem, RoomMemberRow, UnifiedMessage, UnifiedThread,
};
use crypto as matrix_crypto;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct MatrixSession {
    account_id: String,
    homeserver: String,
    user_id: String,
    device_id: String,
    access_token: String,
    next_batch: String,
    #[serde(default)]
    to_device_since: String,
    #[serde(default)]
    state_ver: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MatrixRoomMeta {
    thread_id: String,
    account_id: String,
    room_id: String,
    name: String,
    topic: String,
    is_invite: bool,
    encrypted: bool,
    #[serde(default = "default_true_meta")]
    can_send: bool,
    prev_batch: String,
    typing_users: Vec<String>,
    #[serde(default)]
    read_receipts: HashMap<String, String>,
    #[serde(default)]
    is_direct: bool,
    last_ts: u64,
    last_preview: String,
    unread_count: usize,
    #[serde(default)]
    alias: String,
    #[serde(default)]
    self_id: String,
    #[serde(default)]
    heroes: Vec<String>,
    #[serde(default)]
    members: HashMap<String, String>,
    #[serde(default)]
    pinned: Vec<String>,
    #[serde(default)]
    is_space: bool,
    #[serde(default)]
    space_children: Vec<String>,
    #[serde(default)]
    tombstoned: bool,
}

impl Default for MatrixRoomMeta {
    fn default() -> Self {
        Self {
            thread_id: String::new(),
            account_id: String::new(),
            room_id: String::new(),
            name: String::new(),
            topic: String::new(),
            is_invite: false,
            encrypted: false,
            can_send: true,
            prev_batch: String::new(),
            typing_users: Vec::new(),
            read_receipts: HashMap::new(),
            is_direct: false,
            last_ts: 0,
            last_preview: String::new(),
            unread_count: 0,
            alias: String::new(),
            self_id: String::new(),
            heroes: Vec::new(),
            members: HashMap::new(),
            pinned: Vec::new(),
            is_space: false,
            space_children: Vec::new(),
            tombstoned: false,
        }
    }
}

// ureq caps bodies at 10 MB; an initial /sync on a large account exceeds it.
const SYNC_BODY_LIMIT: u64 = 256 * 1024 * 1024;

fn localpart(user_id: &str) -> &str {
    user_id.trim_start_matches('@').split(':').next().unwrap_or(user_id)
}

/// Matrix spec room naming: name, canonical alias, then member names.
fn room_display_name(m: &MatrixRoomMeta) -> Option<String> {
    if !m.name.is_empty() {
        return Some(m.name.clone());
    }
    if !m.alias.is_empty() {
        return Some(m.alias.clone());
    }
    let label = |uid: &str| -> String {
        match m.members.get(uid) {
            Some(n) if !n.is_empty() => n.clone(),
            _ => localpart(uid).to_string(),
        }
    };
    let mut others: Vec<String> = if m.heroes.is_empty() {
        let mut ids: Vec<&String> = m.members.keys().filter(|u| **u != m.self_id).collect();
        ids.sort();
        ids.into_iter().map(|u| label(u)).collect()
    } else {
        m.heroes.iter().map(|u| label(u)).collect()
    };
    if others.is_empty() {
        return if m.members.is_empty() { None } else { Some("Empty room".to_string()) };
    }
    let total_others = m.members.keys().filter(|u| **u != m.self_id).count().max(others.len());
    others.truncate(3);
    Some(match (others.len(), total_others) {
        (1, _) => others[0].clone(),
        (2, _) => format!("{} and {}", others[0], others[1]),
        (_, t) if t > 3 => format!("{}, and {} others", others.join(", "), t - 3),
        _ => format!("{}, and {}", others[..others.len() - 1].join(", "), others[others.len() - 1]),
    })
}

fn is_poll_start_type(t: &str) -> bool {
    t == "m.poll.start" || t == "org.matrix.msc3381.poll.start"
}

fn is_poll_response_type(t: &str) -> bool {
    t == "m.poll.response" || t == "org.matrix.msc3381.poll.response"
}

fn is_poll_end_type(t: &str) -> bool {
    t == "m.poll.end" || t == "org.matrix.msc3381.poll.end"
}

fn poll_text(v: &Value) -> Option<String> {
    ["m.text", "org.matrix.msc1767.text", "body"]
        .iter()
        .find_map(|k| v.get(*k).and_then(|s| s.as_str()))
        .map(String::from)
}

/// Builds the stored poll state (MSC3381 stable and unstable shapes) from a poll start event.
fn parse_poll_start(content: &Value, creator: &str, me: &str) -> String {
    let Some(poll) = content
        .get("m.poll")
        .or_else(|| content.get("org.matrix.msc3381.poll.start"))
    else {
        return String::new();
    };
    let question = poll.get("question").and_then(poll_text).unwrap_or_default();
    let answers: Vec<Value> = poll
        .get("answers")
        .and_then(|a| a.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|a| {
                    let id = a.get("m.id").or_else(|| a.get("id"))?.as_str()?;
                    Some(json!({ "id": id, "t": poll_text(a).unwrap_or_default() }))
                })
                .collect()
        })
        .unwrap_or_default();
    if question.is_empty() || answers.is_empty() {
        return String::new();
    }
    let max = poll.get("max_selections").and_then(|m| m.as_u64()).unwrap_or(1).max(1);
    json!({
        "q": question, "answers": answers, "votes": {}, "ended": false,
        "creator": creator, "me": me, "max": max
    })
    .to_string()
}

fn poll_apply_response(msg: &mut UnifiedMessage, sender: &str, ts: u64, answers: &[String]) -> bool {
    let Ok(mut p) = serde_json::from_str::<Value>(&msg.poll_json) else {
        return false;
    };
    if p["ended"].as_bool() == Some(true) {
        return false;
    }
    if let Some(prev) = p.pointer(&format!("/votes/{}/ts", sender.replace('~', "~0").replace('/', "~1"))).and_then(|t| t.as_u64()) {
        if prev > ts {
            return false;
        }
    }
    let valid: Vec<&str> = p["answers"]
        .as_array()
        .map(|a| a.iter().filter_map(|x| x["id"].as_str()).collect())
        .unwrap_or_default();
    let max = p["max"].as_u64().unwrap_or(1) as usize;
    let kept: Vec<&String> = answers.iter().filter(|a| valid.contains(&a.as_str())).take(max).collect();
    p["votes"][sender] = json!({ "ts": ts, "a": kept });
    msg.poll_json = p.to_string();
    true
}

fn poll_apply_end(msg: &mut UnifiedMessage, sender: &str) -> bool {
    let Ok(mut p) = serde_json::from_str::<Value>(&msg.poll_json) else {
        return false;
    };
    if p["creator"].as_str() != Some(sender) || p["ended"].as_bool() == Some(true) {
        return false;
    }
    p["ended"] = json!(true);
    msg.poll_json = p.to_string();
    true
}

/// Option rows for the UI: (id, label, votes, fraction, chosen by me, ended).
pub fn poll_options(poll_json: &str) -> Vec<(String, String, i32, f32, bool, bool)> {
    let Ok(p) = serde_json::from_str::<Value>(poll_json) else {
        return Vec::new();
    };
    let me = p["me"].as_str().unwrap_or("");
    let ended = p["ended"].as_bool().unwrap_or(false);
    let votes = p["votes"].as_object();
    let voters = votes.map(|v| v.len()).unwrap_or(0).max(1) as f32;
    p["answers"]
        .as_array()
        .map(|answers| {
            answers
                .iter()
                .map(|a| {
                    let id = a["id"].as_str().unwrap_or("").to_string();
                    let chose = |v: &Value| {
                        v["a"].as_array().is_some_and(|l| l.iter().any(|x| x.as_str() == Some(&id)))
                    };
                    let count = votes.map(|vs| vs.values().filter(|v| chose(v)).count()).unwrap_or(0);
                    let mine = votes.and_then(|vs| vs.get(me)).is_some_and(chose);
                    (id.clone(), a["t"].as_str().unwrap_or("").to_string(), count as i32, count as f32 / voters, mine, ended)
                })
                .collect()
        })
        .unwrap_or_default()
}

fn default_true_meta() -> bool {
    true
}

fn matrix_store() -> LocalTimelineStore {
    LocalTimelineStore::new(
        ProtocolKind::Matrix,
        messaging_dir().join("matrix_messages.json"),
    )
}

fn sessions_path() -> PathBuf {
    messaging_dir().join("matrix_sessions.json")
}

fn rooms_meta_path() -> PathBuf {
    messaging_dir().join("matrix_rooms.json")
}

pub(crate) fn encode_path_component(s: &str) -> String {
    s.replace('%', "%25")
        .replace('!', "%21")
        .replace('#', "%23")
        .replace(':', "%3A")
        .replace('@', "%40")
        .replace('/', "%2F")
        .replace(' ', "%20")
}

static SHARED_HTTP_AGENT: OnceLock<ureq::Agent> = OnceLock::new();

pub(crate) fn http_agent() -> ureq::Agent {
    SHARED_HTTP_AGENT
        .get_or_init(|| {
            ureq::Agent::config_builder()
                .http_status_as_error(false)
                .timeout_connect(Some(Duration::from_secs(15)))
                .timeout_recv_response(Some(Duration::from_secs(90)))
                .timeout_recv_body(Some(Duration::from_secs(120)))
                .build()
                .into()
        })
        .clone()
}

pub(crate) fn parse_matrix_response(mut resp: ureq::http::Response<ureq::Body>, action: &str) -> Result<Value, String> {
    let status = resp.status().as_u16();
    let v: Value = resp
        .body_mut()
        .read_json()
        .unwrap_or_else(|_| json!({}));
    if status >= 400 {
        let errcode = v["errcode"].as_str().unwrap_or("HTTP_ERROR");
        let msg = v["error"].as_str().unwrap_or("Request failed");
        return Err(format!("{action} ({status} {errcode}): {msg}"));
    }
    Ok(v)
}

fn resolve_homeserver(account: &AccountConfig) -> Result<String, String> {
    let explicit = account.server.trim().trim_end_matches('/');
    if !explicit.is_empty() {
        return Ok(if explicit.starts_with("http") {
            explicit.to_string()
        } else {
            format!("https://{explicit}")
        });
    }
    let domain = account
        .address
        .split_once(':')
        .map(|(_, d)| d.trim())
        .filter(|d| !d.is_empty())
        .ok_or_else(|| "Invalid Matrix ID (expected @user:homeserver)".to_string())?;
    let well_known = format!("https://{domain}/.well-known/matrix/client");
    let agent = http_agent();
    if let Ok(mut resp) = agent.get(&well_known).call() {
        if let Ok(v) = resp.body_mut().read_json::<Value>() {
            if let Some(base) = v
                .pointer("/m.homeserver/base_url")
                .and_then(|s| s.as_str())
            {
                return Ok(base.trim_end_matches('/').to_string());
            }
        }
    }
    Ok(format!("https://{domain}"))
}

pub(crate) fn ensure_session(account: &AccountConfig) -> Result<MatrixSession, String> {
    let mut sessions: Vec<MatrixSession> = load_json_vec(&sessions_path());
    if let Some(s) = sessions.iter().find(|s| s.account_id == account.id) {
        if !s.access_token.is_empty() {
            return Ok(s.clone());
        }
    }
    if account.password.is_empty() {
        return Err("Matrix password required in Accounts to sign in".to_string());
    }
    let hs = resolve_homeserver(account)?;
    let url = format!("{hs}/_matrix/client/v3/login");
    let body = json!({
        "type": "m.login.password",
        "identifier": {
            "type": "m.id.user",
            "user": account.address,
        },
        "password": account.password,
        "initial_device_display_name": "Penumbra Messaging"
    });
    let agent = http_agent();
    let mut resp = agent
        .post(&url)
        .send_json(&body)
        .map_err(|e| format!("Matrix login failed: {e}"))?;
    let v: Value = resp
        .body_mut()
        .read_json()
        .map_err(|e| format!("Matrix login parse error: {e}"))?;
    let token = v["access_token"]
        .as_str()
        .ok_or_else(|| "Matrix login did not return access_token".to_string())?
        .to_string();
    let user_id = v["user_id"].as_str().unwrap_or(&account.address).to_string();
    let device_id = v["device_id"].as_str().unwrap_or("PENUMBRA").to_string();

    let sess = MatrixSession {
        account_id: account.id.clone(),
        homeserver: hs,
        user_id,
        device_id,
        access_token: token,
        next_batch: String::new(),
        to_device_since: String::new(),
        state_ver: STATE_VER,
    };
    sessions.retain(|s| s.account_id != account.id);
    sessions.push(sess.clone());
    save_json_vec(&sessions_path(), &sessions);
    matrix_crypto::ensure_keys_uploaded(
        &agent,
        &sess.homeserver,
        &sess.account_id,
        &sess.user_id,
        &sess.device_id,
        &sess.access_token,
    );
    matrix_crypto::sync_own_devices(
        &agent,
        &sess.homeserver,
        &sess.account_id,
        &sess.user_id,
        &sess.device_id,
        &sess.access_token,
    );
    Ok(sess)
}

pub fn logout_account(account_id: &str) {
    let mut sessions: Vec<MatrixSession> = load_json_vec(&sessions_path());
    if let Some(sess) = sessions.iter().find(|s| s.account_id == account_id) {
        let url = format!("{}/_matrix/client/v3/logout", sess.homeserver);
        let _ = http_agent()
            .post(&url)
            .header("Authorization", &format!("Bearer {}", sess.access_token))
            .send_json(&json!({}));
    }
    sessions.retain(|s| s.account_id != account_id);
    save_json_vec(&sessions_path(), &sessions);
}

pub(crate) fn find_account(account_id: &str) -> Option<AccountConfig> {
    load_json_vec::<AccountConfig>(&accounts_file_path())
        .into_iter()
        .find(|a| a.id == account_id && a.protocol == ProtocolKind::Matrix)
}

fn find_any_matrix_account() -> Option<AccountConfig> {
    load_json_vec::<AccountConfig>(&accounts_file_path())
        .into_iter()
        .find(|a| a.protocol == ProtocolKind::Matrix)
}

fn event_to_unified(
    sess: &MatrixSession,
    room_id: &str,
    ev: &Value,
    unread_hint: u64,
) -> Option<UnifiedMessage> {
    let ev_id = ev["event_id"].as_str().unwrap_or("");
    let ev_type = ev["type"].as_str().unwrap_or("");
    if ev_id.is_empty()
        || (ev_type != "m.room.message" && ev_type != "m.room.encrypted" && !is_poll_start_type(ev_type))
    {
        return None;
    }
    let thread_id = make_thread_id(ProtocolKind::Matrix, &sess.account_id, room_id);
    let sender = ev["sender"].as_str().unwrap_or("").to_string();
    let outgoing = sender == sess.user_id;
    let ts_secs = ev["origin_server_ts"]
        .as_u64()
        .map(|ms| ms / 1000)
        .unwrap_or_else(now_epoch_secs);

    let (effective_type, effective_content, enc, raw_encrypted_json) = if ev_type == "m.room.encrypted" {
        if let Some(dec) = matrix_crypto::decrypt_room_event(&sess.account_id, room_id, &ev["content"]) {
            (
                dec["type"].as_str().unwrap_or("m.room.message").to_string(),
                dec["content"].clone(),
                thread_encryption_state(ProtocolKind::Matrix, &thread_id),
                String::new(),
            )
        } else {
            if let (Some(sk), Some(sid)) = (
                ev.pointer("/content/sender_key").and_then(|s| s.as_str()),
                ev.pointer("/content/session_id").and_then(|s| s.as_str()),
            ) {
                matrix_crypto::request_room_key(
                    &http_agent(),
                    &sess.homeserver,
                    &sess.user_id,
                    &sess.device_id,
                    &sess.access_token,
                    room_id,
                    sk,
                    sid,
                );
            }
            (
                "m.room.message".to_string(),
                json!({ "body": "[Encrypted Megolm event — waiting for room key]" }),
                EncryptionState::EncryptedUnverified,
                serde_json::to_string(&ev["content"]).unwrap_or_default(),
            )
        }
    } else {
        (
            ev_type.to_string(),
            ev["content"].clone(),
            EncryptionState::None,
            String::new(),
        )
    };

    let poll_json = if is_poll_start_type(&effective_type) {
        parse_poll_start(&effective_content, &sender, &sess.user_id)
    } else {
        String::new()
    };
    let text = if let Ok(p) = serde_json::from_str::<Value>(&poll_json) {
        p["q"].as_str().unwrap_or("").to_string()
    } else {
        effective_content["body"].as_str().unwrap_or("").to_string()
    };
    let thread_root_id = if effective_content.pointer("/m.relates_to/rel_type").and_then(|s| s.as_str())
        == Some("m.thread")
    {
        effective_content
            .pointer("/m.relates_to/event_id")
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .to_string()
    } else {
        String::new()
    };

    let msgtype = effective_content["msgtype"].as_str().unwrap_or("");
    let is_media = matches!(msgtype, "m.file" | "m.image" | "m.audio" | "m.video");
    let att_name = if is_media {
        effective_content["filename"]
            .as_str()
            .or_else(|| effective_content["body"].as_str())
            .unwrap_or("attachment")
            .to_string()
    } else {
        String::new()
    };
    let att_url = if is_media {
        effective_content["url"]
            .as_str()
            .or_else(|| effective_content.pointer("/file/url").and_then(|s| s.as_str()))
            .unwrap_or("")
            .to_string()
    } else {
        String::new()
    };

    let local_img = if msgtype == "m.image" && !att_url.is_empty() {
        let enc_file = effective_content.get("file").filter(|f| f.is_object());
        cache_media_image(
            &sess.homeserver,
            &sess.access_token,
            &att_url,
            enc_file,
            ev_id,
        )
    } else {
        String::new()
    };

    Some(UnifiedMessage {
        id: ev_id.to_string(),
        thread_id,
        protocol: ProtocolKind::Matrix,
        account_id: sess.account_id.clone(),
        peer_id: room_id.to_string(),
        sender_name: sender,
        text,
        outgoing,
        timestamp_secs: ts_secs,
        read: outgoing || unread_hint == 0,
        edited: false,
        reply_to_id: effective_content
            .pointer("/m.relates_to/m.in_reply_to/event_id")
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .to_string(),
        reply_preview: String::new(),
        attachment_name: att_name,
        attachment_path: String::new(),
        attachment_url: att_url,
        local_image_path: local_img,
        reactions: Vec::new(),
        encryption: enc,
        delivery_status: DeliveryStatus::Sent,
        error_detail: String::new(),
        raw_encrypted_json,
        thread_root_id,
        poll_json,
    })
}

fn split_matrix_reply_fallback(raw: &str) -> (String, String) {
    let mut quote_lines: Vec<String> = Vec::new();
    let mut rest_start = 0usize;
    let mut saw_quote = false;
    let mut offset = 0usize;
    for line in raw.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.starts_with("> ") || trimmed == ">" {
            saw_quote = true;
            let q = trimmed.strip_prefix("> ").unwrap_or("").trim();
            if !q.is_empty() {
                quote_lines.push(q.to_string());
            }
            offset += line.len();
            rest_start = offset;
        } else if saw_quote && trimmed.is_empty() {
            offset += line.len();
            rest_start = offset;
            break;
        } else {
            break;
        }
    }
    if !saw_quote {
        return (String::new(), raw.to_string());
    }
    let clean_body = raw[rest_start..].trim_start().to_string();
    let quote = quote_lines.join(" ");
    (quote, if clean_body.is_empty() { raw.to_string() } else { clean_body })
}

fn resolve_reply_quote(msgs: &[UnifiedMessage], reply_to_id: &str, raw_text: &str) -> (String, String) {
    if reply_to_id.is_empty() {
        return (String::new(), raw_text.to_string());
    }
    let (fallback_quote, clean_body) = split_matrix_reply_fallback(raw_text);
    if let Some(parent) = msgs.iter().find(|m| m.id == reply_to_id) {
        let sender = parent
            .sender_name
            .trim_start_matches('@')
            .split(':')
            .next()
            .unwrap_or(&parent.sender_name);
        let (_, clean_parent) = split_matrix_reply_fallback(&parent.text);
        let snippet: String = clean_parent.chars().take(72).collect();
        let preview = if sender.is_empty() {
            snippet
        } else {
            format!("{sender}: {snippet}")
        };
        return (preview, clean_body);
    }
    let preview = if !fallback_quote.is_empty() {
        fallback_quote.chars().take(80).collect()
    } else {
        "Reply".to_string()
    };
    (preview, clean_body)
}

fn ingest_events(
    sess: &MatrixSession,
    room_id: &str,
    events: &[Value],
    unread_hint: u64,
    msgs: &mut Vec<UnifiedMessage>,
    pending_key_queries: &mut HashMap<String, String>,
    changed: &mut bool,
    prepend: bool,
) -> usize {
    let thread_id = make_thread_id(ProtocolKind::Matrix, &sess.account_id, room_id);
    let mut added = 0;
    let mut seen: std::collections::HashSet<String> = msgs.iter().map(|m| m.id.clone()).collect();
    for ev in events {
        // Reactions and edits in encrypted rooms arrive wrapped; unwrap them so they apply to their target.
        let unwrapped;
        let ev = if ev["type"].as_str() == Some("m.room.encrypted") {
            match matrix_crypto::decrypt_room_event(&sess.account_id, room_id, &ev["content"]) {
                Some(dec)
                    if dec["type"].as_str() == Some("m.reaction")
                        || dec["type"].as_str().is_some_and(|t| is_poll_response_type(t) || is_poll_end_type(t))
                        || dec.pointer("/content/m.relates_to/rel_type").and_then(|s| s.as_str())
                            == Some("m.replace") =>
                {
                    let mut e = ev.clone();
                    e["type"] = dec["type"].clone();
                    e["content"] = dec["content"].clone();
                    unwrapped = e;
                    &unwrapped
                }
                _ => ev,
            }
        } else {
            ev
        };
        let ev_type = ev["type"].as_str().unwrap_or("");
        let ev_id = ev["event_id"].as_str().unwrap_or("");
        if ev_id.is_empty() {
            continue;
        }
        let sender = ev["sender"].as_str().unwrap_or("").to_string();
        let outgoing = sender == sess.user_id;

        if ev_type == "m.reaction" {
            if let Some(rel) = ev.pointer("/content/m.relates_to") {
                if let (Some(target_id), Some(key)) =
                    (rel["event_id"].as_str(), rel["key"].as_str())
                {
                    if let Some(target) = msgs.iter_mut().find(|m| m.id == target_id) {
                        if let Some(r) = target.reactions.iter_mut().find(|r| r.emoji == key) {
                            r.count += 1;
                            if outgoing {
                                r.by_me = true;
                            }
                        } else {
                            target.reactions.push(ReactionItem {
                                emoji: key.to_string(),
                                count: 1,
                                by_me: outgoing,
                            });
                        }
                        *changed = true;
                    }
                }
            }
            continue;
        }

        if is_poll_response_type(ev_type) || is_poll_end_type(ev_type) {
            let Some(target_id) = ev.pointer("/content/m.relates_to/event_id").and_then(|s| s.as_str()) else {
                continue;
            };
            let ts = ev["origin_server_ts"].as_u64().map(|ms| ms / 1000).unwrap_or_else(now_epoch_secs);
            if let Some(target) = msgs.iter_mut().find(|m| m.id == target_id && !m.poll_json.is_empty()) {
                let applied = if is_poll_end_type(ev_type) {
                    poll_apply_end(target, &sender)
                } else {
                    let answers: Vec<String> = ev
                        .pointer("/content/m.selections")
                        .or_else(|| ev.pointer("/content/org.matrix.msc3381.poll.response/answers"))
                        .and_then(|a| a.as_array())
                        .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                        .unwrap_or_default();
                    poll_apply_response(target, &sender, ts, &answers)
                };
                if applied {
                    *changed = true;
                }
            }
            continue;
        }

        if let Some(rel) = ev.pointer("/content/m.relates_to") {
            if rel["rel_type"].as_str() == Some("m.replace") {
                if let Some(target_id) = rel["event_id"].as_str() {
                    if let Some(new_body) =
                        ev.pointer("/content/m.new_content/body").and_then(|b| b.as_str())
                    {
                        if let Some(target) = msgs.iter_mut().find(|m| m.id == target_id) {
                            target.text = new_body.to_string();
                            target.edited = true;
                            *changed = true;
                        }
                        continue;
                    }
                }
            }
        }

        if !seen.insert(ev_id.to_string()) {
            continue;
        }

        if let Some(mut um) = event_to_unified(sess, room_id, ev, unread_hint) {
            if !um.reply_to_id.is_empty() {
                let (preview, clean_body) =
                    resolve_reply_quote(msgs, &um.reply_to_id, &um.text);
                um.reply_preview = preview;
                um.text = clean_body;
            }
            if prepend {
                msgs.insert(0, um);
            } else {
                msgs.push(um);
            }
            added += 1;
            *changed = true;
            if !sender.is_empty() && !outgoing {
                pending_key_queries
                    .entry(sender)
                    .or_insert_with(|| thread_id.clone());
            }
        }
    }
    added
}

fn apply_state_events(meta: &mut MatrixRoomMeta, state_events: &[Value], my_user_id: &str) {
    let mut joined_or_invited = 0usize;
    for ev in state_events {
        if ev["type"].as_str() == Some("m.room.member") {
            let mship = ev.pointer("/content/membership").and_then(|s| s.as_str()).unwrap_or("");
            if mship == "join" || mship == "invite" {
                joined_or_invited += 1;
            }
        }
        match ev["type"].as_str().unwrap_or("") {
            "m.room.name" => {
                meta.name = ev
                    .pointer("/content/name")
                    .and_then(|s| s.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
            }
            "m.room.canonical_alias" => {
                meta.alias = ev
                    .pointer("/content/alias")
                    .and_then(|s| s.as_str())
                    .unwrap_or("")
                    .to_string();
            }
            "m.room.topic" => {
                if let Some(t) = ev.pointer("/content/topic").and_then(|s| s.as_str()) {
                    meta.topic = t.trim().to_string();
                }
            }
            "m.room.encryption" => {
                meta.encrypted = true;
            }
            "m.room.tombstone" => {
                meta.tombstoned = ev.pointer("/content/replacement_room").is_some();
            }
            "m.room.create" => {
                meta.is_space = ev.pointer("/content/type").and_then(|t| t.as_str()) == Some("m.space");
            }
            "m.space.child" => {
                let child = ev["state_key"].as_str().unwrap_or("");
                let has_via = ev
                    .pointer("/content/via")
                    .and_then(|v| v.as_array())
                    .is_some_and(|a| !a.is_empty());
                if !child.is_empty() {
                    meta.space_children.retain(|c| c != child);
                    if has_via {
                        meta.space_children.push(child.to_string());
                    }
                }
            }
            "m.room.pinned_events" => {
                meta.pinned = ev
                    .pointer("/content/pinned")
                    .and_then(|p| p.as_array())
                    .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                    .unwrap_or_default();
            }
            "m.room.avatar" => {
                if let Some(avatar) = ev.pointer("/content/url").and_then(|v| v.as_str()) {
                    if !avatar.is_empty() && !meta.room_id.is_empty() {
                        crate::protocols::profiles::upsert_cached_profile(
                            crate::protocols::profiles::CachedUserProfile {
                                protocol: ProtocolKind::Matrix,
                                account_id: meta.account_id.clone(),
                                user_id: meta.room_id.clone(),
                                display_name: meta.name.clone(),
                                avatar_url: avatar.to_string(),
                                local_avatar_path: String::new(),
                                status_text: String::new(),
                                is_blocked: false,
                            },
                        );
                    }
                }
            }
            "m.room.member" => {
                let uid = ev["state_key"].as_str().unwrap_or("");
                if !uid.is_empty() {
                    let dname = ev
                        .pointer("/content/displayname")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    meta.self_id = my_user_id.to_string();
                    let mship = ev.pointer("/content/membership").and_then(|s| s.as_str()).unwrap_or("");
                    if mship == "join" || mship == "invite" {
                        meta.members.insert(uid.to_string(), dname.clone());
                    } else {
                        meta.members.remove(uid);
                    }
                    let avatar = ev
                        .pointer("/content/avatar_url")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    if !dname.is_empty() || !avatar.is_empty() {
                        crate::protocols::profiles::upsert_cached_profile(
                            crate::protocols::profiles::CachedUserProfile {
                                protocol: ProtocolKind::Matrix,
                                account_id: String::new(),
                                user_id: uid.to_string(),
                                display_name: dname,
                                avatar_url: avatar,
                                local_avatar_path: String::new(),
                                status_text: String::new(),
                                is_blocked: false,
                            },
                        );
                    }
                }
            }
            "m.room.power_levels" => {
                let events_default = ev
                    .pointer("/content/events_default")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0);
                let users_default = ev
                    .pointer("/content/users_default")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0);
                let my_level = ev
                    .get("content")
                    .and_then(|c| c.get("users"))
                    .and_then(|u| u.get(my_user_id))
                    .and_then(|v| v.as_i64())
                    .unwrap_or(users_default);
                let msg_level = ev
                    .pointer("/content/events/m.room.message")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(events_default);
                meta.can_send = my_level >= msg_level;
            }
            _ => {}
        }
    }
    if joined_or_invited == 2 {
        meta.is_direct = true;
    } else if joined_or_invited > 2 {
        meta.is_direct = false;
    }
}

fn try_sliding_sync(agent: &ureq::Agent, sess: &mut MatrixSession) -> Result<Option<Value>, String> {
    let url = format!(
        "{}/_matrix/client/unstable/org.matrix.simplified_msc3575/sync",
        sess.homeserver
    );
    let mut req = agent
        .post(&url)
        .header("Authorization", &format!("Bearer {}", sess.access_token))
        .query("timeout", "0");
    if !sess.next_batch.is_empty() {
        req = req.query("pos", &sess.next_batch);
    }
    let to_device_ext = if sess.to_device_since.is_empty() {
        json!({ "enabled": true })
    } else {
        json!({ "enabled": true, "since": sess.to_device_since })
    };
    let body = json!({
        "lists": {
            "spaces": {
                "ranges": [[0, 49]],
                "filters": { "room_types": ["m.space"] },
                "required_state": [
                    ["m.room.name", ""],
                    ["m.room.canonical_alias", ""],
                    ["m.room.avatar", ""],
                    ["m.room.create", ""],
                    ["m.space.child", "*"]
                ],
                "timeline_limit": 0
            },
            "all_rooms": {
                "ranges": [[0, 29]],
                "required_state": [
                    ["m.room.name", ""],
                    ["m.room.canonical_alias", ""],
                    ["m.room.topic", ""],
                    ["m.room.avatar", ""],
                    ["m.room.encryption", ""],
                    ["m.room.power_levels", ""],
                    ["m.room.pinned_events", ""],
                    ["m.room.create", ""],
                    ["m.room.tombstone", ""],
                    ["m.space.child", "*"],
                    ["m.room.member", "$LAZY"],
                    ["m.room.member", "$ME"]
                ],
                "timeline_limit": 20
            }
        },
        "extensions": {
            "to_device": to_device_ext,
            "e2ee": { "enabled": true }
        }
    });
    match req.send_json(&body) {
        Ok(mut resp) => {
            let status = resp.status().as_u16();
            let v: Value = resp
                .body_mut()
                .with_config()
                .limit(SYNC_BODY_LIMIT)
                .read_json()
                .unwrap_or_else(|_| json!({}));
            if matches!(status, 404 | 405 | 501) {
                return Ok(None);
            }
            if status == 400 && v["errcode"].as_str() == Some("M_UNKNOWN_POS") {
                sess.next_batch.clear();
                return Ok(None);
            }
            if status >= 400 {
                return Ok(None);
            }
            Ok(Some(v))
        }
        Err(e) => Err(format!("Matrix sliding sync failed: {e}")),
    }
}

// Bump to force one full resync so new state types (e.g. space children) arrive.
const STATE_VER: u32 = 2;

fn sync_remote_timeline(sess: &mut MatrixSession) -> Result<(), String> {
    if sess.state_ver < STATE_VER {
        sess.next_batch.clear();
        sess.state_ver = STATE_VER;
    }
    let agent = http_agent();
    matrix_crypto::ensure_keys_uploaded(
        &agent,
        &sess.homeserver,
        &sess.account_id,
        &sess.user_id,
        &sess.device_id,
        &sess.access_token,
    );
    let store = matrix_store();
    let mut msgs = store.load();
    let mut metas: Vec<MatrixRoomMeta> = load_json_vec(&rooms_meta_path());
    let mut changed = false;
    let mut pending_key_queries: HashMap<String, String> = HashMap::new();

    if let Some(v) = try_sliding_sync(&agent, sess)? {
        if let Some(td_next) = v.pointer("/extensions/to_device/next_batch").and_then(|s| s.as_str()) {
            sess.to_device_since = td_next.to_string();
        }
        if let Some(td_events) = v.pointer("/extensions/to_device/events").and_then(|e| e.as_array()) {
            if !td_events.is_empty() {
                if let Some(secret_b64) =
                    matrix_crypto::process_to_device_events(&sess.account_id, td_events)
                {
                    match backup::restore_backup_with_secret_b64(&sess.account_id, &secret_b64) {
                        Ok(msg) => eprintln!("Matrix backup restore via m.secret.send: {msg}"),
                        Err(e) => eprintln!("Matrix backup restore via m.secret.send failed: {e}"),
                    }
                }
                redecrypt_waiting_messages(&sess.account_id);
            }
        }
        if let Some(pos) = v["pos"].as_str() {
            sess.next_batch = pos.to_string();
        }
        if let Some(rooms) = v.pointer("/rooms").and_then(|r| r.as_object()) {
            for (room_id, room_obj) in rooms {
                let tid = make_thread_id(ProtocolKind::Matrix, &sess.account_id, room_id);
                let meta = if let Some(m) = metas.iter_mut().find(|m| m.thread_id == tid) {
                    m
                } else {
                    metas.push(MatrixRoomMeta {
                        thread_id: tid.clone(),
                        account_id: sess.account_id.clone(),
                        room_id: room_id.clone(),
                        ..Default::default()
                    });
                    metas.last_mut().expect("pushed")
                };
                meta.is_invite = false;
                if let Some(n) = room_obj["name"].as_str().filter(|s| !s.is_empty()) {
                    meta.name = n.to_string();
                }
                if let Some(heroes) = room_obj["heroes"].as_array() {
                    for h in heroes {
                        let Some(uid) = h["user_id"].as_str() else { continue };
                        let dn = h["displayname"].as_str().unwrap_or("").to_string();
                        let av = h["avatar_url"].as_str().unwrap_or("").to_string();
                        if !dn.is_empty() {
                            meta.members.insert(uid.to_string(), dn.clone());
                        }
                        if !dn.is_empty() || !av.is_empty() {
                            crate::protocols::profiles::upsert_cached_profile(
                                crate::protocols::profiles::CachedUserProfile {
                                    protocol: ProtocolKind::Matrix,
                                    account_id: String::new(),
                                    user_id: uid.to_string(),
                                    display_name: dn,
                                    avatar_url: av.clone(),
                                    local_avatar_path: String::new(),
                                    status_text: String::new(),
                                    is_blocked: false,
                                },
                            );
                        }
                        // DMs without a room avatar borrow the other member's picture.
                        let room_has_avatar = crate::protocols::profiles::get_cached_profile(ProtocolKind::Matrix, room_id)
                            .is_some_and(|p| !p.avatar_url.is_empty());
                        if heroes.len() == 1 && !av.is_empty() && !room_has_avatar {
                            crate::protocols::profiles::upsert_cached_profile(
                                crate::protocols::profiles::CachedUserProfile {
                                    protocol: ProtocolKind::Matrix,
                                    account_id: String::new(),
                                    user_id: room_id.clone(),
                                    display_name: String::new(),
                                    avatar_url: av,
                                    local_avatar_path: String::new(),
                                    status_text: String::new(),
                                    is_blocked: false,
                                },
                            );
                        }
                    }
                    meta.heroes = heroes
                        .iter()
                        .filter_map(|h| h["user_id"].as_str().map(String::from))
                        .collect();
                    meta.self_id = sess.user_id.clone();
                }
                if let Some(pb) = room_obj["prev_batch"].as_str().filter(|s| !s.is_empty()) {
                    meta.prev_batch = pb.to_string();
                }
                if let Some(state) = room_obj.pointer("/required_state").and_then(|s| s.as_array())
                {
                    apply_state_events(meta, state, &sess.user_id);
                }
                let unread_hint = room_obj["notification_count"].as_u64().unwrap_or(0);
                meta.unread_count = unread_hint as usize;
                if let Some(events) = room_obj.pointer("/timeline").and_then(|e| e.as_array()) {
                    ingest_events(
                        sess,
                        room_id,
                        events,
                        unread_hint,
                        &mut msgs,
                        &mut pending_key_queries,
                        &mut changed,
                        false,
                    );
                }
            }
        }
    } else {
        let base_url = format!("{}/_matrix/client/v3/sync", sess.homeserver);
        let sync_timeout = if sess.next_batch.is_empty() { "0" } else { "25000" };
        let mut req = agent
            .get(&base_url)
            .header("Authorization", &format!("Bearer {}", sess.access_token))
            .query("timeout", sync_timeout)
            .query(
                "filter",
                r#"{"room":{"state":{"lazy_load_members":true},"timeline":{"limit":25}},"presence":{"not_types":["*"]}}"#,
            );
        if !sess.next_batch.is_empty() {
            req = req.query("since", &sess.next_batch);
        }
        let mut resp = req.call().map_err(|e| format!("Matrix sync failed: {e}"))?;
        let v: Value = resp
            .body_mut()
            .with_config()
            .limit(SYNC_BODY_LIMIT)
            .read_json()
            .map_err(|e| format!("Matrix sync parse error: {e}"))?;

        if let Some(nb) = v["next_batch"].as_str() {
            sess.next_batch = nb.to_string();
        }
        if let Some(td_events) = v.pointer("/to_device/events").and_then(|e| e.as_array()) {
            if !td_events.is_empty() {
                if let Some(secret_b64) =
                    matrix_crypto::process_to_device_events(&sess.account_id, td_events)
                {
                    match backup::restore_backup_with_secret_b64(&sess.account_id, &secret_b64) {
                        Ok(msg) => eprintln!("Matrix backup restore via m.secret.send: {msg}"),
                        Err(e) => eprintln!("Matrix backup restore via m.secret.send failed: {e}"),
                    }
                }
                redecrypt_waiting_messages(&sess.account_id);
            }
        }

        if let Some(rooms) = v.pointer("/rooms/join").and_then(|r| r.as_object()) {
            for (room_id, room_obj) in rooms {
                let tid = make_thread_id(ProtocolKind::Matrix, &sess.account_id, room_id);
                let meta = if let Some(m) = metas.iter_mut().find(|m| m.thread_id == tid) {
                    m
                } else {
                    metas.push(MatrixRoomMeta {
                        thread_id: tid.clone(),
                        account_id: sess.account_id.clone(),
                        room_id: room_id.clone(),
                        ..Default::default()
                    });
                    metas.last_mut().expect("pushed")
                };
                meta.is_invite = false;
                if let Some(heroes) = room_obj.pointer("/summary/m.heroes").and_then(|h| h.as_array()) {
                    meta.heroes = heroes.iter().filter_map(|h| h.as_str().map(String::from)).collect();
                }
                if let Some(state) = room_obj.pointer("/state/events").and_then(|s| s.as_array()) {
                    apply_state_events(meta, state, &sess.user_id);
                }
                let limited = room_obj
                    .pointer("/timeline/limited")
                    .and_then(|l| l.as_bool())
                    .unwrap_or(true);
                if let Some(pb) = room_obj
                    .pointer("/timeline/prev_batch")
                    .and_then(|s| s.as_str())
                {
                    if limited {
                        meta.prev_batch = pb.to_string();
                    }
                }
                if let Some(eph) = room_obj
                    .pointer("/ephemeral/events")
                    .and_then(|e| e.as_array())
                {
                    for ev in eph {
                        if ev["type"].as_str() == Some("m.typing") {
                            meta.typing_users = ev
                                .pointer("/content/user_ids")
                                .and_then(|u| u.as_array())
                                .map(|arr| {
                                    arr.iter()
                                        .filter_map(|x| x.as_str())
                                        .filter(|u| *u != sess.user_id)
                                        .map(|uid| {
                                            crate::protocols::profiles::get_cached_profile(ProtocolKind::Matrix, uid)
                                                .map(|p| p.display_name)
                                                .filter(|n| !n.is_empty())
                                                .unwrap_or_else(|| {
                                                    uid.trim_start_matches('@')
                                                        .split(':')
                                                        .next()
                                                        .unwrap_or(uid)
                                                        .to_string()
                                                })
                                        })
                                        .collect()
                                })
                                .unwrap_or_default();
                        } else if ev["type"].as_str() == Some("m.receipt") {
                            if let Some(rc_map) = ev["content"].as_object() {
                                for (event_id, receipts) in rc_map {
                                    if let Some(m_read) = receipts.get("m.read").and_then(|r| r.as_object()) {
                                        for uid in m_read.keys() {
                                            if uid != &sess.user_id {
                                                meta.read_receipts.insert(uid.clone(), event_id.clone());
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                let unread_hint = room_obj
                    .pointer("/unread_notifications/notification_count")
                    .and_then(|n| n.as_u64())
                    .unwrap_or(0);
                meta.unread_count = unread_hint as usize;
                if let Some(events) = room_obj
                    .pointer("/timeline/events")
                    .and_then(|e| e.as_array())
                {
                    ingest_events(
                        sess,
                        room_id,
                        events,
                        unread_hint,
                        &mut msgs,
                        &mut pending_key_queries,
                        &mut changed,
                        false,
                    );
                }
            }
        }

        if let Some(left) = v.pointer("/rooms/leave").and_then(|r| r.as_object()) {
            for room_id in left.keys() {
                let tid = make_thread_id(ProtocolKind::Matrix, &sess.account_id, room_id);
                metas.retain(|m| m.thread_id != tid);
            }
        }

        if let Some(invites) = v.pointer("/rooms/invite").and_then(|r| r.as_object()) {
            for (room_id, room_obj) in invites {
                let tid = make_thread_id(ProtocolKind::Matrix, &sess.account_id, room_id);
                let meta = if let Some(m) = metas.iter_mut().find(|m| m.thread_id == tid) {
                    m
                } else {
                    metas.push(MatrixRoomMeta {
                        thread_id: tid.clone(),
                        account_id: sess.account_id.clone(),
                        room_id: room_id.clone(),
                        ..Default::default()
                    });
                    metas.last_mut().expect("pushed")
                };
                meta.is_invite = true;
                meta.unread_count = meta.unread_count.max(1);
                meta.last_ts = now_epoch_secs();
                meta.last_preview = "Room invitation".to_string();
                if let Some(state) = room_obj
                    .pointer("/invite_state/events")
                    .and_then(|s| s.as_array())
                {
                    apply_state_events(meta, state, &sess.user_id);
                }
            }
        }
    }

    if !pending_key_queries.is_empty() {
        let keys_url = format!("{}/_matrix/client/v3/keys/query", sess.homeserver);
        let dk: HashMap<&str, Vec<String>> = pending_key_queries
            .keys()
            .map(|s| (s.as_str(), Vec::new()))
            .collect();
        if let Ok(mut kr) = agent
            .post(&keys_url)
            .header("Authorization", &format!("Bearer {}", sess.access_token))
            .send_json(&json!({ "device_keys": dk }))
        {
            if let Ok(kv) = kr.body_mut().read_json::<Value>() {
                for (sender, tid) in &pending_key_queries {
                    if let Some(devs) = kv
                        .pointer(&format!("/device_keys/{sender}"))
                        .and_then(|d| d.as_object())
                    {
                        let discovered: Vec<DeviceIdentity> = devs
                            .iter()
                            .map(|(did, info)| {
                                let fp = info
                                    .pointer(&format!("/keys/ed25519:{did}"))
                                    .and_then(|s| s.as_str())
                                    .unwrap_or("")
                                    .to_string();
                                DeviceIdentity {
                                    device_id: did.clone(),
                                    label: format!("{sender} ({did})"),
                                    fingerprint: fp,
                                    verified: false,
                                }
                            })
                            .collect();
                        merge_discovered_devices(tid, discovered);
                    }
                }
            }
        }
    }

    if changed {
        store.save(&msgs);
    }
    save_json_vec(&rooms_meta_path(), &metas);
    hydrate_pending_avatars(sess, 16);

    let mut sessions: Vec<MatrixSession> = load_json_vec(&sessions_path());
    sessions.retain(|s| s.account_id != sess.account_id);
    sessions.push(sess.clone());
    save_json_vec(&sessions_path(), &sessions);
    Ok(())
}

fn hydrate_pending_avatars(sess: &MatrixSession, limit: usize) {
    let mut map = crate::protocols::profiles::load_profiles_map();
    let mut fetched = 0usize;
    let mut updated = false;
    for prof in map.values_mut() {
        if fetched >= limit {
            break;
        }
        if prof.protocol == ProtocolKind::Matrix
            && !prof.avatar_url.is_empty()
            && prof.local_avatar_path.is_empty()
        {
            let local = profile::cache_mxc_avatar(&sess.homeserver, &sess.access_token, &prof.avatar_url);
            if !local.is_empty() {
                prof.local_avatar_path = local;
                updated = true;
            }
            fetched += 1;
        }
    }
    if updated {
        crate::protocols::profiles::save_profiles_map(&map);
    }
}

pub fn create_or_join_room(
    account_id: &str,
    target: &str,
    room_name: &str,
    encrypted: bool,
) -> Result<String, String> {
    let acc = find_account(account_id)
        .or_else(find_any_matrix_account)
        .ok_or_else(|| "No Matrix account configured".to_string())?;
    let sess = ensure_session(&acc)?;
    let agent = http_agent();
    let trimmed = target.trim();

    let room_id = if trimmed.starts_with('#') || trimmed.starts_with('!') {
        let url = format!("{}/_matrix/client/v3/join/{}", sess.homeserver, trimmed);
        let mut resp = agent
            .post(&url)
            .header("Authorization", &format!("Bearer {}", sess.access_token))
            .send_json(&json!({}))
            .map_err(|e| format!("Matrix join failed: {e}"))?;
        let v: Value = resp
            .body_mut()
            .read_json()
            .map_err(|e| format!("Matrix join parse error: {e}"))?;
        v["room_id"]
            .as_str()
            .unwrap_or(trimmed)
            .to_string()
    } else {
        let url = format!("{}/_matrix/client/v3/createRoom", sess.homeserver);
        let mut body = if trimmed.starts_with('@') {
            json!({
                "is_direct": true,
                "invite": [trimmed],
                "preset": "trusted_private_chat"
            })
        } else {
            json!({
                "name": if room_name.trim().is_empty() { trimmed } else { room_name.trim() },
                "preset": "private_chat"
            })
        };
        if encrypted {
            body["initial_state"] = json!([{
                "type": "m.room.encryption",
                "state_key": "",
                "content": { "algorithm": "m.megolm.v1.aes-sha2" }
            }]);
        }
        let mut resp = agent
            .post(&url)
            .header("Authorization", &format!("Bearer {}", sess.access_token))
            .send_json(&body)
            .map_err(|e| format!("Matrix createRoom failed: {e}"))?;
        let v: Value = resp
            .body_mut()
            .read_json()
            .map_err(|e| format!("Matrix createRoom parse error: {e}"))?;
        v["room_id"]
            .as_str()
            .ok_or_else(|| "createRoom missing room_id".to_string())?
            .to_string()
    };

    let tid = make_thread_id(ProtocolKind::Matrix, &acc.id, &room_id);
    let mut metas: Vec<MatrixRoomMeta> = load_json_vec(&rooms_meta_path());
    if !metas.iter().any(|m| m.thread_id == tid) {
        metas.push(MatrixRoomMeta {
            thread_id: tid.clone(),
            account_id: acc.id,
            room_id,
            name: if !room_name.trim().is_empty() {
                room_name.trim().to_string()
            } else {
                trimmed.to_string()
            },
            encrypted,
            last_ts: now_epoch_secs(),
            ..Default::default()
        });
        save_json_vec(&rooms_meta_path(), &metas);
    }
    Ok(tid)
}

pub fn accept_invite(thread_id: &str) -> Result<(), String> {
    let Some((_, acc_id, room_id)) = parse_thread_id(thread_id) else {
        return Err("Invalid thread".to_string());
    };
    let acc = find_account(&acc_id).ok_or_else(|| "Matrix account not found".to_string())?;
    let sess = ensure_session(&acc)?;
    let url = format!("{}/_matrix/client/v3/rooms/{}/join", sess.homeserver, room_id);
    http_agent()
        .post(&url)
        .header("Authorization", &format!("Bearer {}", sess.access_token))
        .send_json(&json!({}))
        .map_err(|e| format!("Accept invite failed: {e}"))?;
    let mut metas: Vec<MatrixRoomMeta> = load_json_vec(&rooms_meta_path());
    if let Some(m) = metas.iter_mut().find(|m| m.thread_id == thread_id) {
        m.is_invite = false;
        m.unread_count = 0;
        save_json_vec(&rooms_meta_path(), &metas);
    }
    Ok(())
}

pub fn invite_user(thread_id: &str, user_id: &str) -> Result<(), String> {
    let Some((_, acc_id, room_id)) = parse_thread_id(thread_id) else {
        return Err("Invalid thread".to_string());
    };
    let uid = user_id.trim();
    if uid.is_empty() {
        return Err("Matrix user ID (@user:server) is required".to_string());
    }
    let acc = find_account(&acc_id).ok_or_else(|| "Matrix account not found".to_string())?;
    let sess = ensure_session(&acc)?;
    let url = format!("{}/_matrix/client/v3/rooms/{}/invite", sess.homeserver, room_id);
    http_agent()
        .post(&url)
        .header("Authorization", &format!("Bearer {}", sess.access_token))
        .send_json(&json!({ "user_id": uid }))
        .map_err(|e| format!("Invite failed: {e}"))?;
    Ok(())
}

pub fn load_older_messages(thread_id: &str) -> Result<usize, String> {
    let Some((_, acc_id, room_id)) = parse_thread_id(thread_id) else {
        return Err("Invalid thread".to_string());
    };
    let mut metas: Vec<MatrixRoomMeta> = load_json_vec(&rooms_meta_path());
    let prev = metas
        .iter()
        .find(|m| m.thread_id == thread_id)
        .map(|m| m.prev_batch.clone())
        .unwrap_or_default();
    if prev.is_empty() {
        return Ok(0);
    }
    let acc = find_account(&acc_id).ok_or_else(|| "Matrix account not found".to_string())?;
    let sess = ensure_session(&acc)?;
    let url = format!(
        "{}/_matrix/client/v3/rooms/{}/messages",
        sess.homeserver, room_id
    );
    let mut resp = http_agent()
        .get(&url)
        .header("Authorization", &format!("Bearer {}", sess.access_token))
        .query("from", &prev)
        .query("dir", "b")
        .query("limit", "25")
        .call()
        .map_err(|e| format!("Load older messages failed: {e}"))?;
    let v: Value = resp
        .body_mut()
        .read_json()
        .map_err(|e| format!("Messages parse error: {e}"))?;
    let mut msgs = matrix_store().load();
    let mut changed = false;
    let mut pending_keys = HashMap::new();
    let added = if let Some(chunk) = v["chunk"].as_array() {
        ingest_events(
            &sess,
            &room_id,
            chunk,
            0,
            &mut msgs,
            &mut pending_keys,
            &mut changed,
            true,
        )
    } else {
        0
    };
    if changed {
        matrix_store().save(&msgs);
    }
    if let Some(m) = metas.iter_mut().find(|m| m.thread_id == thread_id) {
        let empty_chunk = v["chunk"].as_array().is_none_or(|c| c.is_empty());
        m.prev_batch = if empty_chunk {
            String::new()
        } else {
            v["end"].as_str().unwrap_or("").to_string()
        };
        save_json_vec(&rooms_meta_path(), &metas);
    }
    Ok(added)
}

pub fn pinned_events(thread_id: &str) -> Vec<String> {
    load_json_vec::<MatrixRoomMeta>(&rooms_meta_path())
        .into_iter()
        .find(|m| m.thread_id == thread_id)
        .map(|m| m.pinned)
        .unwrap_or_default()
}

pub fn toggle_pin(thread_id: &str, msg_id: &str) -> Result<(), String> {
    let (_, acc_id, room_id) = parse_thread_id(thread_id).ok_or("Invalid thread")?;
    let acc = find_account(&acc_id).ok_or("Account not found")?;
    let sess = ensure_session(&acc)?;
    let mut metas: Vec<MatrixRoomMeta> = load_json_vec(&rooms_meta_path());
    let meta = metas
        .iter_mut()
        .find(|m| m.thread_id == thread_id)
        .ok_or("Room not found")?;
    let mut pinned = meta.pinned.clone();
    if let Some(pos) = pinned.iter().position(|p| p == msg_id) {
        pinned.remove(pos);
    } else {
        pinned.push(msg_id.to_string());
    }
    let url = format!(
        "{}/_matrix/client/v3/rooms/{}/state/m.room.pinned_events/",
        sess.homeserver,
        encode_path_component(&room_id)
    );
    http_agent()
        .put(&url)
        .header("Authorization", &format!("Bearer {}", sess.access_token))
        .send_json(&json!({ "pinned": pinned }))
        .map_err(|e| format!("Pin failed (needs permission): {e}"))?;
    meta.pinned = pinned;
    save_json_vec(&rooms_meta_path(), &metas);
    Ok(())
}

pub fn vote_poll(thread_id: &str, msg_id: &str, option_id: &str) -> Result<(), String> {
    let (_, acc_id, room_id) = parse_thread_id(thread_id).ok_or("Invalid thread")?;
    let acc = find_account(&acc_id).ok_or("Account not found")?;
    let sess = ensure_session(&acc)?;
    let encrypted = load_json_vec::<MatrixRoomMeta>(&rooms_meta_path())
        .iter()
        .any(|m| m.thread_id == thread_id && m.encrypted);
    let content = json!({
        "m.relates_to": { "rel_type": "m.reference", "event_id": msg_id },
        "m.selections": [option_id],
        "org.matrix.msc3381.poll.response": { "answers": [option_id] }
    });
    let agent = http_agent();
    let (ev_type, payload) = if encrypted {
        let enc = matrix_crypto::encrypt_room_event(
            &agent,
            &sess.homeserver,
            &sess.account_id,
            &sess.user_id,
            &sess.device_id,
            &sess.access_token,
            &room_id,
            "m.poll.response",
            &content,
        )?;
        ("m.room.encrypted", enc)
    } else {
        ("m.poll.response", content)
    };
    let url = format!(
        "{}/_matrix/client/v3/rooms/{}/send/{}/{}",
        sess.homeserver,
        encode_path_component(&room_id),
        ev_type,
        Uuid::new_v4()
    );
    agent
        .put(&url)
        .header("Authorization", &format!("Bearer {}", sess.access_token))
        .send_json(&payload)
        .map_err(|e| format!("Vote failed: {e}"))?;
    let mut msgs = matrix_store().load();
    if let Some(target) = msgs.iter_mut().find(|m| m.id == msg_id) {
        if poll_apply_response(target, &sess.user_id, now_epoch_secs(), &[option_id.to_string()]) {
            matrix_store().save(&msgs);
        }
    }
    Ok(())
}

pub fn send_typing(thread_id: &str, typing: bool) {
    let Some((_, acc_id, room_id)) = parse_thread_id(thread_id) else {
        return;
    };
    if let Some(acc) = find_account(&acc_id) {
        if let Ok(sess) = ensure_session(&acc) {
            let url = format!(
                "{}/_matrix/client/v3/rooms/{}/typing/{}",
                sess.homeserver, room_id, sess.user_id
            );
            let _ = http_agent()
                .put(&url)
                .header("Authorization", &format!("Bearer {}", sess.access_token))
                .send_json(&json!({ "typing": typing, "timeout": 10000 }));
        }
    }
}

fn download_mxc_bytes(homeserver: &str, access_token: &str, mxc_url: &str) -> Result<Vec<u8>, String> {
    let stripped = mxc_url
        .trim()
        .strip_prefix("mxc://")
        .ok_or_else(|| "Invalid mxc:// URL".to_string())?;
    let (server, media_id) = stripped
        .split_once('/')
        .ok_or_else(|| "Invalid mxc:// media path".to_string())?;
    let hs = homeserver.trim_end_matches('/');
    let agent = http_agent();
    for url in [
        format!("{hs}/_matrix/client/v1/media/download/{server}/{media_id}"),
        format!("{hs}/_matrix/media/v3/download/{server}/{media_id}"),
    ] {
        if let Ok(mut resp) = agent
            .get(&url)
            .header("Authorization", &format!("Bearer {access_token}"))
            .call()
        {
            if resp.status().as_u16() < 400 {
                if let Ok(bytes) = resp.body_mut().read_to_vec() {
                    if !bytes.is_empty() {
                        return Ok(bytes);
                    }
                }
            }
        }
    }
    Err("Media download failed on both v1 and v3 endpoints".to_string())
}

fn decrypt_encrypted_file_bytes(bytes: &mut [u8], file_obj: &Value) -> Result<(), String> {
    if let Some(expected_hash) = file_obj.pointer("/hashes/sha256").and_then(|s| s.as_str()) {
        let digest = Sha256::digest(&*bytes);
        let actual = base64::engine::general_purpose::STANDARD_NO_PAD.encode(digest);
        let expected = expected_hash.trim_end_matches('=');
        if actual != expected {
            return Err("Encrypted media SHA-256 mismatch".to_string());
        }
    }
    let k_b64 = file_obj
        .pointer("/key/k")
        .and_then(|s| s.as_str())
        .ok_or("Missing encrypted file key.k")?;
    let iv_b64 = file_obj["iv"].as_str().ok_or("Missing encrypted file iv")?;
    let key_bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(k_b64.trim_end_matches('='))
        .map_err(|e| format!("Invalid media key: {e}"))?;
    let iv_bytes = base64::engine::general_purpose::STANDARD_NO_PAD
        .decode(iv_b64.trim_end_matches('='))
        .map_err(|e| format!("Invalid media iv: {e}"))?;
    let key_arr = <[u8; 32]>::try_from(key_bytes.as_slice())
        .map_err(|_| "Invalid media key length".to_string())?;
    let iv_arr = <[u8; 16]>::try_from(iv_bytes.as_slice())
        .map_err(|_| "Invalid media iv length".to_string())?;
    let cipher = Aes256::new_from_slice(&key_arr).map_err(|_| "AES init failed".to_string())?;
    let mut counter = u128::from_be_bytes(iv_arr);
    for chunk in bytes.chunks_mut(16) {
        let mut block = aes::cipher::Array::from(counter.to_be_bytes());
        cipher.encrypt_block(&mut block);
        for (c, k) in chunk.iter_mut().zip(block.iter()) {
            *c ^= *k;
        }
        counter = counter.wrapping_add(1);
    }
    Ok(())
}

fn encrypt_file_bytes(plain: &[u8]) -> (Vec<u8>, Value) {
    let mut key = [0u8; 32];
    key[0..16].copy_from_slice(Uuid::new_v4().as_bytes());
    key[16..32].copy_from_slice(Uuid::new_v4().as_bytes());
    let mut iv = [0u8; 16];
    iv[0..8].copy_from_slice(&Uuid::new_v4().as_bytes()[0..8]);
    let mut ct = plain.to_vec();
    let cipher = Aes256::new_from_slice(&key).expect("32-byte key");
    let mut counter = u128::from_be_bytes(iv);
    for chunk in ct.chunks_mut(16) {
        let mut block = aes::cipher::Array::from(counter.to_be_bytes());
        cipher.encrypt_block(&mut block);
        for (c, k) in chunk.iter_mut().zip(block.iter()) {
            *c ^= *k;
        }
        counter = counter.wrapping_add(1);
    }
    let sha_b64 = base64::engine::general_purpose::STANDARD_NO_PAD.encode(Sha256::digest(&ct));
    let k_b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(key);
    let iv_b64 = base64::engine::general_purpose::STANDARD_NO_PAD.encode(iv);
    let meta = json!({
        "v": "v2",
        "key": {
            "kty": "oct",
            "key_ops": ["encrypt", "decrypt"],
            "alg": "A256CTR",
            "k": k_b64,
            "ext": true
        },
        "iv": iv_b64,
        "hashes": { "sha256": sha_b64 }
    });
    (ct, meta)
}

pub(crate) fn detect_image_ext(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "png"
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        "jpg"
    } else if bytes.starts_with(b"GIF8") {
        "gif"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "webp"
    } else {
        "png"
    }
}

fn cache_media_image(
    homeserver: &str,
    access_token: &str,
    mxc_url: &str,
    enc_file: Option<&Value>,
    ev_id: &str,
) -> String {
    let cache_dir = std::env::var("HOME")
        .map(|h| PathBuf::from(h).join(".cache/penumbra/messaging/media"))
        .unwrap_or_else(|_| PathBuf::from("/tmp/penumbra-msg-media"));
    let _ = fs::create_dir_all(&cache_dir);
    let safe_id: String = ev_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    for ext in ["png", "jpg", "gif", "webp"] {
        let candidate = cache_dir.join(format!("{safe_id}.{ext}"));
        if candidate.exists() {
            return candidate.to_string_lossy().to_string();
        }
    }
    let Ok(mut bytes) = download_mxc_bytes(homeserver, access_token, mxc_url) else {
        return String::new();
    };
    if let Some(file_obj) = enc_file {
        if decrypt_encrypted_file_bytes(&mut bytes, file_obj).is_err() {
            return String::new();
        }
    }
    let ext = detect_image_ext(&bytes);
    let dest = cache_dir.join(format!("{safe_id}.{ext}"));
    if fs::write(&dest, &bytes).is_ok() {
        return dest.to_string_lossy().to_string();
    }
    String::new()
}

pub fn search_public_rooms(query: &str) -> Result<Vec<PublicRoomRow>, String> {
    let acc = find_any_matrix_account().ok_or_else(|| "No Matrix account configured".to_string())?;
    let sess = ensure_session(&acc)?;
    let url = format!("{}/_matrix/client/v3/publicRooms", sess.homeserver);
    let body = json!({
        "limit": 25,
        "filter": { "generic_search_term": query.trim() }
    });
    let resp = http_agent()
        .post(&url)
        .header("Authorization", &format!("Bearer {}", sess.access_token))
        .send_json(&body)
        .map_err(|e| format!("Public rooms search failed: {e}"))?;
    let v = parse_matrix_response(resp, "Public rooms")?;
    let mut out = Vec::new();
    if let Some(chunk) = v["chunk"].as_array() {
        for r in chunk {
            let room_id = r["room_id"].as_str().unwrap_or("").to_string();
            if room_id.is_empty() {
                continue;
            }
            let alias = r["canonical_alias"].as_str().unwrap_or("").to_string();
            let name = r["name"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .unwrap_or_else(|| if !alias.is_empty() { alias.clone() } else { room_id.clone() });
            out.push(PublicRoomRow {
                room_id,
                name,
                topic: r["topic"].as_str().unwrap_or("").to_string(),
                alias,
                member_count: r["num_joined_members"].as_u64().unwrap_or(0),
            });
        }
    }
    Ok(out)
}

pub fn sync_own_devices_for_account(account_id: &str) -> Vec<DeviceIdentity> {
    let acc = find_account(account_id).or_else(find_any_matrix_account);
    let Some(acc) = acc else {
        return Vec::new();
    };
    if let Ok(sess) = ensure_session(&acc) {
        matrix_crypto::sync_own_devices(
            &http_agent(),
            &sess.homeserver,
            &sess.account_id,
            &sess.user_id,
            &sess.device_id,
            &sess.access_token,
        );
        return crate::protocols::list_devices_for_thread(&format!(
            "matrix-own:{}",
            sess.account_id
        ));
    }
    Vec::new()
}

pub fn start_sas_verification(thread_id: &str, device_id: &str) -> Result<String, String> {
    let acc = if let Some((_, acc_id, _)) = parse_thread_id(thread_id) {
        find_account(&acc_id).or_else(find_any_matrix_account)
    } else if let Some(acc_id) = thread_id.strip_prefix("matrix-own:") {
        find_account(acc_id).or_else(find_any_matrix_account)
    } else {
        find_any_matrix_account()
    }
    .ok_or_else(|| "No Matrix account".to_string())?;
    let sess = ensure_session(&acc)?;
    matrix_crypto::ensure_keys_uploaded(
        &http_agent(),
        &sess.homeserver,
        &sess.account_id,
        &sess.user_id,
        &sess.device_id,
        &sess.access_token,
    );
    let mut devs = crate::protocols::list_devices_for_thread(thread_id);
    let own = crate::protocols::list_devices_for_thread(&format!("matrix-own:{}", acc.id));
    for d in own {
        if !devs.iter().any(|x| x.device_id == d.device_id) {
            devs.push(d);
        }
    }
    let target_user = devs
        .iter()
        .find(|d| d.device_id == device_id)
        .and_then(|d| d.label.split_whitespace().next())
        .filter(|s| s.starts_with('@'))
        .unwrap_or(&sess.user_id)
        .to_string();
    let info = verification::initiate_sas(&acc.id, &target_user, device_id)?;
    Ok(format!(
        "SAS verification started with {} ({}) · tx {}",
        info.peer_user_id, info.peer_device_id, info.transaction_id
    ))
}

pub struct SpaceInfo {
    pub thread_id: String,
    pub name: String,
    pub initials: String,
    pub children: Vec<String>,
}

/// Joined spaces with the thread ids of every room under them, sub-spaces included.
pub fn list_spaces() -> Vec<SpaceInfo> {
    let metas: Vec<MatrixRoomMeta> = load_json_vec(&rooms_meta_path());
    let mut out = Vec::new();
    for space in metas.iter().filter(|m| m.is_space && !m.is_invite) {
        let mut children = Vec::new();
        let mut seen = vec![space.room_id.clone()];
        let mut stack = vec![space];
        while let Some(cur) = stack.pop() {
            for child in &cur.space_children {
                if seen.contains(child) {
                    continue;
                }
                seen.push(child.clone());
                let tid = make_thread_id(ProtocolKind::Matrix, &space.account_id, child);
                match metas.iter().find(|m| m.thread_id == tid) {
                    Some(sub) if sub.is_space => stack.push(sub),
                    Some(_) => children.push(tid),
                    None => {}
                }
            }
        }
        let name = room_display_name(space).unwrap_or_else(|| space.room_id.clone());
        out.push(SpaceInfo {
            thread_id: space.thread_id.clone(),
            initials: compute_initials(&name),
            name,
            children,
        });
    }
    out.sort_by_key(|s| s.name.to_lowercase());
    out
}

pub fn list_room_members(thread_id: &str) -> Result<Vec<RoomMemberRow>, String> {
    let (_, acc_id, room_id) =
        parse_thread_id(thread_id).ok_or_else(|| "Invalid Matrix thread".to_string())?;
    let acc = find_account(&acc_id)
        .or_else(find_any_matrix_account)
        .ok_or_else(|| "No Matrix account".to_string())?;
    let sess = ensure_session(&acc)?;
    let url = format!(
        "{}/_matrix/client/v3/rooms/{}/joined_members",
        sess.homeserver,
        encode_path_component(&room_id)
    );
    let fetched = http_agent()
        .get(&url)
        .header("Authorization", &format!("Bearer {}", sess.access_token))
        .call()
        .map_err(|e| format!("Joined members fetch failed: {e}"))
        .and_then(|resp| parse_matrix_response(resp, "Joined members"));
    let v = match fetched {
        Ok(v) => v,
        Err(e) => {
            let metas: Vec<MatrixRoomMeta> = load_json_vec(&rooms_meta_path());
            let cached: Vec<RoomMemberRow> = metas
                .iter()
                .find(|m| m.thread_id == thread_id)
                .map(|m| {
                    m.members
                        .iter()
                        .map(|(uid, dn)| {
                            let display = if dn.is_empty() { localpart(uid).to_string() } else { dn.clone() };
                            RoomMemberRow {
                                user_id: uid.clone(),
                                initials: compute_initials(&display),
                                display_name: display,
                                role_label: "Member".to_string(),
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            if cached.is_empty() {
                return Err(e);
            }
            return Ok(cached);
        }
    };
    let mut out = Vec::new();
    if let Some(joined) = v.get("joined").and_then(|j| j.as_object()) {
        for (uid, info) in joined {
            let dname = info
                .get("display_name")
                .and_then(|s| s.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let display = if dname.is_empty() {
                uid.clone()
            } else {
                dname
            };
            out.push(RoomMemberRow {
                user_id: uid.clone(),
                initials: compute_initials(&display),
                display_name: display,
                role_label: "Member".to_string(),
            });
        }
    }
    out.sort_by(|a, b| a.display_name.to_lowercase().cmp(&b.display_name.to_lowercase()));
    let mut metas: Vec<MatrixRoomMeta> = load_json_vec(&rooms_meta_path());
    if let Some(joined) = v.get("joined").and_then(|j| j.as_object()) {
        let others: Vec<(&String, &Value)> = joined.iter().filter(|(u, _)| **u != sess.user_id).collect();
        for (uid, info) in joined {
            let av = info.get("avatar_url").and_then(|s| s.as_str()).unwrap_or("").to_string();
            let dn = info.get("display_name").and_then(|s| s.as_str()).unwrap_or("").to_string();
            if av.is_empty() && dn.is_empty() {
                continue;
            }
            crate::protocols::profiles::upsert_cached_profile(crate::protocols::profiles::CachedUserProfile {
                protocol: ProtocolKind::Matrix,
                account_id: String::new(),
                user_id: uid.clone(),
                display_name: dn,
                avatar_url: av,
                local_avatar_path: String::new(),
                status_text: String::new(),
                is_blocked: false,
            });
        }
        let room_has_avatar = crate::protocols::profiles::get_cached_profile(ProtocolKind::Matrix, &room_id)
            .is_some_and(|p| !p.avatar_url.is_empty());
        if others.len() == 1 && !room_has_avatar {
            let av = others[0].1.get("avatar_url").and_then(|s| s.as_str()).unwrap_or("");
            if !av.is_empty() {
                crate::protocols::profiles::upsert_cached_profile(crate::protocols::profiles::CachedUserProfile {
                    protocol: ProtocolKind::Matrix,
                    account_id: String::new(),
                    user_id: room_id.clone(),
                    display_name: String::new(),
                    avatar_url: av.to_string(),
                    local_avatar_path: String::new(),
                    status_text: String::new(),
                    is_blocked: false,
                });
            }
        }
    }
    if let Some(m) = metas.iter_mut().find(|m| m.thread_id == thread_id) {
        m.self_id = sess.user_id.clone();
        m.members = out
            .iter()
            .map(|r| {
                let dn = if r.display_name == r.user_id { String::new() } else { r.display_name.clone() };
                (r.user_id.clone(), dn)
            })
            .collect();
        save_json_vec(&rooms_meta_path(), &metas);
    }
    Ok(out)
}

pub fn download_media(mxc_url: &str, filename: &str) -> Result<String, String> {
    let acc = find_any_matrix_account().ok_or_else(|| "No Matrix account".to_string())?;
    let sess = ensure_session(&acc)?;
    let bytes = download_mxc_bytes(&sess.homeserver, &sess.access_token, mxc_url)?;
    let dl_dir = std::env::var("HOME")
        .map(|h| PathBuf::from(h).join("Downloads"))
        .unwrap_or_else(|_| PathBuf::from("/tmp"));
    let _ = fs::create_dir_all(&dl_dir);
    let safe_name = std::path::Path::new(filename)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("matrix-file");
    let dest = dl_dir.join(safe_name);
    fs::write(&dest, bytes).map_err(|e| format!("Save failed: {e}"))?;
    let dest_str = dest.to_string_lossy().to_string();
    let _ = std::process::Command::new("xdg-open").arg(&dest_str).spawn();
    Ok(dest_str)
}

pub struct MatrixBackend;

impl ProtocolBackend for MatrixBackend {
    fn protocol(&self) -> ProtocolKind {
        ProtocolKind::Matrix
    }

    fn sync_account(&self, account: &mut AccountConfig) {
        match ensure_session(account).and_then(|mut s| {
            sync_remote_timeline(&mut s)?;
            Ok(s)
        }) {
            Ok(sess) => {
                account.connected = true;
                account.status_note = format!("Synced @ {}", sess.homeserver);
            }
            Err(err) => {
                account.connected = false;
                account.status_note = err;
            }
        }
    }

    fn list_threads(&self, accounts: &[AccountConfig]) -> Vec<UnifiedThread> {
        let mut threads = matrix_store().list_threads(accounts);
        let metas: Vec<MatrixRoomMeta> = load_json_vec(&rooms_meta_path());
        threads.retain(|t| {
            let account_has_metas = metas.iter().any(|m| m.account_id == t.account_id);
            !account_has_metas
                || metas
                    .iter()
                    .any(|m| m.thread_id == t.id && !m.is_space && !m.tombstoned)
        });

        for t in &mut threads {
            if let Some(m) = metas.iter().find(|m| m.thread_id == t.id) {
                if let Some(name) = room_display_name(m) {
                    t.initials = compute_initials(&name);
                    t.display_name = name;
                }
                t.topic = m.topic.clone();
                t.is_group = !m.is_direct;
                t.is_invite = m.is_invite;
                t.can_send = m.can_send;
                t.can_load_older = !m.prev_batch.is_empty();
                if !m.typing_users.is_empty() {
                    t.typing_label = format!("{} typing...", m.typing_users.join(", "));
                }
            }
        }

        // Include invited or newly created rooms that have no timeline messages yet
        for m in metas {
            if m.is_space || m.tombstoned {
                continue;
            }
            if !threads.iter().any(|t| t.id == m.thread_id) {
                let name = room_display_name(&m).unwrap_or_else(|| m.room_id.clone());
                threads.push(UnifiedThread {
                    id: m.thread_id.clone(),
                    protocol: ProtocolKind::Matrix,
                    account_id: m.account_id,
                    peer_id: m.room_id,
                    initials: compute_initials(&name),
                    display_name: name,
                    last_message: if m.is_invite {
                        "Room invitation — tap to accept or decline".to_string()
                    } else {
                        m.last_preview
                    },
                    last_timestamp_secs: m.last_ts.max(1),
                    unread_count: if m.is_invite { 1 } else { m.unread_count },
                    encryption: if m.encrypted {
                        thread_encryption_state(ProtocolKind::Matrix, &m.thread_id)
                    } else {
                        EncryptionState::None
                    },
                    is_group: !m.is_direct,
                    is_invite: m.is_invite,
                    can_send: m.can_send,
                    topic: m.topic,
                    typing_label: String::new(),
                    can_load_older: !m.prev_batch.is_empty(),
                });
            }
        }
        threads
    }

    fn messages_for_thread(&self, thread_id: &str) -> Vec<UnifiedMessage> {
        matrix_store().messages_for_thread(thread_id)
    }

    fn mark_thread_read(&self, thread_id: &str) {
        matrix_store().mark_thread_read(thread_id);
        let mut metas: Vec<MatrixRoomMeta> = load_json_vec(&rooms_meta_path());
        if let Some(m) = metas.iter_mut().find(|m| m.thread_id == thread_id && m.unread_count > 0 && !m.is_invite) {
            m.unread_count = 0;
            save_json_vec(&rooms_meta_path(), &metas);
        }
        let Some((_, acc_id, room_id)) = parse_thread_id(thread_id) else {
            return;
        };
        let last_ev = matrix_store()
            .messages_for_thread(thread_id)
            .iter()
            .filter(|m| m.id.starts_with('$'))
            .max_by_key(|m| m.timestamp_secs)
            .map(|m| m.id.clone())
            .or_else(|| {
                let acc = find_account(&acc_id)?;
                let sess = ensure_session(&acc).ok()?;
                let url = format!(
                    "{}/_matrix/client/v3/rooms/{}/messages?dir=b&limit=1",
                    sess.homeserver,
                    encode_path_component(&room_id)
                );
                let v: Value = http_agent()
                    .get(&url)
                    .header("Authorization", &format!("Bearer {}", sess.access_token))
                    .call()
                    .ok()?
                    .body_mut()
                    .read_json()
                    .ok()?;
                v.pointer("/chunk/0/event_id")
                    .and_then(|e| e.as_str())
                    .map(String::from)
            });
        let Some(event_id) = last_ev else {
            return;
        };
        static SENT: std::sync::Mutex<Option<HashMap<String, String>>> = std::sync::Mutex::new(None);
        {
            let mut guard = SENT.lock().unwrap_or_else(|e| e.into_inner());
            let sent = guard.get_or_insert_with(HashMap::new);
            if sent.get(thread_id) == Some(&event_id) {
                return;
            }
            sent.insert(thread_id.to_string(), event_id.clone());
        }
        if let Some(acc) = find_account(&acc_id) {
            if let Ok(sess) = ensure_session(&acc) {
                let url = format!(
                    "{}/_matrix/client/v3/rooms/{}/read_markers",
                    sess.homeserver,
                    encode_path_component(&room_id)
                );
                let res = http_agent()
                    .post(&url)
                    .header("Authorization", &format!("Bearer {}", sess.access_token))
                    .send_json(&json!({
                        "m.fully_read": event_id,
                        "m.read": event_id,
                    }));
                if let Err(e) = res {
                    eprintln!("read_markers failed for {room_id}: {e}");
                    let mut guard = SENT.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(sent) = guard.as_mut() {
                        sent.remove(thread_id);
                    }
                }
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
                return matrix_store().send_message(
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

        let agent = http_agent();
        let raw_peer = peer_id.trim();
        let resolved_room_id = if raw_peer.starts_with('#') {
            let dir_url = format!(
                "{}/_matrix/client/v3/directory/room/{}",
                sess.homeserver,
                raw_peer.replace('#', "%23").replace(':', "%3A")
            );
            let dir_resp = agent
                .get(&dir_url)
                .header("Authorization", &format!("Bearer {}", sess.access_token))
                .call()
                .map_err(|e| format!("Room alias lookup failed: {e}"))?;
            let dv = parse_matrix_response(dir_resp, "Room alias lookup")?;
            dv["room_id"]
                .as_str()
                .unwrap_or(raw_peer)
                .to_string()
        } else {
            raw_peer.to_string()
        };
        let room_id = resolved_room_id.as_str();
        let tid = make_thread_id(ProtocolKind::Matrix, &sess.account_id, room_id);
        let is_encrypted = load_json_vec::<MatrixRoomMeta>(&rooms_meta_path())
            .into_iter()
            .find(|m| m.thread_id == tid)
            .is_some_and(|m| m.encrypted);

        let mut uploaded_mxc = String::new();
        let mut local_sent_img = String::new();
        let mut content = if let Some(path) = attachment_path.filter(|p| !p.trim().is_empty()) {
            let bytes = fs::read(path).map_err(|e| format!("Attachment read failed: {e}"))?;
            let fname = std::path::Path::new(path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file");
            let ext_lower = std::path::Path::new(path)
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let (is_img, mime) = match ext_lower.as_str() {
                "png" => (true, "image/png"),
                "jpg" | "jpeg" => (true, "image/jpeg"),
                "gif" => (true, "image/gif"),
                "webp" => (true, "image/webp"),
                _ => (false, "application/octet-stream"),
            };
            if is_img {
                local_sent_img = path.to_string();
            }
            let msgtype = if is_img { "m.image" } else { "m.file" };
            let (upload_bytes, enc_file_meta) = if is_encrypted {
                let (ct, meta) = encrypt_file_bytes(&bytes);
                (ct, Some(meta))
            } else {
                (bytes.clone(), None)
            };
            let up_ctype = if is_encrypted {
                "application/octet-stream"
            } else {
                mime
            };
            let up_url = format!(
                "{}/_matrix/media/v3/upload?filename={}",
                sess.homeserver,
                encode_path_component(fname)
            );
            let mut up_resp = agent
                .post(&up_url)
                .header("Authorization", &format!("Bearer {}", sess.access_token))
                .header("Content-Type", up_ctype)
                .send(upload_bytes.as_slice())
                .map_err(|e| format!("Matrix media upload failed: {e}"))?;
            let up_json: Value = up_resp
                .body_mut()
                .read_json()
                .map_err(|e| format!("Matrix upload parse error: {e}"))?;
            let mxc = up_json["content_uri"]
                .as_str()
                .ok_or_else(|| "Matrix upload missing content_uri".to_string())?;
            uploaded_mxc = mxc.to_string();
            if let Some(mut file_obj) = enc_file_meta {
                file_obj["url"] = json!(mxc);
                json!({
                    "msgtype": msgtype,
                    "body": if text.trim().is_empty() { fname } else { text.trim() },
                    "filename": fname,
                    "file": file_obj,
                    "info": {
                        "mimetype": mime,
                        "size": bytes.len()
                    }
                })
            } else {
                json!({
                    "msgtype": msgtype,
                    "body": if text.trim().is_empty() { fname } else { text.trim() },
                    "filename": fname,
                    "url": mxc,
                    "info": {
                        "mimetype": mime,
                        "size": bytes.len()
                    }
                })
            }
        } else {
            let trimmed = text.trim();
            if let Some(html) = markdown_to_matrix_html(trimmed) {
                json!({
                    "msgtype": "m.text",
                    "body": trimmed,
                    "format": "org.matrix.custom.html",
                    "formatted_body": html,
                })
            } else {
                json!({
                    "msgtype": "m.text",
                    "body": trimmed,
                })
            }
        };

        if let Some(rid) = reply_to_id.filter(|r| !r.is_empty()) {
            content["m.relates_to"] = json!({
                "m.in_reply_to": { "event_id": rid }
            });
        }

        let txn = Uuid::new_v4().to_string();
        let (event_type, send_payload) = if is_encrypted {
            let enc = matrix_crypto::encrypt_room_event(
                &agent,
                &sess.homeserver,
                &sess.account_id,
                &sess.user_id,
                &sess.device_id,
                &sess.access_token,
                room_id,
                "m.room.message",
                &content,
            )?;
            ("m.room.encrypted", enc)
        } else {
            ("m.room.message", content)
        };

        let send_url = format!(
            "{}/_matrix/client/v3/rooms/{}/send/{}/{}",
            sess.homeserver,
            encode_path_component(room_id),
            event_type,
            txn
        );
        let resp = agent
            .put(&send_url)
            .header("Authorization", &format!("Bearer {}", sess.access_token))
            .send_json(&send_payload)
            .map_err(|e| format!("Matrix send failed: {e}"))?;
        let resp_json = parse_matrix_response(resp, "Matrix send")?;
        let ev_id = resp_json["event_id"].as_str().unwrap_or(&txn).to_string();

        let mut connected_acc = account.clone();
        connected_acc.connected = true;
        let mut msg = matrix_store().send_message(
            &connected_acc,
            peer_id,
            text,
            reply_to_id,
            reply_preview,
            attachment_path,
            "Matrix",
        )?;
        let mut all = matrix_store().load();
        if let Some(last) = all.iter_mut().find(|m| m.id == msg.id) {
            last.id = ev_id.clone();
            if !uploaded_mxc.is_empty() {
                last.attachment_url = uploaded_mxc.clone();
            }
            if !local_sent_img.is_empty() {
                last.local_image_path = local_sent_img.clone();
            }
            msg.id = ev_id;
            msg.attachment_url = uploaded_mxc;
            msg.local_image_path = local_sent_img;
            matrix_store().save(&all);
        }
        Ok(msg)
    }

    fn edit_message(&self, thread_id: &str, msg_id: &str, new_text: &str) -> Result<(), String> {
        matrix_store().edit_message(thread_id, msg_id, new_text)?;
        if let Some((_, acc_id, room_id)) = parse_thread_id(thread_id) {
            if let Some(acc) = find_account(&acc_id) {
                let sess = ensure_session(&acc)?;
                let txn = Uuid::new_v4().to_string();
                let url = format!(
                    "{}/_matrix/client/v3/rooms/{}/send/m.room.message/{}",
                    sess.homeserver, room_id, txn
                );
                let body = json!({
                    "msgtype": "m.text",
                    "body": format!("* {}", new_text.trim()),
                    "m.new_content": { "msgtype": "m.text", "body": new_text.trim() },
                    "m.relates_to": { "rel_type": "m.replace", "event_id": msg_id }
                });
                http_agent()
                    .put(&url)
                    .header("Authorization", &format!("Bearer {}", sess.access_token))
                    .send_json(&body)
                    .map_err(|e| format!("Matrix edit failed: {e}"))?;
            }
        }
        Ok(())
    }

    fn toggle_reaction(&self, thread_id: &str, msg_id: &str, emoji: &str) {
        matrix_store().toggle_reaction(thread_id, msg_id, emoji);
        if let Some((_, acc_id, room_id)) = parse_thread_id(thread_id) {
            if let Some(acc) = find_account(&acc_id) {
                if let Ok(sess) = ensure_session(&acc) {
                    let txn = Uuid::new_v4().to_string();
                    let url = format!(
                        "{}/_matrix/client/v3/rooms/{}/send/m.reaction/{}",
                        sess.homeserver, room_id, txn
                    );
                    let _ = http_agent()
                        .put(&url)
                        .header("Authorization", &format!("Bearer {}", sess.access_token))
                        .send_json(&json!({
                            "m.relates_to": {
                                "rel_type": "m.annotation",
                                "event_id": msg_id,
                                "key": emoji
                            }
                        }));
                }
            }
        }
    }

    fn delete_message(&self, thread_id: &str, msg_id: &str) {
        matrix_store().delete_message(thread_id, msg_id);
        if let Some((_, acc_id, room_id)) = parse_thread_id(thread_id) {
            if let Some(acc) = find_account(&acc_id) {
                if let Ok(sess) = ensure_session(&acc) {
                    let txn = Uuid::new_v4().to_string();
                    let url = format!(
                        "{}/_matrix/client/v3/rooms/{}/redact/{}/{}",
                        sess.homeserver, room_id, msg_id, txn
                    );
                    let _ = http_agent()
                        .put(&url)
                        .header("Authorization", &format!("Bearer {}", sess.access_token))
                        .send_json(&json!({}));
                }
            }
        }
    }

    fn delete_thread(&self, thread_id: &str) {
        matrix_store().delete_thread(thread_id);
        if let Some((_, acc_id, room_id)) = parse_thread_id(thread_id) {
            if let Some(acc) = find_account(&acc_id) {
                if let Ok(sess) = ensure_session(&acc) {
                    let url = format!(
                        "{}/_matrix/client/v3/rooms/{}/leave",
                        sess.homeserver, room_id
                    );
                    let _ = http_agent()
                        .post(&url)
                        .header("Authorization", &format!("Bearer {}", sess.access_token))
                        .send_json(&json!({}));
                }
            }
        }
        let mut metas: Vec<MatrixRoomMeta> = load_json_vec(&rooms_meta_path());
        metas.retain(|m| m.thread_id != thread_id);
        save_json_vec(&rooms_meta_path(), &metas);
    }
}

/// Ask all verified own devices for `m.megolm_backup.v1` via `m.secret.request`.
pub fn request_backup_from_verified_devices(account_id: &str) -> usize {
    let Some(acc) = find_account(account_id).or_else(find_any_matrix_account) else {
        return 0;
    };
    let Ok(sess) = ensure_session(&acc) else {
        return 0;
    };
    let devs = crate::protocols::list_devices_for_thread(&format!("matrix-own:{}", sess.account_id));
    let agent = http_agent();
    let mut sent = 0usize;
    for d in &devs {
        if d.verified && d.device_id != sess.device_id {
            matrix_crypto::request_backup_secret(
                &agent,
                &sess.homeserver,
                &sess.user_id,
                &sess.device_id,
                &sess.access_token,
                &d.device_id,
            );
            sent += 1;
        }
    }
    if sent == 0 {
        matrix_crypto::request_backup_secret(
            &agent,
            &sess.homeserver,
            &sess.user_id,
            &sess.device_id,
            &sess.access_token,
            "*",
        );
        sent = 1;
    }
    sent
}

static FAILED_EVENT_FETCHES: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
    std::sync::OnceLock::new();

pub fn read_receipts_for_thread(thread_id: &str) -> HashMap<String, Vec<String>> {
    let metas: Vec<MatrixRoomMeta> = load_json_vec(&rooms_meta_path());
    let mut by_event: HashMap<String, Vec<String>> = HashMap::new();
    if let Some(m) = metas.iter().find(|m| m.thread_id == thread_id) {
        for (uid, ev_id) in &m.read_receipts {
            by_event.entry(ev_id.clone()).or_default().push(uid.clone());
        }
    }
    by_event
}

/// Re-attempt Megolm decryption on cached messages that previously lacked a room key.
pub fn redecrypt_waiting_messages(account_id: &str) -> usize {
    let store = matrix_store();
    let mut msgs = store.load();
    let mut decrypted_count = 0usize;
    let mut store_dirty = false;
    let sess_opt = find_account(account_id)
        .or_else(find_any_matrix_account)
        .and_then(|a| ensure_session(&a).ok());
    let agent = http_agent();

    let mut decrypted_indices: Vec<usize> = Vec::new();

    for (idx, m) in msgs.iter_mut().enumerate() {
        if m.account_id != account_id {
            continue;
        }
        if m.raw_encrypted_json.is_empty()
            && m.text.starts_with("[Encrypted Megolm event")
        {
            let already_failed = FAILED_EVENT_FETCHES
                .get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()))
                .lock()
                .map(|s| s.contains(&m.id))
                .unwrap_or(false);
            if !already_failed {
                if let Some(ref sess) = sess_opt {
                    let url = format!(
                        "{}/_matrix/client/v3/rooms/{}/event/{}",
                        sess.homeserver,
                        encode_path_component(&m.peer_id),
                        encode_path_component(&m.id)
                    );
                    let mut fetched = false;
                    if let Ok(resp) = agent
                        .get(&url)
                        .header("Authorization", &format!("Bearer {}", sess.access_token))
                        .call()
                    {
                        if let Ok(ev) = parse_matrix_response(resp, "Fetch encrypted event") {
                            if ev["type"].as_str() == Some("m.room.encrypted") {
                                if let Ok(raw) = serde_json::to_string(&ev["content"]) {
                                    m.raw_encrypted_json = raw;
                                    store_dirty = true;
                                    fetched = true;
                                }
                            }
                        }
                    }
                    if !fetched {
                        if let Ok(mut s) = FAILED_EVENT_FETCHES
                            .get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()))
                            .lock()
                        {
                            s.insert(m.id.clone());
                        }
                    }
                }
            }
        }
        if m.raw_encrypted_json.is_empty() {
            continue;
        }
        let Ok(content) = serde_json::from_str::<Value>(&m.raw_encrypted_json) else {
            continue;
        };
        let Some(dec) = matrix_crypto::decrypt_room_event(account_id, &m.peer_id, &content) else {
            continue;
        };

        let dec_content = &dec["content"];
        m.text = dec_content["body"].as_str().unwrap_or("").to_string();
        let msgtype = dec_content["msgtype"].as_str().unwrap_or("");
        if matches!(msgtype, "m.file" | "m.image" | "m.audio" | "m.video") {
            m.attachment_name = dec_content["filename"]
                .as_str()
                .or_else(|| dec_content["body"].as_str())
                .unwrap_or("attachment")
                .to_string();
            m.attachment_url = dec_content["url"]
                .as_str()
                .or_else(|| dec_content.pointer("/file/url").and_then(|s| s.as_str()))
                .unwrap_or("")
                .to_string();
            if msgtype == "m.image" && !m.attachment_url.is_empty() {
                if let Some(ref sess) = sess_opt {
                    let enc_file = dec_content.get("file").filter(|f| f.is_object());
                    m.local_image_path = cache_media_image(
                        &sess.homeserver,
                        &sess.access_token,
                        &m.attachment_url,
                        enc_file,
                        &m.id,
                    );
                }
            }
        }
        m.reply_to_id = dec_content
            .pointer("/m.relates_to/m.in_reply_to/event_id")
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .to_string();
        m.encryption = thread_encryption_state(ProtocolKind::Matrix, &m.thread_id);
        m.raw_encrypted_json.clear();
        decrypted_count += 1;
        store_dirty = true;
        decrypted_indices.push(idx);
    }

    for idx in decrypted_indices {
        let rid = msgs[idx].reply_to_id.clone();
        if !rid.is_empty() {
            let txt = msgs[idx].text.clone();
            let (preview, clean_body) = resolve_reply_quote(&msgs, &rid, &txt);
            msgs[idx].reply_preview = preview;
            msgs[idx].text = clean_body;
        }
    }

    if store_dirty {
        store.save(&msgs);
    }
    decrypted_count
}

/// Download and decrypt any missing `local_image_path` thumbnails for image messages in `thread_id`.
pub fn backfill_thread_images(thread_id: &str) -> usize {
    let Some((ProtocolKind::Matrix, acc_id, room_id)) = parse_thread_id(thread_id) else {
        return 0;
    };
    let Some(acc) = find_account(&acc_id).or_else(find_any_matrix_account) else {
        return 0;
    };
    let Ok(sess) = ensure_session(&acc) else {
        return 0;
    };
    let store = matrix_store();
    let mut msgs = store.load();
    let mut updated = 0usize;
    let agent = http_agent();

    for m in msgs.iter_mut() {
        if m.thread_id != thread_id || !m.local_image_path.is_empty() || m.attachment_url.is_empty()
        {
            continue;
        }
        let ext = std::path::Path::new(&m.attachment_name)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp") {
            continue;
        }
        // Try unencrypted download first, then fetch event for EncryptedFile metadata if needed.
        let mut local = cache_media_image(
            &sess.homeserver,
            &sess.access_token,
            &m.attachment_url,
            None,
            &m.id,
        );
        if local.is_empty() || std::fs::read(&local).map(|b| detect_image_ext(&b)).is_err() {
            let ev_url = format!(
                "{}/_matrix/client/v3/rooms/{}/event/{}",
                sess.homeserver,
                encode_path_component(&room_id),
                encode_path_component(&m.id)
            );
            if let Ok(resp) = agent
                .get(&ev_url)
                .header("Authorization", &format!("Bearer {}", sess.access_token))
                .call()
            {
                if let Ok(ev) = parse_matrix_response(resp, "Fetch image event") {
                    let content = if ev["type"].as_str() == Some("m.room.encrypted") {
                        matrix_crypto::decrypt_room_event(&sess.account_id, &room_id, &ev["content"])
                            .map(|d| d["content"].clone())
                            .unwrap_or(Value::Null)
                    } else {
                        ev["content"].clone()
                    };
                    if let Some(enc_file) = content.get("file").filter(|f| f.is_object()) {
                        let _ = std::fs::remove_file(&local);
                        local = cache_media_image(
                            &sess.homeserver,
                            &sess.access_token,
                            &m.attachment_url,
                            Some(enc_file),
                            &m.id,
                        );
                    }
                }
            }
        }
        if !local.is_empty() {
            m.local_image_path = local;
            updated += 1;
        }
    }
    if updated > 0 {
        store.save(&msgs);
    }
    updated
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn format_inline_markdown(line: &str) -> (String, bool) {
    let mut out = String::new();
    let mut changed = false;
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        if i + 1 < chars.len() && chars[i] == '*' && chars[i + 1] == '*' {
            if let Some(end) = (i + 2..chars.len().saturating_sub(1))
                .find(|&j| chars[j] == '*' && chars[j + 1] == '*')
            {
                let inner: String = chars[i + 2..end].iter().collect();
                out.push_str("<strong>");
                out.push_str(&escape_html(&inner));
                out.push_str("</strong>");
                i = end + 2;
                changed = true;
                continue;
            }
        }
        if chars[i] == '*' {
            if let Some(end) = (i + 1..chars.len()).find(|&j| chars[j] == '*') {
                let inner: String = chars[i + 1..end].iter().collect();
                if !inner.is_empty() {
                    out.push_str("<em>");
                    out.push_str(&escape_html(&inner));
                    out.push_str("</em>");
                    i = end + 1;
                    changed = true;
                    continue;
                }
            }
        }
        if chars[i] == '`' {
            if let Some(end) = (i + 1..chars.len()).find(|&j| chars[j] == '`') {
                let inner: String = chars[i + 1..end].iter().collect();
                out.push_str("<code>");
                out.push_str(&escape_html(&inner));
                out.push_str("</code>");
                i = end + 1;
                changed = true;
                continue;
            }
        }
        match chars[i] {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c => out.push(c),
        }
        i += 1;
    }
    (out, changed)
}

fn markdown_to_matrix_html(body: &str) -> Option<String> {
    let mut out = String::new();
    let mut has_md = false;
    let mut in_quote = false;
    for (idx, line) in body.lines().enumerate() {
        if line.starts_with("> ") || line == ">" {
            has_md = true;
            if !in_quote {
                out.push_str("<blockquote><p>");
                in_quote = true;
            } else {
                out.push_str("<br/>");
            }
            let (html_line, _) = format_inline_markdown(line.strip_prefix("> ").unwrap_or(""));
            out.push_str(&html_line);
        } else {
            if in_quote {
                out.push_str("</p></blockquote>");
                in_quote = false;
                if line.trim().is_empty() {
                    continue;
                }
            } else if idx > 0 {
                out.push_str("<br/>");
            }
            let (html_line, line_md) = format_inline_markdown(line);
            has_md |= line_md;
            out.push_str(&html_line);
        }
    }
    if in_quote {
        out.push_str("</p></blockquote>");
    }
    has_md.then_some(out)
}

#[cfg(test)]
mod poll_tests {
    use super::*;

    fn poll_msg() -> UnifiedMessage {
        let content = json!({ "m.poll": {
            "question": { "m.text": "Lunch?" },
            "max_selections": 1,
            "answers": [{ "m.id": "a", "m.text": "Pizza" }, { "m.id": "b", "m.text": "Sushi" }]
        }});
        let mut m = serde_json::from_value::<UnifiedMessage>(json!({
            "id": "$p", "thread_id": "t", "protocol": "matrix", "account_id": "a",
            "peer_id": "r", "text": "Lunch?", "outgoing": false, "timestamp_secs": 1
        }))
        .expect("message");
        m.poll_json = parse_poll_start(&content, "@alice:x", "@me:x");
        m
    }

    #[test]
    fn votes_tally_and_latest_wins() {
        let mut m = poll_msg();
        assert!(poll_apply_response(&mut m, "@me:x", 10, &["a".into()]));
        assert!(poll_apply_response(&mut m, "@bob:x", 11, &["b".into()]));
        assert!(poll_apply_response(&mut m, "@me:x", 12, &["b".into()]));
        assert!(!poll_apply_response(&mut m, "@me:x", 5, &["a".into()]));
        let opts = poll_options(&m.poll_json);
        assert_eq!(opts[0].2, 0);
        assert_eq!(opts[1].2, 2);
        assert!(opts[1].4);
    }

    #[test]
    fn only_creator_can_end() {
        let mut m = poll_msg();
        assert!(!poll_apply_end(&mut m, "@bob:x"));
        assert!(poll_apply_end(&mut m, "@alice:x"));
        assert!(!poll_apply_response(&mut m, "@bob:x", 20, &["a".into()]));
    }
}
