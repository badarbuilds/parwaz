# Parwaz shell (Tauri v2)

Rust shell + `../ui` web frontend. Package `parwaz-app` 0.1.0, identifier
`com.parwaz.app`, product name Parwaz.

Windows (labels): `main` (visible), `command-bar` (hidden, undecorated,
always-on-top, skip-taskbar, bottom-center), `companion` (transparent,
undecorated, always-on-top, skip-taskbar, click-through via
`set_ignore_cursor_events`, bottom-right perch — the buddy never
disappears), `settings` (hidden until opened).

Real in Phase 0: tray icon + menu (Open Parwaz / Open command bar / History /
Settings… / Quit Parwaz), single-instance, Ctrl+Space global shortcut
toggling the command bar, close-to-tray, positioning, UI window commands
(`show_window`, `hide_window`, `toggle_command_bar`, `open_settings`,
`set_companion_click_through`, `quit_app`).

Bundling: NSIS, `installMode: currentUser`, WebView2 `embedBootstrapper`,
unsigned for now (SmartScreen prompt expected on first install).

## Brain resources (packaging contract)

`tauri.conf.json` declares `"resources": { "resources/brain": "brain" }`, staged by `packaging/stage-brain.ps1` into `src-tauri/resources/brain/` (gitignored) before bundling. The
packaging lane stages `app/brain/` before bundling so the installed layout
preserves:

```
<install>/brain/python/python.exe   (embeddable CPython)
<install>/brain/...                 (freefall brain package + deps)
```

The staged `src-tauri/resources/brain/` tree does not need to exist for
`cargo check` or UI development, but it MUST exist before `tauri build`
bundles resources, or bundling fails. CI runs `packaging/stage-brain.ps1`
first; locally on Windows, run that script before bundling. The shell resolves it at runtime via Tauri's resource dir (Phase 1
brain spawn).

Icons: `icons/generate_icons.py` (PIL) regenerates the PNG/ICO set from the
locked buddy design.

Full compile/bundle runs on windows-latest CI; Linux dev verifies the UI
build and config parsing (Tauri Linux needs webkit/gtk dev libraries).
