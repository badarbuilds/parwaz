"""Parwaz Live mode wiring (0.1.3 Lane A): vendored live providers driven
with fakes only — no network, no real keys.

Covers: live_provider specs + key env vars, speak reaching the backend,
Qwen's realtime URL (the planner's compatible-mode base must not leak
into it) and audio primer, OpenAI/Qwen event translation (tool calls,
interrupt, errors), session live.start/stop protocol answers, the safety
gate on Live act lines, and structured stderr (Logs) error surfacing.
"""

from __future__ import annotations

import asyncio
import json
import struct
from io import BytesIO
from pathlib import Path

import pytest
from PIL import Image

from freefall.cli import build_parser
from freefall.config import Config
from freefall.live import LIVE_VENDORS, make_backend
from freefall.live.agent import LiveAgent
from freefall.live.base import LiveEvent
from freefall.live.qwen import realtime_base_url
from freefall.providers.base import ProviderError
from freefall.server.session import HEADER, LiveStartError, Session
from freefall.types import Frame

KEY_ENVS = ("GEMINI_API_KEY", "GOOGLE_API_KEY", "OPENAI_API_KEY", "DASHSCOPE_API_KEY")


def _cfg(tmp_path, **kw):
    base = dict(
        provider="fake:demo",
        decider="local",
        grounder="",
        stt="groq:whisper-large-v3-turbo",
        live_provider="fake:fixture",
        data_dir=str(tmp_path),
    )
    base.update(kw)
    return Config(**base)


@pytest.fixture(autouse=True)
def _no_keys(monkeypatch):
    for name in KEY_ENVS:
        monkeypatch.delenv(name, raising=False)


class FakeWS:
    def __init__(self):
        self.sent = []

    async def send(self, msg):
        self.sent.append(msg)

    def events(self, kind=None):
        out = []
        for msg in self.sent:
            if isinstance(msg, str):
                ev = json.loads(msg)
                if kind is None or ev["type"] == kind:
                    out.append(ev)
        return out


def _jpeg(w=320, h=200, color=(30, 30, 30)):
    buf = BytesIO()
    Image.new("RGB", (w, h), color).save(buf, "JPEG")
    return buf.getvalue()


async def _session(tmp_path, **cfg_kw):
    ws = FakeWS()
    s = Session(_cfg(tmp_path, **cfg_kw), ws)
    s.owner = True  # the app that started the brain
    await s.create(
        {
            "mode": "dry-run",
            "modes": ["dry-run", "background", "drive"],
            "platform": "windows",
            "capabilities": ["live", "voice.out", "draw"],
            "displays": [{"id": 1, "width_pt": 320, "height_pt": 200, "scale": 1, "origin": [0, 0]}],
        }
    )
    return s, ws


def _media(kind, payload, seq=1, ts=1.0):
    return HEADER.pack(kind, ts, seq) + payload


# ------------------------------------------------------------------ providers


@pytest.mark.parametrize(
    "spec,env",
    [
        ("gemini-live:gemini-live-1", "GEMINI_API_KEY"),
        ("openai-realtime:gpt-realtime-2.1", "OPENAI_API_KEY"),
        ("qwen:qwen3.8-omni-flash-realtime", "DASHSCOPE_API_KEY"),
    ],
)
def test_missing_key_names_the_env_var(tmp_path, spec, env):
    with pytest.raises(ProviderError, match=env):
        make_backend(spec, _cfg(tmp_path), silence_ms=300, speak=True)


def test_live_backends_resolve_with_fake_keys(tmp_path, monkeypatch):
    monkeypatch.setenv("GEMINI_API_KEY", "fake")
    monkeypatch.setenv("OPENAI_API_KEY", "fake")
    monkeypatch.setenv("DASHSCOPE_API_KEY", "fake")
    cfg = _cfg(tmp_path)
    gemini = make_backend("gemini-live:gemini-live-1", cfg, silence_ms=300, speak=True)
    assert gemini.name == "gemini-live:gemini-live-1" and gemini.max_fps == 1.0 and gemini.audio_rate == 16000
    openai = make_backend("openai-realtime:gpt-realtime-2.1", cfg, silence_ms=300, speak=True)
    assert openai.name == "openai-realtime:gpt-realtime-2.1" and openai.audio_rate == 24000
    # speak reaches the backend session shape (voice out), and off means text.
    assert openai.session_update("sys", [])["session"]["output_modalities"] == ["audio"]
    quiet = make_backend("openai-realtime:gpt-realtime-2.1", cfg, silence_ms=300, speak=False)
    assert quiet.session_update("sys", [])["session"]["output_modalities"] == ["text"]
    qwen = make_backend("qwen:qwen3.8-omni-flash-realtime", cfg, silence_ms=300, speak=True)
    assert qwen.name == "qwen-realtime:qwen3.8-omni-flash-realtime" and qwen.audio_rate == 16000
    assert qwen.session_update("sys", [])["session"]["modalities"] == ["text", "audio"]
    # The planner's compatible-mode base must not become the realtime URL.
    assert qwen.url() == ("wss://dashscope-intl.aliyuncs.com/api-ws/v1/realtime?model=qwen3.8-omni-flash-realtime")
    fake = make_backend("fake:fixture", cfg, silence_ms=300, speak=True)
    assert fake.name == "fake:fixture"
    with pytest.raises(ValueError, match="unknown live provider"):
        make_backend("nope:model", cfg, silence_ms=300, speak=True)


def test_qwen_realtime_base_url_keeps_region_host():
    assert realtime_base_url("") == "https://dashscope-intl.aliyuncs.com/api-ws/v1"
    assert (
        realtime_base_url("https://dashscope.aliyuncs.com/compatible-mode/v1")
        == "https://dashscope.aliyuncs.com/api-ws/v1"
    )
    assert (
        realtime_base_url("https://dashscope-intl.aliyuncs.com/api-ws/v1")
        == "https://dashscope-intl.aliyuncs.com/api-ws/v1"
    )


def test_qwen_primes_audio_before_first_frame(tmp_path, monkeypatch):
    monkeypatch.setenv("DASHSCOPE_API_KEY", "fake")
    qwen = make_backend("qwen:qwen3.8-omni-flash-realtime", _cfg(tmp_path), silence_ms=300, speak=False)
    sent = []

    async def record(payload):
        sent.append(payload)

    qwen._send = record
    frame = Frame(_jpeg(), 320, 200, 0.0)
    asyncio.run(qwen.send_frame(frame))
    assert [p["type"] for p in sent] == ["input_audio_buffer.append", "input_image_buffer.append"]
    asyncio.run(qwen.send_frame(frame))
    assert [p["type"] for p in sent].count("input_audio_buffer.append") == 1  # primer only once


class _QueueWS:
    def __init__(self, messages):
        self.messages = list(messages)
        self.sent = []

    async def send(self, msg):
        self.sent.append(json.loads(msg))

    async def recv(self):
        return self.messages.pop(0)


def test_openai_qwen_event_translation(tmp_path, monkeypatch):
    monkeypatch.setenv("DASHSCOPE_API_KEY", "fake")
    qwen = make_backend("qwen:qwen3.8-omni-flash-realtime", _cfg(tmp_path), silence_ms=300, speak=True)
    qwen._ws = _QueueWS(
        [
            json.dumps({"type": "input_audio_buffer.speech_started"}),
            json.dumps(
                {
                    "type": "conversation.item.input_audio_transcription.completed",
                    "transcript": "open notes",
                }
            ),
            json.dumps(
                {
                    "type": "response.output_item.added",
                    "item": {"type": "function_call", "name": "act", "call_id": "call_1"},
                }
            ),
            # arguments.done carries neither name nor call_id in this shape.
            json.dumps({"type": "response.function_call_arguments.done", "arguments": '{"lines": ["press enter"]}'}),
            json.dumps({"type": "response.done", "response": {"status": "cancelled", "usage": {}}}),
            json.dumps({"type": "error", "error": {"code": "x", "message": "boom"}}),
            "not json",
        ]
    )

    async def collect():
        return [ev async for ev in qwen.events()]

    events = asyncio.run(collect())
    kinds = [ev.kind for ev in events]
    assert kinds == [
        "activity",
        "transcript_in",
        "tool_call",
        "interrupted",
        "turn_complete",
        "error",
        "error",
        "closed",
    ]
    tool = events[2]
    assert tool.name == "act" and tool.call_id == "call_1" and tool.args == {"lines": ["press enter"]}
    assert events[1].final and events[1].text == "open notes"
    assert "boom" in events[5].text


def test_openai_connect_handshake(tmp_path, monkeypatch):
    monkeypatch.setenv("OPENAI_API_KEY", "fake")
    from freefall.live import openai as openai_mod

    for messages, ok in (
        ([json.dumps({"type": "session.created"})], True),
        ([json.dumps({"type": "error", "error": {"message": "model not found"}})], False),
    ):
        backend = make_backend("openai-realtime:gpt-realtime-2.1", _cfg(tmp_path), silence_ms=300, speak=True)
        ws = _QueueWS(messages)

        class CM:
            def __init__(self, ws=ws):
                self.ws = ws

            async def __aenter__(self):
                return self.ws

            async def __aexit__(self, *exc):
                return False

        monkeypatch.setattr(openai_mod, "connect", lambda *a, **kw: CM())
        if ok:
            asyncio.run(backend.connect("sys", []))
            assert ws.sent[0]["type"] == "session.update"
            assert ws.sent[0]["session"]["output_modalities"] == ["audio"]
        else:
            with pytest.raises(ProviderError, match="model not found"):
                asyncio.run(backend.connect("sys", []))


# ------------------------------------------------------------------ session


def test_fake_live_session_end_to_end(tmp_path, capsys):
    async def run():
        s, ws = await _session(tmp_path)
        await s.receive(json.dumps({"type": "live.start", "data": {"provider": "fake:fixture", "speak": True}}))
        states = [ev["data"] for ev in ws.events("live.state")]
        assert states[-1]["on"] is True and states[-1]["provider"] == "fake:fixture"
        assert states[-1]["audio_rate"] == 24000 and states[-1]["fps"] == 1.0
        # Repeated start is answered, not silent.
        await s.receive(json.dumps({"type": "live.start", "data": {}}))
        states = [ev["data"] for ev in ws.events("live.state")]
        assert states[-1]["on"] is True
        # Screen frame (kind 1) then mic audio (kind 2): loud, then silence.
        await s.receive(_media(1, _jpeg(), seq=1))
        loud = struct.pack("<h", 20000) * 4800
        silence = bytes(24000 * 2 * 2 // 5)  # 0.4 s of quiet ends the utterance
        await s.receive(_media(2, loud, seq=2))
        await s.receive(_media(2, silence, seq=3))
        async with asyncio.timeout(5):
            while not s.live.backend.results:
                await asyncio.sleep(0.01)
        # The scripted act ran through the tool path and answered the model.
        name, result = s.live.backend.results[0]
        assert name == "act" and result["ok"] is False  # no search field on a blank frame
        assert s.live.backend.frames_sent >= 1
        transcripts = [ev["data"] for ev in ws.events("live.transcript")]
        assert any(t["role"] == "user" and t["final"] for t in transcripts)
        await s.receive(json.dumps({"type": "live.stop", "data": {}}))
        states = [ev["data"] for ev in ws.events("live.state")]
        assert states[-1]["on"] is False and s.live is None
        await s.close()

    asyncio.run(run())
    err = capsys.readouterr().err
    assert "INFO consent live started provider=fake" in err
    assert "INFO voice live stopped provider=fake" in err


def test_live_start_failures_always_answer_live_state(tmp_path, capsys):
    async def run():
        s, ws = await _session(tmp_path, live_provider="gemini-live:gemini-live-1")
        with pytest.raises(LiveStartError, match="GEMINI_API_KEY"):
            await s.live_start()
        states = [ev["data"] for ev in ws.events("live.state")]
        assert states[-1]["on"] is False and "GEMINI_API_KEY" in states[-1]["error"]
        with pytest.raises(LiveStartError, match="invalid live provider"):
            await s.live_start(123)
        with pytest.raises(LiveStartError, match="unknown live provider"):
            await s.live_start("nope:model")
        assert s.live is None
        await s.close()

        s2, ws2 = await _session(tmp_path, stt="whisper-local", live_provider="gemini-live:gemini-live-1")
        with pytest.raises(LiveStartError, match="voice stays on this computer"):
            await s2.live_start()
        states = [ev["data"] for ev in ws2.events("live.state")]
        assert states[-1]["on"] is False and "stream your voice" in states[-1]["error"]
        await s2.close()

    asyncio.run(run())
    assert "ERROR voice live startup failed provider=gemini-live" in capsys.readouterr().err


def test_live_act_goes_through_safety_gate_and_wire(tmp_path, monkeypatch):
    import brain_host

    brain_host.as_brain_host(monkeypatch, "windows")

    async def run():
        s, ws = await _session(tmp_path)
        await s.receive(_media(1, _jpeg(), seq=1))
        task = asyncio.create_task(s.live_act(['type "hello"']))
        async with asyncio.timeout(5):
            while not ws.events("computer.commands"):
                await asyncio.sleep(0.01)
        cmd = ws.events("computer.commands")[-1]["data"]["cmds"][0]
        assert cmd["line"] == 'type "hello"' and cmd["mode"] == "dry-run"
        await s.receive(
            json.dumps(
                {
                    "type": "computer.command.results",
                    "data": {"results": [{"cmd_id": cmd["cmd_id"], "ok": True}]},
                }
            )
        )
        out = await task
        assert out and out[-1].endswith("(ok)")
        await s.close()

    asyncio.run(run())


# ------------------------------------------------------------------ agent


class _StubSession:
    def __init__(self):
        self.emitted = []
        self.media = []
        self.live = None
        self.stopped = False
        from freefall.clock import SessionClock

        self.clock = SessionClock()
        from freefall.capture.ring import FrameRing

        self.ring = FrameRing(8)

    async def emit(self, kind, **data):
        self.emitted.append((kind, data))

    async def emit_media(self, kind, payload):
        self.media.append((kind, payload))

    async def live_stop(self, notify=True, *, disconnected=False):
        self.stopped = disconnected
        self.live = None


class _StubBackend:
    name = "fake:stub"
    model = "stub"
    max_fps = 1.0
    audio_rate = 24000
    prefers_crops = False

    def __init__(self, events=(), fail_audio=False):
        self._events = list(events)
        self.fail_audio = fail_audio

    async def connect(self, system, tools):
        pass

    async def send_audio(self, pcm, rate):
        if self.fail_audio:
            raise RuntimeError("socket gone")

    async def send_frame(self, frame, note=""):
        return True

    async def send_text(self, text):
        pass

    async def send_tool_result(self, call_id, name, result):
        pass

    async def events(self):
        for ev in self._events:
            yield ev

    async def close(self):
        pass


def test_provider_error_reaches_client_and_logs(capsys):
    async def run():
        s = _StubSession()
        agent = LiveAgent(s, _StubBackend([LiveEvent("error", text="quota exceeded"), LiveEvent("closed")]), None, None)
        s.live = agent
        await agent._events()
        assert ("error", {"code": "live", "message": "Live provider error: quota exceeded"}) in s.emitted
        assert s.stopped is True  # closed -> live_stop(disconnected=True)

    asyncio.run(run())
    assert "ERROR voice live provider failed provider=fake model=stub: quota exceeded" in capsys.readouterr().err


def test_audio_pump_failure_ends_live_loudly(capsys):
    async def run():
        s = _StubSession()
        agent = LiveAgent(s, _StubBackend(fail_audio=True), None, None)
        s.live = agent
        agent.feed_audio(b"\x00\x00" * 100)
        await agent._audio()
        await asyncio.sleep(0.05)  # scheduled live_stop
        assert any(kind == "error" and data["code"] == "live" for kind, data in s.emitted)
        assert s.stopped is True

    asyncio.run(run())
    assert "ERROR voice live audio failed" in capsys.readouterr().err


def test_barge_in_drops_queued_agent_voice():
    async def run():
        s = _StubSession()
        agent = LiveAgent(s, _StubBackend(), None, None, speak=True)
        s.live = agent
        agent.playing_until = s.clock.now() + 5
        await agent._on_event(LiveEvent("activity", active=True))
        assert ("live.activity", {"who": "agent", "active": False, "interrupted": True}) in s.emitted
        assert ("live.activity", {"who": "user", "active": True}) in s.emitted

    asyncio.run(run())


# ------------------------------------------------------------------ catalog / cli


def test_catalog_live_entries_have_real_specs():
    catalog = Path(__file__).resolve().parents[2] / "catalog" / "providers.json"
    data = json.loads(catalog.read_text())
    live = [
        (p["id"], p["company"], m)
        for p in data["providers"]
        if "live" in p.get("roles", [])
        for m in p["models"]
        if m.get("liveSpec")
    ]
    assert {pid for pid, _, _ in live} == {"gemini", "openai", "dashscope"}
    for _, company, model in live:
        vendor = model["liveSpec"].partition(":")[0]
        assert vendor in LIVE_VENDORS, model
        assert company in model["note"] or "Google" in model["note"] or "Alibaba" in model["note"]


def test_serve_accepts_live_provider_flag():
    args = build_parser().parse_args(["serve", "--live-provider", "openai-realtime:gpt-realtime-2.1"])
    assert args.live_provider == "openai-realtime:gpt-realtime-2.1"
