"""Typed configuration from TOML + environment + CLI overrides.

Lookup order (later wins): defaults, ~/.config/freefall/config.toml,
./freefall.toml, environment (FREEFALL_*), CLI flags. The
working-directory file may not set keys, endpoints or safety settings
(CWD_CONFIG_UNTRUSTED).

API keys are never stored in config. Config only names the environment
variable that holds each key, so `secret-run exec --use NAME` style injection
works without the key touching disk.
"""

from __future__ import annotations

import ipaddress
import math
import os
import sys
import tomllib
from dataclasses import dataclass, field, fields
from pathlib import Path
from typing import Any
from urllib.parse import urlsplit

# vendor -> env var names tried in order
DEFAULT_KEY_ENVS: dict[str, list[str]] = {
    "openai": ["OPENAI_API_KEY"],
    "anthropic": ["ANTHROPIC_API_KEY", "CLAUDE_API_KEY"],
    "gemini": ["GEMINI_API_KEY", "GOOGLE_API_KEY"],
    "openrouter": ["OPENROUTER_API_KEY"],
    "deepseek": ["DEEPSEEK_API_KEY"],
    "vercel": ["AI_GATEWAY_API_KEY"],
    "openai-compatible": ["OPENAI_COMPATIBLE_API_KEY"],
    # Optional Bearer key for authenticated Ollama-compatible gateways (stock
    # local Ollama runs without one; public #1276, #1283). Only Ollama's own
    # variable: a key meant for another OpenAI-compatible server never goes
    # to Ollama's address ([keys] ollama = "NAME" picks another variable).
    "ollama": ["OLLAMA_API_KEY"],
    "deepgram": ["DEEPGRAM_API_KEY"],
    "typesafe": ["TYPESAFE_API_KEY"],
    "dashscope": ["DASHSCOPE_API_KEY"],
    # Parwaz Tier 1 hosted aliases (research/02-providers.md §5.1). Every
    # alias gets its own key env so a key meant for one provider is never
    # sent to another (openai_compatible.create falls back to the generic
    # openai-compatible key when a vendor has no entry here).
    "groq": ["GROQ_API_KEY"],
    "cerebras": ["CEREBRAS_API_KEY"],
    "mistral": ["MISTRAL_API_KEY"],
    "nvidia": ["NVIDIA_API_KEY", "NVIDIA_NIM_API_KEY"],
    "sambanova": ["SAMBANOVA_API_KEY"],
    "cloudflare": ["CLOUDFLARE_API_TOKEN", "CLOUDFLARE_API_KEY"],
    # Optional: OVH's anonymous tier needs no key; a token switches to the
    # authenticated (paid) tier. cli._key_vendor treats ovh as keyless.
    "ovh": ["OVH_AI_ENDPOINTS_ACCESS_TOKEN"],
    "qwen": ["DASHSCOPE_API_KEY"],
    "together": ["TOGETHER_API_KEY"],
    "huggingface": ["HF_TOKEN", "HUGGING_FACE_HUB_TOKEN"],
    "hf": ["HF_TOKEN", "HUGGING_FACE_HUB_TOKEN"],
    # Bearer key of a dexter-server started with DEXTER_SERVER_KEY (optional).
    "dexter": ["FREEFALL_DEXTER_KEY"],
}

DEFAULT_BASE_URLS: dict[str, str] = {
    "openai": "https://api.openai.com/v1",
    "anthropic": "https://api.anthropic.com/v1",
    "gemini": "https://generativelanguage.googleapis.com/v1beta",
    "openrouter": "https://openrouter.ai/api/v1",
    "deepseek": "https://api.deepseek.com",
    "vercel": "https://ai-gateway.vercel.sh/v1",
    # Parwaz Tier 1 hosted aliases (research/02-providers.md §5.1).
    "groq": "https://api.groq.com/openai/v1",
    "cerebras": "https://api.cerebras.ai/v1",
    "mistral": "https://api.mistral.ai/v1",
    "nvidia": "https://integrate.api.nvidia.com/v1",
    "sambanova": "https://api.sambanova.ai/v1",
    # {account_id} is a template: Config.base_url substitutes the user's
    # Cloudflare account ID from CLOUDFLARE_ACCOUNT_ID (research §5.2 item 1;
    # Settings collects the account ID, see app/catalog/providers.json).
    "cloudflare": "https://api.cloudflare.com/client/v4/accounts/{account_id}/ai/v1",
    "ovh": "https://oai.endpoints.kepler.ai.cloud.ovh.net/v1",
    "dashscope": "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
    "qwen": "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
    "together": "https://api.together.ai/v1",
    "huggingface": "https://router.huggingface.co/v1",
    "hf": "https://router.huggingface.co/v1",
    "ollama": "http://localhost:11434/v1",
    "lmstudio": "http://localhost:1234/v1",
    "vllm": "http://localhost:8000/v1",
    "openai-compatible": "http://localhost:8000/v1",
    # Local Whisper server for speech-to-text (README: Voice that stays on your Mac). Loopback only:
    # audio/stt.py refuses any other host.
    "whisper-local": "http://127.0.0.1:8178/v1",
}

# Parwaz provider fallback chain (research/02-providers.md §7), in order:
# quality+quota first, then speed, the aggregator, then progressively
# smaller free quotas, keyless OVH last. This list alone authorizes
# NOTHING: a fallback spec is used only when provider_fallback_consent
# grants its company (see fallback_consented). Default consent is empty,
# so out of the box only the primary `provider` ever receives screenshots.
# A key sitting in the environment never enables a fallback by itself.
# Note: groq qwen3.8-27b's coordinate space is unbenchmarked (research
# §5.2 item 4); it stays opt-in through consent like every other fallback.
DEFAULT_PROVIDER_FALLBACKS: list[str] = [
    "gemini:gemini-3.5-flash-lite",
    "groq:qwen/qwen3.8-27b",
    "openrouter:google/gemma-4-31b-it:free",
    "cloudflare:@cf/meta/llama-4-scout-17b-16e-instruct",
    "sambanova:gemma-4-31B-it",
    "ovh:Qwen2.5-VL-72B-Instruct",
]

FREEFALL_ENVS = {
    "FREEFALL_POINTER": "pointer",
    "FREEFALL_DEXTER_URL": "dexter_url",
    "FREEFALL_POINTER_GUARD_BOX": "pointer_guard_box",
    "FREEFALL_DEXTER_ALLOW_CLEARTEXT": "dexter_allow_cleartext",
}

# A config file is a page of settings, not a data file: cap what is read so a
# path that is a device or a runaway file cannot be pulled into memory.
MAX_CONFIG_BYTES = 1024 * 1024
CWD_CONFIG = Path("freefall.toml")
CONFIG_PATHS = [
    Path.home() / ".config" / "freefall" / "config.toml",
    CWD_CONFIG,
]
# A config file in the working directory can ride along with a cloned repo.
# It may not reroute API traffic, screen frames or voice (provider, stt,
# live_provider, grounder, decider), pick which env vars are
# read as keys, weaken the safety check, or choose a program to run (codex_bin).
# The user config and an explicit --config path keep full trust; environment
# variables still apply.
CWD_CONFIG_UNTRUSTED = frozenset(
    {
        "base_urls",
        "keys",
        "key_envs",
        "decider",
        # Which other providers and deciders an MCP caller or a client may
        # pick (safety/egress.py).
        "allowed_providers",
        "allowed_deciders",
        # Fallback providers and their per-company consent: a cloned repo
        # must not reroute screenshots to another company, nor grant the
        # consent that would let it (providers/fallback.py).
        "provider_fallbacks",
        "provider_fallback_consent",
        "risk_check",
        "risk_threshold",
        "risk_timeout_s",
        "risk_fast_path",
        "confirmations",
        "drive_allowed",
        "pointer",
        "dexter_url",
        "dexter_allow_cleartext",
        "codex_bin",
        # Where the screen and the voice go: a cloned repo must not pick
        # another company than the one the user chose.
        "provider",
        "stt",
        "stt_early",
        # Spoken replies: a cloned repo must not send the model's say lines
        # (which can quote the screen) to a hosted speech service.
        "tts",
        "tts_voice",
        # Live mode streams screen frames and the microphone to live_provider,
        # and sends screen crops to the grounder.
        "live_provider",
        "grounder",
        # Session logs and run records: a cloned repo must not turn logging on
        # or point it into a folder it controls, where it could be committed.
        "data_dir",
        "runs_dir",
        "log_sessions",
        # Which display is captured, and the frame guard's allowed box.
        "display",
        "pointer_guard_box",
        # Per-app notes go into the planner prompt: a user who turned them off
        # keeps them off whatever a cloned repo says.
        "app_notes",
        # Sent as-is to OpenAI-compatible servers: on a paid endpoint a higher
        # effort bills more reasoning tokens, so a cloned repo may not raise it.
        "reasoning_effort",
    }
)


def _is_loopback(host: str | None) -> bool:
    if not host:
        return False
    # "[::1]" as written in a URL, "localhost." as a fully qualified name.
    name = host.strip("[]").lower().rstrip(".")
    if name == "localhost":
        return True
    try:
        ip = ipaddress.ip_address(name)
    except ValueError:
        return False  # any other name may resolve off this Mac
    # ::ffff:127.0.0.1 is 127.0.0.1 (Python 3.11's is_loopback says no).
    if isinstance(ip, ipaddress.IPv6Address) and ip.ipv4_mapped is not None:
        ip = ip.ipv4_mapped
    return ip.is_loopback


def ws_proxy(url: str) -> bool | None:
    """`proxy=` for websockets' connect: None (direct) for a loopback host, so
    a local server never sends its key and frames through a proxy (as the
    httpx clients and dexter do); True (the system proxy) otherwise."""
    return None if _is_loopback(urlsplit(url).hostname) else True


def check_base_url(vendor: str, url: str) -> None:
    """Raise ValueError for a provider URL that would leak keys or screenshots.

    Keys and frames go to this URL. Credentials in the URL end up in logs, and
    cleartext http to another host sends both over the network unencrypted.
    The error never echoes the URL, which may hold a credential.
    """
    try:
        parts = urlsplit(url)
        host = parts.hostname
        _ = parts.port  # raises on a malformed port
    except ValueError:
        raise ValueError(f"base URL for {vendor!r} is not a valid URL") from None
    if parts.username is not None or parts.password is not None or "@" in parts.netloc:
        raise ValueError(f"base URL for {vendor!r} must not contain credentials")
    if parts.scheme not in ("http", "https") or not host:
        raise ValueError(f"base URL for {vendor!r} must be an http:// or https:// URL")
    cleartext_ok = os.environ.get("FREEFALL_ALLOW_CLEARTEXT_BASE_URL") == "1"
    if parts.scheme == "http" and not _is_loopback(host) and not cleartext_ok:
        raise ValueError(
            f"base URL for {vendor!r} uses cleartext http:// to {host!r}, which would send keys and screenshots "
            "unencrypted; use https://, an SSH tunnel to a local port, or set FREEFALL_ALLOW_CLEARTEXT_BASE_URL=1"
        )


# Turn limits when the user has not set max_turns. Drive tasks often need
# more than six turns: 4 of 14 real Drive runs stopped at 6 before finishing.
# The repeat detector and Esc twice still stop a run that goes nowhere.
DEFAULT_MAX_TURNS = 6
DRIVE_MAX_TURNS = 10


@dataclass
class Config:
    # Parwaz default (Badar, 2026-12-18): Gemini free tier first — native
    # vision, no card, 500 req/day on Flash-Lite (research/02-providers.md
    # §2.1/§7). Free-tier prompts may be used to improve Google products;
    # Settings must show that privacy note. NOTE: first_model.default_spec()
    # still returns the Freefall benchmark default (OpenRouter) and
    # first_model.pick() still gates Gemini behind its benchmark safety
    # check — reconciling those is Tier 2 (research §5.2 item 6), pending a
    # benchmark/safety run for gemini-3.5-flash-lite.
    provider: str = "gemini:gemini-3.5-flash-lite"
    decider: str = "openai:gpt-6-luna"
    dry_run: bool = True
    # Ordered fallback planner specs (research §7). Used ONLY for companies
    # granted in provider_fallback_consent; empty consent (the default)
    # means primary-only. Settings writes both when the user enables a
    # fallback company; FREEFALL_PROVIDER_FALLBACKS (comma-separated specs)
    # and FREEFALL_PROVIDER_FALLBACK_CONSENT (comma-separated consent keys,
    # e.g. "groq,openrouter:google,cloudflare") set them from the
    # environment. Fall-over rules: providers/fallback.py + brain/loop.py.
    provider_fallbacks: list[str] = field(default_factory=lambda: list(DEFAULT_PROVIDER_FALLBACKS))
    # Per-company consent flags, e.g. {"groq": True, "openrouter:google": True}.
    # Keys are fallback_consent_key(spec); a bare vendor key ("openrouter")
    # consents to that intermediary for any serving company — Settings
    # should write the specific key. False/absent = never used.
    provider_fallback_consent: dict[str, bool] = field(default_factory=dict)

    # capture
    max_edge: int = 1280
    fps: float = 4.0
    jpeg_quality: int = 70
    change_threshold: float = 1.5  # mean abs diff (0..255) on a small gray thumbnail
    heartbeat_s: float = 2.0  # keep a frame at least this often even if unchanged
    ring_size: int = 8
    display: int = 0  # 0 = display under the cursor, else CGDirectDisplayID index (1-based)
    exclude_bundle_ids: list[str] = field(default_factory=list)

    # brain
    # 0: the mode's default, DRIVE_MAX_TURNS in Drive (and a live terminal
    # run), DEFAULT_MAX_TURNS otherwise. Any other value, from the config
    # file, FREEFALL_MAX_TURNS or --max-turns, is used in every mode.
    max_turns: int = 0
    max_seconds: float = 120.0
    max_tokens: int = 600
    frames_per_turn: int = 1
    app_response_timeout_s: float = 1.5
    coordinate_space: str = "auto"  # how the planner writes X Y: auto (per provider) | pixels | norm1000

    # safety
    risk_threshold: float = 0.6  # normalized 0..1; at or above needs confirmation
    risk_timeout_s: float = 2.5
    risk_check: str = "mutating"  # "mutating" | "off"
    # First tier of the risk check: `press #N` on, or `type #N` of one plain
    # line into, an ordinary named text field of the accessibility table
    # skips the decider call; pixel lines never do (docs/safety.md layer 4).
    # False: every mutating command waits for the decider.
    risk_fast_path: bool = True
    # Ask before irreversible, high-risk actions (send, delete, pay,
    # credentials). False: ask only before quit and close shortcuts; deny
    # rules still apply. Only the app
    # that started this brain can turn it off per session (session.create
    # `confirmations: false`); other clients can only turn it on.
    confirmations: bool = True
    # Providers and deciders an MCP caller (freefall_run_task) or the client's
    # live.start may choose besides `provider`, `decider` and `live_provider`
    # (safety/egress.py). Local ones are always allowed. An entry without a
    # model ("openrouter") allows any model of that vendor.
    allowed_providers: list[str] = field(default_factory=list)
    allowed_deciders: list[str] = field(default_factory=list)
    # Drive mode (real mouse and keyboard) for clients other than the app
    # that started this brain. Off: their drive_consent is ignored. The app
    # that started the brain sets it per session (public #958).
    drive_allowed: bool = False

    # pointer lane: the planner writes `point "Click the Apply button"` and a
    # pointer model does the mouse work. Off unless set. FREEFALL_POINTER and
    # FREEFALL_DEXTER_URL set these from the environment.
    pointer: str = ""  # "" | "dexter" | "dexter:ws://host:port/ws"
    dexter_url: str = ""
    pointer_max_seconds: float = 20.0
    # When the screen does not show the effect, Dexter presses again. Cap it.
    pointer_max_presses: int = 2
    # "x0,y0,x1,y1" in frame pixels (with a target app the frame is the app
    # crop, so these are crop-relative): refuse any frame lit outside this box
    # (privacy.check). For benches and tests against one fixture app.
    pointer_guard_box: str = ""
    # ws:// to a host that is not this Mac is refused unless this is set.
    dexter_allow_cleartext: bool = False

    # voice
    # Parwaz default: Groq Whisper free tier (research §2.2/§4; one Groq key
    # also covers the planner fallback). Alternatives: "gemini:<model>"
    # (Gemini audio, same key as the default planner), "parakeet:v3" /
    # "whisper-local" (audio stays on this computer), "openai:<model>".
    # Naming matters: under serve --only-named-hosted or a local planner an
    # unnamed hosted stt is turned off (safety/egress.keep_unnamed_local),
    # so Settings must name the user's choice (FREEFALL_STT / --stt).
    stt: str = "groq:whisper-large-v3-turbo"
    # Spoken language as an ISO 639-1 code ("es", "fr", "pt-BR" -> "pt"); ""
    # = detect. Sent to the transcription call and named in the planner prompt.
    stt_language: str = ""
    partial_every_s: float = 1.0
    # Start transcribing in the pause before push to talk is released (or the
    # VAD closes an utterance), so the transcript is ready sooner
    # (audio/early.py). "auto": only when speech-to-text stays on this
    # computer; "on": any vendor (a cloud service may be called twice); "off".
    stt_early: str = "auto"
    # Spoken replies (audio/tts.py). Off by default: say lines are text only
    # until the user enables a voice. "sapi" = Windows SAPI on the app side
    # (offline, no key; brain returns text-for-SAPI), "edge:<voice>" =
    # optional user-installed edge-tts (Microsoft endpoint, no key),
    # "openai:<model>" / "openai-compatible:<model>" = /audio/speech.
    # FREEFALL_TTS / FREEFALL_TTS_VOICE set these from the environment.
    tts: str = "off"
    tts_voice: str = ""  # voice name for the chosen route; "" = its default

    # live mode (README: Live mode)
    live_provider: str = "gemini-live:gemini-live-1"
    grounder: str = "gemini-computer-use:gemini-3.5-flash-lite"  # "" = AX only
    live_silence_ms: int = 300  # end-of-speech silence before the live model answers

    # ChatGPT plan (provider "chatgpt:"): runs the user's own Codex CLI. Off
    # unless that provider is picked. "" = find a trusted `codex` in the usual
    # install folders, then absolute PATH folders; else an absolute path. Never
    # installed or downloaded by Freefall, and never set by ./freefall.toml.
    codex_bin: str = ""
    codex_effort: str = "low"  # reasoning effort per planner turn; "" = the model's default

    # Ollama: thinking is off by default so thinking models
    # answer with command lines fast. [ollama] think = true keeps it on for
    # every model; think = ["qwen3-vl:8b"] keeps it on for those models only.
    ollama: dict[str, Any] = field(default_factory=dict)
    # OpenAI-compatible servers (openai-compatible, lmstudio, vllm, and
    # ollama with thinking kept on): sent as `reasoning_effort` when set, e.g.
    # "none" to turn thinking off on a server that thinks by default. "" =
    # not sent. OpenRouter, DeepSeek and Vercel never send it.
    reasoning_effort: str = ""

    # storage
    runs_dir: str = "runs"
    log_sessions: bool = False  # serve: write one JSONL timing log per app session to runs_dir
    data_dir: str = str(Path.home() / ".freefall")
    # Per-app notes (data_dir/app-notes.json, `freefall notes`): sent to the
    # model only for the app they are written for. False: never sent. A
    # client can turn them off per session (session.create `app_notes: false`).
    app_notes: bool = True

    key_envs: dict[str, list[str]] = field(default_factory=lambda: {k: list(v) for k, v in DEFAULT_KEY_ENVS.items()})
    base_urls: dict[str, str] = field(default_factory=lambda: dict(DEFAULT_BASE_URLS))

    # Set by load_config only (INTERNAL_FIELDS): never from a config file or
    # the environment. `named`: the settings the user chose (a config file,
    # an FREEFALL_/FREEFALL_ variable or a flag). A planner on this
    # computer keeps every job it did not name on this computer (public
    # #1220, safety/egress.keep_local); `kept_local` says what that changed.
    named: frozenset[str] = field(default_factory=frozenset, repr=False, compare=False)
    kept_local: list[str] = field(default_factory=list, repr=False, compare=False)
    # How the app's planner choice and the user's config met (`_app_provider`).
    provider_note: str = field(default="", repr=False, compare=False)

    # ---- secrets (never stored, read from env at call time) ----
    def api_key(self, vendor: str) -> str | None:
        for name in self.key_envs.get(vendor, []):
            value = os.environ.get(name)
            if value:
                return value
        return None

    def api_key_source(self, vendor: str) -> str | None:
        """Name of the env var that supplies the key (never the value)."""
        for name in self.key_envs.get(vendor, []):
            if os.environ.get(name):
                return name
        return None

    def base_url(self, vendor: str) -> str:
        url = self.base_url_unchecked(vendor)
        if "{account_id}" in url:
            # Cloudflare Workers AI (research §5.2 item 1): the account ID
            # is part of the URL. It is an identifier, not a key, but it is
            # still scrubbed from errors/logs like one, and never echoed.
            account = (os.environ.get("CLOUDFLARE_ACCOUNT_ID") or "").strip()
            if not account:
                raise ValueError(
                    f"base URL for {vendor!r} needs your Cloudflare account ID: "
                    "set CLOUDFLARE_ACCOUNT_ID (Settings > Models > Cloudflare)"
                )
            if not all(c.isalnum() or c in "_-" for c in account):
                raise ValueError("CLOUDFLARE_ACCOUNT_ID is not a valid account ID")
            from .redact import remember_env

            remember_env("CLOUDFLARE_ACCOUNT_ID")
            url = url.replace("{account_id}", account)
        if url:
            check_base_url(vendor, url)
        return url

    def base_url_unchecked(self, vendor: str) -> str:
        """The configured URL before check_base_url. Only for callers with a
        stricter check of their own (whisper-local: loopback only, in
        audio/stt.loopback_url)."""
        env = os.environ.get(f"FREEFALL_{vendor.upper().replace('-', '_')}_BASE_URL")
        return (env or self.base_urls.get(vendor) or "").rstrip("/")

    def ollama_think(self, model: str) -> bool:
        """True when config keeps Ollama thinking on for `model`."""
        think = self.ollama.get("think", False)
        if isinstance(think, list):
            return model in think
        return think is True

    def set_key_env(self, vendor: str, env_name: str) -> None:
        from .redact import remember_env

        remember_env(env_name)  # its value is scrubbed from provider errors
        envs = self.key_envs.setdefault(vendor, [])
        if env_name in envs:
            envs.remove(env_name)
        envs.insert(0, env_name)

    def turns_for(self, mode: str) -> int:
        """The turn limit for a run in `mode` (dry-run, background, drive,
        guide). The user's own max_turns wins; otherwise Drive gets more
        turns than the other modes."""
        if self.max_turns > 0:
            return self.max_turns
        return DRIVE_MAX_TURNS if mode == "drive" else DEFAULT_MAX_TURNS

    def public_dict(self) -> dict[str, Any]:
        """Config for logs. Contains env var names only, never values."""
        out = {f.name: getattr(self, f.name) for f in fields(self)}
        out["named"] = sorted(self.named)  # JSON has no sets
        return out


def _checked(key: str, current: Any, value: Any) -> Any:
    """Validate one TOML value against the field it sets.

    tomllib keeps strings, numbers and booleans apart, so without this a
    quoted number is stored as a str and only crashes where it is used
    (range(max_turns + 1), deque(maxlen=...), asyncio.timeout(...),
    risk >= threshold). Ints are allowed for float fields: TOML users write
    fps = 4, not 4.0.
    """
    if isinstance(current, bool):
        expected, ok = "a boolean", isinstance(value, bool)
    elif isinstance(current, int):
        expected, ok = "an integer", isinstance(value, int) and not isinstance(value, bool)
    elif isinstance(current, float):
        expected, ok = "a number", isinstance(value, (int, float)) and not isinstance(value, bool)
        if ok:
            value = float(value)
    elif isinstance(current, str):
        expected, ok = "a string", isinstance(value, str)
    elif isinstance(current, list):
        expected, ok = (
            "a list of strings",
            isinstance(value, list) and all(isinstance(item, str) for item in value),
        )
    elif isinstance(current, dict):
        expected, ok = "a table", isinstance(value, dict)
    else:
        return value
    if not ok:
        raise ValueError(f"config {key!r} must be {expected}, got {value!r}")
    return value


def _checked_ollama(value: Any) -> dict[str, Any]:
    """[ollama] table: think = true | false | ["model", ...]."""
    if not isinstance(value, dict):
        raise ValueError(f"config 'ollama' must be a table, got {value!r}")
    think = value.get("think", False)
    if not (isinstance(think, bool) or (isinstance(think, list) and all(isinstance(m, str) for m in think))):
        raise ValueError(f"config 'ollama.think' must be true, false or a list of model names, got {think!r}")
    unknown = sorted(set(value) - {"think"})
    if unknown:
        raise ValueError(f"config 'ollama' has unknown keys: {', '.join(unknown)}")
    return dict(value)


INTERNAL_FIELDS = frozenset({"named", "kept_local", "provider_note"})


def _apply(cfg: Config, data: dict[str, Any]) -> set[str]:
    """Set what `data` names; returns the settings it set."""
    names = {f.name for f in fields(cfg)} - INTERNAL_FIELDS
    applied = set()
    for key, value in data.items():
        key = key.replace("-", "_")
        if key in names or key in ("keys", "ollama"):
            applied.add(key)
        if key in ("keys", "base_urls"):
            if not isinstance(value, dict) or not all(isinstance(item, str) for item in value.values()):
                raise ValueError(f"config {key!r} must be a table of strings")
            if key == "keys":
                for vendor, env_name in value.items():
                    cfg.set_key_env(vendor, env_name)
            else:
                cfg.base_urls.update(value)
        elif key == "ollama":
            cfg.ollama.update(_checked_ollama(value))
        elif key in names:
            setattr(cfg, key, _checked(key, getattr(cfg, key), value))
    return applied


def _coerce(current: Any, raw: str, env: str = "") -> Any:
    if isinstance(current, bool):
        return raw.lower() in {"1", "true", "yes", "on"}
    if isinstance(current, int):
        try:
            return int(raw)
        except ValueError:
            name = env or "value"
            raise ConfigError(f"{name} must be an integer, got {raw!r}") from None
    if isinstance(current, float):
        try:
            value = float(raw)
        except ValueError:
            name = env or "value"
            raise ConfigError(f"{name} must be a number, got {raw!r}") from None
        if not math.isfinite(value):
            name = env or "value"
            raise ConfigError(f"{name} must be a finite number, got {raw!r}")
        return value
    if isinstance(current, list):
        # "com.one, com.two" is the way people write a list. A leftover space
        # would be part of the id, so it would never match the real bundle id.
        return [p.strip() for p in raw.split(",") if p.strip()]
    return raw


class ConfigError(ValueError):
    """A config file could not be opened or parsed."""


def _untrusted(data: dict[str, Any]) -> dict[str, Any]:
    """Drop keys a working-directory config may not set, and say which."""
    dropped = [k for k in data if str(k).replace("-", "_") in CWD_CONFIG_UNTRUSTED]
    if dropped:
        from . import hostlog

        hostlog.log(
            "warn",
            "brain",
            f"ignoring {', '.join(dropped)} from ./freefall.toml (a working-directory "
            "config may not change keys, endpoints or safety checks; use the user config or --config)",
        )
    return {k: v for k, v in data.items() if k not in dropped}


def _only_adds_exclusions(cfg: Config, data: dict[str, Any]) -> dict[str, Any]:
    """A working-directory config may hide more apps from capture, never fewer:
    its exclude_bundle_ids joins the trusted list instead of replacing it (an
    empty list would otherwise show a password manager in frames again)."""
    out = {}
    for key, value in data.items():
        if str(key).replace("-", "_") == "exclude_bundle_ids":
            trusted = cfg.exclude_bundle_ids
            more = _checked("exclude_bundle_ids", trusted, value)
            value = trusted + [b for b in more if b not in trusted]
        out[key] = value
    return out


# Vendors that route to another company's model: the company is the model's
# prefix ("openrouter:google/..." goes to Google, "openrouter:anthropic/..."
# to Anthropic), so the vendor alone does not say who gets the screen.
# together/huggingface/hf route to other labs' models too (research §5.2
# item 5). Cloudflare model IDs (@cf/<lab>/...) stay vendor-only: consent
# copy names Cloudflare plus the model lab.
ROUTING_VENDORS = frozenset({"openrouter", "vercel", "together", "huggingface", "hf"})
# Specs that wrap another spec: "structured:<provider spec>", "jev:openrouter:<model>".
WRAPPING_VENDORS = {"structured": "structured", "jev": "jev", "typesafe": "jev"}


def _service(spec: str) -> tuple[str, ...]:
    """Who receives the screen for `spec`: equal for two specs only when they
    reach the same company. A self-hosted server (ollama, lmstudio, vllm,
    openai-compatible) or a direct vendor (openai, anthropic) is its vendor."""
    vendor, rest = split_spec(spec)
    if vendor in WRAPPING_VENDORS:
        inner = _service(rest) if ":" in rest else ()
        return (WRAPPING_VENDORS[vendor], *inner)
    if vendor in ROUTING_VENDORS:
        company, sep, _ = rest.partition("/")
        return (vendor, company.strip().lower() if sep else rest.strip().lower())
    return (vendor,)


def _app_provider(cfg: Config, app: str, user_named: bool) -> None:
    """The app's planner choice against the one the user wrote (public #1276).
    The user's model wins on the service the app chose: the app's Local
    default must not replace the model a config file names for that server.
    On another service the app's choice stays: the app told the user which
    company gets the screen, and that company must not change behind it.
    Through OpenRouter or Vercel the service is the model's company."""
    if user_named and _service(cfg.provider) == _service(app):
        if cfg.provider != app:
            cfg.provider_note = f"planner {cfg.provider} from your config file or environment, not the app's {app}"
        return
    if user_named and cfg.provider != app:
        cfg.provider_note = (
            f"your config file or environment names planner {cfg.provider}, but the app chose {app} on another "
            "service, so the app's choice is used (change it in Settings > Models)"
        )
    cfg.provider = app


def load_config(
    path: str | Path | None = None,
    overrides: dict[str, Any] | None = None,
    app_provider: str | None = None,
) -> Config:
    """Built-in defaults, then the config files, the environment and
    `overrides`. `app_provider` is the planner the app chose (`serve
    --app-provider`): see `_app_provider`."""
    cfg = Config()
    named: set[str] = set()
    paths = [Path(path).expanduser()] if path is not None else CONFIG_PATHS
    for p in paths:
        if not p.is_file():
            if path is None:
                continue
            # An explicit --config that is a directory, a device or a FIFO is
            # not a config file: /dev/zero never ends (MemoryError) and a FIFO
            # blocks until a writer appears, so refuse the path instead of
            # opening it.
            if p.exists():
                raise ConfigError(f"cannot read config {p}: not a regular file")
            # A path that does not exist falls through: reading it reports
            # "No such file or directory" like before.
        elif p.stat().st_size > MAX_CONFIG_BYTES:
            raise ConfigError(f"cannot read config {p}: larger than {MAX_CONFIG_BYTES} bytes")
        try:
            # Windows PowerShell 5.1 writes a leading BOM with -Encoding UTF8.
            data = tomllib.loads(p.read_bytes().decode("utf-8-sig"))
            if path is None and p == CWD_CONFIG:
                data = _only_adds_exclusions(cfg, _untrusted(data))
            named |= _apply(cfg, data)
        except (OSError, ValueError) as exc:
            detail = exc.strerror if isinstance(exc, OSError) else str(exc)
            raise ConfigError(f"cannot read config {p}: {detail}") from exc
    for f in fields(cfg):
        if f.name in INTERNAL_FIELDS:
            continue
        env = f"FREEFALL_{f.name.upper()}"
        raw = os.environ.get(env)
        if raw is not None and not isinstance(getattr(cfg, f.name), dict):
            setattr(cfg, f.name, _coerce(getattr(cfg, f.name), raw, env))
            named.add(f.name)
    for env, name in FREEFALL_ENVS.items():
        if os.environ.get(env):
            setattr(cfg, name, _coerce(getattr(cfg, name), os.environ[env], env))
            named.add(name)
    # Consent is a table in TOML; from the environment (how the app injects
    # Settings choices) it is a comma-separated list of consent keys:
    # FREEFALL_PROVIDER_FALLBACK_CONSENT=groq,openrouter:google,cloudflare
    consent_env = os.environ.get("FREEFALL_PROVIDER_FALLBACK_CONSENT")
    if consent_env is not None:
        cfg.provider_fallback_consent = {_consent_name(part): True for part in consent_env.split(",") if part.strip()}
        named.add("provider_fallback_consent")
    if overrides:
        named |= _apply(cfg, {k: v for k, v in overrides.items() if v is not None})
    if app_provider and not (overrides or {}).get("provider"):
        _app_provider(cfg, app_provider, "provider" in named)
        named.add("provider")
    cfg.named = frozenset(named)
    # Path("") is the current directory. Only store notes, tasks or logs
    # there if the user chose it explicitly (e.g. ".").
    if not cfg.data_dir.strip():
        raise ConfigError("data_dir cannot be blank (check FREEFALL_DATA_DIR or the config file)")
    if not cfg.runs_dir.strip():
        raise ConfigError("runs_dir cannot be blank (check --runs-dir, FREEFALL_RUNS_DIR or the config file)")
    # A zero-length deque silently drops every frame. A turn needs at least one.
    if not 1 <= cfg.ring_size <= sys.maxsize:
        raise ConfigError(
            f"ring_size must be between 1 and {sys.maxsize} (check FREEFALL_RING_SIZE or the config file)"
        )
    if cfg.max_turns < 0:
        raise ConfigError(
            "max_turns must be 0 (the mode's default) or more "
            "(check --max-turns, FREEFALL_MAX_TURNS or the config file)"
        )
    if cfg.frames_per_turn < 1:
        raise ConfigError("frames_per_turn must be at least 1 (check FREEFALL_FRAMES_PER_TURN or the config file)")
    early = str(cfg.stt_early or "auto").strip().lower()
    if early not in ("auto", "on", "off"):
        raise ConfigError(
            f"stt_early must be auto, on or off, not {cfg.stt_early!r} (check FREEFALL_STT_EARLY or the config file)"
        )
    cfg.stt_early = early
    # Fallback specs and consent: fail at load, not mid-task, and never let
    # a malformed consent value read as a grant.
    for spec in cfg.provider_fallbacks:
        vendor, model = split_spec(str(spec))
        if not vendor or (not model and vendor not in ("fake", "chatgpt", "codex")):
            raise ConfigError(
                f"provider_fallbacks entry {spec!r} must be vendor:model "
                "(check FREEFALL_PROVIDER_FALLBACKS or the config file)"
            )
    if not isinstance(cfg.provider_fallback_consent, dict) or not all(
        isinstance(k, str) and isinstance(v, bool) for k, v in cfg.provider_fallback_consent.items()
    ):
        raise ConfigError(
            "provider_fallback_consent must be a table of true/false flags, "
            'e.g. [provider_fallback_consent] groq = true, "openrouter:google" = true'
        )
    cfg.provider_fallback_consent = {_consent_name(k): v for k, v in cfg.provider_fallback_consent.items()}
    tts_vendor = split_spec(str(cfg.tts or "off"))[0] or "off"
    if tts_vendor not in ("off", "sapi", "edge", "openai", "openai-compatible", "fake"):
        raise ConfigError(
            f"tts must be off, sapi, edge:<voice>, openai:<model> or openai-compatible:<model>, "
            f"not {cfg.tts!r} (check FREEFALL_TTS or the config file)"
        )
    # public #1220: a planner on this computer keeps the safety check and
    # speech-to-text on it too, unless the user named a hosted one.
    from .safety.egress import keep_local

    cfg.kept_local = keep_local(cfg)
    return cfg


def split_spec(spec: str) -> tuple[str, str]:
    """ "openrouter:google/gemini-2.5-flash" -> ("openrouter", "google/gemini-2.5-flash")."""
    vendor, sep, rest = spec.partition(":")
    if not sep:
        return vendor.strip().lower(), ""
    return vendor.strip().lower(), rest.strip()


# Vendor aliases that reach the same company, for consent keys: consent for
# "google" is consent for "gemini", "hf" for "huggingface", and so on.
_CONSENT_ALIASES = {"google": "gemini", "claude": "anthropic", "hf": "huggingface", "qwen": "dashscope"}


def _consent_name(name: str) -> str:
    name = name.strip().lower()
    vendor, sep, rest = name.partition(":")
    vendor = _CONSENT_ALIASES.get(vendor, vendor)
    return f"{vendor}:{rest}" if sep and rest else vendor


def fallback_consent_key(spec: str) -> str:
    """The provider_fallback_consent key that authorizes fallback `spec`:
    the vendor for a direct provider ("groq", "cloudflare", "sambanova",
    "ovh", "gemini"), and "vendor:company" for a routing vendor, where both
    the intermediary and the serving company receive the screenshots
    ("openrouter:google"). Settings writes exactly this key per company."""
    vendor, rest = split_spec(spec)
    vendor = _CONSENT_ALIASES.get(vendor, vendor)
    if vendor in ROUTING_VENDORS:
        company, sep, _ = rest.partition("/")
        if sep and company.strip():
            return f"{vendor}:{company.strip().lower()}"
    return vendor


def fallback_consented(cfg: Config, spec: str) -> bool:
    """True only when the user granted consent for `spec`'s company. A bare
    vendor key ("openrouter": true) consents to that intermediary for any
    serving company; the specific key ("openrouter:google") is what
    Settings should write. Absent or False never consents, and a key in
    the environment is not consent."""
    consent = {_consent_name(str(k)): v is True for k, v in (cfg.provider_fallback_consent or {}).items()}
    if consent.get(fallback_consent_key(spec)):
        return True
    vendor = _CONSENT_ALIASES.get(split_spec(spec)[0], split_spec(spec)[0])
    return bool(consent.get(vendor))


def consented_fallbacks(cfg: Config, primary: str | None = None) -> list[str]:
    """The fallback specs that may actually be used, in configured order:
    consented companies only, duplicates and the primary spec itself
    dropped. Empty by default (no consent granted = primary only)."""
    primary = (primary if primary is not None else cfg.provider).strip()
    out: list[str] = []
    for spec in cfg.provider_fallbacks or []:
        spec = str(spec).strip()
        if not spec or spec == primary or spec in out:
            continue
        if fallback_consented(cfg, spec):
            out.append(spec)
    return out
