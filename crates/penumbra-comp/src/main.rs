//! Penumbra Compositor binary entrypoint.

use clap::Parser;
use tracing::Level;
use tracing_subscriber::FmtSubscriber;

use penumbra_comp::{CliArgs, PenumbraCompositor};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let subscriber = FmtSubscriber::builder()
        .with_max_level(Level::INFO)
        .finish();
    let _ = tracing::subscriber::set_global_default(subscriber);

    let args = CliArgs::parse();
    if args.fb_splash {
        penumbra_comp::boot_splash::render_fb0_splash();
        return Ok(());
    }
    if args.fb_splash_loop {
        penumbra_comp::boot_splash::run_fb0_splash_loop();
        return Ok(());
    }
    let mut compositor = PenumbraCompositor::new(args);
    compositor.run()?;

    Ok(())
}
