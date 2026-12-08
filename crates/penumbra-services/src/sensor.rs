//! iio-sensor-proxy client with mock fallback for ambient light and orientation.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use futures_util::StreamExt;
use tokio::sync::watch;
use tracing::{info, warn};

/// Orientation reported by net.hadess.SensorProxy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Orientation {
    Normal,
    BottomUp,
    LeftUp,
    RightUp,
    Undefined,
}

impl Orientation {
    pub fn from_sensor_str(s: &str) -> Self {
        match s {
            "normal" => Self::Normal,
            "bottom-up" => Self::BottomUp,
            "left-up" => Self::LeftUp,
            "right-up" => Self::RightUp,
            "undefined" | "" => Self::Undefined,
            _ => Self::Undefined,
        }
    }

    pub fn to_degrees(self) -> Option<i32> {
        match self {
            Self::Normal => Some(0),
            Self::LeftUp => Some(90),
            Self::BottomUp => Some(180),
            Self::RightUp => Some(270),
            Self::Undefined => None,
        }
    }
}

/// Instantaneous sensor telemetry.
#[derive(Debug, Clone, PartialEq)]
pub struct SensorInfo {
    pub ambient_light_lux: f64,
    pub orientation: Orientation,
}

impl Default for SensorInfo {
    fn default() -> Self {
        Self {
            ambient_light_lux: 420.0,
            orientation: Orientation::Normal,
        }
    }
}

#[zbus::proxy(
    interface = "net.hadess.SensorProxy",
    default_service = "net.hadess.SensorProxy",
    default_path = "/net/hadess/SensorProxy"
)]
trait SensorProxyDbus {
    #[zbus(property)]
    fn has_accelerometer(&self) -> zbus::Result<bool>;

    #[zbus(property)]
    fn has_ambient_light(&self) -> zbus::Result<bool>;

    #[zbus(property)]
    fn light_level(&self) -> zbus::Result<f64>;

    #[zbus(property)]
    fn accelerometer_orientation(&self) -> zbus::Result<String>;

    fn claim_accelerometer(&self) -> zbus::Result<()>;

    fn release_accelerometer(&self) -> zbus::Result<()>;
}

/// Sensor service providing orientation and light sensor telemetry.
pub struct SensorService {
    _info_tx: watch::Sender<SensorInfo>,
    info_rx: watch::Receiver<SensorInfo>,
    is_mock: Arc<AtomicBool>,
}

impl SensorService {
    pub async fn new() -> Self {
        let (info_tx, info_rx) = watch::channel(SensorInfo::default());
        let is_mock = Arc::new(AtomicBool::new(false));

        let service = Self {
            _info_tx: info_tx.clone(),
            info_rx,
            is_mock: is_mock.clone(),
        };

        match zbus::connection::Connection::system().await {
            Ok(connection) => match SensorProxyDbusProxy::new(&connection).await {
                Ok(proxy) => {
                    info!("Connected to SensorProxy on system bus");
                    tokio::spawn(Self::run_dbus_poller(proxy, info_tx));
                }
                Err(err) => {
                    warn!("Failed to bind SensorProxy: {err}. Starting mock provider");
                    is_mock.store(true, Ordering::SeqCst);
                    tokio::spawn(Self::run_mock_simulator(info_tx));
                }
            },
            Err(err) => {
                warn!("System D-Bus unavailable: {err}. Starting mock sensor provider");
                is_mock.store(true, Ordering::SeqCst);
                tokio::spawn(Self::run_mock_simulator(info_tx));
            }
        }

        service
    }

    pub fn new_mock(lux: f64, orientation: Orientation) -> Self {
        let (info_tx, info_rx) = watch::channel(SensorInfo {
            ambient_light_lux: lux,
            orientation,
        });
        Self {
            _info_tx: info_tx,
            info_rx,
            is_mock: Arc::new(AtomicBool::new(true)),
        }
    }

    pub fn subscribe(&self) -> watch::Receiver<SensorInfo> {
        self.info_rx.clone()
    }

    pub fn current(&self) -> SensorInfo {
        self.info_rx.borrow().clone()
    }

    pub fn is_mock(&self) -> bool {
        self.is_mock.load(Ordering::SeqCst)
    }

    async fn run_dbus_poller(proxy: SensorProxyDbusProxy<'_>, tx: watch::Sender<SensorInfo>) {
        let mut claimed = false;
        if proxy.has_accelerometer().await.unwrap_or(false) {
            match proxy.claim_accelerometer().await {
                Ok(()) => claimed = true,
                Err(err) => warn!("Failed to claim SensorProxy accelerometer: {err}"),
            }
        }

        let read_info = || async {
            let lux = proxy.light_level().await.unwrap_or(420.0);
            let orient_str = proxy.accelerometer_orientation().await.unwrap_or_default();
            SensorInfo {
                ambient_light_lux: lux,
                orientation: Orientation::from_sensor_str(orient_str.trim()),
            }
        };

        let _ = tx.send(read_info().await);

        let mut orient_stream = proxy.receive_accelerometer_orientation_changed().await;
        let mut has_accel_stream = proxy.receive_has_accelerometer_changed().await;
        let mut interval = tokio::time::interval(tokio::time::Duration::from_secs(5));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            tokio::select! {
                change = orient_stream.next() => {
                    let Some(change) = change else {
                        break;
                    };
                    if let Ok(orient_str) = change.get().await {
                        let lux = proxy.light_level().await.unwrap_or(420.0);
                        let _ = tx.send(SensorInfo {
                            ambient_light_lux: lux,
                            orientation: Orientation::from_sensor_str(orient_str.trim()),
                        });
                    }
                }
                has_accel = has_accel_stream.next() => {
                    if let Some(has_accel) = has_accel {
                        if !claimed && has_accel.get().await.unwrap_or(false) {
                            if proxy.claim_accelerometer().await.is_ok() {
                                claimed = true;
                                let _ = tx.send(read_info().await);
                            }
                        }
                    }
                }
                _ = interval.tick() => {
                    if !claimed && proxy.has_accelerometer().await.unwrap_or(false) {
                        if proxy.claim_accelerometer().await.is_ok() {
                            claimed = true;
                        }
                    }
                    let _ = tx.send(read_info().await);
                }
            }
        }
    }

    async fn run_mock_simulator(tx: watch::Sender<SensorInfo>) {
        loop {
            tokio::time::sleep(tokio::time::Duration::from_secs(12)).await;
            let _ = tx.send(SensorInfo {
                ambient_light_lux: 450.0,
                orientation: Orientation::Normal,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orientation_parses_and_maps_to_degrees() {
        assert_eq!(Orientation::from_sensor_str("normal").to_degrees(), Some(0));
        assert_eq!(Orientation::from_sensor_str("left-up").to_degrees(), Some(90));
        assert_eq!(Orientation::from_sensor_str("bottom-up").to_degrees(), Some(180));
        assert_eq!(Orientation::from_sensor_str("right-up").to_degrees(), Some(270));
        assert_eq!(Orientation::from_sensor_str("undefined").to_degrees(), None);
        assert_eq!(Orientation::from_sensor_str("").to_degrees(), None);
    }
}
