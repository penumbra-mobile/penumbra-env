use std::net::SocketAddr;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::protocol::ProtocolError;

/// Default AirPlay / CarPlay RTSP control port.
pub const DEFAULT_AIRPLAY_PORT: u16 = 7000;

/// Wi-Fi credentials and AirPlay endpoint received over iAP2 Bluetooth handover.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CarPlayWifiHandover {
    pub ssid: String,
    pub psk: String,
    pub headunit_ip: String,
    pub airplay_port: u16,
}

/// Async TCP transport for Wireless CarPlay AirPlay RTSP/HTTP control.
pub struct CarPlayWirelessTransport {
    stream: TcpStream,
}

impl CarPlayWirelessTransport {
    pub async fn connect(addr: SocketAddr) -> Result<Self, ProtocolError> {
        let stream = TcpStream::connect(addr).await.map_err(|e| {
            ProtocolError::TransportUnavailable(format!("CarPlay AirPlay connect to {addr} failed: {e}"))
        })?;
        let _ = stream.set_nodelay(true);
        Ok(Self { stream })
    }

    pub async fn read_bytes(&mut self, buf: &mut [u8]) -> Result<usize, ProtocolError> {
        let n = self.stream.read(buf).await.map_err(|e| {
            ProtocolError::TransportUnavailable(format!("CarPlay AirPlay read failed: {e}"))
        })?;
        if n == 0 {
            return Err(ProtocolError::TransportUnavailable(
                "CarPlay AirPlay connection closed".to_string(),
            ));
        }
        Ok(n)
    }

    pub async fn write_bytes(&mut self, data: &[u8]) -> Result<(), ProtocolError> {
        self.stream.write_all(data).await.map_err(|e| {
            ProtocolError::TransportUnavailable(format!("CarPlay AirPlay write failed: {e}"))
        })
    }
}

/// Probes the iAP2-provided CarPlay AirPlay endpoint on a local-only vehicle Wi-Fi
/// network (does not require internet / `online` state in NetworkManager/ConnMan).
pub async fn probe_airplay_endpoint(headunit_ip: &str, port: u16) -> bool {
    let addr = format!("{headunit_ip}:{port}");
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        TcpStream::connect(&addr),
    )
    .await
    .map(|r| r.is_ok())
    .unwrap_or(false)
}

pub fn start_airplay_wifi() -> Result<(), ProtocolError> {
    Ok(())
}
