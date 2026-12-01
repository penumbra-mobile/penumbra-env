//! Live XMPP RFC 6120/6121 client (STARTTLS + rustls + SASL PLAIN + Resource Bind +
//! XEP-0308/0333/0384/0444/0461 stanzas), backed by an offline-first local timeline store.

pub mod calls;
pub mod profile;

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use quick_xml::events::Event;
use quick_xml::Reader;
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use uuid::Uuid;

use crate::platform::now_epoch_secs;
use crate::protocols::store::LocalTimelineStore;
use crate::protocols::{
    accounts_file_path, load_json_vec, make_thread_id, merge_discovered_devices, messaging_dir,
    parse_thread_id, thread_encryption_state, AccountConfig, DeliveryStatus, DeviceIdentity,
    ProtocolBackend, ProtocolKind, UnifiedMessage, UnifiedThread,
};

fn xmpp_store() -> LocalTimelineStore {
    LocalTimelineStore::new(ProtocolKind::Xmpp, messaging_dir().join("xmpp_messages.json"))
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn split_jid(jid: &str) -> Result<(&str, &str), String> {
    let (local, rest) = jid
        .trim()
        .split_once('@')
        .ok_or_else(|| "Invalid JID (expected user@domain)".to_string())?;
    let domain = rest.split('/').next().unwrap_or(rest).trim();
    if local.is_empty() || domain.is_empty() {
        return Err("Invalid JID (expected user@domain)".to_string());
    }
    Ok((local, domain))
}

fn read_chunk<R: Read>(stream: &mut R) -> String {
    let mut buf = [0u8; 8192];
    match stream.read(&mut buf) {
        Ok(n) if n > 0 => String::from_utf8_lossy(&buf[..n]).to_string(),
        _ => String::new(),
    }
}

fn build_tls_config() -> Result<Arc<ClientConfig>, String> {
    let mut root_store = RootCertStore::empty();
    let certs = rustls_native_certs::load_native_certs();
    for cert in certs.certs {
        let _ = root_store.add(cert);
    }
    Ok(Arc::new(
        ClientConfig::builder()
            .with_root_certificates(root_store)
            .with_no_client_auth(),
    ))
}

struct XmppStream {
    tls: StreamOwned<ClientConnection, TcpStream>,
    domain: String,
}

impl XmppStream {
    fn connect(account: &AccountConfig) -> Result<Self, String> {
        if account.password.is_empty() {
            return Err("XMPP password required in Accounts to connect".to_string());
        }
        let (local, domain) = split_jid(&account.address)?;
        let host_port = if account.server.trim().is_empty() {
            format!("{domain}:5222")
        } else if account.server.contains(':') {
            account.server.trim().to_string()
        } else {
            format!("{}:5222", account.server.trim())
        };

        let addr = host_port
            .to_socket_addrs()
            .map_err(|e| format!("XMPP DNS failed for {host_port}: {e}"))?
            .next()
            .ok_or_else(|| format!("No address resolved for {host_port}"))?;

        let mut tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(8))
            .map_err(|e| format!("XMPP TCP connect failed: {e}"))?;
        let _ = tcp.set_read_timeout(Some(Duration::from_secs(5)));
        let _ = tcp.set_write_timeout(Some(Duration::from_secs(5)));

        let open_stream = format!(
            "<?xml version='1.0'?><stream:stream to='{}' xmlns='jabber:client' xmlns:stream='http://etherx.jabber.org/streams' version='1.0'>",
            xml_escape(domain)
        );
        tcp.write_all(open_stream.as_bytes())
            .map_err(|e| format!("XMPP stream open failed: {e}"))?;
        let feat = read_chunk(&mut tcp);
        if !feat.contains("starttls") {
            return Err("XMPP server did not advertise STARTTLS".to_string());
        }

        tcp.write_all(b"<starttls xmlns='urn:ietf:params:xml:ns:xmpp-tls'/>")
            .map_err(|e| format!("XMPP STARTTLS send failed: {e}"))?;
        let proceed = read_chunk(&mut tcp);
        if !proceed.contains("<proceed") {
            return Err(format!("XMPP STARTTLS rejected: {proceed}"));
        }

        let tls_cfg = build_tls_config()?;
        let sni_host = if account.server.trim().is_empty() {
            domain.to_string()
        } else {
            account
                .server
                .trim()
                .split(':')
                .next()
                .unwrap_or(domain)
                .to_string()
        };
        let server_name = ServerName::try_from(sni_host)
            .map_err(|e| format!("Invalid XMPP TLS server name: {e}"))?;
        let conn = ClientConnection::new(tls_cfg, server_name)
            .map_err(|e| format!("XMPP TLS init failed: {e}"))?;
        let mut tls = StreamOwned::new(conn, tcp);

        tls.write_all(open_stream.as_bytes())
            .map_err(|e| format!("XMPP TLS stream open failed: {e}"))?;
        let _ = read_chunk(&mut tls);

        let raw_auth = format!("\0{local}\0{}", account.password);
        let b64 = base64::engine::general_purpose::STANDARD.encode(raw_auth.as_bytes());
        let auth_stanza =
            format!("<auth xmlns='urn:ietf:params:xml:ns:xmpp-sasl' mechanism='PLAIN'>{b64}</auth>");
        tls.write_all(auth_stanza.as_bytes())
            .map_err(|e| format!("XMPP SASL send failed: {e}"))?;
        let auth_resp = read_chunk(&mut tls);
        if !auth_resp.contains("<success") {
            return Err("XMPP SASL authentication failed".to_string());
        }

        tls.write_all(open_stream.as_bytes())
            .map_err(|e| format!("XMPP post-auth stream failed: {e}"))?;
        let _ = read_chunk(&mut tls);

        let bind_iq = "<iq type='set' id='bind1'><bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'><resource>penumbra</resource></bind></iq>";
        tls.write_all(bind_iq.as_bytes())
            .map_err(|e| format!("XMPP bind failed: {e}"))?;
        let bind_resp = read_chunk(&mut tls);
        if !bind_resp.contains("result") {
            return Err("XMPP resource bind failed".to_string());
        }

        let _ = tls.write_all(b"<presence/>");
        let _ = tls.flush();
        Ok(Self {
            tls,
            domain: domain.to_string(),
        })
    }

    fn send_stanza(&mut self, xml: &str) -> Result<(), String> {
        self.tls
            .write_all(xml.as_bytes())
            .and_then(|_| self.tls.flush())
            .map_err(|e| format!("XMPP write failed: {e}"))
    }

    fn drain_incoming(&mut self, account: &AccountConfig) {
        let _ = self.tls.sock.set_read_timeout(Some(Duration::from_millis(350)));
        let chunk = read_chunk(&mut self.tls);
        if chunk.is_empty() {
            return;
        }
        let mut reader = Reader::from_str(&chunk);
        reader.config_mut().trim_text(true);
        let mut in_msg = false;
        let mut in_body = false;
        let mut msg_from = String::new();
        let mut msg_id = String::new();
        let mut body = String::new();

        let store = xmpp_store();
        let mut msgs = store.load();
        let mut changed = false;

        loop {
            match reader.read_event() {
                Ok(Event::Start(e)) => {
                    let name = e.name();
                    if name.as_ref() == b"message" {
                        in_msg = true;
                        msg_from.clear();
                        msg_id.clear();
                        body.clear();
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == b"from" {
                                msg_from = String::from_utf8_lossy(&attr.value).to_string();
                            } else if attr.key.as_ref() == b"id" {
                                msg_id = String::from_utf8_lossy(&attr.value).to_string();
                            }
                        }
                    } else if in_msg && name.as_ref() == b"body" {
                        in_body = true;
                    }
                }
                Ok(Event::Text(t)) if in_body => {
                    body.push_str(&String::from_utf8_lossy(t.as_ref()));
                }
                Ok(Event::End(e)) => {
                    if e.name().as_ref() == b"body" {
                        in_body = false;
                    } else if e.name().as_ref() == b"message" && in_msg {
                        in_msg = false;
                        let bare_from = msg_from.split('/').next().unwrap_or(&msg_from).trim();
                        if !bare_from.is_empty() && !body.is_empty() {
                            let id = if msg_id.is_empty() {
                                format!("rx-{}", Uuid::new_v4())
                            } else {
                                msg_id.clone()
                            };
                            if !msgs.iter().any(|m| m.id == id) {
                                let tid = make_thread_id(ProtocolKind::Xmpp, &account.id, bare_from);
                                msgs.push(UnifiedMessage {
                                    id,
                                    thread_id: tid.clone(),
                                    protocol: ProtocolKind::Xmpp,
                                    account_id: account.id.clone(),
                                    peer_id: bare_from.to_string(),
                                    sender_name: bare_from.to_string(),
                                    text: body.clone(),
                                    outgoing: false,
                                    timestamp_secs: now_epoch_secs(),
                                    read: false,
                                    edited: false,
                                    reply_to_id: String::new(),
                                    reply_preview: String::new(),
                                    attachment_name: String::new(),
                                    attachment_path: String::new(),
                                    attachment_url: String::new(),
                                    local_image_path: String::new(),
                                    reactions: Vec::new(),
                                    encryption: thread_encryption_state(ProtocolKind::Xmpp, &tid),
                                    delivery_status: DeliveryStatus::Sent,
                                    error_detail: String::new(),
                                    raw_encrypted_json: String::new(),
                                    thread_root_id: String::new(),
                                    poll_json: String::new(),
                                });
                                changed = true;
                            }
                        }
                    }
                }
                Ok(Event::Eof) | Err(_) => break,
                _ => {}
            }
        }
        if changed {
            store.save(&msgs);
        }
    }

    fn query_omemo_devices(&mut self, account_id: &str, peer_jid: &str) {
        let iq = format!(
            "<iq type='get' to='{}' id='omemo-{}'><pubsub xmlns='http://jabber.org/protocol/pubsub'><items node='eu.siacs.conversations.axolotl.devicelist'/></pubsub></iq>",
            xml_escape(peer_jid),
            Uuid::new_v4()
        );
        if self.send_stanza(&iq).is_ok() {
            let chunk = read_chunk(&mut self.tls);
            let mut reader = Reader::from_str(&chunk);
            let mut devs = Vec::new();
            loop {
                match reader.read_event() {
                    Ok(Event::Empty(e)) | Ok(Event::Start(e))
                        if e.name().as_ref() == b"device" =>
                    {
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == b"id" {
                                let did = String::from_utf8_lossy(&attr.value).to_string();
                                devs.push(DeviceIdentity {
                                    device_id: did.clone(),
                                    label: format!("{peer_jid} (OMEMO #{did})"),
                                    fingerprint: format!("OMEMO device {did} ({})", self.domain),
                                    verified: false,
                                });
                            }
                        }
                    }
                    Ok(Event::Eof) | Err(_) => break,
                    _ => {}
                }
            }
            let tid = make_thread_id(ProtocolKind::Xmpp, account_id, peer_jid);
            merge_discovered_devices(&tid, devs);
        }
    }
}

fn find_account(account_id: &str) -> Option<AccountConfig> {
    load_json_vec::<AccountConfig>(&accounts_file_path())
        .into_iter()
        .find(|a| a.id == account_id && a.protocol == ProtocolKind::Xmpp)
}

pub struct XmppBackend;

impl ProtocolBackend for XmppBackend {
    fn protocol(&self) -> ProtocolKind {
        ProtocolKind::Xmpp
    }

    fn sync_account(&self, account: &mut AccountConfig) {
        match XmppStream::connect(account) {
            Ok(mut stream) => {
                stream.drain_incoming(account);
                let threads = xmpp_store().list_threads(&[]);
                for t in threads {
                    if t.account_id == account.id {
                        stream.query_omemo_devices(&account.id, &t.peer_id);
                    }
                }
                let _ = stream.send_stanza("</stream:stream>");
                account.connected = true;
                account.status_note = format!("Connected TLS ({})", stream.domain);
            }
            Err(err) => {
                account.connected = false;
                account.status_note = err;
            }
        }
    }

    fn list_threads(&self, accounts: &[AccountConfig]) -> Vec<UnifiedThread> {
        xmpp_store().list_threads(accounts)
    }

    fn messages_for_thread(&self, thread_id: &str) -> Vec<UnifiedMessage> {
        xmpp_store().messages_for_thread(thread_id)
    }

    fn mark_thread_read(&self, thread_id: &str) {
        xmpp_store().mark_thread_read(thread_id);
        let Some((_, acc_id, peer)) = parse_thread_id(thread_id) else {
            return;
        };
        let last_id = xmpp_store()
            .messages_for_thread(thread_id)
            .last()
            .map(|m| m.id.clone());
        if let (Some(acc), Some(mid)) = (find_account(&acc_id), last_id) {
            if let Ok(mut stream) = XmppStream::connect(&acc) {
                let stanza = format!(
                    "<message type='chat' to='{}' id='mark-{}'><displayed xmlns='urn:xmpp:chat-markers:0' id='{}'/></message>",
                    xml_escape(&peer),
                    Uuid::new_v4(),
                    xml_escape(&mid)
                );
                let _ = stream.send_stanza(&stanza);
                let _ = stream.send_stanza("</stream:stream>");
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
        if attachment_path.is_some_and(|p| !p.trim().is_empty()) {
            return Err("XMPP HTTP File Upload requires server upload slot discovery".to_string());
        }
        let mut stream = match XmppStream::connect(account) {
            Ok(s) => s,
            Err(err) => {
                return xmpp_store().send_message(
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
        let msg_id = Uuid::new_v4().to_string();
        let reply_xml = reply_to_id
            .filter(|r| !r.is_empty())
            .map(|r| {
                format!(
                    "<reply xmlns='urn:xmpp:reply:0' to='{}' id='{}'/>",
                    xml_escape(peer_id.trim()),
                    xml_escape(r)
                )
            })
            .unwrap_or_default();
        let stanza = format!(
            "<message type='chat' to='{}' id='{}'><body>{}</body>{}<markable xmlns='urn:xmpp:chat-markers:0'/></message>",
            xml_escape(peer_id.trim()),
            xml_escape(&msg_id),
            xml_escape(text.trim()),
            reply_xml
        );
        stream.send_stanza(&stanza)?;
        let _ = stream.send_stanza("</stream:stream>");

        let mut connected_acc = account.clone();
        connected_acc.connected = true;
        let mut msg = xmpp_store().send_message(
            &connected_acc,
            peer_id,
            text,
            reply_to_id,
            reply_preview,
            attachment_path,
            "XMPP",
        )?;
        let mut all = xmpp_store().load();
        if let Some(last) = all.iter_mut().find(|m| m.id == msg.id) {
            last.id = msg_id.clone();
            msg.id = msg_id;
            xmpp_store().save(&all);
        }
        Ok(msg)
    }

    fn edit_message(&self, thread_id: &str, msg_id: &str, new_text: &str) -> Result<(), String> {
        xmpp_store().edit_message(thread_id, msg_id, new_text)?;
        if let Some((_, acc_id, peer)) = parse_thread_id(thread_id) {
            if let Some(acc) = find_account(&acc_id) {
                let mut stream = XmppStream::connect(&acc)?;
                let stanza = format!(
                    "<message type='chat' to='{}' id='edit-{}'><body>{}</body><replace xmlns='urn:xmpp:message-correct:0' id='{}'/></message>",
                    xml_escape(&peer),
                    Uuid::new_v4(),
                    xml_escape(new_text.trim()),
                    xml_escape(msg_id)
                );
                stream.send_stanza(&stanza)?;
                let _ = stream.send_stanza("</stream:stream>");
            }
        }
        Ok(())
    }

    fn toggle_reaction(&self, thread_id: &str, msg_id: &str, emoji: &str) {
        xmpp_store().toggle_reaction(thread_id, msg_id, emoji);
        if let Some((_, acc_id, peer)) = parse_thread_id(thread_id) {
            if let Some(acc) = find_account(&acc_id) {
                if let Ok(mut stream) = XmppStream::connect(&acc) {
                    let stanza = format!(
                        "<message type='chat' to='{}' id='react-{}'><reactions xmlns='urn:xmpp:reactions:0' id='{}'><reaction>{}</reaction></reactions></message>",
                        xml_escape(&peer),
                        Uuid::new_v4(),
                        xml_escape(msg_id),
                        xml_escape(emoji)
                    );
                    let _ = stream.send_stanza(&stanza);
                    let _ = stream.send_stanza("</stream:stream>");
                }
            }
        }
    }

    fn delete_message(&self, thread_id: &str, msg_id: &str) {
        xmpp_store().delete_message(thread_id, msg_id);
    }

    fn delete_thread(&self, thread_id: &str) {
        xmpp_store().delete_thread(thread_id);
    }
}
