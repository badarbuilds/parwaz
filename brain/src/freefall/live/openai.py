"""OpenAI Realtime backend for the always-on session (gpt-realtime-2.1).

One persistent WebSocket with server VAD (barge-in cancels the reply), audio
in at 24 kHz, screen frames as still `input_image` conversation items, and
function calling. Realtime has no video input, so every frame is a separate
image item that stays in the context: we send changed regions when they are
small and delete old image items so the 128K context does not fill up.
"""

from __future__ import annotations

import asyncio
import base64
import json
import ssl
from typing import Any, AsyncIterator, Sequence
from urllib.parse import urlencode

import certifi
from websockets.asyncio.client import connect
from websockets.exceptions import ConnectionClosed

from ..config import ws_proxy
from ..providers.base import ProviderError
from ..types import Frame, ToolSpec
from .base import LiveEvent, Usage


def usage_from(u: dict[str, Any]) -> Usage:
    i = u.get("input_token_details") or {}
    o = u.get("output_token_details") or {}
    out = Usage(
        in_text=int(i.get("text_tokens") or 0),
        in_audio=int(i.get("audio_tokens") or 0),
        in_image=int(i.get("image_tokens") or 0),
        out_text=int(o.get("text_tokens") or 0),
        out_audio=int(o.get("audio_tokens") or 0),
    )
    if not i and u.get("input_tokens"):
        out.in_text = int(u["input_tokens"])
    if not o and u.get("output_tokens"):
        out.out_text = int(u["output_tokens"])
    return out


class OpenAIRealtimeBackend:
    max_fps = 0.5  # every image is a separate item billed on each reply
    # For about 2 s after an act, changed frames (mostly small crops) go out
    # faster so the model sees the result; keep_images bounds what stays billed.
    burst_fps = 2.5
    audio_rate = 24_000
    prefers_crops = True
    keep_images = 2
    vendor = "openai"
    key_env = "OPENAI_API_KEY"  # named in the missing-key error (Parwaz)
    function_call_event = "response.output_item.done"
    # Parwaz: how long connect() waits for session.created/updated (or an
    # error) before reporting Live on. A server that never sends either
    # still connects after this; an error inside the window fails startup
    # with the provider's reason instead of a live.state on=True first.
    handshake_timeout_s = 5.0

    def __init__(
        self,
        model: str = "gpt-realtime-2.1",
        *,
        api_key: str | None,
        base_url: str = "https://api.openai.com/v1",
        silence_ms: int = 300,
        speak: bool = False,
        transcribe: str | None = "gpt-4o-mini-transcribe",
    ):
        if not api_key:
            raise ProviderError(f"no {self.vendor} API key (set {self.key_env})")
        self.model = model
        self.name = f"{self.vendor}-realtime:{model}"
        self._key = api_key
        self.base_url = base_url.rstrip("/")
        self.silence_ms = silence_ms
        self.speak = speak
        self.transcribe = transcribe
        self._ws = None
        self._cm = None
        self._lock = asyncio.Lock()
        self._images: list[str] = []
        self._crops_since_full = 0
        self._seq = 0
        self.frames_sent = 0
        self.reconnects = 0
        self._last_audio = 0
        self._pending: list[dict] = []  # events read during the connect handshake
        self._call_item: dict = {}  # last function_call item seen (name/call_id for arguments.done)

    def url(self) -> str:
        return self.base_url.replace("https://", "wss://", 1) + "/realtime?" + urlencode({"model": self.model})

    def session_update(self, system: str, tools: Sequence[ToolSpec]) -> dict:
        audio_in: dict[str, Any] = {
            "format": {"type": "audio/pcm", "rate": 24000},
            "turn_detection": {
                "type": "server_vad",
                "silence_duration_ms": self.silence_ms,
                "create_response": True,
                "interrupt_response": True,
            },
        }
        if self.transcribe:
            audio_in["transcription"] = {"model": self.transcribe}
        session: dict[str, Any] = {
            "type": "realtime",
            "instructions": system,
            "output_modalities": ["audio"] if self.speak else ["text"],
            "audio": {"input": audio_in},
            "tools": [
                {"type": "function", "name": t.name, "description": t.description, "parameters": t.parameters}
                for t in tools
            ],
            "tool_choice": "auto",
        }
        return {"type": "session.update", "session": session}

    async def connect(self, system: str, tools: Sequence[ToolSpec]) -> None:
        url = self.url()
        self._cm = connect(
            url,
            ssl=ssl.create_default_context(cafile=certifi.where()),
            additional_headers={"Authorization": f"Bearer {self._key}"},
            max_size=16 << 20,
            proxy=ws_proxy(url),
        )
        self._ws = await self._cm.__aenter__()
        try:
            await self._send(self.session_update(system, tools))
            await self._await_session()
        except BaseException:
            await self.close()
            raise
        self._images.clear()
        self._crops_since_full = 0
        self.prefers_crops = False  # no full screen in the new conversation yet

    async def _await_session(self) -> None:
        """Parwaz: read until session.created/session.updated so a bad
        model/key/session shape fails live.start with the provider's
        error, instead of live.state on=True followed by silence. Other
        events are kept for events(). A server that sends neither within
        the window is given the benefit of the doubt (Qwen is untested)."""
        try:
            async with asyncio.timeout(self.handshake_timeout_s):
                while True:
                    ev = json.loads(await self._ws.recv())
                    kind = ev.get("type", "") if isinstance(ev, dict) else ""
                    if kind in ("session.created", "session.updated"):
                        return
                    if kind == "error":
                        err = ev.get("error") or {}
                        detail = err.get("message") or err.get("code") or "error"
                        raise ProviderError(f"{self.vendor} realtime session refused: {detail}")
                    if isinstance(ev, dict):
                        self._pending.append(ev)
        except TimeoutError:
            return
        except ConnectionClosed as exc:
            raise ProviderError(f"{self.vendor} realtime closed during connect (code {exc.code})") from None
        except ValueError:
            raise ProviderError(f"{self.vendor} realtime sent a non-JSON message during connect") from None

    async def _send(self, payload: dict) -> None:
        if self._ws is None:
            raise ProviderError("Realtime WebSocket is not connected")
        async with self._lock:
            await self._ws.send(json.dumps(payload))

    async def send_audio(self, pcm: bytes, rate: int) -> None:
        from .base import resample_pcm16

        await self._send(
            {"type": "input_audio_buffer.append", "audio": base64.b64encode(resample_pcm16(pcm, rate, 24000)).decode()}
        )

    def image_content(self, frame: Frame) -> dict:
        return {"type": "input_image", "image_url": f"data:{frame.mime};base64,{frame.b64()}"}

    async def send_frame(self, frame: Frame, note: str = "") -> bool:
        crop = "crop" in frame.meta
        if crop and (not self._images or not self.prefers_crops):
            return False
        self._seq += 1
        item_id = f"img_{self._seq:06d}"
        content = [self.image_content(frame)]
        if note:
            content.insert(0, {"type": "input_text", "text": note})
        await self._send(
            {
                "type": "conversation.item.create",
                "item": {"id": item_id, "type": "message", "role": "user", "content": content},
            }
        )
        # Crops are relative to the previous update. Keep the whole chain
        # from its full screen, then replace it with a fresh full screen.
        rebase = self._crops_since_full > 0 and not crop
        while self._images and (rebase or len(self._images) >= self.keep_images):
            index = -1 if rebase else 0  # retire dependent crops before their base
            await self._send({"type": "conversation.item.delete", "item_id": self._images[index]})
            self._images.pop(index)
        self._images.append(item_id)
        self._crops_since_full = self._crops_since_full + 1 if crop else 0
        self.prefers_crops = self._crops_since_full + 1 < self.keep_images
        self.frames_sent += 1
        return True

    async def send_text(self, text: str) -> None:
        await self._send(
            {
                "type": "conversation.item.create",
                "item": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": text}]},
            }
        )
        await self._send({"type": "response.create"})

    async def send_tool_result(self, call_id: str, name: str, result: dict) -> None:
        await self._send(
            {
                "type": "conversation.item.create",
                "item": {"type": "function_call_output", "call_id": call_id, "output": json.dumps(result)},
            }
        )
        await self._send({"type": "response.create"})

    async def events(self) -> AsyncIterator[LiveEvent]:
        while True:
            if self._pending:
                ev = self._pending.pop(0)
            else:
                try:
                    ev = json.loads(await self._ws.recv())
                except ConnectionClosed as exc:
                    yield LiveEvent("error", text=f"closed ({exc.code})")
                    yield LiveEvent("closed")
                    return
                except (ValueError, TypeError, AttributeError):
                    # Parwaz: a malformed frame ends Live loudly (error +
                    # closed -> live.state off + Logs), never a silent
                    # zombie session the client thinks is still listening.
                    yield LiveEvent("error", text="provider sent a malformed message")
                    yield LiveEvent("closed")
                    return
            if not isinstance(ev, dict):
                continue
            kind = ev.get("type", "")
            # Parwaz: remember the function_call item; the
            # arguments.done event (Qwen's function-call signal) carries
            # neither name nor call_id in the OpenAI event shape.
            if kind in ("response.output_item.added", "response.output_item.done"):
                item = ev.get("item") or {}
                if item.get("type") == "function_call":
                    self._call_item = item
            if kind in ("response.output_text.delta", "response.output_audio_transcript.delta"):
                yield LiveEvent("transcript_out", text=ev.get("delta", ""))
            elif kind == "response.output_audio.delta":
                yield LiveEvent("audio_out", audio=base64.b64decode(ev.get("delta", "")))
            elif kind == "conversation.item.input_audio_transcription.delta":
                yield LiveEvent("transcript_in", text=ev.get("delta", ""))
            elif kind == "conversation.item.input_audio_transcription.completed":
                yield LiveEvent("transcript_in", text=ev.get("transcript", ""), final=True)
            elif kind == "input_audio_buffer.speech_started":
                yield LiveEvent("activity", active=True)
            elif kind == "input_audio_buffer.speech_stopped":
                yield LiveEvent("activity", active=False)
            elif kind == self.function_call_event:
                if kind == "response.output_item.done":
                    # The argument stream can end even when the call is interrupted.
                    ev = ev.get("item") or {}
                    if ev.get("type") != "function_call" or ev.get("status") != "completed":
                        continue
                try:
                    args = json.loads(ev.get("arguments") or "{}")
                except ValueError:
                    args = {"_raw": ev.get("arguments")}
                if not isinstance(args, dict):
                    args = {"_raw": ev.get("arguments")}
                yield LiveEvent(
                    "tool_call",
                    call_id=ev.get("call_id") or self._call_item.get("call_id", ""),
                    name=ev.get("name") or self._call_item.get("name", ""),
                    args=args,
                )
            elif kind == "response.cancelled":
                yield LiveEvent("interrupted")
            elif kind == "response.done":
                resp = ev.get("response") or {}
                if resp.get("status") == "cancelled":
                    yield LiveEvent("interrupted")
                if resp.get("usage"):
                    yield LiveEvent("usage", usage=usage_from(resp["usage"]))
                yield LiveEvent("turn_complete")
            elif kind == "error":
                err = ev.get("error") or {}
                yield LiveEvent("error", text=str(err.get("message") or err.get("code") or "error")[:300])

    async def close(self) -> None:
        cm, self._cm, self._ws = self._cm, None, None
        if cm is not None:
            try:
                await cm.__aexit__(None, None, None)
            except Exception:
                pass


def create(model: str, config, **kw) -> OpenAIRealtimeBackend:
    return OpenAIRealtimeBackend(
        model or "gpt-realtime-2.1",
        api_key=config.api_key("openai"),
        base_url=config.base_url("openai") or "https://api.openai.com/v1",
        **kw,
    )
