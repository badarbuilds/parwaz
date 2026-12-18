// In-app auto-update (Lane D, fix round 1).
//
// Parwaz checks GitHub Releases for a newer signed build, downloads it, and
// installs it in place — no manual exe download/reinstall after the first
// updater-enabled ("bridge") build is installed once by hand. The endpoint
// and public key live in src-tauri/tauri.conf.json (plugins.updater); every
// download is signature-checked against that key before it installs, so a
// tampered or unsigned release is refused by the plugin, not by this code.
//
// Standalone module: no imports from bridge.ts/store.ts, so Settings (or the
// main window) can wire it in with a button + status line. See
// packaging/UPDATER.md for the release process and the bridge caveat.
//
// Integration (main window only — one check per launch, never in the
// companion/command/settings windows):
//
//   import { initUpdaterAutoCheck } from './updater';
//   import { loadSettings } from './store';
//   initUpdaterAutoCheck({ enabled: () => loadSettings().checkUpdates });
//
// That checks ~10s after startup and, only when a newer signed release
// exists, shows the built-in banner: "Parwaz X.Y.Z is available" ->
// [Download and install] (progress %) -> [Restart Parwaz]. Up-to-date,
// offline and not-configured outcomes stay silent (logged only) so startup
// is never blocked or nagged. Pass onAvailable to render your own UI
// instead of the banner; Settings keeps using checkForUpdates() +
// installUpdate() for the manual "Check for updates" button.
//
// Requires (coordinator adds to ui/package.json — not in Lane D's scope;
// versions match the exact-pinned Rust plugins in src-tauri/Cargo.toml):
//   "@tauri-apps/plugin-updater": "2.12.0"
//   "@tauri-apps/plugin-process": "2.3.1"
// and the Rust plugins registered in src-tauri/src/lib.rs:
//   .plugin(tauri_plugin_updater::Builder::new().build())
//   .plugin(tauri_plugin_process::init())

import { check, type Update } from '@tauri-apps/plugin-updater';
import { relaunch } from '@tauri-apps/plugin-process';

/** Plain-English strings for the update UI. Keep them this simple. */
export const UPDATE_STRINGS = {
  checkButton: 'Check for updates',
  checking: 'Checking for updates…',
  upToDate: 'Parwaz is up to date.',
  available: (version: string): string => `Parwaz ${version} is available.`,
  installButton: 'Download and install',
  downloading: 'Downloading update…',
  downloadingPercent: (percent: number): string => `Downloading update… ${percent}%`,
  installing: 'Installing update… Parwaz will restart.',
  readyToRestart: 'Update installed. Restart Parwaz to finish.',
  restartButton: 'Restart Parwaz',
  laterButton: 'Later',
  tryAgainButton: 'Try again',
  offline: 'Could not check for updates. Check your internet connection and try again.',
  notConfigured: 'Updates are not set up in this build yet.',
  browserPreview: 'Updates only work in the installed Parwaz app.',
  failed: 'The update could not be installed. Please try again later.',
} as const;

export type UpdateCheckState =
  | 'up-to-date' // no newer signed release exists
  | 'available' // a newer version is ready to download
  | 'offline' // network unreachable / endpoint did not answer
  | 'not-configured' // updater missing (browser preview, no endpoint/key, plugin not registered)
  | 'error'; // anything else; `message` has the detail for logs

export interface UpdateCheck {
  state: UpdateCheckState;
  /** Version of the available update, when state === 'available'. */
  version?: string;
  /** Version currently running, when the plugin reports it. */
  currentVersion?: string;
  /** Release notes from the release's latest.json, when provided. */
  notes?: string;
  /** Release date string from latest.json, when provided. */
  date?: string;
  /** Ready-to-show plain-English line for the UI. */
  message: string;
  /**
   * Pass to installUpdate(). Only set when state === 'available'.
   * Opaque handle — do not render or persist it.
   */
  update?: Update;
}

export interface UpdateProgress {
  /** 0–100 when the download size is known, otherwise null. */
  percent: number | null;
  downloadedBytes: number;
  totalBytes: number | null;
  phase: 'downloading' | 'installing';
}

function inTauri(): boolean {
  return typeof window !== 'undefined' && '__TAURI__' in window;
}

function classifyError(error: unknown): UpdateCheckState {
  const text = error instanceof Error ? error.message : String(error);
  const lower = text.toLowerCase();
  if (
    lower.includes('not configured') ||
    lower.includes('pubkey') ||
    lower.includes('public key') ||
    lower.includes('endpoint') ||
    lower.includes('plugin') ||
    lower.includes('not allowed') ||
    lower.includes('permission')
  ) {
    return 'not-configured';
  }
  if (
    lower.includes('network') ||
    lower.includes('fetch') ||
    lower.includes('dns') ||
    lower.includes('connect') ||
    lower.includes('timed out') ||
    lower.includes('timeout') ||
    lower.includes('offline') ||
    lower.includes('404') ||
    lower.includes('not found')
  ) {
    // A 404 here usually means "no release published yet" (latest.json does
    // not exist), which to the user looks the same as being offline: there
    // is nothing to install right now. The raw error is still logged.
    return 'offline';
  }
  return 'error';
}

function messageFor(state: UpdateCheckState, version?: string): string {
  switch (state) {
    case 'up-to-date':
      return UPDATE_STRINGS.upToDate;
    case 'available':
      return UPDATE_STRINGS.available(version ?? '');
    case 'offline':
      return UPDATE_STRINGS.offline;
    case 'not-configured':
      return UPDATE_STRINGS.notConfigured;
    case 'error':
      return UPDATE_STRINGS.failed;
  }
}

/**
 * Ask GitHub Releases whether a newer signed Parwaz exists.
 * Never throws: every outcome is a state the UI can show as-is.
 */
export async function checkForUpdates(): Promise<UpdateCheck> {
  if (!inTauri()) {
    return { state: 'not-configured', message: UPDATE_STRINGS.browserPreview };
  }
  try {
    const update = await check();
    if (!update) {
      return { state: 'up-to-date', message: UPDATE_STRINGS.upToDate };
    }
    return {
      state: 'available',
      version: update.version,
      currentVersion: update.currentVersion,
      notes: update.body ?? undefined,
      date: update.date ?? undefined,
      message: UPDATE_STRINGS.available(update.version),
      update,
    };
  } catch (error) {
    console.warn('[parwaz] update check failed', error);
    const state = classifyError(error);
    return { state, message: messageFor(state) };
  }
}

/**
 * Download + install the update from a successful check, reporting progress,
 * then relaunch Parwaz. On Windows the NSIS installer runs in passive mode
 * (progress bar, no clicks) and may close Parwaz itself; the relaunch call
 * covers platforms/flows where the app is still running afterwards.
 *
 * Throws on failure so the caller can show UPDATE_STRINGS.failed and keep
 * the old version running — a failed install never leaves a half-updated app
 * (the plugin verifies the signature before installing anything).
 */
export async function installUpdate(
  update: Update,
  onProgress?: (progress: UpdateProgress) => void,
  options?: { relaunchAfter?: boolean },
): Promise<void> {
  let downloadedBytes = 0;
  let totalBytes: number | null = null;

  await update.downloadAndInstall((event) => {
    switch (event.event) {
      case 'Started':
        totalBytes = event.data.contentLength ?? null;
        downloadedBytes = 0;
        onProgress?.({ percent: totalBytes ? 0 : null, downloadedBytes, totalBytes, phase: 'downloading' });
        break;
      case 'Progress':
        downloadedBytes += event.data.chunkLength;
        onProgress?.({
          percent: totalBytes ? Math.min(100, Math.round((downloadedBytes / totalBytes) * 100)) : null,
          downloadedBytes,
          totalBytes,
          phase: 'downloading',
        });
        break;
      case 'Finished':
        onProgress?.({ percent: 100, downloadedBytes, totalBytes, phase: 'installing' });
        break;
    }
  });

  // Default: restart straight away (Settings one-click flow). The startup
  // banner passes relaunchAfter:false so it can show an explicit
  // [Restart Parwaz] step instead of restarting under the user.
  if (options?.relaunchAfter !== false) {
    await relaunch();
  }
}

/** Restart Parwaz now (the final step after an update installs). */
export async function restartParwaz(): Promise<void> {
  await relaunch();
}

/**
 * Convenience for a one-click flow: check, and if an update exists, install
 * it immediately. Returns the check result when there is nothing to install.
 * Settings should normally use checkForUpdates() + installUpdate() instead,
 * so the user sees the version/notes and chooses when to restart.
 */
export async function checkAndInstall(
  onProgress?: (progress: UpdateProgress) => void,
): Promise<UpdateCheck> {
  const result = await checkForUpdates();
  if (result.state === 'available' && result.update) {
    await installUpdate(result.update, onProgress);
  }
  return result;
}

export interface AutoUpdateOptions {
  /**
   * Master switch, evaluated when the delayed check fires (so toggling the
   * setting during the delay is honoured). Wire to the Settings
   * "check for updates" toggle. Default: true.
   */
  enabled?: boolean | (() => boolean);
  /** Wait this long after startup before checking. Default: 10s. */
  delayMs?: number;
  /**
   * Called only when a newer signed release exists. When provided, it
   * replaces the built-in banner (render your own Update available /
   * Install / Restart UI from the UpdateCheck + installUpdate()).
   */
  onAvailable?: (result: UpdateCheck) => void;
  /** Called with every outcome (for logging); never shown to the user. */
  onResult?: (result: UpdateCheck) => void;
}

let autoCheckStarted = false;

/**
 * Check for updates once, shortly after startup. Call from the main
 * window only. Never throws and never blocks startup: up-to-date, offline
 * and not-configured results are silent; an available update shows the
 * banner (or calls onAvailable). Safe to call more than once — only the
 * first call in a process does anything.
 */
export function initUpdaterAutoCheck(options: AutoUpdateOptions = {}): void {
  if (autoCheckStarted || typeof window === 'undefined') return;
  autoCheckStarted = true;
  const delayMs = options.delayMs ?? 10_000;
  window.setTimeout(() => {
    const enabled = typeof options.enabled === 'function'
      ? options.enabled()
      : options.enabled !== false;
    if (!enabled) return;
    void checkForUpdates().then((result) => {
      options.onResult?.(result);
      if (result.state !== 'available' || !result.update) return;
      if (options.onAvailable) {
        options.onAvailable(result);
      } else {
        showUpdateBanner(result);
      }
    });
  }, delayMs);
}

/**
 * Built-in "update available" banner: a small card in the corner of the
 * main window with the full flow — Download and install (with progress),
 * then Restart Parwaz; Later dismisses until the next launch. Plain DOM +
 * inline styles on the app's CSS variables, so it needs no stylesheet and
 * matches light/dark themes. No exe handling is ever shown to the user.
 */
export function showUpdateBanner(result: UpdateCheck): void {
  if (!result.update || typeof document === 'undefined') return;
  document.getElementById('parwaz-update-banner')?.remove();

  const card = document.createElement('div');
  card.id = 'parwaz-update-banner';
  card.setAttribute('role', 'status');
  card.style.cssText = [
    'position:fixed', 'right:16px', 'bottom:16px', 'z-index:9999',
    'max-width:340px', 'padding:14px 16px', 'border-radius:12px',
    'background:var(--bg,#fff)', 'color:var(--ink,#111)',
    'border:1px solid var(--hairline,#ddd)',
    'box-shadow:0 8px 28px rgba(0,0,0,.18)',
    'font:14px/1.45 system-ui,sans-serif',
  ].join(';');

  const title = document.createElement('div');
  title.style.cssText = 'font-weight:600;margin-bottom:4px';
  title.textContent = result.message;

  const body = document.createElement('div');
  body.style.cssText = 'opacity:.75;margin-bottom:10px';
  body.textContent = result.notes
    ?? 'It installs in place — no need to download anything yourself.';

  const row = document.createElement('div');
  row.style.cssText = 'display:flex;gap:8px;align-items:center;flex-wrap:wrap';

  const primary = document.createElement('button');
  primary.type = 'button';
  primary.textContent = UPDATE_STRINGS.installButton;
  primary.style.cssText = [
    'padding:7px 14px', 'border-radius:8px', 'border:1px solid transparent',
    'background:var(--accent,#111)', 'color:#fff', 'cursor:pointer',
    'font:inherit', 'font-weight:600',
  ].join(';');

  const later = document.createElement('button');
  later.type = 'button';
  later.textContent = UPDATE_STRINGS.laterButton;
  later.style.cssText = [
    'padding:7px 12px', 'border-radius:8px', 'cursor:pointer', 'font:inherit',
    'background:transparent', 'color:inherit',
    'border:1px solid var(--hairline,#ddd)',
  ].join(';');
  later.addEventListener('click', () => card.remove());

  const startInstall = (): void => {
    primary.disabled = true;
    later.disabled = true;
    body.textContent = UPDATE_STRINGS.downloading;
    void installUpdate(result.update as Update, (progress) => {
      body.textContent = progress.phase === 'installing'
        ? UPDATE_STRINGS.installing
        : progress.percent !== null
          ? UPDATE_STRINGS.downloadingPercent(progress.percent)
          : UPDATE_STRINGS.downloading;
    }, { relaunchAfter: false }).then(() => {
      // On Windows the passive installer may already have closed Parwaz;
      // if we are still here, offer the explicit restart step.
      body.textContent = UPDATE_STRINGS.readyToRestart;
      primary.textContent = UPDATE_STRINGS.restartButton;
      primary.disabled = false;
      later.disabled = false;
      primary.onclick = () => { void restartParwaz(); };
    }).catch((error: unknown) => {
      console.warn('[parwaz] update install failed', error);
      body.textContent = UPDATE_STRINGS.failed;
      primary.textContent = UPDATE_STRINGS.tryAgainButton;
      primary.disabled = false;
      later.disabled = false;
      primary.onclick = startInstall;
    });
  };
  // onclick (not addEventListener): the same button is re-pointed at
  // Restart / Try again after install, and must not also re-run install.
  primary.onclick = startInstall;

  row.append(primary, later);
  card.append(title, body, row);
  document.body.append(card);
}
