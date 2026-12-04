use std::path::{Path, PathBuf};

use tokio::fs::{File, OpenOptions};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::protocol::ProtocolError;

/// Default Linux FunctionFS / iAP2 gadget endpoint directory for wired CarPlay.
pub const DEFAULT_CARPLAY_FFS_DIR: &str = "/dev/ffs-iap2";

/// Async USB transport for wired CarPlay (iAP2 over USB bulk + NCM).
pub struct CarPlayUsbTransport {
    ep_in: File,
    ep_out: File,
}

impl CarPlayUsbTransport {
    pub async fn open(ffs_dir: &Path) -> Result<Self, ProtocolError> {
        let ep_in_path: PathBuf = ffs_dir.join("ep1");
        let ep_out_path: PathBuf = ffs_dir.join("ep2");

        let ep_in = OpenOptions::new()
            .write(true)
            .open(&ep_in_path)
            .await
            .map_err(|e| {
                ProtocolError::TransportUnavailable(format!(
                    "failed to open CarPlay IN endpoint {}: {e}",
                    ep_in_path.display()
                ))
            })?;

        let ep_out = OpenOptions::new()
            .read(true)
            .open(&ep_out_path)
            .await
            .map_err(|e| {
                ProtocolError::TransportUnavailable(format!(
                    "failed to open CarPlay OUT endpoint {}: {e}",
                    ep_out_path.display()
                ))
            })?;

        Ok(Self { ep_in, ep_out })
    }

    pub async fn read_packet(&mut self, buf: &mut [u8]) -> Result<usize, ProtocolError> {
        let n = self.ep_out.read(buf).await.map_err(|e| {
            ProtocolError::TransportUnavailable(format!("CarPlay USB read failed: {e}"))
        })?;
        if n == 0 {
            return Err(ProtocolError::TransportUnavailable(
                "CarPlay USB endpoint closed".to_string(),
            ));
        }
        Ok(n)
    }

    pub async fn write_packet(&mut self, data: &[u8]) -> Result<(), ProtocolError> {
        self.ep_in.write_all(data).await.map_err(|e| {
            ProtocolError::TransportUnavailable(format!("CarPlay USB write failed: {e}"))
        })
    }
}

pub fn start_iap2_usb() -> Result<(), ProtocolError> {
    let ffs = Path::new(DEFAULT_CARPLAY_FFS_DIR);
    if !ffs.exists() {
        return Err(ProtocolError::TransportUnavailable(format!(
            "CarPlay FunctionFS directory {} not mounted",
            ffs.display()
        )));
    }
    Ok(())
}
