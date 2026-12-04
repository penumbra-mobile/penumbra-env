pub mod usb;
pub mod wireless;

use super::{
    HeadunitCapabilities, ProjectionProtocol, ProtocolError, ProtocolKind, SessionState,
    TransportKind,
};

/// Baidu CarLife projection backend over USB ADB/AOA or Wi-Fi.
pub struct CarLifeProtocol {
    transport: TransportKind,
    state: SessionState,
    caps: HeadunitCapabilities,
}

impl CarLifeProtocol {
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

impl Default for CarLifeProtocol {
    fn default() -> Self {
        Self::new()
    }
}

impl ProjectionProtocol for CarLifeProtocol {
    fn kind(&self) -> ProtocolKind {
        ProtocolKind::CarLife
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
            TransportKind::Usb => usb::start_usb(),
            TransportKind::Wireless => wireless::start_wifi(),
        }
    }

    fn stop(&mut self) {
        self.state = SessionState::Disconnected;
    }
}
