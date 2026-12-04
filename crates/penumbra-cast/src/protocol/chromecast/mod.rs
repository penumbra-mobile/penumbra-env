pub mod castv2;
pub mod wireless;

use super::{
    HeadunitCapabilities, ProjectionProtocol, ProtocolError, ProtocolKind, SessionState,
};

/// Google Cast (Chromecast) projection backend over mDNS + TLS/TCP 8009.
pub struct ChromecastProtocol {
    state: SessionState,
    caps: HeadunitCapabilities,
}

impl ChromecastProtocol {
    pub fn new() -> Self {
        Self {
            state: SessionState::Disconnected,
            caps: HeadunitCapabilities::default(),
        }
    }
}

impl Default for ChromecastProtocol {
    fn default() -> Self {
        Self::new()
    }
}

impl ProjectionProtocol for ChromecastProtocol {
    fn kind(&self) -> ProtocolKind {
        ProtocolKind::Chromecast
    }

    fn state(&self) -> SessionState {
        self.state
    }

    fn capabilities(&self) -> HeadunitCapabilities {
        self.caps.clone()
    }

    fn start(&mut self) -> Result<(), ProtocolError> {
        self.state = SessionState::Discovering;
        wireless::start_cast_v2()
    }

    fn stop(&mut self) {
        self.state = SessionState::Disconnected;
    }
}
