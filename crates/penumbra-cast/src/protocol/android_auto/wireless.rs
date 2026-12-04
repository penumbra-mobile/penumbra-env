use std::net::SocketAddr;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::framing::{AapFrame, MAX_FRAME_PAYLOAD};
use crate::protocol::ProtocolError;

/// Standard Android Auto Wireless TCP port.
pub const DEFAULT_AAP_TCP_PORT: u16 = 5277;

/// Wi-Fi credentials and endpoint received from the headunit over Bluetooth WPP.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WppHandoverInfo {
    pub ssid: String,
    pub psk: String,
    pub bssid: Option<String>,
    pub headunit_ip: String,
    pub port: u16,
}

/// Async TCP transport for Android Auto Wireless (port 5277).
pub struct AapTcpTransport {
    stream: TcpStream,
    read_buf: Vec<u8>,
}

impl AapTcpTransport {
    /// Connects to a headunit listening on `addr` (e.g. `127.0.0.1:5277` for OpenAuto).
    pub async fn connect(addr: SocketAddr) -> Result<Self, ProtocolError> {
        let stream = TcpStream::connect(addr).await.map_err(|e| {
            ProtocolError::TransportUnavailable(format!("TCP connect to {addr} failed: {e}"))
        })?;
        let _ = stream.set_nodelay(true);
        Ok(Self {
            stream,
            read_buf: Vec::with_capacity(MAX_FRAME_PAYLOAD + 16),
        })
    }

    /// Listens on `addr` and accepts a single incoming headunit/phone connection.
    pub async fn accept_one(addr: SocketAddr) -> Result<Self, ProtocolError> {
        let listener = TcpListener::bind(addr).await.map_err(|e| {
            ProtocolError::TransportUnavailable(format!("TCP bind {addr} failed: {e}"))
        })?;
        let (stream, _) = listener.accept().await.map_err(|e| {
            ProtocolError::TransportUnavailable(format!("TCP accept on {addr} failed: {e}"))
        })?;
        let _ = stream.set_nodelay(true);
        Ok(Self {
            stream,
            read_buf: Vec::with_capacity(MAX_FRAME_PAYLOAD + 16),
        })
    }

    /// Reads and decodes the next AAP frame from the TCP stream.
    pub async fn read_frame(&mut self) -> Result<AapFrame, ProtocolError> {
        let mut tmp = [0u8; MAX_FRAME_PAYLOAD + 16];
        loop {
            if let Ok((frame, consumed)) = AapFrame::decode(&self.read_buf) {
                self.read_buf.drain(..consumed);
                return Ok(frame);
            }
            let n = self.stream.read(&mut tmp).await.map_err(|e| {
                ProtocolError::TransportUnavailable(format!("TCP read failed: {e}"))
            })?;
            if n == 0 {
                return Err(ProtocolError::TransportUnavailable(
                    "TCP connection closed by peer".to_string(),
                ));
            }
            self.read_buf.extend_from_slice(&tmp[..n]);
        }
    }

    /// Encodes and writes an AAP frame to the TCP stream.
    pub async fn write_frame(&mut self, frame: &AapFrame) -> Result<(), ProtocolError> {
        let wire = frame.encode();
        self.stream.write_all(&wire).await.map_err(|e| {
            ProtocolError::TransportUnavailable(format!("TCP write failed: {e}"))
        })
    }
}

/// Checks whether a local-only vehicle Wi-Fi connection can reach `headunit_ip:port`
/// without requiring internet (`online`) connectivity.
pub async fn probe_local_endpoint(headunit_ip: &str, port: u16) -> bool {
    let addr = format!("{headunit_ip}:{port}");
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        TcpStream::connect(&addr),
    )
    .await
    .map(|r| r.is_ok())
    .unwrap_or(false)
}

pub fn start_wifi_direct() -> Result<(), ProtocolError> {
    Ok(())
}
