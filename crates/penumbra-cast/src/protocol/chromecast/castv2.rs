use std::fmt;

/// Default Media Receiver app ID on Chromecast devices.
pub const DEFAULT_MEDIA_RECEIVER_APP_ID: &str = "CC1AD845";

/// CastV2 namespaces.
pub const NS_CONNECTION: &str = "urn:x-cast:com.google.cast.tp.connection";
pub const NS_HEARTBEAT: &str = "urn:x-cast:com.google.cast.tp.heartbeat";
pub const NS_RECEIVER: &str = "urn:x-cast:com.google.cast.receiver";
pub const NS_MEDIA: &str = "urn:x-cast:com.google.cast.media";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CastPayload {
    Utf8(String),
    Binary(Vec<u8>),
}

/// Minimal CastV2 `CastMessage` protobuf representation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CastMessage {
    pub protocol_version: u32,
    pub source_id: String,
    pub destination_id: String,
    pub namespace: String,
    pub payload: CastPayload,
}

#[derive(Debug, PartialEq, Eq)]
pub enum CastDecodeError {
    Truncated,
    InvalidWireType(u8),
    InvalidUtf8,
    MissingField(&'static str),
}

impl fmt::Display for CastDecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => write!(f, "CastMessage truncated"),
            Self::InvalidWireType(wt) => write!(f, "invalid protobuf wire type {wt}"),
            Self::InvalidUtf8 => write!(f, "invalid UTF-8 in CastMessage"),
            Self::MissingField(name) => write!(f, "missing required CastMessage field: {name}"),
        }
    }
}

impl std::error::Error for CastDecodeError {}

impl CastMessage {
    pub fn utf8(
        source_id: impl Into<String>,
        destination_id: impl Into<String>,
        namespace: impl Into<String>,
        json: impl Into<String>,
    ) -> Self {
        Self {
            protocol_version: 0, // CASTV2_1_0
            source_id: source_id.into(),
            destination_id: destination_id.into(),
            namespace: namespace.into(),
            payload: CastPayload::Utf8(json.into()),
        }
    }

    pub fn connect(source_id: &str, destination_id: &str) -> Self {
        Self::utf8(source_id, destination_id, NS_CONNECTION, r#"{"type":"CONNECT"}"#)
    }

    pub fn ping() -> Self {
        Self::utf8("sender-0", "receiver-0", NS_HEARTBEAT, r#"{"type":"PING"}"#)
    }

    pub fn launch_default_media_receiver(request_id: u64) -> Self {
        Self::utf8(
            "sender-0",
            "receiver-0",
            NS_RECEIVER,
            format!(r#"{{"type":"LAUNCH","appId":"{DEFAULT_MEDIA_RECEIVER_APP_ID}","requestId":{request_id}}}"#),
        )
    }

    /// Encodes `CastMessage` with a 4-byte big-endian length prefix.
    pub fn encode_framed(&self) -> Vec<u8> {
        let mut body = Vec::with_capacity(64);
        // field 1: protocol_version (varint)
        encode_varint_field(&mut body, 1, self.protocol_version as u64);
        // field 2: source_id (string)
        encode_bytes_field(&mut body, 2, self.source_id.as_bytes());
        // field 3: destination_id (string)
        encode_bytes_field(&mut body, 3, self.destination_id.as_bytes());
        // field 4: namespace (string)
        encode_bytes_field(&mut body, 4, self.namespace.as_bytes());
        // field 5: payload_type (0 = STRING, 1 = BINARY)
        match &self.payload {
            CastPayload::Utf8(s) => {
                encode_varint_field(&mut body, 5, 0);
                encode_bytes_field(&mut body, 6, s.as_bytes());
            }
            CastPayload::Binary(b) => {
                encode_varint_field(&mut body, 5, 1);
                encode_bytes_field(&mut body, 7, b);
            }
        }

        let mut out = Vec::with_capacity(4 + body.len());
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        out.extend_from_slice(&body);
        out
    }

    /// Decodes a `CastMessage` from raw protobuf bytes (without the 4-byte length prefix).
    pub fn decode_body(mut buf: &[u8]) -> Result<Self, CastDecodeError> {
        let mut protocol_version = 0u32;
        let mut source_id = None;
        let mut destination_id = None;
        let mut namespace = None;
        let mut payload_type = 0u64;
        let mut payload_utf8 = None;
        let mut payload_bin = None;

        while !buf.is_empty() {
            let tag = read_varint(&mut buf)?;
            let field = tag >> 3;
            let wire_type = (tag & 0x07) as u8;

            match (field, wire_type) {
                (1, 0) => protocol_version = read_varint(&mut buf)? as u32,
                (5, 0) => payload_type = read_varint(&mut buf)?,
                (2, 2) => source_id = Some(read_string(&mut buf)?),
                (3, 2) => destination_id = Some(read_string(&mut buf)?),
                (4, 2) => namespace = Some(read_string(&mut buf)?),
                (6, 2) => payload_utf8 = Some(read_string(&mut buf)?),
                (7, 2) => payload_bin = Some(read_bytes(&mut buf)?.to_vec()),
                (_, 0) => {
                    let _ = read_varint(&mut buf)?;
                }
                (_, 2) => {
                    let _ = read_bytes(&mut buf)?;
                }
                (_, wt) => return Err(CastDecodeError::InvalidWireType(wt)),
            }
        }

        let payload = if payload_type == 1 {
            CastPayload::Binary(payload_bin.unwrap_or_default())
        } else {
            CastPayload::Utf8(payload_utf8.unwrap_or_default())
        };

        Ok(Self {
            protocol_version,
            source_id: source_id.ok_or(CastDecodeError::MissingField("source_id"))?,
            destination_id: destination_id.ok_or(CastDecodeError::MissingField("destination_id"))?,
            namespace: namespace.ok_or(CastDecodeError::MissingField("namespace"))?,
            payload,
        })
    }
}

fn encode_varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let byte = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(byte);
            break;
        } else {
            out.push(byte | 0x80);
        }
    }
}

fn encode_varint_field(out: &mut Vec<u8>, field: u32, v: u64) {
    encode_varint(out, ((field as u64) << 3) | 0);
    encode_varint(out, v);
}

fn encode_bytes_field(out: &mut Vec<u8>, field: u32, bytes: &[u8]) {
    encode_varint(out, ((field as u64) << 3) | 2);
    encode_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

fn read_varint(buf: &mut &[u8]) -> Result<u64, CastDecodeError> {
    let mut result = 0u64;
    let mut shift = 0u32;
    for _ in 0..10 {
        if buf.is_empty() {
            return Err(CastDecodeError::Truncated);
        }
        let b = buf[0];
        *buf = &buf[1..];
        result |= ((b & 0x7f) as u64) << shift;
        if (b & 0x80) == 0 {
            return Ok(result);
        }
        shift += 7;
    }
    Err(CastDecodeError::Truncated)
}

fn read_bytes<'a>(buf: &mut &'a [u8]) -> Result<&'a [u8], CastDecodeError> {
    let len = read_varint(buf)? as usize;
    if buf.len() < len {
        return Err(CastDecodeError::Truncated);
    }
    let (head, tail) = buf.split_at(len);
    *buf = tail;
    Ok(head)
}

fn read_string(buf: &mut &[u8]) -> Result<String, CastDecodeError> {
    let bytes = read_bytes(buf)?;
    std::str::from_utf8(bytes)
        .map(|s| s.to_string())
        .map_err(|_| CastDecodeError::InvalidUtf8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_cast_message() {
        let msg = CastMessage::connect("sender-0", "receiver-0");
        let framed = msg.encode_framed();
        let len = u32::from_be_bytes([framed[0], framed[1], framed[2], framed[3]]) as usize;
        assert_eq!(len, framed.len() - 4);
        let decoded = CastMessage::decode_body(&framed[4..]).expect("decode");
        assert_eq!(decoded, msg);
    }
}
