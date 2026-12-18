# Parwaz in-app updates

Parwaz updates itself from GitHub Releases. Once a copy with the updater is
installed, new versions are checked, downloaded, signature-verified and
installed in-app — no manual exe download/reinstall each time.

How it fits together:

- `src-tauri/tauri.conf.json` → `plugins.updater`: endpoint
  `https://github.com/badarbuilds/parwaz/releases/latest/download/latest.json`,
  the public key every download is verified against, Windows install mode
  `passive` (progress bar, no clicks). `bundle.createUpdaterArtifacts: false` in the conf; `release.yml`
  overrides it to `true` via `--config`, making release builds emit a
  `.sig` next to the NSIS installer. Plain/local/CI builds therefore
  never demand the signing key.
- Rust: `tauri-plugin-updater` + `tauri-plugin-process` (relaunch after
  install), registered in `src-tauri/src/lib.rs`; permissions
  `updater:default` + `process:default` in `src-tauri/capabilities/default.json`.
- UI: `ui/src/updater.ts` — `initUpdaterAutoCheck()` (startup check +
  banner: Update available → Download and install with progress →
  Restart Parwaz), plus `checkForUpdates()` / `installUpdate()` for the
  manual Settings button. Plain-English strings; offline / not-configured
  states never block or nag.
- `.github/workflows/release.yml`: on a `v*` tag (or manual
  `workflow_dispatch` for an existing tag), builds on Windows, signs the
  updater artifacts, generates `latest.json`, creates the GitHub Release
  with installer + `.sig` + `latest.json`, then verifies the
  `releases/latest/download/latest.json` endpoint serves that version.

## Bridge caveat (read first)

**0.1.0 has no updater in it**, so it can never update itself. The first
updater-enabled build (the "bridge" build — **0.1.1, Build #5**) must be
installed **manually once** — download its exe and run it like before.
From that copy onward, every newer signed release installs in-app. If
0.1.1 is already installed, no manual install is needed ever again.

Consequences:

- The first release received in-app must have a **higher** version than
  the bridge copy installed (0.1.2 > 0.1.1 ✓). The updater only offers
  strictly newer versions.
- If the signing key is ever lost or rotated, installed copies reject new
  releases (they trust only the public key baked into them) and everyone
  needs another manual bridge install. Treat the private key accordingly.

## Signing key

Generated 2026-12-18 with the repo's pinned Tauri CLI 2.13.1
(`tauri signer generate --ci -w <path>`), **without a password** (so no
password secret is needed; the private key file itself is the secret).

- Private key: `~/workspace/parwaz/updater-keys/parwaz-updater.key`
  (outside the repo, chmod 600). **Never commit it, never paste it into
  chat/logs/issues.** Back it up somewhere safe (e.g. a password manager):
  losing it means no more in-app updates for installed copies.
- Public key: `~/workspace/parwaz/updater-keys/parwaz-updater.pub`, already
  embedded in `tauri.conf.json` (`plugins.updater.pubkey`). It is not secret.

### One-time GitHub secret setup (human step)

The release workflow signs with a repo secret. A human must paste the
private key value into GitHub — it must never travel through the repo:

1. Open https://github.com/badarbuilds/parwaz → Settings → Secrets and
   variables → Actions → New repository secret.
2. Name: `TAURI_SIGNING_PRIVATE_KEY`
3. Value: the **entire contents** of `parwaz-updater.key` (open the file
   locally and copy it; do not send it anywhere else).
4. `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` is not needed (passwordless key);
   the workflow tolerates it being unset.

Also note: workflow files cannot be pushed by the GitHub App used for
snapshot sync. `.github/workflows/release.yml` (and the `build-windows.yml`
change) must be uploaded via Chrome / the github.com web UI before tagging
a release.

### Safer than clipboard paste (preferred if available)

Pasting into the GitHub web UI works, but the key then transits the
clipboard. If the key file is on a machine where Badar is logged into the
GitHub CLI, this sets the same secret with the value never displayed,
copied, or put in shell history:

```sh
gh secret set TAURI_SIGNING_PRIVATE_KEY --repo badarbuilds/parwaz < parwaz-updater.key
```

Note the key currently lives only on the coordinator VM
(`~/workspace/parwaz/updater-keys/`, chmod 600; `gh` there is not logged
in), so either the file must reach Badar's PC by a secure route he
chooses (e.g. his password manager — never chat/email), or he pastes via
the web UI from a copy he holds. Do not send the key through chat to
bridge that gap. Optional hardening afterwards: move the secret into a
GitHub *environment* secret (e.g. `release`) with a required reviewer and
add `environment: release` to the release job, so the key is only
exposed to approved release runs. There is no KMS/OIDC signing path for
Tauri updater artifacts — the raw key must exist in the signing job.

## One-time setup vs automatic forever (0.1.2 sequencing)

**Yes — 0.1.2 (Logs) can arrive purely via Check for updates**, because
0.1.1 already contains the updater, the endpoint, and the matching
public key (verified: `tauri.conf.json` pubkey == `parwaz-updater.pub`).
Nothing about 0.1.2 needs a manual reinstall. What is missing is only
the publishing side.

One-time steps (Badar, once ever):

1. Upload `.github/workflows/release.yml` via Chrome / github.com web UI
   (the Muse GitHub App cannot push workflow files). Until it is on
   `main`, pushing a tag triggers nothing.
2. Add the `TAURI_SIGNING_PRIVATE_KEY` repo secret (above). No password
   secret — the key is passwordless; the workflow tolerates it unset.
3. Make sure the bridge copy is installed: 0.1.1 (Build #5) installed
   manually once. If it already is, skip. (0.1.0 cannot self-update.)

Then, to ship 0.1.2: push the 0.1.2 code and tag `v0.1.2` (or, if the tag
was pushed before `release.yml` landed, run the workflow manually via
Actions → Release → Run workflow with tag `v0.1.2`). The workflow builds,
signs, publishes the release, and verifies `latest.json`. The installed
0.1.1 then sees 0.1.2 on its next startup check (or Settings → Check for
updates) and installs it in-app.

Automatic forever after: every future version is just bump + tag. The
workflow signs and publishes; installed copies check on startup, show
"Parwaz X.Y.Z is available", and install on one click + restart. No exe
handling, no secret re-entry, no workflow re-upload (unless it changes).

## Startup auto-check integration

`ui/src/updater.ts` exports `initUpdaterAutoCheck()`. Integration lane:
call it once from the **main window only** in `ui/src/main.ts` (not
companion/command/settings — one check per launch):

```ts
import { initUpdaterAutoCheck } from './updater';
import { loadSettings } from './store';

// after renderMain(root) / renderOnboarding(...) in the default case:
initUpdaterAutoCheck({ enabled: () => loadSettings().checkUpdates });
```

It waits ~10s, honours the Settings toggle at fire time, stays silent
when up-to-date/offline/not-configured, and shows the built-in banner
(Update available → Download and install with % progress → Restart
Parwaz; Later dismisses until next launch; failures show a plain-English
retry). Pass `onAvailable` to render custom UI instead. The Settings
toggle label currently says "Check for updates every day" — with this
wired it is really "when Parwaz starts"; rename in `views/settings.ts`.

## Cutting a release

1. Bump the version everywhere it must match:
   - `Cargo.toml` — `[workspace.package] version`
   - `src-tauri/Cargo.toml` — `[package] version` (keep in sync)
   - `src-tauri/tauri.conf.json` — top-level `version`
   - `brain/pyproject.toml` — `[project] version`
   - `packaging/check-version.py` — `EXPECTED`
   - `ui/package.json` — `version` (keep in sync)
   Then run `python packaging/check-version.py`.
2. Commit/push as usual (workflow files via Chrome, see above).
3. Tag and push: `git tag vX.Y.Z && git push origin vX.Y.Z`
   (the tag must equal `v` + the `tauri.conf.json` version; the workflow
   refuses otherwise). Re-running for an existing tag: Actions → Release
   → Run workflow → enter the tag (it builds exactly that tag's code).
4. `release.yml` builds, signs, and publishes the GitHub Release with
   `Parwaz_X.Y.Z_x64-setup.exe`, its `.sig`, and `latest.json`.
   Publish it as a normal release (not draft/prerelease) so
   `releases/latest/download/latest.json` resolves to it.
5. Installed copies see it on their next startup check (banner) or
   Settings → Check for updates, and install in-app.

## Local builds

`createUpdaterArtifacts` is `false` in tauri.conf.json, so a plain
`tauri build` needs no signing key. The explicit override
`build-windows.yml` passes is harmless belt-and-braces:

```sh
tauri build --bundles nsis --config '{"bundle":{"createUpdaterArtifacts":false}}'
```

To build signed artifacts locally instead, set the key in the environment
(read from the key file, never hardcode it):

```sh
TAURI_SIGNING_PRIVATE_KEY="$(cat ~/workspace/parwaz/updater-keys/parwaz-updater.key)" tauri build --bundles nsis --config '{"bundle":{"createUpdaterArtifacts":true}}'
```

## Limits

- Windows x86_64 only (`windows-x86_64` in `latest.json`) — matches the
  NSIS-only bundle targets.
- The installer itself is still unsigned for Windows SmartScreen (Phase 0
  decision); the updater signature is separate and only proves the update
  came from us. SmartScreen may still warn on the manual bridge install.
- No delta updates: each update downloads the full installer.
- Update checks need internet; offline/not-configured states are handled in
  `ui/src/updater.ts` and never block using the app.
