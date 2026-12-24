#![deny(unsafe_code)]
//! libretouch-displayd -- the single owner of the OLED.
//!
//! See `docs/display-server.md` for why this process exists. In short: DRM
//! master is exclusive, the panel is one resource, and handover between
//! long-lived processes is a protocol that has to be right at every pair.
//! One owner turns that into ordinary client connections.

mod drm;
mod frame;
mod kmsg;
mod link;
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
    #[arg(
        long,
        default_value = "/dev/dri/card0",
        env = "LIBRETOUCH_DISPLAY_DEVICE"
    )]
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

    /// How long to keep looking for the panel before concluding this device
    /// does not have one.
    ///
    /// This unit starts before `basic.target` so the animation is on screen
    /// while the system is still coming up, which means it can easily run
    /// before the panel driver has probed. Short window, because the only
    /// thing waiting longer buys is a later splash on a device that has a
    /// display; a device without one exits cleanly at the end of it.
    #[arg(long, default_value_t = 10, env = "LIBRETOUCH_DISPLAY_WAIT")]
    wait_for_panel_seconds: u64,
}

/// Open the panel, tolerating both a slow driver probe and no panel at all.
///
/// `Ok(None)` means this device has no display: one image is shared by every
/// libretouch device and not all of them have an OLED. That is a clean exit,
/// not a failure -- the unit is `Restart=on-failure` precisely so this case
/// does not become a restart loop against hardware that will never appear.
async fn open_panel(device: &std::path::Path, wait: Duration) -> Result<Option<drm::Output>> {
    const POLL: Duration = Duration::from_millis(250);

    let deadline = tokio::time::Instant::now() + wait;
    let mut reported = false;
    loop {
        match drm::Output::open(device) {
            Ok(output) => return Ok(Some(output)),
            Err(DisplayError::Absent(reason)) => {
                if tokio::time::Instant::now() >= deadline {
                    tracing::info!(
                        device = %device.display(),
                        reason,
                        "no display on this device; exiting"
                    );
                    return Ok(None);
                }
                // Once, not every 250ms: on a display-less device this is the
                // expected path and should cost one line, not forty.
                if !reported {
                    tracing::debug!(
                        device = %device.display(),
                        reason,
                        wait_seconds = wait.as_secs(),
                        "no panel yet; waiting for the driver to probe"
                    );
                    reported = true;
                }
                tokio::time::sleep(POLL).await;
            }
            // A card that exists but cannot be driven is a real fault: fail
            // and let systemd restart, which is what Restart=on-failure is
            // for.
            Err(error) => {
                return Err(anyhow::Error::new(error))
                    .with_context(|| format!("open {}", device.display()));
            }
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    // See kmsg.rs: the journal drops everything this unit says before the
    // clock is corrected, which is all of its startup.
    let log = kmsg::Tee::new();
    let reaches_kmsg = log.reaches_kmsg();
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_writer(log)
        // Nothing reads this on a terminal: the output goes to journald and
        // to the kernel ring buffer, where escape sequences are noise that
        // has to be filtered back out before the log can be read.
        .with_ansi(false)
        .try_init()
        .map_err(|error| anyhow::anyhow!("initialize tracing: {error}"))?;

    let args = Args::parse();
    tracing::info!(
        device = %args.device.display(),
        splash = %args.splash.display(),
        splash_timeout_seconds = args.splash_timeout_seconds,
        wait_for_panel_seconds = args.wait_for_panel_seconds,
        kmsg = reaches_kmsg,
        "starting"
    );
    if !reaches_kmsg {
        // Deliberately after "starting", so the journal shows what was lost
        // rather than only that something was.
        tracing::warn!(
            "cannot write /dev/kmsg; early-boot logging is journal-only and will be discarded"
        );
    }

    // Opened once, held forever. This is the entire point of the process: DRM
    // master is taken at startup and never released, so no other process can
    // take it and no modeset is ever redone.
    let Some(output) = open_panel(
        &args.device,
        Duration::from_secs(args.wait_for_panel_seconds),
    )
    .await?
    else {
        return Ok(());
    };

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
