//! What is on the panel, and who decided it.
//!
//! The rules, in the order they were asked for:
//!
//! 1. At startup the server shows the progress bar. Nobody else owns the
//!    panel; there is no client yet.
//! 2. When a client presents its first frame, or turns the panel off, the
//!    bar is **not** cut off mid-way. It comes to its end first.
//! 3. If the boot phase times out and no client ever arrived, the panel is **disabled**, not merely blanked. An
//!    OLED showing a static picture indefinitely burns it in.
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
    /// Showing the progress bar; no client has presented yet.
    Splash,
    /// A client has presented, but the bar comes to its end first.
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
    /// What a client asked for while the bar was still there.
    /// Only the newest is kept: an older frame is stale by definition, and
    /// the client is describing a current state rather than queueing work.
    pending: Action,
    splash_timeout: Duration,
    elapsed: Duration,
}

impl Machine {
    #[must_use]
    pub fn new(splash_timeout: Duration) -> Self {
        Self {
            phase: Phase::Splash,
            pending: Action::None,
            splash_timeout,
            elapsed: Duration::ZERO,
        }
    }

    #[must_use]
    pub const fn phase(&self) -> Phase {
        self.phase
    }

    /// A client presented a frame.
    pub fn present(&mut self, frame: Grey4Frame) -> Action {
        match self.phase {
            // Rule 2: do not cut the bar off. Hold the frame until it is gone.
            Phase::Splash | Phase::HandingOver => self.hold(Action::Show(Box::new(frame))),
            // Rule 4: from here the client drives, including waking the panel
            // back up after it asked for it to be turned off.
            Phase::Client | Phase::Off => {
                self.phase = Phase::Client;
                Action::Show(Box::new(frame))
            }
        }
    }

    /// Keep what the client wants until the bar is gone.
    fn hold(&mut self, action: Action) -> Action {
        if self.phase == Phase::Splash {
            self.phase = Phase::HandingOver;
            tracing::info!("a client is there; ending the progress bar");
        }
        self.pending = action;
        Action::None
    }

    /// Whether a client has a frame to show, rather than nothing at all.
    #[must_use]
    pub const fn frame_waits(&self) -> bool {
        matches!(self.pending, Action::Show(_))
    }

    /// The progress bar is gone.
    pub fn splash_completed(&mut self) -> Action {
        if self.phase != Phase::HandingOver {
            return Action::None;
        }
        self.phase = Phase::Client;
        tracing::info!("progress bar gone; client now owns the panel");
        std::mem::replace(&mut self.pending, Action::None)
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
        if matches!(self.phase, Phase::Splash | Phase::HandingOver) {
            return self.hold(Action::Disable);
        }
        self.phase = Phase::Client;
        Action::Disable
    }

    /// The client released the panel, or vanished from the bus.
    pub fn client_gone(&mut self) -> Action {
        self.pending = Action::None;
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
        Machine::new(Duration::from_mins(1))
    }

    #[test]
    fn splash_runs_until_a_client_arrives() {
        let mut machine = machine();
        assert_eq!(machine.phase(), Phase::Splash);
        assert_eq!(machine.tick(Duration::from_secs(1)), Action::None);
        assert_eq!(machine.phase(), Phase::Splash);
    }

    #[test]
    fn handover_waits_for_the_full_bar() {
        let mut machine = machine();
        // The client's frame is accepted but deliberately not shown yet.
        assert_eq!(machine.present(frame()), Action::None);
        assert_eq!(machine.phase(), Phase::HandingOver);

        // Only then does it appear.
        assert_eq!(machine.splash_completed(), Action::Show(Box::new(frame())));
        assert_eq!(machine.phase(), Phase::Client);
    }

    #[test]
    fn turning_the_panel_off_waits_for_the_full_bar_too() {
        // A speaker that starts in standby asks for this first.
        let mut machine = machine();
        assert_eq!(machine.blank(), Action::None);
        assert_eq!(machine.phase(), Phase::HandingOver);
        assert_eq!(machine.splash_completed(), Action::Disable);
        assert_eq!(machine.phase(), Phase::Client);
        assert_eq!(machine.blank(), Action::Disable);
    }

    #[test]
    fn only_the_newest_pending_frame_survives_the_handover() {
        let mut machine = machine();
        machine.present(Grey4Frame::black());
        let newer = Grey4Frame::from_wire(vec![0xAB; crate::frame::GREY4_FRAME_BYTES]).unwrap();
        machine.present(newer.clone());
        assert_eq!(
            machine.splash_completed(),
            Action::Show(Box::new(newer)),
            "a frame queued during handover is state, not a work item"
        );
    }

    #[test]
    fn splash_timeout_disables_the_panel() {
        let mut machine = Machine::new(Duration::from_secs(10));
        assert_eq!(machine.tick(Duration::from_secs(9)), Action::None);
        assert_eq!(machine.tick(Duration::from_secs(1)), Action::Disable);
        assert_eq!(machine.phase(), Phase::Off);
    }

    #[test]
    fn timeout_does_not_fire_once_a_client_owns_the_panel() {
        let mut machine = Machine::new(Duration::from_secs(10));
        machine.present(frame());
        machine.splash_completed();
        // Rule 4: burn-in is the client's business now, and the server must
        // not blank a panel the client is deliberately driving.
        assert_eq!(machine.tick(Duration::from_hours(1)), Action::None);
        assert_eq!(machine.phase(), Phase::Client);
    }

    #[test]
    fn losing_the_client_disables_the_panel() {
        let mut machine = machine();
        machine.present(frame());
        machine.splash_completed();
        assert_eq!(machine.client_gone(), Action::Disable);
        assert_eq!(machine.phase(), Phase::Off);
    }

    #[test]
    fn a_client_can_come_back_after_going_away() {
        let mut machine = machine();
        machine.present(frame());
        machine.splash_completed();
        machine.client_gone();
        // libretouch-ctrl restarting must not leave the panel dark forever.
        assert_eq!(machine.present(frame()), Action::Show(Box::new(frame())));
        assert_eq!(machine.phase(), Phase::Client);
    }
}
