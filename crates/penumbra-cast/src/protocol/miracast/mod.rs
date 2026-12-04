pub mod wireless;

use super::{HeadunitCapabilities, ProjectionProtocol, ProtocolError, ProtocolKind, SessionState};

/// Miracast (Wi-Fi Display / RTSP) wireless projection backend.
pub struct MiracastProtocol {
    state: SessionState,
    caps: HeadunitCapabilities,
}

impl MiracastProtocol {
    pub fn new() -> Self {
        Self {
            state: SessionState::Disconnected,
            caps: HeadunitCapabilities::default(),
        }
    }
}

impl Default for MiracastProtocol {
    fn default() -> Self {
        Self::new()
    }
}

impl ProjectionProtocol for MiracastProtocol {
    fn kind(&self) -> ProtocolKind {
        ProtocolKind::Miracast
    }

    fn state(&self) -> SessionState {
        self.state
    }

    fn capabilities(&self) -> HeadunitCapabilities {
        self.caps.clone()
    }

    fn start(&mut self) -> Result<(), ProtocolError> {
        self.state = SessionState::Discovering;
        wireless::start_wfd_p2p()
    }

    fn stop(&mut self) {
        self.state = SessionState::Disconnected;
    }
}
