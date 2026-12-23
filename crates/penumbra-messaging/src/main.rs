//! Penumbra Unified Messaging (`penumbra-messaging`)
//! Shell-agnostic unified inbox supporting SMS/MMS, XMPP (OMEMO), and Matrix.

mod platform;
mod protocols;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use clap::Parser;
use slint::{ComponentHandle, Model, ModelRc, Timer, TimerMode, VecModel};

use protocols::{
    self as messaging, profiles::{self, CachedUserProfile}, AccountConfig, AppSettings,
    DeviceIdentity, EncryptionState, ProtocolKind, PublicRoomRow, RoomMemberRow, UnifiedMessage,
    UnifiedMessagingService, UnifiedThread,
};

slint::include_modules!();

#[derive(Parser, Debug)]
#[command(name = "penumbra-messaging", about = "Unified Messaging (SMS, XMPP, Matrix)")]
struct Args {
    /// Optional recipient phone number, JID, or Matrix ID to open immediately
    #[arg(long)]
    to: Option<String>,
}

fn apply_palette(ui: &MessagingWindow) {
    let pal = platform::load_palette();
    ui.set_bg_color(pal.bg);
    ui.set_surface_low(pal.surface_low);
    ui.set_surface_high(pal.surface_high);
    ui.set_primary(pal.primary);
    ui.set_on_primary(pal.on_primary);
    ui.set_primary_container(pal.primary_container);
    ui.set_on_primary_container(pal.on_primary_container);
    ui.set_on_surface(pal.on_surface);
    ui.set_on_surface_variant(pal.on_surface_variant);
}

fn is_video_filename(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower.ends_with(".mp4")
        || lower.ends_with(".mov")
        || lower.ends_with(".webm")
        || lower.ends_with(".mkv")
        || lower.ends_with(".avi")
        || lower.ends_with(".m4v")
        || lower.ends_with(".3gp")
}

fn format_mmss(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

#[derive(Default)]
struct VideoShared {
    playing: bool,
    stop: bool,
    loading: bool,
    seek_to: Option<f64>,
    duration: f64,
    position: f64,
    latest_frame: Option<(u32, u32, Vec<u8>)>,
    error: Option<String>,
}

fn probe_video_info(path: &str) -> (u32, u32, f64) {
    let out = std::process::Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height:format=duration",
            "-of",
            "json",
            path,
        ])
        .output();
    if let Ok(o) = out {
        if o.status.success() {
            if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&o.stdout) {
                let w = v.pointer("/streams/0/width").and_then(|x| x.as_u64()).unwrap_or(480) as u32;
                let h = v.pointer("/streams/0/height").and_then(|x| x.as_u64()).unwrap_or(270) as u32;
                let dur = v
                    .pointer("/format/duration")
                    .and_then(|x| x.as_str())
                    .and_then(|s| s.parse::<f64>().ok())
                    .unwrap_or(0.0);
                let scale_w = w.min(480).max(2) & !1;
                let scale_h = ((h as f64 * scale_w as f64 / w.max(1) as f64).round() as u32).max(2) & !1;
                return (scale_w, scale_h, dur);
            }
        }
    }
    (480, 270, 0.0)
}

fn spawn_video_decoder(shared: std::sync::Arc<std::sync::Mutex<VideoShared>>, url: String, filename: String) {
    std::thread::spawn(move || {
        use std::io::Read;
        let local_path = if std::path::Path::new(&url).exists() {
            Ok(url.clone())
        } else if url.starts_with("mxc://") {
            messaging::matrix::download_media(&url, &filename)
        } else if url.starts_with("http://") || url.starts_with("https://") {
            let dest = messaging::messaging_dir().join("media_cache").join(format!("vid_{}", filename));
            if dest.exists() {
                Ok(dest.to_string_lossy().to_string())
            } else {
                let _ = std::fs::create_dir_all(dest.parent().unwrap_or_else(|| std::path::Path::new(".")));
                let agent = ureq::Agent::new_with_config(
                    ureq::config::Config::builder()
                        .timeout_global(Some(Duration::from_secs(30)))
                        .build(),
                );
                match agent.get(&url).call() {
                    Ok(mut resp) => match resp.body_mut().read_to_vec() {
                        Ok(bytes) => {
                            let _ = std::fs::write(&dest, &bytes);
                            Ok(dest.to_string_lossy().to_string())
                        }
                        Err(e) => Err(format!("Video read failed: {e}")),
                    },
                    Err(e) => Err(format!("Video download failed: {e}")),
                }
            }
        } else {
            Err("Unsupported video source".to_string())
        };

        let path = match local_path {
            Ok(p) => p,
            Err(e) => {
                if let Ok(mut g) = shared.lock() {
                    g.loading = false;
                    g.playing = false;
                    g.error = Some(e);
                }
                return;
            }
        };

        let (w, h, dur) = probe_video_info(&path);
        let frame_bytes = (w as usize) * (h as usize) * 4;
        if let Ok(mut g) = shared.lock() {
            g.duration = dur;
            g.loading = false;
            g.playing = true;
        }

        let mut start_pos = 0.0f64;
        loop {
            let (stop, playing, seek_req) = {
                let mut g = shared.lock().unwrap_or_else(|e| e.into_inner());
                let sq = g.seek_to.take();
                (g.stop, g.playing, sq)
            };
            if stop {
                break;
            }
            if let Some(s) = seek_req {
                start_pos = s.clamp(0.0, dur.max(0.0));
                if let Ok(mut g) = shared.lock() {
                    g.position = start_pos;
                }
            }
            if !playing {
                std::thread::sleep(Duration::from_millis(40));
                continue;
            }

            let mut child = match std::process::Command::new("ffmpeg")
                .args([
                    "-v",
                    "error",
                    "-ss",
                    &format!("{start_pos:.3}"),
                    "-i",
                    &path,
                    "-vf",
                    &format!("scale={w}:{h}"),
                    "-r",
                    "20",
                    "-f",
                    "rawvideo",
                    "-pix_fmt",
                    "rgba",
                    "-",
                ])
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn()
            {
                Ok(c) => c,
                Err(e) => {
                    if let Ok(mut g) = shared.lock() {
                        g.playing = false;
                        g.error = Some(format!("ffmpeg failed: {e}"));
                    }
                    break;
                }
            };

            let Some(mut stdout) = child.stdout.take() else {
                let _ = child.kill();
                break;
            };
            let mut buf = vec![0u8; frame_bytes];
            let mut frame_idx = 0u64;
            loop {
                let (stop, playing, seek_req) = {
                    let g = shared.lock().unwrap_or_else(|e| e.into_inner());
                    (g.stop, g.playing, g.seek_to.is_some())
                };
                if stop || !playing || seek_req {
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
                if stdout.read_exact(&mut buf).is_err() {
                    let _ = child.wait();
                    if let Ok(mut g) = shared.lock() {
                        g.playing = false;
                        if dur > 0.0 {
                            g.position = dur;
                        }
                    }
                    start_pos = 0.0;
                    break;
                }
                frame_idx += 1;
                let pos = start_pos + (frame_idx as f64) / 20.0;
                start_pos = pos;
                if let Ok(mut g) = shared.lock() {
                    g.position = pos;
                    g.latest_frame = Some((w, h, buf.clone()));
                }
                std::thread::sleep(Duration::from_millis(48));
            }
        }
    });
}

fn format_rel(ts: u64) -> String {
    let diff = platform::now_epoch_secs().saturating_sub(ts);
    if diff < 60 {
        "Now".to_string()
    } else if diff < 3600 {
        format!("{}m", diff / 60)
    } else if diff < 86400 {
        format!("{}h", diff / 3600)
    } else {
        format!("{}d", diff / 86400)
    }
}

fn format_reactions(m: &UnifiedMessage) -> String {
    m.reactions
        .iter()
        .map(|r| format!("{} {}", r.emoji, r.count))
        .collect::<Vec<_>>()
        .join("  ")
}

fn apply_accounts_to_ui(ui: &MessagingWindow, accounts: &[AccountConfig]) {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    accounts.len().hash(&mut hasher);
    for a in accounts {
        a.id.hash(&mut hasher);
        a.protocol.as_str().hash(&mut hasher);
        a.display_name.hash(&mut hasher);
        a.address.hash(&mut hasher);
        a.server.hash(&mut hasher);
        a.enabled.hash(&mut hasher);
        a.connected.hash(&mut hasher);
        a.status_note.hash(&mut hasher);
    }
    let sig = hasher.finish();
    let unchanged = LAST_ACCOUNTS_SIG.with(|c| {
        let prev = c.get();
        c.set(Some(sig));
        prev == Some(sig)
    });
    if unchanged {
        return;
    }
    let rows: Vec<AccountItem> = accounts
        .iter()
        .map(|a| AccountItem {
            id: a.id.clone().into(),
            protocol: a.protocol.short_badge().into(),
            display_name: a.display_name.clone().into(),
            address: a.address.clone().into(),
            server: a.server.clone().into(),
            enabled: a.enabled,
            connected: a.connected,
            status_note: a.status_note.clone().into(),
            matrix_notification_mode: a.matrix_notification_mode.clone().into(),
            matrix_at_room: a.matrix_at_room_notifications,
            matrix_e2ee_auto_verify: a.matrix_e2ee_auto_verify,
            matrix_device_id: a.matrix_device_id.clone().into(),
            xmpp_resource: a.xmpp_resource.clone().into(),
            xmpp_mam_sync: a.xmpp_mam_sync,
            xmpp_omemo_enabled: a.xmpp_omemo_enabled,
            sms_delivery_reports: a.sms_delivery_reports,
            sms_auto_mms: a.sms_auto_mms,
            sms_country_code: a.sms_country_code.clone().into(),
        })
        .collect();
    ui.set_accounts(ModelRc::from(Rc::new(VecModel::from(rows))));
    let mut avail: Vec<slint::SharedString> = vec!["All".into()];
    for (label, proto) in [
        ("SMS", ProtocolKind::Sms),
        ("XMPP", ProtocolKind::Xmpp),
        ("Matrix", ProtocolKind::Matrix),
        ("Mattermost", ProtocolKind::Mattermost),
    ] {
        if accounts.iter().any(|a| a.protocol == proto && a.enabled) {
            avail.push(label.into());
        }
    }
    let cur_pf: String = ui.get_protocol_filter().into();
    if !avail.iter().any(|p| p.as_str() == cur_pf) {
        ui.set_protocol_filter("All".into());
    }
    ui.set_available_protocols(ModelRc::from(Rc::new(VecModel::from(avail))));
    refresh_filtered_accounts(ui);
}

fn refresh_filtered_accounts(ui: &MessagingWindow) {
    let pf = ProtocolKind::from_filter(&ui.get_protocol_filter());
    let cur_af: String = ui.get_account_filter().into();
    let all = ui.get_accounts();
    let mut filtered = Vec::new();
    for i in 0..slint::Model::row_count(&all) {
        if let Some(item) = slint::Model::row_data(&all, i) {
            let matches = match pf {
                None => true,
                Some(p) => item.protocol.as_str() == p.short_badge(),
            };
            if matches {
                filtered.push(item);
            }
        }
    }
    if cur_af != "all" && !filtered.iter().any(|a| a.id.as_str() == cur_af) {
        ui.set_account_filter("all".into());
    }
    ui.set_filtered_accounts(ModelRc::from(Rc::new(VecModel::from(filtered))));
}

fn format_cache_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn apply_settings_to_ui(ui: &MessagingWindow, s: &AppSettings, cache_bytes: u64) {
    ui.set_pref_send_typing(s.send_typing);
    ui.set_pref_send_read_receipts(s.send_read_receipts);
    ui.set_pref_notifications(s.notifications_enabled);
    ui.set_pref_auto_download_media(s.auto_download_media);
    ui.set_pref_convert_emojis(s.convert_emojis);
    ui.set_pref_text_scale(s.text_scale.clone().into());
    ui.set_media_cache_label(format_cache_bytes(cache_bytes).into());
}

const MAX_CACHED_IMAGES: usize = 256;
const MAX_UI_MESSAGES: usize = 50;

thread_local! {
    static IMAGE_CACHE: RefCell<(VecDeque<String>, HashMap<String, slint::Image>)> =
        RefCell::new((VecDeque::new(), HashMap::new()));
    static LAST_ACCOUNTS_SIG: Cell<Option<u64>> = const { Cell::new(None) };
    static LAST_THREADS_SIG: Cell<Option<(u64, String)>> = const { Cell::new(None) };
    static LAST_MESSAGES_SIG: Cell<Option<(u64, String)>> = const { Cell::new(None) };
    static LAST_DEVICES_SIG: Cell<Option<u64>> = const { Cell::new(None) };
    static SPACE_FILTER: RefCell<Option<HashSet<String>>> = const { RefCell::new(None) };
}

fn cache_slint_image_insert(key: String, img: slint::Image) {
    IMAGE_CACHE.with(|c| {
        let mut guard = c.borrow_mut();
        if !guard.1.contains_key(&key) {
            if guard.0.len() >= MAX_CACHED_IMAGES {
                if let Some(evicted) = guard.0.pop_front() {
                    guard.1.remove(&evicted);
                }
            }
            guard.0.push_back(key.clone());
            guard.1.insert(key, img);
        }
    });
}

fn load_cached_thumb_image(path: &str, max_dim: u32) -> Option<slint::Image> {
    if path.is_empty() {
        return None;
    }
    let cache_key = format!("{max_dim}:{path}");
    if let Some(hit) = IMAGE_CACHE.with(|c| c.borrow().1.get(&cache_key).cloned()) {
        return Some(hit);
    }

    let src_path = std::path::Path::new(path);
    let mut h = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut h);
    max_dim.hash(&mut h);
    if let Ok(meta) = std::fs::metadata(src_path) {
        if let Ok(mtime) = meta.modified() {
            if let Ok(dur) = mtime.duration_since(std::time::UNIX_EPOCH) {
                dur.as_secs().hash(&mut h);
            }
        }
    }
    let thumb_dir = messaging::messaging_dir().join("media_cache").join("thumbs");
    let _ = std::fs::create_dir_all(&thumb_dir);
    let thumb_path = thumb_dir.join(format!("{:x}_{max_dim}.png", h.finish()));

    if !thumb_path.exists() {
        if let Ok(reader) = image::ImageReader::open(src_path).and_then(|r| Ok(r.with_guessed_format())) {
            if let Ok(r) = reader {
                if let Ok(decoded) = r.decode() {
                    if decoded.width() > max_dim || decoded.height() > max_dim {
                        let resized = decoded.thumbnail(max_dim, max_dim);
                        let _ = resized.save(&thumb_path);
                    }
                }
            }
        }
    }

    let load_target = if thumb_path.exists() { thumb_path.as_path() } else { src_path };
    let loaded = slint::Image::load_from_path(load_target).ok()?;
    cache_slint_image_insert(cache_key, loaded.clone());
    Some(loaded)
}

fn load_cached_slint_image(path: &str) -> Option<slint::Image> {
    load_cached_thumb_image(path, 720)
}

fn clear_cached_slint_images() {
    IMAGE_CACHE.with(|c| {
        let mut guard = c.borrow_mut();
        guard.0.clear();
        guard.1.clear();
    });
    LAST_THREADS_SIG.with(|c| c.set(None));
    LAST_MESSAGES_SIG.with(|c| c.set(None));
}

fn load_avatar_slint_image(protocol: ProtocolKind, user_id: &str) -> (bool, slint::Image, String) {
    if let Some(mut prof) = profiles::get_cached_profile(protocol, user_id) {
        let mut img = if !prof.local_avatar_path.is_empty() {
            load_cached_thumb_image(&prof.local_avatar_path, 128)
        } else {
            None
        };
        if img.is_none() && !prof.local_avatar_path.is_empty() {
            if let Ok(bytes) = std::fs::read(&prof.local_avatar_path) {
                let real_ext = if bytes.starts_with(b"\xff\xd8\xff") {
                    Some("jpg")
                } else if bytes.starts_with(b"GIF8") {
                    Some("gif")
                } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
                    Some("webp")
                } else {
                    None
                };
                if let Some(ext) = real_ext {
                    let fixed_path = std::path::Path::new(&prof.local_avatar_path).with_extension(ext);
                    if std::fs::write(&fixed_path, &bytes).is_ok() {
                        let _ = std::fs::remove_file(&prof.local_avatar_path);
                        prof.local_avatar_path = fixed_path.to_string_lossy().to_string();
                        profiles::upsert_cached_profile(prof.clone());
                        img = load_cached_thumb_image(&prof.local_avatar_path, 128);
                    }
                }
            }
        }
        return (img.is_some(), img.unwrap_or_default(), prof.display_name);
    }
    (false, slint::Image::default(), String::new())
}

fn threads_signature(threads: &[UnifiedThread]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    threads.len().hash(&mut h);
    for t in threads {
        t.id.hash(&mut h);
        t.display_name.hash(&mut h);
        t.last_message.hash(&mut h);
        format_rel(t.last_timestamp_secs).hash(&mut h);
        t.unread_count.hash(&mut h);
        t.encryption.as_str().hash(&mut h);
        t.is_invite.hash(&mut h);
        t.topic.hash(&mut h);
        t.typing_label.hash(&mut h);
        t.can_load_older.hash(&mut h);
        t.can_send.hash(&mut h);
        if let Some(p) = profiles::get_cached_profile(t.protocol, &t.peer_id) {
            p.local_avatar_path.hash(&mut h);
            p.display_name.hash(&mut h);
        }
    }
    h.finish()
}

fn apply_threads_to_ui(ui: &MessagingWindow, threads: &[UnifiedThread]) {
    let space_set = SPACE_FILTER.with(|s| s.borrow().clone());
    let in_space: Vec<UnifiedThread>;
    let threads = match space_set {
        Some(set) if ui.get_protocol_filter() == "Matrix" => {
            in_space = threads.iter().filter(|t| set.contains(&t.id)).cloned().collect();
            &in_space[..]
        }
        _ => threads,
    };
    let active_tid: String = ui.get_active_thread_id().into();
    let sig = threads_signature(threads);
    let unchanged = LAST_THREADS_SIG.with(|c| {
        let prev = c.take();
        let same = prev.as_ref().is_some_and(|(s, tid)| *s == sig && *tid == active_tid);
        c.set(Some((sig, active_tid.clone())));
        same
    });
    if unchanged {
        return;
    }
    let rows: Vec<ThreadRow> = threads
        .iter()
        .map(|t| {
            let (has_avatar, avatar_image, cached_name) = load_avatar_slint_image(t.protocol, &t.peer_id);
            let dname = if !t.display_name.is_empty() && t.display_name != t.peer_id {
                t.display_name.clone()
            } else if !cached_name.is_empty() {
                cached_name
            } else {
                t.display_name.clone()
            };
            let preview: String = t.last_message.split_whitespace().collect::<Vec<_>>().join(" ");
            ThreadRow {
                thread_id: t.id.clone().into(),
                protocol: t.protocol.short_badge().into(),
                account_id: t.account_id.clone().into(),
                peer_id: t.peer_id.clone().into(),
                display_name: dname.into(),
                initials: t.initials.clone().into(),
                has_avatar,
                avatar_image,
                last_message: preview.into(),
                time_label: format_rel(t.last_timestamp_secs).into(),
                unread_count: t.unread_count as i32,
                encryption: t.encryption.as_str().into(),
                is_group: t.is_group,
                is_invite: t.is_invite,
                topic: t.topic.clone().into(),
                typing_label: t.typing_label.clone().into(),
                can_load_older: t.can_load_older,
                can_send: t.can_send,
            }
        })
        .collect();
    if let Some(cur) = threads.iter().find(|t| t.id == active_tid) {
        let (has_av, av_img, _) = load_avatar_slint_image(cur.protocol, &cur.peer_id);
        ui.set_active_peer_name(cur.display_name.clone().into());
        ui.set_active_peer_initials(cur.initials.clone().into());
        ui.set_active_has_avatar(has_av);
        ui.set_active_peer_avatar(av_img);
        ui.set_active_topic(cur.topic.clone().into());
        ui.set_active_typing_label(cur.typing_label.clone().into());
        ui.set_active_is_invite(cur.is_invite);
        ui.set_active_is_group(cur.is_group);
        ui.set_active_can_load_older(cur.can_load_older);
        ui.set_active_can_send(cur.can_send);
    }
    let cur_threads = ui.get_threads();
    if let Some(vec_model) = cur_threads.as_any().downcast_ref::<VecModel<ThreadRow>>() {
        if vec_model.row_count() == rows.len() {
            for (i, r) in rows.into_iter().enumerate() {
                vec_model.set_row_data(i, r);
            }
            return;
        }
    }
    ui.set_threads(ModelRc::from(Rc::new(VecModel::from(rows))));
}

fn format_date_sep(ts: u64) -> String {
    let now = platform::now_epoch_secs();
    let day_now = now / 86400;
    let day_ts = ts / 86400;
    if day_ts >= day_now {
        "Today".to_string()
    } else if day_now - day_ts == 1 {
        "Yesterday".to_string()
    } else {
        format!("{}d ago", day_now - day_ts)
    }
}

fn messages_signature(
    msgs: &[UnifiedMessage],
    receipts: &HashMap<String, Vec<String>>,
    pinned: &[String],
) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    pinned.hash(&mut h);
    msgs.len().hash(&mut h);
    for m in msgs {
        m.id.hash(&mut h);
        m.poll_json.hash(&mut h);
        m.thread_root_id.hash(&mut h);
        m.text.hash(&mut h);
        m.edited.hash(&mut h);
        m.delivery_status.as_str().hash(&mut h);
        m.local_image_path.hash(&mut h);
        m.reactions.len().hash(&mut h);
        for r in &m.reactions {
            r.emoji.hash(&mut h);
            r.count.hash(&mut h);
            r.by_me.hash(&mut h);
        }
        if let Some(uids) = receipts.get(&m.id) {
            uids.len().hash(&mut h);
            for u in uids {
                u.hash(&mut h);
            }
        }
        let sender_key = if m.sender_name.is_empty() { &m.peer_id } else { &m.sender_name };
        if let Some(p) = profiles::get_cached_profile(m.protocol, sender_key) {
            p.local_avatar_path.hash(&mut h);
            p.display_name.hash(&mut h);
        }
    }
    h.finish()
}

fn apply_messages_to_ui(ui: &MessagingWindow, msgs: &[UnifiedMessage]) {
    let window_start = msgs.len().saturating_sub(MAX_UI_MESSAGES);
    let windowed = &msgs[window_start..];
    let active_tid: String = ui.get_active_thread_id().into();
    let receipts = if active_tid.starts_with("matrix:") {
        messaging::matrix::read_receipts_for_thread(&active_tid)
    } else {
        HashMap::new()
    };
    let pinned_ids = if active_tid.starts_with("matrix:") {
        messaging::matrix::pinned_events(&active_tid)
    } else {
        Vec::new()
    };
    let mut thread_counts: HashMap<&str, i32> = HashMap::new();
    for m in msgs {
        if !m.thread_root_id.is_empty() {
            *thread_counts.entry(m.thread_root_id.as_str()).or_insert(0) += 1;
        }
    }
    let sig = messages_signature(windowed, &receipts, &pinned_ids);
    let pinned_banner = match pinned_ids.iter().rev().find_map(|id| msgs.iter().find(|m| m.id == *id)) {
        Some(m) => {
            let snip: String = m.text.chars().take(80).collect();
            if pinned_ids.len() > 1 {
                format!("{} pinned: {}", pinned_ids.len(), snip)
            } else {
                format!("Pinned: {snip}")
            }
        }
        None => String::new(),
    };
    ui.set_pinned_banner(pinned_banner.into());
    let unchanged = LAST_MESSAGES_SIG.with(|c| {
        let prev = c.take();
        let same = prev.as_ref().is_some_and(|(s, tid)| *s == sig && *tid == active_tid);
        c.set(Some((sig, active_tid)));
        same
    });
    if unchanged {
        return;
    }

    let mut prev_day: Option<u64> = None;
    let mut prev_sender: Option<(bool, String, u64)> = None;
    let bubbles: Vec<ChatBubble> = windowed
        .iter()
        .map(|m| {
            let loaded_img = if !m.local_image_path.is_empty() {
                load_cached_slint_image(&m.local_image_path)
            } else {
                None
            };
            let sender_key = if m.sender_name.is_empty() { &m.peer_id } else { &m.sender_name };
            let (has_sender_avatar, sender_avatar, cached_sender_name) =
                load_avatar_slint_image(m.protocol, sender_key);
            let display_sender = if !cached_sender_name.is_empty() {
                cached_sender_name
            } else {
                m.sender_name.clone()
            };
            let sender_initials: String = display_sender
                .trim_start_matches(['@', '!'])
                .chars()
                .take(2)
                .collect::<String>()
                .to_uppercase();
            let day = m.timestamp_secs / 86400;
            let date_separator = if prev_day != Some(day) {
                prev_day = Some(day);
                format_date_sep(m.timestamp_secs)
            } else {
                String::new()
            };
            let show_sender_header = match &prev_sender {
                Some((out, sk, ts))
                    if date_separator.is_empty()
                        && *out == m.outgoing
                        && sk == sender_key
                        && m.timestamp_secs.saturating_sub(*ts) < 300 =>
                {
                    false
                }
                _ => true,
            };
            prev_sender = Some((m.outgoing, sender_key.clone(), m.timestamp_secs));
            let (display_text, display_reply_preview, display_quote_text) = if !m.reply_to_id.is_empty() {
                let mut clean = m.text.as_str();
                if clean.starts_with("> ") {
                    if let Some(pos) = clean.find("\n\n") {
                        clean = clean[pos + 2..].trim_start();
                    }
                }
                let prev = if !m.reply_preview.is_empty() {
                    m.reply_preview.clone()
                } else if let Some(parent) = msgs.iter().find(|p| p.id == m.reply_to_id) {
                    let s = parent
                        .sender_name
                        .trim_start_matches('@')
                        .split(':')
                        .next()
                        .unwrap_or(&parent.sender_name);
                    let snip: String = parent.text.chars().take(72).collect();
                    if s.is_empty() { snip } else { format!("{s}: {snip}") }
                } else {
                    "Reply".to_string()
                };
                (clean.to_string(), prev, String::new())
            } else if m.text.starts_with("> ") {
                let mut quotes = Vec::new();
                let mut rest_offset = 0usize;
                for line in m.text.split_inclusive('\n') {
                    let t = line.trim_end_matches(['\r', '\n']);
                    if t.starts_with("> ") || t == ">" {
                        quotes.push(t.strip_prefix("> ").unwrap_or("").to_string());
                        rest_offset += line.len();
                    } else if t.trim().is_empty() && !quotes.is_empty() {
                        rest_offset += line.len();
                        break;
                    } else {
                        break;
                    }
                }
                let rest = m.text[rest_offset..].trim_start().to_string();
                let q = quotes.join("\n");
                (rest, String::new(), q)
            } else {
                (m.text.clone(), m.reply_preview.clone(), String::new())
            };
            let trimmed_disp = display_text.trim();
            let (final_text, is_code) = if trimmed_disp.starts_with("```")
                && trimmed_disp.ends_with("```")
                && trimmed_disp.len() >= 6
            {
                let inner = trimmed_disp
                    .trim_start_matches('`')
                    .trim_end_matches('`')
                    .trim();
                (inner.to_string(), true)
            } else if trimmed_disp.starts_with('`')
                && trimmed_disp.ends_with('`')
                && trimmed_disp.len() >= 2
                && !trimmed_disp[1..trimmed_disp.len() - 1].contains('`')
            {
                (trimmed_disp[1..trimmed_disp.len() - 1].to_string(), true)
            } else {
                (display_text, false)
            };
            let seen_list: Vec<String> = receipts
                .get(&m.id)
                .map(|uids| {
                    uids.iter()
                        .map(|uid| {
                            let label = profiles::get_cached_profile(ProtocolKind::Matrix, uid)
                                .map(|p| p.display_name)
                                .filter(|n| !n.is_empty())
                                .unwrap_or_else(|| uid.trim_start_matches('@').to_string());
                            label.chars().take(2).collect::<String>().to_uppercase()
                        })
                        .collect()
                })
                .unwrap_or_default();
            let seen_by_1 = seen_list.first().cloned().unwrap_or_default();
            let seen_by_2 = seen_list.get(1).cloned().unwrap_or_default();
            let seen_by_3 = seen_list.get(2).cloned().unwrap_or_default();
            let seen_by_extra = seen_list.len().saturating_sub(3) as i32;
            ChatBubble {
                id: m.id.clone().into(),
                sender_id: sender_key.clone().into(),
                sender_name: display_sender.into(),
                sender_initials: sender_initials.into(),
                has_sender_avatar,
                sender_avatar,
                show_sender_header,
                date_separator: date_separator.into(),
                text: final_text.into(),
                outgoing: m.outgoing,
                time_label: format_rel(m.timestamp_secs).into(),
                edited: m.edited,
                reply_preview: display_reply_preview.into(),
                quote_text: display_quote_text.into(),
                is_code,
                attachment_name: m.attachment_name.clone().into(),
                attachment_url: m.attachment_url.clone().into(),
                has_image: loaded_img.is_some(),
                is_video: is_video_filename(&m.attachment_name),
                image: loaded_img.unwrap_or_default(),
                is_encrypted: m.encryption != EncryptionState::None,
                reactions_text: format_reactions(m).into(),
                delivery_status: m.delivery_status.as_str().into(),
                error_detail: m.error_detail.clone().into(),
                seen_by_1: seen_by_1.into(),
                seen_by_2: seen_by_2.into(),
                seen_by_3: seen_by_3.into(),
                seen_by_extra,
                thread_replies: thread_counts.get(m.id.as_str()).copied().unwrap_or(0),
                pinned: pinned_ids.contains(&m.id),
                poll_options: ModelRc::from(Rc::new(VecModel::from(
                    if m.poll_json.is_empty() {
                        Vec::new()
                    } else {
                        messaging::matrix::poll_options(&m.poll_json)
                            .into_iter()
                            .map(|(id, label, votes, fraction, mine, ended)| PollOption {
                                id: id.into(),
                                label: label.into(),
                                votes,
                                fraction,
                                mine,
                                ended,
                            })
                            .collect::<Vec<_>>()
                    },
                ))),
            }
        })
        .collect();
    let cur_msgs = ui.get_messages();
    if let Some(vec_model) = cur_msgs.as_any().downcast_ref::<VecModel<ChatBubble>>() {
        let old_len = vec_model.row_count();
        if old_len == bubbles.len() {
            for (i, b) in bubbles.into_iter().enumerate() {
                vec_model.set_row_data(i, b);
            }
            return;
        } else if old_len + 1 == bubbles.len()
            && old_len > 0
            && vec_model
                .row_data(old_len - 1)
                .is_some_and(|last| last.id == bubbles[old_len - 1].id)
        {
            vec_model.push(bubbles.into_iter().last().expect("non-empty"));
            return;
        }
    }
    ui.set_messages(ModelRc::from(Rc::new(VecModel::from(bubbles))));
}

fn apply_devices_to_ui(ui: &MessagingWindow, devs: &[DeviceIdentity]) {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    devs.len().hash(&mut h);
    for d in devs {
        d.device_id.hash(&mut h);
        d.label.hash(&mut h);
        d.fingerprint.hash(&mut h);
        d.verified.hash(&mut h);
    }
    let sig = h.finish();
    let unchanged = LAST_DEVICES_SIG.with(|c| {
        let same = c.get() == Some(sig);
        c.set(Some(sig));
        same
    });
    if unchanged {
        return;
    }

    let rows: Vec<DeviceRow> = devs
        .iter()
        .map(|d| DeviceRow {
            device_id: d.device_id.clone().into(),
            label: d.label.clone().into(),
            fingerprint: d.fingerprint.clone().into(),
            verified: d.verified,
        })
        .collect();
    ui.set_devices(ModelRc::from(Rc::new(VecModel::from(rows))));
    let enc = if devs.is_empty() {
        "none"
    } else if devs.iter().any(|d| !d.verified) {
        "unverified"
    } else {
        "verified"
    };
    ui.set_active_encryption(enc.into());
}

fn reload_contact_suggestions(ui: &MessagingWindow, query: &str) {
    let q = query.trim().to_lowercase();
    let rows: Vec<ContactPickRow> = platform::load_contacts()
        .into_iter()
        .filter(|c| {
            q.is_empty()
                || c.name.to_lowercase().contains(&q)
                || c.phone.to_lowercase().contains(&q)
        })
        .map(|c| ContactPickRow {
            initials: c.initials().into(),
            name: c.name.into(),
            phone: c.phone.into(),
        })
        .collect();
    ui.set_contact_suggestions(ModelRc::from(Rc::new(VecModel::from(rows))));
}

enum WorkerCmd {
    Sync {
        protocol_filter: Option<ProtocolKind>,
        account_filter: String,
        query: String,
        active_thread: String,
        chat_search: String,
    },
    OpenThread {
        thread_id: String,
        protocol_filter: Option<ProtocolKind>,
        account_filter: String,
        query: String,
        chat_search: String,
    },
    SendMessage {
        protocol: ProtocolKind,
        account_id: String,
        peer_id: String,
        text: String,
        reply_to_id: String,
        reply_preview: String,
        attachment_path: String,
        protocol_filter: Option<ProtocolKind>,
        account_filter: String,
        query: String,
        chat_search: String,
    },
    EditMessage {
        thread_id: String,
        msg_id: String,
        new_text: String,
        protocol_filter: Option<ProtocolKind>,
        account_filter: String,
        query: String,
        chat_search: String,
    },
    ToggleReaction {
        thread_id: String,
        msg_id: String,
        emoji: String,
        protocol_filter: Option<ProtocolKind>,
        account_filter: String,
        query: String,
        chat_search: String,
    },
    DeleteMessage {
        thread_id: String,
        msg_id: String,
        protocol_filter: Option<ProtocolKind>,
        account_filter: String,
        query: String,
        chat_search: String,
    },
    MatrixAction {
        thread_id: String,
        msg_id: String,
        option_id: String,
        protocol_filter: Option<ProtocolKind>,
        account_filter: String,
        query: String,
        chat_search: String,
    },
    DeleteThread {
        thread_id: String,
        protocol_filter: Option<ProtocolKind>,
        account_filter: String,
        query: String,
    },
    CreateOrJoinMatrixRoom {
        account_id: String,
        target: String,
        room_name: String,
        encrypted: bool,
        protocol_filter: Option<ProtocolKind>,
        account_filter: String,
        query: String,
        chat_search: String,
    },
    AcceptInvite {
        thread_id: String,
        protocol_filter: Option<ProtocolKind>,
        account_filter: String,
        query: String,
        chat_search: String,
    },
    InviteUser {
        thread_id: String,
        user_id: String,
    },
    LoadOlder {
        thread_id: String,
        protocol_filter: Option<ProtocolKind>,
        account_filter: String,
        query: String,
        chat_search: String,
    },
    SendTyping {
        thread_id: String,
        typing: bool,
    },
    DownloadMedia {
        mxc_url: String,
        filename: String,
    },
    SearchPublicRooms {
        query: String,
    },
    StartSas {
        thread_id: String,
        device_id: String,
    },
    ConfirmSas {
        txn_id: String,
    },
    CancelSas {
        txn_id: String,
    },
    RestoreMatrixBackup {
        target_id: String,
        recovery_key: String,
        protocol_filter: Option<ProtocolKind>,
        account_filter: String,
        query: String,
        chat_search: String,
    },
    UpsertAccount {
        protocol: ProtocolKind,
        address: String,
        server: String,
        password: String,
    },
    RemoveAccount {
        account_id: String,
    },
    UpdateAccountSettings {
        account: AccountConfig,
    },
    SaveAppSettings {
        settings: AppSettings,
    },
    ClearMediaCache,
    InspectUserProfile {
        protocol: ProtocolKind,
        thread_id: String,
        user_id: String,
        fallback_name: String,
    },
    StartCall {
        thread_id: String,
        peer_id: String,
        is_video: bool,
    },
    HangupCall {
        thread_id: String,
        call_id: String,
    },
    ToggleBlockUser {
        protocol: ProtocolKind,
        user_id: String,
    },
    LoadRoomMembers {
        thread_id: String,
    },
    SetDeviceVerified {
        thread_id: String,
        device_id: String,
        verified: bool,
        protocol_filter: Option<ProtocolKind>,
        account_filter: String,
        query: String,
        chat_search: String,
    },
    LoadAccountDevices {
        account_id: String,
    },
}

enum WorkerEvt {
    InboxSnapshot {
        accounts: Vec<AccountConfig>,
        threads: Vec<UnifiedThread>,
    },
    ThreadLoaded {
        thread_id: String,
        messages: Vec<UnifiedMessage>,
        devices: Vec<DeviceIdentity>,
        threads: Vec<UnifiedThread>,
    },
    OpenNewThread {
        thread_id: String,
        messages: Vec<UnifiedMessage>,
        devices: Vec<DeviceIdentity>,
        threads: Vec<UnifiedThread>,
    },
    SendResult {
        thread_id: String,
        result: Result<(), String>,
        messages: Vec<UnifiedMessage>,
        threads: Vec<UnifiedThread>,
    },
    AccountSaved {
        accounts: Vec<AccountConfig>,
        error: String,
    },
    PublicRoomsLoaded(Vec<PublicRoomRow>),
    CacheCleared(String),
    UserProfileLoaded(CachedUserProfile),
    CallStarted {
        protocol: String,
        peer_id: String,
        peer_name: String,
        is_video: bool,
        call_id: String,
    },
    SasUpdated(Option<messaging::matrix::verification::PendingVerificationInfo>),
    RoomMembersLoaded(Vec<RoomMemberRow>),
    DevicesLoaded(Vec<DeviceIdentity>),
    InfoOrError(String),
}

fn current_filters(ui: &MessagingWindow) -> (Option<ProtocolKind>, String, String, String) {
    let pf = ProtocolKind::from_filter(&ui.get_protocol_filter());
    let af: String = ui.get_account_filter().into();
    let q: String = ui.get_thread_search().into();
    let cs: String = ui.get_chat_search().into();
    (pf, af, q, cs)
}

fn open_thread_state(ui: &MessagingWindow, thread_id: &str) {
    let Some((proto, acc, peer)) = messaging::parse_thread_id(thread_id) else {
        return;
    };
    ui.set_active_thread_id(thread_id.into());
    ui.set_active_protocol(proto.short_badge().into());
    ui.set_active_account_id(acc.into());
    ui.set_active_peer(peer.clone().into());
    let display = if proto == ProtocolKind::Sms {
        platform::resolve_contact_name(&peer).unwrap_or_default()
    } else {
        let model = ui.get_threads();
        if let Some(r) = (0..model.row_count())
            .filter_map(|i| model.row_data(i))
            .find(|r| r.thread_id.as_str() == thread_id)
        {
            ui.set_active_peer_initials(r.initials.clone());
            ui.set_active_has_avatar(r.has_avatar);
            ui.set_active_peer_avatar(r.avatar_image.clone());
            ui.set_active_topic(r.topic.clone());
            ui.set_active_is_group(r.is_group);
            ui.set_active_can_load_older(r.can_load_older);
            r.display_name.to_string()
        } else {
            ui.set_active_peer_initials(
                peer.chars().take(2).collect::<String>().to_uppercase().into(),
            );
            ui.set_active_has_avatar(false);
            ui.set_active_topic("".into());
            ui.set_active_can_load_older(false);
            String::new()
        }
    };
    ui.set_active_peer_name(display.into());
    ui.set_composing_new(false);
    ui.set_status_banner("".into());
    ui.set_reply_to_id("".into());
    ui.set_reply_preview("".into());
    ui.set_edit_msg_id("".into());
    ui.set_pending_attachment_path("".into());
    ui.set_pending_attachment_name("".into());
    ui.set_chat_search("".into());
    ui.set_show_chat_search(false);
    ui.set_show_room_info_sheet(false);
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt().with_max_level(tracing::Level::INFO).init();
    let args = Args::parse();

    let lang = platform::active_lang_code();
    let _ = slint::select_bundled_translation(if lang == "en" { "" } else { &lang });

    let ui = MessagingWindow::new()?;
    let low_fx = std::env::var("PENUMBRA_LOW_FX").as_deref() == Ok("1")
        || std::env::var("SLINT_BACKEND")
            .map(|b| b.to_ascii_lowercase().contains("software"))
            .unwrap_or(false);
    ui.set_low_fx(low_fx);
    apply_palette(&ui);
    reload_contact_suggestions(&ui, "");

    let svc = UnifiedMessagingService::new();
    apply_accounts_to_ui(&ui, &svc.list_accounts());
    apply_settings_to_ui(&ui, &svc.load_app_settings(), svc.media_cache_size_bytes());
    apply_threads_to_ui(&ui, &svc.list_threads(None, None, ""));

    if let Some(target) = args.to {
        let trimmed = target.trim().to_string();
        let (proto, acc_id, peer) = if trimmed.contains('@') {
            let acc = svc
                .list_accounts()
                .into_iter()
                .find(|a| a.protocol == ProtocolKind::Xmpp)
                .map(|a| a.id)
                .unwrap_or_else(|| "xmpp-default".to_string());
            (ProtocolKind::Xmpp, acc, trimmed)
        } else {
            (
                ProtocolKind::Sms,
                "sms-local".to_string(),
                platform::normalize_phone(&trimmed),
            )
        };
        let tid = messaging::make_thread_id(proto, &acc_id, &peer);
        svc.mark_thread_read(&tid);
        open_thread_state(&ui, &tid);
        apply_messages_to_ui(&ui, &svc.messages_for_thread(&tid, ""));
        apply_devices_to_ui(&ui, &messaging::list_devices_for_thread(&tid));
    }

    let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCmd>();
    let (sync_tx, sync_rx) = mpsc::channel::<WorkerCmd>();
    let (evt_tx, evt_rx) = mpsc::channel::<WorkerEvt>();

    // Dedicated background sync thread so user actions (send, open chat, reactions) never block behind /sync
    {
        let sync_evt_tx = evt_tx.clone();
        std::thread::spawn(move || {
            let service = UnifiedMessagingService::new();
            while let Ok(cmd) = sync_rx.recv() {
                if let WorkerCmd::Sync {
                    protocol_filter,
                    account_filter,
                    query,
                    active_thread,
                    chat_search,
                } = cmd
                {
                    if !active_thread.is_empty() {
                        let _ = service.sync_all_accounts();
                        service.mark_thread_read(&active_thread);
                        let msgs = service.messages_for_thread(&active_thread, &chat_search);
                        let mut devs = messaging::list_devices_for_thread(&active_thread);
                        if let Some((ProtocolKind::Matrix, acc_id, _)) =
                            messaging::parse_thread_id(&active_thread)
                        {
                            let own =
                                messaging::list_devices_for_thread(&format!("matrix-own:{acc_id}"));
                            for d in own {
                                if !devs.iter().any(|x| x.device_id == d.device_id) {
                                    devs.push(d);
                                }
                            }
                        }
                        let threads =
                            service.list_threads(protocol_filter, Some(&account_filter), &query);
                        let _ = sync_evt_tx.send(WorkerEvt::ThreadLoaded {
                            thread_id: active_thread,
                            messages: msgs,
                            devices: devs,
                            threads,
                        });
                    } else {
                        let accounts = service.sync_all_accounts();
                        let threads =
                            service.list_threads(protocol_filter, Some(&account_filter), &query);
                        let _ = sync_evt_tx.send(WorkerEvt::InboxSnapshot { accounts, threads });
                    }
                    let _ = sync_evt_tx.send(WorkerEvt::SasUpdated(service.pending_sas_verification()));
                }
            }
        });
    }

    std::thread::spawn(move || {
        let service = UnifiedMessagingService::new();
        while let Ok(cmd) = cmd_rx.recv() {
            match cmd {
                WorkerCmd::Sync {
                    protocol_filter,
                    account_filter,
                    query,
                    active_thread,
                    chat_search,
                } => {
                    if !active_thread.is_empty() {
                        let _ = service.sync_all_accounts();
                        service.mark_thread_read(&active_thread);
                        let msgs = service.messages_for_thread(&active_thread, &chat_search);
                        let mut devs = messaging::list_devices_for_thread(&active_thread);
                    if let Some((ProtocolKind::Matrix, acc_id, _)) = messaging::parse_thread_id(&active_thread) {
                        let own = messaging::list_devices_for_thread(&format!("matrix-own:{acc_id}"));
                        for d in own {
                            if !devs.iter().any(|x| x.device_id == d.device_id) {
                                devs.push(d);
                            }
                        }
                    }
                        let threads =
                            service.list_threads(protocol_filter, Some(&account_filter), &query);
                        let _ = evt_tx.send(WorkerEvt::ThreadLoaded {
                            thread_id: active_thread,
                            messages: msgs,
                            devices: devs,
                            threads,
                        });
                    } else {
                        let accounts = service.sync_all_accounts();
                        let threads =
                            service.list_threads(protocol_filter, Some(&account_filter), &query);
                        let _ = evt_tx.send(WorkerEvt::InboxSnapshot { accounts, threads });
                    }
                    let _ = evt_tx.send(WorkerEvt::SasUpdated(service.pending_sas_verification()));
                }
                WorkerCmd::OpenThread {
                    thread_id,
                    protocol_filter,
                    account_filter,
                    query,
                    chat_search,
                } => {
                    service.mark_thread_read(&thread_id);
                    let tid_bg = thread_id.clone();
                    std::thread::spawn(move || {
                        let _ = messaging::matrix::backfill_thread_images(&tid_bg);
                    });
                    let messages = service.messages_for_thread(&thread_id, &chat_search);
                    let mut devices = messaging::list_devices_for_thread(&thread_id);
                    if let Some((ProtocolKind::Matrix, acc_id, _)) =
                        messaging::parse_thread_id(&thread_id)
                    {
                        for d in messaging::list_devices_for_thread(&format!("matrix-own:{acc_id}"))
                        {
                            if !devices.iter().any(|x| x.device_id == d.device_id) {
                                devices.push(d);
                            }
                        }
                    }
                    let threads =
                        service.list_threads(protocol_filter, Some(&account_filter), &query);
                    let _ = evt_tx.send(WorkerEvt::ThreadLoaded {
                        thread_id,
                        messages,
                        devices,
                        threads,
                    });
                }
                WorkerCmd::SendMessage {
                    protocol,
                    account_id,
                    peer_id,
                    text,
                    reply_to_id,
                    reply_preview,
                    attachment_path,
                    protocol_filter,
                    account_filter,
                    query,
                    chat_search,
                } => {
                    let tid = messaging::make_thread_id(protocol, &account_id, &peer_id);
                    let res = service
                        .send_message(
                            protocol,
                            &account_id,
                            &peer_id,
                            &text,
                            (!reply_to_id.is_empty()).then_some(reply_to_id.as_str()),
                            (!reply_preview.is_empty()).then_some(reply_preview.as_str()),
                            (!attachment_path.is_empty()).then_some(attachment_path.as_str()),
                        )
                        .map(|_| ());
                    let messages = service.messages_for_thread(&tid, &chat_search);
                    let threads =
                        service.list_threads(protocol_filter, Some(&account_filter), &query);
                    let _ = evt_tx.send(WorkerEvt::SendResult {
                        thread_id: tid,
                        result: res,
                        messages,
                        threads,
                    });
                }
                WorkerCmd::EditMessage {
                    thread_id,
                    msg_id,
                    new_text,
                    protocol_filter,
                    account_filter,
                    query,
                    chat_search,
                } => {
                    if let Err(err) = service.edit_message(&thread_id, &msg_id, &new_text) {
                        let _ = evt_tx.send(WorkerEvt::InfoOrError(err));
                    }
                    let messages = service.messages_for_thread(&thread_id, &chat_search);
                    let devices = messaging::list_devices_for_thread(&thread_id);
                    let threads =
                        service.list_threads(protocol_filter, Some(&account_filter), &query);
                    let _ = evt_tx.send(WorkerEvt::ThreadLoaded {
                        thread_id,
                        messages,
                        devices,
                        threads,
                    });
                }
                WorkerCmd::ToggleReaction {
                    thread_id,
                    msg_id,
                    emoji,
                    protocol_filter,
                    account_filter,
                    query,
                    chat_search,
                } => {
                    service.toggle_reaction(&thread_id, &msg_id, &emoji);
                    let messages = service.messages_for_thread(&thread_id, &chat_search);
                    let devices = messaging::list_devices_for_thread(&thread_id);
                    let threads =
                        service.list_threads(protocol_filter, Some(&account_filter), &query);
                    let _ = evt_tx.send(WorkerEvt::ThreadLoaded {
                        thread_id,
                        messages,
                        devices,
                        threads,
                    });
                }
                WorkerCmd::MatrixAction {
                    thread_id,
                    msg_id,
                    option_id,
                    protocol_filter,
                    account_filter,
                    query,
                    chat_search,
                } => {
                    let res = if option_id.is_empty() {
                        messaging::matrix::toggle_pin(&thread_id, &msg_id)
                    } else {
                        messaging::matrix::vote_poll(&thread_id, &msg_id, &option_id)
                    };
                    if let Err(e) = res {
                        eprintln!("matrix action failed: {e}");
                    }
                    let messages = service.messages_for_thread(&thread_id, &chat_search);
                    let devices = messaging::list_devices_for_thread(&thread_id);
                    let threads =
                        service.list_threads(protocol_filter, Some(&account_filter), &query);
                    let _ = evt_tx.send(WorkerEvt::ThreadLoaded {
                        thread_id,
                        messages,
                        devices,
                        threads,
                    });
                }
                WorkerCmd::DeleteMessage {
                    thread_id,
                    msg_id,
                    protocol_filter,
                    account_filter,
                    query,
                    chat_search,
                } => {
                    service.delete_message(&thread_id, &msg_id);
                    let messages = service.messages_for_thread(&thread_id, &chat_search);
                    let devices = messaging::list_devices_for_thread(&thread_id);
                    let threads =
                        service.list_threads(protocol_filter, Some(&account_filter), &query);
                    let _ = evt_tx.send(WorkerEvt::ThreadLoaded {
                        thread_id,
                        messages,
                        devices,
                        threads,
                    });
                }
                WorkerCmd::DeleteThread {
                    thread_id,
                    protocol_filter,
                    account_filter,
                    query,
                } => {
                    service.delete_thread(&thread_id);
                    let accounts = service.list_accounts();
                    let threads =
                        service.list_threads(protocol_filter, Some(&account_filter), &query);
                    let _ = evt_tx.send(WorkerEvt::InboxSnapshot { accounts, threads });
                }
                WorkerCmd::CreateOrJoinMatrixRoom {
                    account_id,
                    target,
                    room_name,
                    encrypted,
                    protocol_filter,
                    account_filter,
                    query,
                    chat_search,
                } => {
                    match service.create_or_join_matrix_room(
                        &account_id,
                        &target,
                        &room_name,
                        encrypted,
                    ) {
                        Ok(tid) => {
                            let messages = service.messages_for_thread(&tid, &chat_search);
                            let devices = messaging::list_devices_for_thread(&tid);
                            let threads = service.list_threads(
                                protocol_filter,
                                Some(&account_filter),
                                &query,
                            );
                            let _ = evt_tx.send(WorkerEvt::OpenNewThread {
                                thread_id: tid,
                                messages,
                                devices,
                                threads,
                            });
                        }
                        Err(e) => {
                            let _ = evt_tx.send(WorkerEvt::InfoOrError(e));
                        }
                    }
                }
                WorkerCmd::AcceptInvite {
                    thread_id,
                    protocol_filter,
                    account_filter,
                    query,
                    chat_search,
                } => {
                    if let Err(e) = service.accept_matrix_invite(&thread_id) {
                        let _ = evt_tx.send(WorkerEvt::InfoOrError(e));
                    }
                    let messages = service.messages_for_thread(&thread_id, &chat_search);
                    let devices = messaging::list_devices_for_thread(&thread_id);
                    let threads =
                        service.list_threads(protocol_filter, Some(&account_filter), &query);
                    let _ = evt_tx.send(WorkerEvt::ThreadLoaded {
                        thread_id,
                        messages,
                        devices,
                        threads,
                    });
                }
                WorkerCmd::InviteUser { thread_id, user_id } => {
                    match service.invite_matrix_user(&thread_id, &user_id) {
                        Ok(()) => {
                            let _ = evt_tx.send(WorkerEvt::InfoOrError(format!(
                                "Invited {user_id}"
                            )));
                        }
                        Err(e) => {
                            let _ = evt_tx.send(WorkerEvt::InfoOrError(e));
                        }
                    }
                }
                WorkerCmd::LoadOlder {
                    thread_id,
                    protocol_filter,
                    account_filter,
                    query,
                    chat_search,
                } => {
                    let res = if thread_id.starts_with("mm:") {
                        messaging::mattermost::load_older_posts(&thread_id).map(|_| ())
                    } else {
                        service.load_older_matrix_messages(&thread_id).map(|_| ())
                    };
                    if let Err(e) = res {
                        let _ = evt_tx.send(WorkerEvt::InfoOrError(e));
                    }
                    let messages = service.messages_for_thread(&thread_id, &chat_search);
                    let devices = messaging::list_devices_for_thread(&thread_id);
                    let threads =
                        service.list_threads(protocol_filter, Some(&account_filter), &query);
                    let _ = evt_tx.send(WorkerEvt::ThreadLoaded {
                        thread_id,
                        messages,
                        devices,
                        threads,
                    });
                }
                WorkerCmd::SendTyping { thread_id, typing } => {
                    if thread_id.starts_with("mm:") {
                        if typing {
                            messaging::mattermost::send_typing(&thread_id);
                        }
                    } else {
                        service.send_matrix_typing(&thread_id, typing);
                    }
                }
                WorkerCmd::DownloadMedia { mxc_url, filename } => {
                    match service.download_matrix_attachment(&mxc_url, &filename) {
                        Ok(path) => {
                            let _ = evt_tx.send(WorkerEvt::InfoOrError(format!("Saved to {path}")));
                        }
                        Err(e) => {
                            let _ = evt_tx.send(WorkerEvt::InfoOrError(e));
                        }
                    }
                }
                WorkerCmd::SearchPublicRooms { query } => {
                    match service.search_public_matrix_rooms(&query) {
                        Ok(rooms) => {
                            let _ = evt_tx.send(WorkerEvt::PublicRoomsLoaded(rooms));
                        }
                        Err(e) => {
                            let _ = evt_tx.send(WorkerEvt::InfoOrError(e));
                        }
                    }
                }
                WorkerCmd::StartSas {
                    thread_id,
                    device_id,
                } => {
                    match service.start_sas_verification(&thread_id, &device_id) {
                        Ok(msg) => {
                            let _ = evt_tx.send(WorkerEvt::InfoOrError(msg));
                            let _ = evt_tx.send(WorkerEvt::SasUpdated(service.pending_sas_verification()));
                        }
                        Err(e) => {
                            let _ = evt_tx.send(WorkerEvt::InfoOrError(e));
                        }
                    }
                }
                WorkerCmd::ConfirmSas { txn_id } => {
                    match service.confirm_sas_verification(&txn_id) {
                        Ok(msg) => {
                            let _ = evt_tx.send(WorkerEvt::InfoOrError(msg));
                        }
                        Err(e) => {
                            let _ = evt_tx.send(WorkerEvt::InfoOrError(e));
                        }
                    }
                    let _ = evt_tx.send(WorkerEvt::SasUpdated(service.pending_sas_verification()));
                }
                WorkerCmd::CancelSas { txn_id } => {
                    service.cancel_sas_verification(&txn_id);
                    let _ = evt_tx.send(WorkerEvt::SasUpdated(service.pending_sas_verification()));
                }
                WorkerCmd::LoadAccountDevices { account_id } => {
                    let clean_acc = if let Some((_, acc_id, _)) =
                        protocols::parse_thread_id(&account_id)
                    {
                        acc_id
                    } else {
                        account_id
                    };
                    let devs = service.sync_matrix_own_devices(&clean_acc);
                    let _ = evt_tx.send(WorkerEvt::DevicesLoaded(devs));
                }
                WorkerCmd::RestoreMatrixBackup {
                    target_id,
                    recovery_key,
                    protocol_filter,
                    account_filter,
                    query,
                    chat_search,
                } => {
                    let account_id = if let Some((_, acc_id, _)) =
                        protocols::parse_thread_id(&target_id)
                    {
                        acc_id
                    } else if !target_id.trim().is_empty() {
                        target_id.clone()
                    } else {
                        service
                            .list_accounts()
                            .into_iter()
                            .find(|a| a.protocol == ProtocolKind::Matrix)
                            .map(|a| a.id)
                            .unwrap_or_default()
                    };
                    if account_id.is_empty() {
                        let _ = evt_tx.send(WorkerEvt::InfoOrError(
                            "No Matrix account configured".to_string(),
                        ));
                    } else {
                        match service.restore_matrix_backup(&account_id, &recovery_key) {
                            Ok(msg) => {
                                let _ = evt_tx.send(WorkerEvt::InfoOrError(msg));
                                let threads = service.list_threads(
                                    protocol_filter,
                                    Some(&account_filter),
                                    &query,
                                );
                                let _ = evt_tx.send(WorkerEvt::InboxSnapshot {
                                    threads: threads.clone(),
                                    accounts: service.list_accounts(),
                                });
                                if protocols::parse_thread_id(&target_id).is_some() {
                                    let _ = evt_tx.send(WorkerEvt::ThreadLoaded {
                                        thread_id: target_id.clone(),
                                        messages: service
                                            .messages_for_thread(&target_id, &chat_search),
                                        devices: messaging::list_devices_for_thread(&target_id),
                                        threads,
                                    });
                                }
                            }
                            Err(e) => {
                                let _ = evt_tx.send(WorkerEvt::InfoOrError(e));
                            }
                        }
                    }
                }
                WorkerCmd::UpsertAccount {
                    protocol,
                    address,
                    server,
                    password,
                } => {
                    let err = match service.upsert_account(protocol, &address, &server, &password)
                    {
                        Ok(_) => String::new(),
                        Err(e) => e,
                    };
                    let _ = evt_tx.send(WorkerEvt::AccountSaved {
                        accounts: service.list_accounts(),
                        error: err,
                    });
                }
                WorkerCmd::RemoveAccount { account_id } => {
                    service.remove_account(&account_id);
                    let _ = evt_tx.send(WorkerEvt::AccountSaved {
                        accounts: service.list_accounts(),
                        error: String::new(),
                    });
                }
                WorkerCmd::UpdateAccountSettings { account } => {
                    let accounts = service.update_account_settings(account);
                    let _ = evt_tx.send(WorkerEvt::AccountSaved {
                        accounts,
                        error: String::new(),
                    });
                }
                WorkerCmd::SaveAppSettings { settings } => {
                    service.save_app_settings(&settings);
                }
                WorkerCmd::ClearMediaCache => {
                    let freed = service.clear_media_cache();
                    let _ = evt_tx.send(WorkerEvt::CacheCleared(format_cache_bytes(
                        service.media_cache_size_bytes(),
                    )));
                    let _ = evt_tx.send(WorkerEvt::InfoOrError(format!(
                        "Cleared {} of cached media",
                        format_cache_bytes(freed)
                    )));
                }
                WorkerCmd::InspectUserProfile {
                    protocol,
                    thread_id,
                    user_id,
                    fallback_name,
                } => {
                    let acc_id = messaging::parse_thread_id(&thread_id)
                        .map(|(_, a, _)| a)
                        .unwrap_or_default();
                    let mut prof = service.fetch_user_profile(protocol, &acc_id, &user_id);
                    if prof.display_name.is_empty() {
                        prof.display_name = fallback_name;
                    }
                    let _ = evt_tx.send(WorkerEvt::UserProfileLoaded(prof));
                }
                WorkerCmd::StartCall {
                    thread_id,
                    peer_id,
                    is_video,
                } => {
                    match service.start_call(&thread_id, is_video) {
                        Ok(call_id) => {
                            let proto = messaging::parse_thread_id(&thread_id)
                                .map(|(p, _, _)| p)
                                .unwrap_or(ProtocolKind::Matrix);
                            let peer_name = profiles::get_cached_profile(proto, &peer_id)
                                .map(|p| p.display_name)
                                .filter(|s| !s.is_empty())
                                .unwrap_or_else(|| peer_id.clone());
                            let _ = evt_tx.send(WorkerEvt::CallStarted {
                                protocol: proto.short_badge().to_string(),
                                peer_id,
                                peer_name,
                                is_video,
                                call_id,
                            });
                        }
                        Err(e) => {
                            let _ = evt_tx.send(WorkerEvt::InfoOrError(e));
                        }
                    }
                }
                WorkerCmd::HangupCall { thread_id, call_id } => {
                    service.hangup_call(&thread_id, &call_id);
                }
                WorkerCmd::ToggleBlockUser { protocol, user_id } => {
                    let mut prof = profiles::get_cached_profile(protocol, &user_id).unwrap_or(
                        CachedUserProfile {
                            protocol,
                            account_id: String::new(),
                            user_id: user_id.clone(),
                            display_name: user_id.clone(),
                            avatar_url: String::new(),
                            local_avatar_path: String::new(),
                            status_text: String::new(),
                            is_blocked: false,
                        },
                    );
                    prof.is_blocked = !prof.is_blocked;
                    profiles::upsert_cached_profile(prof.clone());
                    let _ = evt_tx.send(WorkerEvt::UserProfileLoaded(prof));
                }
                WorkerCmd::LoadRoomMembers { thread_id } => {
                    match service.list_matrix_room_members(&thread_id) {
                        Ok(members) => {
                            let _ = evt_tx.send(WorkerEvt::RoomMembersLoaded(members));
                        }
                        Err(e) => {
                            let _ = evt_tx.send(WorkerEvt::InfoOrError(e));
                        }
                    }
                }
                WorkerCmd::SetDeviceVerified {
                    thread_id,
                    device_id,
                    verified,
                    protocol_filter,
                    account_filter,
                    query,
                    chat_search,
                } => {
                    messaging::set_device_verified(&thread_id, &device_id, verified);
                    let messages = service.messages_for_thread(&thread_id, &chat_search);
                    let devices = messaging::list_devices_for_thread(&thread_id);
                    let threads =
                        service.list_threads(protocol_filter, Some(&account_filter), &query);
                    let _ = evt_tx.send(WorkerEvt::ThreadLoaded {
                        thread_id,
                        messages,
                        devices,
                        threads,
                    });
                }
            }
        }
    });

    {
        let weak = ui.as_weak();
        ui.on_open_spaces(move || {
            if let Some(w) = weak.upgrade() {
                let rows: Vec<SpaceRow> = messaging::matrix::list_spaces()
                    .into_iter()
                    .map(|s| {
                        let peer = messaging::parse_thread_id(&s.thread_id).map(|p| p.2).unwrap_or_default();
                        let (has_avatar, avatar_image, _) = load_avatar_slint_image(ProtocolKind::Matrix, &peer);
                        SpaceRow {
                            thread_id: s.thread_id.into(),
                            name: s.name.into(),
                            initials: s.initials.into(),
                            room_count: s.children.len() as i32,
                            has_avatar,
                            avatar_image,
                        }
                    })
                    .collect();
                w.set_spaces(ModelRc::from(Rc::new(VecModel::from(rows))));
            }
        });
    }

    {
        let weak = ui.as_weak();
        let svc_space = UnifiedMessagingService::new();
        ui.on_select_space(move |thread_id| {
            if let Some(w) = weak.upgrade() {
                let tid: String = thread_id.into();
                let picked = messaging::matrix::list_spaces().into_iter().find(|s| s.thread_id == tid);
                match picked {
                    Some(s) => {
                        w.set_active_space_id(tid.into());
                        w.set_active_space_name(s.name.into());
                        SPACE_FILTER.with(|f| *f.borrow_mut() = Some(s.children.into_iter().collect()));
                    }
                    None => {
                        w.set_active_space_id("".into());
                        w.set_active_space_name("".into());
                        SPACE_FILTER.with(|f| *f.borrow_mut() = None);
                    }
                }
                LAST_THREADS_SIG.with(|c| c.set(None));
                let (pf, af, q, _) = current_filters(&w);
                apply_threads_to_ui(&w, &svc_space.list_threads(pf, Some(&af), &q));
            }
        });
    }

    {
        let weak = ui.as_weak();
        let svc_filter = UnifiedMessagingService::new();
        ui.on_filter_changed(move || {
            if let Some(w) = weak.upgrade() {
                refresh_filtered_accounts(&w);
                let (pf, af, q, cs) = current_filters(&w);
                let threads = svc_filter.list_threads(pf, Some(&af), &q);
                apply_threads_to_ui(&w, &threads);
                let active_tid: String = w.get_active_thread_id().into();
                if !active_tid.is_empty() {
                    let msgs = svc_filter.messages_for_thread(&active_tid, &cs);
                    apply_messages_to_ui(&w, &msgs);
                }
            }
        });
    }

    {
        let weak = ui.as_weak();
        ui.on_recipient_filter_changed(move |q| {
            if let Some(w) = weak.upgrade() {
                reload_contact_suggestions(&w, &q);
            }
        });
    }

    {
        let tx = cmd_tx.clone();
        let weak = ui.as_weak();
        let svc_open = UnifiedMessagingService::new();
        ui.on_open_thread(move |thread_id| {
            if let Some(w) = weak.upgrade() {
                let tid: String = thread_id.into();
                let unread = {
                    let model = w.get_threads();
                    (0..model.row_count())
                        .filter_map(|i| model.row_data(i))
                        .find(|r| r.thread_id.as_str() == tid)
                        .map_or(0, |r| r.unread_count)
                };
                open_thread_state(&w, &tid);
                // Never show the previous chat while the worker loads this one.
                LAST_MESSAGES_SIG.with(|c| c.set(None));
                w.set_messages(ModelRc::from(Rc::new(VecModel::<ChatBubble>::default())));
                let local = svc_open.messages_for_thread(&tid, "");
                let window = &local[local.len().saturating_sub(MAX_UI_MESSAGES)..];
                let incoming: Vec<&UnifiedMessage> = window.iter().filter(|m| !m.outgoing).collect();
                let first_unread = if unread > 0 && !incoming.is_empty() {
                    incoming[incoming.len().saturating_sub(unread as usize)].id.clone()
                } else {
                    String::new()
                };
                w.set_unread_on_open(if first_unread.is_empty() { 0 } else { unread });
                w.set_first_unread_id(first_unread.into());
                apply_messages_to_ui(&w, &local);
                let (pf, af, q, cs) = current_filters(&w);
                let _ = tx.send(WorkerCmd::OpenThread {
                    thread_id: tid,
                    protocol_filter: pf,
                    account_filter: af,
                    query: q,
                    chat_search: cs,
                });
            }
        });
    }

    {
        let tx = cmd_tx.clone();
        let weak = ui.as_weak();
        ui.on_start_new_chat(move |protocol, recipient| {
            if let Some(w) = weak.upgrade() {
                let proto = ProtocolKind::from_filter(&protocol).unwrap_or(ProtocolKind::Sms);
                let raw: String = recipient.into();
                if proto == ProtocolKind::Matrix {
                    let (pf, af, q, cs) = current_filters(&w);
                    let _ = tx.send(WorkerCmd::CreateOrJoinMatrixRoom {
                        account_id: af.clone(),
                        target: raw,
                        room_name: w.get_new_room_name().into(),
                        encrypted: w.get_new_room_encrypted(),
                        protocol_filter: pf,
                        account_filter: af,
                        query: q,
                        chat_search: cs,
                    });
                    return;
                }
                let peer = if proto == ProtocolKind::Sms {
                    platform::normalize_phone(&raw)
                } else {
                    raw.trim().to_string()
                };
                if peer.is_empty() {
                    return;
                }
                let svc_local = UnifiedMessagingService::new();
                let acc_id = svc_local
                    .list_accounts()
                    .into_iter()
                    .find(|a| a.protocol == proto)
                    .map(|a| a.id)
                    .unwrap_or_else(|| format!("{}-default", proto.as_str()));
                let tid = if proto == ProtocolKind::Mattermost {
                    match messaging::mattermost::create_or_join_channel(&acc_id, &peer) {
                        Ok(t) => t,
                        Err(e) => {
                            w.set_status_banner(e.into());
                            return;
                        }
                    }
                } else {
                    messaging::make_thread_id(proto, &acc_id, &peer)
                };
                open_thread_state(&w, &tid);
                let (pf, af, q, cs) = current_filters(&w);
                let _ = tx.send(WorkerCmd::OpenThread {
                    thread_id: tid,
                    protocol_filter: pf,
                    account_filter: af,
                    query: q,
                    chat_search: cs,
                });
            }
        });
    }

    {
        let tx = cmd_tx.clone();
        let weak = ui.as_weak();
        ui.on_create_matrix_room(move |target, room_name, encrypted| {
            if let Some(w) = weak.upgrade() {
                let (pf, af, q, cs) = current_filters(&w);
                let _ = tx.send(WorkerCmd::CreateOrJoinMatrixRoom {
                    account_id: af.clone(),
                    target: target.into(),
                    room_name: room_name.into(),
                    encrypted,
                    protocol_filter: pf,
                    account_filter: af,
                    query: q,
                    chat_search: cs,
                });
            }
        });
    }

    {
        let tx = cmd_tx.clone();
        let weak = ui.as_weak();
        ui.on_accept_invite(move |thread_id| {
            if let Some(w) = weak.upgrade() {
                let (pf, af, q, cs) = current_filters(&w);
                let _ = tx.send(WorkerCmd::AcceptInvite {
                    thread_id: thread_id.into(),
                    protocol_filter: pf,
                    account_filter: af,
                    query: q,
                    chat_search: cs,
                });
            }
        });
    }

    {
        let tx = cmd_tx.clone();
        let weak = ui.as_weak();
        ui.on_invite_user(move |thread_id, user_id| {
            if let Some(w) = weak.upgrade() {
                w.set_invite_user_id("".into());
                let _ = tx.send(WorkerCmd::InviteUser {
                    thread_id: thread_id.into(),
                    user_id: user_id.into(),
                });
            }
        });
    }

    {
        let tx = cmd_tx.clone();
        let weak = ui.as_weak();
        ui.on_load_older_messages(move |thread_id| {
            if let Some(w) = weak.upgrade() {
                let (pf, af, q, cs) = current_filters(&w);
                let _ = tx.send(WorkerCmd::LoadOlder {
                    thread_id: thread_id.into(),
                    protocol_filter: pf,
                    account_filter: af,
                    query: q,
                    chat_search: cs,
                });
            }
        });
    }

    {
        let tx = cmd_tx.clone();
        let weak = ui.as_weak();
        ui.on_send_typing(move |typing| {
            if let Some(w) = weak.upgrade() {
                let tid: String = w.get_active_thread_id().into();
                if tid.starts_with("matrix:") {
                    let _ = tx.send(WorkerCmd::SendTyping {
                        thread_id: tid,
                        typing,
                    });
                }
            }
        });
    }

    let active_video: Rc<std::cell::RefCell<Option<std::sync::Arc<std::sync::Mutex<VideoShared>>>>> =
        Rc::new(std::cell::RefCell::new(None));

    {
        let weak = ui.as_weak();
        let vid_slot = active_video.clone();
        ui.on_open_video_viewer(move |url, title, sender, time| {
            if let Some(old) = vid_slot.borrow_mut().take() {
                if let Ok(mut g) = old.lock() {
                    g.stop = true;
                }
            }
            let shared = std::sync::Arc::new(std::sync::Mutex::new(VideoShared {
                loading: true,
                ..Default::default()
            }));
            *vid_slot.borrow_mut() = Some(shared.clone());
            if let Some(w) = weak.upgrade() {
                let s_str: String = sender.into();
                let t_str: String = time.into();
                let sub = if s_str.is_empty() { t_str } else { format!("{s_str} · {t_str}") };
                w.set_viewer_is_video(true);
                w.set_viewer_video_loading(true);
                w.set_viewer_video_playing(false);
                w.set_viewer_video_progress(0.0);
                w.set_viewer_video_time("0:00 / 0:00".into());
                w.set_viewer_title(title.clone());
                w.set_viewer_subtitle(sub.into());
                w.set_viewer_mxc_url(url.clone());
                w.set_viewer_image(slint::Image::default());
                w.set_viewer_show_header(true);
                w.set_show_image_viewer(true);
            }
            spawn_video_decoder(shared, url.into(), title.into());
        });
    }

    {
        let weak = ui.as_weak();
        let vid_slot = active_video.clone();
        ui.on_toggle_video_playback(move || {
            if let Some(shared) = vid_slot.borrow().as_ref() {
                let mut g = shared.lock().unwrap_or_else(|e| e.into_inner());
                g.playing = !g.playing;
                let playing = g.playing;
                if let Some(w) = weak.upgrade() {
                    w.set_viewer_video_playing(playing);
                }
            }
        });
    }

    {
        let vid_slot = active_video.clone();
        ui.on_seek_video(move |frac| {
            if let Some(shared) = vid_slot.borrow().as_ref() {
                let mut g = shared.lock().unwrap_or_else(|e| e.into_inner());
                let target = (frac as f64).clamp(0.0, 1.0) * g.duration;
                g.seek_to = Some(target);
            }
        });
    }

    {
        let weak = ui.as_weak();
        let vid_slot = active_video.clone();
        ui.on_close_media_viewer(move || {
            if let Some(old) = vid_slot.borrow_mut().take() {
                if let Ok(mut g) = old.lock() {
                    g.stop = true;
                }
            }
            if let Some(w) = weak.upgrade() {
                w.set_viewer_video_playing(false);
                w.set_show_image_viewer(false);
            }
        });
    }

    {
        let tx = cmd_tx.clone();
        ui.on_download_attachment(move |url, name| {
            let _ = tx.send(WorkerCmd::DownloadMedia {
                mxc_url: url.into(),
                filename: name.into(),
            });
        });
    }

    {
        let tx = cmd_tx.clone();
        ui.on_search_public_rooms(move |q| {
            let _ = tx.send(WorkerCmd::SearchPublicRooms { query: q.into() });
        });
    }

    {
        let tx = cmd_tx.clone();
        ui.on_start_sas_verification(move |tid, did| {
            let _ = tx.send(WorkerCmd::StartSas {
                thread_id: tid.into(),
                device_id: did.into(),
            });
        });
    }

    {
        let tx = cmd_tx.clone();
        ui.on_confirm_sas_match(move |txn_id| {
            let _ = tx.send(WorkerCmd::ConfirmSas {
                txn_id: txn_id.into(),
            });
        });
    }

    {
        let tx = cmd_tx.clone();
        ui.on_cancel_sas(move |txn_id| {
            let _ = tx.send(WorkerCmd::CancelSas {
                txn_id: txn_id.into(),
            });
        });
    }

    {
        let tx = cmd_tx.clone();
        ui.on_load_account_devices(move |account_id| {
            let _ = tx.send(WorkerCmd::LoadAccountDevices {
                account_id: account_id.into(),
            });
        });
    }

    {
        let tx = cmd_tx.clone();
        let weak = ui.as_weak();
        ui.on_restore_backup(move |target_id, recovery_key| {
            let (pf, af, q, cs) = if let Some(w) = weak.upgrade() {
                current_filters(&w)
            } else {
                (None, String::new(), String::new(), String::new())
            };
            let _ = tx.send(WorkerCmd::RestoreMatrixBackup {
                target_id: target_id.into(),
                recovery_key: recovery_key.into(),
                protocol_filter: pf,
                account_filter: af,
                query: q,
                chat_search: cs,
            });
        });
    }

    {
        let tx = cmd_tx.clone();
        let weak = ui.as_weak();
        ui.on_back_to_threads(move || {
            if let Some(w) = weak.upgrade() {
                w.set_active_thread_id("".into());
                w.set_active_peer("".into());
                w.set_active_peer_name("".into());
                w.set_active_encryption("none".into());
                w.set_composing_new(false);
                w.set_status_banner("".into());
                let (pf, af, q, cs) = current_filters(&w);
                let _ = tx.send(WorkerCmd::Sync {
                    protocol_filter: pf,
                    account_filter: af,
                    query: q,
                    active_thread: String::new(),
                    chat_search: cs,
                });
            }
        });
    }

    {
        let tx = cmd_tx.clone();
        let weak = ui.as_weak();
        ui.on_send_message(move |text| {
            if let Some(w) = weak.upgrade() {
                let body = text.trim().to_string();
                let edit_id: String = w.get_edit_msg_id().into();
                let (pf, af, q, cs) = current_filters(&w);

                if !edit_id.is_empty() {
                    let tid: String = w.get_active_thread_id().into();
                    w.set_edit_msg_id("".into());
                    w.set_draft_text("".into());
                    let _ = tx.send(WorkerCmd::EditMessage {
                        thread_id: tid,
                        msg_id: edit_id,
                        new_text: body,
                        protocol_filter: pf,
                        account_filter: af,
                        query: q,
                        chat_search: cs,
                    });
                    return;
                }

                let peer: String = w.get_active_peer().into();
                let att_path: String = w.get_pending_attachment_path().into();
                if peer.is_empty() || (body.is_empty() && att_path.is_empty()) {
                    return;
                }
                let proto = ProtocolKind::from_filter(&w.get_active_protocol())
                    .unwrap_or(ProtocolKind::Sms);
                let acc: String = w.get_active_account_id().into();
                let reply_id: String = w.get_reply_to_id().into();
                let reply_prev: String = w.get_reply_preview().into();

                w.set_sending(true);
                w.set_status_banner("".into());
                let _ = tx.send(WorkerCmd::SendMessage {
                    protocol: proto,
                    account_id: acc,
                    peer_id: peer,
                    text: body,
                    reply_to_id: reply_id,
                    reply_preview: reply_prev,
                    attachment_path: att_path,
                    protocol_filter: pf,
                    account_filter: af,
                    query: q,
                    chat_search: cs,
                });
            }
        });
    }

    {
        let tx = cmd_tx.clone();
        let weak = ui.as_weak();
        ui.on_react_message(move |thread_id, msg_id, emoji| {
            if let Some(w) = weak.upgrade() {
                let (pf, af, q, cs) = current_filters(&w);
                let _ = tx.send(WorkerCmd::ToggleReaction {
                    thread_id: thread_id.into(),
                    msg_id: msg_id.into(),
                    emoji: emoji.into(),
                    protocol_filter: pf,
                    account_filter: af,
                    query: q,
                    chat_search: cs,
                });
            }
        });
    }

    {
        let weak = ui.as_weak();
        ui.on_pick_attachment(move || {
            if let Some(w) = weak.upgrade() {
                if let Some(path) = platform::pick_attachment_file() {
                    let name = std::path::Path::new(&path)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("attachment")
                        .to_string();
                    w.set_pending_attachment_path(path.into());
                    w.set_pending_attachment_name(name.into());
                } else {
                    let rows: Vec<FilePickRow> = platform::list_recent_attachments()
                        .into_iter()
                        .map(|(name, path)| {
                            let ext = std::path::Path::new(&path)
                                .extension()
                                .and_then(|e| e.to_str())
                                .unwrap_or("")
                                .to_ascii_lowercase();
                            let loaded = if matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp") {
                                load_cached_thumb_image(&path, 128)
                            } else {
                                None
                            };
                            FilePickRow {
                                name: name.into(),
                                path: path.into(),
                                has_thumb: loaded.is_some(),
                                thumb: loaded.unwrap_or_default(),
                            }
                        })
                        .collect();
                    w.set_file_pick_rows(ModelRc::from(Rc::new(VecModel::from(rows))));
                    w.set_show_file_picker(true);
                }
            }
        });
    }

    {
        let tx = cmd_tx.clone();
        let weak = ui.as_weak();
        ui.on_pin_message(move |thread_id, msg_id| {
            if let Some(w) = weak.upgrade() {
                let (pf, af, q, cs) = current_filters(&w);
                let _ = tx.send(WorkerCmd::MatrixAction {
                    thread_id: thread_id.into(),
                    msg_id: msg_id.into(),
                    option_id: String::new(),
                    protocol_filter: pf,
                    account_filter: af,
                    query: q,
                    chat_search: cs,
                });
            }
        });
    }

    {
        let tx = cmd_tx.clone();
        let weak = ui.as_weak();
        ui.on_vote_poll(move |thread_id, msg_id, option_id| {
            if let Some(w) = weak.upgrade() {
                let (pf, af, q, cs) = current_filters(&w);
                let _ = tx.send(WorkerCmd::MatrixAction {
                    thread_id: thread_id.into(),
                    msg_id: msg_id.into(),
                    option_id: option_id.into(),
                    protocol_filter: pf,
                    account_filter: af,
                    query: q,
                    chat_search: cs,
                });
            }
        });
    }

    {
        let tx = cmd_tx.clone();
        let weak = ui.as_weak();
        ui.on_delete_message(move |thread_id, msg_id| {
            if let Some(w) = weak.upgrade() {
                let (pf, af, q, cs) = current_filters(&w);
                let _ = tx.send(WorkerCmd::DeleteMessage {
                    thread_id: thread_id.into(),
                    msg_id: msg_id.into(),
                    protocol_filter: pf,
                    account_filter: af,
                    query: q,
                    chat_search: cs,
                });
            }
        });
    }

    {
        let tx = cmd_tx.clone();
        let weak = ui.as_weak();
        ui.on_delete_thread(move |thread_id| {
            if let Some(w) = weak.upgrade() {
                w.set_active_thread_id("".into());
                w.set_active_peer("".into());
                w.set_active_peer_name("".into());
                w.set_confirm_delete_thread(false);
                w.set_show_room_info_sheet(false);
                let (pf, af, q, _) = current_filters(&w);
                let _ = tx.send(WorkerCmd::DeleteThread {
                    thread_id: thread_id.into(),
                    protocol_filter: pf,
                    account_filter: af,
                    query: q,
                });
            }
        });
    }

    {
        let tx = cmd_tx.clone();
        let weak = ui.as_weak();
        ui.on_save_account(move |proto, address, server, password| {
            if let Some(w) = weak.upgrade() {
                w.set_add_acc_error("".into());
                w.set_add_acc_loading(true);
            }
            let p = ProtocolKind::from_filter(&proto).unwrap_or(ProtocolKind::Xmpp);
            let _ = tx.send(WorkerCmd::UpsertAccount {
                protocol: p,
                address: address.into(),
                server: server.into(),
                password: password.into(),
            });
        });
    }

    {
        let tx = cmd_tx.clone();
        ui.on_remove_account(move |account_id| {
            let _ = tx.send(WorkerCmd::RemoveAccount {
                account_id: account_id.into(),
            });
        });
    }

    {
        let tx = cmd_tx.clone();
        let weak = ui.as_weak();
        ui.on_toggle_device_verified(move |thread_id, device_id, verified| {
            if let Some(w) = weak.upgrade() {
                let (pf, af, q, cs) = current_filters(&w);
                let _ = tx.send(WorkerCmd::SetDeviceVerified {
                    thread_id: thread_id.into(),
                    device_id: device_id.into(),
                    verified,
                    protocol_filter: pf,
                    account_filter: af,
                    query: q,
                    chat_search: cs,
                });
            }
        });
    }

    ui.on_copy_message(move |text| {
        platform::copy_to_clipboard(&text);
    });

    ui.on_call_number(move |num| {
        platform::dial_number(&num);
    });

    ui.on_add_contact_number(move |num| {
        platform::add_contact_number(&num);
    });

    ui.on_open_contacts(move || {
        platform::open_contacts();
    });

    {
        let tx = cmd_tx.clone();
        let weak = ui.as_weak();
        ui.on_save_app_settings(move || {
            if let Some(w) = weak.upgrade() {
                let settings = AppSettings {
                    send_typing: w.get_pref_send_typing(),
                    send_read_receipts: w.get_pref_send_read_receipts(),
                    notifications_enabled: w.get_pref_notifications(),
                    auto_download_media: w.get_pref_auto_download_media(),
                    convert_emojis: w.get_pref_convert_emojis(),
                    text_scale: w.get_pref_text_scale().into(),
                };
                let _ = tx.send(WorkerCmd::SaveAppSettings { settings });
            }
        });
    }

    {
        let tx = cmd_tx.clone();
        ui.on_clear_media_cache(move || {
            let _ = tx.send(WorkerCmd::ClearMediaCache);
        });
    }

    {
        let tx = cmd_tx.clone();
        let weak = ui.as_weak();
        ui.on_save_account_settings(move || {
            if let Some(w) = weak.upgrade() {
                let id: String = w.get_edit_acc_id().into();
                if id.is_empty() {
                    return;
                }
                let proto = ProtocolKind::from_filter(&w.get_edit_acc_protocol())
                    .unwrap_or(ProtocolKind::Sms);
                let account = AccountConfig {
                    id,
                    protocol: proto,
                    display_name: w.get_edit_acc_display_name().into(),
                    address: w.get_edit_acc_address().into(),
                    server: w.get_edit_acc_server().into(),
                    password: w.get_edit_acc_password().into(),
                    enabled: w.get_edit_acc_enabled(),
                    connected: false,
                    status_note: String::new(),
                    matrix_notification_mode: w.get_edit_acc_matrix_notif_mode().into(),
                    matrix_at_room_notifications: w.get_edit_acc_matrix_at_room(),
                    matrix_e2ee_auto_verify: w.get_edit_acc_matrix_auto_verify(),
                    matrix_device_id: String::new(),
                    xmpp_resource: w.get_edit_acc_xmpp_resource().into(),
                    xmpp_mam_sync: w.get_edit_acc_xmpp_mam_sync(),
                    xmpp_omemo_enabled: w.get_edit_acc_xmpp_omemo(),
                    sms_delivery_reports: w.get_edit_acc_sms_delivery_reports(),
                    sms_auto_mms: w.get_edit_acc_sms_auto_mms(),
                    sms_country_code: w.get_edit_acc_sms_country_code().into(),
                };
                w.set_edit_acc_password("".into());
                let _ = tx.send(WorkerCmd::UpdateAccountSettings { account });
            }
        });
    }

    let active_call_id = Rc::new(std::cell::RefCell::new(String::new()));

    {
        let tx = cmd_tx.clone();
        ui.on_inspect_user_profile(move |proto_str, thread_id, user_id, fallback_name| {
            let protocol = ProtocolKind::from_filter(&proto_str).unwrap_or(ProtocolKind::Matrix);
            let _ = tx.send(WorkerCmd::InspectUserProfile {
                protocol,
                thread_id: thread_id.into(),
                user_id: user_id.into(),
                fallback_name: fallback_name.into(),
            });
        });
    }

    {
        let tx = cmd_tx.clone();
        ui.on_start_voice_call(move |thread_id, peer_id| {
            let _ = tx.send(WorkerCmd::StartCall {
                thread_id: thread_id.into(),
                peer_id: peer_id.into(),
                is_video: false,
            });
        });
    }

    {
        let tx = cmd_tx.clone();
        ui.on_start_video_call(move |thread_id, peer_id| {
            let _ = tx.send(WorkerCmd::StartCall {
                thread_id: thread_id.into(),
                peer_id: peer_id.into(),
                is_video: true,
            });
        });
    }

    {
        let tx = cmd_tx.clone();
        let weak = ui.as_weak();
        let call_id_ref = active_call_id.clone();
        ui.on_end_active_call(move || {
            if let Some(w) = weak.upgrade() {
                let mut c = w.get_active_call();
                c.active = false;
                w.set_active_call(c);
                let tid: String = w.get_active_thread_id().into();
                let cid = call_id_ref.borrow().clone();
                if !cid.is_empty() {
                    let _ = tx.send(WorkerCmd::HangupCall {
                        thread_id: tid,
                        call_id: cid,
                    });
                }
            }
        });
    }

    {
        let tx = cmd_tx.clone();
        ui.on_toggle_block_user(move |proto_str, user_id| {
            let protocol = ProtocolKind::from_filter(&proto_str).unwrap_or(ProtocolKind::Matrix);
            let _ = tx.send(WorkerCmd::ToggleBlockUser {
                protocol,
                user_id: user_id.into(),
            });
        });
    }

    {
        let tx = cmd_tx.clone();
        ui.on_load_room_members(move |tid| {
            let _ = tx.send(WorkerCmd::LoadRoomMembers {
                thread_id: tid.into(),
            });
        });
    }

    let evt_queue = Rc::new(std::cell::RefCell::new(VecDeque::new()));
    let ui_timer = Timer::default();
    let weak_poll = ui.as_weak();
    let tx_poll = sync_tx.clone();
    let mut tick_count: u32 = 0;
    let mut sync_in_flight = false;
    let mut last_theme_mtime = platform::penumbra_theme_mtime();

    let video_timer = Timer::default();
    let weak_vid = ui.as_weak();
    let vid_poll = active_video.clone();
    video_timer.start(TimerMode::Repeated, Duration::from_millis(45), move || {
        let Some(shared) = vid_poll.borrow().clone() else {
            return;
        };
        let Some(w) = weak_vid.upgrade() else {
            return;
        };
        if !w.get_show_image_viewer() || !w.get_viewer_is_video() {
            return;
        }
        let (frame, loading, playing, pos, dur, err) = {
            let mut g = shared.lock().unwrap_or_else(|e| e.into_inner());
            (
                g.latest_frame.take(),
                g.loading,
                g.playing,
                g.position,
                g.duration,
                g.error.take(),
            )
        };
        w.set_viewer_video_loading(loading);
        w.set_viewer_video_playing(playing);
        if dur > 0.0 {
            w.set_viewer_video_progress((pos / dur).clamp(0.0, 1.0) as f32);
            w.set_viewer_video_time(format!("{} / {}", format_mmss(pos), format_mmss(dur)).into());
        }
        if let Some((fw, fh, rgba)) = frame {
            let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&rgba, fw, fh);
            w.set_viewer_image(slint::Image::from_rgba8(buf));
        }
        if let Some(e) = err {
            w.set_status_banner(e.into());
        }
    });

    ui_timer.start(TimerMode::Repeated, Duration::from_millis(120), move || {
        while let Ok(evt) = evt_rx.try_recv() {
            evt_queue.borrow_mut().push_back(evt);
        }
        let Some(w) = weak_poll.upgrade() else {
            return;
        };
        if tick_count.is_multiple_of(10) {
            let cur_mtime = platform::penumbra_theme_mtime();
            if cur_mtime != last_theme_mtime {
                last_theme_mtime = cur_mtime;
                apply_palette(&w);
            }
        }

        while let Some(evt) = evt_queue.borrow_mut().pop_front() {
            match evt {
                WorkerEvt::InboxSnapshot { accounts, mut threads } => {
                    sync_in_flight = false;
                    apply_accounts_to_ui(&w, &accounts);
                    let (pf, af, q, _) = current_filters(&w);
                    if let Some(p) = pf {
                        threads.retain(|t| t.protocol == p);
                    }
                    if !af.is_empty() && af != "all" {
                        threads.retain(|t| t.account_id == af);
                    }
                    let ql = q.trim().to_lowercase();
                    if !ql.is_empty() {
                        threads.retain(|t| {
                            t.display_name.to_lowercase().contains(&ql)
                                || t.peer_id.to_lowercase().contains(&ql)
                                || t.last_message.to_lowercase().contains(&ql)
                        });
                    }
                    apply_threads_to_ui(&w, &threads);
                }
                WorkerEvt::ThreadLoaded {
                    thread_id,
                    messages,
                    devices,
                    mut threads,
                } => {
                    sync_in_flight = false;
                    let (pf, af, q, _) = current_filters(&w);
                    if let Some(p) = pf {
                        threads.retain(|t| t.protocol == p);
                    }
                    if !af.is_empty() && af != "all" {
                        threads.retain(|t| t.account_id == af);
                    }
                    let ql = q.trim().to_lowercase();
                    if !ql.is_empty() {
                        threads.retain(|t| {
                            t.display_name.to_lowercase().contains(&ql)
                                || t.peer_id.to_lowercase().contains(&ql)
                                || t.last_message.to_lowercase().contains(&ql)
                        });
                    }
                    apply_threads_to_ui(&w, &threads);
                    let cur: String = w.get_active_thread_id().into();
                    if cur == thread_id {
                        apply_messages_to_ui(&w, &messages);
                        apply_devices_to_ui(&w, &devices);
                    }
                }
                WorkerEvt::OpenNewThread {
                    thread_id,
                    messages,
                    devices,
                    threads,
                } => {
                    open_thread_state(&w, &thread_id);
                    apply_threads_to_ui(&w, &threads);
                    apply_messages_to_ui(&w, &messages);
                    apply_devices_to_ui(&w, &devices);
                }
                WorkerEvt::SendResult {
                    thread_id,
                    result,
                    messages,
                    threads,
                } => {
                    w.set_sending(false);
                    apply_threads_to_ui(&w, &threads);
                    let cur: String = w.get_active_thread_id().into();
                    if cur == thread_id {
                        apply_messages_to_ui(&w, &messages);
                    }
                    w.set_reply_to_id("".into());
                    w.set_reply_preview("".into());
                    w.set_pending_attachment_path("".into());
                    w.set_pending_attachment_name("".into());
                    match result {
                        Ok(()) => {
                            w.set_draft_text("".into());
                            w.set_status_banner("".into());
                        }
                        Err(err) => {
                            if err.starts_with("Queued offline") {
                                w.set_draft_text("".into());
                            }
                            w.set_status_banner(err.into());
                        }
                    }
                }
                WorkerEvt::AccountSaved { accounts, error } => {
                    apply_accounts_to_ui(&w, &accounts);
                    let was_adding = w.get_add_acc_loading();
                    w.set_add_acc_loading(false);
                    if !error.is_empty() {
                        if was_adding {
                            w.set_add_acc_error(error.clone().into());
                        }
                        w.set_status_banner(error.into());
                    } else if was_adding {
                        w.set_add_acc_error("".into());
                        w.set_add_acc_address("".into());
                        w.set_add_acc_server("".into());
                        w.set_add_acc_password("".into());
                        w.set_show_add_account_page(false);
                    }
                }
                WorkerEvt::PublicRoomsLoaded(rooms) => {
                    let rows: Vec<PublicRoomItem> = rooms
                        .into_iter()
                        .map(|r| PublicRoomItem {
                            room_id: r.room_id.into(),
                            name: r.name.into(),
                            topic: r.topic.into(),
                            alias: r.alias.into(),
                            members: r.member_count as i32,
                        })
                        .collect();
                    w.set_public_rooms(ModelRc::from(Rc::new(VecModel::from(rows))));
                }
                WorkerEvt::CacheCleared(size_label) => {
                    clear_cached_slint_images();
                    w.set_media_cache_label(size_label.into());
                }
                WorkerEvt::UserProfileLoaded(prof) => {
                    let (has_avatar, avatar_image, _) =
                        load_avatar_slint_image(prof.protocol, &prof.user_id);
                    let initials: String = prof
                        .display_name
                        .trim_start_matches(['@', '!'])
                        .chars()
                        .take(2)
                        .collect::<String>()
                        .to_uppercase();
                    w.set_selected_profile(UserProfileData {
                        user_id: prof.user_id.clone().into(),
                        display_name: prof.display_name.into(),
                        initials: initials.into(),
                        protocol: prof.protocol.short_badge().into(),
                        account_id: prof.account_id.into(),
                        has_avatar,
                        avatar_image,
                        server: prof
                            .user_id
                            .split_once(':')
                            .or_else(|| prof.user_id.split_once('@'))
                            .map(|(_, s)| s.to_string())
                            .unwrap_or_default()
                            .into(),
                        status_text: prof.status_text.into(),
                        encryption_label: if prof.protocol == ProtocolKind::Sms {
                            "Unencrypted Carrier SMS".into()
                        } else {
                            "E2EE Capable (Tap to verify)".into()
                        },
                        is_blocked: prof.is_blocked,
                    });
                    if !w.get_show_profile_page() {
                        w.set_show_user_drawer(true);
                    }
                }
                WorkerEvt::CallStarted {
                    protocol,
                    peer_id,
                    peer_name,
                    is_video,
                    call_id,
                } => {
                    *active_call_id.borrow_mut() = call_id;
                    let proto_kind =
                        ProtocolKind::from_filter(&protocol).unwrap_or(ProtocolKind::Matrix);
                    let (has_avatar, avatar_image, _) =
                        load_avatar_slint_image(proto_kind, &peer_id);
                    let initials: String = peer_name
                        .trim_start_matches(['@', '!'])
                        .chars()
                        .take(2)
                        .collect::<String>()
                        .to_uppercase();
                    w.set_active_call(CallSessionData {
                        active: true,
                        is_video,
                        protocol: protocol.into(),
                        peer_id: peer_id.into(),
                        peer_name: peer_name.into(),
                        peer_initials: initials.into(),
                        has_avatar,
                        avatar_image,
                        status_text: "Ringing...".into(),
                        muted: false,
                        speaker: false,
                        camera_enabled: is_video,
                    });
                }
                WorkerEvt::SasUpdated(pending) => {
                    if let Some(p) = pending {
                        w.set_sas_txn_id(p.transaction_id.into());
                        w.set_sas_peer_label(
                            format!("{} ({})", p.peer_user_id, p.peer_device_id).into(),
                        );
                        w.set_sas_stage(p.stage.clone().into());
                        w.set_sas_emojis(p.emojis_display.into());
                        let emoji_rows: Vec<SasEmojiItem> = p
                            .emoji_indices
                            .iter()
                            .map(|&idx| SasEmojiItem {
                                index: idx as i32,
                                name: messaging::matrix::verification::sas_emoji_name(idx).into(),
                            })
                            .collect();
                        w.set_sas_emoji_items(ModelRc::from(Rc::new(VecModel::from(emoji_rows))));
                        if p.stage == "emojis_ready" || p.stage == "ready" {
                            w.set_show_verify_sheet(true);
                        }
                    } else {
                        w.set_sas_txn_id("".into());
                        w.set_sas_peer_label("".into());
                        w.set_sas_stage("".into());
                        w.set_sas_emojis("".into());
                        w.set_sas_emoji_items(ModelRc::from(Rc::new(VecModel::<SasEmojiItem>::default())));
                    }
                }
                WorkerEvt::DevicesLoaded(devs) => {
                    apply_devices_to_ui(&w, &devs);
                }
                WorkerEvt::RoomMembersLoaded(members) => {
                    let rows: Vec<RoomMemberItem> = members
                        .into_iter()
                        .map(|m| RoomMemberItem {
                            user_id: m.user_id.into(),
                            display_name: m.display_name.into(),
                            initials: m.initials.into(),
                            role_label: m.role_label.into(),
                        })
                        .collect();
                    w.set_room_members(ModelRc::from(Rc::new(VecModel::from(rows))));
                    let (pf, af, q, _) = current_filters(&w);
                    let threads = UnifiedMessagingService::new().list_threads(pf, Some(&af), &q);
                    apply_threads_to_ui(&w, &threads);
                }
                WorkerEvt::InfoOrError(msg) => {
                    w.set_status_banner(msg.into());
                }
            }
        }

        tick_count = tick_count.wrapping_add(1);
        let sync_due = tick_count.is_multiple_of(42);
        if sync_due && !sync_in_flight {
            sync_in_flight = true;
            let (pf, af, q, cs) = current_filters(&w);
            let active_tid: String = w.get_active_thread_id().into();
            let _ = tx_poll.send(WorkerCmd::Sync {
                protocol_filter: pf,
                account_filter: af,
                query: q,
                active_thread: active_tid,
                chat_search: cs,
            });
        }
    });

    let lang_timer = slint::Timer::default();
    {
        let mut last_lang = lang;
        lang_timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(1500), move || {
            let cur = platform::active_lang_code();
            if cur != last_lang {
                let _ = slint::select_bundled_translation(if cur == "en" { "" } else { &cur });
                last_lang = cur;
            }
        });
    }

    ui.run()?;
    Ok(())
}
