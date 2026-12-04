use std::fmt;

/// Maximum payload size of a single unfragmented AAP frame (16 KiB).
pub const MAX_FRAME_PAYLOAD: usize = 16 * 1024;

/// AAP frame header flags (bits 0..=3 of byte 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameFlags(u8);

impl FrameFlags {
    pub const BULK: u8 = 0b0011;
    pub const FIRST: u8 = 0b0001;
    pub const LAST: u8 = 0b0010;
    pub const MIDDLE: u8 = 0b0000;
    pub const ENCRYPTED: u8 = 0b1000;
    pub const CONTROL: u8 = 0b0100;

    pub fn new(raw: u8) -> Self {
        Self(raw)
    }

    pub fn raw(self) -> u8 {
        self.0
    }

    pub fn is_encrypted(self) -> bool {
        (self.0 & Self::ENCRYPTED) != 0
    }

    pub fn is_first(self) -> bool {
        (self.0 & Self::FIRST) != 0
    }

    pub fn is_last(self) -> bool {
        (self.0 & Self::LAST) != 0
    }
}

/// Decoded AAP frame header + payload slice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AapFrame {
    pub channel: u8,
    pub flags: FrameFlags,
    pub total_length: Option<u32>,
    pub payload: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum FrameDecodeError {
    TooShort,
    IncompletePayload { expected: usize, actual: usize },
}

impl fmt::Display for FrameDecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort => write!(f, "AAP frame header truncated"),
            Self::IncompletePayload { expected, actual } => {
                write!(f, "AAP payload truncated: expected {expected} bytes, got {actual}")
            }
        }
    }
}

impl std::error::Error for FrameDecodeError {}

impl AapFrame {
    /// Encodes this frame into wire bytes (big-endian AAP header + payload).
    pub fn encode(&self) -> Vec<u8> {
        let len = self.payload.len() as u16;
        let has_total = self.total_length.is_some();
        let header_len = if has_total { 8 } else { 4 };
        let mut out = Vec::with_capacity(header_len + self.payload.len());
        out.push(self.channel);
        out.push(self.flags.raw());
        out.extend_from_slice(&len.to_be_bytes());
        if let Some(total) = self.total_length {
            out.extend_from_slice(&total.to_be_bytes());
        }
        out.extend_from_slice(&self.payload);
        out
    }

    /// Decodes a single AAP frame from `buf`, returning the frame and bytes consumed.
    pub fn decode(buf: &[u8]) -> Result<(Self, usize), FrameDecodeError> {
        if buf.len() < 4 {
            return Err(FrameDecodeError::TooShort);
        }
        let channel = buf[0];
        let flags = FrameFlags::new(buf[1]);
        let payload_len = u16::from_be_bytes([buf[2], buf[3]]) as usize;

        // Multi-frame messages carry a 4-byte total_length on the first fragment.
        let is_fragmented_first = flags.is_first() && !flags.is_last();
        let (total_length, header_len) = if is_fragmented_first {
            if buf.len() < 8 {
                return Err(FrameDecodeError::TooShort);
            }
            let total = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
            (Some(total), 8)
        } else {
            (None, 4)
        };

        let end = header_len + payload_len;
        if buf.len() < end {
            return Err(FrameDecodeError::IncompletePayload {
                expected: payload_len,
                actual: buf.len() - header_len,
            });
        }

        Ok((
            Self {
                channel,
                flags,
                total_length,
                payload: buf[header_len..end].to_vec(),
            },
            end,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_single_frame() {
        let frame = AapFrame {
            channel: 0,
            flags: FrameFlags::new(FrameFlags::BULK | FrameFlags::ENCRYPTED),
            total_length: None,
            payload: b"hello-aap".to_vec(),
        };
        let wire = frame.encode();
        let (decoded, consumed) = AapFrame::decode(&wire).expect("decode");
        assert_eq!(consumed, wire.len());
        assert_eq!(decoded, frame);
    }

    #[test]
    fn roundtrip_fragmented_first_frame() {
        let frame = AapFrame {
            channel: 3,
            flags: FrameFlags::new(FrameFlags::FIRST | FrameFlags::ENCRYPTED),
            total_length: Some(32768),
            payload: vec![0xAA; 16],
        };
        let wire = frame.encode();
        let (decoded, consumed) = AapFrame::decode(&wire).expect("decode");
        assert_eq!(consumed, wire.len());
        assert_eq!(decoded, frame);
    }
}
