# Parwaz brain

Python sidecar for **Parwaz** — "Talk. It clicks. On Windows." — a
voice-and-screen computer-use agent for Windows. The brain owns the planner
providers, safety gate, consent/disclosure, speech-to-text, Live mode, MCP
server and configuration; the Windows GUI shell (Tauri, elsewhere in this
repo) spawns it and talks to it over the brain protocol.

## Attribution

This code is vendored from **Freefall**
(<https://github.com/walidboulanouar/freefall>, commit `2a563a4`), used
under the MIT License — see [LICENSE](LICENSE). Copyright (c) 2026 Freefall
contributors. The import package intentionally stays `freefall` so the
vendored code keeps working unchanged; Parwaz changes are marked with
"Parwaz" comments where they diverge.

Parwaz changes so far (Phase 0):

- Default planner provider is Gemini free tier:
  `gemini:gemini-3.5-flash-lite`.
- Tier 1 hosted provider aliases (all OpenAI-compatible, each with its own
  key env var and base URL): `groq`, `cerebras`, `mistral`, `nvidia`,
  `sambanova`, `cloudflare`, `ovh` (keyless anonymous tier), `dashscope`,
  `qwen`, `together`, `huggingface`, `hf`. No GitHub Models alias — that
  service was retired on 2026-07-30.
- The Settings provider catalog lives in `../catalog/providers.json`.

## Keys

API keys are never stored in config files. Config only names the
environment variable that holds each key; the Parwaz app injects keys from
Windows Credential Manager into the brain process environment. See
[.env.example](.env.example) for the variable names — set only the
providers you use.

## Tests

```sh
python -m pytest            # full brain test suite (needs the dev extra)
python -m unittest tests.test_parwaz_providers   # provider aliases, stdlib only
```
