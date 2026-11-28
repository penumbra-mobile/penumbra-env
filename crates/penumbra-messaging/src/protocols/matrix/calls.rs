//! Matrix VoIP signaling (m.call.invite / m.call.hangup) & Element Call launch.

use serde_json::json;

use crate::platform::now_epoch_secs;
use crate::protocols::matrix::{
    encode_path_component, ensure_session, find_account, http_agent, parse_matrix_response,
};
use crate::protocols::parse_thread_id;

pub fn start_matrix_call(thread_id: &str, is_video: bool) -> Result<String, String> {
    let (_, acc_id, room_id) =
        parse_thread_id(thread_id).ok_or_else(|| "Invalid Matrix thread".to_string())?;
    let acc = find_account(&acc_id).ok_or_else(|| "Matrix account not found".to_string())?;
    let sess = ensure_session(&acc)?;

    let call_id = format!("penumbra-call-{}", now_epoch_secs());
    let txn = format!("call_{}", now_epoch_secs());
    let sdp = if is_video {
        "v=0\r\no=- 0 2 IN IP4 127.0.0.1\r\ns=Penumbra Video Call\r\nt=0 0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\n"
    } else {
        "v=0\r\no=- 0 2 IN IP4 127.0.0.1\r\ns=Penumbra Voice Call\r\nt=0 0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\n"
    };

    let url = format!(
        "{}/_matrix/client/v3/rooms/{}/send/m.call.invite/{}",
        sess.homeserver.trim_end_matches('/'),
        encode_path_component(&room_id),
        txn
    );
    let resp = http_agent()
        .put(&url)
        .header("Authorization", &format!("Bearer {}", sess.access_token))
        .send_json(&json!({
            "call_id": call_id,
            "party_id": sess.device_id,
            "lifetime": 60000,
            "version": "1",
            "offer": {
                "type": "offer",
                "sdp": sdp
            }
        }))
        .map_err(|e| format!("Matrix call invite failed: {e}"))?;
    let _ = parse_matrix_response(resp, "Matrix call invite")?;
    Ok(call_id)
}

pub fn hangup_matrix_call(thread_id: &str, call_id: &str) -> Result<(), String> {
    let (_, acc_id, room_id) =
        parse_thread_id(thread_id).ok_or_else(|| "Invalid Matrix thread".to_string())?;
    let acc = find_account(&acc_id).ok_or_else(|| "Matrix account not found".to_string())?;
    let sess = ensure_session(&acc)?;
    let txn = format!("hangup_{}", now_epoch_secs());
    let url = format!(
        "{}/_matrix/client/v3/rooms/{}/send/m.call.hangup/{}",
        sess.homeserver.trim_end_matches('/'),
        encode_path_component(&room_id),
        txn
    );
    let resp = http_agent()
        .put(&url)
        .header("Authorization", &format!("Bearer {}", sess.access_token))
        .send_json(&json!({
            "call_id": call_id,
            "party_id": sess.device_id,
            "version": "1",
            "reason": "user_hangup"
        }))
        .map_err(|e| format!("Matrix call hangup failed: {e}"))?;
    let _ = parse_matrix_response(resp, "Matrix call invite")?;
    Ok(())
}
