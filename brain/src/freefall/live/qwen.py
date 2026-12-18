"""Qwen Omni realtime backend (Alibaba Model Studio, qwen3.8-omni-flash-realtime).

EXPERIMENTAL and UNTESTED against the live API: no DashScope key was
available when this was written. The app never offers or starts it; only the
CLI can select it with `live_provider = "qwen:..."`.

The DashScope realtime endpoint follows the OpenAI Realtime event shape
(session.update, input_audio_buffer.append, response.*), with two documented
differences handled here:

- images go in with `input_image_buffer.append` (raw base64 JPEG, at most
  2 per second, only after some audio has been appended), not as
  conversation items;
- auth is `Authorization: Bearer $DASHSCOPE_API_KEY` against
  wss://dashscope-intl.aliyuncs.com/api-ws/v1/realtime (Singapore; use
  dashscope.aliyuncs.com for mainland China via `base_urls.dashscope`).

Function calling on the realtime Omni models was not confirmed in the docs we
read. If the model never calls tools, use Gemini Live or OpenAI Realtime.
See the Live mode section of the README.
"""

from __future__ import annotations

import base64
from urllib.parse import urlsplit

from ..types import Frame
from .openai import OpenAIRealtimeBackend

DEFAULT_BASE_URL = "https://dashscope-intl.aliyuncs.com/api-ws/v1"


def realtime_base_url(configured: str) -> str:
    """The DashScope realtime base for a configured DashScope URL.

    Parwaz: `base_urls.dashscope` is the planner's OpenAI-compatible
    endpoint (`.../compatible-mode/v1` by default). Feeding that to the
    realtime backend produced `wss://.../compatible-mode/v1/realtime`,
    which is not a realtime endpoint. Keep the configured host (region
    choice: intl vs mainland) and use the realtime path; an explicitly
    configured `/api-ws/v1` base is kept as written.
    """
    url = (configured or "").rstrip("/")
    if not url:
        return DEFAULT_BASE_URL
    parts = urlsplit(url)
    if not parts.netloc:
        return DEFAULT_BASE_URL
    if parts.path.rstrip("/").endswith("/api-ws/v1"):
        return url
    scheme = parts.scheme if parts.scheme in ("http", "https") else "https"
    return f"{scheme}://{parts.netloc}/api-ws/v1"


class QwenOmniBackend(OpenAIRealtimeBackend):
    max_fps = 1.0
    audio_rate = 16_000
    prefers_crops = False
    vendor = "qwen"
    key_env = "DASHSCOPE_API_KEY"
    function_call_event = "response.function_call_arguments.done"
    _audio_sent = False

    def url(self) -> str:
        return self.base_url.replace("https://", "wss://", 1) + f"/realtime?model={self.model}"

    def session_update(self, system: str, tools) -> dict:
        session = {
            "modalities": ["text", "audio"] if self.speak else ["text"],
            "instructions": system,
            "input_audio_format": "pcm16",
            "turn_detection": {"type": "server_vad", "silence_duration_ms": self.silence_ms},
            "input_audio_transcription": {"model": "gummy-realtime-v1"},
        }
        if tools:
            session["tools"] = [
                {"type": "function", "name": t.name, "description": t.description, "parameters": t.parameters}
                for t in tools
            ]
        return {"type": "session.update", "session": session}

    async def send_audio(self, pcm: bytes, rate: int) -> None:
        from .base import resample_pcm16

        await self._send(
            {"type": "input_audio_buffer.append", "audio": base64.b64encode(resample_pcm16(pcm, rate, 16000)).decode()}
        )
        self._audio_sent = True

    async def send_frame(self, frame: Frame, note: str = "") -> bool:
        if not self._audio_sent:
            # Parwaz: DashScope accepts images only after some audio has
            # been appended (module docstring). The frame pump starts
            # before the mic does, so prime with 100 ms of silence —
            # same company, same consent as the mic stream — instead of
            # having every early frame refused. Screen-only Live (no mic)
            # then still gets frames.
            await self.send_audio(bytes(1600 * 2), 16000)
        await self._send({"type": "input_image_buffer.append", "image": frame.b64()})
        self.frames_sent += 1
        return True


def create(model: str, config, **kw) -> QwenOmniBackend:
    return QwenOmniBackend(
        model or "qwen3.8-omni-flash-realtime",
        api_key=config.api_key("dashscope"),
        base_url=realtime_base_url(config.base_url("dashscope")),
        **kw,
    )
