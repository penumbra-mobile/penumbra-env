//! SMS/MMS backend via `org.freedesktop.ModemManager1` (shell-agnostic Linux D-Bus).

use std::collections::HashMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use zbus::blocking::Connection;
use zbus::zvariant::{OwnedObjectPath, Value};

use crate::platform::{
    data_dir, normalize_phone, now_epoch_secs, phone_matches, resolve_contact_name,
};
use crate::protocols::{
    compute_initials, load_json_vec, make_thread_id, parse_thread_id, save_json_vec, AccountConfig,
    DeliveryStatus, EncryptionState, ProtocolBackend, ProtocolKind, UnifiedMessage, UnifiedThread,
};

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SmsRecord {
    id: String,
    peer_number: String,
    text: String,
    outgoing: bool,
    timestamp_secs: u64,
    modem_path: String,
    #[serde(default)]
    modem_timestamp: String,
    #[serde(default = "default_true")]
    read: bool,
}

fn sms_store_path() -> PathBuf {
    data_dir().join("messages.json")
}

fn find_modem_path(conn: &Connection) -> Option<String> {
    let om = zbus::blocking::Proxy::new(
        conn,
        "org.freedesktop.ModemManager1",
        "/org/freedesktop/ModemManager1",
        "org.freedesktop.DBus.ObjectManager",
    )
    .ok()?;
    let objects: HashMap<
        OwnedObjectPath,
        HashMap<String, HashMap<String, zbus::zvariant::OwnedValue>>,
    > = om.call("GetManagedObjects", &()).ok()?;
    objects
        .keys()
        .find(|p| p.as_str().contains("/Modem/"))
        .map(|p| p.to_string())
}

fn sync_modem_sms() -> Vec<SmsRecord> {
    let mut store: Vec<SmsRecord> = load_json_vec(&sms_store_path());
    let Ok(conn) = Connection::system() else {
        return store;
    };
    let Some(modem_path) = find_modem_path(&conn) else {
        return store;
    };
    let Ok(messaging) = zbus::blocking::Proxy::new(
        &conn,
        "org.freedesktop.ModemManager1",
        modem_path.as_str(),
        "org.freedesktop.ModemManager1.Modem.Messaging",
    ) else {
        return store;
    };
    let Ok(sms_paths): Result<Vec<OwnedObjectPath>, _> = messaging.call("List", &()) else {
        return store;
    };

    let mut changed = false;
    for p in sms_paths {
        let path_str = p.to_string();
        let Ok(sms_proxy) = zbus::blocking::Proxy::new(
            &conn,
            "org.freedesktop.ModemManager1",
            path_str.as_str(),
            "org.freedesktop.ModemManager1.Sms",
        ) else {
            continue;
        };
        let number: String = sms_proxy.get_property("Number").unwrap_or_default();
        let text: String = sms_proxy.get_property("Text").unwrap_or_default();
        let pdu_type: u32 = sms_proxy.get_property("PduType").unwrap_or(1);
        let state: u32 = sms_proxy.get_property("State").unwrap_or(3);
        let mm_ts: String = sms_proxy.get_property("Timestamp").unwrap_or_default();
        let outgoing = pdu_type == 2;
        if !outgoing && state == 2 {
            // Still receiving multipart SMS chunks.
            continue;
        }
        if number.is_empty() && text.is_empty() {
            continue;
        }
        let norm_num = normalize_phone(&number);
        let already_stored = store.iter().any(|m| {
            m.modem_path == path_str
                && m.outgoing == outgoing
                && m.text == text
                && phone_matches(&m.peer_number, &norm_num)
                && (mm_ts.is_empty() || m.modem_timestamp.is_empty() || m.modem_timestamp == mm_ts)
        });
        if already_stored {
            continue;
        }
        let now = now_epoch_secs();
        store.push(SmsRecord {
            id: format!("mm-{now}-{}", store.len()),
            peer_number: norm_num,
            text,
            outgoing,
            timestamp_secs: now,
            modem_path: path_str.clone(),
            modem_timestamp: mm_ts,
            read: outgoing,
        });
        changed = true;
    }

    if changed {
        save_json_vec(&sms_store_path(), &store);
    }
    store
}

fn delete_modem_paths(paths: &[String]) {
    if paths.is_empty() {
        return;
    }
    let Ok(conn) = Connection::system() else {
        return;
    };
    let Some(modem_path) = find_modem_path(&conn) else {
        return;
    };
    let Ok(messaging) = zbus::blocking::Proxy::new(
        &conn,
        "org.freedesktop.ModemManager1",
        modem_path.as_str(),
        "org.freedesktop.ModemManager1.Modem.Messaging",
    ) else {
        return;
    };
    for p in paths {
        if p.starts_with('/') {
            if let Ok(obj) = zbus::zvariant::ObjectPath::try_from(p.as_str()) {
                let _ = messaging.call::<_, _, ()>("Delete", &(obj,));
            }
        }
    }
}

pub struct SmsBackend;

impl ProtocolBackend for SmsBackend {
    fn protocol(&self) -> ProtocolKind {
        ProtocolKind::Sms
    }

    fn sync_account(&self, _account: &mut AccountConfig) {
        let _ = sync_modem_sms();
    }

    fn list_threads(&self, _accounts: &[AccountConfig]) -> Vec<UnifiedThread> {
        let msgs = sync_modem_sms();
        let mut threads: Vec<UnifiedThread> = Vec::new();
        for m in &msgs {
            let is_unread = !m.outgoing && !m.read;
            if let Some(existing) = threads
                .iter_mut()
                .find(|t| phone_matches(&t.peer_id, &m.peer_number))
            {
                if is_unread {
                    existing.unread_count += 1;
                }
                if m.timestamp_secs >= existing.last_timestamp_secs {
                    existing.last_message = m.text.clone();
                    existing.last_timestamp_secs = m.timestamp_secs;
                }
            } else {
                let display_name = resolve_contact_name(&m.peer_number)
                    .unwrap_or_else(|| m.peer_number.clone());
                threads.push(UnifiedThread {
                    id: make_thread_id(ProtocolKind::Sms, "sms-local", &m.peer_number),
                    protocol: ProtocolKind::Sms,
                    account_id: "sms-local".to_string(),
                    peer_id: m.peer_number.clone(),
                    initials: compute_initials(&display_name),
                    display_name,
                    last_message: m.text.clone(),
                    last_timestamp_secs: m.timestamp_secs,
                    unread_count: usize::from(is_unread),
                    encryption: EncryptionState::None,
                    is_group: false,
                    is_invite: false,
                    can_send: true,
                    topic: String::new(),
                    typing_label: String::new(),
                    can_load_older: false,
                });
            }
        }
        threads
    }

    fn messages_for_thread(&self, thread_id: &str) -> Vec<UnifiedMessage> {
        let Some((_, _, peer)) = parse_thread_id(thread_id) else {
            return Vec::new();
        };
        sync_modem_sms()
            .into_iter()
            .filter(|m| phone_matches(&m.peer_number, &peer))
            .map(|m| UnifiedMessage {
                id: m.id,
                thread_id: thread_id.to_string(),
                protocol: ProtocolKind::Sms,
                account_id: "sms-local".to_string(),
                peer_id: m.peer_number,
                sender_name: String::new(),
                text: m.text,
                outgoing: m.outgoing,
                timestamp_secs: m.timestamp_secs,
                read: m.read,
                edited: false,
                reply_to_id: String::new(),
                reply_preview: String::new(),
                attachment_name: String::new(),
                attachment_path: String::new(),
                attachment_url: String::new(),
                local_image_path: String::new(),
                reactions: Vec::new(),
                encryption: EncryptionState::None,
                delivery_status: DeliveryStatus::Sent,
                error_detail: String::new(),
                raw_encrypted_json: String::new(),
                thread_root_id: String::new(),
                poll_json: String::new(),
            })
            .collect()
    }

    fn mark_thread_read(&self, thread_id: &str) {
        let Some((_, _, peer)) = parse_thread_id(thread_id) else {
            return;
        };
        let mut store: Vec<SmsRecord> = load_json_vec(&sms_store_path());
        let mut changed = false;
        for m in &mut store {
            if phone_matches(&m.peer_number, &peer) && !m.read {
                m.read = true;
                changed = true;
            }
        }
        if changed {
            save_json_vec(&sms_store_path(), &store);
        }
    }

    fn send_message(
        &self,
        _account: &AccountConfig,
        peer_id: &str,
        text: &str,
        _reply_to_id: Option<&str>,
        _reply_preview: Option<&str>,
        attachment_path: Option<&str>,
    ) -> Result<UnifiedMessage, String> {
        if attachment_path.is_some_and(|p| !p.trim().is_empty()) {
            return Err("MMS file attachments require carrier MMS APN setup".to_string());
        }
        let number = normalize_phone(peer_id);
        let body = text.trim().to_string();
        if number.is_empty() || body.is_empty() {
            return Err("Recipient number and message text are required".to_string());
        }

        let conn = Connection::system().map_err(|e| e.to_string())?;
        let modem_path =
            find_modem_path(&conn).ok_or_else(|| "No cellular modem found".to_string())?;
        let messaging = zbus::blocking::Proxy::new(
            &conn,
            "org.freedesktop.ModemManager1",
            modem_path.as_str(),
            "org.freedesktop.ModemManager1.Modem.Messaging",
        )
        .map_err(|e| e.to_string())?;

        let mut props: HashMap<&str, Value<'_>> = HashMap::new();
        props.insert("number", Value::from(number.as_str()));
        props.insert("text", Value::from(body.as_str()));

        let sms_path: OwnedObjectPath = messaging
            .call("Create", &(props,))
            .map_err(|e| format!("SMS Create failed: {e}"))?;

        let sms_proxy = zbus::blocking::Proxy::new(
            &conn,
            "org.freedesktop.ModemManager1",
            sms_path.as_str(),
            "org.freedesktop.ModemManager1.Sms",
        )
        .map_err(|e| e.to_string())?;

        sms_proxy
            .call::<_, _, ()>("Send", &())
            .map_err(|e| format!("SMS Send failed: {e}"))?;

        let now = now_epoch_secs();
        let rec = SmsRecord {
            id: format!("tx-{now}"),
            peer_number: number.clone(),
            text: body.clone(),
            outgoing: true,
            timestamp_secs: now,
            modem_path: sms_path.to_string(),
            modem_timestamp: String::new(),
            read: true,
        };
        let mut store: Vec<SmsRecord> = load_json_vec(&sms_store_path());
        store.push(rec.clone());
        save_json_vec(&sms_store_path(), &store);

        Ok(UnifiedMessage {
            id: rec.id,
            thread_id: make_thread_id(ProtocolKind::Sms, "sms-local", &number),
            protocol: ProtocolKind::Sms,
            account_id: "sms-local".to_string(),
            peer_id: number,
            sender_name: String::new(),
            text: body,
            outgoing: true,
            timestamp_secs: now,
            read: true,
            edited: false,
            reply_to_id: String::new(),
            reply_preview: String::new(),
            attachment_name: String::new(),
            attachment_path: String::new(),
            attachment_url: String::new(),
            local_image_path: String::new(),
            reactions: Vec::new(),
            encryption: EncryptionState::None,
            delivery_status: DeliveryStatus::Sent,
            error_detail: String::new(),
            raw_encrypted_json: String::new(),
            thread_root_id: String::new(),
            poll_json: String::new(),
        })
    }

    fn edit_message(&self, _thread_id: &str, _msg_id: &str, _new_text: &str) -> Result<(), String> {
        Err("SMS messages cannot be edited after sending".to_string())
    }

    fn toggle_reaction(&self, _thread_id: &str, _msg_id: &str, _emoji: &str) {}

    fn delete_message(&self, _thread_id: &str, msg_id: &str) {
        let mut store: Vec<SmsRecord> = load_json_vec(&sms_store_path());
        let paths: Vec<String> = store
            .iter()
            .filter(|m| m.id == msg_id && !m.modem_path.is_empty())
            .map(|m| m.modem_path.clone())
            .collect();
        let before = store.len();
        store.retain(|m| m.id != msg_id);
        if store.len() != before {
            save_json_vec(&sms_store_path(), &store);
            delete_modem_paths(&paths);
        }
    }

    fn delete_thread(&self, thread_id: &str) {
        let Some((_, _, peer)) = parse_thread_id(thread_id) else {
            return;
        };
        let mut store: Vec<SmsRecord> = load_json_vec(&sms_store_path());
        let paths: Vec<String> = store
            .iter()
            .filter(|m| phone_matches(&m.peer_number, &peer) && !m.modem_path.is_empty())
            .map(|m| m.modem_path.clone())
            .collect();
        let before = store.len();
        store.retain(|m| !phone_matches(&m.peer_number, &peer));
        if store.len() != before {
            save_json_vec(&sms_store_path(), &store);
            delete_modem_paths(&paths);
        }
    }
}
