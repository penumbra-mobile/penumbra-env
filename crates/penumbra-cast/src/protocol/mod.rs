pub mod android_auto;
pub mod carlife;
pub mod carplay;
pub mod chromecast;
pub mod miracast;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Supported headunit projection and wireless display protocols.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProtocolKind {
    AndroidAuto,
    CarPlay,
    Chromecast,
    Miracast,
    CarLife,
}

impl ProtocolKind {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::AndroidAuto => "Android Auto",
            Self::CarPlay => "Apple CarPlay",
            Self::Chromecast => "Chromecast",
            Self::Miracast => "Miracast",
            Self::CarLife => "Baidu CarLife",
        }
    }
}

/// Physical transport used to connect to a headunit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TransportKind {
    Usb,
    Wireless,
}

/// Connection lifecycle state for a projection session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionState {
    Disconnected,
    Discovering,
    Negotiating,
    Streaming,
    Error,
}

/// Physical and media capabilities reported by the connected headunit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeadunitCapabilities {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub touch_supported: bool,
    pub rotary_supported: bool,
    pub night_mode: bool,
}

impl Default for HeadunitCapabilities {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            fps: 60,
            touch_supported: true,
            rotary_supported: false,
            night_mode: true,
        }
    }
}

/// Input events forwarded from a headunit back into the compositor/shell.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum HeadunitInput {
    TouchDown { id: i32, x: f32, y: f32 },
    TouchMove { id: i32, x: f32, y: f32 },
    TouchUp { id: i32 },
    RotaryStep { delta: i32 },
    MediaPlayPause,
    MediaNext,
    MediaPrev,
    VoiceAssistant,
}

#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("transport unavailable: {0}")]
    TransportUnavailable(String),
    #[error("negotiation failed: {0}")]
    NegotiationFailed(String),
    #[error("protocol not yet implemented: {0}")]
    Unimplemented(&'static str),
}

/// Common interface implemented by every headunit projection protocol backend.
pub trait ProjectionProtocol: Send + Sync {
    fn kind(&self) -> ProtocolKind;
    fn state(&self) -> SessionState;
    fn capabilities(&self) -> HeadunitCapabilities;
    fn start(&mut self) -> Result<(), ProtocolError>;
    fn stop(&mut self);
}

/// Creates a protocol backend instance for the requested [`ProtocolKind`].
pub fn create_protocol(kind: ProtocolKind) -> Box<dyn ProjectionProtocol> {
    match kind {
        ProtocolKind::AndroidAuto => Box::new(android_auto::AndroidAutoProtocol::new()),
        ProtocolKind::CarPlay => Box::new(carplay::CarPlayProtocol::new()),
        ProtocolKind::Chromecast => Box::new(chromecast::ChromecastProtocol::new()),
        ProtocolKind::Miracast => Box::new(miracast::MiracastProtocol::new()),
        ProtocolKind::CarLife => Box::new(carlife::CarLifeProtocol::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_creates_all_protocols() {
        for kind in [
            ProtocolKind::AndroidAuto,
            ProtocolKind::CarPlay,
            ProtocolKind::Miracast,
            ProtocolKind::CarLife,
        ] {
            let proto = create_protocol(kind);
            assert_eq!(proto.kind(), kind);
            assert_eq!(proto.state(), SessionState::Disconnected);
        }
    }
}
