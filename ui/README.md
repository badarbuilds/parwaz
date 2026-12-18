# Parwaz UI

Vite + vanilla TypeScript frontend for the Tauri shell. One bundle, one
surface per window label, selected by query param:

- `index.html?view=main` — main window (mode, task input, history)
- `index.html?view=command` — command bar (bottom-center floating bar)
- `index.html?view=companion` — buddy overlay (transparent)
- `index.html?view=settings&tab=model|voice|modes|privacy|shortcut|about`

Design system: `src/tokens.css` (tokens) + `src/components.css` (kit) +
`src/buddy.css` (the one locked buddy rig). No other colors or controls.

Provider catalog: `src/providers.ts` imports `../../catalog/providers.json`
(app/catalog, Lane B) via `import.meta.glob` and falls back to a small
built-in list when the file is absent, so the UI always builds.

Phase 0 honesty: window commands call the real Rust shell; task execution is
the stub in `src/bridge.ts` (logs steps, clicks nothing). Settings persist to
localStorage; API key values are never persisted (Phase 1: brain config +
Windows Credential Manager).

```sh
npm install
npm run dev     # browser preview on :5173, e.g. /?view=companion
npm run build   # tsc --noEmit && vite build -> dist/
```
