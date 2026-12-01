//! Real Matrix Olm/Megolm E2EE engine backed by `vodozemac` (pure Rust).
//! Handles device key upload, Olm 1:1 session establishment, `m.room_key` sharing/ingestion,
//! and Megolm group encryption/decryption.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use base64::Engine;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;
use vodozemac::megolm::{
    ExportedSessionKey, GroupSession, GroupSessionPickle, InboundGroupSession,
    InboundGroupSessionPickle, MegolmMessage, SessionConfig as MegolmConfig, SessionKey,
};
use vodozemac::olm::{
    Account, AccountPickle, OlmMessage, Session, SessionConfig as OlmConfig, SessionPickle,
};
use vodozemac::sas::Sas;
use vodozemac::{Curve25519PublicKey, Ed25519Signature};

use crate::protocols::messaging_dir;

#[derive(Serialize, Deserialize)]
struct CryptoStateFile {
    account: Option<AccountPickle>,
    #[serde(default)]
    olm_sessions: HashMap<String, Vec<SessionPickle>>,
    #[serde(default)]
    inbound_megolm: HashMap<String, InboundGroupSessionPickle>,
    #[serde(default)]
    outbound_megolm: HashMap<String, GroupSessionPickle>,
    #[serde(default)]
    keys_uploaded: bool,
}

fn crypto_path(account_id: &str) -> PathBuf {
    let safe: String = account_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    messaging_dir().join(format!("matrix_crypto_{safe}.json"))
}

fn load_or_init(account_id: &str) -> CryptoStateFile {
    let path = crypto_path(account_id);
    if let Ok(raw) = fs::read_to_string(&path) {
        if let Ok(state) = serde_json::from_str::<CryptoStateFile>(&raw) {
            return state;
        }
    }
    CryptoStateFile {
        account: Some(Account::new().pickle()),
        olm_sessions: HashMap::new(),
        inbound_megolm: HashMap::new(),
        outbound_megolm: HashMap::new(),
        keys_uploaded: false,
    }
}

fn take_account(state: &mut CryptoStateFile) -> Account {
    state
        .account
        .take()
        .map(Account::from_pickle)
        .unwrap_or_else(Account::new)
}

fn save_state(account_id: &str, state: &CryptoStateFile) {
    if let Ok(mut g) = pickle_cache().lock() {
        g.remove(account_id);
    }
    // New keys may now decrypt events cached as undecryptable.
    if let Ok(mut g) = megolm_cache().lock() {
        let prefix = format!("{account_id}|");
        g.retain(|k, v| !(v.is_none() && k.starts_with(&prefix)));
    }
    let path = crypto_path(account_id);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string(state) {
        let _ = fs::write(&path, json);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
        }
    }
}

/// Canonical JSON serialization per Matrix specification (sorted object keys, no whitespace).
pub(crate) fn canonical_json(val: &Value) -> String {
    match val {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys
                .into_iter()
                .map(|k| {
                    let ks = serde_json::to_string(k).unwrap_or_default();
                    format!("{ks}:{}", canonical_json(&map[k]))
                })
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Array(arr) => {
            let parts: Vec<String> = arr.iter().map(canonical_json).collect();
            format!("[{}]", parts.join(","))
        }
        _ => serde_json::to_string(val).unwrap_or_default(),
    }
}

fn sign_matrix_json(account: &Account, user_id: &str, device_id: &str, mut val: Value) -> Value {
    if let Some(obj) = val.as_object_mut() {
        obj.remove("signatures");
        obj.remove("unsigned");
    }
    let canon = canonical_json(&val);
    let sig: Ed25519Signature = account.sign(canon.as_bytes());
    let key_id = format!("ed25519:{device_id}");
    if let Some(obj) = val.as_object_mut() {
        obj.insert(
            "signatures".to_string(),
            json!({ user_id: { key_id: sig.to_base64() } }),
        );
    }
    val
}

pub fn ensure_keys_uploaded(
    agent: &ureq::Agent,
    homeserver: &str,
    account_id: &str,
    user_id: &str,
    device_id: &str,
    access_token: &str,
) {
    let mut state = load_or_init(account_id);
    if state.keys_uploaded {
        return;
    }
    let mut account = take_account(&mut state);
    account.generate_one_time_keys(25);

    let curve_key = account.curve25519_key().to_base64();
    let ed_key = account.ed25519_key().to_base64();
    let device_keys = sign_matrix_json(
        &account,
        user_id,
        device_id,
        json!({
            "user_id": user_id,
            "device_id": device_id,
            "algorithms": [
                "m.olm.v1.curve25519-aes-sha2",
                "m.megolm.v1.aes-sha2"
            ],
            "keys": {
                format!("curve25519:{device_id}"): curve_key,
                format!("ed25519:{device_id}"): ed_key,
            }
        }),
    );

    let mut one_time_keys = serde_json::Map::new();
    for (key_id, key) in account.one_time_keys() {
        let signed = sign_matrix_json(
            &account,
            user_id,
            device_id,
            json!({ "key": key.to_base64() }),
        );
        one_time_keys.insert(format!("signed_curve25519:{}", key_id.to_base64()), signed);
    }

    let url = format!("{homeserver}/_matrix/client/v3/keys/upload");
    match agent
        .post(&url)
        .header("Authorization", &format!("Bearer {access_token}"))
        .send_json(&json!({
            "device_keys": device_keys,
            "one_time_keys": one_time_keys,
        }))
    {
        Ok(mut resp) => {
            let status = resp.status().as_u16();
            if status < 400 {
                account.mark_keys_as_published();
                state.keys_uploaded = true;
            } else {
                let body = resp.body_mut().read_to_string().unwrap_or_default();
                eprintln!("Matrix /keys/upload HTTP {status}: {body}");
            }
        }
        Err(e) => {
            eprintln!("Matrix /keys/upload error: {e}");
        }
    }
    state.account = Some(account.pickle());
    save_state(account_id, &state);
}

pub fn process_to_device_events(account_id: &str, events: &[Value]) -> Option<String> {
    if events.is_empty() {
        return None;
    }
    let mut state = load_or_init(account_id);
    let mut account = take_account(&mut state);
    let my_curve = account.curve25519_key().to_base64();
    let mut dirty = false;
    let mut received_backup_secret: Option<String> = None;

    for ev in events {
        if ev["type"]
            .as_str()
            .is_some_and(|t| t.starts_with("m.key.verification."))
        {
            crate::protocols::matrix::verification::handle_verification_to_device(account_id, ev);
            continue;
        }
        if ev["type"].as_str() != Some("m.room.encrypted") {
            continue;
        }
        if ev.pointer("/content/algorithm").and_then(|s| s.as_str())
            != Some("m.olm.v1.curve25519-aes-sha2")
        {
            continue;
        }
        let Some(sender_key_b64) = ev.pointer("/content/sender_key").and_then(|s| s.as_str())
        else {
            continue;
        };
        let Ok(sender_curve) = Curve25519PublicKey::from_base64(sender_key_b64) else {
            continue;
        };
        let Some(cipher_entry) = ev
            .get("content")
            .and_then(|c| c.get("ciphertext"))
            .and_then(|ct| ct.get(&my_curve))
        else {
            eprintln!("Matrix to_device olm: no ciphertext for our curve key {my_curve}");
            continue;
        };
        let msg_type = cipher_entry["type"].as_u64().unwrap_or(99) as usize;
        let Some(body) = cipher_entry["body"].as_str() else {
            continue;
        };
        let Ok(body_bytes) = base64::engine::general_purpose::STANDARD
            .decode(body.trim())
            .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(body.trim()))
        else {
            eprintln!("Matrix to_device olm: invalid base64 body");
            continue;
        };
        let Ok(olm_msg) = OlmMessage::from_parts(msg_type, &body_bytes) else {
            eprintln!("Matrix to_device olm: invalid OlmMessage type={msg_type}");
            continue;
        };

        let mut plaintext: Option<String> = None;
        if let Some(pickles) = state.olm_sessions.remove(sender_key_b64) {
            let mut updated = Vec::with_capacity(pickles.len());
            for sp in pickles {
                let mut sess = Session::from_pickle(sp);
                if plaintext.is_none() {
                    if let Ok(pt) = sess.decrypt(&olm_msg) {
                        plaintext = String::from_utf8(pt).ok();
                        dirty = true;
                    }
                }
                updated.push(sess.pickle());
            }
            state
                .olm_sessions
                .insert(sender_key_b64.to_string(), updated);
        }

        if plaintext.is_none() {
            if let OlmMessage::PreKey(pre_key) = &olm_msg {
                match account.create_inbound_session(OlmConfig::version_1(), sender_curve, pre_key) {
                    Ok(res) => {
                        plaintext = String::from_utf8(res.plaintext).ok();
                        state
                            .olm_sessions
                            .entry(sender_key_b64.to_string())
                            .or_default()
                            .push(res.session.pickle());
                        dirty = true;
                    }
                    Err(e) => {
                        eprintln!("Matrix to_device olm PreKey inbound failed: {e:?}");
                    }
                }
            } else {
                eprintln!("Matrix to_device olm Normal message failed to decrypt");
            }
        }

        if let Some(pt_json) = plaintext {
            if let Ok(inner) = serde_json::from_str::<Value>(&pt_json) {
                let inner_type = inner["type"].as_str().unwrap_or("");
                eprintln!("Matrix to_device decrypted inner_type={inner_type}");
                if inner_type == "m.room_key" || inner_type == "m.forwarded_room_key" {
                    let room_id = inner.pointer("/content/room_id").and_then(|s| s.as_str());
                    let sess_id = inner.pointer("/content/session_id").and_then(|s| s.as_str());
                    let sess_key_b64 = inner
                        .pointer("/content/session_key")
                        .and_then(|s| s.as_str());
                    if let (Some(rid), Some(sid), Some(sk_b64)) = (room_id, sess_id, sess_key_b64) {
                        let igs = if inner_type == "m.forwarded_room_key" {
                            ExportedSessionKey::from_base64(sk_b64)
                                .ok()
                                .map(|esk| InboundGroupSession::import(&esk, MegolmConfig::version_1()))
                                .or_else(|| {
                                    SessionKey::from_base64(sk_b64)
                                        .ok()
                                        .map(|sk| InboundGroupSession::new(&sk, MegolmConfig::version_1()))
                                })
                        } else {
                            SessionKey::from_base64(sk_b64)
                                .ok()
                                .map(|sk| InboundGroupSession::new(&sk, MegolmConfig::version_1()))
                                .or_else(|| {
                                    ExportedSessionKey::from_base64(sk_b64)
                                        .ok()
                                        .map(|esk| InboundGroupSession::import(&esk, MegolmConfig::version_1()))
                                })
                        };
                        if let Some(new_igs) = igs {
                            let map_key = format!("{rid}|{sid}");
                            let new_idx = new_igs.first_known_index();
                            if let Some(existing_pickle) = state.inbound_megolm.remove(&map_key) {
                                let existing = InboundGroupSession::from_pickle(existing_pickle);
                                if new_idx < existing.first_known_index() {
                                    state.inbound_megolm.insert(map_key.clone(), new_igs.pickle());
                                    dirty = true;
                                    evict_inbound_megolm_cache(account_id, &map_key);
                                } else {
                                    state.inbound_megolm.insert(map_key, existing.pickle());
                                }
                            } else {
                                state.inbound_megolm.insert(map_key.clone(), new_igs.pickle());
                                dirty = true;
                                evict_inbound_megolm_cache(account_id, &map_key);
                            }
                        }
                    }
                } else if inner_type == "m.secret.send" {
                    eprintln!("Matrix to_device decrypted: m.secret.send");
                    if let Some(secret) = inner.pointer("/content/secret").and_then(|s| s.as_str()) {
                        if !secret.is_empty() {
                            received_backup_secret = Some(secret.to_string());
                        }
                    }
                }
            }
        }
    }

    state.account = Some(account.pickle());
    if dirty {
        save_state(account_id, &state);
    }
    received_backup_secret
}

static INBOUND_MEGOLM_CACHE: std::sync::OnceLock<
    std::sync::Mutex<HashMap<String, Option<InboundGroupSession>>>,
> = std::sync::OnceLock::new();

fn megolm_cache() -> &'static std::sync::Mutex<HashMap<String, Option<InboundGroupSession>>> {
    INBOUND_MEGOLM_CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

// Parsed inbound pickles per account; dropped whenever the state file is rewritten.
static INBOUND_PICKLE_CACHE: std::sync::OnceLock<
    std::sync::Mutex<HashMap<String, HashMap<String, InboundGroupSessionPickle>>>,
> = std::sync::OnceLock::new();

fn pickle_cache(
) -> &'static std::sync::Mutex<HashMap<String, HashMap<String, InboundGroupSessionPickle>>> {
    INBOUND_PICKLE_CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

fn evict_inbound_megolm_cache(account_id: &str, room_sid: &str) {
    let full_key = format!("{account_id}|{room_sid}");
    if let Ok(mut guard) = megolm_cache().lock() {
        guard.remove(&full_key);
    }
}

pub fn decrypt_room_event(account_id: &str, room_id: &str, content: &Value) -> Option<Value> {
    if content["algorithm"].as_str() != Some("m.megolm.v1.aes-sha2") {
        return None;
    }
    let sid = content["session_id"].as_str()?;
    let ct = content["ciphertext"].as_str()?;
    let msg = MegolmMessage::from_base64(ct).ok()?;

    let full_key = format!("{account_id}|{room_id}|{sid}");
    let mut guard = megolm_cache().lock().unwrap_or_else(|e| e.into_inner());
    if !guard.contains_key(&full_key) {
        let key = format!("{room_id}|{sid}");
        let mut pickles = pickle_cache().lock().unwrap_or_else(|e| e.into_inner());
        let map = pickles
            .entry(account_id.to_string())
            .or_insert_with(|| load_or_init(account_id).inbound_megolm);
        let session = map.remove(&key).map(InboundGroupSession::from_pickle);
        guard.insert(full_key.clone(), session);
    }
    let igs = guard.get_mut(&full_key).and_then(|opt| opt.as_mut())?;
    let ok = igs.decrypt(&msg).ok()?;
    serde_json::from_slice(&ok.plaintext).ok()
}

#[allow(clippy::too_many_arguments)]
pub fn encrypt_room_event(
    agent: &ureq::Agent,
    homeserver: &str,
    account_id: &str,
    user_id: &str,
    device_id: &str,
    access_token: &str,
    room_id: &str,
    event_type: &str,
    inner_content: &Value,
) -> Result<Value, String> {
    let mut state = load_or_init(account_id);
    let account = take_account(&mut state);
    let sender_key = account.curve25519_key().to_base64();

    let (mut gs, need_share) = if let Some(p) = state.outbound_megolm.remove(room_id) {
        (GroupSession::from_pickle(p), false)
    } else {
        (GroupSession::new(MegolmConfig::version_1()), true)
    };

    if need_share {
        let igs = InboundGroupSession::from(&gs);
        state.inbound_megolm.insert(
            format!("{room_id}|{}", gs.session_id()),
            igs.pickle(),
        );
        share_room_key_with_members(
            agent,
            homeserver,
            user_id,
            device_id,
            access_token,
            room_id,
            &gs,
            &account,
            &mut state,
        );
    }

    let payload = json!({
        "type": event_type,
        "content": inner_content,
        "room_id": room_id,
    });
    let ct = gs.encrypt(payload.to_string().as_bytes());
    let sid = gs.session_id().to_string();
    state.outbound_megolm.insert(room_id.to_string(), gs.pickle());
    state.account = Some(account.pickle());
    save_state(account_id, &state);

    let mut out = json!({
        "algorithm": "m.megolm.v1.aes-sha2",
        "sender_key": sender_key,
        "ciphertext": ct.to_base64(),
        "session_id": sid,
        "device_id": device_id,
    });
    if let Some(rel) = inner_content.get("m.relates_to") {
        out["m.relates_to"] = rel.clone();
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn share_room_key_with_members(
    agent: &ureq::Agent,
    homeserver: &str,
    user_id: &str,
    device_id: &str,
    access_token: &str,
    room_id: &str,
    gs: &GroupSession,
    account: &Account,
    state: &mut CryptoStateFile,
) {
    let members_url = format!("{homeserver}/_matrix/client/v3/rooms/{room_id}/joined_members");
    let Ok(mut m_resp) = agent
        .get(&members_url)
        .header("Authorization", &format!("Bearer {access_token}"))
        .call()
    else {
        return;
    };
    let Ok(mv) = m_resp.body_mut().read_json::<Value>() else {
        return;
    };
    let Some(joined) = mv["joined"].as_object() else {
        return;
    };

    let dk_req: HashMap<&str, Vec<String>> =
        joined.keys().map(|u| (u.as_str(), Vec::new())).collect();
    let keys_url = format!("{homeserver}/_matrix/client/v3/keys/query");
    let Ok(mut k_resp) = agent
        .post(&keys_url)
        .header("Authorization", &format!("Bearer {access_token}"))
        .send_json(&json!({ "device_keys": dk_req }))
    else {
        return;
    };
    let Ok(kv) = k_resp.body_mut().read_json::<Value>() else {
        return;
    };

    let mut claim_map: HashMap<String, HashMap<String, String>> = HashMap::new();
    let mut target_curve_keys: HashMap<(String, String), String> = HashMap::new();
    let mut target_ed_keys: HashMap<(String, String), String> = HashMap::new();
    if let Some(dks) = kv["device_keys"].as_object() {
        for (uid, devs) in dks {
            if let Some(dev_obj) = devs.as_object() {
                for (did, info) in dev_obj {
                    if uid == user_id && did == device_id {
                        continue;
                    }
                    let keys_obj = info.get("keys");
                    if let Some(ed) = keys_obj
                        .and_then(|k| k.get(&format!("ed25519:{did}")))
                        .and_then(|s| s.as_str())
                    {
                        target_ed_keys.insert((uid.clone(), did.clone()), ed.to_string());
                    }
                    if let Some(ck) = keys_obj
                        .and_then(|k| k.get(&format!("curve25519:{did}")))
                        .and_then(|s| s.as_str())
                    {
                        target_curve_keys.insert((uid.clone(), did.clone()), ck.to_string());
                        if !state.olm_sessions.contains_key(ck) {
                            claim_map
                                .entry(uid.clone())
                                .or_default()
                                .insert(did.clone(), "signed_curve25519".to_string());
                        }
                    }
                }
            }
        }
    }

    if !claim_map.is_empty() {
        let claim_url = format!("{homeserver}/_matrix/client/v3/keys/claim");
        if let Ok(mut c_resp) = agent
            .post(&claim_url)
            .header("Authorization", &format!("Bearer {access_token}"))
            .send_json(&json!({ "one_time_keys": claim_map }))
        {
            if let Ok(cv) = c_resp.body_mut().read_json::<Value>() {
                if let Some(otks) = cv["one_time_keys"].as_object() {
                    for (uid, devs) in otks {
                        if let Some(dev_obj) = devs.as_object() {
                            for (did, key_obj) in dev_obj {
                                let Some(ck_b64) =
                                    target_curve_keys.get(&(uid.clone(), did.clone()))
                                else {
                                    continue;
                                };
                                let Ok(id_curve) = Curve25519PublicKey::from_base64(ck_b64) else {
                                    continue;
                                };
                                if let Some(otk_b64) = key_obj
                                    .as_object()
                                    .and_then(|m| m.values().next())
                                    .and_then(|v| v["key"].as_str())
                                {
                                    if let Ok(otk_curve) = Curve25519PublicKey::from_base64(otk_b64)
                                    {
                                        if let Ok(sess) = account.create_outbound_session(
                                            OlmConfig::version_1(),
                                            id_curve,
                                            otk_curve,
                                        ) {
                                            state
                                                .olm_sessions
                                                .entry(ck_b64.clone())
                                                .or_default()
                                                .push(sess.pickle());
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let our_ed = account.ed25519_key().to_base64();
    let my_curve = account.curve25519_key().to_base64();
    let sid = gs.session_id();
    let sk_b64 = gs.session_key().to_base64();
    let mut messages: HashMap<String, HashMap<String, Value>> = HashMap::new();

    for ((uid, did), ck) in target_curve_keys {
        let Some(ed) = target_ed_keys.get(&(uid.clone(), did.clone())) else {
            continue;
        };
        let room_key_payload = json!({
            "type": "m.room_key",
            "sender": user_id,
            "sender_device": device_id,
            "recipient": uid,
            "recipient_keys": { "ed25519": ed },
            "keys": { "ed25519": our_ed },
            "content": {
                "algorithm": "m.megolm.v1.aes-sha2",
                "room_id": room_id,
                "session_id": sid,
                "session_key": sk_b64,
            }
        });
        let pt = room_key_payload.to_string();
        if let Some(mut pickles) = state.olm_sessions.remove(&ck) {
            if let Some(sp) = pickles.pop() {
                let mut sess = Session::from_pickle(sp);
                if let Ok(enc) = sess.encrypt(pt.as_bytes()) {
                    let (mtype, body) = enc.to_parts();
                    let body_b64 = base64::engine::general_purpose::STANDARD_NO_PAD.encode(&body);
                    messages.entry(uid).or_default().insert(
                        did,
                        json!({
                            "algorithm": "m.olm.v1.curve25519-aes-sha2",
                            "sender_key": my_curve,
                            "ciphertext": {
                                ck.clone(): { "type": mtype, "body": body_b64 }
                            }
                        }),
                    );
                }
                pickles.push(sess.pickle());
            }
            state.olm_sessions.insert(ck, pickles);
        }
    }

    if !messages.is_empty() {
        let txn = Uuid::new_v4();
        let td_url = format!("{homeserver}/_matrix/client/v3/sendToDevice/m.room.encrypted/{txn}");
        let _ = agent
            .put(&td_url)
            .header("Authorization", &format!("Bearer {access_token}"))
            .send_json(&json!({ "messages": messages }));
    }
}

pub fn our_ed25519_key(account_id: &str) -> String {
    let mut state = load_or_init(account_id);
    let account = take_account(&mut state);
    account.ed25519_key().to_base64()
}

pub fn sync_own_devices(
    agent: &ureq::Agent,
    homeserver: &str,
    account_id: &str,
    user_id: &str,
    my_device_id: &str,
    access_token: &str,
) {
    let mut display_names: HashMap<String, String> = HashMap::new();
    let devices_url = format!("{homeserver}/_matrix/client/v3/devices");
    if let Ok(mut dresp) = agent
        .get(&devices_url)
        .header("Authorization", &format!("Bearer {access_token}"))
        .call()
    {
        if let Ok(dv) = dresp.body_mut().read_json::<Value>() {
            if let Some(arr) = dv.get("devices").and_then(|d| d.as_array()) {
                for item in arr {
                    if let Some(did) = item["device_id"].as_str() {
                        if let Some(name) = item["display_name"].as_str() {
                            if !name.trim().is_empty() {
                                display_names.insert(did.to_string(), name.trim().to_string());
                            }
                        }
                    }
                }
            }
        }
    }

    let url = format!("{homeserver}/_matrix/client/v3/keys/query");
    let Ok(mut resp) = agent
        .post(&url)
        .header("Authorization", &format!("Bearer {access_token}"))
        .send_json(&json!({
            "device_keys": { user_id: [] }
        }))
    else {
        return;
    };
    let Ok(v) = resp.body_mut().read_json::<Value>() else {
        return;
    };
    let Some(devs) = v
        .pointer(&format!("/device_keys/{user_id}"))
        .and_then(|d| d.as_object())
    else {
        return;
    };
    let mut discovered = Vec::new();
    for (did, dinfo) in devs {
        if did == my_device_id {
            continue;
        }
        let ed = dinfo
            .pointer(&format!("/keys/ed25519:{did}"))
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .to_string();
        let label = match display_names.get(did) {
            Some(name) => format!("{name} · {did}"),
            None => format!("{user_id} ({did})"),
        };
        discovered.push(crate::protocols::DeviceIdentity {
            device_id: did.clone(),
            label,
            fingerprint: ed,
            verified: false,
        });
    }
    if !discovered.is_empty() {
        let key = format!("matrix-own:{account_id}");
        crate::protocols::merge_discovered_devices(&key, discovered);
    }
}

static KEY_REQ_CACHE: std::sync::OnceLock<std::sync::Mutex<HashMap<String, u64>>> =
    std::sync::OnceLock::new();

#[allow(clippy::too_many_arguments)]
pub fn request_room_key(
    agent: &ureq::Agent,
    homeserver: &str,
    user_id: &str,
    device_id: &str,
    access_token: &str,
    room_id: &str,
    sender_key: &str,
    session_id: &str,
) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let cache_key = format!("{room_id}|{session_id}");
    {
        let mut guard = KEY_REQ_CACHE
            .get_or_init(|| std::sync::Mutex::new(HashMap::new()))
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(&last) = guard.get(&cache_key) {
            if now.saturating_sub(last) < 60 {
                return;
            }
        }
        guard.insert(cache_key, now);
    }
    let url = format!("{homeserver}/_matrix/client/v3/sendToDevice/m.room_key_request/{}", Uuid::new_v4());
    let _ = agent
        .put(&url)
        .header("Authorization", &format!("Bearer {access_token}"))
        .send_json(&json!({
            "messages": {
                user_id: {
                    "*": {
                        "action": "request",
                        "body": {
                            "algorithm": "m.megolm.v1.aes-sha2",
                            "room_id": room_id,
                            "sender_key": sender_key,
                            "session_id": session_id
                        },
                        "request_id": Uuid::new_v4().to_string(),
                        "requesting_device_id": device_id
                    }
                }
            }
        }));
}

pub fn import_megolm_backup_sessions(
    account_id: &str,
    sessions: &[(String, String, String)],
) -> usize {
    if sessions.is_empty() {
        return 0;
    }
    let mut state = load_or_init(account_id);
    let mut imported = 0usize;
    for (room_id, session_id, session_key_b64) in sessions {
        let map_key = format!("{room_id}|{session_id}");
        if state.inbound_megolm.contains_key(&map_key) {
            continue;
        }
        if let Ok(exported) = ExportedSessionKey::from_base64(session_key_b64) {
            let igs = InboundGroupSession::import(&exported, MegolmConfig::version_1());
            state.inbound_megolm.insert(map_key.clone(), igs.pickle());
            evict_inbound_megolm_cache(account_id, &map_key);
            imported += 1;
        }
    }
    if imported > 0 {
        save_state(account_id, &state);
    }
    imported
}

/// Request `m.megolm_backup.v1` from another verified device of the same user via `m.secret.request`.
#[allow(clippy::too_many_arguments)]
pub fn request_backup_secret(
    agent: &ureq::Agent,
    homeserver: &str,
    user_id: &str,
    our_device_id: &str,
    token: &str,
    target_device_id: &str,
) {
    let url = format!(
        "{}/_matrix/client/v3/sendToDevice/m.secret.request/{}",
        homeserver.trim_end_matches('/'),
        Uuid::new_v4()
    );
    let resp = agent
        .put(&url)
        .header("Authorization", &format!("Bearer {token}"))
        .send_json(&json!({
            "messages": {
                user_id: {
                    target_device_id: {
                        "action": "request",
                        "name": "m.megolm_backup.v1",
                        "request_id": Uuid::new_v4().to_string(),
                        "requesting_device_id": our_device_id,
                    }
                }
            }
        }));
    eprintln!(
        "Matrix m.secret.request -> {target_device_id}: {}",
        resp.as_ref().map(|r| r.status().as_u16()).unwrap_or(0)
    );
}

#[allow(dead_code, clippy::too_many_arguments)]
pub fn start_sas_verification(
    agent: &ureq::Agent,
    homeserver: &str,
    user_id: &str,
    device_id: &str,
    access_token: &str,
    target_user_id: &str,
    target_device_id: &str,
) -> Result<String, String> {
    let sas = Sas::new();
    let pub_key = sas.public_key().to_base64();
    let txn_id = Uuid::new_v4().to_string();

    let req_url = format!(
        "{homeserver}/_matrix/client/v3/sendToDevice/m.key.verification.request/{}",
        Uuid::new_v4()
    );
    let _ = agent
        .put(&req_url)
        .header("Authorization", &format!("Bearer {access_token}"))
        .send_json(&json!({
            "messages": {
                target_user_id: {
                    target_device_id: {
                        "from_device": device_id,
                        "transaction_id": txn_id,
                        "methods": ["m.sas.v1"],
                        "timestamp": crate::platform::now_epoch_secs() * 1000
                    }
                }
            }
        }));

    let start_url = format!(
        "{homeserver}/_matrix/client/v3/sendToDevice/m.key.verification.start/{}",
        Uuid::new_v4()
    );
    let start_body = json!({
        "messages": {
            target_user_id: {
                target_device_id: {
                    "from_device": device_id,
                    "transaction_id": txn_id,
                    "method": "m.sas.v1",
                    "key_agreement_protocols": ["curve25519-hkdf-sha256"],
                    "hashes": ["sha256"],
                    "message_authentication_codes": ["hkdf-hmac-sha256.v2"],
                    "short_authentication_string": ["emoji", "decimal"]
                }
            }
        }
    });
    agent
        .put(&start_url)
        .header("Authorization", &format!("Bearer {access_token}"))
        .send_json(&start_body)
        .map_err(|e| format!("SAS verification start failed: {e}"))?;

    Ok(format!(
        "SAS verification request sent to {target_user_id} ({target_device_id}) · Key {pub_key} · From {user_id}"
    ))
}
