use clap::{Parser, ValueEnum};

use crate::protocol::ProtocolKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CliProtocol {
    AndroidAuto,
    Carplay,
    Miracast,
    Carlife,
}

impl From<CliProtocol> for ProtocolKind {
    fn from(value: CliProtocol) -> Self {
        match value {
            CliProtocol::AndroidAuto => ProtocolKind::AndroidAuto,
            CliProtocol::Carplay => ProtocolKind::CarPlay,
            CliProtocol::Miracast => ProtocolKind::Miracast,
            CliProtocol::Carlife => ProtocolKind::CarLife,
        }
    }
}

#[derive(Debug, Clone, Parser)]
#[command(
    name = "penumbra-auto-shell",
    about = "Penumbra Automotive Projection Shell (Android Auto, CarPlay, Miracast, CarLife)"
)]
pub struct CliArgs {
    /// Projection protocol backend to activate.
    #[arg(short, long, value_enum, default_value_t = CliProtocol::AndroidAuto)]
    pub protocol: CliProtocol,

    /// Wayland output connector name (e.g. "HDMI-A-1", "HEADLESS-1", or "external").
    #[arg(short, long, default_value = "external")]
    pub output: String,

    /// Logical shell width in pixels.
    #[arg(long, default_value_t = 1280)]
    pub width: u32,

    /// Logical shell height in pixels.
    #[arg(long, default_value_t = 720)]
    pub height: u32,
}
