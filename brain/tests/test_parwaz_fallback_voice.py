"""Parwaz Lane I: provider fallback chain + consent, STT routes, TTS.

All fakes: no network, no real keys (fake values only), no edge-tts.
"""

from __future__ import annotations

import asyncio
import base64

import pytest

from freefall.audio import stt as stt_mod
from freefall.audio import tts as tts_mod
from freefall.audio.stt import make_stt, transcribe_pcm
from freefall.audio.tts import EdgeTTS, make_tts, speech_payload
from freefall.config import (
    DEFAULT_PROVIDER_FALLBACKS,
    Config,
    consented_fallbacks,
    fallback_consent_key,
    load_config,
)
from freefall.providers.base import Message, ProviderError, StreamTiming, fallover_reason
from freefall.providers.fallback import FallbackProvider, fallback_specs

CHAIN = [
    "gemini:gemini-3.5-flash-lite",
    "groq:qwen/qwen3.8-27b",
    "openrouter:google/gemma-4-31b-it:free",
    "cloudflare:@cf/meta/llama-4-scout-17b-16e-instruct",
    "sambanova:gemma-4-31B-it",
    "ovh:Qwen2.5-VL-72B-Instruct",
]


def run(coro):
    return asyncio.run(coro)


# --------------------------------------------------------------------- config


def test_default_chain_order_and_primary_only_without_consent(monkeypatch):
    assert DEFAULT_PROVIDER_FALLBACKS == CHAIN
    cfg = Config()
    assert cfg.provider_fallbacks == CHAIN
    assert cfg.provider_fallback_consent == {}
    # Keys in the environment are NOT consent.
    for env in ("GROQ_API_KEY", "OPENROUTER_API_KEY", "CLOUDFLARE_API_TOKEN", "SAMBANOVA_API_KEY"):
        monkeypatch.setenv(env, "fake-key")
    assert consented_fallbacks(cfg) == []
    assert fallback_specs(cfg) == []


def test_consent_keys_per_company():
    assert fallback_consent_key("groq:qwen/qwen3.8-27b") == "groq"
    assert fallback_consent_key("cloudflare:@cf/meta/llama-4-scout-17b-16e-instruct") == "cloudflare"
    assert fallback_consent_key("ovh:Qwen2.5-VL-72B-Instruct") == "ovh"
    # Routing vendor: intermediary + serving company.
    assert fallback_consent_key("openrouter:google/gemma-4-31b-it:free") == "openrouter:google"
    assert fallback_consent_key("google:gemini-3.5-flash-lite") == "gemini"


def test_only_consented_companies_in_chain_order(monkeypatch):
    monkeypatch.setenv("GROQ_API_KEY", "fake")
    monkeypatch.setenv("OPENROUTER_API_KEY", "fake")
    monkeypatch.setenv("SAMBANOVA_API_KEY", "fake")
    cfg = Config(provider_fallback_consent={"sambanova": True, "groq": True, "openrouter:google": False})
    # Chain order wins over consent-dict order; False never consents; the
    # primary spec itself is dropped even though gemini is in the chain.
    assert consented_fallbacks(cfg) == ["groq:qwen/qwen3.8-27b", "sambanova:gemma-4-31B-it"]
    assert fallback_specs(cfg) == ["groq:qwen/qwen3.8-27b", "sambanova:gemma-4-31B-it"]


def test_bare_vendor_consent_and_missing_key_skip(monkeypatch):
    monkeypatch.delenv("GROQ_API_KEY", raising=False)
    monkeypatch.setenv("OPENROUTER_API_KEY", "fake")
    cfg = Config(provider_fallback_consent={"groq": True, "openrouter": True, "ovh": True})
    assert consented_fallbacks(cfg) == [
        "groq:qwen/qwen3.8-27b",
        "openrouter:google/gemma-4-31b-it:free",
        "ovh:Qwen2.5-VL-72B-Instruct",
    ]
    # Groq has no key: skipped so it cannot cost a failed turn. OVH is
    # keyless (anonymous tier) and stays.
    assert fallback_specs(cfg) == [
        "openrouter:google/gemma-4-31b-it:free",
        "ovh:Qwen2.5-VL-72B-Instruct",
    ]


def test_load_config_consent_from_toml_and_env(tmp_path, monkeypatch):
    cfg_file = tmp_path / "config.toml"
    cfg_file.write_text('[provider_fallback_consent]\ngroq = true\n"openrouter:google" = true\ncloudflare = false\n')
    cfg = load_config(cfg_file)
    assert cfg.provider_fallback_consent == {"groq": True, "openrouter:google": True, "cloudflare": False}
    monkeypatch.setenv("FREEFALL_PROVIDER_FALLBACK_CONSENT", "groq, sambanova")
    monkeypatch.setenv("FREEFALL_PROVIDER_FALLBACKS", "groq:qwen/qwen3.8-27b,sambanova:gemma-4-31B-it")
    cfg = load_config(cfg_file)
    assert cfg.provider_fallback_consent == {"groq": True, "sambanova": True}
    assert cfg.provider_fallbacks == ["groq:qwen/qwen3.8-27b", "sambanova:gemma-4-31B-it"]


def test_cwd_config_cannot_grant_consent_or_tts(tmp_path, monkeypatch):
    home = tmp_path / "home"
    home.mkdir()
    work = tmp_path / "work"
    work.mkdir()
    (work / "freefall.toml").write_text(
        'provider_fallbacks = ["groq:qwen/qwen3.8-27b"]\n'
        'tts = "edge:en-US-AriaNeural"\n'
        "[provider_fallback_consent]\ngroq = true\n"
    )
    monkeypatch.setenv("HOME", str(home))
    monkeypatch.chdir(work)
    cfg = load_config()
    assert cfg.provider_fallback_consent == {}
    assert cfg.tts == "off"
    assert consented_fallbacks(cfg) == []


def test_load_config_rejects_bad_fallback_and_tts(tmp_path):
    bad = tmp_path / "bad.toml"
    bad.write_text('provider_fallbacks = ["groq"]\n')
    with pytest.raises(ValueError, match="provider_fallbacks"):
        load_config(bad)
    bad.write_text('tts = "carrier-pigeon"\n')
    with pytest.raises(ValueError, match="tts"):
        load_config(bad)


# ------------------------------------------------------------------- fallover


@pytest.mark.parametrize(
    "status,reason",
    [
        (429, "rate_limited"),
        (401, "auth"),
        (403, "auth"),
        (402, "payment"),
        (404, "not_found"),
        (500, "server"),
        (503, "server"),
        (400, None),
        (413, None),
        (422, None),
    ],
)
def test_fallover_reason_statuses(status, reason):
    assert fallover_reason(ProviderError(f"HTTP {status} from x", status=status)) == reason


def test_fallover_reason_missing_key_and_network():
    assert fallover_reason(ProviderError("no Gemini API key (set GEMINI_API_KEY)")) == "not_configured"
    import httpx

    assert fallover_reason(httpx.ConnectError("refused")) == "network"
    assert fallover_reason(ProviderError("model said something odd")) is None


class ScriptedProvider:
    supports_images = True
    supports_audio_in = False

    def __init__(self, name, outcomes):
        self.name = name
        self.outcomes = list(outcomes)  # str chunks or an Exception to raise
        self.calls = 0
        self.timing = StreamTiming()
        self.coordinate_space = "pixels"

    async def stream(self, messages, *, images=(), tools=(), max_tokens=800):
        self.calls += 1
        self.timing = StreamTiming()
        for outcome in self.outcomes:
            if isinstance(outcome, Exception):
                raise outcome
            yield outcome


def collect(provider):
    async def go():
        return "".join([chunk async for chunk in provider.stream([Message("user", "hi")])])

    return run(go())


def test_fallback_provider_falls_over_on_429_and_auth():
    primary = ScriptedProvider("gemini:x", [ProviderError("HTTP 429", status=429)])
    groq = ScriptedProvider("groq:y", ['done "ok"\n'])
    provider = FallbackProvider(primary, [("groq:y", lambda: groq)])
    assert collect(provider) == 'done "ok"\n'
    assert provider.switches == [("gemini:x", "groq:y", "rate_limited")]
    assert provider.active_spec == "groq:y"
    # Stays on the fallback: no flapping back to the rate-limited primary.
    assert collect(provider) == 'done "ok"\n'
    assert primary.calls == 1 and groq.calls == 2


def test_fallback_provider_never_falls_over_after_text_or_on_400():
    primary = ScriptedProvider("gemini:x", ['say "hi"\n', ProviderError("HTTP 503", status=503)])
    groq = ScriptedProvider("groq:y", ['done "ok"\n'])
    provider = FallbackProvider(primary, [("groq:y", lambda: groq)])
    with pytest.raises(ProviderError):
        collect(provider)
    assert groq.calls == 0 and provider.switches == []

    primary = ScriptedProvider("gemini:x", [ProviderError("HTTP 400 bad request", status=400)])
    provider = FallbackProvider(primary, [("groq:y", lambda: groq)])
    with pytest.raises(ProviderError):
        collect(provider)
    assert groq.calls == 0


def test_fallback_provider_skips_unbuildable_and_exhausts():
    primary = ScriptedProvider("gemini:x", [ProviderError("HTTP 401", status=401)])
    ovh = ScriptedProvider("ovh:z", ['done "ok"\n'])

    def broken():
        raise ValueError("needs CLOUDFLARE_ACCOUNT_ID")

    provider = FallbackProvider(primary, [("cloudflare:c", broken), ("ovh:z", lambda: ovh)])
    assert collect(provider) == 'done "ok"\n'
    assert provider.switches == [("gemini:x", "ovh:z", "auth")]

    primary = ScriptedProvider("gemini:x", [ProviderError("HTTP 429", status=429)])
    provider = FallbackProvider(primary, [])
    with pytest.raises(ProviderError):
        collect(provider)


# ------------------------------------------------------------------ loop level


def _brain(primary, fallbacks, monkeypatch):
    import brain_host

    brain_host.as_brain_host(monkeypatch, "windows")
    from freefall.act.events import HeldState
    from freefall.act.executor import ExecResult
    from freefall.brain import Brain, BrainConfig
    from freefall.capture.ring import FrameRing
    from freefall.clock import SessionClock
    from freefall.safety import KillSwitch, SafetyGate
    from freefall.tasks import TaskStore
    from freefall.types import Frame

    clock = SessionClock()
    ring = FrameRing(8)
    ring.push(Frame(jpeg=b"\xff\xd8fake", width=1280, height=800, t=clock.now()))

    class Sink:
        def __init__(self):
            self.held = HeldState()
            self.killswitch = KillSwitch()
            self.executed = []

        async def execute(self, cmd, frame):
            self.executed.append(cmd.raw)
            return ExecResult(cmd)

        def release_all(self):
            return []

    sink = Sink()
    brain = Brain(
        provider=primary,
        fallback_providers=fallbacks,
        decider=None,
        ring=ring,
        executor=sink,
        gate=SafetyGate(None, platform="windows"),
        clock=clock,
        tasks=TaskStore(":memory:"),
        killswitch=sink.killswitch,
        printer=lambda _: None,
        config=BrainConfig(dry_run=True, max_turns=4, verify_done=False, early_done_threshold=None, replan_check=False),
    )
    brain._blip_sleep = lambda _s: asyncio.sleep(0)
    return brain, sink


def test_loop_switches_provider_on_429_and_replans_turn(monkeypatch):
    primary = ScriptedProvider("gemini:x", [ProviderError("HTTP 429 quota", status=429)])
    primary.coordinate_space = "norm1000"
    groq = ScriptedProvider("groq:y", ['done "finished on fallback"\n'])
    brain, sink = _brain(primary, [("groq:y", lambda: groq)], monkeypatch)
    result = run(brain.run("do the thing"))
    assert result.status == "done"
    assert brain.provider_switches == [("gemini:x", "groq:y", "rate_limited")]
    assert brain.provider is groq
    assert brain.space == "pixels"  # rebuilt for the fallback model
    assert primary.calls == 1 and groq.calls == 1


def test_loop_blip_retries_same_provider_before_falling_over(monkeypatch):
    primary = ScriptedProvider("gemini:x", [ProviderError("HTTP 503", status=503)])
    groq = ScriptedProvider("groq:y", ['done "finished on fallback"\n'])
    brain, _sink = _brain(primary, [("groq:y", lambda: groq)], monkeypatch)
    result = run(brain.run("do the thing"))
    assert result.status == "done"
    # 5xx: one same-provider retry first, then the switch.
    assert primary.calls == 2 and groq.calls == 1
    assert brain.provider_switches == [("gemini:x", "groq:y", "server")]


def test_loop_without_consent_never_switches(monkeypatch):
    primary = ScriptedProvider("gemini:x", [ProviderError("HTTP 401 bad key", status=401)])
    brain, _sink = _brain(primary, [], monkeypatch)
    result = run(brain.run("do the thing"))
    assert result.status == "error"
    assert brain.provider_switches == []
    assert primary.calls == 1


# ------------------------------------------------------------------------- STT


class FakeResponse:
    def __init__(self, payload, status_code=200, content=b""):
        self._payload = payload
        self.status_code = status_code
        self.content = content

    def json(self):
        return self._payload


class FakeHTTPClient:
    def __init__(self, response):
        self.response = response
        self.calls = []

    async def post(self, url, **kwargs):
        self.calls.append((url, kwargs))
        return self.response


PCM = b"\x00\x10" * 2400  # 0.1 s at 24 kHz


def test_stt_default_is_groq_whisper_and_route_is_wired(monkeypatch):
    assert Config().stt == "groq:whisper-large-v3-turbo"
    monkeypatch.setenv("GROQ_API_KEY", "fake-groq-key")
    fake = FakeHTTPClient(FakeResponse({"text": "  open notepad  "}))
    monkeypatch.setattr(stt_mod, "client", lambda base_url="": fake)
    cfg = Config(stt_language="ur")
    text = run(transcribe_pcm(cfg, PCM, 24000))
    assert text == "open notepad"
    url, kwargs = fake.calls[0]
    assert url == "https://api.groq.com/openai/v1/audio/transcriptions"
    assert kwargs["headers"] == {"authorization": "Bearer fake-groq-key"}
    assert kwargs["data"] == {
        "model": "whisper-large-v3-turbo",
        "response_format": "json",
        "language": "ur",
    }
    filename, wav, mime = kwargs["files"]["file"]
    assert (filename, mime) == ("audio.wav", "audio/wav")
    assert wav[:4] == b"RIFF"


def test_stt_gemini_audio_route(monkeypatch):
    monkeypatch.setenv("GEMINI_API_KEY", "fake-gemini-key")
    payload = {"candidates": [{"content": {"parts": [{"text": "hello parwaz"}]}}]}
    fake = FakeHTTPClient(FakeResponse(payload))
    monkeypatch.setattr(stt_mod, "client", lambda base_url="": fake)
    cfg = Config(stt="gemini:gemini-3.5-flash-lite", stt_language="ur")
    assert run(transcribe_pcm(cfg, PCM, 24000)) == "hello parwaz"
    url, kwargs = fake.calls[0]
    assert url.endswith("/models/gemini-3.5-flash-lite:generateContent")
    assert kwargs["headers"]["x-goog-api-key"] == "fake-gemini-key"
    parts = kwargs["json"]["contents"][0]["parts"]
    assert parts[0]["inline_data"]["mime_type"] == "audio/wav"
    assert base64.b64decode(parts[0]["inline_data"]["data"])[:4] == b"RIFF"
    assert "Urdu" in parts[1]["text"]


def test_serve_notes_pairs_gemini_planner_key_with_gemini_stt(monkeypatch):
    from freefall.cli import serve_notes

    monkeypatch.setenv("GEMINI_API_KEY", "fake")
    monkeypatch.delenv("GROQ_API_KEY", raising=False)
    cfg = Config()  # gemini planner, groq stt default (unnamed)
    notes = serve_notes(cfg)
    assert cfg.stt == "gemini:gemini-3.5-flash-lite"
    assert any("speech-to-text" in n for n in notes)
    # A named stt is never silently replaced.
    cfg = Config()
    cfg.named = frozenset({"stt"})
    serve_notes(cfg)
    assert cfg.stt == "off"  # no Groq key: off, not rerouted


def test_stt_missing_key_is_named(monkeypatch):
    monkeypatch.delenv("GROQ_API_KEY", raising=False)
    stt = make_stt("groq:whisper-large-v3-turbo", Config())
    assert stt_mod.missing_key(stt)
    with pytest.raises(stt_mod.MissingSTTKey):
        run(stt.transcribe(PCM, 24000))


# ------------------------------------------------------------------------- TTS


def test_tts_off_by_default():
    assert Config().tts == "off"
    payload = run(speech_payload(Config(), "hello"))
    assert payload == {
        "text": "hello",
        "route": "off",
        "voice": "",
        "mime": "",
        "audio_b64": "",
        "truncated": False,
    }


def test_tts_sapi_returns_text_for_windows():
    payload = run(speech_payload(Config(tts="sapi"), "  kaam   ho gaya  "))
    assert payload["route"] == "sapi"
    assert payload["text"] == "kaam ho gaya"
    assert payload["audio_b64"] == ""
    payload = run(speech_payload(Config(tts="sapi:Microsoft Zira", tts_voice="ignored"), "hi"))
    assert payload["voice"] == "Microsoft Zira"


def test_tts_edge_with_fake_communicate():
    class FakeCommunicate:
        def __init__(self, text, voice):
            self.text, self.voice = text, voice

        async def stream(self):
            yield {"type": "audio", "data": b"MP3-"}
            yield {"type": "WordBoundary", "offset": 0}
            yield {"type": "audio", "data": b"DATA"}

    tts = EdgeTTS("ur-PK-UzmaNeural", communicate_cls=FakeCommunicate)
    result = run(tts.synthesize("salam"))
    assert result.route == "audio" and result.mime == "audio/mpeg"
    assert result.audio == b"MP3-DATA"
    assert result.voice == "ur-PK-UzmaNeural"


def test_tts_edge_without_package_names_the_alternative(monkeypatch):
    import sys

    monkeypatch.setitem(sys.modules, "edge_tts", None)  # import raises ImportError
    with pytest.raises(RuntimeError, match="sapi"):
        run(make_tts("edge:en-US-AriaNeural", Config()).synthesize("hi"))


def test_tts_openai_speech_route(monkeypatch):
    monkeypatch.setenv("OPENAI_API_KEY", "fake-openai-key")
    fake = FakeHTTPClient(FakeResponse({}, content=b"MP3BYTES"))
    monkeypatch.setattr(tts_mod, "client", lambda base_url="": fake)
    payload = run(speech_payload(Config(tts="openai:gpt-4o-mini-tts", tts_voice="nova"), "done"))
    assert payload["route"] == "audio"
    assert base64.b64decode(payload["audio_b64"]) == b"MP3BYTES"
    url, kwargs = fake.calls[0]
    assert url == "https://api.openai.com/v1/audio/speech"
    assert kwargs["headers"] == {"authorization": "Bearer fake-openai-key"}
    assert kwargs["json"] == {
        "model": "gpt-4o-mini-tts",
        "input": "done",
        "voice": "nova",
        "response_format": "mp3",
    }


def test_tts_text_is_capped():
    payload = run(speech_payload(Config(tts="fake"), "x" * 900))
    assert payload["truncated"] is True
    assert len(payload["text"]) == tts_mod.MAX_TTS_CHARS


def test_unnamed_hosted_tts_turned_off_by_egress():
    from freefall.safety.egress import keep_unnamed_local

    cfg = Config(tts="edge:en-US-AriaNeural")
    notes = keep_unnamed_local(cfg, "test")
    assert cfg.tts == "off" and any("spoken replies" in n for n in notes)
    cfg = Config(tts="sapi")
    keep_unnamed_local(cfg, "test")
    assert cfg.tts == "sapi"  # offline Windows voice stays


def test_egress_configured_includes_only_consented_fallbacks():
    from freefall.safety import egress

    cfg = Config(provider_fallback_consent={"groq": True})
    allowed = egress.configured("provider", cfg)
    assert "groq:qwen/qwen3.8-27b" in allowed
    assert "sambanova:gemma-4-31B-it" not in allowed
    assert egress.check("provider", "groq:qwen/qwen3.8-27b", cfg)
    with pytest.raises(ValueError):
        egress.check("provider", "sambanova:gemma-4-31B-it", cfg)
