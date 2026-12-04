use std::path::{Path, PathBuf};

use tokio::fs::{File, OpenOptions};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::framing::{AapFrame, MAX_FRAME_PAYLOAD};
use crate::protocol::ProtocolError;

/// Default Linux FunctionFS mount point for Android Open Accessory (AOA2) gadget mode.
pub const DEFAULT_FFS_DIR: &str = "/dev/ffs-aap";

/// Google AOA2 USB gadget vendor/product IDs.
pub const AOA_VID: u16 = 0x18D1;
pub const AOA_PID_ACCESSORY: u16 = 0x2D00;
pub const AOA_PID_ACCESSORY_ADB: u16 = 0x2D01;

#[derive(Debug, Clone)]
pub struct UsbGadgetConfig {
    pub ffs_dir: PathBuf,
    pub gadget_name: String,
    pub udc: Option<String>,
}

impl Default for UsbGadgetConfig {
    fn default() -> Self {
        Self {
            ffs_dir: PathBuf::from(DEFAULT_FFS_DIR),
            gadget_name: "penumbra_aa".to_string(),
            udc: None,
        }
    }
}

/// Async FunctionFS bulk-endpoint transport for Android Auto (phone-as-gadget).
pub struct AoaUsbTransport {
    ep_in: File,
    ep_out: File,
    read_buf: Vec<u8>,
}

impl AoaUsbTransport {
    /// Opens FunctionFS bulk endpoints (`ep1` = IN to host, `ep2` = OUT from host).
    pub async fn open(ffs_dir: &Path) -> Result<Self, ProtocolError> {
        let ep_in_path = ffs_dir.join("ep1");
        let ep_out_path = ffs_dir.join("ep2");

        let ep_in = OpenOptions::new()
            .write(true)
            .open(&ep_in_path)
            .await
            .map_err(|e| {
                ProtocolError::TransportUnavailable(format!(
                    "failed to open FunctionFS IN endpoint {}: {e}",
                    ep_in_path.display()
                ))
            })?;

        let ep_out = OpenOptions::new()
            .read(true)
            .open(&ep_out_path)
            .await
            .map_err(|e| {
                ProtocolError::TransportUnavailable(format!(
                    "failed to open FunctionFS OUT endpoint {}: {e}",
                    ep_out_path.display()
                ))
            })?;

        Ok(Self {
            ep_in,
            ep_out,
            read_buf: Vec::with_capacity(MAX_FRAME_PAYLOAD + 16),
        })
    }

    /// Reads and decodes the next AAP frame from the headunit over USB bulk OUT.
    pub async fn read_frame(&mut self) -> Result<AapFrame, ProtocolError> {
        let mut tmp = [0u8; MAX_FRAME_PAYLOAD + 16];
        loop {
            if let Ok((frame, consumed)) = AapFrame::decode(&self.read_buf) {
                self.read_buf.drain(..consumed);
                return Ok(frame);
            }
            let n = self.ep_out.read(&mut tmp).await.map_err(|e| {
                ProtocolError::TransportUnavailable(format!("USB bulk read failed: {e}"))
            })?;
            if n == 0 {
                return Err(ProtocolError::TransportUnavailable(
                    "USB FunctionFS endpoint closed".to_string(),
                ));
            }
            self.read_buf.extend_from_slice(&tmp[..n]);
        }
    }

    /// Encodes and writes an AAP frame to the headunit over USB bulk IN.
    pub async fn write_frame(&mut self, frame: &AapFrame) -> Result<(), ProtocolError> {
        let wire = frame.encode();
        self.ep_in.write_all(&wire).await.map_err(|e| {
            ProtocolError::TransportUnavailable(format!("USB bulk write failed: {e}"))
        })
    }
}

pub fn start_aoa2() -> Result<(), ProtocolError> {
    let ffs = Path::new(DEFAULT_FFS_DIR);
    if !ffs.exists() {
        return Err(ProtocolError::TransportUnavailable(format!(
            "FunctionFS directory {} not mounted (configure ConfigFS AOA2 gadget first)",
            ffs.display()
        )));
    }
    Ok(())
}
