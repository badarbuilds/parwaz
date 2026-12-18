//! One client session with the brain: send frames and element tables, run the
//! brain's commands through the mode gate, answer confirmations and queries.
//!
//! Defaults are the safe ones: dry-run mode (plan, post nothing), full-screen
//! capture unless the user picks Private mode, confirmations denied by a
//! client without UI, Esc twice stops everything.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Value, json};

use crate::backend::{AxAction, Backends};
use crate::lines::{self, Line};
use crate::media::{self, MediaKind};
use crate::owner;
use crate::plan::{self, Mapping};
use crate::privacy::{self, CaptureScope, FrameGuard, TargetBinding};
use crate::protocol::*;
use crate::safety::{self, ConfirmPolicy, Decision, InputArbiter, UserEvent};
use crate::transport::{Incoming, Transport};

#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// `client` in session.create, e.g. "freefall-windows/0.2".
    pub client_name: String,
    pub mode: Mode,
    pub scope: CaptureScope,
    pub drive_consent: bool,
    pub confirm: ConfirmPolicy,
    /// `platform` in session.create (macos, windows, linux): the brain plans
    /// ctrl shortcuts on Windows and Linux. From the client name by default.
    pub platform: Option<String>,
    /// The token the launcher started the brain with. Set: `start` sends
    /// the owner proof and fails unless the brain proves the same token, so
    /// nothing is captured for a program that only holds the port.
    pub owner_token: Option<String>,
    /// Declare the `live` + `voice.out` capabilities in session.create.
    /// Only a client that can stream mic audio and play agent voice
    /// (the Parwaz session engine) sets this; default off.
    pub declare_live: bool,
}

impl ClientConfig {
    pub fn new(client_name: &str) -> Self {
        ClientConfig {
            client_name: client_name.to_string(),
            mode: Mode::DryRun,
            scope: CaptureScope::FullScreen { display: 1 },
            drive_consent: false,
            confirm: ConfirmPolicy::Deny,
            platform: platform_of(client_name).map(str::to_string),
            owner_token: None,
            declare_live: false,
        }
    }
}

/// `start` with an owner token, when the brain did not prove it holds it.
pub const NOT_OURS: &str = "brain not verified: the program at the brain's address did not prove it is the brain \
     this launch started, so nothing was sent. Another program may hold the port; close Freefall and start it again";

/// The brain's close reason when it serves only the app that started it
/// (in the brain's server/__init__.py).
const OWNER_ONLY_REASON: &str = "serves only the app that started it";

/// Said instead of a bare close when another Freefall's brain holds the port.
pub const ANOTHER_FREEFALL: &str = "another Freefall is running, and its brain serves only the Freefall that started it, \
     so this run sent nothing. Close that Freefall first (on Windows, the \"Freefall brain\" window on the taskbar), \
     then start Freefall again";

fn closed(reason: Option<String>) -> String {
    match reason {
        Some(r) => format!("brain closed the session: {r}"),
        None => "brain closed the session".into(),
    }
}

/// A session refused because another Freefall started the brain gets the
/// plain words; any other error stays as it is.
fn another_freefall(error: String) -> String {
    if error.contains(OWNER_ONLY_REASON) {
        ANOTHER_FREEFALL.into()
    } else {
        error
    }
}

/// Drains the user's input since the last call (the OS monitor).
pub type UserMonitor = Box<dyn FnMut() -> Vec<UserEvent>>;

/// Longest a parked confirmation may wait, whatever countdown the brain
/// asked for: a confirmation is a human decision, not a lease, and an
/// unbounded (or non-finite) countdown must never park one forever.
pub const MAX_CONFIRM_COUNTDOWN: Duration = Duration::from_secs(3600);

/// A `confirm.request` parked by [`ConfirmPolicy::Ask`] until the UI
/// answers, the countdown expires, or the session stops — the last two
/// deny. The session loop shows `request.summary` on its confirmation
/// card and answers with [`Client::reply_confirm`].
#[derive(Debug, Clone, PartialEq)]
pub struct PendingConfirm {
    pub request: ConfirmRequest,
    /// When the countdown runs out; at/after this instant the request
    /// is denied even if the UI then tries to approve it.
    pub deadline: Instant,
}

impl PendingConfirm {
    pub fn confirm_id(&self) -> &str {
        &self.request.confirm_id
    }

    /// Time left to answer; zero once expired.
    pub fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    pub fn expired(&self) -> bool {
        Instant::now() >= self.deadline
    }
}

/// Where a Live session stands, client side. `Starting` until the brain
/// answers `live.state`; microphone audio is sent only in `On` (audio
/// sent while Live is off would land in the brain's push-to-talk buffer).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LivePhase {
    #[default]
    Off,
    Starting,
    On,
    Stopping,
}

/// What one `capture_once_if_changed` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureOutcome {
    Sent,
    /// Pixels, region and window count identical to the last frame sent.
    Unchanged,
    /// Scope/guard refused (Private target gone, stopped, guard tripped).
    NoFrame,
}

/// Largest microphone chunk accepted in one `send_audio` (1 s of PCM16
/// 24 kHz mono). Hosts send 20-100 ms chunks; anything bigger is a bug.
pub const MAX_AUDIO_CHUNK_BYTES: usize = 24_000 * 2;
/// Agent-voice backlog kept for `take_voice_out`; older audio is dropped
/// past this (about 5 s) rather than played late.
pub const MAX_VOICE_OUT_BYTES: usize = 24_000 * 2 * 5;

const KEEP_FRAMES: usize = 16;
const KEEP_TABLES: usize = 8;

const POINTER_REFUSAL_HINT: &str =
    "Background pointer input refused. Check that the requested point is inside the target window and unobstructed.";
const KEYBOARD_REFUSAL_HINT: &str = "Background keyboard/text input refused. Check that the target window is still open and the intended field is selected.";

struct InputRefusal {
    cmd_id: String,
    hint: &'static str,
}

/// Only attribute refusals when the plan identifies exactly one input family.
fn refusal_hint(events: &[plan::PlannedEvent]) -> Option<&'static str> {
    let (mut pointer, mut keys) = (false, false);
    for e in events {
        match e {
            plan::PlannedEvent::MouseMove { .. }
            | plan::PlannedEvent::MouseDown { .. }
            | plan::PlannedEvent::MouseUp { .. }
            | plan::PlannedEvent::Scroll { .. } => pointer = true,
            plan::PlannedEvent::KeyDown { .. }
            | plan::PlannedEvent::KeyUp { .. }
            | plan::PlannedEvent::Unicode { .. } => keys = true,
            plan::PlannedEvent::Sleep { .. } => {}
        }
    }
    match (pointer, keys) {
        (true, false) => Some(POINTER_REFUSAL_HINT),
        (false, true) => Some(KEYBOARD_REFUSAL_HINT),
        _ => None,
    }
}

pub struct Client<T: Transport> {
    pub cfg: ClientConfig,
    t: T,
    b: Backends,
    started: Instant,
    ids: u64,
    pub session: Option<String>,
    seq: u32,
    frames: VecDeque<(u32, Mapping)>,
    guard: FrameGuard,
    tables: VecDeque<(String, Vec<AxElement>)>,
    last_table: Option<(Vec<AxElement>, [u32; 2])>,
    table_serial: u32,
    arbiter: InputArbiter,
    /// Commands not finished yet, the running one first.
    queue: VecDeque<WireCommand>,
    /// When the `wait` at the front of the queue is over.
    wake: Option<Instant>,
    /// Results not sent yet.
    finished: Vec<CommandResult>,
    /// Confirmations parked by `ConfirmPolicy::Ask`, oldest first.
    pending_confirms: Vec<PendingConfirm>,
    stopped: bool,
    /// The OS user-input monitor (low-level hooks on Windows), polled between
    /// brain messages and before every command, so takeover and Esc twice
    /// fire while a batch runs.
    monitor: Option<UserMonitor>,
    /// Local-only notes (never sent to the brain or a model).
    pub log: Vec<String>,
    pub said: Vec<String>,
    pub labels: Vec<String>,
    pub results: Vec<CommandResult>,
    /// Local Windows diagnostics, kept separate from the session log and wire results.
    refusals: Vec<InputRefusal>,
    live_phase: LivePhase,
    live_provider: Option<String>,
    live_fps: Option<f64>,
    live_audio_rate: Option<u32>,
    audio_seq: u32,
    /// Agent voice (media kind 3) waiting for `take_voice_out`.
    voice_out: VecDeque<Vec<u8>>,
    voice_out_bytes: usize,
    /// Chunks dropped because the voice backlog overflowed.
    pub voice_out_dropped: u64,
    /// Last frame actually sent, for change detection:
    /// (jpeg, region, size, window count).
    last_sent_frame: Option<(Vec<u8>, [f64; 4], [u32; 2], Option<u32>)>,
}

impl<T: Transport> Client<T> {
    pub fn new(cfg: ClientConfig, t: T, b: Backends) -> Self {
        let guard = FrameGuard::new(&cfg.scope);
        Client {
            cfg,
            t,
            b,
            started: Instant::now(),
            ids: 0,
            session: None,
            seq: 0,
            frames: VecDeque::new(),
            guard,
            tables: VecDeque::new(),
            last_table: None,
            table_serial: 0,
            arbiter: InputArbiter::new(),
            queue: VecDeque::new(),
            wake: None,
            finished: Vec::new(),
            pending_confirms: Vec::new(),
            stopped: false,
            monitor: None,
            log: Vec::new(),
            said: Vec::new(),
            labels: Vec::new(),
            results: Vec::new(),
            refusals: Vec::new(),
            live_phase: LivePhase::Off,
            live_provider: None,
            live_fps: None,
            live_audio_rate: None,
            audio_seq: 0,
            voice_out: VecDeque::new(),
            voice_out_bytes: 0,
            voice_out_dropped: 0,
            last_sent_frame: None,
        }
    }

    pub fn now(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    pub fn stopped(&self) -> bool {
        self.stopped
    }

    fn send(&mut self, kind: &str, data: &impl Serialize) -> Result<(), String> {
        self.ids += 1;
        let text = encode(kind, self.session.as_deref(), self.now(), self.ids, data);
        self.t.send_text(text)
    }

    fn binding(&self) -> Option<TargetBinding> {
        self.cfg.scope.binding()
    }

    /// Send `session.create` and wait for `session.created`.
    pub fn start(&mut self, timeout: Duration) -> Result<SessionCreated, String> {
        let mut modes = vec![Mode::DryRun];
        if self.cfg.mode != Mode::DryRun {
            modes.push(self.cfg.mode);
        }
        let target_app = match &self.cfg.scope {
            CaptureScope::Private { name, .. } => Some(name.clone()),
            CaptureScope::FullScreen { .. } => None,
        };
        let mut capabilities = vec![CAPABILITIES[0].to_string()];
        if target_app.is_some() {
            capabilities.push(CAPABILITIES[1].to_string()); // element tables need a bound target
        }
        if self.cfg.declare_live {
            capabilities.extend(LIVE_CAPABILITIES.iter().map(|c| c.to_string()));
        }
        // The brain uses the first display until the frame metadata arrives.
        let mut displays = self.b.capture.displays();
        if self.cfg.platform.as_deref() == Some("windows")
            && let CaptureScope::Private { display, .. } = self.cfg.scope
            && let Some(index) = displays.iter().position(|d| d.id == display)
        {
            displays[..=index].rotate_right(1);
        }
        let mut create = SessionCreate {
            client: self.cfg.client_name.clone(),
            displays,
            modes,
            mode: self.cfg.mode,
            input_backend: if self.cfg.mode.posts_nothing() {
                "dry-run".into()
            } else {
                self.b.input.name().into()
            },
            target_app,
            capabilities,
            drive_consent: (self.cfg.mode == Mode::Drive).then_some(self.cfg.drive_consent),
            platform: self.cfg.platform.clone(),
            owner_nonce: None,
            owner_proof: None,
        };
        let mut expected = None;
        if let Some(token) = &self.cfg.owner_token {
            let nonce = owner::random_hex()?;
            create.owner_proof = Some(owner::proof(token, owner::Role::App, &nonce));
            expected = Some(owner::proof(token, owner::Role::Brain, &nonce));
            create.owner_nonce = Some(nonce);
        }
        self.send(ev::SESSION_CREATE, &create)?;
        let deadline = Instant::now() + timeout;
        let Some(expected) = expected else {
            while Instant::now() < deadline {
                let event = self.pump(deadline - Instant::now()).map_err(another_freefall)?;
                if let Some(BrainEvent::SessionCreated(c)) = event {
                    return Ok(c);
                }
            }
            return Err("no session.created from the brain".into());
        };
        // Until the brain proves the token, nothing it sends is acted on:
        // only session.created is read and every other event is dropped (no
        // command runs, no element table or confirmation reply goes out), as
        // in the Mac app. A brain started with a token closes a session that
        // does not prove it; one that does not answer is no more ours.
        while Instant::now() < deadline {
            let text = match self.t.recv(deadline - Instant::now()) {
                Ok(None) | Ok(Some(Incoming::Binary(_))) => continue,
                Ok(Some(Incoming::Text(t))) => t,
                Ok(Some(Incoming::Closed)) => {
                    let why = closed(self.t.close_reason());
                    return Err(another_freefall(format!("{NOT_OURS} ({why})")));
                }
                Err(e) => return Err(format!("{NOT_OURS} ({e})")),
            };
            let Ok(BrainEvent::SessionCreated(c)) = BrainEvent::parse(&text) else {
                continue;
            };
            if !c.owner_proof.as_deref().is_some_and(|p| owner::matches(p, &expected)) {
                return Err(NOT_OURS.into());
            }
            self.handle(&BrainEvent::SessionCreated(c.clone()))?;
            return Ok(c);
        }
        Err(format!("{NOT_OURS} (no session.created from the brain)"))
    }

    pub fn send_text(&mut self, text: &str) -> Result<(), String> {
        self.send(ev::INPUT_TEXT_APPEND, &json!({ "text": text }))
    }

    /// Capture and send one frame if the scope allows it, then the target's
    /// element table (Private mode). Returns whether a frame was sent.
    pub fn capture_once(&mut self) -> Result<bool, String> {
        Ok(self.capture_frame(true)? == CaptureOutcome::Sent)
    }

    /// Like `capture_once`, but an identical frame (same JPEG, region,
    /// size and Private window count as the last one sent) is not resent
    /// unless `force`. The grab and the Private frame guard still run, so
    /// a target that exited trips the guard on schedule. Live mode paces
    /// captures with this; the brain change-gates again before the model.
    pub fn capture_once_if_changed(&mut self, force: bool) -> Result<CaptureOutcome, String> {
        self.capture_frame(force)
    }

    fn capture_frame(&mut self, force: bool) -> Result<CaptureOutcome, String> {
        if self.stopped || self.guard.tripped().is_some() {
            return Ok(CaptureOutcome::NoFrame);
        }
        // Live layout first (#748): bounds, windows and input must agree
        // with the OS right now, not with startup coordinates.
        self.b.capture.refresh();
        let display = self.cfg.scope.display();
        let bounds = self.b.capture.display_bounds(display).ok_or("unknown display")?;
        let windows = self.b.capture.windows();
        let plan = match privacy::plan_capture(&self.cfg.scope, bounds, &windows) {
            Ok(p) => p,
            Err(why) => {
                self.log.push(format!("no frame: {why:?}"));
                return Ok(CaptureOutcome::NoFrame);
            }
        };
        // Commands run in this same loop, so every input acknowledged so far
        // was posted before this instant and none during the grab.
        let captured = self.now();
        let frame = self.b.capture.grab(display, &plan)?;
        if !self.guard.allow(frame.owner, self.b.probe.as_ref()) {
            self.log
                .push(format!("capture stopped: {}", self.guard.tripped().unwrap_or("guard")));
            return Ok(CaptureOutcome::NoFrame);
        }
        let size = [frame.width, frame.height];
        if !force
            && self
                .last_sent_frame
                .as_ref()
                .is_some_and(|(jpeg, region, last_size, windows)| {
                    *jpeg == frame.jpeg && *region == plan.region && *last_size == size && *windows == plan.windows
                })
        {
            return Ok(CaptureOutcome::Unchanged);
        }
        self.seq += 1;
        let seq = self.seq;
        self.t
            .send_binary(media::encode(MediaKind::ScreenFrame, self.now(), seq, &frame.jpeg))?;
        let private = plan.keep.is_some();
        let meta = FrameMeta {
            seq,
            width: frame.width,
            height: frame.height,
            display,
            scale: frame.width as f64 / plan.region[2],
            changed_rect: None,
            region: private.then_some(plan.region),
            windows: plan.windows,
            captured: Some(captured),
        };
        self.send(ev::FRAME_META, &meta)?;
        self.frames.push_back((
            seq,
            Mapping {
                region: plan.region,
                frame: size,
            },
        ));
        while self.frames.len() > KEEP_FRAMES {
            self.frames.pop_front();
        }
        self.last_sent_frame = Some((frame.jpeg.clone(), plan.region, size, plan.windows));
        if let Some(target) = self.binding() {
            self.send_table(target, seq, plan.region, size)?;
        }
        Ok(CaptureOutcome::Sent)
    }

    fn send_table(&mut self, target: TargetBinding, seq: u32, region: [f64; 4], size: [u32; 2]) -> Result<(), String> {
        let tree = self.b.ax.tree(target, region, size)?;
        let (elements, truncated) = privacy::element_table(&tree, target, size);
        if self.last_table.as_ref() == Some(&(elements.clone(), size))
            && let Some((table, _)) = self.tables.back()
        {
            let table = table.clone();
            return self.send(
                ev::AX_ELEMENTS,
                &AxElements {
                    table,
                    frame_seq: seq,
                    frame: size,
                    elements: None,
                    truncated: None,
                    unchanged: Some(true),
                },
            );
        }
        self.table_serial += 1;
        let table = format!("t{}", self.table_serial);
        self.tables.push_back((table.clone(), elements.clone()));
        while self.tables.len() > KEEP_TABLES {
            self.tables.pop_front();
        }
        self.last_table = Some((elements.clone(), size));
        self.send(
            ev::AX_ELEMENTS,
            &AxElements {
                table,
                frame_seq: seq,
                frame: size,
                elements: Some(elements),
                truncated: truncated.then_some(true),
                unchanged: None,
            },
        )
    }

    /// Receive and handle at most one message, and carry on after a `wait`
    /// that is over. Returns early when a `wait` ends before `timeout`.
    ///
    /// Parked confirmations are part of the clock: an expired one is
    /// denied before waiting, and the wait is capped at the nearest
    /// confirmation deadline so expiry denies on time even when the
    /// brain sends nothing.
    pub fn pump(&mut self, timeout: Duration) -> Result<Option<BrainEvent>, String> {
        self.expire_pending_confirms()?;
        let left = |t: Instant| t.saturating_duration_since(Instant::now());
        let mut timeout = self.wake.map_or(timeout, |t| timeout.min(left(t)));
        if let Some(deadline) = self.pending_confirms.iter().map(|p| p.deadline).min() {
            timeout = timeout.min(left(deadline));
        }
        let text = match self.t.recv(timeout)? {
            // Only when nothing has arrived: a stop already sent comes first.
            None => {
                self.expire_pending_confirms()?;
                return self.run_queue().map(|_| None);
            }
            Some(Incoming::Binary(bytes)) => {
                self.on_media(&bytes);
                return Ok(None);
            }
            Some(Incoming::Closed) => return Err(closed(self.t.close_reason())),
            Some(Incoming::Text(t)) => t,
        };
        let event = BrainEvent::parse(&text)?;
        self.handle(&event)?;
        Ok(Some(event))
    }

    fn handle(&mut self, event: &BrainEvent) -> Result<(), String> {
        match event {
            BrainEvent::SessionCreated(c) => self.session = Some(c.session.clone()),
            BrainEvent::Label(l) => {
                if matches!(l.label.as_str(), "Paused" | "Listening") {
                    // The task ended. As on macOS, what is left never runs and
                    // nothing stays held; the brain forgets its holds here too.
                    self.queue.clear();
                    self.wake = None;
                    self.release_input();
                }
                self.labels.push(l.label.clone());
            }
            BrainEvent::Say(s) => self.said.push(s.text.clone()),
            BrainEvent::Error(e) => self.log.push(format!("brain error {}: {}", e.code, e.message)),
            BrainEvent::Commands(c) => {
                self.queue.extend(c.cmds.iter().cloned());
                self.run_queue()?;
            }
            BrainEvent::ConfirmRequest(r) => self.on_confirm_request(r)?,
            BrainEvent::AxQuery(q) => {
                // Only the bound target's elements; without one, nothing (no other app is read).
                let (elements, frame) = match (self.binding(), self.frames.back().map(|(_, m)| *m)) {
                    (Some(target), Some(m)) => {
                        let tree = self.b.ax.tree(target, m.region, m.frame)?;
                        (privacy::element_table(&tree, target, m.frame).0, Some(m.frame))
                    }
                    _ => (Vec::new(), None),
                };
                let app = match &self.cfg.scope {
                    CaptureScope::Private { name, .. } => Some(name.clone()),
                    CaptureScope::FullScreen { .. } => None,
                };
                self.send(
                    ev::AX_RESULT,
                    &AxResult {
                        query_id: q.query_id.clone(),
                        app,
                        elements,
                        frame,
                    },
                )?;
            }
            BrainEvent::LiveState(state) => {
                if state.on {
                    self.live_phase = LivePhase::On;
                    self.live_provider = state.provider.clone();
                    self.live_fps = state.fps;
                    self.live_audio_rate = state.audio_rate;
                } else {
                    self.live_phase = LivePhase::Off;
                    self.live_fps = None;
                    // Voice queued for a Live session that just ended is stale.
                    self.voice_out.clear();
                    self.voice_out_bytes = 0;
                    if let Some(error) = &state.error {
                        self.log.push(format!("live off: {error}"));
                    }
                }
            }
            BrainEvent::TaskUpdated(_)
            | BrainEvent::LiveTranscript(_)
            | BrainEvent::LiveActivity(_)
            | BrainEvent::Other(_) => {}
        }
        Ok(())
    }

    fn on_confirm_request(&mut self, r: &ConfirmRequest) -> Result<(), String> {
        // Fail closed in every doubt: a stopped session, a duplicate id
        // (the parked original keeps its own deadline and answer), and a
        // non-positive or non-finite countdown all deny at once instead
        // of parking a request nobody can safely answer.
        let countdown = Duration::try_from_secs_f64(r.countdown_s)
            .ok()
            .filter(|d| !d.is_zero())
            .map(|d| d.min(MAX_CONFIRM_COUNTDOWN));
        match (self.cfg.confirm, self.stopped, countdown) {
            (ConfirmPolicy::Ask, false, Some(countdown))
                if !self.pending_confirms.iter().any(|p| p.confirm_id() == r.confirm_id) =>
            {
                self.log.push(format!("confirm pending: {}", r.summary));
                self.pending_confirms.push(PendingConfirm {
                    request: r.clone(),
                    deadline: Instant::now() + countdown,
                });
                Ok(())
            }
            (ConfirmPolicy::Approve, false, _) => self.send_confirm_reply(&r.confirm_id, true, &r.summary),
            _ => self.send_confirm_reply(&r.confirm_id, false, &r.summary),
        }
    }

    fn send_confirm_reply(&mut self, confirm_id: &str, approved: bool, summary: &str) -> Result<(), String> {
        self.log.push(format!("confirm {approved:?}: {summary}"));
        self.send(
            ev::CONFIRM_REPLY,
            &ConfirmReply {
                confirm_id: confirm_id.to_string(),
                approved,
            },
        )
    }

    /// The oldest parked confirmation, for the UI's confirmation card.
    /// `pump` also returns the `ConfirmRequest` event itself when it
    /// arrives; this is how the loop re-reads what is still unanswered
    /// (e.g. after a redraw) and how long is left.
    pub fn pending_confirm(&self) -> Option<&PendingConfirm> {
        self.pending_confirms.first()
    }

    /// Every parked confirmation, oldest first. Normally at most one;
    /// the brain is not trusted to keep it that way.
    pub fn pending_confirms(&self) -> &[PendingConfirm] {
        &self.pending_confirms
    }

    /// Answer a parked confirmation from the UI. Returns the answer
    /// actually sent: an approval that arrives at/after the deadline,
    /// or after a stop, is sent as a denial (`Ok(false)`), never as an
    /// approval. An unknown or already-answered id is an error and
    /// sends nothing.
    pub fn reply_confirm(&mut self, confirm_id: &str, approved: bool) -> Result<bool, String> {
        let Some(index) = self.pending_confirms.iter().position(|p| p.confirm_id() == confirm_id) else {
            return Err(format!("no pending confirmation {confirm_id}"));
        };
        let pending = self.pending_confirms.remove(index);
        let approved = approved && !self.stopped && !pending.expired();
        self.send_confirm_reply(confirm_id, approved, &pending.request.summary)?;
        Ok(approved)
    }

    /// Deny every parked confirmation whose countdown has run out.
    /// Returns how many were denied. `pump` and `poll_user` already
    /// call this, so a session loop only needs it directly if it waits
    /// somewhere else; calling it extra times is harmless.
    pub fn expire_pending_confirms(&mut self) -> Result<usize, String> {
        let (expired, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.pending_confirms)
            .into_iter()
            .partition(|p| p.expired());
        self.pending_confirms = kept;
        let mut first_error = None;
        for pending in &expired {
            if let Err(e) = self.send_confirm_reply(pending.confirm_id(), false, &pending.request.summary) {
                first_error.get_or_insert(e);
            }
        }
        match first_error {
            Some(e) => Err(e),
            None => Ok(expired.len()),
        }
    }

    /// Deny every parked confirmation (stop paths). All are attempted
    /// even if one send fails; the first error is returned.
    fn deny_pending_confirms(&mut self) -> Result<(), String> {
        let pending = std::mem::take(&mut self.pending_confirms);
        let mut first_error = None;
        for p in &pending {
            if let Err(e) = self.send_confirm_reply(p.confirm_id(), false, &p.request.summary) {
                first_error.get_or_insert(e);
            }
        }
        match first_error {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// Run queued commands up to a `wait` that is not over, and send their
    /// results. It never sleeps: frames, queries and stop go on meanwhile.
    fn run_queue(&mut self) -> Result<(), String> {
        while let Some(c) = self.queue.front().cloned() {
            // The user moves first: a takeover or Esc twice since the last
            // command NACKs the rest, which then never run.
            if self.poll_user()? != Decision::Ignore {
                break;
            }
            if let Ok(Line::Wait { ms }) = lines::parse(&c.line)
                && !self.stopped
            {
                let now = Instant::now();
                if now < *self.wake.get_or_insert(now + Duration::from_millis(ms)) {
                    break;
                }
                self.wake = None;
            }
            let result = self.execute(&c);
            self.finished.push(result);
            self.queue.pop_front();
        }
        self.send_results()
    }

    fn send_results(&mut self) -> Result<(), String> {
        if self.finished.is_empty() {
            return Ok(());
        }
        let results = std::mem::take(&mut self.finished);
        self.results.extend(results.iter().cloned());
        self.send(ev::COMMAND_RESULTS, &CommandResults { results })
    }

    fn execute(&mut self, c: &WireCommand) -> CommandResult {
        let outcome = self.run(c);
        let at = self.now();
        match outcome {
            Ok(observed) => CommandResult {
                cmd_id: c.cmd_id.clone(),
                ok: true,
                at,
                error: None,
                observed: Some(observed),
            },
            Err(error) => CommandResult {
                cmd_id: c.cmd_id.clone(),
                ok: false,
                at,
                error: Some(error),
                observed: None,
            },
        }
    }

    fn run(&mut self, c: &WireCommand) -> Result<Value, String> {
        if self.stopped {
            return Err("bad_command: stopped by the user".into());
        }
        let line = lines::parse(&c.line).map_err(|e| format!("bad_command: {e}"))?;
        if !line.posts_input() {
            return Ok(json!({ "via": "noop" }));
        }
        let target = self.binding();
        safety::check_mode(self.cfg.mode, c.mode, self.cfg.drive_consent, target.is_some())?;
        if line.is_element() {
            return self.run_element(c, &line);
        }
        if matches!(&line, Line::Release { key } if key == "all") {
            if self.cfg.mode == Mode::DryRun {
                return Ok(json!({ "via": "dry-run", "planned": ["release all"] }));
            }
            // The brain's own `release all` ends a drag where the pointer is.
            let released = self.release(false);
            return Ok(json!({ "via": "hid-events", "released": released }));
        }
        if let Line::Open { target } = &line {
            return self.open(target);
        }
        let seq = c.frame_seq.or(c.seq).ok_or("no_frame_mapping")?;
        let mapping = self
            .frames
            .iter()
            .find(|(s, _)| *s == seq)
            .map(|(_, m)| *m)
            .ok_or("no_frame_mapping")?;
        let events = plan::plan(&line, &mapping)?;
        if self.cfg.mode == Mode::DryRun {
            let planned: Vec<String> = events.iter().map(ToString::to_string).collect();
            return Ok(json!({ "via": "dry-run", "planned": planned }));
        }
        match self.b.input.post(&events, self.cfg.mode, target) {
            Ok(via) => Ok(json!({ "via": via })),
            Err(e) => {
                // Part of the events may have gone out: let go of anything
                // the agent still holds before reporting the failure.
                let released = self.release_input();
                if !released.is_empty() {
                    self.log.push(format!("released after a failed post: {released:?}"));
                }
                if self.cfg.platform.as_deref() == Some("windows")
                    && self.cfg.mode == Mode::Background
                    && e == "off_target_window"
                    && let Some(hint) = refusal_hint(&events)
                {
                    self.refusals.push(InputRefusal {
                        cmd_id: c.cmd_id.clone(),
                        hint,
                    });
                }
                Err(e)
            }
        }
    }

    // ---- Live mode ------------------------------------------------

    pub fn live_phase(&self) -> LivePhase {
        self.live_phase
    }

    /// Provider spec the brain reported in `live.state`, once on.
    pub fn live_provider(&self) -> Option<&str> {
        self.live_provider.as_deref()
    }

    /// Frame cap the brain reported in `live.state`, once on.
    pub fn live_fps(&self) -> Option<f64> {
        self.live_fps
    }

    /// PCM16 rate for audio both ways (24000 unless the brain said else).
    pub fn live_audio_rate(&self) -> u32 {
        self.live_audio_rate.unwrap_or(24_000)
    }

    /// Send `live.start`. The brain answers `live.state` (on, or off with
    /// the refusal reason); until then the phase is `Starting` and
    /// `send_audio` refuses. `provider: None` = the brain's configured
    /// live provider; `speak` opts into spoken replies.
    pub fn live_start(&mut self, provider: Option<&str>, speak: bool) -> Result<(), String> {
        if self.stopped {
            return Err("stopped by the user".into());
        }
        if self.live_phase != LivePhase::Off {
            return Err(format!("live is already {:?}", self.live_phase));
        }
        self.send(
            ev::LIVE_START,
            &LiveStart {
                provider: provider.map(str::to_string),
                speak: Some(speak),
            },
        )?;
        self.live_phase = LivePhase::Starting;
        Ok(())
    }

    /// Send `live.stop`; idempotent when already off. The brain confirms
    /// with `live.state on=false`; the phase is `Stopping` until then.
    /// A transport failure settles the phase to `Off` and reports it.
    pub fn live_stop(&mut self) -> Result<(), String> {
        if self.live_phase == LivePhase::Off {
            return Ok(());
        }
        let result = self.send(ev::LIVE_STOP, &Empty {});
        self.live_phase = if result.is_ok() {
            LivePhase::Stopping
        } else {
            LivePhase::Off
        };
        result
    }

    /// One microphone chunk: PCM16 mono at `live_audio_rate`, media
    /// kind 2. Refused unless Live is `On` — audio sent while Live is
    /// off would be buffered by the brain as push-to-talk.
    pub fn send_audio(&mut self, pcm: &[u8]) -> Result<(), String> {
        if self.live_phase != LivePhase::On {
            return Err(format!("live is not on ({:?})", self.live_phase));
        }
        if pcm.is_empty() || pcm.len() % 2 != 0 {
            return Err("audio chunk must be non-empty PCM16".into());
        }
        if pcm.len() > MAX_AUDIO_CHUNK_BYTES {
            return Err("audio chunk too large".into());
        }
        self.audio_seq += 1;
        let seq = self.audio_seq;
        self.t
            .send_binary(media::encode(MediaKind::AudioIn, self.now(), seq, pcm))
    }

    /// Drain agent-voice chunks (PCM16 mono at `live_audio_rate`)
    /// received since the last call, oldest first.
    pub fn take_voice_out(&mut self) -> Vec<Vec<u8>> {
        self.voice_out_bytes = 0;
        self.voice_out.drain(..).collect()
    }

    fn on_media(&mut self, bytes: &[u8]) {
        let Ok((kind, _ts, _seq, payload)) = media::decode(bytes) else {
            self.log.push("dropped a malformed media frame".into());
            return;
        };
        if kind != MediaKind::VoiceOut || payload.is_empty() || payload.len() % 2 != 0 {
            return; // only agent voice comes brain -> client
        }
        self.voice_out_bytes += payload.len();
        self.voice_out.push_back(payload.to_vec());
        while self.voice_out_bytes > MAX_VOICE_OUT_BYTES {
            let Some(old) = self.voice_out.pop_front() else {
                break;
            };
            self.voice_out_bytes -= old.len();
            self.voice_out_dropped += 1;
        }
    }

    /// Interrupt what Live/the task is doing without ending Live: deny
    /// parked confirmations, release held input, NACK the queue. The
    /// brain cancels the running Live tool batch on the NACK; Live
    /// itself stays on (only Esc-twice / `live_stop` end it).
    pub fn interrupt_by_user(&mut self) -> Result<(), String> {
        self.interrupt(NackScope::UserInput, false)
    }

    /// Let go of every key and button the agent holds (drive mode), as a stop
    /// does: a held mouse button goes back to where it went down first.
    /// Returns the names released; a failure is logged, never fatal.
    pub fn release_input(&mut self) -> Vec<String> {
        self.release(true)
    }

    fn release(&mut self, back: bool) -> Vec<String> {
        if self.cfg.mode.posts_nothing() {
            return Vec::new();
        }
        let res = if back {
            self.b.input.let_go()
        } else {
            self.b.input.release_all()
        };
        match res {
            Ok(names) => names,
            Err(e) => {
                self.log.push(format!("release failed: {e}"));
                Vec::new()
            }
        }
    }

    /// The OS user-input monitor, polled between brain messages and before
    /// every command.
    pub fn set_user_monitor(&mut self, monitor: UserMonitor) {
        self.monitor = Some(monitor);
    }

    /// Feed everything the user did since the last poll to the session.
    /// Returns the strongest decision (KillAll over Interrupt over Ignore).
    pub fn poll_user(&mut self) -> Result<Decision, String> {
        // A loop that only polls (no pump) still denies on expiry.
        self.expire_pending_confirms()?;
        let events = match self.monitor.as_mut() {
            Some(m) => m(),
            None => return Ok(Decision::Ignore),
        };
        let mut strongest = Decision::Ignore;
        for e in events {
            match self.on_user_event(e)? {
                Decision::KillAll => strongest = Decision::KillAll,
                Decision::Interrupt if strongest == Decision::Ignore => strongest = Decision::Interrupt,
                _ => {}
            }
        }
        Ok(strongest)
    }

    /// `open "name"`: no input events. A session with a target app opens only
    /// that app (`Notepad` is `notepad.exe`). Dry-run plans it; the clients
    /// have no launcher yet, so acting says so instead of acknowledging it.
    fn open(&self, name: &str) -> Result<Value, String> {
        let app = |s: &str| s.trim().to_lowercase().trim_end_matches(".exe").to_string();
        if let CaptureScope::Private { name: target, .. } = &self.cfg.scope
            && app(name) != app(target)
        {
            return Err("off_target_app".into());
        }
        if self.cfg.mode == Mode::DryRun {
            return Ok(json!({ "via": "dry-run", "planned": ["open"] }));
        }
        Err("bad_command: this client cannot open apps or folders yet".into())
    }

    fn run_element(&mut self, c: &WireCommand, line: &Line) -> Result<Value, String> {
        let target = self.binding().ok_or("no_target_app")?;
        let r = c.element.as_ref().ok_or("bad_command: element line without a table")?;
        let n = match line {
            Line::PressElement { n } | Line::TypeElement { n, .. } | Line::FocusElement { n } => *n,
            _ => unreachable!(),
        };
        if n != r.n {
            return Err("bad_command: element id differs from the table reference".into());
        }
        let (_, table) = self.tables.iter().find(|(t, _)| *t == r.table).ok_or("stale_target")?;
        let el = table.iter().find(|e| e.n == Some(n)).cloned().ok_or("stale_target")?;
        // Re-read: the element must still be there with the same role, name and frame.
        let m = self.frames.back().map(|(_, m)| *m).ok_or("no_frame_mapping")?;
        let tree = self.b.ax.tree(target, m.region, m.frame)?;
        let (now, _) = privacy::element_table(&tree, target, m.frame);
        let same = |e: &AxElement| {
            e.role == el.role
                && (
                    e.title.as_ref(),
                    e.label.as_ref(),
                    e.placeholder.as_ref(),
                    e.id.as_ref(),
                ) == (
                    el.title.as_ref(),
                    el.label.as_ref(),
                    el.placeholder.as_ref(),
                    el.id.as_ref(),
                )
                && (e.x - el.x).abs() <= 1
                && (e.y - el.y).abs() <= 1
                && (e.w - el.w).abs() <= 1
                && (e.h - el.h).abs() <= 1
        };
        let current = now.into_iter().find(same).ok_or("stale_target")?;
        let action = match line {
            Line::PressElement { .. } => AxAction::Press,
            Line::FocusElement { .. } => AxAction::Focus,
            Line::TypeElement { text, .. } => AxAction::Insert(text.clone()),
            _ => unreachable!(),
        };
        if current.enabled == Some(false) && action != AxAction::Focus {
            return Err("element_disabled".into());
        }
        // Background mode must not steal foreground focus (#747): a Focus
        // action (or Press on a text field, which focuses) is refused
        // recoverably so the planner can use coordinates or ask for Drive.
        // Dry-run above already planned it without posting anything.
        if self.cfg.mode == Mode::Background
            && (matches!(action, AxAction::Focus)
                || (matches!(action, AxAction::Press)
                    && matches!(current.role.as_str(), "field" | "combobox" | "document")))
        {
            return Err(
                "background_focus: focusing would steal the foreground in Background mode; use coordinates or Drive mode"
                    .into(),
            );
        }
        let read_back = json!({ "role": current.role, "title": current.title, "label": current.label });
        if self.cfg.mode == Mode::DryRun {
            let verb = match action {
                AxAction::Press => "press",
                AxAction::Focus => "focus",
                AxAction::Insert(_) => "insert",
            };
            return Ok(json!({ "via": "dry-run", "planned": [format!("ax {verb} #{n}")], "element": read_back }));
        }
        let via = self.b.ax.act(target, &current, &action)?;
        Ok(json!({ "via": via, "element": read_back }))
    }

    /// Feed one user input event from the OS monitor. Esc twice stops the
    /// session for good; other user input NACKs what is in flight.
    ///
    /// Takeover follows the macOS client: it applies while commands are in
    /// flight or the agent holds a key or button, and not in background or
    /// guide mode (the user keeps working elsewhere there). Esc twice applies
    /// in every mode. Both let go of whatever the agent holds.
    pub fn on_user_event(&mut self, e: UserEvent) -> Result<Decision, String> {
        let interrupts = !matches!(self.cfg.mode, Mode::Background | Mode::Guide);
        let busy = interrupts && (!self.queue.is_empty() || !self.b.input.held().is_empty());
        let d = self.arbiter.observe(e, busy);
        match d {
            Decision::Ignore => Ok(d),
            Decision::Interrupt => {
                self.interrupt(NackScope::UserInput, false)?;
                Ok(d)
            }
            Decision::KillAll => {
                self.interrupt(NackScope::Escape, true)?;
                Ok(d)
            }
        }
    }

    /// The GUI Stop button / tray Quit: the same KillAll semantics as
    /// Esc twice, without needing the OS monitor to see the keypress
    /// (it cannot while an elevated window has focus). Parked
    /// confirmations are denied, held input is released, queued
    /// commands are NACKed and never run, and the session is stopped
    /// for good — the next task starts a new session. Idempotent:
    /// stopping an already-stopped session only re-denies anything
    /// still parked (normally nothing) and succeeds.
    pub fn stop_by_user(&mut self) -> Result<(), String> {
        self.arbiter.kill.trigger("Stopped by the user");
        // End Live explicitly too (the escape NACK also ends it brain-side;
        // belt and braces, and the phase settles even if the NACK is lost).
        let mut first_error = None;
        if self.live_phase != LivePhase::Off {
            if let Err(e) = self.send(ev::LIVE_STOP, &Empty {}) {
                first_error = Some(e);
            }
            self.live_phase = LivePhase::Off;
        }
        match self.interrupt(NackScope::Escape, true) {
            Err(e) => Err(first_error.unwrap_or(e)),
            Ok(()) => match first_error {
                Some(e) => Err(e),
                None => Ok(()),
            },
        }
    }

    /// Shared takeover/stop path. State is settled (stopped flag,
    /// parked confirmations cleared, queue drained, input released)
    /// before anything is sent, so a dead transport cannot leave the
    /// session half-stopped; send failures are reported after every
    /// send has been attempted.
    fn interrupt(&mut self, scope: NackScope, kill: bool) -> Result<(), String> {
        if kill {
            self.stopped = true;
            // Esc-twice / Stop end Live too: no more mic audio may go out,
            // whatever the brain does with the escape NACK.
            self.live_phase = LivePhase::Off;
            self.voice_out.clear();
            self.voice_out_bytes = 0;
        }
        let mut first_error = self.deny_pending_confirms().err();
        let released = self.release_input();
        self.wake = None;
        let cmd_ids: Vec<String> = self.queue.drain(..).map(|c| c.cmd_id).collect();
        let at = self.now();
        self.finished.extend(cmd_ids.iter().map(|id| CommandResult {
            cmd_id: id.clone(),
            ok: false,
            at,
            error: Some("bad_command: interrupted by the user".into()),
            observed: None,
        }));
        let nack = InputNack {
            scope,
            cmd_ids,
            released,
        };
        if let Err(e) = self.send(ev::INPUT_NACK, &nack) {
            first_error.get_or_insert(e);
        }
        if let Err(e) = self.send_results() {
            first_error.get_or_insert(e);
        }
        match first_error {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// `client.state` with the pointer and held keys. `frontmost` is the
    /// frontmost app instance; only the target's name is ever sent.
    pub fn send_state(
        &mut self,
        held: Vec<String>,
        pointer: Point,
        frontmost: Option<TargetBinding>,
    ) -> Result<(), String> {
        let state = ClientState {
            held,
            frontmost_app: privacy::frontmost_for_wire(frontmost, &self.cfg.scope),
            pointer,
            drive_consent: (self.cfg.mode == Mode::Drive).then_some(self.cfg.drive_consent),
        };
        self.send(ev::CLIENT_STATE, &state)
    }

    /// The CLI prints these once at exit, after releasing input.
    pub fn refusal_hints(&self) -> impl Iterator<Item = String> + '_ {
        self.refusals.iter().map(|r| format!("{}: {}", r.cmd_id, r.hint))
    }
}

/// Exit, an error or a panic: never leave a key or button down.
impl<T: Transport> Drop for Client<T> {
    fn drop(&mut self) {
        let _ = self.release_input();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_hint_needs_one_unambiguous_input_family() {
        use crate::lines::parse;
        use crate::plan::plan;
        let m = Mapping {
            region: [0.0, 0.0, 10.0, 10.0],
            frame: [10, 10],
        };
        let planned = |l: &str| plan(&parse(l).unwrap(), &m).unwrap();
        assert_eq!(refusal_hint(&planned("click 1 1")), Some(POINTER_REFUSAL_HINT));
        assert_eq!(refusal_hint(&planned(r#"type "x""#)), Some(KEYBOARD_REFUSAL_HINT));
        assert_eq!(refusal_hint(&planned("press a")), Some(KEYBOARD_REFUSAL_HINT));
        assert_eq!(refusal_hint(&planned("wait 10")), None, "sleeps only");
        assert_eq!(refusal_hint(&[]), None, "nothing to post");
        let mixed = [planned("click 1 1"), planned("press a")].concat();
        assert_eq!(refusal_hint(&mixed), None, "both families: no guess");
    }

    mod confirm_and_stop {
        use super::*;
        use crate::fakes;
        use crate::transport::{MemTransport, mem_pair};
        use serde_json::Value;

        fn ask_session() -> (Client<MemTransport>, MemTransport) {
            let (client_end, mut brain) = mem_pair();
            let (backends, _handles) = fakes::backends(None);
            let mut cfg = ClientConfig::new("parwaz-test/0.1");
            cfg.confirm = ConfirmPolicy::Ask;
            let mut client = Client::new(cfg, client_end, backends);
            brain
                .send_text(encode(
                    ev::SESSION_CREATED,
                    Some("s_1"),
                    0.0,
                    1,
                    &json!({"session": "s_1", "brain": "test"}),
                ))
                .unwrap();
            client.start(Duration::from_secs(1)).unwrap();
            let _create = next(&mut brain);
            (client, brain)
        }

        fn next(brain: &mut MemTransport) -> (String, Value) {
            match brain
                .recv(Duration::from_secs(1))
                .unwrap()
                .expect("client sent nothing")
            {
                Incoming::Text(t) => {
                    let v: Value = serde_json::from_str(&t).unwrap();
                    (v["type"].as_str().unwrap().to_string(), v["data"].clone())
                }
                _ => panic!("expected a text envelope"),
            }
        }

        fn idle(brain: &mut MemTransport) -> bool {
            brain.recv(Duration::from_millis(30)).unwrap().is_none()
        }

        fn request(brain: &mut MemTransport, client: &mut Client<MemTransport>, id: &str, countdown_s: f64) {
            brain
                .send_text(encode(
                    ev::CONFIRM_REQUEST,
                    Some("s_1"),
                    1.0,
                    2,
                    &json!({"confirm_id": id, "summary": "send it", "countdown_s": countdown_s}),
                ))
                .unwrap();
            let event = client.pump(Duration::from_secs(1)).unwrap();
            assert!(matches!(event, Some(BrainEvent::ConfirmRequest(_))));
        }

        #[test]
        fn ask_parks_until_the_ui_answers() {
            let (mut client, mut brain) = ask_session();
            request(&mut brain, &mut client, "k1", 60.0);
            assert!(idle(&mut brain), "parked: no reply before the UI answers");
            let pending = client.pending_confirm().expect("one parked");
            assert_eq!(pending.confirm_id(), "k1");
            assert_eq!(pending.request.summary, "send it");
            assert!(pending.remaining() > Duration::from_secs(50));
            assert!(client.reply_confirm("k1", true).unwrap());
            assert_eq!(
                next(&mut brain),
                (ev::CONFIRM_REPLY.into(), json!({"confirm_id": "k1", "approved": true}))
            );
            assert!(client.pending_confirm().is_none());
            assert!(client.reply_confirm("k1", true).is_err(), "already answered");
            assert!(idle(&mut brain), "an unknown id sends nothing");
        }

        #[test]
        fn ui_deny_and_bad_countdowns_deny() {
            let (mut client, mut brain) = ask_session();
            request(&mut brain, &mut client, "k1", 60.0);
            assert!(!client.reply_confirm("k1", false).unwrap());
            assert_eq!(next(&mut brain).1, json!({"confirm_id": "k1", "approved": false}));
            // Zero, negative and non-finite countdowns never park.
            for (id, countdown) in [("k2", 0.0), ("k3", -5.0)] {
                request(&mut brain, &mut client, id, countdown);
                assert!(client.pending_confirm().is_none());
                assert_eq!(next(&mut brain).1, json!({"confirm_id": id, "approved": false}));
            }
            // A duplicate id denies the newcomer; the original stays parked.
            request(&mut brain, &mut client, "k4", 60.0);
            request(&mut brain, &mut client, "k4", 60.0);
            assert_eq!(next(&mut brain).1, json!({"confirm_id": "k4", "approved": false}));
            assert_eq!(client.pending_confirms().len(), 1);
            assert!(client.reply_confirm("k4", true).unwrap());
            assert_eq!(next(&mut brain).1["approved"], json!(true));
        }

        #[test]
        fn countdown_expiry_denies_without_any_brain_message() {
            let (mut client, mut brain) = ask_session();
            request(&mut brain, &mut client, "k1", 0.05);
            // pump's wait is capped at the deadline, so this returns
            // after expiry with the denial already sent.
            assert!(client.pump(Duration::from_secs(5)).unwrap().is_none());
            assert!(client.pending_confirm().is_none());
            assert_eq!(
                next(&mut brain),
                (ev::CONFIRM_REPLY.into(), json!({"confirm_id": "k1", "approved": false}))
            );
        }

        #[test]
        fn a_late_approval_is_sent_as_a_denial() {
            let (mut client, mut brain) = ask_session();
            request(&mut brain, &mut client, "k1", 0.03);
            std::thread::sleep(Duration::from_millis(60));
            assert!(!client.reply_confirm("k1", true).unwrap(), "too late to approve");
            assert_eq!(next(&mut brain).1, json!({"confirm_id": "k1", "approved": false}));
        }

        #[test]
        fn stop_by_user_denies_pending_and_stops_for_good() {
            let (mut client, mut brain) = ask_session();
            request(&mut brain, &mut client, "k1", 60.0);
            client.stop_by_user().unwrap();
            assert!(client.stopped());
            assert!(client.pending_confirm().is_none());
            assert_eq!(
                next(&mut brain),
                (ev::CONFIRM_REPLY.into(), json!({"confirm_id": "k1", "approved": false}))
            );
            assert_eq!(next(&mut brain).0, ev::INPUT_NACK);
            // Idempotent, and a confirmation arriving after the stop
            // denies at once instead of parking.
            client.stop_by_user().unwrap();
            assert_eq!(next(&mut brain).0, ev::INPUT_NACK);
            request(&mut brain, &mut client, "k2", 60.0);
            assert!(client.pending_confirm().is_none());
            assert_eq!(next(&mut brain).1, json!({"confirm_id": "k2", "approved": false}));
            assert!(!client.capture_once().unwrap(), "stopped sessions capture nothing");
        }
    }

    mod live {
        use super::*;
        use crate::fakes;
        use crate::media::{self, MediaKind};
        use crate::safety::UserEventKind;
        use crate::transport::{Incoming, MemTransport, mem_pair};
        use serde_json::Value;

        fn live_session(declare_live: bool) -> (Client<MemTransport>, MemTransport, Value) {
            let (client_end, mut brain) = mem_pair();
            let (backends, _handles) = fakes::backends(None);
            let mut cfg = ClientConfig::new("parwaz-test/0.1");
            cfg.declare_live = declare_live;
            let mut client = Client::new(cfg, client_end, backends);
            brain
                .send_text(encode(
                    ev::SESSION_CREATED,
                    Some("s_1"),
                    0.0,
                    1,
                    &json!({"session": "s_1", "brain": "test"}),
                ))
                .unwrap();
            client.start(Duration::from_secs(1)).unwrap();
            let create = next_text(&mut brain).1;
            (client, brain, create)
        }

        fn next_text(brain: &mut MemTransport) -> (String, Value) {
            match brain
                .recv(Duration::from_secs(1))
                .unwrap()
                .expect("client sent nothing")
            {
                Incoming::Text(t) => {
                    let v: Value = serde_json::from_str(&t).unwrap();
                    (v["type"].as_str().unwrap().to_string(), v["data"].clone())
                }
                _ => panic!("expected a text envelope"),
            }
        }

        fn brain_says(
            brain: &mut MemTransport,
            client: &mut Client<MemTransport>,
            kind: &str,
            data: Value,
        ) -> BrainEvent {
            brain.send_text(encode(kind, Some("s_1"), 1.0, 9, &data)).unwrap();
            client.pump(Duration::from_secs(1)).unwrap().expect("event")
        }

        fn turn_on(client: &mut Client<MemTransport>, brain: &mut MemTransport) {
            client.live_start(Some("fake:fixture"), true).unwrap();
            assert_eq!(
                next_text(brain),
                (
                    ev::LIVE_START.into(),
                    json!({"provider": "fake:fixture", "speak": true})
                )
            );
            assert_eq!(client.live_phase(), LivePhase::Starting);
            // No mic audio before the brain says on: it would be buffered
            // as push-to-talk.
            assert!(client.send_audio(&[0, 0]).is_err());
            let ev = brain_says(
                brain,
                client,
                ev::LIVE_STATE,
                json!({"on": true, "provider": "fake:fixture", "fps": 1, "audio_rate": 24000}),
            );
            assert!(matches!(ev, BrainEvent::LiveState(s) if s.on));
            assert_eq!(client.live_phase(), LivePhase::On);
            assert_eq!(client.live_provider(), Some("fake:fixture"));
            assert_eq!(client.live_fps(), Some(1.0));
            assert_eq!(client.live_audio_rate(), 24000);
        }

        #[test]
        fn live_capabilities_declared_only_when_asked() {
            let (_c, _b, create) = live_session(true);
            let caps: Vec<&str> = create["capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| c.as_str().unwrap())
                .collect();
            assert!(caps.contains(&"live") && caps.contains(&"voice.out"), "{caps:?}");
            let (_c, _b, create) = live_session(false);
            let caps: Vec<&str> = create["capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| c.as_str().unwrap())
                .collect();
            assert!(!caps.contains(&"live"), "{caps:?}");
        }

        #[test]
        fn audio_flows_only_while_on_and_voice_out_is_queued() {
            let (mut client, mut brain, _create) = live_session(true);
            assert!(client.send_audio(&[0, 0]).is_err(), "off: no audio");
            turn_on(&mut client, &mut brain);
            assert!(client.live_start(None, false).is_err(), "already on");
            client.send_audio(&[1, 0, 2, 0]).unwrap();
            match brain.recv(Duration::from_secs(1)).unwrap().unwrap() {
                Incoming::Binary(bytes) => {
                    let (kind, _ts, _seq, payload) = media::decode(&bytes).unwrap();
                    assert_eq!(kind, MediaKind::AudioIn);
                    assert_eq!(payload, &[1, 0, 2, 0]);
                }
                _ => panic!("expected binary audio"),
            }
            assert!(client.send_audio(&[0]).is_err(), "odd PCM16");
            assert!(client.send_audio(&[]).is_err(), "empty");
            assert!(
                client.send_audio(&vec![0u8; MAX_AUDIO_CHUNK_BYTES + 2]).is_err(),
                "too big"
            );
            // Agent voice arrives as media kind 3 and queues for the UI.
            brain
                .send_binary(media::encode(MediaKind::VoiceOut, 2.0, 1, &[9, 0, 8, 0]))
                .unwrap();
            assert!(client.pump(Duration::from_secs(1)).unwrap().is_none());
            assert_eq!(client.take_voice_out(), vec![vec![9, 0, 8, 0]]);
            assert!(client.take_voice_out().is_empty());
            // Transcript/activity pass through pump untouched.
            let ev = brain_says(
                &mut brain,
                &mut client,
                ev::LIVE_TRANSCRIPT,
                json!({"role": "user", "text": "open chrome", "final": true}),
            );
            assert!(matches!(ev, BrainEvent::LiveTranscript(t) if t.role == Speaker::User));
            // Stop: live.stop out, phase Stopping, audio refused, brain
            // confirms off.
            client.live_stop().unwrap();
            assert_eq!(next_text(&mut brain).0, ev::LIVE_STOP);
            assert_eq!(client.live_phase(), LivePhase::Stopping);
            assert!(client.send_audio(&[0, 0]).is_err());
            brain_says(
                &mut brain,
                &mut client,
                ev::LIVE_STATE,
                json!({"on": false, "provider": "fake:fixture"}),
            );
            assert_eq!(client.live_phase(), LivePhase::Off);
            client.live_stop().unwrap(); // idempotent, sends nothing
            assert!(brain.recv(Duration::from_millis(30)).unwrap().is_none());
        }

        #[test]
        fn refused_start_settles_off_with_the_reason() {
            let (mut client, mut brain, _create) = live_session(true);
            client.live_start(Some("gemini-live:x"), false).unwrap();
            let _ = next_text(&mut brain);
            let ev = brain_says(
                &mut brain,
                &mut client,
                ev::LIVE_STATE,
                json!({"on": false, "provider": "gemini-live:x", "error": "no key"}),
            );
            assert!(matches!(ev, BrainEvent::LiveState(s) if !s.on && s.error.as_deref() == Some("no key")));
            assert_eq!(client.live_phase(), LivePhase::Off);
            assert!(client.send_audio(&[0, 0]).is_err());
        }

        #[test]
        fn interrupt_nacks_without_ending_live_but_stop_ends_it() {
            let (mut client, mut brain, _create) = live_session(true);
            turn_on(&mut client, &mut brain);
            client.interrupt_by_user().unwrap();
            let (kind, data) = next_text(&mut brain);
            assert_eq!(kind, ev::INPUT_NACK);
            assert_eq!(data["scope"], json!("user-input"));
            assert_eq!(client.live_phase(), LivePhase::On, "interrupt keeps Live on");
            client.send_audio(&[0, 0]).unwrap();
            let _ = brain.recv(Duration::from_secs(1)).unwrap();
            client.stop_by_user().unwrap();
            assert_eq!(next_text(&mut brain).0, ev::LIVE_STOP);
            let (kind, data) = next_text(&mut brain);
            assert_eq!(kind, ev::INPUT_NACK);
            assert_eq!(data["scope"], json!("escape"));
            assert_eq!(client.live_phase(), LivePhase::Off);
            assert!(client.stopped());
            assert!(client.send_audio(&[0, 0]).is_err());
            assert!(client.live_start(None, false).is_err(), "stopped for good");
        }

        #[test]
        fn esc_twice_ends_live_and_blocks_audio() {
            let (mut client, mut brain, _create) = live_session(true);
            turn_on(&mut client, &mut brain);
            let esc = |t: f64| UserEvent {
                kind: UserEventKind::KeyDown { escape: true },
                tag: 0,
                t,
            };
            client.on_user_event(esc(10.0)).unwrap();
            assert_eq!(client.live_phase(), LivePhase::On);
            let d = client.on_user_event(esc(10.5)).unwrap();
            assert_eq!(d, Decision::KillAll);
            assert_eq!(client.live_phase(), LivePhase::Off);
            assert!(client.send_audio(&[0, 0]).is_err());
            let (kind, data) = next_text(&mut brain);
            assert_eq!(kind, ev::INPUT_NACK);
            assert_eq!(data["scope"], json!("escape"), "brain ends Live on this");
        }

        #[test]
        fn unchanged_frames_are_not_resent_unless_forced() {
            let (mut client, mut brain, _create) = live_session(true);
            // Fake capture always grabs the same fixture JPEG.
            assert_eq!(client.capture_once_if_changed(false).unwrap(), CaptureOutcome::Sent);
            let _ = brain.recv(Duration::from_secs(1)).unwrap(); // frame binary
            assert_eq!(next_text(&mut brain).0, ev::FRAME_META);
            assert_eq!(
                client.capture_once_if_changed(false).unwrap(),
                CaptureOutcome::Unchanged
            );
            assert!(
                brain.recv(Duration::from_millis(30)).unwrap().is_none(),
                "nothing resent"
            );
            assert_eq!(client.capture_once_if_changed(true).unwrap(), CaptureOutcome::Sent);
            let _ = brain.recv(Duration::from_secs(1)).unwrap();
            assert_eq!(next_text(&mut brain).0, ev::FRAME_META);
            // capture_once (task path) always sends.
            assert!(client.capture_once().unwrap());
        }
    }
}
