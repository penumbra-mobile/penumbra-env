use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::sync::watch;

use crate::protocol::{ProtocolKind, SessionState, TransportKind};

pub const DEFAULT_CONTROL_SOCKET: &str = "/run/penumbra-auto-shell.sock";

/// Protocol selection mode exposed to Penumbra Settings / QuickSettings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProtocolMode {
    Automatic,
    Protocol(ProtocolKind),
}

impl Default for ProtocolMode {
    fn default() -> Self {
        Self::Automatic
    }
}

/// Live status snapshot broadcast over the control socket.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlStatus {
    pub mode: ProtocolMode,
    pub transport: TransportKind,
    pub active_protocol: Option<ProtocolKind>,
    pub session_state: SessionState,
    pub paired_device: Option<String>,
}

impl Default for ControlStatus {
    fn default() -> Self {
        Self {
            mode: ProtocolMode::Automatic,
            transport: TransportKind::Wireless,
            active_protocol: None,
            session_state: SessionState::Disconnected,
            paired_device: None,
        }
    }
}

/// Commands accepted from Penumbra Settings, QuickSettings, or CLI.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "kebab-case")]
pub enum ControlCommand {
    GetStatus,
    SetMode { mode: ProtocolMode },
    SetTransport { transport: TransportKind },
    Connect,
    Disconnect,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum ControlResponse {
    Status(ControlStatus),
    Ok,
    Error { message: String },
}

/// Runs the Unix Domain Socket control server for `penumbra-auto-shell`.
pub async fn serve_control_socket(
    socket_path: PathBuf,
    status_rx: watch::Receiver<ControlStatus>,
    cmd_tx: tokio::sync::mpsc::Sender<ControlCommand>,
) -> std::io::Result<()> {
    if Path::new(&socket_path).exists() {
        let _ = std::fs::remove_file(&socket_path);
    }
    let listener = UnixListener::bind(&socket_path)?;

    loop {
        let (stream, _) = listener.accept().await?;
        let status_rx = status_rx.clone();
        let cmd_tx = cmd_tx.clone();

        tokio::spawn(async move {
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();

            while let Ok(Some(line)) = lines.next_line().await {
                let resp = match serde_json::from_str::<ControlCommand>(&line) {
                    Ok(ControlCommand::GetStatus) => {
                        ControlResponse::Status(status_rx.borrow().clone())
                    }
                    Ok(cmd) => match cmd_tx.send(cmd).await {
                        Ok(()) => ControlResponse::Ok,
                        Err(e) => ControlResponse::Error {
                            message: e.to_string(),
                        },
                    },
                    Err(e) => ControlResponse::Error {
                        message: format!("invalid command: {e}"),
                    },
                };

                if let Ok(mut json) = serde_json::to_string(&resp) {
                    json.push('\n');
                    if writer.write_all(json.as_bytes()).await.is_err() {
                        break;
                    }
                }
            }
        });
    }
}
