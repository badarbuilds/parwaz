//! Parwaz session boundary + engine: the channel types between the GUI
//! shell (Tauri, `src-tauri`) and the dedicated session thread, and the
//! thread itself driving `freefall_client_core::Client<WsTransport>`.
//!
//! Cross-lane contract: `~/workspace/parwaz/PHASE1-CONTRACT.md`.
//! Architecture: `research/01-architecture.md` §3. Everything
//! session-shaped lives on ONE dedicated thread (brain child process,
//! `Client`, OS backends, user-input monitor, consent gate) because the
//! backend traits have no `Send` bound and COM/D3D11 objects are
//! apartment-bound. The GUI only sends [`GuiCommand`]s and renders
//! [`SessionEvent`]s.
//!
//! # ⚠️ GOTCHA — platform must be set explicitly
//!
//! The engine sets `cfg.platform = Some("windows")` ([`PARWAZ_PLATFORM`])
//! on every `ClientConfig`. `platform_of("parwaz/…")` is `None`, and
//! without the explicit value the brain assumes macOS and plans cmd
//! shortcuts instead of ctrl.
//!
//! # Core wiring (Lane G/H landed)
//!
//! - Confirmations: `ConfirmMode::Ask` maps to core
//!   `ConfirmPolicy::Ask`; the card answer returns through
//!   `Client::reply_confirm`, countdown expiry and stop deny in core.
//! - Stop: `Client::stop_by_user` (same KillAll path as Esc-twice).
//! - Brain spawn: settings env + `--config` ride Lane G's
//!   `BrainSpawnEnv` through Lane H's `command_with_env` /
//!   `ensure_with_env`; STT/TTS/fallback-consent are always named
//!   explicitly (off/empty when disabled).
//! - Fast path: Lane H open/focus/minimize/maximize/restore (named
//!   and foreground) + open_url, with the window centre as the buddy
//!   flight target.
//! - Live mode (0.1.3): `GuiCommand::LiveStart/LiveStop/LiveInterrupt/
//!   LiveAudioIn` drive core's live API; brain `live.state/transcript/
//!   activity` and agent voice return as `SessionEvent::LiveStatus/
//!   LiveTranscript/LiveActivity/LiveAudioOut`. Frames pace adaptively
//!   ([`live::FramePacer`]: ~2 fps capture talking, ~0.2 fps idle,
//!   change-only plus heartbeat; brain paces the provider to <=1 fps);
//!   Private scope masking is core capture plan.
//!   Contract: `~/workspace/parwaz/LIVE-CONTRACT.md`.
//! - Still missing: brain-planned `open "app"` commands (core refuses
//!   them in acting modes; the fast path covers "open Chrome").
//!
//! # Logging (host forwarding contract)
//!
//! Diagnostics ride the same event channel as
//! [`SessionEvent::LogLine`] `{ level, source, message }`, where
//! `level` is debug/info/warn/error and `source` is one of
//! session/brain/provider/voice/consent/fastpath (the host
//! `LogEntry` vocabulary; [`LogLevel::as_str`] /
//! [`LogSource::as_str`] give the exact strings). The host forwards
//! each one into its logging core, e.g.
//!
//! ```ignore
//! if let Some((level, source, message)) = event.log_parts() {
//!     logging.push(level.as_str(), source.as_str(), message);
//!     // Brain-origin lines may instead go through Lane A's
//!     // log_brain_line(level.as_str(), message) if the host keeps
//!     // a separate brain sink; do not forward twice.
//! }
//! ```
//!
//! Messages are built by [`log_line`], which forces one line, caps
//! the length, and scrubs token shapes ([`sanitize_log_message`]).
//! Producers log kinds/results/ids only: never task text, typed
//! text, screenshots, window titles, summaries, or key values
//! (provider *names/models* only). The brain process itself writes
//! the same vocabulary to stderr as `LEVEL source message`
//! (`brain/src/freefall/hostlog.py`); whoever drains the brain's
//! captured output forwards those lines through the host's
//! `log_brain_line(level, line)`. Note `StartedBrain`
//! (crates/windows) currently exposes only `note:` lines and an
//! exit summary, so live brain stderr needs a drain API there
//! before every brain line can surface in the host log.

pub mod engine;
pub mod fastpath;
pub mod live;
pub mod voice;

use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;
use std::time::Duration;

pub use engine::{SessionConfig, SettingsSnapshot};
pub use fastpath::{FastAction, FastOutcome, FastPathExecutor};
pub use freefall_protocol::Mode;

/// Client name Parwaz declares to the brain. Note this name alone does
/// NOT imply a platform — see the gotcha in the crate docs.
pub const PARWAZ_CLIENT_NAME: &str = concat!("parwaz/", env!("CARGO_PKG_VERSION"));

/// Assigned to `ClientConfig.platform` explicitly by the engine.
pub const PARWAZ_PLATFORM: &str = "windows";

/// Where a task's text came from. Voice = final transcript only; the
/// session never sees audio until core gains `send_audio`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskSource {
    Typed,
    Voice,
    FastPath,
}

/// How risky-action confirmations are handled (Settings).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConfirmMode {
    Deny,
    /// Ask on the confirmation card; timeout denies. Default.
    #[default]
    Ask,
    Approve,
}

/// Which consent a `ConsentRequest` is asking for. Two separate
/// consents, never merged (PHASE1-SCOPE.md §2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsentKind {
    /// Who receives screen/text/audio (persisted per recipient set).
    RecipientDisclosure,
    /// "Parwaz will move your mouse and type" (per task, default off).
    Drive,
}

/// Commands the GUI shell sends to the session thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuiCommand {
    /// Start a task. `drive_consent` comes from the Drive consent card
    /// for this task; if false in Drive mode the engine asks via
    /// `SessionEvent::ConsentRequest{kind: Drive}` before acting.
    /// `target_app` binds Private scope (required for Background).
    StartTask {
        task_id: String,
        text: String,
        mode: Mode,
        drive_consent: bool,
        source: TaskSource,
        target_app: Option<String>,
    },
    /// Stop the running task (GUI Stop / buddy click / tray).
    StopTask,
    /// Default mode for tasks that do not carry one explicitly is not
    /// a thing — mode rides on StartTask. SetMode records the shell's
    /// current selection so a mode switch mid-task is logged and the
    /// next task's session is built for it.
    SetMode { mode: Mode },
    /// Answer to a `SessionEvent::ConsentRequest`.
    ConsentAnswer { request_id: String, accepted: bool },
    /// Answer to a `SessionEvent::ConfirmationRequest`.
    ConfirmationAnswer { confirm_id: String, approved: bool },
    /// New settings (provider/STT/keys/confirm/fast-path). Applies to
    /// the next task; a provider/env change respawns the brain.
    SettingsSnapshot(SettingsSnapshot),
    /// Start Live mode: continuous mic + screen to the live model,
    /// spoken replies if `speak`. Mode/consent/target rules are the
    /// same as `StartTask` (Drive asks drive consent, Background
    /// needs `target_app` and masks frames to it). `provider: None`
    /// uses the brain's configured live provider — then recipient
    /// consent asks every time, because the client cannot name who
    /// receives the mic/screen; pass the spec Settings configured so
    /// consent can name the company and be remembered. One Live
    /// session at a time; tasks cannot run during Live.
    LiveStart {
        session_id: String,
        mode: Mode,
        drive_consent: bool,
        target_app: Option<String>,
        provider: Option<String>,
        speak: bool,
    },
    /// End Live mode (also what StopTask does during Live).
    LiveStop,
    /// Barge in: cancel the running Live action batch and silence the
    /// agent voice until its next turn. Live stays on.
    LiveInterrupt,
    /// One microphone chunk, PCM16 mono 24 kHz (20-100 ms). Dropped
    /// unless Live is on; never buffered for later.
    LiveAudioIn { pcm: Vec<u8> },
    /// End the session thread: release held input, stop our brain.
    Shutdown,
}

/// Events the session thread sends back to the GUI shell.
#[derive(Debug, Clone, PartialEq)]
pub enum SessionEvent {
    Status {
        state: SessionState,
    },
    /// Activity/diagnostics line for the host log. Never contains
    /// keys, tokens, task/typed text, window titles, or screen
    /// content. Build via [`log_line`] so the message is sanitized.
    LogLine {
        level: LogLevel,
        source: LogSource,
        message: String,
    },
    /// Show the consent card; reply `GuiCommand::ConsentAnswer`.
    /// No answer in 120 s = refused, no frame sent.
    ConsentRequest {
        request_id: String,
        kind: ConsentKind,
        summary: String,
    },
    /// Show the confirmation card; reply
    /// `GuiCommand::ConfirmationAnswer` within `countdown_s` seconds.
    /// Timeout denies.
    ConfirmationRequest {
        confirm_id: String,
        summary: String,
        countdown_s: u32,
    },
    /// The brain said something (chat bubble / buddy speech).
    Say {
        text: String,
    },
    /// Brain label for the buddy/status pill ("Listening", "Paused", …).
    Label {
        label: String,
        detail: Option<String>,
    },
    /// One activity step ("Opening Chrome", "click"). Never carries
    /// typed text or other command payloads.
    Step {
        task_id: String,
        text: String,
    },
    /// Fly the buddy here (screen points) and show `label`.
    BuddyTarget {
        label: String,
        point: Option<(i64, i64)>,
    },
    /// Brain session established. `verified` = owner-token proof held.
    BrainReady {
        provider: Option<String>,
        stt: Option<String>,
        verified: bool,
    },
    TaskDone {
        task_id: String,
        summary: String,
    },
    /// Failed, refused, or stopped. `task_id: None` = before a task
    /// existed (e.g. brain would not start).
    TaskFailed {
        task_id: Option<String>,
        reason: String,
    },
    /// Live state changed (deduplicated). `Failed` carries the brain's
    /// refusal reason in `error`; `Off` is a clean end. `provider` is
    /// the spec the brain reported, `fps` its frame cap.
    LiveStatus {
        session_id: String,
        state: LiveState,
        provider: Option<String>,
        fps: Option<f64>,
        audio_rate: Option<u32>,
        error: Option<String>,
    },
    /// Live transcript for one side; `text` is cumulative for the turn
    /// (replace the bubble, do not append), `is_final` ends the turn.
    /// Never logged.
    LiveTranscript {
        session_id: String,
        role: LiveRole,
        text: String,
        is_final: bool,
    },
    /// Who is speaking now; `interrupted` = the user barged in and the
    /// agent stopped mid-turn (host should flush playback).
    LiveActivity {
        session_id: String,
        who: LiveRole,
        active: bool,
        interrupted: bool,
    },
    /// Agent voice chunk, PCM16 mono at `sample_rate`. Play in order;
    /// drop queued audio on `LiveActivity{interrupted: true}` or
    /// `LiveStatus` Off/Failed.
    LiveAudioOut {
        session_id: String,
        pcm: Vec<u8>,
        sample_rate: u32,
    },
}

/// Which side of a Live conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveRole {
    User,
    Agent,
}

impl LiveRole {
    pub fn as_str(self) -> &'static str {
        match self {
            LiveRole::User => "user",
            LiveRole::Agent => "agent",
        }
    }
}

/// GUI-facing Live state for the buddy/status pill.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveState {
    /// Consent/brain/live.start in flight.
    Starting,
    /// On, nobody speaking.
    Listening,
    UserSpeaking,
    AgentSpeaking,
    /// live.stop sent, waiting for the brain to confirm.
    Stopping,
    /// Clean end (user stop, Esc-twice, brain ended it).
    Off,
    /// Refused or failed; see `LiveStatus.error`.
    Failed,
}

impl LiveState {
    pub fn as_str(self) -> &'static str {
        match self {
            LiveState::Starting => "starting",
            LiveState::Listening => "listening",
            LiveState::UserSpeaking => "user_speaking",
            LiveState::AgentSpeaking => "agent_speaking",
            LiveState::Stopping => "stopping",
            LiveState::Off => "off",
            LiveState::Failed => "failed",
        }
    }
}

/// Coarse session lifecycle state for the status pill / buddy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionState {
    Idle,
    Starting,
    Running { task_id: String },
    Live { session_id: String },
    Stopping,
    Stopped,
    Failed { reason: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Debug,
    Info,
    Warn,
    Error,
}

impl LogLevel {
    /// Host `LogEntry` level string.
    pub fn as_str(self) -> &'static str {
        match self {
            LogLevel::Debug => "debug",
            LogLevel::Info => "info",
            LogLevel::Warn => "warn",
            LogLevel::Error => "error",
        }
    }

    /// Parse a host/brain level string (case-insensitive;
    /// "warning" is accepted as warn).
    pub fn parse(s: &str) -> Option<LogLevel> {
        match s.trim().to_ascii_lowercase().as_str() {
            "debug" => Some(LogLevel::Debug),
            "info" => Some(LogLevel::Info),
            "warn" | "warning" => Some(LogLevel::Warn),
            "error" => Some(LogLevel::Error),
            _ => None,
        }
    }
}

/// Which subsystem a log line came from. Mirrors the host
/// `LogEntry` source vocabulary exactly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogSource {
    Session,
    Brain,
    Provider,
    Voice,
    Consent,
    FastPath,
}

impl LogSource {
    /// Host `LogEntry` source string.
    pub fn as_str(self) -> &'static str {
        match self {
            LogSource::Session => "session",
            LogSource::Brain => "brain",
            LogSource::Provider => "provider",
            LogSource::Voice => "voice",
            LogSource::Consent => "consent",
            LogSource::FastPath => "fastpath",
        }
    }

    /// Parse a host/brain source string (case-insensitive).
    pub fn parse(s: &str) -> Option<LogSource> {
        match s.trim().to_ascii_lowercase().as_str() {
            "session" => Some(LogSource::Session),
            "brain" => Some(LogSource::Brain),
            "provider" => Some(LogSource::Provider),
            "voice" => Some(LogSource::Voice),
            "consent" => Some(LogSource::Consent),
            "fastpath" => Some(LogSource::FastPath),
            _ => None,
        }
    }
}

impl SessionEvent {
    /// `(level, source, message)` when this event is a log line —
    /// the host's cue to forward it into its logging core (see the
    /// crate-level logging contract).
    pub fn log_parts(&self) -> Option<(LogLevel, LogSource, &str)> {
        match self {
            SessionEvent::LogLine {
                level,
                source,
                message,
            } => Some((*level, *source, message)),
            _ => None,
        }
    }
}

/// Longest log message kept; longer text is cut (after scrubbing,
/// so a secret is never left half-visible at the cap).
pub const LOG_MESSAGE_MAX: usize = 500;

/// Build a sanitized [`SessionEvent::LogLine`]. All producers go
/// through here; constructing the variant directly bypasses the
/// scrub and is reserved for tests comparing exact events.
pub fn log_line(level: LogLevel, source: LogSource, message: impl Into<String>) -> SessionEvent {
    SessionEvent::LogLine {
        level,
        source,
        message: sanitize_log_message(&message.into()),
    }
}

/// One line, token shapes scrubbed, length capped. This is a
/// backstop — producers must still log kinds/results only, never
/// task text or key values. Scrubbed: `Bearer`/`Basic` credentials,
/// `api_key=`/`token=`/`secret=`/`password=`/`authorization=`
/// values (incl. URL query params), URL userinfo, and known key
/// shapes (`sk-…`, `AIza…`, `xox…-…`, `vck_…`, JWTs).
pub fn sanitize_log_message(message: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut redact_next = false;
    for token in message.split_whitespace() {
        let lower = token.to_ascii_lowercase();
        if redact_next {
            // "Authorization: Bearer <token>": the scheme word is
            // not the secret; keep it and redact what follows.
            if lower == "bearer" || lower == "basic" {
                out.push(token.to_string());
                continue;
            }
            out.push("[redacted]".into());
            redact_next = false;
            continue;
        }
        let label = lower.trim_end_matches(':');
        if lower == "bearer"
            || lower == "basic"
            || (lower.ends_with(':')
                && (label == "authorization"
                    || label.ends_with("api_key")
                    || label.ends_with("apikey")
                    || label.ends_with("token")
                    || label.ends_with("secret")
                    || label.ends_with("password")))
        {
            out.push(token.to_string());
            redact_next = true;
            continue;
        }
        out.push(scrub_token(token));
    }
    let joined = out.join(" ");
    if joined.chars().count() > LOG_MESSAGE_MAX {
        joined.chars().take(LOG_MESSAGE_MAX).collect()
    } else {
        joined
    }
}

fn scrub_token(token: &str) -> String {
    // URL userinfo: scheme://user:pass@host -> scheme://[redacted]@host
    let mut token = token.to_string();
    if let Some(scheme_end) = token.find("://") {
        if let Some(at) = token.rfind('@') {
            if at > scheme_end + 3 {
                token = format!("{}://[redacted]{}", &token[..scheme_end], &token[at..]);
            }
        }
    }
    // name=value / name:value where the name smells like a secret.
    for sep in ['=', ':'] {
        if let Some((name, _value)) = token.split_once(sep) {
            // Last path/query segment, so ".../x?key=…" and
            // "...&api_key=…" are caught, not just a bare "key=…".
            let key = name
                .rsplit(['?', '&', ';', '/'])
                .next()
                .unwrap_or(name)
                .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
                .to_ascii_lowercase();
            let secret_name = key == "key"
                || key.ends_with("api_key")
                || key.ends_with("apikey")
                || key.ends_with("token")
                || key.ends_with("secret")
                || key.ends_with("password")
                || key == "authorization";
            // A bare "name:" with the value in the next token is
            // handled by producers not logging values at all; only
            // scrub when a value is attached here.
            if secret_name && token.len() > name.len() + 1 {
                return format!("{name}{sep}[redacted]");
            }
        }
    }
    let bare = token.trim_matches(|c: char| matches!(c, '"' | '\'' | '(' | ')' | ',' | ';'));
    let key_shape = (bare.starts_with("sk-") && bare.len() > 11)
        || (bare.starts_with("AIza") && bare.len() > 20)
        || (bare.starts_with("vck_") && bare.len() > 20)
        || (bare.starts_with("xox") && bare.as_bytes().get(4) == Some(&b'-') && bare.len() > 12)
        || (bare.starts_with("eyJ") && bare.matches('.').count() == 2 && bare.len() > 20);
    if key_shape {
        return "[redacted]".into();
    }
    token
}

/// Parse a mode string as stored in settings / sent by the UI.
pub fn mode_from_str(s: &str) -> Option<Mode> {
    Mode::parse(s)
}

/// The settings/UI string for a mode; inverse of [`mode_from_str`].
pub fn mode_as_str(mode: Mode) -> &'static str {
    mode.as_str()
}

/// Handle to the dedicated session thread, held by the GUI shell.
///
/// `send` routes consent/confirmation answers to dedicated channels
/// the engine polls while blocked in a consent wait / task loop;
/// callers never see that split.
pub struct SessionHandle {
    cmd_tx: Sender<GuiCommand>,
    consent_tx: Sender<(String, bool)>,
    confirm_tx: Sender<(String, bool)>,
    event_rx: Option<Receiver<SessionEvent>>,
    join: Option<JoinHandle<()>>,
}

impl SessionHandle {
    /// Spawn the real session engine. Events go to `sink` (called on
    /// the session thread — keep it quick; Tauri `emit` is fine).
    pub fn spawn(
        config: SessionConfig,
        sink: Box<dyn FnMut(SessionEvent) + Send>,
    ) -> SessionHandle {
        let (cmd_tx, cmd_rx) = channel::<GuiCommand>();
        let (consent_tx, consent_rx) = channel::<(String, bool)>();
        let (confirm_tx, confirm_rx) = channel::<(String, bool)>();
        let join = std::thread::Builder::new()
            .name("parwaz-session".into())
            .spawn(move || engine::run(config, cmd_rx, consent_rx, confirm_rx, sink))
            .expect("spawn parwaz-session thread");
        SessionHandle {
            cmd_tx,
            consent_tx,
            confirm_tx,
            event_rx: None,
            join: Some(join),
        }
    }

    /// Spawn the real engine with events on a channel (tests, tools).
    pub fn spawn_channel(config: SessionConfig) -> SessionHandle {
        let (event_tx, event_rx) = channel::<SessionEvent>();
        let mut handle = Self::spawn(
            config,
            Box::new(move |ev| {
                let _ = event_tx.send(ev);
            }),
        );
        handle.event_rx = Some(event_rx);
        handle
    }

    /// Placeholder thread speaking the channel protocol without a
    /// brain or backends. Kept for UI development; `StartTask` is
    /// answered with an honest `TaskFailed`, never a fake success.
    pub fn spawn_stub() -> SessionHandle {
        let (cmd_tx, cmd_rx) = channel::<GuiCommand>();
        let (consent_tx, consent_rx) = channel::<(String, bool)>();
        let (confirm_tx, confirm_rx) = channel::<(String, bool)>();
        let (event_tx, event_rx) = channel::<SessionEvent>();
        let join = std::thread::Builder::new()
            .name("parwaz-session-stub".into())
            .spawn(move || stub_loop(cmd_rx, consent_rx, confirm_rx, event_tx))
            .expect("spawn parwaz-session stub thread");
        SessionHandle {
            cmd_tx,
            consent_tx,
            confirm_tx,
            event_rx: Some(event_rx),
            join: Some(join),
        }
    }

    /// Send a command to the session thread. Errors if it is gone.
    pub fn send(&self, cmd: GuiCommand) -> Result<(), String> {
        let gone = || "session thread is not running".to_string();
        match cmd {
            GuiCommand::ConsentAnswer {
                request_id,
                accepted,
            } => self
                .consent_tx
                .send((request_id, accepted))
                .map_err(|_| gone()),
            GuiCommand::ConfirmationAnswer {
                confirm_id,
                approved,
            } => self
                .confirm_tx
                .send((confirm_id, approved))
                .map_err(|_| gone()),
            other => self.cmd_tx.send(other).map_err(|_| gone()),
        }
    }

    /// Wait up to `timeout` for the next event (channel spawns only;
    /// `None` on timeout, exit, or sink spawns).
    pub fn recv_event_timeout(&self, timeout: Duration) -> Option<SessionEvent> {
        self.event_rx.as_ref()?.recv_timeout(timeout).ok()
    }

    /// Ask the session thread to shut down and wait for it to exit.
    pub fn shutdown(mut self) {
        let _ = self.cmd_tx.send(GuiCommand::Shutdown);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn stub_loop(
    cmd_rx: Receiver<GuiCommand>,
    consent_rx: Receiver<(String, bool)>,
    confirm_rx: Receiver<(String, bool)>,
    event_tx: Sender<SessionEvent>,
) {
    let _ = event_tx.send(SessionEvent::Status {
        state: SessionState::Idle,
    });
    let mut stub_live_id: Option<String> = None;
    loop {
        while let Ok((request_id, accepted)) = consent_rx.try_recv() {
            let _ = event_tx.send(log_line(
                LogLevel::Info,
                LogSource::Consent,
                format!("consent decision request={request_id} accepted={accepted}"),
            ));
        }
        while let Ok((confirm_id, approved)) = confirm_rx.try_recv() {
            let _ = event_tx.send(log_line(
                LogLevel::Info,
                LogSource::Consent,
                format!("confirmation decision confirm={confirm_id} approved={approved}"),
            ));
        }
        let cmd = match cmd_rx.recv_timeout(Duration::from_millis(50)) {
            Ok(cmd) => cmd,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        };
        match cmd {
            GuiCommand::StartTask { task_id, .. } => {
                let _ = event_tx.send(log_line(
                    LogLevel::Info,
                    LogSource::Session,
                    format!("task started id={task_id} (stub)"),
                ));
                let _ = event_tx.send(log_line(
                    LogLevel::Warn,
                    LogSource::Session,
                    format!("task failed id={task_id} result=stub_no_brain"),
                ));
                let _ = event_tx.send(SessionEvent::TaskFailed {
                    task_id: Some(task_id),
                    reason: "stub session: no brain or backends in this build".into(),
                });
            }
            GuiCommand::StopTask => {
                let _ = event_tx.send(SessionEvent::Status {
                    state: SessionState::Stopped,
                });
            }
            GuiCommand::SetMode { mode } => {
                let _ = event_tx.send(log_line(
                    LogLevel::Info,
                    LogSource::Session,
                    format!("mode set to {}", mode_as_str(mode)),
                ));
                let _ = event_tx.send(SessionEvent::Status {
                    state: SessionState::Idle,
                });
            }
            GuiCommand::SettingsSnapshot(_) => {
                let _ = event_tx.send(log_line(
                    LogLevel::Info,
                    LogSource::Session,
                    "settings snapshot received (stub)",
                ));
            }
            GuiCommand::LiveStart { session_id, .. } => {
                stub_live_id = Some(session_id.clone());
                let _ = event_tx.send(SessionEvent::LiveStatus {
                    session_id,
                    state: LiveState::Failed,
                    provider: None,
                    fps: None,
                    audio_rate: None,
                    error: Some("stub session: no brain or backends in this build".into()),
                });
            }
            GuiCommand::LiveStop | GuiCommand::LiveInterrupt => {
                if let Some(session_id) = stub_live_id.take() {
                    let _ = event_tx.send(SessionEvent::LiveStatus {
                        session_id,
                        state: LiveState::Off,
                        provider: None,
                        fps: None,
                        audio_rate: None,
                        error: None,
                    });
                }
            }
            GuiCommand::LiveAudioIn { .. } => {} // dropped: Live is never on in the stub
            GuiCommand::ConsentAnswer { .. } | GuiCommand::ConfirmationAnswer { .. } => {
                unreachable!("handle routes answers to dedicated channels")
            }
            GuiCommand::Shutdown => {
                let _ = event_tx.send(SessionEvent::Status {
                    state: SessionState::Stopped,
                });
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_strings_round_trip() {
        for mode in [Mode::DryRun, Mode::Background, Mode::Drive, Mode::Guide] {
            assert_eq!(mode_from_str(mode_as_str(mode)), Some(mode));
        }
        assert_eq!(mode_from_str("dry-run"), Some(Mode::DryRun));
        assert_eq!(mode_from_str("nonsense"), None);
        assert!(Mode::default().posts_nothing());
    }

    #[test]
    fn parwaz_name_needs_explicit_platform() {
        assert_eq!(freefall_protocol::platform_of(PARWAZ_CLIENT_NAME), None);
        assert_eq!(PARWAZ_PLATFORM, "windows");
    }

    #[test]
    fn log_vocabulary_matches_host_contract() {
        for (level, text) in [
            (LogLevel::Debug, "debug"),
            (LogLevel::Info, "info"),
            (LogLevel::Warn, "warn"),
            (LogLevel::Error, "error"),
        ] {
            assert_eq!(level.as_str(), text);
            assert_eq!(LogLevel::parse(text), Some(level));
            assert_eq!(LogLevel::parse(&text.to_uppercase()), Some(level));
        }
        assert_eq!(LogLevel::parse("warning"), Some(LogLevel::Warn));
        assert_eq!(LogLevel::parse("trace"), None);
        for (source, text) in [
            (LogSource::Session, "session"),
            (LogSource::Brain, "brain"),
            (LogSource::Provider, "provider"),
            (LogSource::Voice, "voice"),
            (LogSource::Consent, "consent"),
            (LogSource::FastPath, "fastpath"),
        ] {
            assert_eq!(source.as_str(), text);
            assert_eq!(LogSource::parse(text), Some(source));
        }
        assert_eq!(LogSource::parse("ui"), None);
        let ev = log_line(LogLevel::Warn, LogSource::Provider, "provider call failed");
        assert_eq!(
            ev.log_parts(),
            Some((LogLevel::Warn, LogSource::Provider, "provider call failed"))
        );
        assert_eq!(SessionEvent::Say { text: "hi".into() }.log_parts(), None);
    }

    #[test]
    fn sanitize_scrubs_secrets_and_flattens() {
        let dirty = "failed\nAuthorization: Bearer abcdef123456 api_key=sk-1234567890abcdef \
                     url https://user:hunter2pass@example.com/x?key=AIzaSyA1234567890123456789012345 \
                     token: tok_123456789 jwt eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.signaturepart \
                     provider=gemini model=gemini-3.5-flash-lite status=429";
        let clean = sanitize_log_message(dirty);
        for secret in [
            "abcdef123456",
            "sk-1234567890abcdef",
            "hunter2pass",
            "AIzaSyA1234567890123456789012345",
            "tok_123456789",
            "eyJhbGciOiJIUzI1NiJ9",
        ] {
            assert!(!clean.contains(secret), "{secret} leaked in: {clean}");
        }
        assert!(!clean.contains('\n'));
        // Useful, non-secret fields survive.
        assert!(clean.contains("provider=gemini"), "{clean}");
        assert!(clean.contains("model=gemini-3.5-flash-lite"), "{clean}");
        assert!(clean.contains("status=429"), "{clean}");
        assert!(clean.contains("[redacted]"), "{clean}");
        let long = sanitize_log_message(&"word ".repeat(300));
        assert!(long.chars().count() <= LOG_MESSAGE_MAX);
    }

    #[test]
    fn stub_channel_round_trip() {
        let handle = SessionHandle::spawn_stub();
        assert_eq!(
            handle.recv_event_timeout(Duration::from_secs(5)),
            Some(SessionEvent::Status {
                state: SessionState::Idle
            })
        );
        handle
            .send(GuiCommand::SetMode { mode: Mode::Drive })
            .unwrap();
        assert_eq!(
            handle.recv_event_timeout(Duration::from_secs(5)),
            Some(SessionEvent::LogLine {
                level: LogLevel::Info,
                source: LogSource::Session,
                message: "mode set to drive".into(),
            })
        );
        assert_eq!(
            handle.recv_event_timeout(Duration::from_secs(5)),
            Some(SessionEvent::Status {
                state: SessionState::Idle
            })
        );
        handle
            .send(GuiCommand::StartTask {
                task_id: "t1".into(),
                text: "open notepad".into(),
                mode: Mode::DryRun,
                drive_consent: false,
                source: TaskSource::Typed,
                target_app: None,
            })
            .unwrap();
        // Two log lines (started/failed) precede the failure event.
        for _ in 0..2 {
            assert!(matches!(
                handle.recv_event_timeout(Duration::from_secs(5)),
                Some(SessionEvent::LogLine { .. })
            ));
        }
        match handle.recv_event_timeout(Duration::from_secs(5)) {
            Some(SessionEvent::TaskFailed {
                task_id: Some(id),
                reason,
            }) => {
                assert_eq!(id, "t1");
                assert!(reason.contains("stub"), "reason: {reason}");
            }
            other => panic!("expected TaskFailed, got {other:?}"),
        }
        handle.shutdown();
    }
}
