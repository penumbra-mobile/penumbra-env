use serde::{Deserialize, Serialize};

use crate::protocol::ProtocolKind;
use crate::stream::VideoStreamConfig;

/// Persistent automotive shell & projection preferences.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutoShellConfig {
    pub default_protocol: ProtocolKind,
    pub stream: VideoStreamConfig,
    pub night_mode: bool,
    pub left_hand_drive: bool,
}

impl Default for AutoShellConfig {
    fn default() -> Self {
        Self {
            default_protocol: ProtocolKind::AndroidAuto,
            stream: VideoStreamConfig::default(),
            night_mode: true,
            left_hand_drive: true,
        }
    }
}
