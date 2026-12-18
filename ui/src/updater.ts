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
