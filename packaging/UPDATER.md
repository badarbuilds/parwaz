# Parwaz in-app updates

Parwaz updates itself from GitHub Releases. Once a copy with the updater is
installed, new versions are checked, downloaded, signature-verified and
installed in-app — no manual exe download/reinstall each time.

How it fits together:

- `src-tauri/tauri.conf.json` → `plugins.updater`: endpoint
  `https://github.com/badarbuilds/parwaz/releases/latest/download/latest.json`,
  the public key every download is verified against, Windows install mode
  `passive` (progress bar, no clicks). `bundle.createUpdaterArtifacts: true`
  makes release builds emit a `.sig` next to the NSIS installer.
- Rust: `tauri-plugin-updater` + `tauri-plugin-process` (relaunch after
  install), registered in `src-tauri/src/lib.rs`; permissions
  `updater:default` + `process:default` in `src-tauri/capabilities/default.json`.
- UI: `ui/src/updater.ts` — `checkForUpdates()` / `installUpdate()` with
  plain-English strings and graceful offline / not-configured states.
- `.github/workflows/release.yml`: on a `v*` tag, builds on Windows, signs
  the updater artifacts, generates `latest.json`, and creates the GitHub
  Release with installer + `.sig` + `latest.json`.

## Bridge caveat (read first)

The currently installed **0.1.0 has no updater in it**, so it can never
update itself. The first updater-enabled build (the "bridge" build) must be
installed **manually once** — download its exe and run it like before.
From that copy onward, every newer signed release installs in-app.

Consequences:

- The bridge build can keep version 0.1.0 or be bumped (e.g. 0.1.1); either
  way, the first release users receive in-app must have a **higher** version
  than the bridge copy they installed. The updater only offers strictly
  newer versions.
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
   refuses otherwise).
4. `release.yml` builds, signs, and publishes the GitHub Release with
   `Parwaz_X.Y.Z_x64-setup.exe`, its `.sig`, and `latest.json`.
   Publish it as a normal release (not draft/prerelease) so
   `releases/latest/download/latest.json` resolves to it.
5. Installed copies see it on their next update check and install in-app.

## Local builds

With `createUpdaterArtifacts: true`, a plain `tauri build` demands the
signing key. For a local/CI build without updater artifacts (what
`build-windows.yml` does):

```sh
tauri build --bundles nsis --config '{"bundle":{"createUpdaterArtifacts":false}}'
```

To build signed artifacts locally instead, set the key in the environment
(read from the key file, never hardcode it):

```sh
TAURI_SIGNING_PRIVATE_KEY="$(cat ~/workspace/parwaz/updater-keys/parwaz-updater.key)" tauri build --bundles nsis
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
