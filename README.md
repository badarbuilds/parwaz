# Parwaz

**Talk. It clicks. On Windows.**

Parwaz is a Windows GUI voice-and-screen agent: you describe a task, it
looks at your screen, plans, and — only with your consent — clicks and
types for you. It has a command bar, a settings window where everything is
configurable in the UI, task history (last 100 tasks), and Parwaz the
buddy companion, who stays on screen doing idle animations while it works.

## Status

Phase 0 skeleton (version 0.1.0): workspace, CI, and packaging are being
stood up. The GUI shell, consent flow, and Drive mode unlock land in
Phase 1; voice and buddy polish in Phase 2; code signing and public
release polish in Phase 3. Installers are currently unsigned,
so Windows SmartScreen will warn ("Unknown publisher" -> More info ->
Run anyway).

## Updates

Parwaz updates itself in-app from GitHub Releases: it checks on startup
(and via Settings → Check for updates), downloads the newer signed
build, verifies its signature, installs in place, and restarts — no
manual exe download after the first updater-enabled copy (0.1.1) is
installed once. Releases are cut by tagging `vX.Y.Z`; see
`packaging/UPDATER.md` for the full runbook.

## Architecture

- **Tauri v2 shell** (`src-tauri/`, package `parwaz-app`): Rust backend +
  web UI (`ui/`, Vite + TypeScript). Tray icon, command bar, buddy
  overlay, consent and confirmation cards, settings, history.
- **Rust client crates** (`crates/`): `freefall-protocol` (wire contract),
  `freefall-client-core` (session, safety, consent, privacy),
  `freefall-windows` (real Windows backends: Windows.Graphics.Capture,
  UI Automation, SendInput drive input, Esc-twice hooks), and
  `parwaz-session` (the GUI-facing session thread; OS-neutral, testable
  with fakes).
- **Python brain** (`brain/`): planner providers, safety gate, consent and
  disclosure, speech-to-text. Runs as a bundled sidecar process
  (embeddable Python + brain tree, see `packaging/README.md`), talking to
  the client over loopback WebSocket with an owner-token handshake.
- **Provider catalog** (`catalog/providers.json`): the free vision-capable
  planner providers offered in Settings.

Drive mode (real mouse/keyboard) exists in the Windows backend but is
refused by the headless client because it has no consent UI. Parwaz's GUI
consent card is the missing piece; unlocking Drive through it is Phase 1.
Dry-run stays the default: Parwaz plans and shows, and posts nothing,
until you approve otherwise.

## Providers

Settings offers many free providers; you bring your own API key, stored in
Windows Credential Manager and passed to the brain via environment only —
never written to config files. **Gemini is the default** free provider.
Other catalog entries include Groq, OpenRouter free models, Cloudflare
Workers AI, and SambaNova, each with its own key field, model picker, and
test-connection button. Free tiers have their own limits and terms (for
example, Gemini's free tier may use data to improve Google's products) —
the consent card names who receives your screen and text before anything
is shared, and re-asks when you switch provider.

## Build

Prerequisites: Rust (pinned toolchain 1.98.1 via rustup), Node 22, and
Python 3.13 (host Python for brain staging/tests; the shipped brain uses
its own bundled embeddable Python).

```powershell
# UI
npm --prefix ui ci
npm --prefix ui run build

# Rust tests + Windows backend check
cargo test --locked -p freefall-protocol -p freefall-client-core -p parwaz-session
cargo check --locked -p freefall-windows --all-targets

# Brain provider tests
python -m pip install -e ./brain pytest
python -m pytest brain/tests -k provider -q

# Dev run (Tauri)
npx --yes @tauri-apps/cli@2 dev

# Installer (Windows only): stage the brain, then build the NSIS bundle
pwsh packaging/stage-brain.ps1 -HostPython python
npx --yes @tauri-apps/cli@2 build --bundles nsis
```

Version consistency across `Cargo.toml`, `src-tauri/tauri.conf.json`, and
`brain/pyproject.toml` is checked by `python packaging/check-version.py`.

CI (`.github/workflows/build-windows.yml`, windows-latest) runs the
version check, the Rust and brain tests, then builds the NSIS installer
(per-user, WebView2 embedBootstrapper), silent-installs and uninstalls it
as a check, and uploads it as a workflow artifact. Developing on Linux:
the OS-neutral crates and brain test fine there, and
`cargo check --target x86_64-pc-windows-msvc` type-checks the Windows
backends, but linking/running the Windows app needs Windows or CI.

## Attribution

Parwaz is built on **Freefall** by walidboulanouar
(https://github.com/walidboulanouar/freefall), used under the MIT
License. The client crates and Python brain are vendored from Freefall
and adapted; the original copyright and permission notice are preserved
in [LICENSE](LICENSE).

## License

MIT — see [LICENSE](LICENSE).
