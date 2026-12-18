"""Consented provider fallback chain (Parwaz, research/02-providers.md §7).

Order (config.DEFAULT_PROVIDER_FALLBACKS): Gemini -> Groq -> OpenRouter ->
Cloudflare -> SambaNova -> OVH. A fallback is used ONLY when
`provider_fallback_consent` grants its company (config.fallback_consented);
the default consent is empty, so only the primary provider ever receives
screenshots. A key in the environment never enables a fallback by itself,
and a fallback whose key is missing is skipped (OVH's anonymous tier and
local servers need none).

Two consumers:

- The planner loop (brain/loop.py) takes `fallback_factories(cfg)` and
  switches provider between turns, replanning the failed turn on the new
  provider so its prompt and coordinate space are rebuilt for that model.
  It falls over only before any command of the turn ran.
- Simple stream consumers (a test-connection ping, a one-shot reply) can
  use `get_provider_with_fallbacks(cfg)`, a FallbackProvider that falls
  over only before the first text delta of a stream.

Fall-over triggers (providers/base.fallover_reason): 429, 401/402/403
(auth/credits), 404 (model gone), missing key/base URL — immediately,
retrying the same provider cannot heal them; 408/5xx/network — after the
loop's one same-provider blip retry. Never on 400/413/422 (our request is
wrong and would fail everywhere) and never after reply text has streamed
(lines may already have executed).

Latency honesty: a fall-over costs one failed request (a 429/auth refusal
is usually fast; a network timeout can take the full connect/read timeout)
plus a fresh planner turn on the fallback. Free quotas are small
(research §2): Groq's token caps, OpenRouter 50/day, SambaNova 20/day and
OVH 2 req/min bind long before a task feels "unlimited".
"""

from __future__ import annotations

from typing import AsyncIterator, Callable, Sequence

from .. import hostlog
from ..config import Config, consented_fallbacks, split_spec
from .base import Frame, Message, Provider, StreamTiming, ToolSpec, fallover_reason

# Vendors that need no key: OVH anonymous tier, local/self-hosted servers,
# the scripted fake, and the ChatGPT-plan CLI.
KEYLESS_VENDORS = frozenset({"ovh", "ollama", "lmstudio", "vllm", "openai-compatible", "fake", "chatgpt", "codex"})
# Spec vendor -> vendor whose key env vars apply (aliases sharing a key).
_KEY_VENDOR = {"google": "gemini", "claude": "anthropic", "qwen": "dashscope", "gemini-live": "gemini"}


def _has_key(cfg: Config, spec: str) -> bool:
    vendor, _ = split_spec(spec)
    if vendor in KEYLESS_VENDORS:
        return True
    return cfg.api_key(_KEY_VENDOR.get(vendor, vendor)) is not None


def fallback_specs(cfg: Config, primary: str | None = None) -> list[str]:
    """Consented fallback specs that are actually usable, in chain order:
    consent granted (config.consented_fallbacks) and a key present where
    the vendor needs one. Skipping a keyless fallback here keeps a missing
    key from costing a failed turn mid-task."""
    return [spec for spec in consented_fallbacks(cfg, primary) if _has_key(cfg, spec)]


def fallback_factories(cfg: Config, primary: str | None = None) -> list[tuple[str, Callable[[], Provider]]]:
    """(spec, factory) pairs for the planner loop. Providers are built
    lazily, only if a fall-over actually reaches them, so an unused
    fallback costs nothing and a broken one (e.g. Cloudflare without
    CLOUDFLARE_ACCOUNT_ID) is skipped at switch time, not at startup."""
    from . import get_provider

    return [(spec, (lambda s=spec: get_provider(s, cfg))) for spec in fallback_specs(cfg, primary)]


class FallbackProvider:
    """Primary provider with consented fallbacks behind it, for stream
    consumers that do not dispatch command lines while streaming.

    Falls over only when the failure is fallover-eligible AND no text
    delta has been yielded yet in this stream() call. Once a fallback
    answers, it stays active for later streams (no flapping back to a
    rate-limited primary); `switches` records (from_spec, to_spec, reason)
    so the caller can surface "switched to X" in the UI and log.
    """

    supports_images = True
    supports_audio_in = False

    def __init__(
        self,
        primary: Provider,
        fallbacks: Sequence[tuple[str, Callable[[], Provider]]] = (),
        on_switch: Callable[[str, str, str], None] | None = None,
    ):
        self._active = primary
        self._fallbacks = list(fallbacks)
        self._next = 0
        self.on_switch = on_switch
        self.switches: list[tuple[str, str, str]] = []
        self.timing = StreamTiming()

    @property
    def name(self) -> str:
        return self._active.name

    @property
    def active_spec(self) -> str:
        return self._active.name

    @property
    def coordinate_space(self) -> str | None:
        return getattr(self._active, "coordinate_space", None)

    def _advance(self, reason: str) -> bool:
        """Move to the next fallback that can be built; False when spent."""
        while self._next < len(self._fallbacks):
            spec, factory = self._fallbacks[self._next]
            self._next += 1
            try:
                provider = factory()
            except Exception as build_exc:
                hostlog.log(
                    "warn",
                    "provider",
                    f"provider fallback unavailable provider={hostlog.split_spec(spec)[0]} "
                    f"model={hostlog.split_spec(spec)[1]} error={type(build_exc).__name__}",
                )
                continue  # unusable fallback (bad spec, missing account ID): skip it
            old = self._active.name
            hostlog.provider_switch(old, spec, reason)
            self._active = provider
            self.switches.append((old, spec, reason))
            if self.on_switch is not None:
                self.on_switch(old, spec, reason)
            return True
        return False

    async def stream(
        self,
        messages: list[Message],
        *,
        images: Sequence[Frame] = (),
        tools: Sequence[ToolSpec] = (),
        max_tokens: int = 800,
    ) -> AsyncIterator[str]:
        while True:
            yielded = False
            try:
                async for chunk in self._active.stream(messages, images=images, tools=tools, max_tokens=max_tokens):
                    yielded = True
                    self.timing = getattr(self._active, "timing", self.timing)
                    yield chunk
                self.timing = getattr(self._active, "timing", self.timing)
                return
            except Exception as exc:
                reason = None if yielded else fallover_reason(exc)
                if reason is None or not self._advance(reason):
                    hostlog.provider_failure(self._active.name, exc)
                    raise


def get_provider_with_fallbacks(cfg: Config, primary: str | None = None) -> Provider:
    """The primary provider, wrapped in its consented fallback chain when
    one is enabled; the plain provider otherwise (the default)."""
    from . import get_provider

    spec = primary or cfg.provider
    provider = get_provider(spec, cfg)
    factories = fallback_factories(cfg, spec)
    if not factories:
        return provider
    return FallbackProvider(provider, factories)
