# Parwaz packaging

Windows x64, Tauri v2 NSIS installer (`installMode: currentUser`,
per-user `%LOCALAPPDATA%\Parwaz`, no admin/UAC), WebView2
`embedBootstrapper`, unsigned in Phase 0. Background and trade-offs:
`../research/04-packaging.md` in the planning workspace (not shipped).

## Brain resource contract (read this before touching tauri.conf.json)

`stage-brain.ps1` stages the brain at:

```
src-tauri/resources/brain/python/python.exe
src-tauri/resources/brain/python/Lib/site-packages/...   (brain + deps)
```

`src-tauri/tauri.conf.json` must map it into the bundle so the installed
layout is:

```
<install>\Parwaz.exe
<install>\brain\python\python.exe
```

i.e. `bundle.resources` maps `"resources/brain"` -> `"brain"` (exact map
syntax per the Tauri v2 config reference). The GUI resolves the brain via
Tauri's `resource_dir()` and spawns
`<resource_dir>\brain\python\python.exe -I -B -m freefall.cli serve ...`
with the owner-token env var set (handshake is the core's job).

`src-tauri/resources/` is generated and gitignored — never commit it.
`check-nsis.ps1` asserts the installed layout above; if the mapping
changes, update the script and this file in the same commit. Verify the
real on-disk layout on the first CI run: resource layout is the kind of
thing that silently differs between bundlers.

## Scripts

| Script | What it does |
|---|---|
| `stage-brain.ps1` | Downloads pinned python.org embeddable Python 3.13.17 (SHA-256 + Authenticode signer checks, adapted from Freefall base `build-msi.ps1`), installs brain + deps into `resources/brain/python/Lib/site-packages`, prunes, byte-compiles, verifies imports, prints unsigned files. |
| `check-nsis.ps1` | Silent install (`/S`), asserts exe + brain layout + Start menu + registry + brain imports, silent uninstall, asserts everything is gone. Adapted from base `check-msi.ps1`. |
| `check-version.py` | Asserts version 0.1.0 in `Cargo.toml`, `src-tauri/tauri.conf.json`, `brain/pyproject.toml`. Stdlib only. |

Both PowerShell scripts are **untested until first CI run** (written on
Linux). Run them on Windows with `pwsh packaging/stage-brain.ps1 -HostPython python`
(host Python must be 3.13, same minor as the embeddable).

## Dependency lock (TODO, Phase 0)

Base installs brain deps from a hash lock (`scripts/brain-lock-windows.txt`,
`--require-hashes`, wheels only, PyPI only). No lock is vendored in Parwaz
yet: `stage-brain.ps1` looks for `brain/brain-lock-windows.txt` then
`packaging/brain-lock-windows.txt`, and until one exists it falls back to
an unhashed install from `brain/pyproject.toml` with a loud warning.
Vendor the lock (plus a lock-vs-pyproject checker like base
`scripts/dmg_brain.py`) before any public build. Do not cache the staged
brain tree in CI across lock changes; the embeddable-Python zip is cached
and re-hash-verified every run.

## Signing and updates (later phases)

Phase 0 ships unsigned: SmartScreen shows "Unknown publisher" (More info
-> Run anyway) and Smart App Control may block unsigned parts. Plan
(research 04 §4-5): OV certificate with cloud HSM before public sale,
wired via Tauri `signCommand` in CI gated on secrets; Tauri updater
(minisign keypair generated and backed up before the first shipped build,
`latest.json` on GitHub Releases). No secrets live in this repo; CI
references them by name only when they exist.
