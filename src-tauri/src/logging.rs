//! Parwaz structured logging core (Lane A, logs update).
//!
//! One logger for the whole host: every entry has a level, a source
//! tag, a short message and an optional detail. Entries live in an
//! in-memory ring buffer (newest last), are appended to rotating
//! files under the log dir (`%APPDATA%\Parwaz\logs\` on Windows —
//! resolved in lib.rs, temp dir fallback), and are pushed live to
//! the UI through a sink callback lib.rs wires to the Tauri event
//! `parwaz://log`.
//!
//! Contract (other lanes build against this; DTOs are in lib.rs):
//! - `LogEntry { id: u64, ts_ms: i64, level, source, message, detail }`
//!   with level one of "debug" | "info" | "warn" | "error".
//! - Commands (lib.rs): get_logs / clear_logs / export_logs /
//!   open_log_folder / log_stats / copy_diagnostics / frontend_log.
//! - Live event: `parwaz://log`, payload = one LogEntry.
//!
//! Privacy rules enforced here, before anything is stored:
//! - [`redact`] strips API keys / tokens / Bearer credentials /
//!   secret-looking `key=value` pairs / long hex & base64 runs /
//!   URL credentials / home-directory user names from message+detail.
//! - Message/detail are length-capped, so a screenshot (base64) or a
//!   whole task text can never land in the log even if a caller
//!   passes one by mistake. Callers must still only log short
//!   command kinds/results, never task content or screen content.
//!
//! Brain stderr: the brain child process is spawned inside
//! crates/parwaz-session (out of this lane's scope), so its stderr
//! cannot be piped from here. Session/brain lines already reach the
//! host as `SessionEvent::LogLine` and lib.rs routes those into
//! this logger. For a direct route, Lane C can call
//! [`log_brain_line`] (re-exported at the crate root) from anywhere
//! in src-tauri: `crate::log_brain_line("warn", line)`.

use std::collections::VecDeque;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// Entries kept in memory for get_logs / log_stats / diagnostics.
pub const RING_CAPACITY: usize = 2000;
/// Rotate the current file once it would grow past this size.
pub const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
/// Total log files kept (parwaz.log + parwaz.log.1 ..= parwaz.log.4).
pub const MAX_FILES: usize = 5;
/// Hard caps so content payloads cannot flood the log.
pub const MAX_MESSAGE_CHARS: usize = 2000;
pub const MAX_DETAIL_CHARS: usize = 4000;

/// Current log file name inside the log dir.
pub const LOG_FILE_NAME: &str = "parwaz.log";

/// Known source tags. Unknown tags are still accepted (sanitised),
/// so UI sub-sources like "ui-settings" keep working.
#[allow(dead_code)] // documented tag set for other lanes / UI filters
pub const KNOWN_SOURCES: &[&str] = &[
    "app", "session", "brain", "provider", "voice", "live", "updater", "buddy", "window",
    "fastpath", "consent", "ui", "panic",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Debug,
    Info,
    Warn,
    Error,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Debug => "debug",
            Level::Info => "info",
            Level::Warn => "warn",
            Level::Error => "error",
        }
    }

    /// Parse a level string from the UI / brain. Unknown -> Info.
    pub fn parse(s: &str) -> Level {
        match s.trim().to_ascii_lowercase().as_str() {
            "debug" | "trace" => Level::Debug,
            "warn" | "warning" => Level::Warn,
            "error" | "fatal" | "critical" => Level::Error,
            _ => Level::Info,
        }
    }
}

#[derive(Debug, Clone)]
pub struct LogEntry {
    pub id: u64,
    pub ts_ms: i64,
    pub level: Level,
    pub source: String,
    pub message: String,
    pub detail: Option<String>,
}

#[derive(Debug, Clone)]
pub struct LogStats {
    pub error_count: usize,
    pub warn_count: usize,
    pub total: usize,
    pub log_dir: String,
}

/// Live-event sink: called with each new entry, outside the logger
/// lock (so a sink may safely call back into get_logs etc.).
pub type LogSink = Arc<dyn Fn(&LogEntry) + Send + Sync>;

struct Logger {
    ring: VecDeque<LogEntry>,
    next_id: u64,
    log_dir: Option<PathBuf>,
    file: Option<File>,
    file_bytes: u64,
    app_version: String,
    sink: Option<LogSink>,
}

impl Logger {
    fn new() -> Logger {
        Logger {
            ring: VecDeque::new(),
            next_id: 1,
            log_dir: None,
            file: None,
            file_bytes: 0,
            app_version: option_env!("CARGO_PKG_VERSION")
                .unwrap_or("unknown")
                .to_string(),
            sink: None,
        }
    }

    fn current_path(&self) -> Option<PathBuf> {
        self.log_dir.as_ref().map(|dir| dir.join(LOG_FILE_NAME))
    }

    /// Point the file writer at `dir` (created if needed), prune
    /// stale rotations, and rotate first if the existing current
    /// file is already at/over the size cap. File failures degrade
    /// to memory-only logging; they never break the app.
    fn set_log_dir(&mut self, dir: PathBuf) {
        if std::fs::create_dir_all(&dir).is_err() {
            self.log_dir = Some(dir);
            self.file = None;
            return;
        }
        prune_rotations(&dir);
        self.log_dir = Some(dir);
        self.file = None;
        self.file_bytes = self
            .current_path()
            .and_then(|p| std::fs::metadata(p).ok())
            .map(|m| m.len())
            .unwrap_or(0);
        if self.file_bytes >= MAX_FILE_BYTES {
            self.rotate();
        }
        self.open_file();
    }

    fn open_file(&mut self) {
        self.file = self.current_path().and_then(|path| {
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .ok()
        });
        if let Some(path) = self.current_path() {
            self.file_bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        }
    }

    /// parwaz.log -> parwaz.log.1 -> ... -> parwaz.log.4 (oldest
    /// dropped). Best-effort: a failed rename just truncates.
    fn rotate(&mut self) {
        self.file = None; // close before renaming (Windows locks)
        let Some(dir) = self.log_dir.clone() else {
            return;
        };
        let _ = std::fs::remove_file(dir.join(rotated_name(MAX_FILES - 1)));
        for index in (1..MAX_FILES - 1).rev() {
            let _ = std::fs::rename(
                dir.join(rotated_name(index)),
                dir.join(rotated_name(index + 1)),
            );
        }
        let current = dir.join(LOG_FILE_NAME);
        if std::fs::rename(&current, dir.join(rotated_name(1))).is_err() {
            let _ = std::fs::remove_file(&current);
        }
        self.file_bytes = 0;
    }

    fn append_line(&mut self, line: &str) {
        if self.log_dir.is_none() {
            return;
        }
        let needed = line.len() as u64 + 1;
        if self.file_bytes > 0 && self.file_bytes + needed > MAX_FILE_BYTES {
            self.rotate();
            self.open_file();
        }
        if self.file.is_none() {
            self.open_file();
        }
        if let Some(file) = self.file.as_mut() {
            // Flush per line: a crash must not lose the last error.
            if writeln!(file, "{line}").is_ok() && file.flush().is_ok() {
                self.file_bytes += needed;
            } else {
                self.file = None;
            }
        }
    }
}

fn logger() -> &'static Mutex<Logger> {
    static LOGGER: OnceLock<Mutex<Logger>> = OnceLock::new();
    LOGGER.get_or_init(|| Mutex::new(Logger::new()))
}

fn lock() -> std::sync::MutexGuard<'static, Logger> {
    logger().lock().unwrap_or_else(|e| e.into_inner())
}

/// Rotation file name for `index` (1 = previous file, higher =
/// older). Index 0 is the current file.
pub fn rotated_name(index: usize) -> String {
    if index == 0 {
        LOG_FILE_NAME.to_string()
    } else {
        format!("{LOG_FILE_NAME}.{index}")
    }
}

/// Delete parwaz.log.N files beyond the count cap (e.g. left by an
/// older build with a larger cap). Only our own file names.
fn prune_rotations(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if let Some(suffix) = name.strip_prefix(&format!("{LOG_FILE_NAME}.")) {
            if let Ok(index) = suffix.parse::<usize>() {
                if index >= MAX_FILES {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
    }
}

/// Initialise the logger. Safe to call more than once (later calls
/// update dir/version; the ring and id sequence are kept). Call
/// before the Tauri builder so startup errors are captured, then
/// [`set_sink`] once an AppHandle exists.
pub fn init(log_dir: Option<PathBuf>, app_version: &str) {
    let mut guard = lock();
    if !app_version.trim().is_empty() {
        guard.app_version = app_version.trim().to_string();
    }
    if let Some(dir) = log_dir {
        guard.set_log_dir(dir);
    }
}

/// Wire the live `parwaz://log` emitter (lib.rs, in setup).
pub fn set_sink(sink: LogSink) {
    lock().sink = Some(sink);
}

pub fn log_dir() -> Option<PathBuf> {
    lock().log_dir.clone()
}

/// Make sure the log dir exists on disk (for open_log_folder).
pub fn ensure_log_dir() -> Result<PathBuf, String> {
    let dir = log_dir().ok_or_else(|| "Log folder is not set up yet.".to_string())?;
    std::fs::create_dir_all(&dir)
        .map_err(|_| "Could not create the Parwaz log folder.".to_string())?;
    Ok(dir)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Sanitise a source tag: lowercase, [a-z0-9-_], max 32 chars.
/// Empty/invalid becomes "app" (frontend_log passes "ui" itself).
pub fn normalize_source(source: &str) -> String {
    let cleaned: String = source
        .trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .take(32)
        .collect();
    if cleaned.is_empty() {
        "app".to_string()
    } else {
        cleaned
    }
}

fn clean_text(input: &str, max_chars: usize) -> String {
    let redacted = redact(input);
    let mut out = String::with_capacity(redacted.len().min(max_chars * 2));
    for (count, ch) in redacted.chars().enumerate() {
        if count >= max_chars {
            out.push_str("…[truncated]");
            break;
        }
        // Keep newlines/tabs (detail), drop other control chars.
        if ch == '\n' || ch == '\t' || !ch.is_control() {
            out.push(ch);
        }
    }
    out.trim().to_string()
}

/// Record one entry: redact + cap, ring buffer, rotating file,
/// live sink. Returns the stored entry.
pub fn log(level: Level, source: &str, message: &str, detail: Option<&str>) -> LogEntry {
    let (entry, sink) = {
        let mut guard = lock();
        let entry = LogEntry {
            id: guard.next_id,
            ts_ms: now_ms(),
            level,
            source: normalize_source(source),
            message: clean_text(message, MAX_MESSAGE_CHARS),
            detail: detail
                .map(|d| clean_text(d, MAX_DETAIL_CHARS))
                .filter(|d| !d.is_empty()),
        };
        guard.next_id += 1;
        if guard.ring.len() >= RING_CAPACITY {
            guard.ring.pop_front();
        }
        guard.ring.push_back(entry.clone());
        let line = format_entry(&entry);
        guard.append_line(&line);
        (entry, guard.sink.clone())
    };
    if let Some(sink) = sink {
        sink(&entry);
    }
    entry
}

pub fn debug(source: &str, message: &str) {
    log(Level::Debug, source, message, None);
}

pub fn info(source: &str, message: &str) {
    log(Level::Info, source, message, None);
}

pub fn warn(source: &str, message: &str) {
    log(Level::Warn, source, message, None);
}

pub fn error(source: &str, message: &str) {
    log(Level::Error, source, message, None);
}

/// Route one brain stderr/stdout line into the log (source
/// "brain"). For Lane C: call this wherever brain output is read
/// inside src-tauri. Lines are redacted + capped like everything
/// else; blank lines are dropped.
pub fn log_brain_line(level: &str, line: &str) {
    let line = line.trim();
    if !line.is_empty() {
        log(Level::parse(level), "brain", line, None);
    }
}

/// Newest last. `limit = None` returns the whole ring buffer;
/// `Some(n)` returns at most the newest `n` entries.
pub fn get_logs(limit: Option<usize>) -> Vec<LogEntry> {
    let guard = lock();
    let total = guard.ring.len();
    let skip = match limit {
        Some(n) => total.saturating_sub(n),
        None => 0,
    };
    guard.ring.iter().skip(skip).cloned().collect()
}

/// Clear the in-memory ring AND the persisted log files (only our
/// own parwaz.log* names). Ids keep increasing; nothing is logged
/// for the clear itself, so the view really is empty afterwards.
pub fn clear_logs() {
    let mut guard = lock();
    guard.ring.clear();
    guard.file = None;
    if let Some(dir) = guard.log_dir.clone() {
        for index in 0..MAX_FILES {
            let _ = std::fs::remove_file(dir.join(rotated_name(index)));
        }
        prune_rotations(&dir);
    }
    guard.file_bytes = 0;
    guard.open_file();
}

/// Counts over the in-memory ring buffer (this session).
pub fn log_stats() -> LogStats {
    let guard = lock();
    LogStats {
        error_count: guard
            .ring
            .iter()
            .filter(|e| e.level == Level::Error)
            .count(),
        warn_count: guard.ring.iter().filter(|e| e.level == Level::Warn).count(),
        total: guard.ring.len(),
        log_dir: guard
            .log_dir
            .as_ref()
            .map(|d| d.display().to_string())
            .unwrap_or_default(),
    }
}

/// Full redacted log text: persisted files oldest-first when they
/// exist (covers earlier sessions beyond the ring buffer), else
/// the ring buffer. Everything in the files was redacted at write
/// time; the result is redacted once more as a belt-and-braces pass
/// in case a file was hand-edited.
pub fn export_logs() -> String {
    let (version, dir, ring_text) = {
        let guard = lock();
        let ring_text = guard
            .ring
            .iter()
            .map(format_entry)
            .collect::<Vec<_>>()
            .join("\n");
        (guard.app_version.clone(), guard.log_dir.clone(), ring_text)
    };
    let mut body = String::new();
    if let Some(dir) = dir {
        for index in (0..MAX_FILES).rev() {
            if let Ok(text) = std::fs::read_to_string(dir.join(rotated_name(index))) {
                let text = text.trim_end();
                if !text.is_empty() {
                    if !body.is_empty() {
                        body.push('\n');
                    }
                    body.push_str(text);
                }
            }
        }
    }
    if body.is_empty() {
        body = ring_text;
    }
    if body.is_empty() {
        body = "(no log entries yet)".to_string();
    }
    redact(&format!(
        "Parwaz logs — version {version}, exported {}\n{body}\n",
        format_ts_ms(now_ms())
    ))
}

/// Redacted diagnostics summary for copy/paste support reports:
/// app version, OS/arch, provider name only (never a key), log
/// folder + counts, and the most recent errors from this session.
pub fn diagnostics(provider: Option<&str>) -> String {
    let (version, stats, recent_errors) = {
        let guard = lock();
        let recent_errors: Vec<LogEntry> = guard
            .ring
            .iter()
            .rev()
            .filter(|e| e.level == Level::Error)
            .take(10)
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        (
            guard.app_version.clone(),
            log_stats_locked(&guard),
            recent_errors,
        )
    };
    let mut out = String::new();
    out.push_str("Parwaz diagnostics\n");
    out.push_str(&format!("Version: {version}\n"));
    out.push_str(&format!(
        "OS: {} ({})\n",
        std::env::consts::OS,
        std::env::consts::ARCH
    ));
    if let Some(provider) = provider.map(str::trim).filter(|p| !p.is_empty()) {
        out.push_str(&format!("Provider: {provider}\n"));
    }
    out.push_str(&format!("Log folder: {}\n", stats.log_dir));
    out.push_str(&format!(
        "This session: {} {}, {} {}, {} {}\n",
        stats.total,
        if stats.total == 1 { "entry" } else { "entries" },
        stats.warn_count,
        if stats.warn_count == 1 {
            "warning"
        } else {
            "warnings"
        },
        stats.error_count,
        if stats.error_count == 1 {
            "error"
        } else {
            "errors"
        },
    ));
    if recent_errors.is_empty() {
        out.push_str("Recent errors: none\n");
    } else {
        out.push_str("Recent errors:\n");
        for entry in &recent_errors {
            out.push_str(&format_entry(entry));
            out.push('\n');
        }
    }
    redact(&out)
}

fn log_stats_locked(guard: &Logger) -> LogStats {
    LogStats {
        error_count: guard
            .ring
            .iter()
            .filter(|e| e.level == Level::Error)
            .count(),
        warn_count: guard.ring.iter().filter(|e| e.level == Level::Warn).count(),
        total: guard.ring.len(),
        log_dir: guard
            .log_dir
            .as_ref()
            .map(|d| d.display().to_string())
            .unwrap_or_default(),
    }
}

/// Install a panic hook that records the panic (source "panic")
/// and then chains to the previous hook, so stderr behaviour is
/// unchanged. Only the panic message + source location are logged.
pub fn install_panic_hook() {
    static INSTALLED: OnceLock<()> = OnceLock::new();
    if INSTALLED.set(()).is_err() {
        return;
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let message = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "panic (non-string payload)".to_string()
        };
        let detail = info
            .location()
            .map(|loc| format!("{}:{}:{}", loc.file(), loc.line(), loc.column()));
        log(
            Level::Error,
            "panic",
            &format!("panic: {message}"),
            detail.as_deref(),
        );
        previous(info);
    }));
}

/// One-line rendering used in files, export and diagnostics.
/// Newlines inside message/detail are escaped so one entry is
/// always exactly one line on disk.
pub fn format_entry(entry: &LogEntry) -> String {
    let mut line = format!(
        "[{}] [{}] [{}] {}",
        format_ts_ms(entry.ts_ms),
        entry.level.as_str().to_ascii_uppercase(),
        entry.source,
        escape_line(&entry.message)
    );
    if let Some(detail) = &entry.detail {
        line.push_str(" | ");
        line.push_str(&escape_line(detail));
    }
    line
}

fn escape_line(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t")
}

/// UTC ISO-8601 with milliseconds, e.g. 2026-12-19T01:26:09.123Z.
/// Hand-rolled civil-date conversion; no chrono dependency.
pub fn format_ts_ms(ts_ms: i64) -> String {
    let secs = ts_ms.div_euclid(1000);
    let millis = ts_ms.rem_euclid(1000);
    let days = secs.div_euclid(86_400);
    let secs_of_day = secs.rem_euclid(86_400);
    let (hour, minute, second) = (
        secs_of_day / 3600,
        (secs_of_day % 3600) / 60,
        secs_of_day % 60,
    );
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

// ---------------------------------------------------------------------------
// Redaction
// ---------------------------------------------------------------------------

const REDACTED: &str = "[redacted]";

/// Strip secrets from text before storage. Covers: Bearer/Basic
/// credentials, `key=value` / `key: value` / JSON secret fields,
/// known API-key prefixes (sk-, AIza, ghp_, github_pat_, xox*-,
/// AKIA, glpat-, hf_, gsk_, xai-, pplx-, r8_, ya29.), JWTs, URL
/// credentials, long hex (>=32) and long base64/base64url runs
/// (>=40 mixed, >=200 any token run — screenshots), and the user
/// name inside home-directory paths.
pub fn redact(input: &str) -> String {
    let s = redact_url_credentials(input);
    let s = redact_auth_scheme(&s);
    let s = redact_key_values(&s);
    let s = redact_tokens(&s);
    redact_home_paths(&s)
}

fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | '+' | '=' | '~')
}

/// https://user:pass@host -> https://[redacted]@host
fn redact_url_credentials(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.find("://") {
        let after = &rest[pos + 3..];
        let authority_end = after
            .find(|c: char| matches!(c, '/' | '?' | '#' | ' ' | '\t' | '\n' | '"' | '\''))
            .unwrap_or(after.len());
        let authority = &after[..authority_end];
        if let Some(at) = authority.rfind('@') {
            if authority[..at].contains(':') {
                out.push_str(&rest[..pos + 3]);
                out.push_str(REDACTED);
                out.push('@');
                rest = &after[at + 1..];
                continue;
            }
        }
        out.push_str(&rest[..pos + 3]);
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Bearer <token> / Basic <base64> (case-insensitive scheme).
/// Every scheme occurrence is checked, so prose like "Bearer token
/// missing" cannot mask a real credential later in the same line.
fn redact_auth_scheme(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize; // byte offset already copied to out
    let mut search = 0usize;
    while search < input.len() {
        // Next occurrence of either scheme at/after `search`.
        let next = ["bearer", "basic"]
            .iter()
            .filter_map(|scheme| {
                lower[search..]
                    .find(scheme)
                    .map(|rel| (search + rel, *scheme))
            })
            .min_by_key(|(pos, _)| *pos);
        let Some((start, scheme)) = next else { break };
        let before_ok = start == 0
            || !input[..start]
                .chars()
                .next_back()
                .map(|c| c.is_ascii_alphanumeric())
                .unwrap_or(false);
        let scheme_end = start + scheme.len();
        let after = &input[scheme_end..];
        let spaces = after.len() - after.trim_start_matches([' ', '\t']).len();
        let mut redacted = false;
        if before_ok && spaces > 0 {
            let token_start = scheme_end + spaces;
            let token_len = input[token_start..]
                .chars()
                .take_while(|c| is_token_char(*c))
                .map(|c| c.len_utf8())
                .sum::<usize>();
            let token = &input[token_start..token_start + token_len];
            let looks_secret = token.len() >= 10
                && (token.chars().any(|c| c.is_ascii_digit())
                    || token.contains(['-', '_', '.', '/', '+', '='])
                    || token.len() >= 16);
            if looks_secret {
                out.push_str(&input[cursor..token_start]);
                out.push_str(REDACTED);
                cursor = token_start + token_len;
                search = cursor;
                redacted = true;
            }
        }
        if !redacted {
            search = scheme_end;
        }
    }
    out.push_str(&input[cursor..]);
    out
}

/// Is this key name secret-bearing? Segment-based so "token_count"
/// and "secretary" do not count, but "owner_token", "authToken",
/// "api_key", "x-goog-api-key", "client_secret" do.
fn is_secret_key(key: &str) -> bool {
    // Split into segments on _/- and camelCase humps.
    let mut segments: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut prev_lower = false;
    for ch in key.chars() {
        if ch == '_' || ch == '-' {
            if !current.is_empty() {
                segments.push(std::mem::take(&mut current));
            }
            prev_lower = false;
        } else if ch.is_ascii_uppercase() && prev_lower {
            if !current.is_empty() {
                segments.push(std::mem::take(&mut current));
            }
            current.push(ch.to_ascii_lowercase());
            prev_lower = false;
        } else {
            current.push(ch.to_ascii_lowercase());
            prev_lower = ch.is_ascii_lowercase() || ch.is_ascii_digit();
        }
    }
    if !current.is_empty() {
        segments.push(current);
    }
    // token_count / token_type / secret_name etc. are metadata.
    if let Some(last) = segments.last() {
        if matches!(
            last.as_str(),
            "count"
                | "total"
                | "limit"
                | "usage"
                | "used"
                | "remaining"
                | "type"
                | "name"
                | "id"
                | "expiry"
                | "expired"
                | "expires"
        ) && segments.len() > 1
        {
            return false;
        }
    }
    let joined: String = segments.concat();
    if [
        "apikey",
        "privatekey",
        "accesskey",
        "clientsecret",
        "secretkey",
        "sessionkey",
        "setcookie",
    ]
    .iter()
    .any(|marker| joined.contains(marker))
    {
        return true;
    }
    segments.iter().any(|seg| {
        matches!(
            seg.as_str(),
            "token"
                | "secret"
                | "password"
                | "passwd"
                | "pwd"
                | "credential"
                | "credentials"
                | "authorization"
                | "cookie"
                | "apikey"
        )
    })
}

/// key=value / key: value / "key": "value" for secret keys.
fn redact_key_values(input: &str) -> String {
    let bytes: Vec<(usize, char)> = input.char_indices().collect();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize; // index into bytes
    let mut copied_up_to = 0usize; // byte offset already pushed
    while i < bytes.len() {
        let (start, ch) = bytes[i];
        if !(ch.is_ascii_alphabetic() || ch == '_') {
            i += 1;
            continue;
        }
        // Read a key word [A-Za-z0-9_-].
        let mut j = i;
        while j < bytes.len() {
            let c = bytes[j].1;
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                j += 1;
            } else {
                break;
            }
        }
        let key_end = if j < bytes.len() {
            bytes[j].0
        } else {
            input.len()
        };
        let key = &input[start..key_end];
        if !is_secret_key(key) {
            i = j;
            continue;
        }
        // Optional closing quote (JSON), spaces, then '=' or ':'.
        let mut k = j;
        if k < bytes.len() && bytes[k].1 == '"' {
            k += 1;
        }
        while k < bytes.len() && matches!(bytes[k].1, ' ' | '\t') {
            k += 1;
        }
        if k >= bytes.len() || !matches!(bytes[k].1, '=' | ':') {
            i = j;
            continue;
        }
        k += 1;
        while k < bytes.len() && matches!(bytes[k].1, ' ' | '\t') {
            k += 1;
        }
        if k >= bytes.len() {
            break;
        }
        // Value: quoted string, or a run up to whitespace/,/;/)/]/}.
        let (value_start, value_end, next_i) = if matches!(bytes[k].1, '"' | '\'') {
            let quote = bytes[k].1;
            let vs = bytes[k].0 + 1;
            let mut m = k + 1;
            while m < bytes.len() && bytes[m].1 != quote && bytes[m].1 != '\n' {
                m += 1;
            }
            let ve = if m < bytes.len() {
                bytes[m].0
            } else {
                input.len()
            };
            (vs, ve, if m < bytes.len() { m + 1 } else { m })
        } else {
            let vs = bytes[k].0;
            let mut m = k;
            while m < bytes.len()
                && !matches!(
                    bytes[m].1,
                    ' ' | '\t' | '\n' | '\r' | ',' | ';' | ')' | ']' | '}' | '"' | '\''
                )
            {
                m += 1;
            }
            let ve = if m < bytes.len() {
                bytes[m].0
            } else {
                input.len()
            };
            (vs, ve, m)
        };
        let value = &input[value_start..value_end];
        let keep = value.is_empty()
            || matches!(
                value.to_ascii_lowercase().as_str(),
                "true"
                    | "false"
                    | "null"
                    | "none"
                    | "missing"
                    | "redacted"
                    | "[redacted]"
                    | "bearer"
                    | "basic"
            );
        if keep {
            i = next_i.max(j);
            continue;
        }
        out.push_str(&input[copied_up_to..value_start]);
        out.push_str(REDACTED);
        copied_up_to = value_end;
        i = next_i.max(j);
    }
    out.push_str(&input[copied_up_to..]);
    out
}

const KEY_PREFIXES: &[&str] = &[
    "sk-proj-",
    "sk-",
    "AIza",
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "github_pat_",
    "xoxb-",
    "xoxp-",
    "xoxa-",
    "xoxr-",
    "xoxs-",
    "AKIA",
    "ASIA",
    "glpat-",
    "hf_",
    "gsk_",
    "xai-",
    "pplx-",
    "r8_",
    "ya29.",
];

fn token_looks_secret(token: &str) -> bool {
    if token.len() < 12 {
        return false;
    }
    for prefix in KEY_PREFIXES {
        if let Some(rest) = token.strip_prefix(prefix) {
            // AIza/AKIA-style keys are long; require a real tail so
            // ordinary words starting with the prefix survive.
            let min_tail = if prefix.len() <= 3 { 12 } else { 8 };
            if rest.len() >= min_tail && rest.chars().all(|c| is_token_char(c) && c != '/') {
                return true;
            }
        }
    }
    // JWT: eyJ.... .... ....
    if token.starts_with("eyJ") && token.matches('.').count() >= 2 && token.len() >= 30 {
        return true;
    }
    let has_digit = token.chars().any(|c| c.is_ascii_digit());
    let has_lower = token.chars().any(|c| c.is_ascii_lowercase());
    let has_upper = token.chars().any(|c| c.is_ascii_uppercase());
    // Long hex (owner tokens, hex API keys). Pure numbers survive.
    if token.len() >= 32
        && has_digit
        && token.chars().all(|c| c.is_ascii_hexdigit())
        && token.chars().any(|c| matches!(c, 'a'..='f' | 'A'..='F'))
    {
        return true;
    }
    // Long base64 / base64url runs. A >=200-char token run is a
    // payload (screenshot/data URI), never a word worth keeping.
    let base64ish = token
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '-' | '_'));
    if base64ish && has_digit && has_lower {
        if token.len() >= 200 {
            return true;
        }
        if token.len() >= 64 && has_upper {
            return true;
        }
        if token.len() >= 40 && has_upper {
            return true;
        }
        // Shorter padded base64 with full alphabet mix.
        if token.len() >= 24 && has_upper && token.ends_with('=') {
            return true;
        }
    }
    false
}

/// Scan whitespace/punctuation-delimited tokens for secret shapes.
fn redact_tokens(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.char_indices().peekable();
    while let Some((start, ch)) = chars.next() {
        if !is_token_char(ch) {
            out.push(ch);
            continue;
        }
        let mut end = start + ch.len_utf8();
        while let Some(&(pos, c)) = chars.peek() {
            if is_token_char(c) {
                end = pos + c.len_utf8();
                chars.next();
            } else {
                break;
            }
        }
        let token = &input[start..end];
        // Trim trailing sentence punctuation from the candidate so
        // "key." / "path/" shapes are judged on their core, and the
        // punctuation survives redaction.
        let core_len = token.trim_end_matches(['.', ',', ':', ';']).len().max(0);
        let (core, tail) = token.split_at(core_len);
        if token_looks_secret(core) {
            out.push_str(REDACTED);
            out.push_str(tail);
        } else {
            out.push_str(token);
        }
    }
    out
}

/// C:\Users\<name>\, C:/Users/<name>/, /home/<name>/, /Users/<name>/
/// -> user name replaced (diagnostics get pasted publicly).
fn redact_home_paths(input: &str) -> String {
    let mut out = input.to_string();
    for marker in ["\\Users\\", "/Users/", "/home/"] {
        let mut result = String::with_capacity(out.len());
        let mut rest = out.as_str();
        while let Some(pos) = rest.find(marker) {
            let after = &rest[pos + marker.len()..];
            let seg_len = after
                .find(|c: char| matches!(c, '/' | '\\' | ' ' | '\t' | '\n' | '"' | '\''))
                .unwrap_or(after.len());
            if seg_len == 0 {
                break;
            }
            result.push_str(&rest[..pos + marker.len()]);
            result.push_str(REDACTED);
            rest = &after[seg_len..];
        }
        result.push_str(rest);
        out = result;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_known_key_prefixes() {
        for secret in [
            "sk-1234567890abcdefghij",
            "sk-proj-1234567890abcdefghij",
            "AIzaSyA1234567890abcdefghijklmnopqrstu",
            "ghp_1234567890abcdefghij",
            "github_pat_11ABCDEFG0aBcDeFgHiJkL",
            "xoxb-1234567890-abcdefghij",
            "AKIAIOSFODNN7EXAMPLE",
            "glpat-1234567890abcdefghij",
            "hf_1234567890abcdefghij",
            "gsk_1234567890abcdefghij",
        ] {
            let out = redact(&format!("failed with key {secret} retry"));
            assert!(!out.contains(secret), "leaked {secret}: {out}");
            assert!(out.contains(REDACTED), "no marker for {secret}: {out}");
        }
    }

    #[test]
    fn redacts_bearer_and_basic() {
        let out = redact("Authorization: Bearer abc123DEF456ghi789 HTTP 401");
        assert!(!out.contains("abc123DEF456ghi789"), "{out}");
        assert!(out.contains("Bearer [redacted]"), "{out}");
        let out = redact("basic dXNlcjpwYXNzd29yZA== rejected");
        assert!(!out.contains("dXNlcjpwYXNzd29yZA"), "{out}");
        // Ordinary prose survives.
        assert_eq!(redact("basic auth failed"), "basic auth failed");
        assert_eq!(redact("Bearer token missing"), "Bearer token missing");
        // Prose first must not mask a real credential later.
        let out = redact("Bearer token missing; retrying with Bearer abc123DEF456ghi789");
        assert!(!out.contains("abc123DEF456ghi789"), "{out}");
    }

    #[test]
    fn redacts_key_value_pairs() {
        for (input, secret) in [
            ("api_key=supersecretvalue1", "supersecretvalue1"),
            ("API_KEY: supersecretvalue1", "supersecretvalue1"),
            ("\"api_key\": \"supersecretvalue1\"", "supersecretvalue1"),
            ("owner_token=abc123def456", "abc123def456"),
            ("authToken: abc123def456", "abc123def456"),
            ("FREEFALL_BRAIN_TOKEN=abc123def456", "abc123def456"),
            ("password=hunter2hunter2", "hunter2hunter2"),
            ("client_secret='shhh-secret-1'", "shhh-secret-1"),
            (
                "x-goog-api-key: AIzaSyA1234567890abcdefghij",
                "AIzaSyA1234567890abcdefghij",
            ),
        ] {
            let out = redact(input);
            assert!(!out.contains(secret), "leaked in {input}: {out}");
        }
        // Metadata keys are not secrets.
        assert_eq!(redact("token_count: 1234"), "token_count: 1234");
        assert_eq!(redact("provider: gemini"), "provider: gemini");
        assert_eq!(redact("secretary: present"), "secretary: present");
    }

    #[test]
    fn redacts_jwt_hex_and_base64() {
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";
        assert!(!redact(&format!("jwt {jwt}")).contains(jwt));
        let hex = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        assert!(!redact(&format!("owner {hex}")).contains(hex));
        let b64 = "aGVsbG8td29ybGQtc2VjcmV0LWtleS0xMjM0NTY3ODkwQUJD";
        assert!(!redact(&format!("blob {b64}")).contains(b64));
        // Screenshot-style payload.
        let shot = "iVBORw0KGgoAAAANSUhEUg".repeat(30);
        assert!(!redact(&format!("data:image/png;base64,{shot}")).contains(&shot));
    }

    #[test]
    fn redacts_url_credentials_and_home_paths() {
        let out = redact("GET https://user:p4ssw0rd@example.com/v1 failed");
        assert!(!out.contains("p4ssw0rd"), "{out}");
        assert!(out.contains("https://[redacted]@example.com"), "{out}");
        let out = redact(r"config at C:\Users\badar\AppData\Roaming\Parwaz");
        assert!(!out.contains("badar"), "{out}");
        let out = redact("config at /home/badar/.config/parwaz");
        assert!(!out.contains("badar"), "{out}");
    }

    #[test]
    fn keeps_ordinary_log_lines() {
        for line in [
            "brain ready provider=gemini verified=true",
            "command cmd-42 ok",
            "task failed: brain would not start (HTTP 429)",
            "mode set to drive",
            "version 0.1.1 on windows x86_64",
            "GET https://generativelanguage.googleapis.com/v1beta/models/gemini-3.5-flash-lite:generateContent",
        ] {
            assert_eq!(redact(line), line, "mangled: {line}");
        }
    }

    #[test]
    fn level_parse_and_source_normalise() {
        assert_eq!(Level::parse("ERROR"), Level::Error);
        assert_eq!(Level::parse("warning"), Level::Warn);
        assert_eq!(Level::parse("nonsense"), Level::Info);
        assert_eq!(normalize_source(" UI-Settings "), "ui-settings");
        assert_eq!(normalize_source("!!!"), "app");
        assert_eq!(normalize_source("brain"), "brain");
    }

    #[test]
    fn timestamp_formatting() {
        assert_eq!(format_ts_ms(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(format_ts_ms(1_700_000_000_123), "2023-11-14T22:13:20.123Z");
        assert_eq!(format_ts_ms(-1), "1969-12-31T23:59:59.999Z");
    }

    #[test]
    fn rotation_naming() {
        assert_eq!(rotated_name(0), "parwaz.log");
        assert_eq!(rotated_name(1), "parwaz.log.1");
        assert_eq!(rotated_name(MAX_FILES - 1), "parwaz.log.4");
    }

    #[test]
    fn ring_buffer_caps_and_orders() {
        // Exercise the ring logic on a local Logger so the global
        // logger (shared across tests) is not polluted.
        let mut logger = Logger::new();
        for id in 1..=(RING_CAPACITY as u64 + 5) {
            if logger.ring.len() >= RING_CAPACITY {
                logger.ring.pop_front();
            }
            logger.ring.push_back(LogEntry {
                id,
                ts_ms: id as i64,
                level: Level::Info,
                source: "app".into(),
                message: format!("m{id}"),
                detail: None,
            });
        }
        assert_eq!(logger.ring.len(), RING_CAPACITY);
        assert_eq!(logger.ring.front().unwrap().id, 6);
        assert_eq!(logger.ring.back().unwrap().id, RING_CAPACITY as u64 + 5);
    }

    #[test]
    fn file_rotation_and_clear() {
        let dir = std::env::temp_dir().join(format!(
            "parwaz-logging-test-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let mut logger = Logger::new();
        logger.set_log_dir(dir.clone());
        // A stale over-cap rotation is pruned on init.
        std::fs::write(dir.join("parwaz.log.9"), "stale").unwrap();
        logger.set_log_dir(dir.clone());
        assert!(!dir.join("parwaz.log.9").exists());

        logger.append_line("first line");
        // Force rotation by pretending the file is full.
        logger.file_bytes = MAX_FILE_BYTES;
        logger.append_line("second line");
        assert_eq!(
            std::fs::read_to_string(dir.join("parwaz.log.1"))
                .unwrap()
                .trim(),
            "first line"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("parwaz.log"))
                .unwrap()
                .trim(),
            "second line"
        );
        drop(logger);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn entry_format_is_one_line() {
        let entry = LogEntry {
            id: 7,
            ts_ms: 0,
            level: Level::Warn,
            source: "brain".into(),
            message: "line one\nline two".into(),
            detail: Some("detail\twith\ttabs".into()),
        };
        let line = format_entry(&entry);
        assert!(!line.contains('\n'), "{line}");
        assert!(
            line.starts_with("[1970-01-01T00:00:00.000Z] [WARN] [brain] "),
            "{line}"
        );
    }

    #[test]
    fn clean_text_caps_and_redacts() {
        let long = "x".repeat(MAX_MESSAGE_CHARS + 500);
        let cleaned = clean_text(&long, MAX_MESSAGE_CHARS);
        assert!(cleaned.chars().count() <= MAX_MESSAGE_CHARS + 20);
        assert!(cleaned.ends_with("…[truncated]"));
        assert_eq!(
            clean_text("key sk-1234567890abcdefghij", 2000),
            "key [redacted]"
        );
    }
}
