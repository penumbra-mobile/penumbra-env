pub mod framing;
pub mod session;
pub mod usb;
pub mod wireless;

use super::{
    HeadunitCapabilities, ProjectionProtocol, ProtocolError, ProtocolKind, SessionState,
    TransportKind,
};

/// Android Auto Protocol (AAP) projection backend over USB AOA2 or Wi-Fi.
pub struct AndroidAutoProtocol {
    transport: TransportKind,
    state: SessionState,
    caps: HeadunitCapabilities,
}

impl AndroidAutoProtocol {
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

impl Default for AndroidAutoProtocol {
    fn default() -> Self {
        Self::new()
    }
}

impl ProjectionProtocol for AndroidAutoProtocol {
    fn kind(&self) -> ProtocolKind {
        ProtocolKind::AndroidAuto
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
            TransportKind::Usb => usb::start_aoa2(),
            TransportKind::Wireless => wireless::start_wifi_direct(),
        }
    }

    fn stop(&mut self) {
        self.state = SessionState::Disconnected;
    }
}
