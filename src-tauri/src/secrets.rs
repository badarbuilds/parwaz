//! API-key storage for Parwaz (Lane J).
//!
//! Windows: keys live in Windows Credential Manager via the `keyring`
//! crate, service `"Parwaz"`, account = canonical provider id (e.g.
//! `"gemini"`). Nothing secret is ever written to a file, returned to the
//! web UI, or logged: the Tauri commands below can set / delete a key and
//! answer "is one saved?", never read one back out. The only reader is
//! [`env_for_brain`], which hands keys to the brain child process as
//! environment variables (the names the brain expects, see
//! `brain/src/freefall/config.py` `DEFAULT_KEY_ENVS` and
//! `catalog/providers.json` `keyEnvVar`/`keyEnvFallbacks`).
//!
//! Non-Windows (dev only): an in-memory map, optionally persisted to a
//! `0600` JSON file when `PARWAZ_ALLOW_DEV_SECRET_FILE=1` is set in the
//! environment. That file is a development convenience, never a shipping
//! path — release builds are Windows-only and always use Credential
//! Manager.
//!
//! Coordinator wiring (lib.rs is owned by the coordinator, not this lane):
//!
//! ```ignore
//! mod secrets;
//! mod settings_bridge;
//! // in the Builder chain:
//! .invoke_handler(tauri::generate_handler![
//!     // ... existing commands ...
//!     secrets::set_api_key,
//!     secrets::has_api_key,
//!     secrets::delete_api_key,
//!     secrets::list_api_key_status,
//!     settings_bridge::get_settings,
//!     settings_bridge::save_settings,
//!     settings_bridge::test_provider_connection,
//! ])
//! ```
//!
//! Brain spawn wiring: apply [`env_for_brain`] to the brain `Command`,
//! plus `FREEFALL_APP_KEYS` = [`app_keys_env_value`] (env var *names*
//! only) so the brain knows the app supplied the keys and its
//! missing-key messages point at Settings instead of `setx`.

use std::collections::BTreeMap;
use std::fmt;

/// Credential Manager service name (Windows) / dev-store namespace.
pub const SERVICE: &str = "Parwaz";

/// How a provider's test ping is spoken (see settings_bridge).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderKind {
    /// OpenAI-style `POST {base}/chat/completions`, Bearer auth.
    OpenAiCompat,
    /// Google `POST {base}/models/{model}:generateContent`, `x-goog-api-key`.
    Gemini,
    /// Anthropic `POST {base}/messages`, `x-api-key` + `anthropic-version`.
    Anthropic,
    /// OpenAI `POST {base}/responses` (the brain's OpenAI lane), Bearer auth.
    OpenAiResponses,
}

/// One row of the provider registry. Mirrors `catalog/providers.json`
/// (id / keyEnvVar / keyEnvFallbacks / baseUrl / defaultModel /
/// keyRequired) and the brain's `DEFAULT_KEY_ENVS` / `DEFAULT_BASE_URLS`.
/// Keep the three in sync when the catalog changes.
#[derive(Debug, Clone, Copy)]
pub struct ProviderInfo {
    pub id: &'static str,
    /// Primary env var the brain reads the key from.
    pub key_env: &'static str,
    /// Fallback env var names the brain also tries, in order.
    pub key_env_fallbacks: &'static [&'static str],
    pub base_url: &'static str,
    pub default_model: &'static str,
    pub key_required: bool,
    pub kind: ProviderKind,
    /// Loopback provider: screenshots never leave the PC.
    pub local: bool,
}

pub const PROVIDERS: &[ProviderInfo] = &[
    ProviderInfo {
        id: "gemini",
        key_env: "GEMINI_API_KEY",
        key_env_fallbacks: &["GOOGLE_API_KEY"],
        base_url: "https://generativelanguage.googleapis.com/v1beta",
        default_model: "gemini-3.5-flash-lite",
        key_required: true,
        kind: ProviderKind::Gemini,
        local: false,
    },
    ProviderInfo {
        id: "groq",
        key_env: "GROQ_API_KEY",
        key_env_fallbacks: &[],
        base_url: "https://api.groq.com/openai/v1",
        default_model: "qwen/qwen3.8-27b",
        key_required: true,
        kind: ProviderKind::OpenAiCompat,
        local: false,
    },
    ProviderInfo {
        id: "openrouter",
        key_env: "OPENROUTER_API_KEY",
        key_env_fallbacks: &[],
        base_url: "https://openrouter.ai/api/v1",
        default_model: "google/gemma-4-31b-it:free",
        key_required: true,
        kind: ProviderKind::OpenAiCompat,
        local: false,
    },
    // {account_id} is substituted from Settings (providerAccountId) before
    // use; the brain does not substitute it yet (catalog note, Tier 2), so
    // env_for_brain also exports CLOUDFLARE_ACCOUNT_ID for when it does.
    ProviderInfo {
        id: "cloudflare",
        key_env: "CLOUDFLARE_API_TOKEN",
        key_env_fallbacks: &["CLOUDFLARE_API_KEY"],
        base_url: "https://api.cloudflare.com/client/v4/accounts/{account_id}/ai/v1",
        default_model: "@cf/meta/llama-4-scout-17b-16e-instruct",
        key_required: true,
        kind: ProviderKind::OpenAiCompat,
        local: false,
    },
    ProviderInfo {
        id: "sambanova",
        key_env: "SAMBANOVA_API_KEY",
        key_env_fallbacks: &[],
        base_url: "https://api.sambanova.ai/v1",
        default_model: "gemma-4-31B-it",
        key_required: true,
        kind: ProviderKind::OpenAiCompat,
        local: false,
    },
    ProviderInfo {
        id: "ovh",
        key_env: "OVH_AI_ENDPOINTS_ACCESS_TOKEN",
        key_env_fallbacks: &[],
        base_url: "https://oai.endpoints.kepler.ai.cloud.ovh.net/v1",
        default_model: "Qwen2.5-VL-72B-Instruct",
        key_required: false,
        kind: ProviderKind::OpenAiCompat,
        local: false,
    },
    ProviderInfo {
        id: "dashscope",
        key_env: "DASHSCOPE_API_KEY",
        key_env_fallbacks: &[],
        base_url: "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
        default_model: "qwen3-vl-plus",
        key_required: true,
        kind: ProviderKind::OpenAiCompat,
        local: false,
    },
    ProviderInfo {
        id: "nvidia",
        key_env: "NVIDIA_API_KEY",
        key_env_fallbacks: &["NVIDIA_NIM_API_KEY"],
        base_url: "https://integrate.api.nvidia.com/v1",
        default_model: "nvidia/nemotron-3.5-super-vl-120b-a12b",
        key_required: true,
        kind: ProviderKind::OpenAiCompat,
        local: false,
    },
    ProviderInfo {
        id: "cerebras",
        key_env: "CEREBRAS_API_KEY",
        key_env_fallbacks: &[],
        base_url: "https://api.cerebras.ai/v1",
        default_model: "qwen-3.8-27b",
        key_required: true,
        kind: ProviderKind::OpenAiCompat,
        local: false,
    },
    ProviderInfo {
        id: "vercel",
        key_env: "AI_GATEWAY_API_KEY",
        key_env_fallbacks: &[],
        base_url: "https://ai-gateway.vercel.sh/v1",
        default_model: "",
        key_required: true,
        kind: ProviderKind::OpenAiCompat,
        local: false,
    },
    ProviderInfo {
        id: "openai",
        key_env: "OPENAI_API_KEY",
        key_env_fallbacks: &[],
        base_url: "https://api.openai.com/v1",
        default_model: "gpt-6-luna",
        key_required: true,
        kind: ProviderKind::OpenAiResponses,
        local: false,
    },
    ProviderInfo {
        id: "anthropic",
        key_env: "ANTHROPIC_API_KEY",
        key_env_fallbacks: &["CLAUDE_API_KEY"],
        base_url: "https://api.anthropic.com/v1",
        default_model: "claude-haiku-5-5",
        key_required: true,
        kind: ProviderKind::Anthropic,
        local: false,
    },
    ProviderInfo {
        id: "deepseek",
        key_env: "DEEPSEEK_API_KEY",
        key_env_fallbacks: &[],
        base_url: "https://api.deepseek.com",
        default_model: "deepseek-flash",
        key_required: true,
        kind: ProviderKind::OpenAiCompat,
        local: false,
    },
    ProviderInfo {
        id: "mistral",
        key_env: "MISTRAL_API_KEY",
        key_env_fallbacks: &[],
        base_url: "https://api.mistral.ai/v1",
        default_model: "mistral-small-latest",
        key_required: true,
        kind: ProviderKind::OpenAiCompat,
        local: false,
    },
    ProviderInfo {
        id: "together",
        key_env: "TOGETHER_API_KEY",
        key_env_fallbacks: &[],
        base_url: "https://api.together.ai/v1",
        default_model: "",
        key_required: true,
        kind: ProviderKind::OpenAiCompat,
        local: false,
    },
    ProviderInfo {
        id: "huggingface",
        key_env: "HF_TOKEN",
        key_env_fallbacks: &["HUGGING_FACE_HUB_TOKEN"],
        base_url: "https://router.huggingface.co/v1",
        default_model: "",
        key_required: true,
        kind: ProviderKind::OpenAiCompat,
        local: false,
    },
    ProviderInfo {
        id: "ollama",
        key_env: "OLLAMA_API_KEY",
        key_env_fallbacks: &[],
        base_url: "http://localhost:11434/v1",
        default_model: "qwen3-vl:4b-instruct",
        key_required: false,
        kind: ProviderKind::OpenAiCompat,
        local: true,
    },
    ProviderInfo {
        id: "lmstudio",
        key_env: "OPENAI_COMPATIBLE_API_KEY",
        key_env_fallbacks: &[],
        base_url: "http://localhost:1234/v1",
        default_model: "",
        key_required: false,
        kind: ProviderKind::OpenAiCompat,
        local: true,
    },
];

/// Aliases the brain / UI also use, mapped to the canonical catalog id so
/// a key is stored exactly once no matter which spelling arrives.
fn canonical_id(provider: &str) -> &str {
    match provider.trim().to_ascii_lowercase().as_str() {
        "qwen" => "dashscope",
        "hf" => "huggingface",
        "claude" => "anthropic",
        "local" => "ollama",
        "openai-compatible" => "lmstudio",
        _ => provider.trim(),
    }
}

/// Registry lookup by provider id (aliases resolved, case-insensitive).
/// `None` for unknown ids — callers must refuse rather than invent an
/// env var or a credential entry for an unlisted provider.
pub fn provider_info(provider: &str) -> Option<&'static ProviderInfo> {
    let id = canonical_id(provider).to_ascii_lowercase();
    PROVIDERS.iter().find(|p| p.id == id)
}

/// Error with a UI-safe message. Never contains a key value: backend
/// errors are mapped to fixed strings (some keyring error variants carry
/// the raw secret bytes — those payloads are deliberately dropped).
#[derive(Debug, Clone)]
pub struct SecretError(pub String);

impl fmt::Display for SecretError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SecretError {}

type SecretResult<T> = Result<T, SecretError>;

fn err(msg: impl Into<String>) -> SecretError {
    SecretError(msg.into())
}

fn require_provider(provider: &str) -> SecretResult<&'static ProviderInfo> {
    provider_info(provider).ok_or_else(|| {
        err(format!(
            "Unknown provider \"{}\". Pick a provider from Settings.",
            provider.trim()
        ))
    })
}

/// Validate a pasted key before storage. Trims surrounding whitespace
/// (paste artefact); rejects empty, oversized, or whitespace/control
/// bearing values (a real API key never contains them — almost always a
/// paste of the wrong thing). Returns the trimmed key.
fn validate_key(key: &str) -> SecretResult<String> {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return Err(err("Paste an API key first."));
    }
    if trimmed.len() > 8192 {
        return Err(err("That key is too long to be an API key."));
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(err(
            "That does not look like an API key (it contains spaces or line breaks).",
        ));
    }
    Ok(trimmed.to_string())
}

// ---------------------------------------------------------------------------
// Backend: Windows Credential Manager (keyring) / dev fallback
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod backend {
    use super::{err, SecretResult, SERVICE};

    fn entry(provider_id: &str) -> SecretResult<keyring::Entry> {
        keyring::Entry::new(SERVICE, provider_id).map_err(|e| map_error("open", e))
    }

    /// Map keyring errors to fixed, secret-free messages. Never format
    /// the error itself: `BadEncoding`/`BadDataFormat` carry raw bytes.
    fn map_error(op: &str, e: keyring::Error) -> super::SecretError {
        use keyring::Error as E;
        let detail = match e {
            E::NoEntry => "no key is saved for this provider",
            E::NoStorageAccess(_) => "Windows Credential Manager is not accessible",
            E::PlatformFailure(_) => "Windows Credential Manager reported a failure",
            E::TooLong(_, _) => "the key is too long for Windows Credential Manager",
            E::Invalid(_, _) => "Windows Credential Manager rejected the entry",
            E::Ambiguous(_) => "more than one saved key matches this provider",
            _ => "Windows Credential Manager reported an error",
        };
        err(format!("Could not {op} the API key: {detail}."))
    }

    pub fn set(provider_id: &str, key: &str) -> SecretResult<()> {
        entry(provider_id)?
            .set_password(key)
            .map_err(|e| map_error("save", e))
    }

    pub fn get(provider_id: &str) -> SecretResult<Option<String>> {
        match entry(provider_id)?.get_password() {
            Ok(key) => Ok(Some(key)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(map_error("read", e)),
        }
    }

    pub fn delete(provider_id: &str) -> SecretResult<()> {
        match entry(provider_id)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(map_error("delete", e)),
        }
    }
}

#[cfg(not(windows))]
mod backend {
    //! Dev fallback (never a shipping path): in-memory map, plus an
    //! optional `0600` JSON file when `PARWAZ_ALLOW_DEV_SECRET_FILE=1`.
    use super::{err, SecretResult};
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::Mutex;

    static MEMORY: Mutex<Option<BTreeMap<String, String>>> = Mutex::new(None);

    fn dev_file() -> Option<PathBuf> {
        if std::env::var("PARWAZ_ALLOW_DEV_SECRET_FILE").as_deref() != Ok("1") {
            return None;
        }
        crate::settings_bridge::parwaz_config_dir()
            .ok()
            .map(|dir| dir.join("dev-secrets.json"))
    }

    fn load() -> BTreeMap<String, String> {
        let mut guard = MEMORY.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            let from_file = dev_file()
                .and_then(|path| std::fs::read_to_string(path).ok())
                .and_then(|body| serde_json::from_str::<BTreeMap<String, String>>(&body).ok())
                .unwrap_or_default();
            *guard = Some(from_file);
        }
        guard.as_ref().expect("initialised above").clone()
    }

    fn store(map: &BTreeMap<String, String>) -> SecretResult<()> {
        {
            let mut guard = MEMORY.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(map.clone());
        }
        if let Some(path) = dev_file() {
            let body = serde_json::to_string(map)
                .map_err(|_| err("Could not save the API key (dev store)."))?;
            crate::settings_bridge::write_private_file(&path, body.as_bytes())
                .map_err(|e| err(format!("Could not save the API key (dev store): {e}")))?;
        }
        Ok(())
    }

    pub fn set(provider_id: &str, key: &str) -> SecretResult<()> {
        let mut map = load();
        map.insert(provider_id.to_string(), key.to_string());
        store(&map)
    }

    pub fn get(provider_id: &str) -> SecretResult<Option<String>> {
        Ok(load().get(provider_id).cloned())
    }

    pub fn delete(provider_id: &str) -> SecretResult<()> {
        let mut map = load();
        map.remove(provider_id);
        store(&map)
    }
}

// ---------------------------------------------------------------------------
// Internal API (host-side only; keys never cross to the UI)
// ---------------------------------------------------------------------------

/// Store (or replace) the API key for a provider.
pub fn set_key(provider: &str, key: &str) -> SecretResult<()> {
    let info = require_provider(provider)?;
    let key = validate_key(key)?;
    backend::set(info.id, &key)
}

/// The stored key, host-side only (brain env, test ping). Never expose
/// this through a Tauri command.
pub fn get_key(provider: &str) -> SecretResult<Option<String>> {
    let info = require_provider(provider)?;
    backend::get(info.id)
}

/// Whether a key is saved. A backend failure is an error, not `false`,
/// so the UI never claims "no key" when the store is merely broken.
pub fn has_key(provider: &str) -> SecretResult<bool> {
    Ok(get_key(provider)?.is_some())
}

/// Delete the saved key. Deleting a key that was never saved is fine.
pub fn delete_key(provider: &str) -> SecretResult<()> {
    let info = require_provider(provider)?;
    backend::delete(info.id)
}

/// Saved-or-not for every catalog provider, for the Settings list.
pub fn key_status() -> SecretResult<BTreeMap<String, bool>> {
    let mut out = BTreeMap::new();
    for info in PROVIDERS {
        out.insert(info.id.to_string(), backend::get(info.id)?.is_some());
    }
    Ok(out)
}

/// Environment for the brain child process: for every provider with a
/// saved key, `(env_name, key)` for the primary name the brain reads
/// plus each fallback name (same value), so the brain finds the key
/// whichever name its config resolves first. Providers without a saved
/// key contribute nothing — a key in the user's own environment is left
/// alone, and no key is ever invented.
///
/// WARNING: the values are secrets. Apply them to the child `Command`
/// and drop the vector; never log, print, or serialise it.
pub fn env_for_brain() -> SecretResult<Vec<(String, String)>> {
    let mut out = Vec::new();
    for info in PROVIDERS {
        if let Some(key) = backend::get(info.id)? {
            out.push((info.key_env.to_string(), key.clone()));
            for fallback in info.key_env_fallbacks {
                out.push((fallback.to_string(), key.clone()));
            }
        }
    }
    Ok(out)
}

/// Value for `FREEFALL_APP_KEYS`: comma-joined env var *names* supplied
/// by [`env_for_brain`] (never values). The brain uses its presence to
/// say "paste it in Settings" instead of telling the user to `setx`.
/// Set it even when empty — presence is the signal.
pub fn app_keys_env_value() -> SecretResult<String> {
    let names: Vec<String> = env_for_brain()?.into_iter().map(|(name, _)| name).collect();
    Ok(names.join(","))
}

// ---------------------------------------------------------------------------
// Tauri commands (JS: invoke('set_api_key', { provider, key }) etc.)
// ---------------------------------------------------------------------------

/// `invoke('set_api_key', { provider: 'gemini', key: '…' })` → `null`.
/// The key goes UI → host → Credential Manager; it is never echoed back.
#[tauri::command]
pub fn set_api_key(provider: String, key: String) -> Result<(), String> {
    set_key(&provider, &key).map_err(|e| e.0)
}

/// `invoke('has_api_key', { provider: 'gemini' })` → `boolean`.
#[tauri::command]
pub fn has_api_key(provider: String) -> Result<bool, String> {
    has_key(&provider).map_err(|e| e.0)
}

/// `invoke('delete_api_key', { provider: 'gemini' })` → `null`.
#[tauri::command]
pub fn delete_api_key(provider: String) -> Result<(), String> {
    delete_key(&provider).map_err(|e| e.0)
}

/// `invoke('list_api_key_status')` → `{ gemini: true, groq: false, … }`.
#[tauri::command]
pub fn list_api_key_status() -> Result<BTreeMap<String, bool>, String> {
    key_status().map_err(|e| e.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_matches_brain_env_names() {
        // Spot-check the names brain/config.py DEFAULT_KEY_ENVS expects.
        assert_eq!(provider_info("gemini").unwrap().key_env, "GEMINI_API_KEY");
        // Live mode (0.1.3) reuses these keys: Gemini Live reads
        // GEMINI_API_KEY/GOOGLE_API_KEY, OpenAI Realtime OPENAI_API_KEY
        // (LIVE-CONTRACT.md Lane A §3); env_for_brain injects both
        // names for Gemini from the one Credential Manager entry.
        assert_eq!(
            provider_info("gemini").unwrap().key_env_fallbacks,
            &["GOOGLE_API_KEY"]
        );
        assert_eq!(provider_info("openai").unwrap().key_env, "OPENAI_API_KEY");
        assert_eq!(
            provider_info("vercel").unwrap().key_env,
            "AI_GATEWAY_API_KEY"
        );
        assert_eq!(
            provider_info("cloudflare").unwrap().key_env,
            "CLOUDFLARE_API_TOKEN"
        );
        assert_eq!(provider_info("huggingface").unwrap().key_env, "HF_TOKEN");
        assert_eq!(
            provider_info("lmstudio").unwrap().key_env,
            "OPENAI_COMPATIBLE_API_KEY"
        );
        assert_eq!(PROVIDERS.len(), 18);
    }

    #[test]
    fn aliases_resolve_to_one_entry() {
        assert_eq!(provider_info("qwen").unwrap().id, "dashscope");
        assert_eq!(provider_info("HF").unwrap().id, "huggingface");
        assert_eq!(provider_info("claude").unwrap().id, "anthropic");
        assert!(provider_info("not-a-provider").is_none());
        assert!(provider_info("").is_none());
    }

    #[test]
    fn key_validation() {
        assert_eq!(validate_key("  abc123  ").unwrap(), "abc123");
        assert!(validate_key("").is_err());
        assert!(validate_key("   ").is_err());
        assert!(validate_key("two words").is_err());
        assert!(validate_key("line\nbreak").is_err());
        assert!(validate_key(&"x".repeat(8193)).is_err());
    }

    #[cfg(not(windows))]
    #[test]
    fn dev_store_round_trip_and_env() {
        // Unique provider slot for this test run is not available (the
        // store is process-global), so clean up after ourselves.
        let _ = delete_key("sambanova");
        assert!(!has_key("sambanova").unwrap());
        set_key("sambanova", "test-key-not-real").unwrap();
        assert!(has_key("sambanova").unwrap());
        let env = env_for_brain().unwrap();
        assert!(env
            .iter()
            .any(|(n, v)| n == "SAMBANOVA_API_KEY" && v == "test-key-not-real"));
        assert!(app_keys_env_value().unwrap().contains("SAMBANOVA_API_KEY"));
        delete_key("sambanova").unwrap();
        assert!(!has_key("sambanova").unwrap());
        // Deleting twice is not an error.
        delete_key("sambanova").unwrap();
    }
}
