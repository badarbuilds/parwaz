"""Structured one-line log lines for the host app's log.

Format, one line on stderr::

    LEVEL source message

``LEVEL`` is DEBUG/INFO/WARN/ERROR and ``source`` is one of
session/brain/provider/voice/consent/fastpath — the host LogEntry
vocabulary. The host drains the brain's stderr and forwards each
line through its ``log_brain_line(level, line)``; anything that does
not parse in this shape is legacy output (``note: …`` lines are a
separate, older channel the spawner reads — do not reformat them).

Safety: every message is scrubbed with
:func:`freefall.redact.redact_provider_text` (configured key values,
proxy passwords, URL credentials, and known/long token shapes),
collapsed to one line, and capped. Producers must still log
kinds/results/ids only — never task text, request bodies,
screenshots, or key values. Provider failures log provider + model
+ status only (:func:`provider_failure`).

Logging must never break the brain: :func:`log` swallows its own
errors (a closed stderr pipe is not a task failure).
"""

from __future__ import annotations

import re
import sys

from .redact import redact_provider_text

LEVELS = ("debug", "info", "warn", "error")
SOURCES = ("session", "brain", "provider", "voice", "consent", "fastpath")
MAX_MESSAGE = 500

_SAFE_TOKEN = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._:/-]*$")
_HTTP_STATUS = re.compile(r"\bHTTP (\d{3})\b")


def _level(level: str) -> str:
    level = str(level).strip().lower()
    if level == "warning":
        level = "warn"
    return level if level in LEVELS else "info"


def _source(source: str) -> str:
    source = str(source).strip().lower()
    return source if source in SOURCES else "brain"


def format_line(level: str, source: str, message: object) -> str:
    """`LEVEL source message`, scrubbed, one line, capped."""
    text = redact_provider_text(str(message))
    text = " ".join(text.split())[:MAX_MESSAGE]
    return f"{_level(level).upper()} {_source(source)} {text}".rstrip()


def parse_line(line: str) -> tuple[str, str, str] | None:
    """`(level, source, message)` for a hostlog line, else None.

    Mirrors what the host parser accepts; used by tests to pin the
    wire format.
    """
    parts = str(line).strip().split(" ", 2)
    if len(parts) < 2:
        return None
    level, source = parts[0].lower(), parts[1].lower()
    if level == "warning":
        level = "warn"
    if level not in LEVELS or source not in SOURCES:
        return None
    return level, source, parts[2] if len(parts) == 3 else ""


def log(level: str, source: str, message: object, stream=None) -> str:
    """Write one formatted line to stderr (or `stream`); return it."""
    line = format_line(level, source, message)
    try:
        print(line, file=stream if stream is not None else sys.stderr, flush=True)
    except Exception:
        pass  # a dead stderr must not fail a task
    return line


def _safe_token(value: object, fallback: str = "unknown") -> str:
    """A log-field token, or `fallback` when it could be anything
    else (spaces, quotes, a smuggled key): never echo raw text."""
    text = str(value or "").strip()
    if text and len(text) <= 80 and _SAFE_TOKEN.match(text):
        return text
    return fallback


def split_spec(spec: object) -> tuple[str, str]:
    """(provider, model) from a `vendor:model` spec, log-safe.
    The model may itself contain ':' (ollama:qwen2.5vl:7b)."""
    text = str(spec or "").strip()
    if not text:
        return "none", "none"
    vendor, _, model = text.partition(":")
    return _safe_token(vendor), _safe_token(model, "none") if model else "none"


def _status_of(exc: BaseException) -> str:
    """HTTP status / network / exception kind — never the message,
    which can quote a request body or an echoed key."""
    seen: set[int] = set()
    current: BaseException | None = exc
    while current is not None and id(current) not in seen:
        seen.add(id(current))
        status = getattr(current, "status", None)
        if isinstance(status, int) and 100 <= status <= 599:
            return str(status)
        match = _HTTP_STATUS.search(str(current))
        if match:
            return match.group(1)
        current = current.__cause__ or current.__context__
    name = type(exc).__name__
    if "Timeout" in name:
        return "timeout"
    if name in ("ConnectError", "ReadError", "RemoteProtocolError", "NetworkError"):
        return "network"
    return _safe_token(name)


def provider_failure(spec: object, exc: BaseException, *, level: str = "error", stream=None) -> str:
    """Log a provider call failure: provider + model + status only.

    No error message, request body, URL, or key ever rides this
    line; the user-facing detail travels the normal error path.
    """
    provider, model = split_spec(spec)
    return log(
        level,
        "provider",
        f"provider call failed provider={provider} model={model} status={_status_of(exc)}",
        stream=stream,
    )


def provider_switch(from_spec: object, to_spec: object, reason: object, *, stream=None) -> str:
    """Log a consented fallback switch: names + reason tag only."""
    from_provider, from_model = split_spec(from_spec)
    to_provider, to_model = split_spec(to_spec)
    return log(
        "warn",
        "provider",
        f"provider fallback from={from_provider}:{from_model} "
        f"to={to_provider}:{to_model} reason={_safe_token(reason)}",
        stream=stream,
    )
