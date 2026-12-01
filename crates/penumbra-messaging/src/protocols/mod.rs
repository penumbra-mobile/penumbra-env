//! Unified messaging core and independent protocol backends (SMS, XMPP, Matrix).

pub mod matrix;
pub mod mattermost;
pub mod profiles;
pub mod sms;
pub mod store;
pub mod xmpp;

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::platform::{data_dir, normalize_phone};

fn default_true() -> bool {
    true
}

fn default_text_scale() -> String {
    "default".to_string()
}

fn default_matrix_notif_mode() -> String {
    "all".to_string()
}

fn default_xmpp_resource() -> String {
    "penumbra".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSettings {
    #[serde(default = "default_true")]
    pub send_typing: bool,
    #[serde(default = "default_true")]
    pub send_read_receipts: bool,
    #[serde(default = "default_true")]
    pub notifications_enabled: bool,
    #[serde(default = "default_true")]
    pub auto_download_media: bool,
    #[serde(default)]
    pub convert_emojis: bool,
    #[serde(default = "default_text_scale")]
    pub text_scale: String,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            send_typing: true,
            send_read_receipts: true,
            notifications_enabled: true,
            auto_download_media: true,
            convert_emojis: false,
            text_scale: default_text_scale(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProtocolKind {
    Sms,
    Xmpp,
    Matrix,
    Mattermost,
}

impl ProtocolKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sms => "sms",
            Self::Xmpp => "xmpp",
            Self::Matrix => "matrix",
            Self::Mattermost => "mattermost",
        }
    }

    pub fn short_badge(self) -> &'static str {
        match self {
            Self::Sms => "SMS",
            Self::Xmpp => "XMPP",
            Self::Matrix => "MTX",
            Self::Mattermost => "MM",
        }
    }

    pub fn from_filter(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "sms" => Some(Self::Sms),
            "xmpp" => Some(Self::Xmpp),
            "matrix" | "mtx" => Some(Self::Matrix),
            "mattermost" | "mm" => Some(Self::Mattermost),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum EncryptionState {
    #[default]
    None,
    EncryptedUnverified,
    EncryptedVerified,
    EncryptionError,
}

impl EncryptionState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::EncryptedUnverified => "unverified",
            Self::EncryptedVerified => "verified",
            Self::EncryptionError => "error",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryStatus {
    #[default]
    Sent,
    Queued,
    Failed,
}

impl DeliveryStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sent => "sent",
            Self::Queued => "queued",
            Self::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReactionItem {
    pub emoji: String,
    pub count: u32,
    #[serde(default)]
    pub by_me: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountConfig {
    pub id: String,
    pub protocol: ProtocolKind,
    pub display_name: String,
    pub address: String,
    #[serde(default)]
    pub server: String,
    #[serde(default)]
    pub password: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub connected: bool,
    #[serde(default)]
    pub status_note: String,
    #[serde(default = "default_matrix_notif_mode")]
    pub matrix_notification_mode: String,
    #[serde(default = "default_true")]
    pub matrix_at_room_notifications: bool,
    #[serde(default)]
    pub matrix_e2ee_auto_verify: bool,
    #[serde(default)]
    pub matrix_device_id: String,
    #[serde(default = "default_xmpp_resource")]
    pub xmpp_resource: String,
    #[serde(default = "default_true")]
    pub xmpp_mam_sync: bool,
    #[serde(default = "default_true")]
    pub xmpp_omemo_enabled: bool,
    #[serde(default = "default_true")]
    pub sms_delivery_reports: bool,
    #[serde(default = "default_true")]
    pub sms_auto_mms: bool,
    #[serde(default)]
    pub sms_country_code: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceIdentity {
    pub device_id: String,
    pub label: String,
    pub fingerprint: String,
    pub verified: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnifiedMessage {
    pub id: String,
    pub thread_id: String,
    pub protocol: ProtocolKind,
    pub account_id: String,
    pub peer_id: String,
    #[serde(default)]
    pub sender_name: String,
    pub text: String,
    pub outgoing: bool,
    pub timestamp_secs: u64,
    #[serde(default = "default_true")]
    pub read: bool,
    #[serde(default)]
    pub edited: bool,
    #[serde(default)]
    pub reply_to_id: String,
    #[serde(default)]
    pub reply_preview: String,
    #[serde(default)]
    pub attachment_name: String,
    #[serde(default)]
    pub attachment_path: String,
    #[serde(default)]
    pub attachment_url: String,
    #[serde(default)]
    pub local_image_path: String,
    #[serde(default)]
    pub reactions: Vec<ReactionItem>,
    #[serde(default)]
    pub encryption: EncryptionState,
    #[serde(default)]
    pub delivery_status: DeliveryStatus,
    #[serde(default)]
    pub error_detail: String,
    #[serde(default)]
    pub raw_encrypted_json: String,
    #[serde(default)]
    pub thread_root_id: String,
    #[serde(default)]
    pub poll_json: String,
}

#[derive(Debug, Clone)]
pub struct UnifiedThread {
    pub id: String,
    pub protocol: ProtocolKind,
    pub account_id: String,
    pub peer_id: String,
    pub display_name: String,
    pub initials: String,
    pub last_message: String,
    pub last_timestamp_secs: u64,
    pub unread_count: usize,
    pub encryption: EncryptionState,
    pub is_group: bool,
    pub is_invite: bool,
    pub can_send: bool,
    pub topic: String,
    pub typing_label: String,
    pub can_load_older: bool,
}

#[derive(Debug, Clone)]
pub struct PublicRoomRow {
    pub room_id: String,
    pub name: String,
    pub topic: String,
    pub alias: String,
    pub member_count: u64,
}

#[derive(Debug, Clone)]
pub struct RoomMemberRow {
    pub user_id: String,
    pub display_name: String,
    pub initials: String,
    pub role_label: String,
}

/// Ensures unread conversations ALWAYS sort above read conversations, ordered by recency.
pub fn sort_threads_unread_first(threads: &mut [UnifiedThread]) {
    threads.sort_by(|a, b| {
        let a_unread = a.unread_count > 0;
        let b_unread = b.unread_count > 0;
        b_unread
            .cmp(&a_unread)
            .then_with(|| b.last_timestamp_secs.cmp(&a.last_timestamp_secs))
            .then_with(|| a.display_name.to_lowercase().cmp(&b.display_name.to_lowercase()))
    });
}

pub trait ProtocolBackend {
    fn protocol(&self) -> ProtocolKind;
    fn sync_account(&self, _account: &mut AccountConfig) {}
    fn list_threads(&self, accounts: &[AccountConfig]) -> Vec<UnifiedThread>;
    fn messages_for_thread(&self, thread_id: &str) -> Vec<UnifiedMessage>;
    fn mark_thread_read(&self, thread_id: &str);
    #[allow(clippy::too_many_arguments)]
    fn send_message(
        &self,
        account: &AccountConfig,
        peer_id: &str,
        text: &str,
        reply_to_id: Option<&str>,
        reply_preview: Option<&str>,
        attachment_path: Option<&str>,
    ) -> Result<UnifiedMessage, String>;
    fn edit_message(&self, thread_id: &str, msg_id: &str, new_text: &str) -> Result<(), String>;
    fn toggle_reaction(&self, thread_id: &str, msg_id: &str, emoji: &str);
    fn delete_message(&self, thread_id: &str, msg_id: &str);
    fn delete_thread(&self, thread_id: &str);
}

pub fn make_thread_id(protocol: ProtocolKind, account_id: &str, peer_id: &str) -> String {
    match protocol {
        ProtocolKind::Sms => format!("sms:{}", normalize_phone(peer_id)),
        ProtocolKind::Xmpp => format!("xmpp:{}:{}", account_id, peer_id.trim().to_ascii_lowercase()),
        ProtocolKind::Matrix => format!("matrix:{}:{}", account_id, peer_id.trim()),
        ProtocolKind::Mattermost => format!("mm:{}:{}", account_id, peer_id.trim()),
    }
}

pub fn parse_thread_id(thread_id: &str) -> Option<(ProtocolKind, String, String)> {
    if let Some(peer) = thread_id.strip_prefix("sms:") {
        return Some((ProtocolKind::Sms, "sms-local".to_string(), peer.to_string()));
    }
    if let Some(rest) = thread_id.strip_prefix("xmpp:") {
        let (acc, peer) = rest.split_once(':')?;
        return Some((ProtocolKind::Xmpp, acc.to_string(), peer.to_string()));
    }
    if let Some(rest) = thread_id.strip_prefix("mm:") {
        let (acc, peer) = rest.split_once(':')?;
        return Some((ProtocolKind::Mattermost, acc.to_string(), peer.to_string()));
    }
    if let Some(rest) = thread_id.strip_prefix("matrix:") {
        let split_idx = rest
            .find(":!")
            .or_else(|| rest.find(":@"))
            .or_else(|| rest.find(":#"));
        if let Some(idx) = split_idx {
            let acc = &rest[..idx];
            let peer = &rest[idx + 1..];
            return Some((ProtocolKind::Matrix, acc.to_string(), peer.to_string()));
        }
        let (acc, peer) = rest.split_once(':')?;
        return Some((ProtocolKind::Matrix, acc.to_string(), peer.to_string()));
    }
    None
}

pub(crate) fn messaging_dir() -> PathBuf {
    data_dir().join("messaging")
}

pub(crate) fn load_json_vec<T: for<'de> Deserialize<'de>>(path: &PathBuf) -> Vec<T> {
    if let Ok(raw) = fs::read_to_string(path) {
        if let Ok(list) = serde_json::from_str::<Vec<T>>(&raw) {
            return list;
        }
    }
    Vec::new()
}

pub(crate) fn save_json_vec<T: Serialize>(path: &PathBuf, items: &[T]) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(items) {
        let tmp_path = path.with_extension("json.tmp");
        if fs::write(&tmp_path, json).is_ok() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600));
            }
            let _ = fs::rename(&tmp_path, path);
        }
    }
}

pub(crate) fn compute_initials(name: &str) -> String {
    let clean = name.trim_start_matches(['!', '#', '@']);
    let letters: String = clean
        .split([' ', '.', ':', '_'])
        .filter_map(|w| w.chars().next())
        .take(2)
        .collect::<String>()
        .to_uppercase();
    if letters.is_empty() {
        "?".to_string()
    } else {
        letters
    }
}

fn devices_file_path() -> PathBuf {
    messaging_dir().join("devices.json")
}

pub(crate) fn accounts_file_path() -> PathBuf {
    messaging_dir().join("accounts.json")
}

pub(crate) fn settings_file_path() -> PathBuf {
    messaging_dir().join("settings.json")
}

pub(crate) fn media_cache_dir() -> PathBuf {
    let base = std::env::var("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string())).join(".cache")
        });
    base.join("penumbra").join("messaging").join("media")
}

fn deterministic_fingerprint(seed: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(seed.as_bytes());
    let hex_str = hex::encode(hasher.finalize());
    hex_str
        .as_bytes()
        .chunks(8)
        .take(4)
        .map(|c| std::str::from_utf8(c).unwrap_or("00000000"))
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn load_devices_map() -> HashMap<String, Vec<DeviceIdentity>> {
    let path = devices_file_path();
    if let Ok(raw) = fs::read_to_string(&path) {
        if let Ok(map) = serde_json::from_str::<HashMap<String, Vec<DeviceIdentity>>>(&raw) {
            return map;
        }
    }
    HashMap::new()
}

pub(crate) fn save_devices_map(map: &HashMap<String, Vec<DeviceIdentity>>) {
    let path = devices_file_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(map) {
        let _ = fs::write(path, json);
    }
}

pub fn merge_discovered_devices(thread_id: &str, discovered: Vec<DeviceIdentity>) {
    if discovered.is_empty() {
        return;
    }
    let mut map = load_devices_map();
    let existing = map.entry(thread_id.to_string()).or_default();
    for dev in discovered {
        if let Some(cur) = existing.iter_mut().find(|d| d.device_id == dev.device_id) {
            if !dev.fingerprint.is_empty() {
                cur.fingerprint = dev.fingerprint;
            }
            if !dev.label.is_empty() {
                cur.label = dev.label;
            }
        } else {
            existing.push(dev);
        }
    }
    save_devices_map(&map);
}

pub fn list_devices_for_thread(thread_id: &str) -> Vec<DeviceIdentity> {
    if thread_id.starts_with("matrix-own:") {
        return load_devices_map().get(thread_id).cloned().unwrap_or_default();
    }
    let Some((protocol, _, peer_id)) = parse_thread_id(thread_id) else {
        return Vec::new();
    };
    if protocol == ProtocolKind::Sms || protocol == ProtocolKind::Mattermost {
        return Vec::new();
    }
    let mut map = load_devices_map();
    if let Some(existing) = map.get(thread_id) {
        return existing.clone();
    }
    let default_dev = DeviceIdentity {
        device_id: format!("{}-dev-1", protocol.as_str()),
        label: match protocol {
            ProtocolKind::Xmpp => format!("{peer_id} (OMEMO)"),
            ProtocolKind::Matrix => format!("{peer_id} (Megolm)"),
            ProtocolKind::Sms | ProtocolKind::Mattermost => String::new(),
        },
        fingerprint: deterministic_fingerprint(thread_id),
        verified: false,
    };
    let list = vec![default_dev];
    map.insert(thread_id.to_string(), list.clone());
    save_devices_map(&map);
    list
}

pub fn set_device_verified(thread_id: &str, device_id: &str, verified: bool) {
    let mut map = load_devices_map();
    let devs = map
        .entry(thread_id.to_string())
        .or_insert_with(|| list_devices_for_thread(thread_id));
    for d in devs.iter_mut() {
        if d.device_id == device_id {
            d.verified = verified;
        }
    }
    save_devices_map(&map);
}

pub(crate) fn thread_encryption_state(protocol: ProtocolKind, thread_id: &str) -> EncryptionState {
    if protocol == ProtocolKind::Sms || protocol == ProtocolKind::Mattermost {
        return EncryptionState::None;
    }
    let devs = list_devices_for_thread(thread_id);
    if devs.is_empty() || devs.iter().any(|d| !d.verified) {
        EncryptionState::EncryptedUnverified
    } else {
        EncryptionState::EncryptedVerified
    }
}

pub struct UnifiedMessagingService {
    sms: sms::SmsBackend,
    xmpp: xmpp::XmppBackend,
    matrix: matrix::MatrixBackend,
    mattermost: mattermost::MattermostBackend,
}

impl Default for UnifiedMessagingService {
    fn default() -> Self {
        Self::new()
    }
}

impl UnifiedMessagingService {
    pub fn new() -> Self {
        Self {
            sms: sms::SmsBackend,
            xmpp: xmpp::XmppBackend,
            matrix: matrix::MatrixBackend,
            mattermost: mattermost::MattermostBackend,
        }
    }

    fn backend(&self, protocol: ProtocolKind) -> &dyn ProtocolBackend {
        match protocol {
            ProtocolKind::Sms => &self.sms,
            ProtocolKind::Xmpp => &self.xmpp,
            ProtocolKind::Matrix => &self.matrix,
            ProtocolKind::Mattermost => &self.mattermost,
        }
    }

    pub fn list_accounts(&self) -> Vec<AccountConfig> {
        let mut accounts: Vec<AccountConfig> = load_json_vec(&accounts_file_path());
        if !accounts.iter().any(|a| a.protocol == ProtocolKind::Sms) {
            accounts.insert(
                0,
                AccountConfig {
                    id: "sms-local".to_string(),
                    protocol: ProtocolKind::Sms,
                    display_name: "Cellular SMS".to_string(),
                    address: "ModemManager".to_string(),
                    server: String::new(),
                    password: String::new(),
                    enabled: true,
                    connected: true,
                    status_note: "SIM / ModemManager".to_string(),
                    matrix_notification_mode: default_matrix_notif_mode(),
                    matrix_at_room_notifications: true,
                    matrix_e2ee_auto_verify: false,
                    matrix_device_id: String::new(),
                    xmpp_resource: default_xmpp_resource(),
                    xmpp_mam_sync: true,
                    xmpp_omemo_enabled: true,
                    sms_delivery_reports: true,
                    sms_auto_mms: true,
                    sms_country_code: String::new(),
                },
            );
        }
        accounts
    }

    pub fn sync_all_accounts(&self) -> Vec<AccountConfig> {
        let mut accounts = self.list_accounts();
        for acc in &mut accounts {
            if acc.enabled {
                self.backend(acc.protocol).sync_account(acc);
            }
        }
        save_json_vec(&accounts_file_path(), &accounts);
        accounts
    }

    pub fn upsert_account(
        &self,
        protocol: ProtocolKind,
        address: &str,
        server: &str,
        password: &str,
    ) -> Result<AccountConfig, String> {
        let addr = address.trim().to_string();
        if addr.is_empty() {
            return Err("Account address (JID or Matrix ID) is required".to_string());
        }
        let mut accounts = self.list_accounts();
        let id = format!("{}-{}", protocol.as_str(), addr.to_ascii_lowercase());
        let mut cfg = AccountConfig {
            id: id.clone(),
            protocol,
            display_name: addr.clone(),
            address: addr,
            server: server.trim().to_string(),
            password: password.to_string(),
            enabled: true,
            connected: false,
            status_note: "Connecting...".to_string(),
            matrix_notification_mode: default_matrix_notif_mode(),
            matrix_at_room_notifications: true,
            matrix_e2ee_auto_verify: false,
            matrix_device_id: String::new(),
            xmpp_resource: default_xmpp_resource(),
            xmpp_mam_sync: true,
            xmpp_omemo_enabled: true,
            sms_delivery_reports: true,
            sms_auto_mms: true,
            sms_country_code: String::new(),
        };
        self.backend(protocol).sync_account(&mut cfg);
        if !cfg.connected {
            let err = if cfg.status_note.is_empty() {
                format!("Failed to sign in to {} account", protocol.short_badge())
            } else {
                cfg.status_note.clone()
            };
            return Err(err);
        }
        if let Some(existing) = accounts.iter_mut().find(|a| a.id == id) {
            *existing = cfg.clone();
        } else {
            accounts.push(cfg.clone());
        }
        save_json_vec(&accounts_file_path(), &accounts);
        Ok(cfg)
    }

    pub fn remove_account(&self, account_id: &str) {
        if account_id == "sms-local" {
            return;
        }
        if account_id.starts_with("matrix-") {
            matrix::logout_account(account_id);
        } else if account_id.starts_with("mattermost-") {
            mattermost::logout_account(account_id);
        }
        let mut accounts = self.list_accounts();
        accounts.retain(|a| a.id != account_id);
        save_json_vec(&accounts_file_path(), &accounts);
    }

    pub fn load_app_settings(&self) -> AppSettings {
        if let Ok(raw) = fs::read_to_string(settings_file_path()) {
            if let Ok(s) = serde_json::from_str::<AppSettings>(&raw) {
                return s;
            }
        }
        AppSettings::default()
    }

    pub fn save_app_settings(&self, settings: &AppSettings) {
        let path = settings_file_path();
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(settings) {
            let _ = fs::write(path, json);
        }
    }

    pub fn media_cache_size_bytes(&self) -> u64 {
        let dir = media_cache_dir();
        let Ok(entries) = fs::read_dir(dir) else {
            return 0;
        };
        entries
            .flatten()
            .filter_map(|e| e.metadata().ok())
            .filter(|m| m.is_file())
            .map(|m| m.len())
            .sum()
    }

    pub fn clear_media_cache(&self) -> u64 {
        let dir = media_cache_dir();
        let bytes = self.media_cache_size_bytes();
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let _ = fs::remove_file(entry.path());
            }
        }
        bytes
    }

    pub fn update_account_settings(&self, updated: AccountConfig) -> Vec<AccountConfig> {
        let mut accounts = self.list_accounts();
        if let Some(existing) = accounts.iter_mut().find(|a| a.id == updated.id) {
            existing.display_name = updated.display_name.trim().to_string();
            existing.server = updated.server.trim().to_string();
            if !updated.password.is_empty() {
                existing.password = updated.password;
            }
            existing.enabled = updated.enabled;
            existing.matrix_notification_mode = updated.matrix_notification_mode;
            existing.matrix_at_room_notifications = updated.matrix_at_room_notifications;
            existing.matrix_e2ee_auto_verify = updated.matrix_e2ee_auto_verify;
            existing.xmpp_resource = updated.xmpp_resource;
            existing.xmpp_mam_sync = updated.xmpp_mam_sync;
            existing.xmpp_omemo_enabled = updated.xmpp_omemo_enabled;
            existing.sms_delivery_reports = updated.sms_delivery_reports;
            existing.sms_auto_mms = updated.sms_auto_mms;
            existing.sms_country_code = updated.sms_country_code;
            if !existing.enabled {
                existing.connected = false;
                existing.status_note = "Disabled".to_string();
            } else if existing.protocol != ProtocolKind::Sms {
                self.backend(existing.protocol).sync_account(existing);
            }
        }
        save_json_vec(&accounts_file_path(), &accounts);
        accounts
    }

    pub fn list_threads(
        &self,
        protocol_filter: Option<ProtocolKind>,
        account_filter: Option<&str>,
        query: &str,
    ) -> Vec<UnifiedThread> {
        let accounts = self.list_accounts();
        let mut all = Vec::new();
        for backend in [
            &self.sms as &dyn ProtocolBackend,
            &self.xmpp,
            &self.matrix,
            &self.mattermost,
        ] {
            if protocol_filter.is_none_or(|p| p == backend.protocol()) {
                all.extend(backend.list_threads(&accounts));
            }
        }
        if let Some(acc) = account_filter.filter(|a| !a.is_empty() && *a != "all") {
            all.retain(|t| t.account_id == acc);
        }
        let q = query.trim().to_lowercase();
        if !q.is_empty() {
            all.retain(|t| {
                t.display_name.to_lowercase().contains(&q)
                    || t.peer_id.to_lowercase().contains(&q)
                    || t.last_message.to_lowercase().contains(&q)
            });
        }
        sort_threads_unread_first(&mut all);
        all
    }

    pub fn messages_for_thread(&self, thread_id: &str, search: &str) -> Vec<UnifiedMessage> {
        let Some((protocol, _, _)) = parse_thread_id(thread_id) else {
            return Vec::new();
        };
        let mut msgs = self.backend(protocol).messages_for_thread(thread_id);
        let q = search.trim().to_lowercase();
        if !q.is_empty() {
            msgs.retain(|m| {
                m.text.to_lowercase().contains(&q) || m.attachment_name.to_lowercase().contains(&q)
            });
        }
        msgs
    }

    pub fn mark_thread_read(&self, thread_id: &str) {
        if let Some((protocol, _, _)) = parse_thread_id(thread_id) {
            self.backend(protocol).mark_thread_read(thread_id);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn send_message(
        &self,
        protocol: ProtocolKind,
        account_id: &str,
        peer_id: &str,
        text: &str,
        reply_to_id: Option<&str>,
        reply_preview: Option<&str>,
        attachment_path: Option<&str>,
    ) -> Result<UnifiedMessage, String> {
        let accounts = self.list_accounts();
        let account = accounts
            .into_iter()
            .find(|a| a.id == account_id && a.protocol == protocol)
            .or_else(|| {
                self.list_accounts()
                    .into_iter()
                    .find(|a| a.protocol == protocol)
            })
            .ok_or_else(|| format!("No {} account configured", protocol.short_badge()))?;
        self.backend(protocol).send_message(
            &account,
            peer_id,
            text,
            reply_to_id,
            reply_preview,
            attachment_path,
        )
    }

    pub fn edit_message(&self, thread_id: &str, msg_id: &str, new_text: &str) -> Result<(), String> {
        let Some((protocol, _, _)) = parse_thread_id(thread_id) else {
            return Err("Invalid thread".to_string());
        };
        self.backend(protocol)
            .edit_message(thread_id, msg_id, new_text)
    }

    pub fn toggle_reaction(&self, thread_id: &str, msg_id: &str, emoji: &str) {
        if let Some((protocol, _, _)) = parse_thread_id(thread_id) {
            self.backend(protocol)
                .toggle_reaction(thread_id, msg_id, emoji);
        }
    }

    pub fn delete_message(&self, thread_id: &str, msg_id: &str) {
        if let Some((protocol, _, _)) = parse_thread_id(thread_id) {
            self.backend(protocol).delete_message(thread_id, msg_id);
        }
    }

    pub fn delete_thread(&self, thread_id: &str) {
        if let Some((protocol, _, _)) = parse_thread_id(thread_id) {
            self.backend(protocol).delete_thread(thread_id);
        }
    }

    pub fn create_or_join_matrix_room(
        &self,
        account_id: &str,
        target: &str,
        room_name: &str,
        encrypted: bool,
    ) -> Result<String, String> {
        matrix::create_or_join_room(account_id, target, room_name, encrypted)
    }

    pub fn accept_matrix_invite(&self, thread_id: &str) -> Result<(), String> {
        matrix::accept_invite(thread_id)
    }

    pub fn invite_matrix_user(&self, thread_id: &str, user_id: &str) -> Result<(), String> {
        matrix::invite_user(thread_id, user_id)
    }

    pub fn load_older_matrix_messages(&self, thread_id: &str) -> Result<usize, String> {
        matrix::load_older_messages(thread_id)
    }

    pub fn send_matrix_typing(&self, thread_id: &str, typing: bool) {
        matrix::send_typing(thread_id, typing);
    }

    pub fn download_matrix_attachment(&self, mxc_url: &str, filename: &str) -> Result<String, String> {
        matrix::download_media(mxc_url, filename)
    }

    pub fn search_public_matrix_rooms(&self, query: &str) -> Result<Vec<PublicRoomRow>, String> {
        matrix::search_public_rooms(query)
    }

    pub fn start_sas_verification(&self, thread_id: &str, device_id: &str) -> Result<String, String> {
        matrix::start_sas_verification(thread_id, device_id)
    }

    pub fn sync_matrix_own_devices(&self, account_id: &str) -> Vec<DeviceIdentity> {
        let devs = matrix::sync_own_devices_for_account(account_id);
        let _ = matrix::request_backup_from_verified_devices(account_id);
        devs
    }

    pub fn pending_sas_verification(
        &self,
    ) -> Option<matrix::verification::PendingVerificationInfo> {
        matrix::verification::current_pending_verification()
    }

    pub fn confirm_sas_verification(&self, txn_id: &str) -> Result<String, String> {
        matrix::verification::confirm_sas_match(txn_id)
    }

    pub fn cancel_sas_verification(&self, txn_id: &str) {
        matrix::verification::cancel_sas(txn_id);
    }

    pub fn list_matrix_room_members(&self, thread_id: &str) -> Result<Vec<RoomMemberRow>, String> {
        matrix::list_room_members(thread_id)
    }

    pub fn restore_matrix_backup(
        &self,
        account_id: &str,
        recovery_key: &str,
    ) -> Result<String, String> {
        matrix::backup::restore_backup_with_recovery_key(account_id, recovery_key)
    }

    pub fn fetch_user_profile(
        &self,
        protocol: ProtocolKind,
        account_id: &str,
        user_id: &str,
    ) -> profiles::CachedUserProfile {
        if protocol == ProtocolKind::Matrix {
            if let Ok(p) = matrix::profile::fetch_user_profile(account_id, user_id) {
                return p;
            }
        }
        if protocol == ProtocolKind::Xmpp {
            xmpp::profile::record_xmpp_profile(account_id, user_id, user_id, "XMPP");
        }
        if let Some(cached) = profiles::get_cached_profile(protocol, user_id) {
            return cached;
        }
        profiles::CachedUserProfile {
            protocol,
            account_id: account_id.to_string(),
            user_id: user_id.to_string(),
            display_name: user_id.to_string(),
            avatar_url: String::new(),
            local_avatar_path: String::new(),
            status_text: protocol.short_badge().to_string(),
            is_blocked: false,
        }
    }

    pub fn start_call(&self, thread_id: &str, is_video: bool) -> Result<String, String> {
        let Some((proto, _acc, peer)) = parse_thread_id(thread_id) else {
            return Err("Invalid thread".to_string());
        };
        match proto {
            ProtocolKind::Sms => {
                crate::platform::dial_number(&peer);
                Ok("sms-dialer".to_string())
            }
            ProtocolKind::Matrix => matrix::calls::start_matrix_call(thread_id, is_video),
            ProtocolKind::Xmpp => {
                let (sid, _stanza) = xmpp::calls::build_jingle_propose_stanza(&peer, is_video);
                Ok(sid)
            }
            ProtocolKind::Mattermost => {
                Err("Calls are not supported for Mattermost channels".to_string())
            }
        }
    }

    pub fn hangup_call(&self, thread_id: &str, call_id: &str) {
        if let Some((proto, _, peer)) = parse_thread_id(thread_id) {
            match proto {
                ProtocolKind::Matrix => {
                    let _ = matrix::calls::hangup_matrix_call(thread_id, call_id);
                }
                ProtocolKind::Xmpp => {
                    let _ = xmpp::calls::build_jingle_retract_stanza(&peer, call_id);
                }
                ProtocolKind::Sms | ProtocolKind::Mattermost => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_unread_threads_always_sort_above_read_threads() {
        let mut threads = vec![
            UnifiedThread {
                id: "sms:+1".to_string(),
                protocol: ProtocolKind::Sms,
                account_id: "sms-local".to_string(),
                peer_id: "+1".to_string(),
                display_name: "Alice".to_string(),
                initials: "A".to_string(),
                last_message: "Read newer".to_string(),
                last_timestamp_secs: 9999,
                unread_count: 0,
                encryption: EncryptionState::None,
                is_group: false,
                is_invite: false,
                can_send: true,
                topic: String::new(),
                typing_label: String::new(),
                can_load_older: false,
            },
            UnifiedThread {
                id: "matrix:m:!room:org".to_string(),
                protocol: ProtocolKind::Matrix,
                account_id: "m".to_string(),
                peer_id: "!room:org".to_string(),
                display_name: "Room".to_string(),
                initials: "R".to_string(),
                last_message: "Unread older".to_string(),
                last_timestamp_secs: 100,
                unread_count: 1,
                encryption: EncryptionState::EncryptedUnverified,
                is_group: true,
                is_invite: false,
                can_send: true,
                topic: String::new(),
                typing_label: String::new(),
                can_load_older: false,
            },
        ];
        sort_threads_unread_first(&mut threads);
        assert_eq!(threads[0].id, "matrix:m:!room:org");
        assert_eq!(threads[1].id, "sms:+1");
    }

    #[test]
    fn test_protocol_filter_parsing() {
        assert_eq!(ProtocolKind::from_filter("All"), None);
        assert_eq!(ProtocolKind::from_filter("SMS"), Some(ProtocolKind::Sms));
        assert_eq!(ProtocolKind::from_filter("XMPP"), Some(ProtocolKind::Xmpp));
        assert_eq!(ProtocolKind::from_filter("Matrix"), Some(ProtocolKind::Matrix));
        assert_eq!(ProtocolKind::from_filter("Mattermost"), Some(ProtocolKind::Mattermost));
        assert_eq!(ProtocolKind::from_filter("MM"), Some(ProtocolKind::Mattermost));
    }
}
