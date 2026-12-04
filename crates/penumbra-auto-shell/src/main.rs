use std::path::PathBuf;
use std::process::Command;
use std::rc::Rc;

use clap::Parser;
use layer_shell_slint::{Anchor, KeyboardInteractivity, Layer, LayerConfig};
use slint::{ComponentHandle, VecModel};
use tokio::sync::{mpsc, watch};
use tracing::{info, warn, Level};
use tracing_subscriber::FmtSubscriber;

use penumbra_auto_shell::cli::CliArgs;
use penumbra_auto_shell::control::{serve_control_socket, ControlStatus, DEFAULT_CONTROL_SOCKET};
use penumbra_auto_shell::protocol::{create_protocol, ProtocolKind};
use penumbra_auto_shell::shell::scan_installed_apps;

slint::include_modules!();

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let subscriber = FmtSubscriber::builder()
        .with_max_level(Level::INFO)
        .finish();
    let _ = tracing::subscriber::set_global_default(subscriber);

    let args = CliArgs::parse();
    let kind: ProtocolKind = args.protocol.into();
    let protocol = create_protocol(kind);

    info!(
        "Starting Penumbra Auto Shell ({} @ {}x{} on output '{}')",
        protocol.kind().display_name(),
        args.width,
        args.height,
        args.output
    );

    // Start UDS control server on a background Tokio runtime.
    let (_status_tx, status_rx) = watch::channel(ControlStatus::default());
    let (cmd_tx, mut cmd_rx) = mpsc::channel(32);
    std::thread::spawn(move || {
        let Ok(rt) = tokio::runtime::Runtime::new() else {
            return;
        };
        rt.block_on(async move {
            tokio::spawn(async move {
                while let Some(cmd) = cmd_rx.recv().await {
                    info!("Received control command: {:?}", cmd);
                }
            });
            if let Err(e) =
                serve_control_socket(PathBuf::from(DEFAULT_CONTROL_SOCKET), status_rx, cmd_tx).await
            {
                warn!("Control socket stopped: {e}");
            }
        });
    });

    let config = LayerConfig::default()
        .with_namespace("penumbra-auto-shell")
        .with_layer(Layer::Top)
        .with_anchor(Anchor::Top | Anchor::Bottom | Anchor::Left | Anchor::Right)
        .with_size(args.width, args.height)
        .with_exclusive_zone(-1)
        .with_keyboard_interactivity(KeyboardInteractivity::OnDemand)
        .with_output(args.output);

    layer_shell_slint::init(config)?;

    let ui = AutoShellWindow::new()?;
    ui.set_protocol_name(protocol.kind().display_name().into());
    ui.set_clock_text(chrono::Local::now().format("%H:%M").to_string().into());

    let installed: Vec<AutoAppItem> = scan_installed_apps()
        .into_iter()
        .map(|app| AutoAppItem {
            name: app.name.into(),
            exec: app.exec.into(),
            badge: app.badge.into(),
        })
        .collect();
    ui.set_apps(Rc::new(VecModel::from(installed)).into());

    ui.on_launch_app(|exec| {
        let mut parts = exec.split_whitespace();
        if let Some(bin) = parts.next() {
            let args: Vec<&str> = parts.collect();
            if let Err(e) = Command::new(bin).args(&args).spawn() {
                warn!("Failed to launch '{exec}': {e}");
            }
        }
    });

    ui.show()?;
    slint::run_event_loop()?;
    Ok(())
}
