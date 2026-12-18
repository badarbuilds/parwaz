//! Live-mode pacing and GUI-facing state (pure logic, fake-tested).
//!
//! Frame pacing: capture about 2 fps while either side is talking or
//! commands are running (Lane A asks >=2 fps so post-action frames are
//! fresh; the brain paces the provider to its cap, <=1 fps), about
//! 0.2 fps idle; a frame is only sent when
//! it changed (core `capture_once_if_changed`), except a heartbeat at
//! least every [`HEARTBEAT`] so the brain always has a fresh frame to
//! act on after a stop/interrupt (its `fresh()` wait needs a new frame
//! even when the screen is static), and a forced frame when talking
//! starts or after an interrupt.
//!
//! The brain paces again before the provider (its `frame_gap` +
//! diff gate), so client frames are cheap local traffic; the point of
//! pacing here is capture cost and not flooding the ring.

use std::time::{Duration, Instant};

use crate::{LiveRole, LiveState};

/// Capture interval while user/agent is talking or commands run.
pub const TALKING_INTERVAL: Duration = Duration::from_millis(500);
/// Capture interval while Live is idle.
pub const IDLE_INTERVAL: Duration = Duration::from_secs(5);
/// Longest gap between frames actually sent, changed or not.
pub const HEARTBEAT: Duration = Duration::from_secs(4);
/// How long command activity keeps the talking rate after the last batch.
pub const COMMAND_BUSY_HOLD: Duration = Duration::from_secs(5);

#[derive(Debug, Default)]
pub struct FramePacer {
    last_capture: Option<Instant>,
    last_sent: Option<Instant>,
    force: bool,
    user_active: bool,
    agent_active: bool,
    busy_until: Option<Instant>,
}

impl FramePacer {
    pub fn new() -> Self {
        Self::default()
    }

    fn talking(&self, now: Instant) -> bool {
        self.user_active || self.agent_active || self.busy_until.is_some_and(|until| now < until)
    }

    /// `live.activity` from the brain. Talking starting forces the next
    /// frame so the model sees the screen as the turn begins.
    pub fn set_activity(&mut self, who: LiveRole, active: bool) {
        let slot = match who {
            LiveRole::User => &mut self.user_active,
            LiveRole::Agent => &mut self.agent_active,
        };
        if active && !*slot {
            self.force = true;
        }
        *slot = active;
    }

    /// A command batch arrived: keep the talking rate while it runs.
    pub fn note_commands(&mut self, now: Instant) {
        self.busy_until = Some(now + COMMAND_BUSY_HOLD);
    }

    /// Force the next capture to send even if unchanged (interrupt,
    /// Live just turned on).
    pub fn force_next(&mut self) {
        self.force = true;
    }

    /// Is a capture due at `now`?
    pub fn capture_due(&self, now: Instant) -> bool {
        if self.force {
            return true;
        }
        let Some(last) = self.last_capture else {
            return true;
        };
        let interval = if self.talking(now) {
            TALKING_INTERVAL
        } else {
            IDLE_INTERVAL
        };
        if now.duration_since(last) >= interval {
            return true;
        }
        // Heartbeat: pull the capture earlier so a frame goes out at
        // least every HEARTBEAT even when idle and static.
        self.last_sent
            .is_some_and(|sent| now.duration_since(sent) >= HEARTBEAT)
            && now.duration_since(last) >= Duration::from_secs(1)
    }

    /// Must this capture send even if the frame is unchanged?
    /// Consumes the force flag.
    pub fn take_force(&mut self, now: Instant) -> bool {
        let heartbeat = self
            .last_sent
            .is_none_or(|sent| now.duration_since(sent) >= HEARTBEAT);
        let force = self.force || heartbeat;
        self.force = false;
        force
    }

    pub fn note_capture(&mut self, now: Instant, sent: bool) {
        self.last_capture = Some(now);
        if sent {
            self.last_sent = Some(now);
        }
    }
}

/// GUI-facing Live state, deduplicated: the engine emits
/// `SessionEvent::LiveStatus` only when `set` reports a change.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveTracker {
    pub state: LiveState,
    pub provider: Option<String>,
    pub fps: Option<f64>,
    pub audio_rate: Option<u32>,
}

impl Default for LiveTracker {
    fn default() -> Self {
        LiveTracker {
            state: LiveState::Off,
            provider: None,
            fps: None,
            audio_rate: None,
        }
    }
}

impl LiveTracker {
    /// Move to `state` (keeping provider/fps/rate unless replaced).
    /// Returns true when anything visible changed.
    pub fn set(
        &mut self,
        state: LiveState,
        provider: Option<String>,
        fps: Option<f64>,
        audio_rate: Option<u32>,
    ) -> bool {
        let before = self.clone();
        self.state = state;
        if provider.is_some() {
            self.provider = provider;
        }
        if fps.is_some() {
            self.fps = fps;
        }
        if audio_rate.is_some() {
            self.audio_rate = audio_rate;
        }
        *self != before
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self.state, LiveState::Off | LiveState::Failed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t0() -> Instant {
        Instant::now()
    }

    #[test]
    fn idle_paces_slow_talking_paces_two_fps() {
        let start = t0();
        let mut pacer = FramePacer::new();
        assert!(pacer.capture_due(start), "first frame at once");
        assert!(pacer.take_force(start), "first frame always sends");
        pacer.note_capture(start, true);
        // Idle: not due at 1 s, due by the 4 s heartbeat.
        assert!(!pacer.capture_due(start + Duration::from_secs(1)));
        assert!(!pacer.capture_due(start + Duration::from_secs(3)));
        assert!(pacer.capture_due(start + Duration::from_secs(4)));
        assert!(
            pacer.take_force(start + Duration::from_secs(4)),
            "heartbeat sends"
        );
        pacer.note_capture(start + Duration::from_secs(4), true);
        // User starts talking: forced frame, then 1 fps.
        pacer.set_activity(LiveRole::User, true);
        let talk = start + Duration::from_millis(4500);
        assert!(pacer.capture_due(talk));
        assert!(pacer.take_force(talk));
        pacer.note_capture(talk, true);
        assert!(!pacer.capture_due(talk + Duration::from_millis(250)));
        assert!(pacer.capture_due(talk + Duration::from_millis(500)));
        assert!(
            !pacer.take_force(talk + Duration::from_millis(500)),
            "talking frames send only on change"
        );
        pacer.note_capture(talk + Duration::from_millis(500), false);
        // Still 2 fps capture while talking, heartbeat force at 4 s
        // after the last sent frame.
        assert!(pacer.capture_due(talk + Duration::from_secs(1)));
        assert!(pacer.take_force(talk + Duration::from_secs(4)));
    }

    #[test]
    fn commands_hold_the_talking_rate_then_idle_resumes() {
        let start = t0();
        let mut pacer = FramePacer::new();
        pacer.note_capture(start, true);
        pacer.note_commands(start);
        assert!(pacer.capture_due(start + Duration::from_secs(1)));
        pacer.note_capture(start + Duration::from_secs(1), true);
        assert!(
            pacer.capture_due(start + Duration::from_secs(2)),
            "busy hold"
        );
        pacer.note_capture(start + Duration::from_secs(5), true);
        // Hold expired at start+5: idle pacing again (heartbeat at +9).
        assert!(!pacer.capture_due(start + Duration::from_secs(6)));
        assert!(pacer.capture_due(start + Duration::from_secs(9)));
    }

    #[test]
    fn activity_edges_force_only_on_start() {
        let start = t0();
        let mut pacer = FramePacer::new();
        pacer.note_capture(start, true);
        pacer.set_activity(LiveRole::Agent, true);
        assert!(pacer.capture_due(start));
        assert!(pacer.take_force(start));
        pacer.note_capture(start, true);
        pacer.set_activity(LiveRole::Agent, true); // duplicate: no force
        assert!(!pacer.capture_due(start + Duration::from_millis(100)));
        pacer.set_activity(LiveRole::Agent, false);
        assert!(
            !pacer.capture_due(start + Duration::from_secs(1)),
            "idle again"
        );
    }

    #[test]
    fn tracker_dedupes_and_keeps_provider() {
        let mut tracker = LiveTracker::default();
        assert!(tracker.set(LiveState::Starting, None, None, None));
        assert!(!tracker.set(LiveState::Starting, None, None, None));
        assert!(tracker.set(
            LiveState::Listening,
            Some("fake:fixture".into()),
            Some(1.0),
            Some(24000)
        ));
        assert!(tracker.set(LiveState::AgentSpeaking, None, None, None));
        assert_eq!(tracker.provider.as_deref(), Some("fake:fixture"));
        assert_eq!(tracker.audio_rate, Some(24000));
        assert!(!tracker.is_terminal());
        assert!(tracker.set(LiveState::Off, None, None, None));
        assert!(tracker.is_terminal());
    }
}
