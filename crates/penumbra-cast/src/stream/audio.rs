use serde::{Deserialize, Serialize};

/// Logical audio channels defined by automotive projection protocols.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AudioChannelKind {
    /// Main music/podcast playback (48 kHz stereo).
    Media,
    /// Turn-by-turn navigation prompts (16/48 kHz mono, ducks media).
    Guidance,
    /// UI clicks and system alerts.
    System,
    /// Phone call audio.
    Telephony,
    /// Headunit microphone capture for voice assistant / calls.
    Microphone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioCodec {
    Pcm16,
    AacLc,
}

/// Negotiated audio stream parameters for a single channel.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioStreamConfig {
    pub channel: AudioChannelKind,
    pub sample_rate_hz: u32,
    pub channels: u8,
    pub codec: AudioCodec,
}

impl AudioStreamConfig {
    pub fn media_default() -> Self {
        Self {
            channel: AudioChannelKind::Media,
            sample_rate_hz: 48_000,
            channels: 2,
            codec: AudioCodec::Pcm16,
        }
    }

    pub fn guidance_default() -> Self {
        Self {
            channel: AudioChannelKind::Guidance,
            sample_rate_hz: 16_000,
            channels: 1,
            codec: AudioCodec::Pcm16,
        }
    }
}
