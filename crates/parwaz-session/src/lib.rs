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
//! - Still missing: brain-planned `open "app"` commands (core refuses
//!   them in acting modes; the fast path covers "open Chrome"), and
//!   client `send_audio` (voice arrives as transcript text only).

pub mod engine;
pub mod fastpath;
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
    /// End the session thread: release held input, stop our brain.
    Shutdown,
}

/// Events the session thread sends back to the GUI shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEvent {
    Status {
        state: SessionState,
    },
    /// Activity/diagnostics line. Never contains keys, tokens, window
    /// titles, or screen content.
    LogLine {
        level: LogLevel,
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
}

/// Coarse session lifecycle state for the status pill / buddy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionState {
    Idle,
    Starting,
    Running { task_id: String },
    Stopping,
    Stopped,
    Failed { reason: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Warn,
    Error,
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
    loop {
        while let Ok((request_id, accepted)) = consent_rx.try_recv() {
            let _ = event_tx.send(SessionEvent::LogLine {
                level: LogLevel::Info,
                message: format!("consent {request_id}: accepted={accepted}"),
            });
        }
        while let Ok((confirm_id, approved)) = confirm_rx.try_recv() {
            let _ = event_tx.send(SessionEvent::LogLine {
                level: LogLevel::Info,
                message: format!("confirmation {confirm_id}: approved={approved}"),
            });
        }
        let cmd = match cmd_rx.recv_timeout(Duration::from_millis(50)) {
            Ok(cmd) => cmd,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        };
        match cmd {
            GuiCommand::StartTask { task_id, .. } => {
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
                let _ = event_tx.send(SessionEvent::LogLine {
                    level: LogLevel::Info,
                    message: format!("mode set to {}", mode_as_str(mode)),
                });
                let _ = event_tx.send(SessionEvent::Status {
                    state: SessionState::Idle,
                });
            }
            GuiCommand::SettingsSnapshot(_) => {
                let _ = event_tx.send(SessionEvent::LogLine {
                    level: LogLevel::Info,
                    message: "settings snapshot received (stub)".into(),
                });
            }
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
