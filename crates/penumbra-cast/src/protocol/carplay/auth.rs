use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Accessory authentication key format observed on CarPlay headunits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AccessoryKeyKind {
    LegacyRsa,
    EcdsaP256,
}

/// Persisted certificate pin for a paired CarPlay headunit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccessoryPin {
    pub headunit_id: String,
    pub key_kind: AccessoryKeyKind,
    pub der_sha256: String,
    pub pin_file: Option<PathBuf>,
}
