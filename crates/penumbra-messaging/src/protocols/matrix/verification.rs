//! Bidirectional Matrix SAS (m.sas.v1) key & device verification (Element X parity).

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use vodozemac::sas::{EstablishedSas, Sas};

use crate::protocols::matrix::{ensure_session, find_account, http_agent};
use crate::protocols::{load_devices_map, save_devices_map};

#[derive(Deserialize)]
struct SasEmojiEntry {
    index: u8,
    emoji: String,
    name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PendingVerificationInfo {
    pub transaction_id: String,
    pub account_id: String,
    pub peer_user_id: String,
    pub peer_device_id: String,
    pub stage: String,
    pub emojis_display: String,
    #[serde(default)]
    pub emoji_indices: Vec<u8>,
}

enum SasHolder {
    AwaitingKey(Sas),
    Established(EstablishedSas),
    Done,
}

struct ActiveSasSession {
    info: PendingVerificationInfo,
    we_initiated: bool,
    our_pub_key: String,
    their_pub_key: String,
    holder: Option<SasHolder>,
}

static SAS_SESSIONS: OnceLock<Mutex<HashMap<String, ActiveSasSession>>> = OnceLock::new();

fn sessions() -> &'static Mutex<HashMap<String, ActiveSasSession>> {
    SAS_SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn sas_emoji_table() -> Vec<SasEmojiEntry> {
    let raw = include_str!("../../../res/sas_emojis.json");
    serde_json::from_str(raw).unwrap_or_default()
}

pub fn sas_emoji_name(index: u8) -> String {
    sas_emoji_table()
        .into_iter()
        .find(|e| e.index == index)
        .map(|e| e.name)
        .unwrap_or_else(|| format!("#{index}"))
}

fn format_sas_emojis(indices: [u8; 7]) -> String {
    let table = sas_emoji_table();
    indices
        .iter()
        .map(|idx| {
            table
                .iter()
                .find(|e| e.index == *idx)
                .map(|e| format!("{} {}", e.emoji, e.name))
                .unwrap_or_else(|| format!("#{idx}"))
        })
        .collect::<Vec<_>>()
        .join("   ")
}

fn send_to_device(
    homeserver: &str,
    token: &str,
    event_type: &str,
    target_user: &str,
    target_device: &str,
    content: Value,
) -> Result<(), String> {
    let url = format!(
        "{}/_matrix/client/v3/sendToDevice/{}/{}",
        homeserver.trim_end_matches('/'),
        event_type,
        Uuid::new_v4()
    );
    http_agent()
        .put(&url)
        .header("Authorization", &format!("Bearer {token}"))
        .send_json(&json!({
            "messages": {
                target_user: {
                    target_device: content
                }
            }
        }))
        .map_err(|e| format!("sendToDevice {event_type} failed: {e}"))?;
    Ok(())
}

pub fn initiate_sas(
    account_id: &str,
    target_user_id: &str,
    target_device_id: &str,
) -> Result<PendingVerificationInfo, String> {
    let acc = find_account(account_id).ok_or_else(|| "Matrix account not found".to_string())?;
    let sess = ensure_session(&acc)?;
    let txn_id = Uuid::new_v4().to_string();
    let sas = Sas::new();
    let our_pub = sas.public_key().to_base64();

    send_to_device(
        &sess.homeserver,
        &sess.access_token,
        "m.key.verification.request",
        target_user_id,
        target_device_id,
        json!({
            "from_device": sess.device_id,
            "transaction_id": txn_id,
            "methods": ["m.sas.v1"],
            "timestamp": crate::platform::now_epoch_secs() * 1000
        }),
    )?;

    let info = PendingVerificationInfo {
        transaction_id: txn_id.clone(),
        account_id: account_id.to_string(),
        peer_user_id: target_user_id.to_string(),
        peer_device_id: target_device_id.to_string(),
        stage: "requested".to_string(),
        emojis_display: String::new(),
        emoji_indices: Vec::new(),
    };
    if let Ok(mut map) = sessions().lock() {
        map.insert(
            txn_id,
            ActiveSasSession {
                info: info.clone(),
                we_initiated: true,
                our_pub_key: our_pub,
                their_pub_key: String::new(),
                holder: Some(SasHolder::AwaitingKey(sas)),
            },
        );
    }
    Ok(info)
}

pub fn handle_verification_to_device(account_id: &str, ev: &Value) {
    let ev_type = ev["type"].as_str().unwrap_or("");
    if !ev_type.starts_with("m.key.verification.") {
        return;
    }
    let sender = ev["sender"].as_str().unwrap_or("").to_string();
    let content = &ev["content"];
    let txn_id = content["transaction_id"].as_str().unwrap_or("").to_string();
    if sender.is_empty() || txn_id.is_empty() {
        return;
    }
    let Some(acc) = find_account(account_id) else {
        return;
    };
    let Ok(sess) = ensure_session(&acc) else {
        return;
    };

    match ev_type {
        "m.key.verification.request" => {
            let from_dev = content["from_device"].as_str().unwrap_or("").to_string();
            if from_dev.is_empty() {
                return;
            }
            let _ = send_to_device(
                &sess.homeserver,
                &sess.access_token,
                "m.key.verification.ready",
                &sender,
                &from_dev,
                json!({
                    "from_device": sess.device_id,
                    "transaction_id": txn_id,
                    "methods": ["m.sas.v1"]
                }),
            );
                if let Ok(mut map) = sessions().lock() {
                    map.insert(
                        txn_id.clone(),
                        ActiveSasSession {
                            info: PendingVerificationInfo {
                                transaction_id: txn_id,
                                account_id: account_id.to_string(),
                                peer_user_id: sender,
                                peer_device_id: from_dev,
                                stage: "ready".to_string(),
                                emojis_display: String::new(),
                                emoji_indices: Vec::new(),
                            },
                            we_initiated: false,
                            our_pub_key: String::new(),
                            their_pub_key: String::new(),
                            holder: None,
                        },
                    );
                }
            }
            "m.key.verification.ready" => {
                let from_dev = content["from_device"].as_str().unwrap_or("").to_string();
                if let Ok(mut map) = sessions().lock() {
                    if let Some(entry) = map.get_mut(&txn_id) {
                        if entry.we_initiated {
                            let target_dev = if from_dev.is_empty() {
                                entry.info.peer_device_id.clone()
                            } else {
                                from_dev
                            };
                            entry.info.peer_device_id = target_dev.clone();
                            let _ = send_to_device(
                                &sess.homeserver,
                                &sess.access_token,
                                "m.key.verification.start",
                                &entry.info.peer_user_id,
                                &target_dev,
                                json!({
                                    "from_device": sess.device_id,
                                    "transaction_id": txn_id,
                                    "method": "m.sas.v1",
                                    "key_agreement_protocols": ["curve25519-hkdf-sha256"],
                                    "hashes": ["sha256"],
                                    "message_authentication_codes": ["hkdf-hmac-sha256.v2"],
                                    "short_authentication_string": ["emoji", "decimal"]
                                }),
                            );
                            entry.info.stage = "waiting_accept".to_string();
                        }
                    }
                }
            }
        "m.key.verification.start" => {
            let from_dev = content["from_device"].as_str().unwrap_or("").to_string();
            if let Ok(map) = sessions().lock() {
                if let Some(existing) = map.get(&txn_id) {
                    if existing.we_initiated && existing.info.stage == "waiting_accept" {
                        let we_win = (sess.user_id.as_str(), sess.device_id.as_str())
                            <= (sender.as_str(), from_dev.as_str());
                        if we_win {
                            return;
                        }
                    }
                }
            }
            let sas = Sas::new();
            let our_pub = sas.public_key().to_base64();
            let start_str = crate::protocols::matrix::crypto::canonical_json(content);
            let mut hasher = Sha256::new();
            hasher.update(our_pub.as_bytes());
            hasher.update(start_str.as_bytes());
            let commitment = base64::engine::general_purpose::STANDARD_NO_PAD.encode(hasher.finalize());

            let _ = send_to_device(
                &sess.homeserver,
                &sess.access_token,
                "m.key.verification.accept",
                &sender,
                &from_dev,
                json!({
                    "transaction_id": txn_id,
                    "method": "m.sas.v1",
                    "key_agreement_protocol": "curve25519-hkdf-sha256",
                    "hash": "sha256",
                    "message_authentication_code": "hkdf-hmac-sha256.v2",
                    "short_authentication_string": ["emoji", "decimal"],
                    "commitment": commitment
                }),
            );

            if let Ok(mut map) = sessions().lock() {
                map.insert(
                    txn_id.clone(),
                    ActiveSasSession {
                        info: PendingVerificationInfo {
                            transaction_id: txn_id,
                            account_id: account_id.to_string(),
                            peer_user_id: sender,
                            peer_device_id: from_dev,
                            stage: "accepted".to_string(),
                            emojis_display: String::new(),
                            emoji_indices: Vec::new(),
                        },
                        we_initiated: false,
                        our_pub_key: our_pub,
                        their_pub_key: String::new(),
                        holder: Some(SasHolder::AwaitingKey(sas)),
                    },
                );
            }
        }
        "m.key.verification.accept" => {
            if let Ok(mut map) = sessions().lock() {
                if let Some(entry) = map.get_mut(&txn_id) {
                    let _ = send_to_device(
                        &sess.homeserver,
                        &sess.access_token,
                        "m.key.verification.key",
                        &entry.info.peer_user_id,
                        &entry.info.peer_device_id,
                        json!({
                            "transaction_id": txn_id,
                            "key": entry.our_pub_key
                        }),
                    );
                    entry.info.stage = "key_sent".to_string();
                }
            }
        }
        "m.key.verification.key" => {
            let their_key = content["key"].as_str().unwrap_or("").to_string();
            if their_key.is_empty() {
                return;
            }
            if let Ok(mut map) = sessions().lock() {
                if let Some(entry) = map.get_mut(&txn_id) {
                    if !entry.we_initiated {
                        let _ = send_to_device(
                            &sess.homeserver,
                            &sess.access_token,
                            "m.key.verification.key",
                            &entry.info.peer_user_id,
                            &entry.info.peer_device_id,
                            json!({
                                "transaction_id": txn_id,
                                "key": entry.our_pub_key
                            }),
                        );
                    }
                    if let Some(SasHolder::AwaitingKey(sas)) = entry.holder.take() {
                        if let Ok(est) = sas.diffie_hellman_with_raw(&their_key) {
                            let (init_u, init_d, init_k, resp_u, resp_d, resp_k) =
                                if entry.we_initiated {
                                    (
                                        sess.user_id.as_str(),
                                        sess.device_id.as_str(),
                                        entry.our_pub_key.as_str(),
                                        entry.info.peer_user_id.as_str(),
                                        entry.info.peer_device_id.as_str(),
                                        their_key.as_str(),
                                    )
                                } else {
                                    (
                                        entry.info.peer_user_id.as_str(),
                                        entry.info.peer_device_id.as_str(),
                                        their_key.as_str(),
                                        sess.user_id.as_str(),
                                        sess.device_id.as_str(),
                                        entry.our_pub_key.as_str(),
                                    )
                                };
                            let sas_info = format!(
                                "MATRIX_KEY_VERIFICATION_SAS|{init_u}|{init_d}|{init_k}|{resp_u}|{resp_d}|{resp_k}|{txn_id}"
                            );
                            let bytes = est.bytes(&sas_info);
                            entry.their_pub_key = their_key;
                            let idx = bytes.emoji_indices();
                            entry.info.emoji_indices = idx.to_vec();
                            entry.info.emojis_display = format_sas_emojis(idx);
                            entry.info.stage = "emojis_ready".to_string();
                            entry.holder = Some(SasHolder::Established(est));
                        }
                    }
                }
            }
        }
        "m.key.verification.done" => {
            let done_info = if let Ok(mut map) = sessions().lock() {
                if let Some(entry) = map.get_mut(&txn_id) {
                    entry.info.stage = "done".to_string();
                    entry.holder = Some(SasHolder::Done);
                    mark_peer_device_verified(&entry.info.peer_device_id);
                    Some((
                        entry.info.account_id.clone(),
                        entry.info.peer_user_id.clone(),
                        entry.info.peer_device_id.clone(),
                    ))
                } else {
                    None
                }
            } else {
                None
            };
            if let Some((acc_id, peer_user, peer_dev)) = done_info {
                if let Some(acc) = find_account(&acc_id) {
                    if let Ok(sess) = ensure_session(&acc) {
                        if peer_user == sess.user_id {
                            crate::protocols::matrix::crypto::request_backup_secret(
                                &http_agent(),
                                &sess.homeserver,
                                &sess.user_id,
                                &sess.device_id,
                                &sess.access_token,
                                &peer_dev,
                            );
                        }
                    }
                }
            }
        }
        "m.key.verification.cancel" => {
            let code = content["code"].as_str().unwrap_or("unknown");
            let reason = content["reason"].as_str().unwrap_or("");
            eprintln!("Matrix SAS cancelled ({txn_id}): {code} {reason}");
            if let Ok(mut map) = sessions().lock() {
                map.remove(&txn_id);
            }
        }
        _ => {}
    }
}

fn mark_peer_device_verified(device_id: &str) {
    let mut map = load_devices_map();
    for devs in map.values_mut() {
        for d in devs.iter_mut() {
            if d.device_id == device_id {
                d.verified = true;
            }
        }
    }
    save_devices_map(&map);
}

pub fn current_pending_verification() -> Option<PendingVerificationInfo> {
    let map = sessions().lock().ok()?;
    map.values()
        .find(|s| s.info.stage != "done")
        .map(|s| s.info.clone())
}

pub fn confirm_sas_match(txn_id: &str) -> Result<String, String> {
    let (acc_id, peer_user, peer_dev, est) = {
        let mut map = sessions()
            .lock()
            .map_err(|_| "Verification lock poisoned".to_string())?;
        let entry = map
            .get_mut(txn_id)
            .ok_or_else(|| "Verification session expired".to_string())?;
        let Some(SasHolder::Established(est)) = entry.holder.take() else {
            return Err("SAS key exchange not completed yet".to_string());
        };
        entry.info.stage = "done".to_string();
        (
            entry.info.account_id.clone(),
            entry.info.peer_user_id.clone(),
            entry.info.peer_device_id.clone(),
            est,
        )
    };

    let acc = find_account(&acc_id).ok_or_else(|| "Matrix account not found".to_string())?;
    let sess = ensure_session(&acc)?;
    let ed_key = crate::protocols::matrix::crypto::our_ed25519_key(&acc_id);
    let key_id = format!("ed25519:{}", sess.device_id);
    let base_info = format!(
        "MATRIX_KEY_VERIFICATION_MAC{}{}{}{}{}",
        sess.user_id, sess.device_id, peer_user, peer_dev, txn_id
    );
    let key_mac = est
        .calculate_mac(&ed_key, &format!("{base_info}{key_id}"))
        .to_base64();
    let keys_mac = est
        .calculate_mac(&key_id, &format!("{base_info}KEY_IDS"))
        .to_base64();

    send_to_device(
        &sess.homeserver,
        &sess.access_token,
        "m.key.verification.mac",
        &peer_user,
        &peer_dev,
        json!({
            "transaction_id": txn_id,
            "mac": { key_id: key_mac },
            "keys": keys_mac
        }),
    )?;

    let _ = send_to_device(
        &sess.homeserver,
        &sess.access_token,
        "m.key.verification.done",
        &peer_user,
        &peer_dev,
        json!({ "transaction_id": txn_id }),
    );
    mark_peer_device_verified(&peer_dev);
    if peer_user == sess.user_id {
        crate::protocols::matrix::crypto::request_backup_secret(
            &http_agent(),
            &sess.homeserver,
            &sess.user_id,
            &sess.device_id,
            &sess.access_token,
            &peer_dev,
        );
    }
    Ok(format!("Verified {peer_user} ({peer_dev})"))
}

pub fn cancel_sas(txn_id: &str) {
    if let Ok(mut map) = sessions().lock() {
        map.remove(txn_id);
    }
}
