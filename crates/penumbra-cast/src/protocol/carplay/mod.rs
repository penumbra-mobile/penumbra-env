pub mod auth;
pub mod usb;
pub mod wireless;

use super::{
    HeadunitCapabilities, ProjectionProtocol, ProtocolError, ProtocolKind, SessionState,
    TransportKind,
};

/// Apple CarPlay (iAP2 / AirPlay) projection backend over USB or Wi-Fi.
pub struct CarPlayProtocol {
    transport: TransportKind,
    state: SessionState,
    caps: HeadunitCapabilities,
}

impl CarPlayProtocol {
    pub fn new() -> Self {
        Self::with_transport(TransportKind::Usb)
    }

    pub fn with_transport(transport: TransportKind) -> Self {
        Self {
            transport,
            state: SessionState::Disconnected,
            caps: HeadunitCapabilities::default(),
        }
    }
}

impl Default for CarPlayProtocol {
    fn default() -> Self {
        Self::new()
    }
}

impl ProjectionProtocol for CarPlayProtocol {
    fn kind(&self) -> ProtocolKind {
        ProtocolKind::CarPlay
    }

    fn state(&self) -> SessionState {
        self.state
    }

    fn capabilities(&self) -> HeadunitCapabilities {
        self.caps.clone()
    }

    fn start(&mut self) -> Result<(), ProtocolError> {
        self.state = SessionState::Discovering;
        match self.transport {
            TransportKind::Usb => usb::start_iap2_usb(),
            TransportKind::Wireless => wireless::start_airplay_wifi(),
        }
    }

    fn stop(&mut self) {
        self.state = SessionState::Disconnected;
    }
}
