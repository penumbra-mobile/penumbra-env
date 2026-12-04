use std::net::SocketAddr;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::protocol::ProtocolError;

/// Standard Baidu CarLife TCP ports (control, video, audio).
pub const CARLIFE_CONTROL_PORT: u16 = 7240;
pub const CARLIFE_VIDEO_PORT: u16 = 8240;
pub const CARLIFE_AUDIO_PORT: u16 = 9240;

/// Async TCP transport for Baidu CarLife over Wi-Fi.
pub struct CarLifeTcpTransport {
    stream: TcpStream,
}

impl CarLifeTcpTransport {
    pub async fn connect(addr: SocketAddr) -> Result<Self, ProtocolError> {
        let stream = TcpStream::connect(addr).await.map_err(|e| {
            ProtocolError::TransportUnavailable(format!("CarLife TCP connect to {addr} failed: {e}"))
        })?;
        let _ = stream.set_nodelay(true);
        Ok(Self { stream })
    }

    pub async fn read_bytes(&mut self, buf: &mut [u8]) -> Result<usize, ProtocolError> {
        let n = self.stream.read(buf).await.map_err(|e| {
            ProtocolError::TransportUnavailable(format!("CarLife TCP read failed: {e}"))
        })?;
        if n == 0 {
            return Err(ProtocolError::TransportUnavailable(
                "CarLife TCP connection closed".to_string(),
            ));
        }
        Ok(n)
    }

    pub async fn write_bytes(&mut self, data: &[u8]) -> Result<(), ProtocolError> {
        self.stream.write_all(data).await.map_err(|e| {
            ProtocolError::TransportUnavailable(format!("CarLife TCP write failed: {e}"))
        })
    }
}

/// Probes whether a Baidu CarLife headunit control port is reachable.
pub async fn probe_carlife_endpoint(headunit_ip: &str, port: u16) -> bool {
    let addr = format!("{headunit_ip}:{port}");
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        TcpStream::connect(&addr),
    )
    .await
    .map(|r| r.is_ok())
    .unwrap_or(false)
}

pub fn start_wifi() -> Result<(), ProtocolError> {
    Ok(())
}
