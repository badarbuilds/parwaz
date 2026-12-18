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
- Provider fallback chain (Gemini → Groq → OpenRouter → Cloudflare →
  SambaNova → OVH): a fallback runs **only** for companies granted in
  `provider_fallback_consent` (TOML table or
  `FREEFALL_PROVIDER_FALLBACK_CONSENT=groq,openrouter:google,...`).
  Default consent is empty = primary only; a key in the environment never
  enables a fallback. Fall-over on 429/auth/credits/model-gone/no-key
  immediately, on 5xx/network after one same-provider retry, only before
  any command of the turn ran; the turn is replanned on the new provider
  (prompt + coordinate space rebuilt) and the switch is logged
  (`provider_fallback`). See `src/freefall/providers/fallback.py`.
  Cloudflare needs `CLOUDFLARE_ACCOUNT_ID` (substituted into its base URL).
- Voice: speech-to-text defaults to Groq Whisper free tier
  (`groq:whisper-large-v3-turbo`, `GROQ_API_KEY`); `gemini:<model>` reuses
  the planner key, and `serve` pairs an unnamed default STT to Gemini
  audio when only the Gemini key is set. Push-to-talk interface:
  16-bit mono PCM in → transcript out (`audio/stt.transcribe_pcm`).
- Spoken replies are **off by default** (`tts` / `FREEFALL_TTS`):
  `sapi` = offline Windows voice (brain returns text-for-SAPI for the app
  to speak, recommended), `edge:<voice>` = optional user-installed
  edge-tts (not bundled: LGPL-3.0 client, undocumented Microsoft
  endpoint), `openai:<model>` / `openai-compatible:<model>` =
  `/audio/speech`. Brain-side API: `audio/tts.speech_payload` →
  `{text, route, voice, mime, audio_b64, truncated}` for the session
  protocol to attach to `say` events.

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
