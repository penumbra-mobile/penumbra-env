//! `net.hadess.SensorProxy` (iio-sensor-proxy) client with mock fallback.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use futures_util::StreamExt;
use tokio::sync::{mpsc, watch};
use tracing::{info, warn};

/// Orientation reported by `net.hadess.SensorProxy`.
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
            _ => Self::Undefined,
        }
    }

    pub fn to_degrees(self) -> Option<i32> {
        match self {
            Self::Normal => Some(0),
            Self::LeftUp => Some(270),
            Self::BottomUp => Some(180),
            Self::RightUp => Some(90),
            Self::Undefined => None,
        }
    }
}

/// Tilt reported by `net.hadess.SensorProxy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tilt {
    Vertical,
    TiltedUp,
    TiltedDown,
    FaceUp,
    FaceDown,
    Undefined,
}

impl Tilt {
    pub fn from_sensor_str(s: &str) -> Self {
        match s {
            "vertical" => Self::Vertical,
            "tilted-up" => Self::TiltedUp,
            "tilted-down" => Self::TiltedDown,
            "face-up" => Self::FaceUp,
            "face-down" => Self::FaceDown,
            _ => Self::Undefined,
        }
    }
}

/// Instantaneous sensor telemetry across accelerometer, ambient light, proximity, and compass.
#[derive(Debug, Clone, PartialEq)]
pub struct SensorInfo {
    pub has_accelerometer: bool,
    pub orientation: Orientation,
    pub tilt: Tilt,
    pub has_ambient_light: bool,
    pub ambient_light_lux: f64,
    pub light_level_unit: String,
    pub has_proximity: bool,
    pub proximity_near: bool,
    pub has_compass: bool,
    pub compass_heading: Option<f64>,
}

impl Default for SensorInfo {
    fn default() -> Self {
        Self {
            has_accelerometer: false,
            orientation: Orientation::Normal,
            tilt: Tilt::Undefined,
            has_ambient_light: false,
            ambient_light_lux: 420.0,
            light_level_unit: "lux".to_string(),
            has_proximity: false,
            proximity_near: false,
            has_compass: false,
            compass_heading: None,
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
    fn accelerometer_orientation(&self) -> zbus::Result<String>;

    #[zbus(property)]
    fn accelerometer_tilt(&self) -> zbus::Result<String>;

    #[zbus(property)]
    fn has_ambient_light(&self) -> zbus::Result<bool>;

    #[zbus(property)]
    fn light_level_unit(&self) -> zbus::Result<String>;

    #[zbus(property)]
    fn light_level(&self) -> zbus::Result<f64>;

    #[zbus(property)]
    fn has_proximity(&self) -> zbus::Result<bool>;

    #[zbus(property)]
    fn proximity_near(&self) -> zbus::Result<bool>;

    fn claim_accelerometer(&self) -> zbus::Result<()>;
    fn release_accelerometer(&self) -> zbus::Result<()>;
    fn claim_light(&self) -> zbus::Result<()>;
    fn release_light(&self) -> zbus::Result<()>;
    fn claim_proximity(&self) -> zbus::Result<()>;
    fn release_proximity(&self) -> zbus::Result<()>;
}

#[zbus::proxy(
    interface = "net.hadess.SensorProxy.Compass",
    default_service = "net.hadess.SensorProxy",
    default_path = "/net/hadess/SensorProxy/Compass"
)]
trait SensorProxyCompassDbus {
    #[zbus(property)]
    fn has_compass(&self) -> zbus::Result<bool>;

    #[zbus(property)]
    fn compass_heading(&self) -> zbus::Result<f64>;

    fn claim_compass(&self) -> zbus::Result<()>;
    fn release_compass(&self) -> zbus::Result<()>;
}

#[derive(Debug, Clone, Copy)]
enum SensorCommand {
    ClaimProximity(bool),
    ClaimCompass(bool),
}

/// Sensor service providing accelerometer, ambient light, proximity, and compass telemetry.
pub struct SensorService {
    _info_tx: watch::Sender<SensorInfo>,
    info_rx: watch::Receiver<SensorInfo>,
    cmd_tx: Option<mpsc::UnboundedSender<SensorCommand>>,
    is_mock: Arc<AtomicBool>,
}

impl SensorService {
    pub async fn new() -> Self {
        let (info_tx, info_rx) = watch::channel(SensorInfo::default());
        let is_mock = Arc::new(AtomicBool::new(false));
        let mut cmd_tx = None;

        match zbus::connection::Connection::system().await {
            Ok(connection) => {
                match (
                    SensorProxyDbusProxy::new(&connection).await,
                    SensorProxyCompassDbusProxy::new(&connection).await,
                ) {
                    (Ok(proxy), Ok(compass)) => {
                        info!("Connected to SensorProxy on system bus");
                        let (tx, rx) = mpsc::unbounded_channel();
                        cmd_tx = Some(tx);
                        tokio::spawn(Self::run_dbus_loop(proxy, compass, info_tx.clone(), rx));
                    }
                    (Err(err), _) | (_, Err(err)) => {
                        warn!("Failed to bind SensorProxy: {err}. Starting mock provider");
                        is_mock.store(true, Ordering::SeqCst);
                        tokio::spawn(Self::run_mock_simulator(info_tx.clone()));
                    }
                }
            }
            Err(err) => {
                warn!("System D-Bus unavailable: {err}. Starting mock sensor provider");
                is_mock.store(true, Ordering::SeqCst);
                tokio::spawn(Self::run_mock_simulator(info_tx.clone()));
            }
        }

        Self {
            _info_tx: info_tx,
            info_rx,
            cmd_tx,
            is_mock,
        }
    }

    pub fn new_mock(lux: f64, orientation: Orientation) -> Self {
        let (info_tx, info_rx) = watch::channel(SensorInfo {
            ambient_light_lux: lux,
            orientation,
            ..Default::default()
        });
        Self {
            _info_tx: info_tx,
            info_rx,
            cmd_tx: None,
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

    pub fn set_proximity_claimed(&self, claimed: bool) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(SensorCommand::ClaimProximity(claimed));
        }
    }

    pub fn set_compass_claimed(&self, claimed: bool) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(SensorCommand::ClaimCompass(claimed));
        }
    }

    async fn read_snapshot(
        proxy: &SensorProxyDbusProxy<'_>,
        compass: &SensorProxyCompassDbusProxy<'_>,
    ) -> SensorInfo {
        let has_accelerometer = proxy.has_accelerometer().await.unwrap_or(false);
        let orient_str = proxy.accelerometer_orientation().await.unwrap_or_default();
        let tilt_str = proxy.accelerometer_tilt().await.unwrap_or_default();
        let has_ambient_light = proxy.has_ambient_light().await.unwrap_or(false);
        let ambient_light_lux = proxy.light_level().await.unwrap_or(420.0);
        let light_level_unit = proxy
            .light_level_unit()
            .await
            .unwrap_or_else(|_| "lux".to_string());
        let has_proximity = proxy.has_proximity().await.unwrap_or(false);
        let proximity_near = proxy.proximity_near().await.unwrap_or(false);
        let has_compass = compass.has_compass().await.unwrap_or(false);
        let heading = compass.compass_heading().await.unwrap_or(-1.0);
        let compass_heading = if heading >= 0.0 { Some(heading) } else { None };

        SensorInfo {
            has_accelerometer,
            orientation: Orientation::from_sensor_str(orient_str.trim()),
            tilt: Tilt::from_sensor_str(tilt_str.trim()),
            has_ambient_light,
            ambient_light_lux,
            light_level_unit,
            has_proximity,
            proximity_near,
            has_compass,
            compass_heading,
        }
    }

    async fn try_claim_defaults(
        proxy: &SensorProxyDbusProxy<'_>,
        accel: &mut bool,
        light: &mut bool,
    ) {
        if !*accel && proxy.has_accelerometer().await.unwrap_or(false) {
            match proxy.claim_accelerometer().await {
                Ok(()) => *accel = true,
                Err(err) => warn!("Failed to claim SensorProxy accelerometer: {err}"),
            }
        }
        if !*light && proxy.has_ambient_light().await.unwrap_or(false) && proxy.claim_light().await.is_ok() {
            *light = true;
        }
    }

    async fn run_dbus_loop(
        proxy: SensorProxyDbusProxy<'_>,
        compass: SensorProxyCompassDbusProxy<'_>,
        tx: watch::Sender<SensorInfo>,
        mut cmd_rx: mpsc::UnboundedReceiver<SensorCommand>,
    ) {
        let mut accel_claimed = false;
        let mut light_claimed = false;
        let mut proximity_wanted = false;
        let mut proximity_claimed = false;
        let mut compass_wanted = false;
        let mut compass_claimed = false;

        Self::try_claim_defaults(&proxy, &mut accel_claimed, &mut light_claimed).await;
        let _ = tx.send(Self::read_snapshot(&proxy, &compass).await);

        let mut orient_stream = proxy.receive_accelerometer_orientation_changed().await;
        let mut tilt_stream = proxy.receive_accelerometer_tilt_changed().await;
        let mut prox_stream = proxy.receive_proximity_near_changed().await;
        let mut light_stream = proxy.receive_light_level_changed().await;
        let mut has_accel_stream = proxy.receive_has_accelerometer_changed().await;
        let mut heading_stream = compass.receive_compass_heading_changed().await;
        let mut interval = tokio::time::interval(tokio::time::Duration::from_secs(5));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            tokio::select! {
                Some(cmd) = cmd_rx.recv() => {
                    match cmd {
                        SensorCommand::ClaimProximity(want) => {
                            proximity_wanted = want;
                            if want && !proximity_claimed && proxy.has_proximity().await.unwrap_or(false) {
                                proximity_claimed = proxy.claim_proximity().await.is_ok();
                            } else if !want && proximity_claimed {
                                let _ = proxy.release_proximity().await;
                                proximity_claimed = false;
                            }
                        }
                        SensorCommand::ClaimCompass(want) => {
                            compass_wanted = want;
                            if want && !compass_claimed && compass.has_compass().await.unwrap_or(false) {
                                compass_claimed = compass.claim_compass().await.is_ok();
                            } else if !want && compass_claimed {
                                let _ = compass.release_compass().await;
                                compass_claimed = false;
                            }
                        }
                    }
                    let _ = tx.send(Self::read_snapshot(&proxy, &compass).await);
                }
                change = orient_stream.next() => {
                    let Some(_) = change else { break; };
                    let _ = tx.send(Self::read_snapshot(&proxy, &compass).await);
                }
                change = tilt_stream.next() => {
                    if change.is_some() {
                        let _ = tx.send(Self::read_snapshot(&proxy, &compass).await);
                    }
                }
                change = prox_stream.next() => {
                    if change.is_some() {
                        let _ = tx.send(Self::read_snapshot(&proxy, &compass).await);
                    }
                }
                change = light_stream.next() => {
                    if change.is_some() {
                        let _ = tx.send(Self::read_snapshot(&proxy, &compass).await);
                    }
                }
                change = heading_stream.next() => {
                    if change.is_some() {
                        let _ = tx.send(Self::read_snapshot(&proxy, &compass).await);
                    }
                }
                has_accel = has_accel_stream.next() => {
                    if has_accel.is_some() {
                        Self::try_claim_defaults(&proxy, &mut accel_claimed, &mut light_claimed).await;
                        let _ = tx.send(Self::read_snapshot(&proxy, &compass).await);
                    }
                }
                _ = interval.tick() => {
                    Self::try_claim_defaults(&proxy, &mut accel_claimed, &mut light_claimed).await;
                    if proximity_wanted && !proximity_claimed && proxy.has_proximity().await.unwrap_or(false) {
                        proximity_claimed = proxy.claim_proximity().await.is_ok();
                    }
                    if compass_wanted && !compass_claimed && compass.has_compass().await.unwrap_or(false) {
                        compass_claimed = compass.claim_compass().await.is_ok();
                    }
                    let _ = tx.send(Self::read_snapshot(&proxy, &compass).await);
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
                ..Default::default()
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
        assert_eq!(Orientation::from_sensor_str("left-up").to_degrees(), Some(270));
        assert_eq!(Orientation::from_sensor_str("bottom-up").to_degrees(), Some(180));
        assert_eq!(Orientation::from_sensor_str("right-up").to_degrees(), Some(90));
        assert_eq!(Orientation::from_sensor_str("undefined").to_degrees(), None);
        assert_eq!(Orientation::from_sensor_str("").to_degrees(), None);
    }

    #[test]
    fn tilt_parses_sensor_strings() {
        assert_eq!(Tilt::from_sensor_str("vertical"), Tilt::Vertical);
        assert_eq!(Tilt::from_sensor_str("tilted-up"), Tilt::TiltedUp);
        assert_eq!(Tilt::from_sensor_str("tilted-down"), Tilt::TiltedDown);
        assert_eq!(Tilt::from_sensor_str("face-up"), Tilt::FaceUp);
        assert_eq!(Tilt::from_sensor_str("face-down"), Tilt::FaceDown);
        assert_eq!(Tilt::from_sensor_str("undefined"), Tilt::Undefined);
    }
}
