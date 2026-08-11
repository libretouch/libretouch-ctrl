#![deny(unsafe_code)]
//! libretouch-displayd -- the single owner of the OLED.
//!
//! See `docs/display-server.md` for why this process exists. In short: DRM
//! master is exclusive, the panel is one resource, and handover between
//! long-lived processes is a protocol that has to be right at every pair.
//! One owner turns that into ordinary client connections.

mod drm;
mod frame;
mod phase;
mod service;
mod splash;

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::Parser;
use tracing_subscriber::EnvFilter;

pub use crate::drm::DisplayError;

#[derive(Debug, Parser)]
#[command(name = "libretouch-displayd", version, about)]
struct Args {
    /// DRM card for the OLED.
    #[arg(long, default_value = "/dev/dri/card0", env = "LIBRETOUCH_DISPLAY_DEVICE")]
    device: PathBuf,

    /// Boot animation. A missing file is not fatal: the server starts with the
    /// panel off and waits for a client.
    #[arg(
        long,
        default_value = "/usr/share/libretouch/boot-splash.gif",
        env = "LIBRETOUCH_DISPLAY_SPLASH"
    )]
    splash: PathBuf,

    /// Give up on the boot animation after this long if no client has
    /// connected, and disable the panel. Guards against an OLED left showing
    /// a static logo when the rest of the system failed to come up.
    #[arg(long, default_value_t = 120, env = "LIBRETOUCH_DISPLAY_SPLASH_TIMEOUT")]
    splash_timeout_seconds: u64,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .try_init()
        .map_err(|error| anyhow::anyhow!("initialize tracing: {error}"))?;

    let args = Args::parse();
    tracing::info!(
        device = %args.device.display(),
        splash = %args.splash.display(),
        splash_timeout_seconds = args.splash_timeout_seconds,
        "starting"
    );

    // Opened once, held forever. This is the entire point of the process: DRM
    // master is taken at startup and never released, so no other process can
    // take it and no modeset is ever redone.
    let output = drm::Output::open(&args.device)
        .with_context(|| format!("open {}", args.device.display()))?;

    let splash = match splash::Splash::load(&args.splash) {
        Ok(splash) => Some(splash),
        Err(error) => {
            // Not fatal. A device that boots without its animation should
            // still show status once libretouch-ctrl connects.
            tracing::warn!(%error, "no boot animation; starting with the panel off");
            None
        }
    };

    service::run(
        output,
        splash,
        Duration::from_secs(args.splash_timeout_seconds),
    )
    .await
}
