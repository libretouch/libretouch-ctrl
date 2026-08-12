//! What is on the panel, and who decided it.
//!
//! The rules, in the order they were asked for:
//!
//! 1. At startup the server plays the boot animation. Nobody else owns the
//!    panel; there is no client yet.
//! 2. When a client presents its first frame, the animation is **not** cut
//!    off mid-way. The handover waits for the current loop to reach its last
//!    frame, so the transition happens at the animation's own seam rather
//!    than at an arbitrary point. On a 52-frame logo that is the difference
//!    between a dissolve and a glitch.
//! 3. If the boot phase ends -- animation exhausted or timed out -- and no
//!    client ever arrived, the panel is **disabled**, not merely blanked. An
//!    OLED showing a static logo indefinitely burns it in.
//! 4. Once a client is connected, burn-in is the client's problem. It knows
//!    about standby, idle timeouts and what it is drawing; the server does
//!    not and must not second-guess it.
//!
//! Kept free of DRM and D-Bus types so the transitions can be tested
//! directly -- they are the part most likely to be got subtly wrong.

use std::time::Duration;

use crate::frame::Grey4Frame;

/// What the server is currently doing with the panel.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    /// Playing the boot animation; no client has presented yet.
    Splash,
    /// A client has presented, but the animation is finishing its loop first.
    HandingOver,
    /// A client owns the panel.
    Client,
    /// Panel disabled. Either the boot phase ended with nobody watching, or
    /// the client went away.
    Off,
}

impl Phase {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Splash => "splash",
            Self::HandingOver => "handing-over",
            Self::Client => "client",
            Self::Off => "off",
        }
    }
}

/// What the caller should do to the panel as a result of an event.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Action {
    /// Nothing to do.
    None,
    /// Push this frame.
    Show(Box<Grey4Frame>),
    /// Power the panel down.
    Disable,
}

#[derive(Debug)]
pub struct Machine {
    phase: Phase,
    /// Frame a client presented while the animation was still finishing.
    /// Only the newest is kept: an older frame is stale by definition, and
    /// the client is describing a current state rather than queueing work.
    pending: Option<Grey4Frame>,
    splash_timeout: Duration,
    elapsed: Duration,
    /// Whether an animation is actually playing. Without one there is no
    /// loop-completion event, so the handover seam cannot be used.
    has_splash: bool,
}

impl Machine {
    #[must_use]
    pub fn new(splash_timeout: Duration, has_splash: bool) -> Self {
        Self {
            phase: Phase::Splash,
            pending: None,
            splash_timeout,
            elapsed: Duration::ZERO,
            has_splash,
        }
    }

    #[must_use]
    pub const fn phase(&self) -> Phase {
        self.phase
    }

    /// A client presented a frame.
    pub fn present(&mut self, frame: Grey4Frame) -> Action {
        match self.phase {
            // Rule 2: do not cut the animation off. Hold the frame until the
            // loop completes.
            // Waiting for the end of a loop only makes sense when a loop is
            // running.  With no animation there is nothing to be smooth about
            // and nothing that will ever report a loop completing, so a
            // client that waits here waits forever -- which is exactly what
            // happened on hardware when the boot GIF failed to decode: the
            // panel sat dark in HandingOver with a frame pending.
            Phase::Splash if !self.has_splash => {
                self.phase = Phase::Client;
                tracing::info!("client presented and there is no animation; taking the panel now");
                Action::Show(Box::new(frame))
            }
            Phase::Splash => {
                self.phase = Phase::HandingOver;
                self.pending = Some(frame);
                tracing::info!("client presented during splash; handing over at end of loop");
                Action::None
            }
            Phase::HandingOver => {
                self.pending = Some(frame);
                Action::None
            }
            // Rule 4: from here the client drives, including waking the panel
            // back up after it asked for it to be turned off.
            Phase::Client | Phase::Off => {
                self.phase = Phase::Client;
                Action::Show(Box::new(frame))
            }
        }
    }

    /// The boot animation reached the end of a loop.
    pub fn splash_loop_completed(&mut self) -> Action {
        if self.phase == Phase::HandingOver {
            self.phase = Phase::Client;
            tracing::info!("splash loop finished; client now owns the panel");
            return self
                .pending
                .take()
                .map_or(Action::None, |frame| Action::Show(Box::new(frame)));
        }
        Action::None
    }

    /// Time passed during the boot phase.
    pub fn tick(&mut self, delta: Duration) -> Action {
        if !matches!(self.phase, Phase::Splash) {
            return Action::None;
        }
        self.elapsed += delta;
        if self.elapsed >= self.splash_timeout {
            self.phase = Phase::Off;
            tracing::warn!(
                seconds = self.splash_timeout.as_secs(),
                "no client connected before the splash timeout; disabling panel"
            );
            return Action::Disable;
        }
        Action::None
    }

    /// The client asked for the panel off but is keeping its claim.
    pub fn blank(&mut self) -> Action {
        // Deliberately allowed from any phase: a client that comes up already
        // in standby should be able to say so without first drawing a frame
        // it does not want shown.
        self.phase = Phase::Client;
        self.pending = None;
        Action::Disable
    }

    /// The client released the panel, or vanished from the bus.
    pub fn client_gone(&mut self) -> Action {
        self.pending = None;
        if self.phase == Phase::Off {
            return Action::None;
        }
        self.phase = Phase::Off;
        tracing::info!("client gone; disabling panel");
        Action::Disable
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame() -> Grey4Frame {
        Grey4Frame::black()
    }

    fn machine() -> Machine {
        Machine::new(Duration::from_mins(1), true)
    }

    #[test]
    fn with_no_animation_a_client_takes_the_panel_immediately() {
        // Regression: on hardware the boot GIF failed to decode, so no loop
        // was running, and a client presenting sat in HandingOver forever
        // with the panel dark and its frame pending.
        let mut machine = Machine::new(Duration::from_secs(10), false);
        let action = machine.present(frame());
        assert!(
            matches!(action, Action::Show(_)),
            "expected the frame to be shown at once, got {action:?}"
        );
        assert_eq!(machine.phase(), Phase::Client);
    }

    #[test]
    fn splash_runs_until_a_client_arrives() {
        let mut machine = machine();
        assert_eq!(machine.phase(), Phase::Splash);
        assert_eq!(machine.tick(Duration::from_secs(1)), Action::None);
        assert_eq!(machine.phase(), Phase::Splash);
    }

    #[test]
    fn handover_waits_for_the_loop_to_finish() {
        let mut machine = machine();
        // The client's frame is accepted but deliberately not shown yet.
        assert_eq!(machine.present(frame()), Action::None);
        assert_eq!(machine.phase(), Phase::HandingOver);

        // Only at the seam does it appear.
        assert_eq!(
            machine.splash_loop_completed(),
            Action::Show(Box::new(frame()))
        );
        assert_eq!(machine.phase(), Phase::Client);
    }

    #[test]
    fn only_the_newest_pending_frame_survives_the_handover() {
        let mut machine = machine();
        machine.present(Grey4Frame::black());
        let newer = Grey4Frame::from_wire(vec![0xAB; crate::frame::GREY4_FRAME_BYTES]).unwrap();
        machine.present(newer.clone());
        assert_eq!(
            machine.splash_loop_completed(),
            Action::Show(Box::new(newer)),
            "a frame queued during handover is state, not a work item"
        );
    }

    #[test]
    fn splash_timeout_disables_the_panel() {
        let mut machine = Machine::new(Duration::from_secs(10), true);
        assert_eq!(machine.tick(Duration::from_secs(9)), Action::None);
        assert_eq!(machine.tick(Duration::from_secs(1)), Action::Disable);
        assert_eq!(machine.phase(), Phase::Off);
    }

    #[test]
    fn timeout_does_not_fire_once_a_client_owns_the_panel() {
        let mut machine = Machine::new(Duration::from_secs(10), true);
        machine.present(frame());
        machine.splash_loop_completed();
        // Rule 4: burn-in is the client's business now, and the server must
        // not blank a panel the client is deliberately driving.
        assert_eq!(machine.tick(Duration::from_hours(1)), Action::None);
        assert_eq!(machine.phase(), Phase::Client);
    }

    #[test]
    fn losing_the_client_disables_the_panel() {
        let mut machine = machine();
        machine.present(frame());
        machine.splash_loop_completed();
        assert_eq!(machine.client_gone(), Action::Disable);
        assert_eq!(machine.phase(), Phase::Off);
    }

    #[test]
    fn a_client_can_come_back_after_going_away() {
        let mut machine = machine();
        machine.present(frame());
        machine.splash_loop_completed();
        machine.client_gone();
        // libretouch-ctrl restarting must not leave the panel dark forever.
        assert_eq!(machine.present(frame()), Action::Show(Box::new(frame())));
        assert_eq!(machine.phase(), Phase::Client);
    }

}
