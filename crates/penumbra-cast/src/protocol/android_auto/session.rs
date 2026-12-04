use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::stream::focus::FocusController;

/// TLS identity used for the AAP SSL handshake.
///
/// OpenAuto and some OEM headunits accept a self-signed certificate, whereas
/// Google DHU 2.0 and newer OEMs (e.g. Kia EV6) require a Google-signed pair.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum TlsIdentityConfig {
    SelfSigned,
    Custom {
        cert_pem_path: PathBuf,
        key_pem_path: PathBuf,
    },
}

impl Default for TlsIdentityConfig {
    fn default() -> Self {
        Self::SelfSigned
    }
}

/// Handshake and runtime phases of an Android Auto Protocol session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AapPhase {
    Idle,
    VersionExchange,
    TlsHandshake,
    ServiceDiscovery,
    Active,
    Closed,
}

/// Holds per-session AAP state, TLS identity, and media focus/ACK pacing.
#[derive(Debug, Clone)]
pub struct AapSession {
    pub phase: AapPhase,
    pub tls: TlsIdentityConfig,
    pub focus: FocusController,
    pub negotiated_version: Option<(u16, u16)>,
}

impl AapSession {
    pub fn new(tls: TlsIdentityConfig) -> Self {
        Self {
            phase: AapPhase::Idle,
            tls,
            focus: FocusController::new(2),
            negotiated_version: None,
        }
    }

    pub fn begin_handshake(&mut self) {
        self.phase = AapPhase::VersionExchange;
    }

    pub fn on_version_matched(&mut self, major: u16, minor: u16) {
        self.negotiated_version = Some((major, minor));
        self.phase = AapPhase::TlsHandshake;
    }

    pub fn on_tls_established(&mut self) {
        self.phase = AapPhase::ServiceDiscovery;
    }

    pub fn on_service_discovery_complete(&mut self) {
        self.phase = AapPhase::Active;
    }
}
