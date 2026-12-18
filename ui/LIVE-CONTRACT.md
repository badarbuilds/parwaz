# Parwaz Live mode — UI/host contract (0.1.3, Lane D)

Scope of this lane: `ui/**` only. This file defines the exact Tauri
command and event names the UI already calls/listens to, so the Rust
host / brain lanes can register them without guessing. Client code:
`ui/src/live.ts`. Buddy indicators: `ui/src/buddy.ts` (`setLivePhase`)
+ `ui/src/buddy.css`. Settings: Settings → Voice / Live
(`ui/src/views/settings.ts`, `liveSection`). Logs:
`ui/src/views/logs.ts` (source `live`).

Product rules the contract exists to serve:

- Buddy click toggles Live. No big window opens. Right-click buddy or
  Ctrl+Space opens the typed command bar (existing behaviour, kept).
- Live is on by default in Settings, but a session only ever starts on
  an explicit click / Start Live press — never on launch.
- While Live is on, voice + screen stream to the chosen company
  (Google for Gemini Live, OpenAI for OpenAI Realtime). Password
  fields are never read or sent. Esc twice stops everything.
- The buddy always shows the phase: LIVE badge + pill
  `Live · Connecting | Listening | Thinking | Acting | Speaking |
  Waiting for you`, plus the matching pose.

## Settings (persisted via existing `save_settings` / `get_settings`)

New fields on the Settings object (`ui/src/store.ts`):

| Field | Type | Default | Meaning |
|---|---|---|---|
| `liveEnabled` | boolean | `true` | Buddy click starts Live; `false` = one-shot voice fallback. Turning it off mid-session stops the session (UI calls `stop_live_session {source:"settings-off"}`). |
| `liveProvider` | `"gemini-live"` \| `"openai-realtime"` | `"gemini-live"` | Which company Live streams to. |
| `liveModels` | object | `{}` | Per-provider model override, e.g. `{"gemini-live":"…"}`. Absent/empty = provider default model (host picks). |
| `liveMicDeviceId` | string | `""` | Microphone device id; `""` = system default. |

API keys are the existing ones: Gemini Live uses the `gemini` key,
OpenAI Realtime uses the `openai` key (Model tab, Windows Credential
Manager, `set_api_key` / `has_api_key` — unchanged).

## Commands (UI → host, via `invokeRaw`)

### `start_live_session`

```json
{ "source": "buddy-click", "provider": "gemini-live",
  "model": null, "micDeviceId": null }
```

- `source`: `"buddy-click"` | `"settings"` | `"parwaz:activate"` | …
  (free-form string, for logs).
- `provider`: `"gemini-live"` (default) | `"openai-realtime"`.
- `model`: string override, or `null` = provider default model.
- `micDeviceId`: string device id, or `null` = system default mic.
- Returns a LiveState object (below). Reject with a human-readable
  message on failure (no key, mic refused, provider refused…); the UI
  shows it in the buddy bubble / Settings status. If the command is
  not registered yet the UI says "Live is not available in this build
  yet" — it never fakes a session in the installed app.
- Host must emit `parwaz://live` state events as the phase changes
  (at minimum `connecting` → `listening`, and every later change).

### `stop_live_session`

```json
{ "source": "buddy-click" }
```

- `source`: `"buddy-click"` | `"settings"` | `"settings-off"` |
  `"esc-twice"` | …
- Returns LiveState with `active:false`. Stopping when already off
  must succeed (idempotent).
- Host must also stop on global Esc-twice itself (the companion window
  is not focusable, so the UI cannot be relied on for keys) and then
  emit `parwaz://live` `{kind:"stopped", reason:"esc-twice"}`.

### `get_live_state`

```json
{}
```

Returns LiveState. The companion calls it on load to adopt a session
that is already up; Settings calls it to paint the status pill.

### `list_mic_devices`

```json
{}
```

Returns `[{ "id": "…", "label": "…", "isDefault": true|false }]`
(a bare array; `{devices:[…]}` is also accepted by the UI).
Until this exists, the picker offers only "System default
microphone" and says the list is not available in this build yet.

### `set_live_mic_device`

```json
{ "deviceId": "…" }
```

`deviceId: null` = system default. Applies to the next Live start
(the UI also persists the choice in Settings, so a missing command
loses nothing).

### LiveState return shape

```json
{ "active": true, "phase": "listening", "provider": "gemini-live",
  "model": null, "sessionId": "…", "micDeviceId": null,
  "startedAtMs": 0 }
```

`phase` is one of `off | connecting | listening | thinking | acting |
speaking | waiting | error | stopped`. camelCase is canonical;
snake_case field names are tolerated by the UI parser.

## Events (host → UI)

### `parwaz://live`

One channel, `kind`-discriminated (mirrors `parwaz://session`):

```json
{ "kind": "state", "phase": "listening", "provider": "gemini-live",
  "model": null, "sessionId": "…", "label": null }
{ "kind": "transcript", "role": "user", "text": "open Chrome", "final": true }
{ "kind": "transcript", "role": "assistant", "text": "Opening Chrome.", "final": true }
{ "kind": "say", "text": "Done." }
{ "kind": "action", "label": "Open Chrome", "detail": null }
{ "kind": "error", "message": "…", "code": "no-key" }
{ "kind": "stopped", "reason": "esc-twice", "message": null }
```

UI behaviour per kind:

- `state` — paints badge/pill/pose for `phase` (`off`/`stopped`/
  `error` settle back to idle after showing briefly). `label`, if
  present, replaces the default pill text.
- `transcript` user (final) — bubble "You said: …", phase `thinking`.
  Assistant — bubble with the text, phase `speaking`.
- `say` — bubble + phase `speaking`.
- `action` — phase `acting`, bubble with `label`.
- `error` — session treated as ended, bubble shows `message`.
- `stopped` — session ended; `reason` is `buddy-click` | `esc-twice` |
  `settings-off` | `error` | `host`. Bubble confirms nothing streams.

Session/task events on the existing `parwaz://session` channel keep
working inside Live: steps/labels move the buddy to `acting`,
consent/confirmation to `waiting`, task done/failed returns it to
`listening` — they never end the Live session.

Window-level mirrors (same window only, for other UI surfaces):
`parwaz:live` CustomEvent with the same payload, and
`parwaz:live-active` CustomEvent `{active, source}` on every on/off
change. The existing `set_buddy_active {active, source}` command and
`parwaz:buddy-active` event are still driven in step with Live.

## Logs

The host must write the Live lifecycle to the existing log store with
`source: "live"` (so `get_logs` + `parwaz://log` carry it; the Logs
view renders a LIVE badge + accent edge and offers the source filter
as "live (Live mode)"). Minimum entries: started (detail:
`provider=… model=… mic=… source=…`), listening, acting (with the
action label), speaking, stopped (detail: `reason=…`), and errors at
`error` level. Secrets are redacted by the existing log pipeline;
transcript text should not be logged verbatim by default.

## Honesty / fallback behaviour already in the UI

- Host command missing in the installed app → "Live is not available
  in this build yet. Right-click me to type instead." No fake session.
- Browser preview (no host) → clearly labelled simulation
  ("Live preview (simulated) — nothing is streaming") cycling
  Listening → Thinking → Speaking so indicators can be QC'd.
- `liveEnabled:false` → buddy click is the previous one-shot voice
  flow (record → `transcribe_audio` → `start_task {source:"voice"}`),
  unchanged.
- Stop that the host cannot confirm → bubble says so and tells the
  user to press Esc twice; the UI never claims "off" unconfirmed
  after a host error.

## Not in this lane

Rust host commands, brain Live providers (Gemini Live / OpenAI
Realtime streaming, screen capture, action execution), global
Esc-twice handling, mic enumeration, and version bumps outside
`ui/**` (tauri.conf / Cargo). UI version is bumped to 0.1.3 in
`ui/package.json` + `APP_VERSION` in `ui/src/bridge.ts`.
