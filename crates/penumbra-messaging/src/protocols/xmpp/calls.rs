//! XMPP Jingle Message Initiation (XEP-0353) call signaling helpers (Dino parity).

use crate::platform::now_epoch_secs;

pub fn build_jingle_propose_stanza(to_jid: &str, is_video: bool) -> (String, String) {
    let sid = format!("penumbra-jmi-{}", now_epoch_secs());
    let video_desc = if is_video {
        "<description xmlns='urn:xmpp:jingle:apps:rtp:1' media='video'/>"
    } else {
        ""
    };
    let stanza = format!(
        "<message to='{}' type='chat' id='jmi_{}'><propose xmlns='urn:xmpp:jingle-message:0' id='{}'><description xmlns='urn:xmpp:jingle:apps:rtp:1' media='audio'/>{}</propose></message>",
        to_jid,
        now_epoch_secs(),
        sid,
        video_desc
    );
    (sid, stanza)
}

pub fn build_jingle_retract_stanza(to_jid: &str, sid: &str) -> String {
    format!(
        "<message to='{}' type='chat' id='jmi_ret_{}'><retract xmlns='urn:xmpp:jingle-message:0' id='{}'/></message>",
        to_jid,
        now_epoch_secs(),
        sid
    )
}
