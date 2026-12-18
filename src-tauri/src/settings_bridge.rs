//! Settings bridge for Parwaz (Lane J): UI settings ⇄ brain config.
//!
//! One source of truth on disk, two files in `%APPDATA%\Parwaz\`
//! (non-Windows dev: `$XDG_CONFIG_HOME/parwaz` or `~/.config/parwaz`;
//! `PARWAZ_CONFIG_DIR` overrides both, for dev/tests):
//!
//! * `config.toml` — what the brain reads. The coordinator must spawn
//!   the brain with `--config <config_path()>` (the brain's own default
//!   search path is `~/.config/freefall/config.toml`, which Parwaz does
//!   not use). Brain keys (`provider`, `decider`, `stt`, safety, …) sit
//!   at the top level exactly as `brain/src/freefall/config.py` expects;
//!   the full UI settings ride along in a `[parwaz]` table, which the
//!   brain's loader ignores. Unknown keys already in the file (hand
//!   edits) are preserved across saves; comments are not (the file is
//!   re-serialised) — a header comment says so. API keys are NEVER
//!   written here; they live in Credential Manager (see secrets.rs).
//! * `client.json` — the client store: the same UI settings as JSON, so
//!   the shell/UI can load without parsing TOML. Written atomically
//!   together with `config.toml` on every save.
//!
//! UI payloads mirror `ui/src/store.ts` `Settings` (camelCase) plus two
//! optional fields: `providerAccountId` (Cloudflare) and `baseUrl`
//! (Advanced override for the selected provider). `keySavedFor` is
//! accepted for compatibility and always cleared — key presence comes
//! from `list_api_key_status`, never from settings.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::secrets::{self, ProviderInfo, ProviderKind};

/// Brain config file name inside the Parwaz config dir.
pub const CONFIG_FILE: &str = "config.toml";
/// Client-store file name inside the Parwaz config dir.
pub const CLIENT_FILE: &str = "client.json";

const MAX_CONFIG_BYTES: u64 = 1024 * 1024; // same cap the brain applies
const TEST_TIMEOUT: Duration = Duration::from_secs(20);
/// 1x1 transparent PNG, base64. The test ping sends this synthetic image
/// (never a screenshot) so vision support is exercised too.
const SYNTHETIC_PNG_B64: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8Xw8AAwMCAO+ip1sAAAAASUVORK5CYII=";
const PING_PROMPT: &str = "Reply with the single word OK.";

// ---------------------------------------------------------------------------
// Paths
// ---------------------------------------------------------------------------

/// `%APPDATA%\Parwaz` on Windows; XDG config dir elsewhere.
/// `PARWAZ_CONFIG_DIR` overrides (dev/tests only).
pub fn parwaz_config_dir() -> Result<PathBuf, String> {
    if let Ok(dir) = std::env::var("PARWAZ_CONFIG_DIR") {
        if !dir.trim().is_empty() {
            return Ok(PathBuf::from(dir));
        }
    }
    #[cfg(windows)]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            if !appdata.trim().is_empty() {
                return Ok(PathBuf::from(appdata).join("Parwaz"));
            }
        }
        if let Ok(profile) = std::env::var("USERPROFILE") {
            if !profile.trim().is_empty() {
                return Ok(PathBuf::from(profile)
                    .join("AppData")
                    .join("Roaming")
                    .join("Parwaz"));
            }
        }
        Err("Could not find your AppData folder (%APPDATA% is not set).".to_string())
    }
    #[cfg(not(windows))]
    {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            if !xdg.trim().is_empty() {
                return Ok(PathBuf::from(xdg).join("parwaz"));
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            if !home.trim().is_empty() {
                return Ok(PathBuf::from(home).join(".config").join("parwaz"));
            }
        }
        Err("Could not find a config folder ($HOME is not set).".to_string())
    }
}

/// Path the coordinator passes to the brain as `--config <path>`.
pub fn config_path() -> Result<PathBuf, String> {
    Ok(parwaz_config_dir()?.join(CONFIG_FILE))
}

/// Path of the JSON client store.
pub fn client_store_path() -> Result<PathBuf, String> {
    Ok(parwaz_config_dir()?.join(CLIENT_FILE))
}

// ---------------------------------------------------------------------------
// Settings (mirrors ui/src/store.ts)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub theme: String, // "light" | "dark" (light first, never follow Windows)
    pub provider_id: String,
    pub model: String,        // "" = catalog default for the provider
    pub decider: String,      // "local" | "structured" | explicit brain spec
    pub stt: String,          // "local" | "gemini" | "openai" | "groq" | "off" | spec
    pub stt_language: String, // ISO code, "" = detect
    pub spoken_replies: bool,
    pub default_mode: String, // dry-run | background | drive | guide
    pub allow_drive: bool,
    pub confirm_risky: bool,
    pub risk_check: bool,
    pub max_turns: u32, // 0 = mode default
    pub max_seconds: f64,
    pub perch_side: String,
    pub antics: String,
    pub flight_speed: String,
    pub bubble_verbosity: String,
    pub let_model_see_parwaz: bool,
    pub share_scope: String,
    pub display: String,
    pub log_sessions: bool,
    pub shortcut_talk: String,
    pub shortcut_open: String,
    pub start_at_sign_in: bool,
    pub check_updates: bool,
    /// Deprecated Phase-0 field; accepted, always cleared, never trusted.
    pub key_saved_for: Vec<String>,
    /// Cloudflare account ID (identifier, not a secret; never logged).
    pub provider_account_id: String,
    /// Advanced base-URL override for the selected provider; "" = catalog.
    pub base_url: String,
    /// Standing fallback-provider consent (consent keys, e.g. "groq",
    /// "openrouter:google"): companies the user allows as planner
    /// fallbacks in Settings. Mapped to
    /// FREEFALL_PROVIDER_FALLBACK_CONSENT by lib.rs (union with any
    /// per-task consent-card ticks). Empty = primary only, ever.
    /// Wire shape is the UI's `Record<string, boolean>`; the host's
    /// own older list shape is still accepted on read (see
    /// `fallback_consent_serde`).
    #[serde(with = "fallback_consent_serde")]
    pub fallback_consent: Vec<String>,
    /// Spoken-replies voice spec: "" = derive from spoken_replies
    /// (sapi when on, off when off), else "off" | "sapi" | explicit
    /// brain TTS spec. Mapped to FREEFALL_TTS by lib.rs.
    pub tts: String,
    /// Live mode (0.1.3, ui/LIVE-CONTRACT.md): buddy click starts a
    /// continuous voice+screen session. On by default, but a session
    /// only ever starts on an explicit click / Start Live press.
    pub live_enabled: bool,
    /// Which company Live streams to: "gemini-live" (Google, default)
    /// or "openai-realtime" (OpenAI).
    pub live_provider: String,
    /// Per-provider Live model override; absent/empty = provider
    /// default model (see `live_default_model`).
    pub live_models: BTreeMap<String, String>,
    /// Microphone device id for Live (cpal id from list_mic_devices);
    /// "" = system default microphone.
    pub live_mic_device_id: String,
}

impl Default for Settings {
    fn default() -> Self {
        // Matches DEFAULTS in ui/src/store.ts.
        Settings {
            theme: "light".into(),
            provider_id: "gemini".into(),
            model: String::new(),
            decider: "local".into(),
            stt: "local".into(),
            stt_language: String::new(),
            spoken_replies: false,
            default_mode: "dry-run".into(),
            allow_drive: false,
            confirm_risky: true,
            risk_check: true,
            max_turns: 0,
            max_seconds: 120.0,
            perch_side: "right".into(),
            antics: "normal".into(),
            flight_speed: "normal".into(),
            bubble_verbosity: "normal".into(),
            let_model_see_parwaz: false,
            share_scope: "screen".into(),
            display: "cursor".into(),
            log_sessions: false,
            shortcut_talk: "Ctrl+Space".into(),
            shortcut_open: "Ctrl+Shift+Space".into(),
            start_at_sign_in: false,
            check_updates: true,
            key_saved_for: Vec::new(),
            provider_account_id: String::new(),
            base_url: String::new(),
            fallback_consent: Vec::new(),
            tts: String::new(),
            live_enabled: true,
            live_provider: "gemini-live".into(),
            live_models: BTreeMap::new(),
            live_mic_device_id: String::new(),
        }
    }
}

/// `fallbackConsent` wire shape: the UI sends/reads a
/// `Record<string, boolean>` (ticked companies), the host keeps a
/// list of consent keys. Accept both shapes on read (older host
/// client.json files hold the list), always write the UI's record
/// shape so `get_settings` hydrates Settings correctly. Without
/// this, serde rejected every UI `save_settings` payload outright.
mod fallback_consent_serde {
    use std::collections::BTreeMap;

    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S>(keys: &Vec<String>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let record: BTreeMap<&str, bool> = keys.iter().map(|k| (k.as_str(), true)).collect();
        record.serialize(serializer)
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Shape {
            Record(BTreeMap<String, bool>),
            List(Vec<String>),
        }
        Ok(match Shape::deserialize(deserializer)? {
            Shape::Record(record) => record
                .into_iter()
                .filter(|(_, ticked)| *ticked)
                .map(|(key, _)| key)
                .collect(),
            Shape::List(keys) => keys,
        })
    }
}

fn one_of(value: &str, allowed: &[&str], fallback: &str) -> String {
    let v = value.trim().to_ascii_lowercase();
    if allowed.contains(&v.as_str()) {
        v
    } else {
        fallback.to_string()
    }
}

/// Validate + normalise settings from the UI. Unknown enum values fall
/// back to safe defaults; structurally bad values (unknown provider,
/// cleartext base URL, …) are errors the UI can show.
pub fn normalize(mut s: Settings) -> Result<Settings, String> {
    s.theme = one_of(&s.theme, &["light", "dark"], "light");
    s.provider_id = s.provider_id.trim().to_ascii_lowercase();
    if s.provider_id != "demo" && secrets::provider_info(&s.provider_id).is_none() {
        return Err(format!(
            "Unknown provider \"{}\". Pick a provider from Settings.",
            s.provider_id
        ));
    }
    // Store the canonical id so aliases (qwen/hf/claude) converge.
    if let Some(info) = secrets::provider_info(&s.provider_id) {
        s.provider_id = info.id.to_string();
    }
    s.model = s.model.trim().to_string();
    if s.model.len() > 256 || s.model.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("That model name does not look right.".to_string());
    }
    s.decider = s.decider.trim().to_string();
    if s.decider.is_empty() {
        s.decider = "local".into();
    }
    s.stt = s.stt.trim().to_string();
    if s.stt.is_empty() {
        s.stt = "local".into();
    }
    s.stt_language = s.stt_language.trim().to_ascii_lowercase();
    if !s.stt_language.is_empty()
        && (s.stt_language.len() > 8
            || !s
                .stt_language
                .chars()
                .all(|c| c.is_ascii_alphabetic() || c == '-'))
    {
        return Err("That language code does not look right.".to_string());
    }
    s.default_mode = one_of(
        &s.default_mode,
        &["dry-run", "background", "drive", "guide"],
        "dry-run",
    );
    if s.default_mode == "drive" && !s.allow_drive {
        // Drive as the default requires the explicit Allow Drive switch.
        s.default_mode = "dry-run".into();
    }
    s.max_turns = s.max_turns.min(50);
    if !s.max_seconds.is_finite() {
        s.max_seconds = 120.0;
    }
    s.max_seconds = s.max_seconds.clamp(10.0, 1800.0);
    s.perch_side = one_of(&s.perch_side, &["left", "right"], "right");
    s.antics = one_of(&s.antics, &["calm", "normal", "playful"], "normal");
    s.flight_speed = one_of(&s.flight_speed, &["slow", "normal", "fast"], "normal");
    s.bubble_verbosity = one_of(&s.bubble_verbosity, &["normal", "quiet"], "normal");
    s.share_scope = one_of(&s.share_scope, &["screen", "app"], "screen");
    s.display = s.display.trim().to_string();
    if s.display.is_empty() || s.display.len() > 64 {
        s.display = "cursor".into();
    }
    for shortcut in [&mut s.shortcut_talk, &mut s.shortcut_open] {
        *shortcut = shortcut.trim().chars().take(64).collect();
    }
    if s.shortcut_talk.is_empty() {
        s.shortcut_talk = "Ctrl+Space".into();
    }
    if s.shortcut_open.is_empty() {
        s.shortcut_open = "Ctrl+Shift+Space".into();
    }
    s.key_saved_for = Vec::new();
    s.provider_account_id = s.provider_account_id.trim().to_string();
    if s.provider_account_id.len() > 128
        || !s
            .provider_account_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err("That account ID does not look right.".to_string());
    }
    s.base_url = s.base_url.trim().trim_end_matches('/').to_string();
    if !s.base_url.is_empty() {
        check_base_url(&s.base_url)?;
    }
    // Fallback consent keys: provider ids / "vendor:company" keys only.
    let mut consent: Vec<String> = Vec::new();
    for key in s.fallback_consent.iter() {
        let key = key.trim().to_ascii_lowercase();
        if !key.is_empty()
            && key.len() <= 64
            && key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.'))
            && !consent.contains(&key)
        {
            consent.push(key);
        }
    }
    consent.truncate(16);
    s.fallback_consent = consent;
    s.tts = s.tts.trim().to_ascii_lowercase();
    if s.tts.len() > 128
        || !s
            .tts
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.'))
    {
        return Err("That voice setting does not look right.".to_string());
    }
    // Live mode (0.1.3): unknown provider falls back to Gemini Live
    // (the UI does the same); model overrides are kept only for the
    // two known providers and must look like model ids.
    s.live_provider = one_of(
        &s.live_provider,
        &["gemini-live", "openai-realtime"],
        "gemini-live",
    );
    let mut live_models: BTreeMap<String, String> = BTreeMap::new();
    for (provider, model) in s.live_models.iter() {
        let provider = provider.trim().to_ascii_lowercase();
        if provider != "gemini-live" && provider != "openai-realtime" {
            continue;
        }
        let model = clean_live_model(&provider, model)?;
        if !model.is_empty() {
            live_models.insert(provider, model);
        }
    }
    s.live_models = live_models;
    s.live_mic_device_id = s.live_mic_device_id.trim().to_string();
    if s.live_mic_device_id.len() > 512
        || s.live_mic_device_id
            .chars()
            .any(|c| c.is_control() || c == '\n')
    {
        return Err("That microphone choice does not look right.".to_string());
    }
    Ok(s)
}

/// Clean a Live model override: trim, accept a pasted full spec
/// (`gemini-live:gemini-live-1`) by stripping its own provider
/// prefix, refuse anything that is not a plain model id. "" stays ""
/// (= provider default).
pub fn clean_live_model(provider: &str, model: &str) -> Result<String, String> {
    let model = model.trim();
    let model = match model.split_once(':') {
        Some((prefix, rest)) if prefix.trim().eq_ignore_ascii_case(provider) => rest.trim(),
        Some(_) => {
            return Err(
                "That Live model does not look right. Use just the model name, \
                 or leave it blank for the provider default."
                    .to_string(),
            )
        }
        None => model,
    };
    if model.len() > 128
        || !model
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
    {
        return Err(
            "That Live model does not look right. Use just the model name, \
             or leave it blank for the provider default."
                .to_string(),
        );
    }
    Ok(model.to_string())
}

/// Mirror of the brain's `check_base_url`: keys and screenshots go to
/// this URL, so cleartext http is loopback-only and credentials in the
/// URL are refused. The error never echoes the URL.
pub fn check_base_url(url: &str) -> Result<(), String> {
    let (scheme, rest) = url.split_once("://").ok_or_else(|| {
        "The base URL must start with https:// (or http:// for a local server).".to_string()
    })?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "https" && scheme != "http" {
        return Err(
            "The base URL must start with https:// (or http:// for a local server).".into(),
        );
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('@') {
        return Err("The base URL must not contain a username or password.".into());
    }
    let host = authority
        .rsplit_once(':')
        .map(|(h, _)| h)
        .unwrap_or(authority)
        .trim_matches(['[', ']'])
        .to_ascii_lowercase();
    if host.is_empty() || host.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("The base URL does not look right.".into());
    }
    if scheme == "http" && !is_loopback_host(&host) {
        return Err(
            "That base URL uses cleartext http://, which would send your key and screenshots unencrypted. Use https://, or a local server address."
                .into(),
        );
    }
    Ok(())
}

fn is_loopback_host(host: &str) -> bool {
    let host = host.strip_suffix('.').unwrap_or(host);
    if host == "localhost" || host == "::1" {
        return true;
    }
    // 127.0.0.0/8
    let mut parts = host.split('.');
    matches!(parts.next(), Some("127"))
        && host.split('.').count() == 4
        && host
            .split('.')
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
}

// ---------------------------------------------------------------------------
// UI settings -> brain config mapping
// ---------------------------------------------------------------------------

/// Effective model: the user's pick, else the catalog default ("" if the
/// provider has no default and the user has not typed one).
pub fn effective_model(s: &Settings) -> String {
    if !s.model.trim().is_empty() {
        return s.model.trim().to_string();
    }
    secrets::provider_info(&s.provider_id)
        .map(|info| info.default_model.to_string())
        .unwrap_or_default()
}

/// Brain planner spec, e.g. `gemini:gemini-3.5-flash-lite`.
/// Also the value for the brain's `--app-provider` flag.
pub fn app_provider_spec(s: &Settings) -> String {
    if s.provider_id == "demo" {
        return "fake:demo".to_string();
    }
    let model = effective_model(s);
    if model.is_empty() {
        s.provider_id.clone()
    } else {
        format!("{}:{}", s.provider_id, model)
    }
}

fn decider_spec(s: &Settings) -> String {
    match s.decider.as_str() {
        "local" | "hosted" => "local".to_string(), // hosted is not offered yet
        "structured" => format!("structured:{}", app_provider_spec(s)),
        explicit => explicit.to_string(),
    }
}

/// Brain STT spec for the settings choice, e.g. `groq:whisper-large-v3-turbo`.
/// Lane N: pub so lib.rs can name it in the session snapshot
/// (`FREEFALL_STT`) instead of duplicating this mapping.
pub fn stt_spec(s: &Settings) -> String {
    match s.stt.as_str() {
        // On-device speech model (brain audio/local_speech MODELS).
        "local" => "parakeet:v3".to_string(),
        "gemini" => "gemini:gemini-3.5-flash-lite".to_string(),
        "openai" => "openai:gpt-4o-mini-transcribe".to_string(),
        "groq" => "groq:whisper-large-v3-turbo".to_string(),
        "off" => "off".to_string(),
        explicit => explicit.to_string(),
    }
}

/// Brain TTS spec for the settings choice: explicit `tts` wins,
/// else spoken_replies picks the offline Windows voice ("sapi") or
/// "off". Lane N maps this to FREEFALL_TTS in the session snapshot.
pub fn tts_spec(s: &Settings) -> String {
    if !s.tts.trim().is_empty() {
        return s.tts.trim().to_ascii_lowercase();
    }
    if s.spoken_replies {
        "sapi".to_string()
    } else {
        "off".to_string()
    }
}

/// Live providers the UI offers (ui/src/live.ts LIVE_PROVIDERS) and
/// the company each streams voice+screen to. The brain spec is
/// `provider:model` (LIVE-CONTRACT.md Lane A §3); the API key is the
/// existing Credential Manager key for `key_provider`.
pub struct LiveProviderInfo {
    pub id: &'static str,
    pub company: &'static str,
    pub key_provider: &'static str,
    pub default_model: &'static str,
}

pub const LIVE_PROVIDERS: &[LiveProviderInfo] = &[
    LiveProviderInfo {
        id: "gemini-live",
        company: "Google",
        key_provider: "gemini",
        default_model: "gemini-live-1",
    },
    LiveProviderInfo {
        id: "openai-realtime",
        company: "OpenAI",
        key_provider: "openai",
        default_model: "gpt-realtime-2.1",
    },
];

pub fn live_provider_info(id: &str) -> Option<&'static LiveProviderInfo> {
    LIVE_PROVIDERS
        .iter()
        .find(|p| p.id.eq_ignore_ascii_case(id.trim()))
}

/// Effective Live model for a provider: the Settings override, else
/// the provider default. `model_override` (from the start command)
/// wins over Settings when non-empty.
pub fn live_model(s: &Settings, provider: &str, model_override: Option<&str>) -> String {
    let info = live_provider_info(provider);
    let chosen = model_override
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_string)
        .or_else(|| {
            s.live_models
                .get(provider)
                .map(|m| m.trim().to_string())
                .filter(|m| !m.is_empty())
        });
    chosen.unwrap_or_else(|| {
        info.map(|i| i.default_model.to_string())
            .unwrap_or_default()
    })
}

/// Brain `live_provider` spec for Settings, e.g.
/// `gemini-live:gemini-live-1`. This exact spec is also passed to
/// the session's LiveStart so recipient consent names the company.
pub fn live_provider_spec(s: &Settings) -> String {
    format!(
        "{}:{}",
        s.live_provider,
        live_model(s, &s.live_provider, None)
    )
}

/// Brain `grounder` spec pinned for Live (LIVE-CONTRACT.md Lane A
/// §4): the grounder receives screen frames during Live `find`, so
/// it must never silently add a second company the consent card did
/// not name. Gemini Live keeps the brain's Google grounder (same
/// company as the stream); OpenAI Realtime gets `""` (accessibility
/// lookup only, weaker find) instead of the Google default.
pub fn live_grounder_spec(s: &Settings) -> &'static str {
    match s.live_provider.as_str() {
        "openai-realtime" => "",
        _ => "gemini-computer-use:gemini-3.5-flash-lite",
    }
}

/// Extra brain environment from settings (identifiers only, no secrets):
/// the Cloudflare account ID, for the brain's `{account_id}` base-URL
/// substitution when it lands, plus the Live wiring. Merge with
/// `secrets::env_for_brain()` (which carries GEMINI_API_KEY /
/// GOOGLE_API_KEY / OPENAI_API_KEY from Credential Manager).
///
/// Live env, always set explicitly so a hand-edited config value can
/// never reroute the mic/screen stream or add an unnamed company:
/// - `FREEFALL_LIVE_PROVIDER`: the Settings live spec.
/// - `FREEFALL_GROUNDER`: same-company or empty (see above).
/// - `FREEFALL_DECIDER`: the Settings decider choice, `local` by
///   default. The decider sees screen frames for Live `check` and
///   the safety gate; keeping the user's Settings choice (local =
///   nothing extra leaves this PC, as Settings promises) is the
///   safe default, and a hosted choice is named on the recipient
///   consent card via `session.created`. We deliberately do NOT
///   silently upgrade it to a same-company hosted decider.
pub fn extra_env_for_brain(s: &Settings) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if s.provider_id == "cloudflare" && !s.provider_account_id.is_empty() {
        out.push((
            "CLOUDFLARE_ACCOUNT_ID".to_string(),
            s.provider_account_id.clone(),
        ));
    }
    out.push(("FREEFALL_LIVE_PROVIDER".to_string(), live_provider_spec(s)));
    out.push((
        "FREEFALL_GROUNDER".to_string(),
        live_grounder_spec(s).to_string(),
    ));
    out.push(("FREEFALL_DECIDER".to_string(), decider_spec(s)));
    out
}

fn json_to_toml(value: &serde_json::Value) -> Option<toml::Value> {
    match value {
        serde_json::Value::Null => None,
        serde_json::Value::Bool(b) => Some(toml::Value::Boolean(*b)),
        serde_json::Value::Number(n) => n
            .as_i64()
            .map(toml::Value::Integer)
            .or_else(|| n.as_f64().map(toml::Value::Float)),
        serde_json::Value::String(s) => Some(toml::Value::String(s.clone())),
        serde_json::Value::Array(items) => Some(toml::Value::Array(
            items.iter().filter_map(json_to_toml).collect(),
        )),
        serde_json::Value::Object(map) => Some(toml::Value::Table(
            map.iter()
                .filter_map(|(k, v)| json_to_toml(v).map(|v| (k.clone(), v)))
                .collect(),
        )),
    }
}

/// Apply settings onto a parsed config table, preserving unknown keys.
fn apply_to_config(table: &mut toml::Table, s: &Settings, dir: &Path, clear_base_url: bool) {
    let set_str = |t: &mut toml::Table, k: &str, v: &str| {
        t.insert(k.to_string(), toml::Value::String(v.to_string()));
    };
    set_str(table, "provider", &app_provider_spec(s));
    set_str(table, "decider", &decider_spec(s));
    set_str(table, "stt", &stt_spec(s));
    set_str(table, "tts", &tts_spec(s));
    // Live mode (0.1.3): brain config bridge. The same values are
    // injected as FREEFALL_LIVE_PROVIDER / FREEFALL_GROUNDER env at
    // brain spawn (extra_env_for_brain), which wins over this file;
    // writing them here keeps config.toml honest for hand inspection
    // and for a brain started outside the app.
    set_str(table, "live_provider", &live_provider_spec(s));
    set_str(table, "grounder", live_grounder_spec(s));
    // Standing fallback consent as the brain's consent table; the
    // FREEFALL_PROVIDER_FALLBACK_CONSENT env lib.rs injects (settings
    // union per-task card ticks) overrides this at spawn.
    let mut consent_table = toml::Table::new();
    for key in &s.fallback_consent {
        consent_table.insert(key.clone(), toml::Value::Boolean(true));
    }
    table.insert(
        "provider_fallback_consent".into(),
        toml::Value::Table(consent_table),
    );
    set_str(table, "stt_language", &s.stt_language);
    table.insert(
        "confirmations".into(),
        toml::Value::Boolean(s.confirm_risky),
    );
    set_str(
        table,
        "risk_check",
        if s.risk_check { "mutating" } else { "off" },
    );
    table.insert("drive_allowed".into(), toml::Value::Boolean(s.allow_drive));
    table.insert(
        "dry_run".into(),
        toml::Value::Boolean(matches!(s.default_mode.as_str(), "dry-run" | "guide")),
    );
    table.insert("max_turns".into(), toml::Value::Integer(s.max_turns as i64));
    table.insert("max_seconds".into(), toml::Value::Float(s.max_seconds));
    table.insert("log_sessions".into(), toml::Value::Boolean(s.log_sessions));
    // Keep brain data under Parwaz's folder, unless a hand edit chose
    // somewhere else (preserve-if-absent for paths we do not own in UI).
    for (key, sub) in [("data_dir", "data"), ("runs_dir", "runs")] {
        table
            .entry(key.to_string())
            .or_insert_with(|| toml::Value::String(dir.join(sub).to_string_lossy().into_owned()));
    }
    // Base-URL override for the selected provider only; other vendors'
    // hand-edited entries survive.
    let base_urls = table
        .entry("base_urls".to_string())
        .or_insert_with(|| toml::Value::Table(toml::Table::new()));
    if let toml::Value::Table(urls) = base_urls {
        if s.base_url.is_empty() {
            // Only remove an override the UI itself set before; a
            // hand-edited entry for this provider is preserved.
            if clear_base_url {
                urls.remove(&s.provider_id);
            }
        } else {
            urls.insert(
                s.provider_id.clone(),
                toml::Value::String(s.base_url.clone()),
            );
        }
        if urls.is_empty() {
            table.remove("base_urls");
        }
    }
    // Full UI settings for round-tripping; the brain ignores [parwaz].
    if let Ok(json) = serde_json::to_value(s) {
        if let Some(toml::Value::Table(mut parwaz)) = json_to_toml(&json) {
            parwaz.insert("settingsVersion".into(), toml::Value::Integer(1));
            table.insert("parwaz".into(), toml::Value::Table(parwaz));
        }
    }
}

/// Reverse overlay: when no client store exists yet, reflect brain keys
/// a user may have hand-written in config.toml into UI settings.
fn overlay_brain_keys(table: &toml::Table, s: &mut Settings) {
    let get_str = |k: &str| table.get(k).and_then(|v| v.as_str()).map(str::to_string);
    if let Some(spec) = get_str("provider") {
        let (vendor, model) = match spec.split_once(':') {
            Some((v, m)) => (v.trim().to_ascii_lowercase(), m.trim().to_string()),
            None => (spec.trim().to_ascii_lowercase(), String::new()),
        };
        if vendor == "fake" {
            s.provider_id = "demo".into();
            s.model = String::new();
        } else if let Some(info) = secrets::provider_info(&vendor) {
            s.provider_id = info.id.to_string();
            s.model = if model == info.default_model {
                String::new()
            } else {
                model
            };
        }
    }
    if let Some(decider) = get_str("decider") {
        s.decider = match decider.as_str() {
            "local" => "local".into(),
            d if d.starts_with("structured:") => "structured".into(),
            d => d.to_string(),
        };
    }
    if let Some(stt) = get_str("stt") {
        s.stt = match stt.as_str() {
            "parakeet:v3" | "parakeet:v2" | "canary:180m-flash" | "whisper:small"
            | "whisper:turbo" | "whisper-local" => "local".into(),
            s_ if s_.starts_with("gemini:") => "gemini".into(),
            s_ if s_.starts_with("openai:") => "openai".into(),
            s_ if s_.starts_with("groq:") => "groq".into(),
            "off" => "off".into(),
            other => other.to_string(),
        };
    }
    if let Some(tts) = get_str("tts") {
        s.tts = tts;
        s.spoken_replies = s.tts != "off" && !s.tts.is_empty();
    }
    if let Some(spec) = get_str("live_provider") {
        if let Some((provider, model)) = spec.split_once(':') {
            let provider = provider.trim().to_ascii_lowercase();
            if live_provider_info(&provider).is_some() {
                let model = model.trim().to_string();
                s.live_provider = provider.clone();
                if !model.is_empty()
                    && live_provider_info(&provider).is_some_and(|info| info.default_model != model)
                {
                    s.live_models.insert(provider, model);
                }
            }
        }
    }
    if let Some(consent) = table
        .get("provider_fallback_consent")
        .and_then(|v| v.as_table())
    {
        s.fallback_consent = consent
            .iter()
            .filter(|(_, v)| v.as_bool() == Some(true))
            .map(|(k, _)| k.clone())
            .collect();
    }
    if let Some(lang) = get_str("stt_language") {
        s.stt_language = lang;
    }
    if let Some(v) = table.get("confirmations").and_then(|v| v.as_bool()) {
        s.confirm_risky = v;
    }
    if let Some(v) = get_str("risk_check") {
        s.risk_check = v != "off";
    }
    if let Some(v) = table.get("drive_allowed").and_then(|v| v.as_bool()) {
        s.allow_drive = v;
    }
    if let Some(v) = table.get("max_turns").and_then(|v| v.as_integer()) {
        s.max_turns = v.clamp(0, 50) as u32;
    }
    if let Some(v) = table
        .get("max_seconds")
        .and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)))
    {
        s.max_seconds = v;
    }
    if let Some(v) = table.get("log_sessions").and_then(|v| v.as_bool()) {
        s.log_sessions = v;
    }
    if let Some(url) = table
        .get("base_urls")
        .and_then(|v| v.as_table())
        .and_then(|urls| urls.get(&s.provider_id))
        .and_then(|v| v.as_str())
    {
        s.base_url = url.to_string();
    }
}

// ---------------------------------------------------------------------------
// Load / save
// ---------------------------------------------------------------------------

fn read_config_table(dir: &Path) -> Result<Option<toml::Table>, String> {
    let path = dir.join(CONFIG_FILE);
    let meta = match std::fs::metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("Could not read {}: {e}", path.display())),
    };
    if meta.len() > MAX_CONFIG_BYTES {
        return Err(format!(
            "{} is larger than 1 MB; refusing to rewrite it.",
            path.display()
        ));
    }
    let body = std::fs::read_to_string(&path)
        .map_err(|e| format!("Could not read {}: {e}", path.display()))?;
    // A BOM can ride along from Windows editors; the brain strips it too.
    let body = body.strip_prefix('\u{feff}').unwrap_or(&body);
    let table: toml::Table = toml::from_str(body).map_err(|_| {
        format!(
            "{} is not valid TOML; fix or remove it, then save settings again. It was left untouched.",
            path.display()
        )
    })?;
    Ok(Some(table))
}

/// Load settings from a config dir: client.json first, then the
/// `[parwaz]` table in config.toml, then brain-key overlay on defaults.
pub fn load_settings_from(dir: &Path) -> Result<Settings, String> {
    let client_path = dir.join(CLIENT_FILE);
    if let Ok(body) = std::fs::read_to_string(&client_path) {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&body) {
            let inner = value.get("settings").cloned().unwrap_or(value);
            if let Ok(settings) = serde_json::from_value::<Settings>(inner) {
                return normalize(settings);
            }
        }
        // Corrupt client store: fall through to config.toml rather than
        // failing Settings entirely.
    }
    let mut settings = Settings::default();
    if let Some(table) = read_config_table(dir)? {
        if let Some(parwaz) = table.get("parwaz").and_then(|v| v.as_table()) {
            let json = toml_table_to_json(parwaz);
            if let Ok(parsed) = serde_json::from_value::<Settings>(json) {
                settings = parsed;
            }
        } else {
            overlay_brain_keys(&table, &mut settings);
        }
    }
    normalize(settings)
}

fn toml_table_to_json(table: &toml::Table) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    for (k, v) in table {
        map.insert(k.clone(), toml_to_json(v));
    }
    serde_json::Value::Object(map)
}

fn toml_to_json(value: &toml::Value) -> serde_json::Value {
    match value {
        toml::Value::String(s) => serde_json::Value::String(s.clone()),
        toml::Value::Integer(i) => serde_json::json!(*i),
        toml::Value::Float(f) => serde_json::json!(*f),
        toml::Value::Boolean(b) => serde_json::Value::Bool(*b),
        toml::Value::Datetime(d) => serde_json::Value::String(d.to_string()),
        toml::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(toml_to_json).collect())
        }
        toml::Value::Table(t) => toml_table_to_json(t),
    }
}

/// Save settings to a config dir: merges into config.toml (unknown keys
/// preserved, invalid TOML left untouched with an error) and mirrors to
/// client.json. Returns the normalised settings actually stored.
pub fn save_settings_to(dir: &Path, settings: Settings) -> Result<Settings, String> {
    let settings = normalize(settings)?;
    std::fs::create_dir_all(dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    let mut table = read_config_table(dir)?.unwrap_or_default();
    // Was the previous save's UI override set (and for this provider)?
    // Only then does an empty baseUrl mean "clear it".
    let clear_base_url = settings.base_url.is_empty()
        && table
            .get("parwaz")
            .and_then(|v| v.as_table())
            .map(|p| {
                p.get("baseUrl")
                    .and_then(|v| v.as_str())
                    .is_some_and(|u| !u.is_empty())
                    && p.get("providerId").and_then(|v| v.as_str())
                        == Some(settings.provider_id.as_str())
            })
            .unwrap_or(false);
    apply_to_config(&mut table, &settings, dir, clear_base_url);
    let body =
        toml::to_string(&table).map_err(|_| "Could not write the settings file.".to_string())?;
    let body = format!(
        "# Parwaz settings. Written by Parwaz Settings; hand edits to brain\n\
         # keys are preserved, comments are not. API keys are never stored\n\
         # here (Windows Credential Manager, service \"Parwaz\").\n{body}"
    );
    write_atomic_file(&dir.join(CONFIG_FILE), body.as_bytes())?;
    let client = serde_json::json!({ "version": 1, "settings": settings });
    let client_body = serde_json::to_string_pretty(&client)
        .map_err(|_| "Could not write the settings file.".to_string())?;
    write_atomic_file(&dir.join(CLIENT_FILE), client_body.as_bytes())?;
    Ok(settings)
}

/// Load from the real config dir.
pub fn load_settings() -> Result<Settings, String> {
    load_settings_from(&parwaz_config_dir()?)
}

/// Save to the real config dir. (Not named `save_settings`: that is the
/// Tauri command below, and the two would collide.)
pub fn persist_settings(settings: Settings) -> Result<Settings, String> {
    save_settings_to(&parwaz_config_dir()?, settings)
}

/// Atomic write via a sibling temp file + rename, so a crash mid-save
/// never leaves a torn config for the brain to choke on.
pub fn write_atomic_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    write_file(path, bytes, false)
}

/// Like [`write_atomic_file`], with `0600` permissions on Unix. Used by
/// the non-Windows dev secret store; on Windows the file inherits the
/// per-user AppData ACL.
pub fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    write_file(path, bytes, true)
}

fn write_file(path: &Path, bytes: &[u8], private: bool) -> Result<(), String> {
    #[cfg(not(unix))]
    let _ = private; // 0600 mode is Unix-only; Windows inherits the AppData ACL.
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create {}: {e}", parent.display()))?;
    }
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    let write = (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        }
        std::fs::rename(&tmp, path)
    })();
    if write.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    write.map_err(|e| format!("Could not write {}: {e}", path.display()))
}

// ---------------------------------------------------------------------------
// Provider test connection (synthetic ping; no screenshot, no key echo)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TestResult {
    pub ok: bool,
    pub provider: String,
    pub model: String,
    /// HTTP status when the provider answered at all.
    pub status: Option<u16>,
    pub latency_ms: u64,
    /// Machine-readable outcome: ok | no_key | missing_account_id |
    /// missing_model | unauthorized | rate_limited | http_error |
    /// network_error | timeout.
    pub code: String,
    /// Plain-words outcome for the UI. Never contains the key.
    pub message: String,
}

fn test_fail(
    provider: &str,
    model: &str,
    code: &str,
    message: impl Into<String>,
    status: Option<u16>,
    started: Instant,
) -> TestResult {
    TestResult {
        ok: false,
        provider: provider.to_string(),
        model: model.to_string(),
        status,
        latency_ms: started.elapsed().as_millis() as u64,
        code: code.to_string(),
        message: message.into(),
    }
}

/// Remove any accidental echo of the key from provider error text.
fn scrub(text: &str, key: Option<&str>) -> String {
    let mut out = text.to_string();
    if let Some(key) = key {
        if !key.is_empty() {
            out = out.replace(key, "[key]");
        }
    }
    out.chars().take(240).collect()
}

/// Build the ping request: (url, headers, JSON body). Pure, for tests.
fn build_ping(
    info: &ProviderInfo,
    model: &str,
    base_url: &str,
    key: Option<&str>,
) -> (String, Vec<(String, String)>, serde_json::Value) {
    let base = base_url.trim_end_matches('/');
    let mut headers = vec![("content-type".to_string(), "application/json".to_string())];
    match info.kind {
        ProviderKind::Gemini => {
            if let Some(key) = key {
                headers.push(("x-goog-api-key".into(), key.to_string()));
            }
            (
                format!("{base}/models/{model}:generateContent"),
                headers,
                serde_json::json!({
                    "contents": [{ "role": "user", "parts": [
                        { "text": PING_PROMPT },
                        { "inline_data": { "mime_type": "image/png", "data": SYNTHETIC_PNG_B64 } }
                    ]}],
                    "generationConfig": { "maxOutputTokens": 256, "temperature": 0 }
                }),
            )
        }
        ProviderKind::Anthropic => {
            if let Some(key) = key {
                headers.push(("x-api-key".into(), key.to_string()));
            }
            headers.push(("anthropic-version".into(), "2023-06-01".into()));
            (
                format!("{base}/messages"),
                headers,
                serde_json::json!({
                    "model": model,
                    "max_tokens": 64,
                    "messages": [{ "role": "user", "content": [
                        { "type": "text", "text": PING_PROMPT },
                        { "type": "image", "source": {
                            "type": "base64", "media_type": "image/png", "data": SYNTHETIC_PNG_B64
                        }}
                    ]}]
                }),
            )
        }
        ProviderKind::OpenAiResponses => {
            if let Some(key) = key {
                headers.push(("authorization".into(), format!("Bearer {key}")));
            }
            (
                format!("{base}/responses"),
                headers,
                serde_json::json!({
                    "model": model,
                    "max_output_tokens": 64,
                    "input": [{ "role": "user", "content": [
                        { "type": "input_text", "text": PING_PROMPT },
                        { "type": "input_image",
                          "image_url": format!("data:image/png;base64,{SYNTHETIC_PNG_B64}") }
                    ]}]
                }),
            )
        }
        ProviderKind::OpenAiCompat => {
            if let Some(key) = key {
                headers.push(("authorization".into(), format!("Bearer {key}")));
            }
            (
                format!("{base}/chat/completions"),
                headers,
                serde_json::json!({
                    "model": model,
                    "max_tokens": 64,
                    "temperature": 0,
                    "messages": [{ "role": "user", "content": [
                        { "type": "text", "text": PING_PROMPT },
                        { "type": "image_url", "image_url": {
                            "url": format!("data:image/png;base64,{SYNTHETIC_PNG_B64}")
                        }}
                    ]}]
                }),
            )
        }
    }
}

/// Extract a short provider error message from a response body, scrubbed.
fn provider_error_message(body: &str, key: Option<&str>) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let message = value
        .pointer("/error/message")
        .or_else(|| value.pointer("/error"))
        .or_else(|| value.pointer("/message"))
        .and_then(|v| v.as_str())?;
    let cleaned = scrub(message.trim(), key);
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

/// Lane N: pub(crate) so lib.rs transcribe_audio shares the one install.
pub(crate) fn install_tls_provider() {
    // ureq is built without a bundled crypto provider (ring is already in
    // the tree via the updater's rustls); install it once. If another
    // component already installed a provider, that one wins.
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // ring has no post-quantum key exchange (rustls deprecation
        // note); that is fine for a test ping, and aws-lc-rs would add
        // a C build to Windows CI. Revisit if PQ becomes a requirement.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// Test one provider with the saved key (or keyless, where allowed):
/// sends a synthetic 1x1 image + "Reply with OK" — never a screenshot —
/// and reports plainly. Blocking; the Tauri command runs it off-thread.
/// `model` overrides the settings/catalog model when given.
pub fn test_provider(provider: &str, model: Option<&str>) -> Result<TestResult, String> {
    let started = Instant::now();
    let settings = load_settings().unwrap_or_default();
    if provider.trim().eq_ignore_ascii_case("demo") {
        return Ok(TestResult {
            ok: true,
            provider: "demo".into(),
            model: "demo".into(),
            status: None,
            latency_ms: 0,
            code: "ok".into(),
            message: "Demo mode runs offline; nothing to test.".into(),
        });
    }
    let info = secrets::provider_info(provider)
        .ok_or_else(|| format!("Unknown provider \"{}\".", provider.trim()))?;
    let model = model
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            if settings.provider_id == info.id {
                effective_model(&settings)
            } else {
                info.default_model.to_string()
            }
        });
    if model.is_empty() {
        return Ok(test_fail(
            info.id,
            &model,
            "missing_model",
            "Type a model name first, then test again.",
            None,
            started,
        ));
    }
    let key = secrets::get_key(info.id).map_err(|e| e.0)?;
    if info.key_required && key.is_none() {
        return Ok(test_fail(
            info.id,
            &model,
            "no_key",
            "No API key is saved for this provider yet. Paste one and save it first.",
            None,
            started,
        ));
    }
    let mut base_url = if settings.provider_id == info.id && !settings.base_url.is_empty() {
        settings.base_url.clone()
    } else {
        info.base_url.to_string()
    };
    if base_url.contains("{account_id}") {
        if settings.provider_account_id.is_empty() {
            return Ok(test_fail(
                info.id,
                &model,
                "missing_account_id",
                "This provider also needs your account ID. Add it in Settings, then test again.",
                None,
                started,
            ));
        }
        base_url = base_url.replace("{account_id}", &settings.provider_account_id);
    }
    check_base_url(&base_url)?;
    let (url, headers, body) = build_ping(info, &model, &base_url, key.as_deref());

    install_tls_provider();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(TEST_TIMEOUT))
        .http_status_as_error(false)
        .max_redirects(0)
        .user_agent("Parwaz/0.1.0")
        .build()
        .into();
    let mut request = agent.post(&url);
    for (name, value) in &headers {
        request = request.header(name, value);
    }
    let response = request.send_json(&body);
    let mut response = match response {
        Ok(r) => r,
        Err(ureq::Error::Timeout(_)) => {
            return Ok(test_fail(
                info.id,
                &model,
                "timeout",
                "The provider did not answer in time. Check your connection and try again.",
                None,
                started,
            ));
        }
        Err(_) => {
            // Transport errors can embed the URL; never echo them raw.
            return Ok(test_fail(
                info.id,
                &model,
                "network_error",
                if info.local {
                    "Could not reach the local server. Is it running?"
                } else {
                    "Could not reach the provider. Check your connection and try again."
                },
                None,
                started,
            ));
        }
    };
    let status = response.status().as_u16();
    let body_text = response
        .body_mut()
        .with_config()
        .limit(64 * 1024)
        .read_to_string()
        .unwrap_or_default();
    let latency_ms = started.elapsed().as_millis() as u64;
    if (200..300).contains(&status) {
        return Ok(TestResult {
            ok: true,
            provider: info.id.to_string(),
            model,
            status: Some(status),
            latency_ms,
            code: "ok".into(),
            message: "Connected. The provider answered the test ping.".into(),
        });
    }
    let detail = provider_error_message(&body_text, key.as_deref());
    let (code, message) = match status {
        401 | 403 => (
            "unauthorized",
            "The provider rejected the key. Check that you pasted the right key for this provider."
                .to_string(),
        ),
        429 => (
            "rate_limited",
            "The provider says the rate limit or quota is used up for now. The key itself was accepted."
                .to_string(),
        ),
        404 => (
            "http_error",
            "The provider could not find that model. Check the model name.".to_string(),
        ),
        _ => (
            "http_error",
            format!("The provider answered with an error (HTTP {status})."),
        ),
    };
    let message = match detail {
        Some(detail) => format!("{message} Provider said: {detail}"),
        None => message,
    };
    Ok(test_fail(
        info.id,
        &model,
        code,
        message,
        Some(status),
        started,
    ))
}

// ---------------------------------------------------------------------------
// Tauri commands
// ---------------------------------------------------------------------------

/// `invoke('get_settings')` → Settings object (camelCase, store.ts shape).
#[tauri::command]
pub fn get_settings() -> Result<Settings, String> {
    load_settings()
}

/// `invoke('save_settings', { settings: { … } })` → normalised Settings.
/// Writes config.toml + client.json; the brain picks it up on next start
/// (coordinator restarts/reloads the brain after a save).
#[tauri::command]
pub fn save_settings(settings: Settings) -> Result<Settings, String> {
    persist_settings(settings)
}

/// `invoke('test_provider_connection', { provider: 'gemini', model: null })`
/// → TestResult. Runs the blocking ping off the main thread.
#[tauri::command]
pub async fn test_provider_connection(
    provider: String,
    model: Option<String>,
) -> Result<TestResult, String> {
    tauri::async_runtime::spawn_blocking(move || test_provider(&provider, model.as_deref()))
        .await
        .map_err(|_| "The connection test did not finish.".to_string())?
}

/// Saved-key presence plus settings, for a one-call Settings load.
/// (Convenience for the coordinator; not a Tauri command.)
pub fn settings_and_key_status() -> Result<(Settings, BTreeMap<String, bool>), String> {
    Ok((load_settings()?, secrets::key_status().map_err(|e| e.0)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("parwaz-lanej-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn defaults_match_ui_and_brain_default() {
        let s = Settings::default();
        assert_eq!(app_provider_spec(&s), "gemini:gemini-3.5-flash-lite");
        assert_eq!(decider_spec(&s), "local");
        assert_eq!(stt_spec(&s), "parakeet:v3");
    }

    #[test]
    fn mapping_variants() {
        let mut s = Settings {
            provider_id: "openrouter".into(),
            model: "google/gemma-4-31b-it:free".into(),
            decider: "structured".into(),
            stt: "gemini".into(),
            ..Settings::default()
        };
        assert_eq!(
            decider_spec(&s),
            "structured:openrouter:google/gemma-4-31b-it:free"
        );
        assert_eq!(stt_spec(&s), "gemini:gemini-3.5-flash-lite");
        s.provider_id = "demo".into();
        assert_eq!(app_provider_spec(&s), "fake:demo");
        s.stt = "off".into();
        assert_eq!(stt_spec(&s), "off");
    }

    #[test]
    fn normalize_clamps_and_guards() {
        let s = normalize(Settings {
            theme: "sepia".into(),
            default_mode: "drive".into(),
            allow_drive: false,
            max_turns: 999,
            max_seconds: 5.0,
            key_saved_for: vec!["gemini".into()],
            ..Settings::default()
        })
        .unwrap();
        assert_eq!(s.theme, "light");
        assert_eq!(s.default_mode, "dry-run"); // drive needs allow_drive
        assert_eq!(s.max_turns, 50);
        assert_eq!(s.max_seconds, 10.0);
        assert!(s.key_saved_for.is_empty());
        assert!(normalize(Settings {
            provider_id: "nope".into(),
            ..Settings::default()
        })
        .is_err());
        assert!(normalize(Settings {
            base_url: "http://example.com/v1".into(),
            ..Settings::default()
        })
        .is_err());
        assert!(normalize(Settings {
            base_url: "http://localhost:11434/v1".into(),
            ..Settings::default()
        })
        .is_ok());
    }

    #[test]
    fn base_url_rules() {
        assert!(check_base_url("https://api.groq.com/openai/v1").is_ok());
        assert!(check_base_url("http://127.0.0.1:1234/v1").is_ok());
        assert!(check_base_url("http://[::1]:1234/v1").is_ok());
        assert!(check_base_url("http://example.com/v1").is_err());
        assert!(check_base_url("https://user:pass@example.com/v1").is_err());
        assert!(check_base_url("ftp://example.com").is_err());
        assert!(check_base_url("example.com").is_err());
    }

    #[test]
    fn save_load_round_trip_preserves_unknown_keys() {
        let dir = temp_dir("roundtrip");
        std::fs::write(
            dir.join(CONFIG_FILE),
            "# hand edit\nprovider = \"openai:gpt-6-luna\"\ncustom_key = 42\n\n[base_urls]\ngroq = \"https://example.invalid/v1\"\n",
        )
        .unwrap();
        // No client store yet: brain keys overlay onto defaults.
        let loaded = load_settings_from(&dir).unwrap();
        assert_eq!(loaded.provider_id, "openai");
        assert_eq!(loaded.model, ""); // catalog default collapses to ""

        let saved = save_settings_to(
            &dir,
            Settings {
                theme: "dark".into(),
                provider_id: "groq".into(),
                confirm_risky: false,
                ..Settings::default()
            },
        )
        .unwrap();
        assert_eq!(saved.theme, "dark");
        let body = std::fs::read_to_string(dir.join(CONFIG_FILE)).unwrap();
        assert!(
            body.contains("custom_key = 42"),
            "unknown key preserved:\n{body}"
        );
        assert!(body.contains("provider = \"groq:qwen/qwen3.8-27b\""));
        assert!(body.contains("confirmations = false"));
        assert!(body.contains("[parwaz]"));
        // Other vendor's hand-edited base URL survived.
        assert!(body.contains("https://example.invalid/v1"));
        // Client store mirrors and wins on load.
        assert!(dir.join(CLIENT_FILE).is_file());
        let reloaded = load_settings_from(&dir).unwrap();
        assert_eq!(reloaded.provider_id, "groq");
        assert_eq!(reloaded.theme, "dark");
        assert!(!reloaded.confirm_risky);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalid_toml_is_left_untouched() {
        let dir = temp_dir("badtoml");
        std::fs::write(dir.join(CONFIG_FILE), "provider = [unclosed").unwrap();
        assert!(save_settings_to(&dir, Settings::default()).is_err());
        assert_eq!(
            std::fs::read_to_string(dir.join(CONFIG_FILE)).unwrap(),
            "provider = [unclosed"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ping_builders() {
        let gemini = secrets::provider_info("gemini").unwrap();
        let (url, headers, body) =
            build_ping(gemini, "gemini-3.5-flash-lite", gemini.base_url, Some("k"));
        assert_eq!(
            url,
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-3.5-flash-lite:generateContent"
        );
        assert!(headers
            .iter()
            .any(|(n, v)| n == "x-goog-api-key" && v == "k"));
        assert!(body.to_string().contains("inline_data"));

        let groq = secrets::provider_info("groq").unwrap();
        let (url, headers, _) = build_ping(groq, "m", groq.base_url, None);
        assert_eq!(url, "https://api.groq.com/openai/v1/chat/completions");
        assert!(!headers.iter().any(|(n, _)| n == "authorization"));

        let anthropic = secrets::provider_info("anthropic").unwrap();
        let (url, headers, _) = build_ping(anthropic, "m", anthropic.base_url, Some("k"));
        assert_eq!(url, "https://api.anthropic.com/v1/messages");
        assert!(headers.iter().any(|(n, _)| n == "anthropic-version"));
    }

    #[test]
    fn error_text_is_scrubbed() {
        let body = r#"{"error":{"message":"bad key sk-secret123 provided"}}"#;
        let msg = provider_error_message(body, Some("sk-secret123")).unwrap();
        assert!(!msg.contains("sk-secret123"));
        assert!(msg.contains("[key]"));
    }

    #[test]
    fn cloudflare_account_env() {
        let s = Settings {
            provider_id: "cloudflare".into(),
            provider_account_id: "abc123".into(),
            ..Settings::default()
        };
        let env = extra_env_for_brain(&s);
        assert!(env.contains(&("CLOUDFLARE_ACCOUNT_ID".to_string(), "abc123".to_string())));
    }

    #[test]
    fn live_defaults_and_env() {
        let s = Settings::default();
        assert!(s.live_enabled);
        assert_eq!(live_provider_spec(&s), "gemini-live:gemini-live-1");
        // Gemini Live: Google grounder (same company), local decider.
        assert_eq!(
            live_grounder_spec(&s),
            "gemini-computer-use:gemini-3.5-flash-lite"
        );
        let env = extra_env_for_brain(&s);
        assert!(env.contains(&(
            "FREEFALL_LIVE_PROVIDER".to_string(),
            "gemini-live:gemini-live-1".to_string()
        )));
        assert!(env.contains(&("FREEFALL_DECIDER".to_string(), "local".to_string())));

        // OpenAI Realtime: grounder off (AX only) so Google is never
        // an unnamed second recipient; model override wins.
        let mut s = Settings {
            live_provider: "openai-realtime".into(),
            ..Settings::default()
        };
        s.live_models
            .insert("openai-realtime".into(), "gpt-realtime-2.1-mini".into());
        let s = normalize(s).unwrap();
        assert_eq!(
            live_provider_spec(&s),
            "openai-realtime:gpt-realtime-2.1-mini"
        );
        assert_eq!(live_grounder_spec(&s), "");
        assert_eq!(
            live_model(&s, "openai-realtime", Some("gpt-realtime-2.1")),
            "gpt-realtime-2.1"
        );
    }

    #[test]
    fn live_normalize_guards() {
        // Unknown provider -> Gemini Live; pasted full spec is cleaned;
        // unknown provider keys in liveModels are dropped.
        let mut s = Settings {
            live_provider: "qwen".into(),
            ..Settings::default()
        };
        s.live_models
            .insert("gemini-live".into(), "gemini-live:gemini-4-live".into());
        s.live_models.insert("qwen".into(), "whatever".into());
        let s = normalize(s).unwrap();
        assert_eq!(s.live_provider, "gemini-live");
        assert_eq!(live_provider_spec(&s), "gemini-live:gemini-4-live");
        assert!(!s.live_models.contains_key("qwen"));
        // A model with spaces / another provider's prefix is refused.
        let mut bad = Settings::default();
        bad.live_models
            .insert("gemini-live".into(), "not a model".into());
        assert!(normalize(bad).is_err());
        assert!(clean_live_model("gemini-live", "openai-realtime:x").is_err());
    }

    #[test]
    fn fallback_consent_wire_shapes() {
        // UI record shape (ticked companies) parses; host list shape
        // still parses; serialisation is the UI record shape.
        let from_ui: Settings = serde_json::from_value(serde_json::json!({
            "fallbackConsent": { "groq": true, "ovh": false },
            "liveEnabled": false,
            "liveProvider": "openai-realtime",
            "liveModels": { "openai-realtime": "gpt-realtime-2.1-mini" },
            "liveMicDeviceId": "wasapi:{abc}"
        }))
        .unwrap();
        assert_eq!(from_ui.fallback_consent, vec!["groq".to_string()]);
        assert!(!from_ui.live_enabled);
        assert_eq!(from_ui.live_mic_device_id, "wasapi:{abc}");
        let from_host: Settings = serde_json::from_value(serde_json::json!({
            "fallbackConsent": ["groq", "ovh"]
        }))
        .unwrap();
        assert_eq!(from_host.fallback_consent.len(), 2);
        let written = serde_json::to_value(&from_host).unwrap();
        assert_eq!(written["fallbackConsent"]["groq"], serde_json::json!(true));
        assert_eq!(written["liveEnabled"], serde_json::json!(true));
        assert_eq!(written["liveProvider"], serde_json::json!("gemini-live"));
    }

    #[test]
    fn live_settings_round_trip_and_config_bridge() {
        let dir = temp_dir("live");
        let mut s = Settings {
            live_enabled: false,
            live_provider: "openai-realtime".into(),
            live_mic_device_id: "wasapi:{mic-1}".into(),
            ..Settings::default()
        };
        s.live_models
            .insert("openai-realtime".into(), "gpt-realtime-2.1-mini".into());
        save_settings_to(&dir, s).unwrap();
        let body = std::fs::read_to_string(dir.join(CONFIG_FILE)).unwrap();
        assert!(
            body.contains("live_provider = \"openai-realtime:gpt-realtime-2.1-mini\""),
            "{body}"
        );
        assert!(body.contains("grounder = \"\""), "{body}");
        let reloaded = load_settings_from(&dir).unwrap();
        assert!(!reloaded.live_enabled);
        assert_eq!(reloaded.live_provider, "openai-realtime");
        assert_eq!(reloaded.live_mic_device_id, "wasapi:{mic-1}");
        assert_eq!(
            live_provider_spec(&reloaded),
            "openai-realtime:gpt-realtime-2.1-mini"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
