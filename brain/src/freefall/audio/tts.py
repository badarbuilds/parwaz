"""Optional spoken replies (Parwaz). Off by default: `say` lines are text
only until the user enables a voice in Settings (`tts` config /
FREEFALL_TTS). Specs:

  off                          no speech (default)
  sapi[:<voice>]               Windows SAPI on the app side: the brain does
                               no audio and no network, it returns the text
                               for the Windows client to speak with
                               System.Speech (offline, no key; available
                               voices depend on what Windows has installed,
                               e.g. en-US voices by default, Urdu only if
                               that voice pack is installed). RECOMMENDED
                               Windows route.
  edge:<voice>                 Microsoft Edge Read Aloud via the optional,
                               user-installed `edge-tts` package (NOT a
                               brain dependency: LGPL-3.0 client, aiohttp
                               deps, and an undocumented Microsoft endpoint
                               whose use outside Edge is not a licensed
                               API — it can break or be blocked without
                               notice). No key; the say text goes to
                               Microsoft. Voice e.g. en-US-AriaNeural,
                               ur-PK-UzmaNeural. Returns MP3 bytes.
  openai:<model>               OpenAI /v1/audio/speech (paid; OPENAI_API_KEY)
  openai-compatible:<model>    any OpenAI-compatible /audio/speech endpoint
                               via base_urls (key optional for local servers)
  fake                         deterministic bytes (tests)

`tts_voice` (config / FREEFALL_TTS_VOICE) picks the voice when the spec
does not carry one.

Interface for session/UI: `await make_tts(cfg.tts, cfg).synthesize(text)`
-> SpeechResult(route, text, voice, audio, mime). route "off" = show text
only; "sapi" = client speaks `text` itself (no audio attached); "audio" =
play `audio` bytes of type `mime`. `speech_payload(cfg, text)` is the
JSON-ready form ({text, route, voice, mime, audio_b64}) for the session
protocol lane to attach to a `say` event when it wires spoken replies;
this module deliberately does not change the wire protocol itself.

Consent: a hosted route (edge/openai) sends say lines — which can quote
the screen — to that company. It runs only when the user named it;
serve --only-named-hosted / a local planner turns an unnamed hosted tts
off (safety/egress.keep_unnamed_local), and ./freefall.toml may not set
tts at all (config.CWD_CONFIG_UNTRUSTED).

Latency honesty: sapi is instant and offline. edge/openai cost a network
round trip (typically ~0.5-2 s for a short line, unmeasured here) before
audio can start; synthesis is whole-line, not streaming, so keep say
lines short. Text is capped at MAX_TTS_CHARS; longer text is truncated
for speech (the full text still shows in the UI).
"""

from __future__ import annotations

import base64
import time
from dataclasses import dataclass
from typing import Protocol

import httpx

from ..config import Config, split_spec
from ..providers._http import _safe_error_text, client

MAX_TTS_CHARS = 500
DEFAULT_EDGE_VOICE = "en-US-AriaNeural"
DEFAULT_OPENAI_VOICE = "alloy"
# Local OpenAI-compatible speech servers often run without a key.
KEYLESS_VENDORS = {"openai-compatible"}


@dataclass
class SpeechResult:
    route: str  # "off" | "sapi" | "audio"
    text: str  # the text to show (and, for sapi, to speak)
    voice: str = ""
    audio: bytes | None = None  # only for route "audio"
    mime: str = ""  # e.g. "audio/mpeg" for route "audio"
    truncated: bool = False  # speech text was cut at MAX_TTS_CHARS
    last_ms: float = 0.0


class TTS(Protocol):
    name: str

    async def synthesize(self, text: str) -> SpeechResult: ...


def _speech_text(text: str) -> tuple[str, bool]:
    text = " ".join((text or "").split())
    if len(text) > MAX_TTS_CHARS:
        return text[:MAX_TTS_CHARS].rstrip(), True
    return text, False


class OffTTS:
    name = "off"

    async def synthesize(self, text: str) -> SpeechResult:
        return SpeechResult(route="off", text=text)


class SapiTTS:
    """Text-for-SAPI: the Windows client speaks it (System.Speech /
    SpeechSynthesizer, or SAPI5 SpVoice). No audio, no network, no key."""

    def __init__(self, voice: str = ""):
        self.voice = voice
        self.name = f"sapi:{voice}" if voice else "sapi"

    async def synthesize(self, text: str) -> SpeechResult:
        spoken, truncated = _speech_text(text)
        return SpeechResult(route="sapi", text=spoken, voice=self.voice, truncated=truncated)


class FakeTTS:
    name = "fake"

    def __init__(self, voice: str = ""):
        self.voice = voice
        self.calls: list[str] = []

    async def synthesize(self, text: str) -> SpeechResult:
        spoken, truncated = _speech_text(text)
        self.calls.append(spoken)
        return SpeechResult(
            route="audio",
            text=spoken,
            voice=self.voice,
            audio=b"FAKE-MP3:" + spoken.encode("utf-8"),
            mime="audio/mpeg",
            truncated=truncated,
        )


class EdgeTTS:
    """edge-tts if the user installed it; never bundled (see module doc).
    The import is lazy and injectable (`communicate_cls`) for tests."""

    def __init__(self, voice: str = "", communicate_cls=None):
        self.voice = voice or DEFAULT_EDGE_VOICE
        self.name = f"edge:{self.voice}"
        self._communicate_cls = communicate_cls
        self.last_ms = 0.0

    def _communicate(self, text: str):
        if self._communicate_cls is not None:
            return self._communicate_cls(text, self.voice)
        try:
            import edge_tts
        except ImportError as exc:
            raise RuntimeError(
                "tts edge: needs the optional edge-tts package, which Parwaz does not bundle "
                "(LGPL-3.0 client for an undocumented Microsoft endpoint); install it into the "
                'brain environment yourself, or use tts = "sapi" for the offline Windows voice'
            ) from exc
        return edge_tts.Communicate(text, self.voice)

    async def synthesize(self, text: str) -> SpeechResult:
        spoken, truncated = _speech_text(text)
        t0 = time.perf_counter()
        chunks: list[bytes] = []
        async for part in self._communicate(spoken).stream():
            if part.get("type") == "audio" and part.get("data"):
                chunks.append(part["data"])
        self.last_ms = (time.perf_counter() - t0) * 1000
        if not chunks:
            raise RuntimeError("tts edge: Microsoft speech service returned no audio")
        return SpeechResult(
            route="audio",
            text=spoken,
            voice=self.voice,
            audio=b"".join(chunks),
            mime="audio/mpeg",
            truncated=truncated,
            last_ms=self.last_ms,
        )


class OpenAISpeech:
    """POST {base_url}/audio/speech {model, input, voice, response_format}."""

    def __init__(self, model: str, api_key: str | None, base_url: str, vendor: str = "openai", voice: str = ""):
        self.model = model
        self.vendor = vendor
        self.name = f"{vendor}:{model}"
        self._key = api_key
        self.base_url = base_url
        self.voice = voice or DEFAULT_OPENAI_VOICE
        self.last_ms = 0.0
        self.last_request: dict[str, str] = {}  # payload of the last call (tests); never the key

    @property
    def key_missing(self) -> bool:
        return not self._key and self.vendor not in KEYLESS_VENDORS

    async def synthesize(self, text: str) -> SpeechResult:
        if self.key_missing:
            raise RuntimeError(f"no API key for TTS {self.name}")
        spoken, truncated = _speech_text(text)
        payload = {
            "model": self.model,
            "input": spoken,
            "voice": self.voice,
            "response_format": "mp3",
        }
        self.last_request = payload
        t0 = time.perf_counter()
        resp = await client(self.base_url).post(
            f"{self.base_url}/audio/speech",
            headers={"authorization": f"Bearer {self._key}"} if self._key else {},
            json=payload,
            timeout=httpx.Timeout(30.0),
        )
        self.last_ms = (time.perf_counter() - t0) * 1000
        if resp.status_code >= 400:
            raise RuntimeError(f"TTS HTTP {resp.status_code}: {_safe_error_text(resp.content, 200)}")
        return SpeechResult(
            route="audio",
            text=spoken,
            voice=self.voice,
            audio=resp.content,
            mime="audio/mpeg",
            truncated=truncated,
            last_ms=self.last_ms,
        )


def make_tts(spec: str, config: Config) -> TTS:
    vendor, model = split_spec(spec or "off")
    voice = getattr(config, "tts_voice", "") or ""
    if vendor in ("", "off", "none"):
        return OffTTS()
    if vendor == "sapi":
        return SapiTTS(model or voice)
    if vendor == "fake":
        return FakeTTS(model or voice)
    if vendor == "edge":
        return EdgeTTS(model or voice)
    if vendor in ("openai", "openai-compatible"):
        if not model:
            raise ValueError(f"tts {spec!r} needs a model, e.g. {vendor}:<model>")
        return OpenAISpeech(model, config.api_key(vendor), config.base_url(vendor), vendor, voice)
    raise ValueError(f"unknown TTS {spec!r}")


async def speech_payload(config: Config, text: str) -> dict:
    """JSON-ready spoken-reply payload for a `say` event, per config.tts:
    {text, route, voice, mime, audio_b64, truncated}. route "off" (the
    default) carries no audio and the client shows text only; "sapi"
    carries text for the Windows client to speak; "audio" carries base64
    MP3. Synthesis errors propagate: the caller should still show the text
    and treat speech as best-effort."""
    result = await make_tts(config.tts, config).synthesize(text)
    return {
        "text": result.text,
        "route": result.route,
        "voice": result.voice,
        "mime": result.mime,
        "audio_b64": base64.b64encode(result.audio).decode("ascii") if result.audio else "",
        "truncated": result.truncated,
    }
