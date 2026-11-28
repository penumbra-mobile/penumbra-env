//! Shared offline-first timeline store for E2EE messaging backends (XMPP & Matrix).

use std::path::PathBuf;

use crate::platform::now_epoch_secs;
use crate::protocols::{
    compute_initials, load_json_vec, make_thread_id, save_json_vec, thread_encryption_state,
    AccountConfig, DeliveryStatus, ProtocolKind, ReactionItem, UnifiedMessage, UnifiedThread,
};

pub struct LocalTimelineStore {
    pub protocol: ProtocolKind,
    pub path: PathBuf,
}

impl LocalTimelineStore {
    pub fn new(protocol: ProtocolKind, path: PathBuf) -> Self {
        Self { protocol, path }
    }

    pub fn load(&self) -> Vec<UnifiedMessage> {
        load_json_vec(&self.path)
    }

    pub fn save(&self, msgs: &[UnifiedMessage]) {
        save_json_vec(&self.path, msgs);
    }

    pub fn list_threads(&self, _accounts: &[AccountConfig]) -> Vec<UnifiedThread> {
        let msgs = self.load();
        let mut threads: Vec<UnifiedThread> = Vec::new();
        for m in &msgs {
            let is_unread = !m.outgoing && !m.read;
            if let Some(existing) = threads.iter_mut().find(|t| t.id == m.thread_id) {
                if is_unread {
                    existing.unread_count += 1;
                }
                if m.timestamp_secs >= existing.last_timestamp_secs {
                    existing.last_message = if m.text.is_empty() && !m.attachment_name.is_empty() {
                        format!("[File] {}", m.attachment_name)
                    } else {
                        m.text.clone()
                    };
                    existing.last_timestamp_secs = m.timestamp_secs;
                }
            } else {
                let preview = if m.text.is_empty() && !m.attachment_name.is_empty() {
                    format!("[File] {}", m.attachment_name)
                } else {
                    m.text.clone()
                };
                let is_group = m.peer_id.starts_with('!')
                    || m.peer_id.starts_with('#')
                    || m.peer_id.contains("conference.");
                threads.push(UnifiedThread {
                    id: m.thread_id.clone(),
                    protocol: self.protocol,
                    account_id: m.account_id.clone(),
                    peer_id: m.peer_id.clone(),
                    initials: compute_initials(&m.peer_id),
                    display_name: m.peer_id.clone(),
                    last_message: preview,
                    last_timestamp_secs: m.timestamp_secs,
                    unread_count: usize::from(is_unread),
                    encryption: thread_encryption_state(self.protocol, &m.thread_id),
                    is_group,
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

    pub fn messages_for_thread(&self, thread_id: &str) -> Vec<UnifiedMessage> {
        self.load()
            .into_iter()
            .filter(|m| m.thread_id == thread_id)
            .collect()
    }

    pub fn mark_thread_read(&self, thread_id: &str) {
        let mut store = self.load();
        let mut changed = false;
        for m in &mut store {
            if m.thread_id == thread_id && !m.read {
                m.read = true;
                changed = true;
            }
        }
        if changed {
            self.save(&store);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn send_message(
        &self,
        account: &AccountConfig,
        peer_id: &str,
        text: &str,
        reply_to_id: Option<&str>,
        reply_preview: Option<&str>,
        attachment_path: Option<&str>,
        transport_label: &str,
    ) -> Result<UnifiedMessage, String> {
        let body = text.trim().to_string();
        let peer = peer_id.trim().to_string();
        let att_path = attachment_path.unwrap_or("").trim().to_string();
        if peer.is_empty() || (body.is_empty() && att_path.is_empty()) {
            return Err("Recipient and message or attachment are required".to_string());
        }
        let att_name = if att_path.is_empty() {
            String::new()
        } else {
            std::path::Path::new(&att_path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("attachment")
                .to_string()
        };
        let thread_id = make_thread_id(self.protocol, &account.id, &peer);
        let enc = thread_encryption_state(self.protocol, &thread_id);
        let now = now_epoch_secs();
        let note = if !account.connected {
            format!("Queued offline ({transport_label} not connected)")
        } else {
            String::new()
        };
        let msg = UnifiedMessage {
            id: format!("{}-{now}", self.protocol.as_str()),
            thread_id,
            protocol: self.protocol,
            account_id: account.id.clone(),
            peer_id: peer,
            sender_name: account.display_name.clone(),
            text: body,
            outgoing: true,
            timestamp_secs: now,
            read: true,
            edited: false,
            reply_to_id: reply_to_id.unwrap_or("").to_string(),
            reply_preview: reply_preview.unwrap_or("").to_string(),
            attachment_name: att_name,
            attachment_path: att_path,
            attachment_url: String::new(),
            local_image_path: String::new(),
            reactions: Vec::new(),
            encryption: enc,
            delivery_status: if account.connected {
                DeliveryStatus::Sent
            } else {
                DeliveryStatus::Queued
            },
            error_detail: note.clone(),
            raw_encrypted_json: String::new(),
        };
        let mut store = self.load();
        store.push(msg.clone());
        self.save(&store);
        if !account.connected {
            return Err(note);
        }
        Ok(msg)
    }

    pub fn edit_message(&self, thread_id: &str, msg_id: &str, new_text: &str) -> Result<(), String> {
        let trimmed = new_text.trim();
        if trimmed.is_empty() {
            return Err("Edited message cannot be empty".to_string());
        }
        let mut store = self.load();
        if let Some(m) = store
            .iter_mut()
            .find(|m| m.thread_id == thread_id && m.id == msg_id && m.outgoing)
        {
            m.text = trimmed.to_string();
            m.edited = true;
            self.save(&store);
            Ok(())
        } else {
            Err("Message not found or not editable".to_string())
        }
    }

    pub fn toggle_reaction(&self, thread_id: &str, msg_id: &str, emoji: &str) {
        let mut store = self.load();
        if let Some(m) = store
            .iter_mut()
            .find(|m| m.thread_id == thread_id && m.id == msg_id)
        {
            if let Some(pos) = m.reactions.iter().position(|r| r.emoji == emoji) {
                if m.reactions[pos].by_me {
                    if m.reactions[pos].count <= 1 {
                        m.reactions.remove(pos);
                    } else {
                        m.reactions[pos].count -= 1;
                        m.reactions[pos].by_me = false;
                    }
                } else {
                    m.reactions[pos].count += 1;
                    m.reactions[pos].by_me = true;
                }
            } else {
                m.reactions.push(ReactionItem {
                    emoji: emoji.to_string(),
                    count: 1,
                    by_me: true,
                });
            }
            self.save(&store);
        }
    }

    pub fn delete_message(&self, thread_id: &str, msg_id: &str) {
        let mut store = self.load();
        let before = store.len();
        store.retain(|m| !(m.thread_id == thread_id && m.id == msg_id));
        if store.len() != before {
            self.save(&store);
        }
    }

    pub fn delete_thread(&self, thread_id: &str) {
        let mut store = self.load();
        let before = store.len();
        store.retain(|m| m.thread_id != thread_id);
        if store.len() != before {
            self.save(&store);
        }
    }
}
