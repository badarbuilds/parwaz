//! Parwaz session boundary: the channel types between the GUI shell
//! (Tauri, `src-tauri`) and the dedicated session thread, plus a stub
//! handle. Phase 0 skeleton — boundary types and channel plumbing only;
//! the real session loop lands in Phase 1.
//!
//! # Design (research/01-architecture.md §3.1)
//!
//! Everything session-shaped lives on ONE dedicated session thread:
//! the spawned brain process handle, `freefall_client_core::Client`,
//! the OS `Backends`, the user-input `Monitor`, and the consent gate.
//! Reasons: the backend traits have no `Send` bound, the fakes use
//! `Rc<RefCell<…>>`, `win::init` is per-session-thread, COM/D3D11
//! objects are apartment-bound, and the monitor is one-per-process.
//! Treat `Client` + `Backends` as thread-affine.
//!
//! The GUI never touches `Client` directly. It sends [`GuiCommand`]s
//! over an mpsc channel and renders [`SessionEvent`]s coming back.
//! Mode or scope change = end the session, rebuild backends, start a
//! new `Client` (mode is fixed per session in the protocol); the brain
//! process and monitor stay alive across sessions where possible.
//!
//! This crate is OS-neutral and must never depend on Tauri, so the
//! session loop stays testable headless with the core fakes on Linux.
//!
//! # ⚠️ GOTCHA — platform must be set explicitly
//!
//! When Phase 1 builds the `ClientConfig`, the GUI **must** set
//! `cfg.platform = Some("windows".into())` explicitly. The default is
//! derived from the client name by `freefall_protocol::platform_of`,
//! which only recognises `freefall-windows/…` and `freefall-linux/…`
//! names. A client named `parwaz/0.1` gets `platform: None`, and the
//! brain then assumes macOS — it plans cmd shortcuts instead of ctrl.
//! See [`PARWAZ_PLATFORM`] / [`PARWAZ_CLIENT_NAME`] below.
//!
//! # TODO(phase-1): Drive-unlock core patches (NOT done in Phase 0)
//!
//! The vendored core still refuses Drive in the headless runner and has
//! no GUI hooks yet. Phase 1 must add, as explicit diffs on the
//! vendored crates:
//!
//! 1. Async pending-confirm in `freefall-client-core`: a
//!    `ConfirmPolicy::Ask` variant; `Client` stores the pending
//!    `ConfirmRequest` with a countdown deadline instead of replying
//!    inline, exposes it to the session loop, accepts
//!    `reply_confirm(confirm_id, approved)`, and **denies on timeout**
//!    or stop (deny-by-default preserved).
//! 2. `Client::stop_by_user()`: the GUI Stop button / tray Quit path,
//!    running the same KillAll semantics as Esc-twice (release held
//!    input, NACK the queue, mark stopped). Needed because Esc-twice
//!    may not reach a non-elevated Parwaz while an admin window has
//!    focus.
//! 3. Settings-env injection into brain spawn: `freefall-windows`
//!    `brain::command`/`ensure` accept an env map so Settings can pass
//!    the chosen provider/model/key env vars to the child brain
//!    (keys from Windows Credential Manager, never from config files),
//!    and Parwaz owns its brain lifecycle so a stale already-listening
//!    brain cannot silently swallow new settings.
//! 4. GUI consent sets `cfg.drive_consent`: the explicit per-session
//!    Drive consent card ("Parwaz will move your mouse and type",
//!    default off, never persisted as always-on) sets
//!    `ClientConfig.drive_consent = true` **before** `Client::start`,
//!    because it is sent in `session.create`. Recipient-disclosure
//!    consent via `consent::Gate` with a GUI `ask` closure runs before
//!    the first frame, as in the headless runner.

use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;
use std::time::Duration;

pub use freefall_protocol::Mode;

/// Client name Parwaz declares to the brain. Note this name alone does
/// NOT imply a platform — see the gotcha in the crate docs.
pub const PARWAZ_CLIENT_NAME: &str = concat!("parwaz/", env!("CARGO_PKG_VERSION"));

/// The value Phase 1 must assign to `ClientConfig.platform` explicitly,
/// because `platform_of("parwaz/…")` returns `None` and the brain would
/// otherwise assume macOS.
pub const PARWAZ_PLATFORM: &str = "windows";

/// Commands the GUI shell sends to the session thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuiCommand {
    /// Start a task: send `text` to the brain in `mode`.
    /// `drive_consent` is the result of the GUI Drive consent card and
    /// must be decided before the session starts (it is sent in
    /// `session.create`); it is only meaningful for `Mode::Drive`.
    StartTask {
        task_id: String,
        text: String,
        mode: Mode,
        drive_consent: bool,
    },
    /// Stop the running task (GUI Stop button / tray). Phase 1 wires
    /// this to `Client::stop_by_user()`; the session is done after a
    /// stop and the next task starts a new session.
    StopTask,
    /// Switch mode for the next task. Mode is fixed per session, so
    /// this ends the current session and rebuilds backends.
    SetMode { mode: Mode },
    /// Answer to a [`SessionEvent::ConsentRequest`] (recipient
    /// disclosure or Drive consent card).
    ConsentAnswer { request_id: String, accepted: bool },
    /// Answer to a [`SessionEvent::ConfirmationRequest`]. No answer
    /// before the countdown expires means deny.
    ConfirmationAnswer { confirm_id: String, approved: bool },
    /// End the session thread (app shutdown). Releases held input and
    /// stops a brain Parwaz started.
    Shutdown,
}

/// Events the session thread sends back to the GUI shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEvent {
    /// Session lifecycle / buddy state change.
    Status { state: SessionState },
    /// One line for the activity log / history diagnostics. Never
    /// contains window titles, screen content, keys, or tokens.
    LogLine { level: LogLevel, message: String },
    /// The GUI must show a consent card and reply with
    /// [`GuiCommand::ConsentAnswer`]. No answer = no sharing.
    ConsentRequest { request_id: String, summary: String },
    /// The GUI must show a confirmation card and reply with
    /// [`GuiCommand::ConfirmationAnswer`] within `countdown_s`
    /// seconds; timeout denies.
    ConfirmationRequest {
        confirm_id: String,
        summary: String,
        countdown_s: u32,
    },
    /// The brain said something (chat bubble / buddy speech).
    Say { text: String },
    /// Task finished successfully.
    TaskDone { task_id: String, summary: String },
    /// Task failed, was refused, or was stopped. `task_id` is `None`
    /// for failures before a task existed (e.g. missing provider key).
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

/// Parse a mode string as stored in settings / sent by the UI
/// (`"dry-run"`, `"background"`, `"drive"`, `"guide"`).
pub fn mode_from_str(s: &str) -> Option<Mode> {
    Mode::parse(s)
}

/// The settings/UI string for a mode; inverse of [`mode_from_str`].
pub fn mode_as_str(mode: Mode) -> &'static str {
    mode.as_str()
}

/// Handle to the dedicated session thread, held by the GUI shell.
///
/// Phase 0: [`SessionHandle::spawn_stub`] runs a placeholder thread
/// that speaks the channel protocol but does not start a brain, a
/// `Client`, or any OS backend — `StartTask` is answered with
/// [`SessionEvent::TaskFailed`] saying so. Phase 1 replaces the stub
/// body with the real loop (brain spawn, `Client<WsTransport>`,
/// backends, monitor, consent gate — all owned by that thread, see
/// the crate docs) without changing this handle's shape.
pub struct SessionHandle {
    cmd_tx: Sender<GuiCommand>,
    event_rx: Receiver<SessionEvent>,
    join: Option<JoinHandle<()>>,
}

impl SessionHandle {
    /// Spawn the Phase 0 stub session thread.
    pub fn spawn_stub() -> SessionHandle {
        let (cmd_tx, cmd_rx) = channel::<GuiCommand>();
        let (event_tx, event_rx) = channel::<SessionEvent>();
        let join = std::thread::Builder::new()
            .name("parwaz-session".into())
            .spawn(move || stub_loop(cmd_rx, event_tx))
            .expect("spawn parwaz-session thread");
        SessionHandle {
            cmd_tx,
            event_rx,
            join: Some(join),
        }
    }

    /// Send a command to the session thread. Errors if the thread is gone.
    pub fn send(&self, cmd: GuiCommand) -> Result<(), String> {
        self.cmd_tx
            .send(cmd)
            .map_err(|_| "session thread is not running".to_string())
    }

    /// Wait up to `timeout` for the next event; `None` on timeout or
    /// if the session thread has exited.
    pub fn recv_event_timeout(&self, timeout: Duration) -> Option<SessionEvent> {
        self.event_rx.recv_timeout(timeout).ok()
    }

    /// Ask the session thread to shut down and wait for it to exit.
    pub fn shutdown(mut self) {
        let _ = self.cmd_tx.send(GuiCommand::Shutdown);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

/// Placeholder loop proving the channel shape. Replaced in Phase 1.
fn stub_loop(cmd_rx: Receiver<GuiCommand>, event_tx: Sender<SessionEvent>) {
    let _ = event_tx.send(SessionEvent::Status {
        state: SessionState::Idle,
    });
    while let Ok(cmd) = cmd_rx.recv() {
        match cmd {
            GuiCommand::StartTask { task_id, .. } => {
                let _ = event_tx.send(SessionEvent::TaskFailed {
                    task_id: Some(task_id),
                    reason: "session loop not implemented yet (Phase 1)".into(),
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
            GuiCommand::ConsentAnswer { request_id, accepted } => {
                let _ = event_tx.send(SessionEvent::LogLine {
                    level: LogLevel::Info,
                    message: format!("consent {request_id}: accepted={accepted}"),
                });
            }
            GuiCommand::ConfirmationAnswer {
                confirm_id,
                approved,
            } => {
                let _ = event_tx.send(SessionEvent::LogLine {
                    level: LogLevel::Info,
                    message: format!("confirmation {confirm_id}: approved={approved}"),
                });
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
        // The safe default posts nothing.
        assert!(Mode::default().posts_nothing());
    }

    #[test]
    fn parwaz_name_needs_explicit_platform() {
        // The gotcha this crate documents: our own client name does not
        // imply a platform, so Phase 1 must set it explicitly.
        assert_eq!(freefall_protocol::platform_of(PARWAZ_CLIENT_NAME), None);
        assert_eq!(PARWAZ_PLATFORM, "windows");
    }

    #[test]
    fn stub_channel_round_trip() {
        let handle = SessionHandle::spawn_stub();
        // Initial status.
        assert_eq!(
            handle.recv_event_timeout(Duration::from_secs(5)),
            Some(SessionEvent::Status {
                state: SessionState::Idle
            })
        );
        // SetMode -> log line + idle status.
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
        // StartTask -> honest Phase 0 failure, not a fake success.
        handle
            .send(GuiCommand::StartTask {
                task_id: "t1".into(),
                text: "open notepad".into(),
                mode: Mode::DryRun,
                drive_consent: false,
            })
            .unwrap();
        match handle.recv_event_timeout(Duration::from_secs(5)) {
            Some(SessionEvent::TaskFailed {
                task_id: Some(id),
                reason,
            }) => {
                assert_eq!(id, "t1");
                assert!(reason.contains("Phase 1"), "reason: {reason}");
            }
            other => panic!("expected TaskFailed, got {other:?}"),
        }
        handle.shutdown();
    }
}
