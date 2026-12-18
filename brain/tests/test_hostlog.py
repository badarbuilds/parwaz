"""Host log lines: `LEVEL source message` on stderr, secrets scrubbed.

The host drains the brain's stderr and forwards these through
log_brain_line(level, line); the format and the redaction are the
contract pinned here.
"""

from __future__ import annotations

import io

from freefall import hostlog
from freefall.providers.base import ProviderError


def test_format_and_parse_round_trip():
    for level in hostlog.LEVELS:
        for source in hostlog.SOURCES:
            line = hostlog.format_line(level, source, "task finished result=done")
            assert line == f"{level.upper()} {source} task finished result=done"
            assert hostlog.parse_line(line) == (level, source, "task finished result=done")


def test_unknown_level_and_source_fall_back_not_crash():
    assert hostlog.format_line("trace", "ui", "hello") == "INFO brain hello"
    assert hostlog.format_line("warning", "provider", "slow") == "WARN provider slow"
    assert hostlog.parse_line("note: model x needs a key") is None
    assert hostlog.parse_line("brain listening on ws://127.0.0.1") is None
    assert hostlog.parse_line("") is None


def test_message_is_one_line_and_capped():
    line = hostlog.format_line("error", "brain", "first\nsecond\r\nthird " + "word " * 300)
    assert "\n" not in line
    assert len(line) <= len("ERROR brain ") + hostlog.MAX_MESSAGE


def test_secrets_are_scrubbed(monkeypatch):
    monkeypatch.setenv("GEMINI_API_KEY", "configured-secret-value-123")
    dirty = (
        "failed Authorization: Bearer abcdef123456 api_key=sk-1234567890abcdef "
        "key configured-secret-value-123 "
        "url https://user:hunter2pass@example.com/x?key=AIzaSyA1234567890123456789012345 "
        "provider=gemini model=gemini-3.5-flash-lite status=429"
    )
    line = hostlog.format_line("error", "provider", dirty)
    for secret in (
        "abcdef123456",
        "sk-1234567890abcdef",
        "configured-secret-value-123",
        "hunter2pass",
        "AIzaSyA1234567890123456789012345",
    ):
        assert secret not in line, line
    assert "[redacted]" in line
    # Useful fields survive.
    assert "provider=gemini" in line
    assert "model=gemini-3.5-flash-lite" in line
    assert "status=429" in line


def test_log_writes_to_stderr_and_never_raises(capsys):
    line = hostlog.log("warn", "voice", "stt failed error=TimeoutError")
    assert capsys.readouterr().err == line + "\n"

    class Dead:
        def write(self, _):
            raise OSError("closed")

        def flush(self):
            raise OSError("closed")

    assert hostlog.log("error", "brain", "boom", stream=Dead()).startswith("ERROR brain")


def test_provider_failure_logs_provider_model_status_only():
    stream = io.StringIO()
    exc = ProviderError(
        "HTTP 429 from generativelanguage.googleapis.com: quota for key sk-1234567890abcdef, "
        "request body was the user's screen text",
        status=429,
    )
    line = hostlog.provider_failure("gemini:gemini-3.5-flash-lite", exc, stream=stream)
    assert line == (
        "ERROR provider provider call failed provider=gemini "
        "model=gemini-3.5-flash-lite status=429"
    )
    assert stream.getvalue() == line + "\n"
    assert "sk-" not in line and "screen text" not in line


def test_provider_failure_status_from_message_and_network():
    line = hostlog.provider_failure(
        "ollama:qwen2.5vl:7b", ProviderError("HTTP 503 from localhost: busy"), stream=io.StringIO()
    )
    assert "provider=ollama model=qwen2.5vl:7b status=503" in line

    class ConnectTimeout(Exception):
        pass

    line = hostlog.provider_failure("groq:whisper-large-v3-turbo", ConnectTimeout("slow"), stream=io.StringIO())
    assert "status=timeout" in line
    line = hostlog.provider_failure("groq:x", RuntimeError("nope sk-1234567890abcdef"), stream=io.StringIO())
    assert "status=RuntimeError" in line and "sk-" not in line


def test_split_spec_rejects_smuggled_text():
    assert hostlog.split_spec("gemini:gemini-3.5-flash-lite") == ("gemini", "gemini-3.5-flash-lite")
    assert hostlog.split_spec("openrouter:google/gemini-3.1-flash-lite") == (
        "openrouter",
        "google/gemini-3.1-flash-lite",
    )
    assert hostlog.split_spec(None) == ("none", "none")
    assert hostlog.split_spec("off") == ("off", "none")
    provider, model = hostlog.split_spec("gemini api_key=abc:whatever")
    assert "api_key" not in provider and "abc" not in provider


def test_provider_switch_logs_names_and_reason_only():
    line = hostlog.provider_switch(
        "gemini:gemini-3.5-flash-lite", "groq:llama-4-scout", "rate_limited", stream=io.StringIO()
    )
    assert line == (
        "WARN provider provider fallback from=gemini:gemini-3.5-flash-lite "
        "to=groq:llama-4-scout reason=rate_limited"
    )


def test_session_log_delegates_to_hostlog(capsys):
    from freefall.server.session import log

    log("task 7 error: Model call failed (gemini:x)", "error", "brain")
    assert capsys.readouterr().err == "ERROR brain task 7 error: Model call failed (gemini:x)\n"
    log("plain")
    assert capsys.readouterr().err == "INFO brain plain\n"
