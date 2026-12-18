//! The session thread engine: owns the brain child process, builds a
//! `Client<WsTransport>` per task (mode is fixed per session), runs the
//! consent gate before the first frame, pumps brain events to the GUI,
//! and handles stop / confirmation / settings commands while a task
//! runs. Contract: `~/workspace/parwaz/PHASE1-CONTRACT.md`.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use freefall_client_core::backend::Backends;
use freefall_client_core::consent::Gate;
use freefall_client_core::privacy::CaptureScope;
use freefall_client_core::protocol::{BrainEvent, Mode, Speaker};
use freefall_client_core::safety::ConfirmPolicy;
use freefall_client_core::transport::{Transport, WsTransport};
use freefall_client_core::{
    BrainSpawnEnv, CaptureOutcome, Client, ClientConfig, LivePhase, disclosure, fakes, owner,
};
use freefall_windows::brain as brain_spawn;

use crate::fastpath::{self, FastAction, FastPathExecutor};
use crate::live::{FramePacer, LiveTracker};
use crate::{
    ConfirmMode, ConsentKind, GuiCommand, LiveRole, LiveState, LogLevel, LogSource,
    PARWAZ_CLIENT_NAME, PARWAZ_PLATFORM, SessionEvent, SessionState, TaskSource, log_line,
};

/// Settings the shell pushes in (Lane J). `env` holds key env vars
/// from Windows Credential Manager — values are secrets: Debug is
/// redacted, and the engine never logs them.
#[derive(Clone, PartialEq, Eq)]
pub struct SettingsSnapshot {
    /// e.g. "gemini:gemini-3.5-flash-lite" → `FREEFALL_PROVIDER`.
    pub provider_spec: Option<String>,
    /// e.g. "gemini:gemini-3.5-flash-lite" → `FREEFALL_STT`. Always
    /// set this: the brain default is OpenAI STT.
    pub stt_spec: Option<String>,
    pub confirm_mode: ConfirmMode,
    pub fast_path_enabled: bool,
    /// Fallback provider companies the user approved on the consent
    /// card (consent keys, e.g. "groq", "openrouter:google"). Empty =
    /// no fallback may ever receive the screen. Injected as
    /// `FREEFALL_PROVIDER_FALLBACK_CONSENT` (always set, so an empty
    /// approval explicitly overrides any config-file consent).
    pub fallback_consent: Vec<String>,
    /// Spoken-replies spec, e.g. "sapi" when Settings enables voice.
    /// `None` injects `FREEFALL_TTS=off` explicitly.
    pub tts_spec: Option<String>,
    /// Key envs, e.g. ("GEMINI_API_KEY", …). Injected into the brain
    /// child process only.
    pub env: Vec<(String, String)>,
}

impl Default for SettingsSnapshot {
    fn default() -> Self {
        SettingsSnapshot {
            provider_spec: None,
            stt_spec: None,
            confirm_mode: ConfirmMode::Ask,
            fast_path_enabled: true,
            fallback_consent: Vec::new(),
            tts_spec: None,
            env: Vec::new(),
        }
    }
}

impl std::fmt::Debug for SettingsSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SettingsSnapshot")
            .field("provider_spec", &self.provider_spec)
            .field("stt_spec", &self.stt_spec)
            .field("confirm_mode", &self.confirm_mode)
            .field("fast_path_enabled", &self.fast_path_enabled)
            .field("fallback_consent", &self.fallback_consent)
            .field("tts_spec", &self.tts_spec)
            .field(
                "env_keys",
                &self.env.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl SettingsSnapshot {
    /// Env for the brain child: key envs plus the named provider/STT/
    /// TTS specs and fallback consent (brain config reads
    /// `FREEFALL_<FIELD>`, config.py; a spec named via env counts as
    /// user-named for `--only-named-hosted`). STT/TTS/consent are
    /// always set explicitly — `off`/empty — so a config-file value
    /// can never silently route voice or screenshots somewhere the
    /// Settings UI did not choose.
    fn brain_env(&self) -> Vec<(String, String)> {
        let mut env = self.env.clone();
        if let Some(p) = &self.provider_spec {
            env.push(("FREEFALL_PROVIDER".into(), p.clone()));
        }
        env.push((
            "FREEFALL_STT".into(),
            self.stt_spec.clone().unwrap_or_else(|| "off".into()),
        ));
        env.push((
            "FREEFALL_TTS".into(),
            self.tts_spec.clone().unwrap_or_else(|| "off".into()),
        ));
        env.push((
            "FREEFALL_PROVIDER_FALLBACK_CONSENT".into(),
            self.fallback_consent.join(","),
        ));
        env
    }

    fn brain_relevant_change(&self, other: &SettingsSnapshot) -> bool {
        self.provider_spec != other.provider_spec
            || self.stt_spec != other.stt_spec
            || self.tts_spec != other.tts_spec
            || self.fallback_consent != other.fallback_consent
            || self.env != other.env
    }
}

/// Everything lib.rs must supply to spawn the engine.
pub struct SessionConfig {
    /// Asked brain URL (loopback). The engine may move to the next
    /// free port when another program holds this one.
    pub brain_url: String,
    /// This exe's path, for bundled-brain discovery
    /// (`<install>\bin\<exe>` → `<install>\brain\python\python.exe`).
    pub exe_path: PathBuf,
    /// Explicit bundled Python (Tauri resource dir). Preferred: with
    /// it the engine starts its own brain and injects settings env.
    pub brain_python: Option<PathBuf>,
    /// Explicit brain config file (`--config <path>`, fully trusted).
    /// lib.rs passes the Parwaz config.toml from settings_bridge and
    /// ensures it exists before spawn. `None` = brain default search.
    pub brain_config_path: Option<PathBuf>,
    /// Parwaz-owned recipient-consent file (app-data). `None` =
    /// ask every time, remember nothing.
    pub consent_path: Option<PathBuf>,
    pub settings: SettingsSnapshot,
    /// Dev/demo only: fake capture/input, labelled in every task log.
    /// Never true in a shipped build.
    pub use_fake_backends: bool,
    /// Lane H executor injected by lib.rs. `None` = brain planning
    /// for everything (slower, still works where core supports it).
    pub fast_path: Option<FastPathExecutor>,
    /// Hard cap per brain-planned task.
    pub task_timeout: Duration,
}

impl SessionConfig {
    pub fn new(exe_path: PathBuf) -> Self {
        SessionConfig {
            brain_url: freefall_protocol::DEFAULT_BRAIN_URL.into(),
            exe_path,
            brain_python: None,
            brain_config_path: None,
            consent_path: None,
            settings: SettingsSnapshot::default(),
            use_fake_backends: false,
            fast_path: None,
            task_timeout: Duration::from_secs(180),
        }
    }
}

struct BrainHandle {
    started: Option<brain_spawn::StartedBrain>,
    url: String,
    owner_token: Option<String>,
}

type CmdRx = Arc<Mutex<Receiver<GuiCommand>>>;
type AnswerRx = Arc<Mutex<Receiver<(String, bool)>>>;

struct Engine {
    cfg: SessionConfig,
    settings: SettingsSnapshot,
    sink: Box<dyn FnMut(SessionEvent) + Send>,
    cmd_rx: CmdRx,
    consent_rx: AnswerRx,
    confirm_rx: AnswerRx,
    buffered: VecDeque<GuiCommand>,
    brain: Option<BrainHandle>,
    brain_dirty: bool,
    /// cmd_id -> command verb (kind only, never the line: it can
    /// carry typed text), so results log kind + result.
    command_kinds: std::collections::HashMap<String, String>,
    /// Brain `note:` lines already forwarded, so re-polling the
    /// spawner's captured output never repeats one.
    brain_notes_forwarded: usize,
    consent_seq: u64,
    shutdown_requested: bool,
    #[cfg(windows)]
    win_inited: bool,
    #[cfg(windows)]
    monitor: Option<std::rc::Rc<std::cell::RefCell<freefall_windows::win::monitor::Monitor>>>,
}

pub fn run(
    cfg: SessionConfig,
    cmd_rx: Receiver<GuiCommand>,
    consent_rx: Receiver<(String, bool)>,
    confirm_rx: Receiver<(String, bool)>,
    sink: Box<dyn FnMut(SessionEvent) + Send>,
) {
    let settings = cfg.settings.clone();
    let mut engine = Engine {
        cfg,
        settings,
        sink,
        cmd_rx: Arc::new(Mutex::new(cmd_rx)),
        consent_rx: Arc::new(Mutex::new(consent_rx)),
        confirm_rx: Arc::new(Mutex::new(confirm_rx)),
        buffered: VecDeque::new(),
        brain: None,
        brain_dirty: true,
        command_kinds: std::collections::HashMap::new(),
        brain_notes_forwarded: 0,
        consent_seq: 0,
        shutdown_requested: false,
        #[cfg(windows)]
        win_inited: false,
        #[cfg(windows)]
        monitor: None,
    };
    engine.emit(SessionEvent::Status {
        state: SessionState::Idle,
    });
    engine.log(LogSource::Session, LogLevel::Info, "session started");
    engine.main_loop();
    if engine.brain.as_ref().is_some_and(|b| b.started.is_some()) {
        // Dropping the handle stops it; StartedBrain exposes no
        // exit code on a clean stop, so none is claimed here.
        engine.log(
            LogSource::Brain,
            LogLevel::Info,
            "brain stopping (session shutdown)",
        );
    }
    // Dropping the brain handle stops a brain we started.
    engine.brain = None;
    engine.emit(SessionEvent::Status {
        state: SessionState::Stopped,
    });
}

impl Engine {
    fn emit(&mut self, ev: SessionEvent) {
        (self.sink)(ev);
    }
    /// One host-log line (see the crate logging contract). The
    /// message is sanitized by `log_line`; callers still log
    /// kinds/results/ids only — no task text, summaries, or keys.
    fn log(&mut self, source: LogSource, level: LogLevel, message: impl Into<String>) {
        self.emit(log_line(level, source, message));
    }

    fn task_done(&mut self, task_id: String, summary: String) {
        self.log(
            LogSource::Session,
            LogLevel::Info,
            format!("task finished id={task_id} result=done"),
        );
        self.emit(SessionEvent::TaskDone { task_id, summary });
    }

    /// `result` is a short machine tag for the log (stopped,
    /// timeout, brain_error, …); the human `reason` goes only to
    /// the UI event, never the log (it can quote provider text).
    fn task_failed(&mut self, task_id: Option<String>, reason: String, result: &str) {
        self.log(
            LogSource::Session,
            LogLevel::Warn,
            format!(
                "task failed id={} result={result}",
                task_id.as_deref().unwrap_or("none")
            ),
        );
        self.emit(SessionEvent::TaskFailed { task_id, reason });
    }

    fn next_cmd(&mut self) -> Option<GuiCommand> {
        if let Some(cmd) = self.buffered.pop_front() {
            return Some(cmd);
        }
        match self.cmd_rx.lock().ok()?.recv() {
            Ok(cmd) => Some(cmd),
            Err(_) => None,
        }
    }

    fn try_cmd(&mut self) -> Option<GuiCommand> {
        if let Some(cmd) = self.buffered.pop_front() {
            return Some(cmd);
        }
        self.cmd_rx.lock().ok()?.try_recv().ok()
    }

    fn main_loop(&mut self) {
        while !self.shutdown_requested {
            let Some(cmd) = self.next_cmd() else { break };
            match cmd {
                GuiCommand::StartTask {
                    task_id,
                    text,
                    mode,
                    drive_consent,
                    source,
                    target_app,
                } => self.run_task(task_id, text, mode, drive_consent, source, target_app),
                GuiCommand::StopTask => {
                    self.emit(SessionEvent::Status {
                        state: SessionState::Idle,
                    });
                }
                GuiCommand::SetMode { mode } => {
                    self.log(
                        LogSource::Session,
                        LogLevel::Info,
                        format!("mode set to {}", mode.as_str()),
                    );
                }
                GuiCommand::SettingsSnapshot(snapshot) => self.apply_settings(snapshot),
                GuiCommand::LiveStart {
                    session_id,
                    mode,
                    drive_consent,
                    target_app,
                    provider,
                    speak,
                } => self.run_live(session_id, mode, drive_consent, target_app, provider, speak),
                // No Live session running: stop/interrupt are no-ops and
                // mic chunks are dropped, never buffered.
                GuiCommand::LiveStop
                | GuiCommand::LiveInterrupt
                | GuiCommand::LiveAudioIn { .. } => {}
                GuiCommand::ConsentAnswer { .. } | GuiCommand::ConfirmationAnswer { .. } => {
                    self.log(
                        LogSource::Consent,
                        LogLevel::Warn,
                        "stray consent/confirmation answer ignored",
                    );
                }
                GuiCommand::Shutdown => break,
            }
        }
    }

    fn apply_settings(&mut self, snapshot: SettingsSnapshot) {
        if snapshot.brain_relevant_change(&self.settings) {
            self.brain_dirty = true;
            self.log(
                LogSource::Session,
                LogLevel::Info,
                "settings changed: brain will restart before the next task",
            );
        }
        // Provider vendor only — never the env keys/values.
        self.log(
            LogSource::Provider,
            LogLevel::Info,
            format!(
                "settings applied provider={} confirm={:?} fast_path={}",
                spec_vendor(snapshot.provider_spec.as_deref()),
                snapshot.confirm_mode,
                snapshot.fast_path_enabled
            ),
        );
        self.settings = snapshot;
    }

    // ---- consent -------------------------------------------------

    /// Ask the GUI a consent question and wait. Stop/Shutdown during
    /// the wait refuse the consent; other commands are buffered.
    fn ask_consent(&mut self, kind: ConsentKind, summary: String) -> bool {
        self.consent_seq += 1;
        let request_id = format!("consent-{}", self.consent_seq);
        self.log(
            LogSource::Consent,
            LogLevel::Info,
            format!(
                "consent requested kind={} request={request_id}",
                consent_kind_str(kind)
            ),
        );
        self.emit(SessionEvent::ConsentRequest {
            request_id: request_id.clone(),
            kind,
            summary,
        });
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            if Instant::now() >= deadline {
                self.log(
                    LogSource::Consent,
                    LogLevel::Warn,
                    format!(
                        "consent decision kind={} accepted=false reason=timeout",
                        consent_kind_str(kind)
                    ),
                );
                return false;
            }
            let consent_rx = self.consent_rx.clone();
            if let Ok(rx) = consent_rx.lock() {
                match rx.recv_timeout(Duration::from_millis(50)) {
                    Ok((id, accepted)) if id == request_id => {
                        self.log(
                            LogSource::Consent,
                            LogLevel::Info,
                            format!(
                                "consent decision kind={} accepted={accepted}",
                                consent_kind_str(kind)
                            ),
                        );
                        return accepted;
                    }
                    Ok(_) => continue,
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return false,
                }
            }
            // A Stop/Shutdown while the card is up cancels consent.
            let mut cancel = false;
            while let Some(cmd) = self.try_cmd() {
                match cmd {
                    GuiCommand::StopTask | GuiCommand::LiveStop => cancel = true,
                    GuiCommand::Shutdown => {
                        self.shutdown_requested = true;
                        cancel = true;
                    }
                    // Mic chunks are never buffered for later.
                    GuiCommand::LiveAudioIn { .. } => {}
                    other => self.buffered.push_back(other),
                }
            }
            if cancel {
                self.log(
                    LogSource::Consent,
                    LogLevel::Info,
                    format!(
                        "consent decision kind={} accepted=false reason=cancelled",
                        consent_kind_str(kind)
                    ),
                );
                return false;
            }
        }
    }

    // ---- brain ---------------------------------------------------

    fn ensure_brain(&mut self) -> Result<(), String> {
        if self.brain.is_some() && !self.brain_dirty {
            return Ok(());
        }
        self.brain = None; // stops a brain we started
        let python = self
            .cfg
            .brain_python
            .clone()
            .filter(|p| p.is_file())
            .or_else(|| brain_spawn::bundled_python(&self.cfg.exe_path));
        let handle = match python {
            Some(python) => self.spawn_own_brain(&python)?,
            None => {
                // No bundled brain found: reuse one already listening
                // (unverified) or fail with the connect error later.
                let ensured = brain_spawn::ensure_with_env(
                    &self.cfg.brain_url,
                    &self.cfg.exe_path,
                    brain_spawn::START_WAIT,
                    &self.spawn_env()?,
                )?;
                BrainHandle {
                    started: ensured.started,
                    url: ensured.url,
                    owner_token: ensured.owner_token,
                }
            }
        };
        let own_brain = handle.started.is_some();
        self.brain = Some(handle);
        self.brain_dirty = false;
        self.brain_notes_forwarded = 0;
        self.log(
            LogSource::Brain,
            LogLevel::Info,
            if own_brain {
                "brain spawned and listening"
            } else {
                "brain reused (not started by this session)"
            },
        );
        self.forward_brain_notes();
        Ok(())
    }

    /// Start our own brain with a fresh owner token and the settings
    /// env injected — the only path where keys reach the brain.
    fn spawn_own_brain(&mut self, python: &std::path::Path) -> Result<BrainHandle, String> {
        let asked = freefall_client_core::transport::loopback_addr(&self.cfg.brain_url)?;
        let addr = match owner::place(asked, &|a| owner::listener(a, Duration::from_secs(1)))? {
            owner::Place::Start { addr, moved } => {
                if let Some(note) = moved {
                    self.log(LogSource::Brain, LogLevel::Warn, note);
                }
                addr
            }
            owner::Place::Use(addr) => {
                // Another Freefall/Parwaz brain is serving: settings
                // env cannot be injected into it. Use it unverified
                // and say so; the owner-proof gate still applies if
                // that brain demands one (start() will fail honestly).
                self.log(
                    LogSource::Brain,
                    LogLevel::Warn,
                    "another brain is already running; using it unverified, settings env not injected",
                );
                return Ok(BrainHandle {
                    started: None,
                    url: owner::url(addr),
                    owner_token: None,
                });
            }
        };
        let token = owner::random_hex()?;
        let cmd = brain_spawn::command_with_env(python, addr, &token, &self.spawn_env()?);
        let started = brain_spawn::StartedBrain::start(cmd, addr, brain_spawn::START_WAIT)?;
        Ok(BrainHandle {
            started: Some(started),
            url: owner::url(addr),
            owner_token: Some(token),
        })
    }

    /// Settings env + config path for a brain spawn (Lane G type;
    /// spawner-owned token/exit vars cannot be overridden through it).
    fn spawn_env(&self) -> Result<BrainSpawnEnv, String> {
        BrainSpawnEnv::new(
            self.settings.brain_env(),
            self.cfg.brain_config_path.clone(),
        )
    }

    /// Forward new brain `note:` lines (the only captured brain
    /// output `StartedBrain` exposes today) as brain-source log
    /// lines. Structured `LEVEL source message` stderr lines need
    /// a drain API in crates/windows; see the crate docs.
    fn forward_brain_notes(&mut self) {
        let notes = match self.brain.as_ref().and_then(|b| b.started.as_ref()) {
            Some(started) => started.notes(),
            None => return,
        };
        for note in notes.iter().skip(self.brain_notes_forwarded) {
            self.log(LogSource::Brain, LogLevel::Info, note.clone());
        }
        self.brain_notes_forwarded = notes.len();
    }

    /// If our brain exited on its own, log its exit code (never its
    /// printed output, which can quote provider text) and mark it
    /// for respawn. Returns true when it had exited.
    fn check_brain_exited(&mut self) -> bool {
        let exited = match self.brain.as_mut().and_then(|b| b.started.as_mut()) {
            Some(started) => started.exited(),
            None => None,
        };
        match exited {
            Some(summary) => {
                self.log(
                    LogSource::Brain,
                    LogLevel::Error,
                    format!("brain exited {}", exit_code_tag(&summary)),
                );
                self.brain = None;
                self.brain_dirty = true;
                true
            }
            None => false,
        }
    }

    // ---- task ----------------------------------------------------

    fn run_task(
        &mut self,
        task_id: String,
        text: String,
        mode: Mode,
        drive_consent: bool,
        source: TaskSource,
        target_app: Option<String>,
    ) {
        self.log(
            LogSource::Session,
            LogLevel::Info,
            format!(
                "task started id={task_id} mode={} input={}",
                mode.as_str(),
                task_source_str(source)
            ),
        );
        self.command_kinds.clear();
        self.emit(SessionEvent::Status {
            state: SessionState::Starting,
        });
        // Fast path first: sub-second local action, no brain, no
        // screen sharing. Only in acting modes; dry-run/guide plan.
        if self.settings.fast_path_enabled
            && let Some(action) = fastpath::parse(&text)
        {
            if mode.posts_nothing() {
                self.emit(SessionEvent::Step {
                    task_id: task_id.clone(),
                    text: format!(
                        "Would: {} ({} mode, nothing done)",
                        action.step_text(),
                        mode.as_str()
                    ),
                });
                self.log(
                    LogSource::FastPath,
                    LogLevel::Info,
                    format!("fastpath command kind={} result=planned", action.kind()),
                );
                self.task_done(task_id, "planned only".into());
                self.emit(SessionEvent::Status {
                    state: SessionState::Idle,
                });
                return;
            }
            if self.cfg.fast_path.is_some() {
                if self.run_fast_path(&task_id, &action) {
                    self.emit(SessionEvent::Status {
                        state: SessionState::Idle,
                    });
                    return;
                }
                // Executor failed: fall through to brain planning.
            }
        }
        if mode == Mode::Background && target_app.is_none() {
            self.fail(&task_id, "Background mode needs a target app first");
            return;
        }
        let mut drive_consent = drive_consent;
        if mode == Mode::Drive && !drive_consent {
            drive_consent = self.ask_consent(
                ConsentKind::Drive,
                "Parwaz will move your mouse and type on this computer for this task. \
                 Press Esc twice or Stop to take back control."
                    .into(),
            );
            if !drive_consent {
                self.fail(&task_id, "Drive consent refused: nothing was done");
                return;
            }
        }
        if let Err(e) = self.ensure_brain() {
            self.log(
                LogSource::Brain,
                LogLevel::Error,
                format!("brain spawn failed {}", exit_code_tag(&e)),
            );
            self.fail(&task_id, &format!("brain did not start: {e}"));
            return;
        }
        let (backends, scope) = match self.build_backends(mode, target_app.as_deref()) {
            Ok(pair) => pair,
            Err(e) => {
                self.fail(&task_id, &e);
                return;
            }
        };
        let brain = self.brain.as_ref().expect("ensured above");
        let mut client_cfg = ClientConfig::new(PARWAZ_CLIENT_NAME);
        client_cfg.platform = Some(PARWAZ_PLATFORM.into());
        client_cfg.mode = mode;
        client_cfg.scope = scope;
        client_cfg.drive_consent = drive_consent;
        client_cfg.confirm = match self.settings.confirm_mode {
            ConfirmMode::Deny => ConfirmPolicy::Deny,
            // Lane G: Ask parks the request in core until the card
            // answers via reply_confirm; expiry/stop deny in core.
            ConfirmMode::Ask => ConfirmPolicy::Ask,
            ConfirmMode::Approve => ConfirmPolicy::Approve,
        };
        client_cfg.owner_token = brain.owner_token.clone();
        let transport = match WsTransport::connect(&brain.url, Duration::from_secs(5)) {
            Ok(t) => t,
            Err(e) => {
                let hint = if brain.started.is_none() {
                    format!(" {}", brain_spawn::START_HINT)
                } else {
                    String::new()
                };
                self.fail(&task_id, &format!("cannot reach the brain: {e}{hint}"));
                return;
            }
        };
        let mut client = Client::new(client_cfg, transport, backends);
        self.wire_monitor(&mut client);
        self.drive_client(&mut client, &task_id, &text);
        let _ = client.release_input();
        self.emit(SessionEvent::Status {
            state: SessionState::Idle,
        });
    }

    fn fail(&mut self, task_id: &str, reason: &str) {
        self.task_failed(Some(task_id.to_string()), reason.to_string(), "failed");
        self.emit(SessionEvent::Status {
            state: SessionState::Idle,
        });
    }

    // ---- Live mode ------------------------------------------------

    fn emit_live_status(
        &mut self,
        session_id: &str,
        tracker: &mut LiveTracker,
        state: LiveState,
        provider: Option<String>,
        fps: Option<f64>,
        audio_rate: Option<u32>,
        error: Option<String>,
    ) {
        if tracker.set(state, provider, fps, audio_rate) || error.is_some() {
            self.emit(SessionEvent::LiveStatus {
                session_id: session_id.to_string(),
                state: tracker.state,
                provider: tracker.provider.clone(),
                fps: tracker.fps,
                audio_rate: tracker.audio_rate,
                error,
            });
        }
    }

    fn fail_live(
        &mut self,
        session_id: &str,
        tracker: &mut LiveTracker,
        reason: String,
        result: &str,
    ) {
        self.log(
            LogSource::Voice,
            LogLevel::Warn,
            format!("live failed id={session_id} result={result}"),
        );
        self.emit_live_status(
            session_id,
            tracker,
            LiveState::Failed,
            None,
            None,
            None,
            Some(reason),
        );
        self.emit(SessionEvent::Status {
            state: SessionState::Idle,
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn run_live(
        &mut self,
        session_id: String,
        mode: Mode,
        drive_consent: bool,
        target_app: Option<String>,
        provider: Option<String>,
        speak: bool,
    ) {
        self.log(
            LogSource::Voice,
            LogLevel::Info,
            format!(
                "live started id={session_id} mode={} provider={} speak={speak}",
                mode.as_str(),
                spec_vendor(provider.as_deref())
            ),
        );
        self.command_kinds.clear();
        let mut tracker = LiveTracker::default();
        self.emit_live_status(
            &session_id,
            &mut tracker,
            LiveState::Starting,
            None,
            None,
            None,
            None,
        );
        self.emit(SessionEvent::Status {
            state: SessionState::Starting,
        });
        if mode == Mode::Background && target_app.is_none() {
            self.fail_live(
                &session_id,
                &mut tracker,
                "Background mode needs a target app first".into(),
                "no_target",
            );
            return;
        }
        let mut drive_consent = drive_consent;
        if mode == Mode::Drive && !drive_consent {
            drive_consent = self.ask_consent(
                ConsentKind::Drive,
                "Parwaz will move your mouse and type on this computer during Live mode. \
                 Press Esc twice or Stop to take back control."
                    .into(),
            );
            if !drive_consent {
                self.fail_live(
                    &session_id,
                    &mut tracker,
                    "Drive consent refused: Live did not start".into(),
                    "consent_refused",
                );
                return;
            }
        }
        if let Err(e) = self.ensure_brain() {
            self.log(
                LogSource::Brain,
                LogLevel::Error,
                format!("brain spawn failed {}", exit_code_tag(&e)),
            );
            self.fail_live(
                &session_id,
                &mut tracker,
                format!("brain did not start: {e}"),
                "brain_spawn",
            );
            return;
        }
        let (backends, scope) = match self.build_backends(mode, target_app.as_deref()) {
            Ok(pair) => pair,
            Err(e) => {
                self.fail_live(&session_id, &mut tracker, e, "backends");
                return;
            }
        };
        let brain = self.brain.as_ref().expect("ensured above");
        let mut client_cfg = ClientConfig::new(PARWAZ_CLIENT_NAME);
        client_cfg.platform = Some(PARWAZ_PLATFORM.into());
        client_cfg.mode = mode;
        client_cfg.scope = scope;
        client_cfg.drive_consent = drive_consent;
        client_cfg.confirm = match self.settings.confirm_mode {
            ConfirmMode::Deny => ConfirmPolicy::Deny,
            ConfirmMode::Ask => ConfirmPolicy::Ask,
            ConfirmMode::Approve => ConfirmPolicy::Approve,
        };
        client_cfg.owner_token = brain.owner_token.clone();
        client_cfg.declare_live = true;
        let transport = match WsTransport::connect(&brain.url, Duration::from_secs(5)) {
            Ok(t) => t,
            Err(e) => {
                let hint = if brain.started.is_none() {
                    format!(" {}", brain_spawn::START_HINT)
                } else {
                    String::new()
                };
                self.fail_live(
                    &session_id,
                    &mut tracker,
                    format!("cannot reach the brain: {e}{hint}"),
                    "connect",
                );
                return;
            }
        };
        let mut client = Client::new(client_cfg, transport, backends);
        self.wire_monitor(&mut client);
        self.drive_live_client(
            &mut client,
            &session_id,
            provider.as_deref(),
            speak,
            &mut tracker,
        );
        let _ = client.release_input();
        self.emit(SessionEvent::Status {
            state: SessionState::Idle,
        });
    }

    /// Start the session, consent (including the Live recipient), send
    /// `live.start`, pump until Live ends. Generic over transport so
    /// tests drive it with `mem_pair`.
    fn drive_live_client<T: Transport>(
        &mut self,
        client: &mut Client<T>,
        session_id: &str,
        provider: Option<&str>,
        speak: bool,
        tracker: &mut LiveTracker,
    ) {
        let created = match client.start(Duration::from_secs(5)) {
            Ok(c) => c,
            Err(e) => {
                self.fail_live(session_id, tracker, e, "session_start");
                return;
            }
        };
        let mut recipients = self.announce_brain(client, &created);
        // Live streams mic + screen to the live provider, which
        // session.created does not name. A named spec joins the
        // remembered recipient gate; an unnamed one (brain-configured)
        // asks every time, since consent cannot name who receives it.
        match provider {
            Some(spec) => {
                if let Some(extra) = disclosure::live_recipient(spec, &disclosure::env_base_url)
                    && !recipients.contains(&extra)
                {
                    recipients.push(extra);
                }
                if let Err(e) = self.check_recipient_consent(&recipients) {
                    self.fail_live(session_id, tracker, e, "consent_refused");
                    return;
                }
            }
            None => {
                let summary = format!(
                    "Live mode streams your microphone and screen to the live model \
                     provider configured in the brain, and {} also receive screen, \
                     text or audio. Start Live?",
                    if recipients.is_empty() {
                        "no other hosted service".to_string()
                    } else {
                        recipients.join(", ")
                    }
                );
                if !self.ask_consent(ConsentKind::RecipientDisclosure, summary) {
                    self.fail_live(
                        session_id,
                        tracker,
                        "no microphone or screen sent: you did not accept".into(),
                        "consent_refused",
                    );
                    return;
                }
            }
        }
        match client.capture_once() {
            Ok(true) => {}
            Ok(false) => self.log(
                LogSource::Session,
                LogLevel::Warn,
                "first capture sent no frame",
            ),
            Err(e) => {
                self.fail_live(
                    session_id,
                    tracker,
                    format!("capture failed: {e}"),
                    "capture",
                );
                return;
            }
        }
        self.drain_client_log(client);
        if let Err(e) = client.live_start(provider, speak) {
            self.fail_live(
                session_id,
                tracker,
                format!("could not start Live: {e}"),
                "live_start",
            );
            return;
        }
        self.emit(SessionEvent::Status {
            state: SessionState::Live {
                session_id: session_id.to_string(),
            },
        });
        self.pump_live(client, session_id, tracker);
    }

    fn pump_live<T: Transport>(
        &mut self,
        client: &mut Client<T>,
        session_id: &str,
        tracker: &mut LiveTracker,
    ) {
        let mut pacer = FramePacer::new();
        pacer.force_next();
        // Agent voice muted after LiveInterrupt until its next turn.
        let mut voice_muted = false;
        let mut dropped_audio: u64 = 0;
        // Set when the user asked to stop: wait briefly for the brain's
        // live.state off, then end regardless.
        let mut stop_deadline: Option<Instant> = None;
        loop {
            while let Some(cmd) = self.try_cmd() {
                match cmd {
                    GuiCommand::LiveAudioIn { pcm } => {
                        if client.send_audio(&pcm).is_err() {
                            dropped_audio += 1;
                            if dropped_audio == 1 || dropped_audio % 500 == 0 {
                                self.log(
                                    LogSource::Voice,
                                    LogLevel::Debug,
                                    format!(
                                        "live audio dropped chunks={dropped_audio} (live not on)"
                                    ),
                                );
                            }
                        }
                    }
                    GuiCommand::LiveInterrupt => {
                        voice_muted = true;
                        pacer.force_next();
                        let _ = client.take_voice_out();
                        match client.interrupt_by_user() {
                            Ok(()) => self.log(
                                LogSource::Voice,
                                LogLevel::Info,
                                "live interrupted by user",
                            ),
                            Err(e) => {
                                let _ = &e;
                                self.log(LogSource::Voice, LogLevel::Warn, "live interrupt failed");
                            }
                        }
                        self.emit(SessionEvent::LiveActivity {
                            session_id: session_id.to_string(),
                            who: LiveRole::Agent,
                            active: false,
                            interrupted: true,
                        });
                        if tracker.state == LiveState::AgentSpeaking {
                            self.emit_live_status(
                                session_id,
                                tracker,
                                LiveState::Listening,
                                None,
                                None,
                                None,
                                None,
                            );
                        }
                    }
                    GuiCommand::LiveStop | GuiCommand::StopTask => {
                        if stop_deadline.is_none() {
                            self.log(LogSource::Voice, LogLevel::Info, "live stopping (user)");
                            self.emit_live_status(
                                session_id,
                                tracker,
                                LiveState::Stopping,
                                None,
                                None,
                                None,
                                None,
                            );
                            let _ = client.live_stop();
                            stop_deadline = Some(Instant::now() + Duration::from_secs(2));
                        }
                    }
                    GuiCommand::Shutdown => {
                        self.shutdown_requested = true;
                        stop_client(client);
                        self.emit_live_status(
                            session_id,
                            tracker,
                            LiveState::Off,
                            None,
                            None,
                            None,
                            None,
                        );
                        return;
                    }
                    GuiCommand::SettingsSnapshot(snapshot) => self.apply_settings(snapshot),
                    GuiCommand::StartTask { task_id: other, .. } => {
                        self.task_failed(
                            Some(other),
                            "Live mode is on; stop Live first".into(),
                            "busy",
                        );
                    }
                    GuiCommand::LiveStart {
                        session_id: other, ..
                    } => {
                        self.emit(SessionEvent::LiveStatus {
                            session_id: other,
                            state: LiveState::Failed,
                            provider: None,
                            fps: None,
                            audio_rate: None,
                            error: Some("Live mode is already on".into()),
                        });
                    }
                    GuiCommand::SetMode { mode } => {
                        self.log(
                            LogSource::Session,
                            LogLevel::Info,
                            format!("mode set to {} (applies after Live)", mode.as_str()),
                        );
                    }
                    GuiCommand::ConsentAnswer { .. } | GuiCommand::ConfirmationAnswer { .. } => {
                        self.log(LogSource::Consent, LogLevel::Warn, "stray answer ignored");
                    }
                }
            }
            // Risky Live actions confirm through the same card as tasks:
            // core parks the request, the answer returns via reply_confirm,
            // countdown expiry / stop deny in core.
            self.drain_confirm_answers(client);
            if self.check_brain_exited() {
                self.fail_live(
                    session_id,
                    tracker,
                    "the brain exited during Live".into(),
                    "brain_exited",
                );
                return;
            }
            match client.poll_user() {
                Ok(_) if client.stopped() => {
                    self.log(LogSource::Voice, LogLevel::Info, "live stopped (Esc twice)");
                    self.emit_live_status(
                        session_id,
                        tracker,
                        LiveState::Off,
                        None,
                        None,
                        None,
                        Some("Stopped by you (Esc twice)".into()),
                    );
                    return;
                }
                Ok(_) => {}
                Err(e) => {
                    self.fail_live(session_id, tracker, e, "failed");
                    return;
                }
            }
            match client.pump(Duration::from_millis(20)) {
                Ok(Some(event)) => {
                    if self.handle_live_event(
                        event,
                        client,
                        session_id,
                        tracker,
                        &mut pacer,
                        &mut voice_muted,
                    ) {
                        return;
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    if stop_deadline.is_some() {
                        self.emit_live_status(
                            session_id,
                            tracker,
                            LiveState::Off,
                            None,
                            None,
                            None,
                            None,
                        );
                    } else {
                        self.fail_live(session_id, tracker, e, "failed");
                    }
                    return;
                }
            }
            if client.stopped() {
                self.emit_live_status(
                    session_id,
                    tracker,
                    LiveState::Off,
                    None,
                    None,
                    None,
                    Some("Stopped by you (Esc twice)".into()),
                );
                return;
            }
            // Agent voice out, in order, unless muted by an interrupt.
            let rate = client.live_audio_rate();
            for pcm in client.take_voice_out() {
                if !voice_muted && stop_deadline.is_none() {
                    self.emit(SessionEvent::LiveAudioOut {
                        session_id: session_id.to_string(),
                        pcm,
                        sample_rate: rate,
                    });
                }
            }
            self.drain_client_log(client);
            if stop_deadline.is_some_and(|d| Instant::now() >= d) {
                self.log(
                    LogSource::Voice,
                    LogLevel::Warn,
                    "live stop not confirmed by brain; ending anyway",
                );
                self.emit_live_status(session_id, tracker, LiveState::Off, None, None, None, None);
                return;
            }
            let now = Instant::now();
            if stop_deadline.is_none()
                && client.live_phase() == LivePhase::On
                && pacer.capture_due(now)
            {
                let force = pacer.take_force(now);
                match client.capture_once_if_changed(force) {
                    Ok(outcome) => pacer.note_capture(now, outcome == CaptureOutcome::Sent),
                    Err(_) => {
                        pacer.note_capture(now, false);
                        self.log(LogSource::Session, LogLevel::Warn, "capture failed");
                    }
                }
            }
        }
    }

    /// Returns true when Live has ended.
    fn handle_live_event<T: Transport>(
        &mut self,
        event: BrainEvent,
        client: &mut Client<T>,
        session_id: &str,
        tracker: &mut LiveTracker,
        pacer: &mut FramePacer,
        voice_muted: &mut bool,
    ) -> bool {
        match event {
            BrainEvent::LiveState(state) => {
                if state.on {
                    self.log(
                        LogSource::Voice,
                        LogLevel::Info,
                        format!(
                            "live on provider={} model={}",
                            spec_vendor(state.provider.as_deref()),
                            spec_model(state.provider.as_deref())
                        ),
                    );
                    pacer.force_next();
                    self.emit_live_status(
                        session_id,
                        tracker,
                        LiveState::Listening,
                        state.provider.clone(),
                        state.fps,
                        state.audio_rate,
                        None,
                    );
                    false
                } else if tracker.state == LiveState::Starting {
                    let reason = state
                        .error
                        .clone()
                        .unwrap_or_else(|| "Live mode did not start".into());
                    self.fail_live(session_id, tracker, reason, "refused");
                    true
                } else {
                    self.log(LogSource::Voice, LogLevel::Info, "live off");
                    self.emit_live_status(
                        session_id,
                        tracker,
                        LiveState::Off,
                        state.provider.clone(),
                        None,
                        None,
                        state.error.clone(),
                    );
                    true
                }
            }
            BrainEvent::LiveTranscript(tr) => {
                let role = match tr.role {
                    Speaker::User => LiveRole::User,
                    Speaker::Agent => LiveRole::Agent,
                };
                let is_final = tr.is_final.unwrap_or(false);
                // Transcript text goes to the UI only, never the log.
                self.emit(SessionEvent::LiveTranscript {
                    session_id: session_id.to_string(),
                    role,
                    text: tr.text,
                    is_final,
                });
                if role == LiveRole::Agent && !is_final && tracker.state == LiveState::Listening {
                    self.emit_live_status(
                        session_id,
                        tracker,
                        LiveState::AgentSpeaking,
                        None,
                        None,
                        None,
                        None,
                    );
                }
                false
            }
            BrainEvent::LiveActivity(act) => {
                let who = match act.who {
                    Speaker::User => LiveRole::User,
                    Speaker::Agent => LiveRole::Agent,
                };
                let interrupted = act.interrupted.unwrap_or(false);
                pacer.set_activity(who, act.active);
                if who == LiveRole::Agent && act.active {
                    *voice_muted = false; // a new agent turn may speak
                }
                self.emit(SessionEvent::LiveActivity {
                    session_id: session_id.to_string(),
                    who,
                    active: act.active,
                    interrupted,
                });
                let next = match (who, act.active) {
                    (LiveRole::User, true) => Some(LiveState::UserSpeaking),
                    (LiveRole::Agent, true) => Some(LiveState::AgentSpeaking),
                    (_, false) => Some(LiveState::Listening),
                };
                if let Some(next) = next
                    && matches!(
                        tracker.state,
                        LiveState::Listening | LiveState::UserSpeaking | LiveState::AgentSpeaking
                    )
                {
                    self.emit_live_status(session_id, tracker, next, None, None, None, None);
                }
                false
            }
            BrainEvent::Commands(commands) => {
                pacer.note_commands(Instant::now());
                self.handle_brain_event(BrainEvent::Commands(commands), session_id, true)
            }
            other => {
                let _ = client;
                self.handle_brain_event(other, session_id, true)
            }
        }
    }

    /// Returns true when the fast action completed the task.
    fn run_fast_path(&mut self, task_id: &str, action: &FastAction) -> bool {
        self.emit(SessionEvent::Status {
            state: SessionState::Running {
                task_id: task_id.to_string(),
            },
        });
        self.emit(SessionEvent::Step {
            task_id: task_id.to_string(),
            text: action.step_text(),
        });
        let executor = self.cfg.fast_path.as_mut().expect("checked by caller");
        match executor(action) {
            Ok(outcome) => {
                self.log(
                    LogSource::FastPath,
                    LogLevel::Info,
                    format!("fastpath command kind={} result=ok", action.kind()),
                );
                if outcome.target_point.is_some() || outcome.target_label.is_some() {
                    self.emit(SessionEvent::BuddyTarget {
                        label: outcome
                            .target_label
                            .clone()
                            .unwrap_or_else(|| action.step_text()),
                        point: outcome.target_point,
                    });
                }
                self.task_done(task_id.to_string(), outcome.summary);
                true
            }
            Err(e) => {
                // Error text can name the app the user asked for;
                // the log keeps kind + result only.
                let _ = &e;
                self.log(
                    LogSource::FastPath,
                    LogLevel::Warn,
                    format!(
                        "fastpath command kind={} result=failed; asking the brain instead",
                        action.kind()
                    ),
                );
                false
            }
        }
    }

    fn build_backends(
        &mut self,
        mode: Mode,
        target_app: Option<&str>,
    ) -> Result<(Backends, CaptureScope), String> {
        if self.cfg.use_fake_backends {
            self.log(
                LogSource::Session,
                LogLevel::Warn,
                "fake backends: fixture screen, nothing real is captured or clicked",
            );
            let (backends, _handles) = fakes::backends(None);
            return Ok((backends, CaptureScope::FullScreen { display: 1 }));
        }
        #[cfg(windows)]
        {
            if !self.win_inited {
                freefall_windows::win::init()?;
                self.win_inited = true;
            }
            let target = target_app
                .map(freefall_windows::win::find_target)
                .transpose()?;
            let backends = freefall_windows::win::backends(target, mode == Mode::Background)?;
            let scope = match (target, target_app) {
                (Some(binding), Some(name)) => CaptureScope::Private {
                    display: freefall_client_core::privacy::private_display(
                        binding,
                        &backends.capture.displays(),
                        &backends.capture.windows(),
                    )
                    .unwrap_or(1),
                    binding,
                    name: name.to_string(),
                },
                _ => CaptureScope::FullScreen { display: 1 },
            };
            Ok((backends, scope))
        }
        #[cfg(not(windows))]
        {
            let _ = (mode, target_app);
            Err("real capture/input backends run on Windows only; \
                 enable fake backends for development"
                .into())
        }
    }

    fn wire_monitor<T: Transport>(&mut self, client: &mut Client<T>) {
        #[cfg(windows)]
        {
            if self.cfg.use_fake_backends {
                return;
            }
            if self.monitor.is_none() {
                match freefall_windows::win::monitor::Monitor::start() {
                    Ok(m) => {
                        self.monitor = Some(std::rc::Rc::new(std::cell::RefCell::new(m)));
                    }
                    Err(e) => {
                        let _ = &e;
                        self.log(
                            LogSource::Session,
                            LogLevel::Error,
                            "user-input monitor failed to start",
                        );
                        return;
                    }
                }
            }
            if let Some(monitor) = self.monitor.clone() {
                client.set_user_monitor(Box::new(move || monitor.borrow().drain()));
            }
        }
        #[cfg(not(windows))]
        {
            let _ = client;
        }
    }

    /// BrainReady event + provider/STT/disclosure logs; returns the
    /// recipient list consent must cover. Provider/STT names + models
    /// only, never keys.
    fn announce_brain<T: Transport>(
        &mut self,
        client: &Client<T>,
        created: &freefall_client_core::protocol::SessionCreated,
    ) -> Vec<String> {
        let verified = client.cfg.owner_token.is_some();
        self.emit(SessionEvent::BrainReady {
            provider: created.provider.clone(),
            stt: created.stt.clone(),
            verified,
        });
        if !verified {
            self.log(
                LogSource::Brain,
                LogLevel::Warn,
                "brain not verified: this launch did not start it",
            );
        }
        // Provider/STT names + models only, never keys.
        self.log(
            LogSource::Provider,
            LogLevel::Info,
            format!(
                "brain session ready provider={} model={} verified={verified}",
                spec_vendor(created.provider.as_deref()),
                spec_model(created.provider.as_deref())
            ),
        );
        self.log(
            LogSource::Voice,
            LogLevel::Info,
            format!(
                "stt provider={} model={}",
                spec_vendor(created.stt.as_deref()),
                spec_model(created.stt.as_deref())
            ),
        );
        self.log(
            LogSource::Provider,
            LogLevel::Info,
            disclosure::line(created, &disclosure::env_base_url),
        );
        // Recipient consent before the first frame. The ask closure
        // emits the card and blocks on the answer channel; Stop
        // during the wait is handled by ask_consent's polling, so the
        // closure delegates through a shared slot.
        let mut recipients = disclosure::recipients(created, &disclosure::env_base_url);
        if let Some(brain) = &self.brain
            && let Some(extra) = disclosure::brain_recipient(&brain.url)
        {
            recipients.push(extra);
        }
        recipients
    }

    /// Start the session, consent, send the task, pump until done.
    /// Generic over transport so tests drive it with `mem_pair`.
    fn drive_client<T: Transport>(&mut self, client: &mut Client<T>, task_id: &str, text: &str) {
        let created = match client.start(Duration::from_secs(5)) {
            Ok(c) => c,
            Err(e) => {
                self.fail(task_id, &e);
                return;
            }
        };
        let recipients = self.announce_brain(client, &created);
        // Recipient consent before the first frame.
        if let Err(e) = self.check_recipient_consent(&recipients) {
            self.fail(task_id, &e);
            return;
        }
        match client.capture_once() {
            Ok(true) => {}
            Ok(false) => self.log(
                LogSource::Session,
                LogLevel::Warn,
                "first capture sent no frame",
            ),
            Err(e) => {
                self.fail(task_id, &format!("capture failed: {e}"));
                return;
            }
        }
        self.drain_client_log(client);
        if let Err(e) = client.send_text(text) {
            self.fail(task_id, &format!("could not send the task: {e}"));
            return;
        }
        self.emit(SessionEvent::Status {
            state: SessionState::Running {
                task_id: task_id.to_string(),
            },
        });
        self.pump_task(client, task_id);
    }

    fn check_recipient_consent(&mut self, recipients: &[String]) -> Result<(), String> {
        // Gate decides whether asking is needed (persisted set). Its
        // ask closure cannot borrow self, so the question is handed
        // back through a slot and answered by ask_consent; the gate
        // is then re-run with the answer. Two passes, no fake yes:
        // pass 1 ask returns None (refuses) if a question is needed.
        let question: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let slot = question.clone();
        let mut gate = Gate::new(
            self.cfg.consent_path.clone(),
            false,
            Box::new(move |q: &str| {
                *slot.lock().unwrap() = Some(q.to_string());
                None
            }),
        );
        let mut lines: Vec<String> = Vec::new();
        match gate.check(recipients, &mut |line| lines.push(line)) {
            Ok(()) => {
                for line in lines {
                    self.log(LogSource::Consent, LogLevel::Info, line);
                }
                Ok(())
            }
            Err(first_err) => {
                let Some(q) = question.lock().unwrap().take() else {
                    return Err(first_err);
                };
                if !self.ask_consent(ConsentKind::RecipientDisclosure, q) {
                    return Err("no screen sent: you did not accept".into());
                }
                // Accepted: re-run with a yes so the gate persists it.
                let mut gate = Gate::new(
                    self.cfg.consent_path.clone(),
                    false,
                    Box::new(|_| Some("y".to_string())),
                );
                let mut lines: Vec<String> = Vec::new();
                let result = gate.check(recipients, &mut |line| lines.push(line));
                for line in lines {
                    self.log(LogSource::Consent, LogLevel::Info, line);
                }
                result
            }
        }
    }

    fn drain_client_log<T: Transport>(&mut self, client: &mut Client<T>) {
        for line in client.log.drain(..) {
            // Core's confirm lines embed the card summary (which can
            // quote typed text) and its brain-error line duplicates
            // handle_brain_event's structured one: keep both out.
            if line.starts_with("confirm pending:") {
                self.log(LogSource::Consent, LogLevel::Info, "confirmation pending");
            } else if line.starts_with("confirm ") {
                self.log(LogSource::Consent, LogLevel::Info, "confirmation decided");
            } else if line.starts_with("brain error ") {
                continue;
            } else {
                self.log(LogSource::Session, LogLevel::Info, line);
            }
        }
        client.said.clear();
        client.labels.clear();
        for result in client.results.drain(..) {
            let kind = self
                .command_kinds
                .remove(&result.cmd_id)
                .unwrap_or_else(|| "command".into());
            // Kind + result only: result.error can name windows/apps.
            self.log(
                LogSource::Session,
                if result.ok {
                    LogLevel::Info
                } else {
                    LogLevel::Warn
                },
                format!(
                    "command kind={kind} result={}",
                    if result.ok { "ok" } else { "failed" }
                ),
            );
        }
        for hint in client.refusal_hints() {
            self.log(LogSource::Session, LogLevel::Warn, hint);
        }
        self.forward_brain_notes();
    }

    fn drain_confirm_answers<T: Transport>(&mut self, client: &mut Client<T>) {
        let answers: Vec<(String, bool)> = match self.confirm_rx.lock() {
            Ok(rx) => std::iter::from_fn(|| rx.try_recv().ok()).collect(),
            Err(_) => Vec::new(),
        };
        for (confirm_id, approved) in answers {
            match client.reply_confirm(&confirm_id, approved) {
                Ok(true) => self.log(
                    LogSource::Consent,
                    LogLevel::Info,
                    format!("confirmation decision confirm={confirm_id} approved=true"),
                ),
                Ok(false) if approved => self.log(
                    LogSource::Consent,
                    LogLevel::Warn,
                    format!(
                        "confirmation decision confirm={confirm_id} approved=false reason=late"
                    ),
                ),
                Ok(false) => self.log(
                    LogSource::Consent,
                    LogLevel::Info,
                    format!("confirmation decision confirm={confirm_id} approved=false"),
                ),
                Err(_) => self.log(
                    LogSource::Consent,
                    LogLevel::Warn,
                    "stale confirmation answer ignored",
                ),
            }
        }
    }

    fn pump_task<T: Transport>(&mut self, client: &mut Client<T>, task_id: &str) {
        let deadline = Instant::now() + self.cfg.task_timeout;
        let mut last_frame = Instant::now();
        loop {
            // GUI commands while running.
            while let Some(cmd) = self.try_cmd() {
                match cmd {
                    GuiCommand::StopTask => {
                        self.emit(SessionEvent::Status {
                            state: SessionState::Stopping,
                        });
                        stop_client(client);
                        self.task_failed(
                            Some(task_id.to_string()),
                            "Stopped by you".into(),
                            "stopped",
                        );
                        return;
                    }
                    GuiCommand::Shutdown => {
                        self.shutdown_requested = true;
                        stop_client(client);
                        self.task_failed(
                            Some(task_id.to_string()),
                            "Stopped: Parwaz is closing".into(),
                            "stopped",
                        );
                        return;
                    }
                    GuiCommand::SettingsSnapshot(snapshot) => self.apply_settings(snapshot),
                    GuiCommand::StartTask { task_id: other, .. } => {
                        self.task_failed(
                            Some(other),
                            "another task is already running".into(),
                            "busy",
                        );
                    }
                    GuiCommand::SetMode { mode } => {
                        self.log(
                            LogSource::Session,
                            LogLevel::Info,
                            format!("mode set to {} (applies to the next task)", mode.as_str()),
                        );
                    }
                    GuiCommand::LiveStart { session_id, .. } => {
                        self.emit(SessionEvent::LiveStatus {
                            session_id,
                            state: LiveState::Failed,
                            provider: None,
                            fps: None,
                            audio_rate: None,
                            error: Some("a task is already running".into()),
                        });
                    }
                    GuiCommand::LiveStop
                    | GuiCommand::LiveInterrupt
                    | GuiCommand::LiveAudioIn { .. } => {}
                    GuiCommand::ConsentAnswer { .. } | GuiCommand::ConfirmationAnswer { .. } => {
                        self.log(LogSource::Consent, LogLevel::Warn, "stray answer ignored");
                    }
                }
            }
            // Confirmation answers go straight to core's parked
            // request (ConfirmPolicy::Ask). Countdown expiry denies
            // inside core pump/poll_user; a late approval is sent as
            // a denial and reported as such, never faked.
            self.drain_confirm_answers(client);

            if Instant::now() >= deadline {
                stop_client(client);
                self.task_failed(
                    Some(task_id.to_string()),
                    format!(
                        "task timed out after {} s and was stopped",
                        self.cfg.task_timeout.as_secs()
                    ),
                    "timeout",
                );
                return;
            }
            if self.check_brain_exited() {
                stop_client(client);
                self.task_failed(
                    Some(task_id.to_string()),
                    "the brain exited during the task".into(),
                    "brain_exited",
                );
                return;
            }
            match client.poll_user() {
                Ok(_) if client.stopped() => {
                    self.task_failed(
                        Some(task_id.to_string()),
                        "Stopped by you (Esc twice)".into(),
                        "stopped",
                    );
                    return;
                }
                Ok(_) => {}
                Err(e) => {
                    self.task_failed(Some(task_id.to_string()), e, "failed");
                    return;
                }
            }
            match client.pump(Duration::from_millis(50)) {
                Ok(Some(event)) => {
                    if self.handle_brain_event(event, task_id, false) {
                        return;
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    self.task_failed(Some(task_id.to_string()), e, "failed");
                    return;
                }
            }
            if client.stopped() {
                self.task_failed(
                    Some(task_id.to_string()),
                    "Stopped by you (Esc twice)".into(),
                    "stopped",
                );
                return;
            }
            self.drain_client_log(client);
            if last_frame.elapsed() >= Duration::from_secs(1) {
                last_frame = Instant::now();
                if let Err(e) = client.capture_once() {
                    let _ = &e;
                    self.log(LogSource::Session, LogLevel::Warn, "capture failed");
                }
            }
        }
    }

    /// Returns true when the task is finished. In Live (`live: true`)
    /// nothing here finishes the session: a delegated task ending or a
    /// brain error is a step, and Live ends only via `live.state`,
    /// stop, or Esc-twice. Live events themselves are handled by the
    /// live loop, not here.
    fn handle_brain_event(&mut self, event: BrainEvent, task_id: &str, live: bool) -> bool {
        match event {
            BrainEvent::Say(say) => self.emit(SessionEvent::Say { text: say.text }),
            BrainEvent::Label(label) => self.emit(SessionEvent::Label {
                label: label.label,
                detail: label.detail,
            }),
            BrainEvent::Commands(commands) => {
                for cmd in &commands.cmds {
                    // Verb only: command lines can carry typed text.
                    let verb = command_kind(&cmd.line);
                    self.command_kinds.insert(cmd.cmd_id.clone(), verb.clone());
                    self.log(
                        LogSource::Brain,
                        LogLevel::Debug,
                        format!("command received kind={verb}"),
                    );
                    self.emit(SessionEvent::Step {
                        task_id: task_id.to_string(),
                        text: verb.clone(),
                    });
                    if let Some(target) = &cmd.target {
                        self.emit(SessionEvent::BuddyTarget {
                            label: verb,
                            point: Some((target.x.round() as i64, target.y.round() as i64)),
                        });
                    }
                }
            }
            BrainEvent::ConfirmRequest(request) => {
                // Core has parked this (Ask) or already answered it
                // (Deny/Approve); either way the card mirrors it and
                // an Ask answer returns via reply_confirm.
                let countdown_s = request.countdown_s.ceil().max(1.0) as u32;
                self.log(
                    LogSource::Consent,
                    LogLevel::Info,
                    format!(
                        "confirmation requested confirm={} countdown_s={countdown_s}",
                        request.confirm_id
                    ),
                );
                self.emit(SessionEvent::ConfirmationRequest {
                    confirm_id: request.confirm_id,
                    summary: request.summary,
                    countdown_s,
                });
            }
            BrainEvent::TaskUpdated(update) => match update.state.as_str() {
                "done" if !live => {
                    self.task_done(
                        task_id.to_string(),
                        if update.title.is_empty() {
                            "done".into()
                        } else {
                            update.title
                        },
                    );
                    return true;
                }
                "stopped" if !live => {
                    self.task_failed(Some(task_id.to_string()), "task stopped".into(), "stopped");
                    return true;
                }
                state => {
                    // State only in the log; the title is UI text.
                    self.log(
                        LogSource::Brain,
                        LogLevel::Debug,
                        format!("task state={}", safe_token(state)),
                    );
                    self.emit(SessionEvent::Step {
                        task_id: task_id.to_string(),
                        text: format!("{state}: {}", update.title),
                    });
                }
            },
            BrainEvent::Error(error) => {
                // Code + sanitized message: provider failures ride
                // this path with provider/model/status in the text
                // (brain failure_message); log_line scrubs secrets.
                let source = if error.code == "missing_key" {
                    LogSource::Provider
                } else {
                    LogSource::Brain
                };
                self.log(
                    source,
                    LogLevel::Error,
                    format!(
                        "brain error code={} {}",
                        safe_token(&error.code),
                        error.message
                    ),
                );
                if !live && matches!(error.code.as_str(), "missing_key" | "dry_run_only") {
                    self.task_failed(Some(task_id.to_string()), error.message, "brain_error");
                    return true;
                }
            }
            BrainEvent::SessionCreated(_)
            | BrainEvent::AxQuery(_)
            | BrainEvent::LiveState(_)
            | BrainEvent::LiveTranscript(_)
            | BrainEvent::LiveActivity(_) => {}
            BrainEvent::Other(kind) => {
                self.log(
                    LogSource::Brain,
                    LogLevel::Debug,
                    format!("brain event kind={}", safe_token(&kind)),
                );
            }
        }
        false
    }
}

fn consent_kind_str(kind: ConsentKind) -> &'static str {
    match kind {
        ConsentKind::RecipientDisclosure => "recipient_disclosure",
        ConsentKind::Drive => "drive",
    }
}

fn task_source_str(source: TaskSource) -> &'static str {
    match source {
        TaskSource::Typed => "typed",
        TaskSource::Voice => "voice",
        TaskSource::FastPath => "fastpath",
    }
}

/// A token safe to put in a log field: `[A-Za-z0-9._:/-]` only,
/// capped; anything else becomes "unknown" (never echo raw text
/// that could be a key or user content into a field).
fn safe_token(value: &str) -> String {
    let value = value.trim();
    if !value.is_empty()
        && value.len() <= 80
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '/' | '-'))
    {
        value.to_string()
    } else {
        "unknown".into()
    }
}

/// Vendor part of a `vendor:model` spec ("none" when unset).
fn spec_vendor(spec: Option<&str>) -> String {
    match spec {
        Some(spec) if !spec.trim().is_empty() => safe_token(spec.split(':').next().unwrap_or(spec)),
        _ => "none".into(),
    }
}

/// Model part of a `vendor:model` spec (may itself contain ':').
fn spec_model(spec: Option<&str>) -> String {
    match spec.and_then(|s| s.split_once(':')) {
        Some((_, model)) if !model.trim().is_empty() => safe_token(model),
        _ => "none".into(),
    }
}

/// Command verb only — the rest of the line can carry typed text.
fn command_kind(line: &str) -> String {
    safe_token(line.split_whitespace().next().unwrap_or("command"))
}

/// `exit_code=N` / `exit_code=signal` / `exit_code=unknown` pulled
/// from a StartedBrain summary, without its printed brain output.
fn exit_code_tag(summary: &str) -> String {
    if let Some(rest) = summary.split("exit code ").nth(1) {
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() {
            return format!("exit_code={digits}");
        }
    }
    if summary.contains("stopped by a signal") {
        "exit_code=signal".into()
    } else {
        "exit_code=unknown".into()
    }
}

/// Stop via Lane G's `Client::stop_by_user`: same KillAll path as
/// Esc-twice (deny parked confirmations, release held input, NACK
/// the queue, mark stopped). Idempotent.
fn stop_client<T: Transport>(client: &mut Client<T>) {
    let _ = client.stop_by_user();
    let _ = client.release_input();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SessionHandle, TaskSource};
    use freefall_client_core::protocol::{SessionCreated, encode, ev};
    use freefall_client_core::transport::{Incoming, mem_pair};
    use std::sync::mpsc::channel;

    #[test]
    fn settings_debug_redacts_env_values() {
        let mut s = SettingsSnapshot::default();
        s.env.push(("GEMINI_API_KEY".into(), "secret-value".into()));
        let debug = format!("{s:?}");
        assert!(debug.contains("GEMINI_API_KEY"));
        assert!(!debug.contains("secret-value"));
        // STT/TTS/consent are always explicit (off/empty by default).
        assert_eq!(
            s.brain_env(),
            vec![
                ("GEMINI_API_KEY".to_string(), "secret-value".to_string()),
                ("FREEFALL_STT".to_string(), "off".to_string()),
                ("FREEFALL_TTS".to_string(), "off".to_string()),
                (
                    "FREEFALL_PROVIDER_FALLBACK_CONSENT".to_string(),
                    String::new()
                ),
            ]
        );
        s.stt_spec = Some("groq:whisper-large-v3-turbo".into());
        s.tts_spec = Some("sapi".into());
        s.fallback_consent = vec!["groq".into(), "openrouter:google".into()];
        let env = s.brain_env();
        assert!(env.contains(&(
            "FREEFALL_STT".to_string(),
            "groq:whisper-large-v3-turbo".to_string()
        )));
        assert!(env.contains(&("FREEFALL_TTS".to_string(), "sapi".to_string())));
        assert!(env.contains(&(
            "FREEFALL_PROVIDER_FALLBACK_CONSENT".to_string(),
            "groq,openrouter:google".to_string()
        )));
    }

    fn fake_engine(
        sink: Box<dyn FnMut(SessionEvent) + Send>,
    ) -> (
        Engine,
        std::sync::mpsc::Sender<GuiCommand>,
        std::sync::mpsc::Sender<(String, bool)>,
        std::sync::mpsc::Sender<(String, bool)>,
    ) {
        let (cmd_tx, cmd_rx) = channel();
        let (consent_tx, consent_rx) = channel();
        let (confirm_tx, confirm_rx) = channel();
        let mut cfg = SessionConfig::new(PathBuf::from("parwaz.exe"));
        cfg.use_fake_backends = true;
        cfg.task_timeout = Duration::from_secs(10);
        let engine = Engine {
            settings: cfg.settings.clone(),
            cfg,
            sink,
            cmd_rx: Arc::new(Mutex::new(cmd_rx)),
            consent_rx: Arc::new(Mutex::new(consent_rx)),
            confirm_rx: Arc::new(Mutex::new(confirm_rx)),
            buffered: VecDeque::new(),
            brain: None,
            brain_dirty: true,
            command_kinds: std::collections::HashMap::new(),
            brain_notes_forwarded: 0,
            consent_seq: 0,
            shutdown_requested: false,
            #[cfg(windows)]
            win_inited: false,
            #[cfg(windows)]
            monitor: None,
        };
        (engine, cmd_tx, consent_tx, confirm_tx)
    }

    /// Fake brain on a mem_pair: answers session.create, then runs
    /// `script` with every text frame it receives, replying as told.
    fn fake_brain(
        mut brain_end: freefall_client_core::transport::MemTransport,
        script: Vec<&'static str>,
    ) -> std::thread::JoinHandle<Vec<String>> {
        std::thread::spawn(move || {
            let mut seen = Vec::new();
            let mut script = script.into_iter();
            loop {
                match brain_end.recv(Duration::from_secs(5)) {
                    Ok(Some(Incoming::Text(text))) => {
                        seen.push(text.clone());
                        if text.contains("session.create") {
                            let created = SessionCreated {
                                session: "s1".into(),
                                brain: "fake".into(),
                                provider: Some("gemini:gemini-3.5-flash-lite".into()),
                                decider: Some("local".into()),
                                stt: Some("off".into()),
                                voice_local: Some(true),
                                owner_proof: None,
                            };
                            let _ = brain_end.send_text(encode(
                                ev::SESSION_CREATED,
                                Some("s1"),
                                0.0,
                                1,
                                &created,
                            ));
                        } else if text.contains("input.text.append") {
                            for reply in script.by_ref() {
                                let _ = brain_end.send_text(reply.to_string());
                            }
                            // Keep reading so stop/NACK frames are seen.
                        }
                    }
                    Ok(Some(Incoming::Binary(_))) => {}
                    _ => break,
                }
                if seen.iter().any(|t| t.contains("input.nack")) {
                    break;
                }
            }
            seen
        })
    }

    fn collect() -> (
        Box<dyn FnMut(SessionEvent) + Send>,
        Arc<Mutex<Vec<SessionEvent>>>,
    ) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink_events = events.clone();
        (
            Box::new(move |ev| sink_events.lock().unwrap().push(ev)),
            events,
        )
    }

    #[test]
    fn drive_client_happy_path_with_fake_brain() {
        let (sink, events) = collect();
        let (mut engine, _cmd_tx, _consent_tx, _confirm_tx) = fake_engine(sink);
        // Pre-accept recipient consent so no card is needed.
        let dir = std::env::temp_dir().join(format!("parwaz-consent-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let consent_path = dir.join("consent.json");
        std::fs::write(&consent_path, r#"{"accepted":["Google"]}"#).unwrap();
        engine.cfg.consent_path = Some(consent_path);

        let (client_end, brain_end) = mem_pair();
        let brain = fake_brain(
            brain_end,
            vec![
                r#"{"type":"say","session":"s1","ts":0,"data":{"text":"opening it"}}"#,
                r#"{"type":"task.updated","session":"s1","ts":0,"data":{"task_id":1,"state":"done","title":"Opened Chrome"}}"#,
            ],
        );
        let (backends, _handles) = fakes::backends(None);
        let mut cfg = ClientConfig::new(PARWAZ_CLIENT_NAME);
        cfg.platform = Some(PARWAZ_PLATFORM.into());
        cfg.mode = Mode::Drive;
        cfg.drive_consent = true;
        let mut client = Client::new(cfg, client_end, backends);
        engine.drive_client(&mut client, "t1", "open chrome please");
        drop(client);
        let seen = brain.join().unwrap();
        let create = seen
            .iter()
            .find(|t| t.contains("session.create"))
            .expect("session.create sent");
        assert!(create.contains(r#""platform":"windows""#), "{create}");
        assert!(create.contains(r#""drive_consent":true"#), "{create}");
        let events = events.lock().unwrap();
        assert!(events.iter().any(|e| matches!(
            e,
            SessionEvent::BrainReady {
                verified: false,
                ..
            }
        )));
        assert!(
            events
                .iter()
                .any(|e| matches!(e, SessionEvent::Say { text } if text == "opening it"))
        );
        assert!(events.iter().any(|e| matches!(
            e,
            SessionEvent::TaskDone { task_id, summary }
                if task_id == "t1" && summary == "Opened Chrome"
        )));
    }

    #[test]
    fn stop_task_stops_the_client_and_nacks() {
        let (sink, events) = collect();
        let (mut engine, cmd_tx, _consent_tx, _confirm_tx) = fake_engine(sink);
        let dir = std::env::temp_dir().join(format!("parwaz-consent-stop-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let consent_path = dir.join("consent.json");
        std::fs::write(&consent_path, r#"{"accepted":["Google"]}"#).unwrap();
        engine.cfg.consent_path = Some(consent_path);

        let (client_end, brain_end) = mem_pair();
        let brain = fake_brain(brain_end, vec![]);
        let (backends, _handles) = fakes::backends(None);
        let mut cfg = ClientConfig::new(PARWAZ_CLIENT_NAME);
        cfg.platform = Some(PARWAZ_PLATFORM.into());
        cfg.mode = Mode::Drive;
        cfg.drive_consent = true;
        let mut client = Client::new(cfg, client_end, backends);
        cmd_tx.send(GuiCommand::StopTask).unwrap();
        engine.drive_client(&mut client, "t2", "do a long thing");
        assert!(client.stopped());
        drop(client);
        let seen = brain.join().unwrap();
        assert!(
            seen.iter().any(|t| t.contains("input.nack")),
            "brain must see the NACK: {seen:?}"
        );
        let events = events.lock().unwrap();
        assert!(events.iter().any(|e| matches!(
            e,
            SessionEvent::TaskFailed { reason, .. } if reason == "Stopped by you"
        )));
    }

    #[test]
    fn fast_path_runs_without_brain_and_dry_run_only_plans() {
        let mut cfg = SessionConfig::new(PathBuf::from("parwaz.exe"));
        cfg.use_fake_backends = true;
        let calls = Arc::new(Mutex::new(Vec::new()));
        let calls2 = calls.clone();
        cfg.fast_path = Some(Box::new(move |action: &FastAction| {
            calls2.lock().unwrap().push(format!("{action:?}"));
            Ok(crate::FastOutcome {
                summary: "Chrome is open".into(),
                target_label: Some("Chrome".into()),
                target_point: Some((100, 200)),
            })
        }));
        let handle = SessionHandle::spawn_channel(cfg);
        let _ = handle.recv_event_timeout(Duration::from_secs(5)); // Idle
        // Dry-run: planned, executor untouched.
        handle
            .send(GuiCommand::StartTask {
                task_id: "d1".into(),
                text: "open chrome".into(),
                mode: Mode::DryRun,
                drive_consent: false,
                source: TaskSource::Voice,
                target_app: None,
            })
            .unwrap();
        let mut saw_done = false;
        for _ in 0..10 {
            match handle.recv_event_timeout(Duration::from_secs(5)) {
                Some(SessionEvent::TaskDone { task_id, .. }) if task_id == "d1" => {
                    saw_done = true;
                    break;
                }
                Some(_) => continue,
                None => break,
            }
        }
        assert!(saw_done);
        assert!(calls.lock().unwrap().is_empty(), "dry-run must not execute");
        // Drive: executor runs, buddy target + done.
        handle
            .send(GuiCommand::StartTask {
                task_id: "d2".into(),
                text: "minimize chrome".into(),
                mode: Mode::Drive,
                drive_consent: true,
                source: TaskSource::Voice,
                target_app: None,
            })
            .unwrap();
        let mut saw_target = false;
        let mut saw_done = false;
        for _ in 0..10 {
            match handle.recv_event_timeout(Duration::from_secs(5)) {
                Some(SessionEvent::BuddyTarget { point, .. }) => {
                    assert_eq!(point, Some((100, 200)));
                    saw_target = true;
                }
                Some(SessionEvent::TaskDone { task_id, .. }) if task_id == "d2" => {
                    saw_done = true;
                    break;
                }
                Some(_) => continue,
                None => break,
            }
        }
        assert!(saw_target && saw_done);
        assert_eq!(calls.lock().unwrap().len(), 1);
        handle.shutdown();
    }

    #[test]
    fn confirm_request_emits_card_event_and_core_denies() {
        let (sink, events) = collect();
        let (mut engine, _cmd_tx, _consent_tx, _confirm_tx) = fake_engine(sink);
        let dir =
            std::env::temp_dir().join(format!("parwaz-consent-confirm-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let consent_path = dir.join("consent.json");
        std::fs::write(&consent_path, r#"{"accepted":["Google"]}"#).unwrap();
        engine.cfg.consent_path = Some(consent_path);
        let (client_end, brain_end) = mem_pair();
        let brain = fake_brain(
            brain_end,
            vec![
                r#"{"type":"confirm.request","session":"s1","ts":0,"data":{"confirm_id":"c9","summary":"Delete the file?","countdown_s":20}}"#,
                r#"{"type":"task.updated","session":"s1","ts":0,"data":{"task_id":1,"state":"done","title":"done"}}"#,
            ],
        );
        let (backends, _handles) = fakes::backends(None);
        let mut cfg = ClientConfig::new(PARWAZ_CLIENT_NAME);
        cfg.platform = Some(PARWAZ_PLATFORM.into());
        cfg.mode = Mode::Drive;
        cfg.drive_consent = true;
        let mut client = Client::new(cfg, client_end, backends);
        engine.drive_client(&mut client, "t3", "delete it");
        drop(client);
        let seen = brain.join().unwrap();
        // This client uses the default Deny policy: the reply on the
        // wire must be a deny, never a faked approval. (Ask + card
        // approval is covered by the next test.)
        let reply = seen
            .iter()
            .find(|t| t.contains("confirm.reply"))
            .expect("confirm reply");
        assert!(reply.contains(r#""approved":false"#), "{reply}");
        let events = events.lock().unwrap();
        assert!(events.iter().any(|e| matches!(
            e,
            SessionEvent::ConfirmationRequest { confirm_id, countdown_s: 20, .. }
                if confirm_id == "c9"
        )));
    }

    #[test]
    fn recipient_consent_card_gates_first_frame() {
        let (sink, events) = collect();
        let (mut engine, _cmd_tx, consent_tx, _confirm_tx) = fake_engine(sink);
        let dir = std::env::temp_dir().join(format!("parwaz-consent-card-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let consent_path = dir.join("consent.json");
        let _ = std::fs::remove_file(&consent_path);
        engine.cfg.consent_path = Some(consent_path.clone());
        // Answer the card as soon as it appears.
        let events2 = events.clone();
        let answerer = std::thread::spawn(move || {
            for _ in 0..200 {
                let request_id = {
                    let events = events2.lock().unwrap();
                    events.iter().find_map(|e| match e {
                        SessionEvent::ConsentRequest {
                            request_id, kind, ..
                        } if *kind == ConsentKind::RecipientDisclosure => Some(request_id.clone()),
                        _ => None,
                    })
                };
                if let Some(id) = request_id {
                    consent_tx.send((id, true)).unwrap();
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("consent card never appeared");
        });
        let (client_end, brain_end) = mem_pair();
        let brain = fake_brain(
            brain_end,
            vec![
                r#"{"type":"task.updated","session":"s1","ts":0,"data":{"task_id":1,"state":"done","title":"done"}}"#,
            ],
        );
        let (backends, _handles) = fakes::backends(None);
        let mut cfg = ClientConfig::new(PARWAZ_CLIENT_NAME);
        cfg.platform = Some(PARWAZ_PLATFORM.into());
        let mut client = Client::new(cfg, client_end, backends);
        engine.drive_client(&mut client, "t4", "hello");
        drop(client);
        let _ = brain.join().unwrap();
        answerer.join().unwrap();
        // Acceptance persisted for the next run.
        let stored = std::fs::read_to_string(&consent_path).unwrap();
        assert!(stored.contains("Google"), "{stored}");
        let events = events.lock().unwrap();
        assert!(
            events
                .iter()
                .any(|e| matches!(e, SessionEvent::TaskDone { .. }))
        );
    }
    fn log_lines(events: &[SessionEvent]) -> Vec<(LogLevel, LogSource, String)> {
        events
            .iter()
            .filter_map(|e| e.log_parts().map(|(l, src, m)| (l, src, m.to_string())))
            .collect()
    }

    #[test]
    fn log_helpers_keep_only_safe_fields() {
        assert_eq!(spec_vendor(Some("gemini:gemini-3.5-flash-lite")), "gemini");
        assert_eq!(
            spec_model(Some("gemini:gemini-3.5-flash-lite")),
            "gemini-3.5-flash-lite"
        );
        assert_eq!(spec_vendor(Some("ollama:qwen2.5vl:7b")), "ollama");
        assert_eq!(spec_model(Some("ollama:qwen2.5vl:7b")), "qwen2.5vl:7b");
        assert_eq!(spec_vendor(None), "none");
        assert_eq!(spec_model(Some("off")), "none");
        // A spec smuggling a key or spaces never reaches the log.
        assert_eq!(spec_vendor(Some("gemini api_key=abc")), "unknown");
        assert_eq!(command_kind("type my secret diary entry"), "type");
        assert_eq!(command_kind(""), "command");
        assert_eq!(
            exit_code_tag(
                "the brain exited (exit code 3) before it listened. Its output:\nbrain: secret"
            ),
            "exit_code=3"
        );
        assert_eq!(
            exit_code_tag("the brain exited (stopped by a signal)"),
            "exit_code=signal"
        );
        assert_eq!(
            exit_code_tag("cannot start the bundled brain"),
            "exit_code=unknown"
        );
    }

    #[test]
    fn task_logs_carry_source_kind_and_result_without_task_text() {
        let (sink, events) = collect();
        let (mut engine, _cmd_tx, _consent_tx, _confirm_tx) = fake_engine(sink);
        let dir = std::env::temp_dir().join(format!("parwaz-consent-log-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let consent_path = dir.join("consent.json");
        std::fs::write(&consent_path, r#"{"accepted":["Google"]}"#).unwrap();
        engine.cfg.consent_path = Some(consent_path);

        let (client_end, brain_end) = mem_pair();
        let brain = fake_brain(
            brain_end,
            vec![
                r#"{"type":"computer.commands","session":"s1","ts":0,"data":{"cmds":[{"cmd_id":"c1","line":"click 10 20"}]}}"#,
                r#"{"type":"task.updated","session":"s1","ts":0,"data":{"task_id":1,"state":"done","title":"Opened Chrome"}}"#,
            ],
        );
        let (backends, _handles) = fakes::backends(None);
        let mut cfg = ClientConfig::new(PARWAZ_CLIENT_NAME);
        cfg.platform = Some(PARWAZ_PLATFORM.into());
        cfg.mode = Mode::Drive;
        cfg.drive_consent = true;
        let mut client = Client::new(cfg, client_end, backends);
        engine.drive_client(&mut client, "t-log", "open my secret diary please");
        drop(client);
        let _ = brain.join().unwrap();
        let events = events.lock().unwrap();
        let logs = log_lines(&events);
        let has = |level: LogLevel, source: LogSource, needle: &str| {
            logs.iter()
                .any(|(l, src, m)| *l == level && *src == source && m.contains(needle))
        };
        assert!(
            has(LogLevel::Info, LogSource::Provider, "provider=gemini"),
            "{logs:?}"
        );
        assert!(
            has(
                LogLevel::Info,
                LogSource::Provider,
                "model=gemini-3.5-flash-lite"
            ),
            "{logs:?}"
        );
        assert!(
            has(LogLevel::Info, LogSource::Voice, "stt provider=off"),
            "{logs:?}"
        );
        assert!(
            has(
                LogLevel::Debug,
                LogSource::Brain,
                "command received kind=click"
            ),
            "{logs:?}"
        );
        assert!(
            logs.iter().any(|(_, src, m)| *src == LogSource::Session
                && m.starts_with("command kind=click result=")),
            "{logs:?}"
        );
        assert!(
            has(
                LogLevel::Info,
                LogSource::Session,
                "task finished id=t-log result=done"
            ),
            "{logs:?}"
        );
        // No task text, typed text, or summary in any log line.
        for (_, _, message) in &logs {
            assert!(!message.contains("secret diary"), "{message}");
            assert!(!message.contains("Opened Chrome"), "{message}");
        }
    }

    #[test]
    fn fastpath_logs_kind_and_result_without_the_query() {
        let mut cfg = SessionConfig::new(PathBuf::from("parwaz.exe"));
        cfg.use_fake_backends = true;
        cfg.fast_path = Some(Box::new(|_action: &FastAction| {
            Ok(crate::FastOutcome::simple("done"))
        }));
        let handle = SessionHandle::spawn_channel(cfg);
        let _ = handle.recv_event_timeout(Duration::from_secs(5)); // Idle
        handle
            .send(GuiCommand::StartTask {
                task_id: "f1".into(),
                text: "search my private query".into(),
                mode: Mode::Drive,
                drive_consent: true,
                source: TaskSource::Voice,
                target_app: None,
            })
            .unwrap();
        let mut logs = Vec::new();
        for _ in 0..12 {
            match handle.recv_event_timeout(Duration::from_secs(5)) {
                Some(ev) => {
                    if let Some((l, src, m)) = ev.log_parts() {
                        logs.push((l, src, m.to_string()));
                    }
                    if matches!(ev, SessionEvent::TaskDone { .. }) {
                        break;
                    }
                }
                None => break,
            }
        }
        handle.shutdown();
        assert!(
            logs.iter().any(|(_, src, m)| *src == LogSource::Session
                && m.contains("task started id=f1")
                && m.contains("input=voice")),
            "{logs:?}"
        );
        assert!(
            logs.iter().any(|(_, src, m)| *src == LogSource::FastPath
                && m.contains("kind=search_web")
                && m.contains("result=ok")),
            "{logs:?}"
        );
        for (_, _, message) in &logs {
            assert!(!message.contains("private query"), "{message}");
        }
    }

    #[test]
    fn confirmation_card_answer_reaches_brain_as_reply() {
        let (sink, events) = collect();
        let (mut engine, _cmd_tx, _consent_tx, confirm_tx) = fake_engine(sink);
        let dir =
            std::env::temp_dir().join(format!("parwaz-consent-confirm-ask-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let consent_path = dir.join("consent.json");
        std::fs::write(&consent_path, r#"{"accepted":["Google"]}"#).unwrap();
        engine.cfg.consent_path = Some(consent_path);

        let (client_end, mut brain_end) = mem_pair();
        let brain = std::thread::spawn(move || {
            let mut seen = Vec::new();
            loop {
                match brain_end.recv(Duration::from_secs(5)) {
                    Ok(Some(Incoming::Text(text))) => {
                        let is_create = text.contains("session.create");
                        let is_text = text.contains("input.text.append");
                        let is_reply = text.contains("confirm.reply");
                        seen.push(text);
                        if is_create {
                            let created = SessionCreated {
                                session: "s1".into(),
                                brain: "fake".into(),
                                provider: Some("gemini:gemini-3.5-flash-lite".into()),
                                decider: Some("local".into()),
                                stt: Some("off".into()),
                                voice_local: Some(true),
                                owner_proof: None,
                            };
                            let _ = brain_end.send_text(encode(
                                ev::SESSION_CREATED,
                                Some("s1"),
                                0.0,
                                1,
                                &created,
                            ));
                        } else if is_text {
                            let _ = brain_end.send_text(
                                r#"{"type":"confirm.request","session":"s1","ts":0,"data":{"confirm_id":"c9","summary":"Send the email?","countdown_s":30}}"#
                                    .to_string(),
                            );
                        } else if is_reply {
                            let _ = brain_end.send_text(
                                r#"{"type":"task.updated","session":"s1","ts":0,"data":{"task_id":1,"state":"done","title":"Sent"}}"#
                                    .to_string(),
                            );
                            break;
                        }
                    }
                    Ok(Some(Incoming::Binary(_))) => {}
                    _ => break,
                }
            }
            seen
        });
        // Answer the card as soon as the engine emits the request.
        let answer_events = events.clone();
        let answerer = std::thread::spawn(move || {
            for _ in 0..200 {
                let asked =
                    answer_events.lock().unwrap().iter().any(
                        |e| matches!(e, SessionEvent::ConfirmationRequest { confirm_id, .. } if confirm_id == "c9"),
                    );
                if asked {
                    let _ = confirm_tx.send(("c9".to_string(), true));
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        let (backends, _handles) = fakes::backends(None);
        let mut cfg = ClientConfig::new(PARWAZ_CLIENT_NAME);
        cfg.platform = Some(PARWAZ_PLATFORM.into());
        cfg.mode = Mode::Drive;
        cfg.drive_consent = true;
        cfg.confirm = ConfirmPolicy::Ask;
        let mut client = Client::new(cfg, client_end, backends);
        engine.drive_client(&mut client, "t3", "send the email");
        answerer.join().unwrap();
        drop(client);
        let seen = brain.join().unwrap();
        let reply = seen
            .iter()
            .find(|t| t.contains("confirm.reply"))
            .expect("brain must see confirm.reply");
        assert!(reply.contains(r#""approved":true"#), "{reply}");
        let events = events.lock().unwrap();
        assert!(events.iter().any(|e| matches!(
            e,
            SessionEvent::TaskDone { task_id, summary }
                if task_id == "t3" && summary == "Sent"
        )));
    }

    /// Fake Live brain: session.create -> created; live.start -> on +
    /// activity + voice + transcript + a confirm request; live.stop ->
    /// off. Records text frames and binary kinds it receives.
    fn fake_live_brain(
        mut brain_end: freefall_client_core::transport::MemTransport,
        refuse: bool,
    ) -> std::thread::JoinHandle<(Vec<String>, Vec<u8>)> {
        std::thread::spawn(move || {
            let mut seen = Vec::new();
            let mut kinds = Vec::new();
            loop {
                match brain_end.recv(Duration::from_secs(5)) {
                    Ok(Some(Incoming::Text(text))) => {
                        seen.push(text.clone());
                        if text.contains("session.create") {
                            let created = SessionCreated {
                                session: "s1".into(),
                                brain: "fake".into(),
                                provider: Some("gemini:gemini-3.5-flash-lite".into()),
                                decider: Some("local".into()),
                                stt: Some("off".into()),
                                voice_local: Some(true),
                                owner_proof: None,
                            };
                            let _ = brain_end.send_text(encode(
                                ev::SESSION_CREATED,
                                Some("s1"),
                                0.0,
                                1,
                                &created,
                            ));
                        } else if text.contains("live.start") {
                            if refuse {
                                let _ = brain_end.send_text(
                                    r#"{"type":"live.state","session":"s1","ts":0,"data":{"on":false,"provider":"fake:fixture","error":"no key"}}"#.into(),
                                );
                            } else {
                                for reply in [
                                    r#"{"type":"live.state","session":"s1","ts":0,"data":{"on":true,"provider":"fake:fixture","fps":1,"audio_rate":24000}}"#,
                                    r#"{"type":"live.activity","session":"s1","ts":0,"data":{"who":"agent","active":true}}"#,
                                    r#"{"type":"live.transcript","session":"s1","ts":0,"data":{"role":"agent","text":"hello","final":false}}"#,
                                    r#"{"type":"confirm.request","session":"s1","ts":0,"data":{"confirm_id":"k1","summary":"send it","countdown_s":60}}"#,
                                ] {
                                    let _ = brain_end.send_text(reply.into());
                                }
                                let _ = brain_end.send_binary(freefall_client_core::media::encode(
                                    freefall_client_core::media::MediaKind::VoiceOut,
                                    0.0,
                                    1,
                                    &[7, 0, 6, 0],
                                ));
                            }
                        } else if text.contains("live.stop") {
                            let _ = brain_end.send_text(
                                r#"{"type":"live.state","session":"s1","ts":0,"data":{"on":false,"provider":"fake:fixture"}}"#.into(),
                            );
                            break;
                        }
                    }
                    Ok(Some(Incoming::Binary(bytes))) => kinds.push(bytes[0]),
                    _ => break,
                }
                if refuse && seen.iter().any(|t| t.contains("live.start")) {
                    // Give any (wrong) audio a chance to arrive, then end.
                    match brain_end.recv(Duration::from_millis(300)) {
                        Ok(Some(Incoming::Binary(bytes))) => kinds.push(bytes[0]),
                        _ => {}
                    }
                    break;
                }
            }
            (seen, kinds)
        })
    }

    fn live_test_engine() -> (
        Engine,
        std::sync::mpsc::Sender<GuiCommand>,
        std::sync::mpsc::Sender<(String, bool)>,
        Arc<Mutex<Vec<SessionEvent>>>,
    ) {
        let (sink, events) = collect();
        let (mut engine, cmd_tx, _consent_tx, confirm_tx) = fake_engine(sink);
        let dir = std::env::temp_dir().join(format!("parwaz-consent-live-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let consent_path = dir.join("consent.json");
        std::fs::write(&consent_path, r#"{"accepted":["Google"]}"#).unwrap();
        engine.cfg.consent_path = Some(consent_path);
        (engine, cmd_tx, confirm_tx, events)
    }

    fn live_test_client(
        client_end: freefall_client_core::transport::MemTransport,
    ) -> Client<freefall_client_core::transport::MemTransport> {
        let (backends, _handles) = fakes::backends(None);
        let mut cfg = ClientConfig::new(PARWAZ_CLIENT_NAME);
        cfg.platform = Some(PARWAZ_PLATFORM.into());
        cfg.mode = Mode::Drive;
        cfg.drive_consent = true;
        cfg.declare_live = true;
        cfg.confirm = ConfirmPolicy::Ask;
        Client::new(cfg, client_end, backends)
    }

    #[test]
    fn live_session_end_to_end_with_fake_brain() {
        let (mut engine, cmd_tx, confirm_tx, events) = live_test_engine();
        let (client_end, brain_end) = mem_pair();
        let brain = fake_live_brain(brain_end, false);
        // GUI side: mic chunks, confirm answer, interrupt, stop.
        let gui = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(250));
            for _ in 0..3 {
                let _ = cmd_tx.send(GuiCommand::LiveAudioIn {
                    pcm: vec![1, 0, 2, 0],
                });
            }
            let _ = confirm_tx.send(("k1".into(), true));
            std::thread::sleep(Duration::from_millis(250));
            let _ = cmd_tx.send(GuiCommand::LiveInterrupt);
            std::thread::sleep(Duration::from_millis(250));
            let _ = cmd_tx.send(GuiCommand::LiveStop);
        });
        let mut client = live_test_client(client_end);
        let mut tracker = LiveTracker::default();
        engine.drive_live_client(
            &mut client,
            "live1",
            Some("fake:fixture"),
            true,
            &mut tracker,
        );
        drop(client);
        gui.join().unwrap();
        let (seen, kinds) = brain.join().unwrap();
        let create = seen
            .iter()
            .find(|t| t.contains("session.create"))
            .expect("create");
        assert!(
            create.contains(r#""live""#) && create.contains(r#""voice.out""#),
            "{create}"
        );
        let start = seen
            .iter()
            .find(|t| t.contains("live.start"))
            .expect("live.start");
        assert!(
            start.contains("fake:fixture") && start.contains(r#""speak":true"#),
            "{start}"
        );
        assert!(kinds.contains(&2), "mic audio reached brain: {kinds:?}");
        assert!(kinds.contains(&1), "screen frame reached brain: {kinds:?}");
        assert!(
            seen.iter()
                .any(|t| t.contains("confirm.reply") && t.contains(r#""approved":true"#)),
            "confirmation card answer reached brain: {seen:?}"
        );
        assert!(
            seen.iter()
                .any(|t| t.contains("input.nack") && t.contains("user-input")),
            "interrupt NACKed without ending Live: {seen:?}"
        );
        assert!(seen.iter().any(|t| t.contains("live.stop")), "{seen:?}");
        let events = events.lock().unwrap();
        let states: Vec<LiveState> = events
            .iter()
            .filter_map(|e| match e {
                SessionEvent::LiveStatus { state, .. } => Some(*state),
                _ => None,
            })
            .collect();
        assert_eq!(
            states,
            vec![
                LiveState::Listening,
                LiveState::AgentSpeaking,
                LiveState::Listening,
                LiveState::Stopping,
                LiveState::Off
            ],
            "events: {events:?}"
        );
        assert!(events.iter().any(|e| matches!(
            e,
            SessionEvent::LiveTranscript { role: LiveRole::Agent, text, .. } if text == "hello"
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            SessionEvent::LiveAudioOut { pcm, sample_rate: 24000, .. } if pcm == &vec![7, 0, 6, 0]
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            SessionEvent::LiveActivity {
                who: LiveRole::Agent,
                interrupted: true,
                ..
            }
        )));
        // Transcript text never reaches the log.
        assert!(!events.iter().any(|e| matches!(
            e,
            SessionEvent::LogLine { message, .. } if message.contains("hello")
        )));
    }

    #[test]
    fn live_refusal_fails_with_reason_and_sends_no_audio() {
        let (mut engine, cmd_tx, _confirm_tx, events) = live_test_engine();
        let (client_end, brain_end) = mem_pair();
        let brain = fake_live_brain(brain_end, true);
        let gui = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            let _ = cmd_tx.send(GuiCommand::LiveAudioIn { pcm: vec![1, 0] });
        });
        let mut client = live_test_client(client_end);
        let mut tracker = LiveTracker::default();
        // Starting is what run_live emits before drive_live_client.
        engine.emit_live_status(
            "live2",
            &mut tracker,
            LiveState::Starting,
            None,
            None,
            None,
            None,
        );
        engine.drive_live_client(
            &mut client,
            "live2",
            Some("fake:fixture"),
            false,
            &mut tracker,
        );
        drop(client);
        gui.join().unwrap();
        let (_seen, kinds) = brain.join().unwrap();
        assert!(!kinds.contains(&2), "no mic audio after refusal: {kinds:?}");
        let events = events.lock().unwrap();
        assert!(
            events.iter().any(|e| matches!(
                e,
                SessionEvent::LiveStatus { state: LiveState::Failed, error: Some(err), .. } if err == "no key"
            )),
            "events: {events:?}"
        );
    }
}
