use std::net::SocketAddr;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::protocol::ProtocolError;

/// Standard Miracast / Wi-Fi Display (WFD) RTSP control port.
pub const DEFAULT_WFD_RTSP_PORT: u16 = 7236;

/// Negotiated Wi-Fi Display (WFD) session parameters.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WfdSessionParams {
    pub sink_ip: String,
    pub rtsp_port: u16,
    pub rtp_video_port: u16,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

impl Default for WfdSessionParams {
    fn default() -> Self {
        Self {
            sink_ip: "192.168.49.1".to_string(),
            rtsp_port: DEFAULT_WFD_RTSP_PORT,
            rtp_video_port: 1028,
            width: 1280,
            height: 720,
            fps: 30,
        }
    }
}

/// Async RTSP control transport for Miracast (Wi-Fi Display).
pub struct MiracastRtspTransport {
    stream: TcpStream,
}

impl MiracastRtspTransport {
    pub async fn connect(addr: SocketAddr) -> Result<Self, ProtocolError> {
        let stream = TcpStream::connect(addr).await.map_err(|e| {
            ProtocolError::TransportUnavailable(format!("Miracast RTSP connect to {addr} failed: {e}"))
        })?;
        let _ = stream.set_nodelay(true);
        Ok(Self { stream })
    }

    pub async fn read_bytes(&mut self, buf: &mut [u8]) -> Result<usize, ProtocolError> {
        let n = self.stream.read(buf).await.map_err(|e| {
            ProtocolError::TransportUnavailable(format!("Miracast RTSP read failed: {e}"))
        })?;
        if n == 0 {
            return Err(ProtocolError::TransportUnavailable(
                "Miracast RTSP connection closed".to_string(),
            ));
        }
        Ok(n)
    }

    pub async fn write_bytes(&mut self, data: &[u8]) -> Result<(), ProtocolError> {
        self.stream.write_all(data).await.map_err(|e| {
            ProtocolError::TransportUnavailable(format!("Miracast RTSP write failed: {e}"))
        })
    }
}

/// Probes whether a Miracast sink RTSP endpoint is reachable.
pub async fn probe_rtsp_endpoint(sink_ip: &str, port: u16) -> bool {
    let addr = format!("{sink_ip}:{port}");
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        TcpStream::connect(&addr),
    )
    .await
    .map(|r| r.is_ok())
    .unwrap_or(false)
}

pub fn start_wfd_p2p() -> Result<(), ProtocolError> {
    Ok(())
}
