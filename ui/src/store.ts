// Client-side state. Settings persist in localStorage (instant, every
// window) and sync to the host via invoke('save_settings', {settings})
// debounced — the host writes config.toml/client.json for the brain and
// keeps API keys in Windows Credential Manager. Keys are NEVER written
// here. If the host command is missing (browser preview / older build)
// the local copy still applies and the sync failure is only logged.

export type Mode = 'dry-run' | 'background' | 'drive' | 'guide';
export type Theme = 'light' | 'dark';
/** Live provider ids (live.ts LIVE_PROVIDERS). Kept as a plain string
 *  union here so store.ts stays dependency-free; live.ts owns labels. */
export type LiveProviderId = 'gemini-live' | 'openai-realtime';

export const MODES: { id: Mode; label: string; desc: string }[] = [
  { id: 'dry-run', label: 'Dry-run', desc: 'Plans the steps and shows where it would act. Clicks nothing.' },
  { id: 'background', label: 'Background', desc: 'Works inside the app you pick. Your pointer never moves.' },
  { id: 'drive', label: 'Drive', desc: 'Uses your real mouse and keyboard, like a person.' },
  { id: 'guide', label: 'Guide', desc: 'Explains, points and draws. Never clicks or types.' },
];

export interface Settings {
  theme: Theme;
  providerId: string;
  model: string;
  decider: string;
  stt: string;
  sttLanguage: string;
  spokenReplies: boolean;
  defaultMode: Mode;
  allowDrive: boolean;
  confirmRisky: boolean;
  riskCheck: boolean;
  maxTurns: number;
  maxSeconds: number;
  perchSide: 'left' | 'right';
  antics: 'calm' | 'normal' | 'playful';
  flightSpeed: 'slow' | 'normal' | 'fast';
  bubbleVerbosity: 'normal' | 'quiet';
  letModelSeeParwaz: boolean;
  shareScope: 'screen' | 'app';
  display: string;
  logSessions: boolean;
  shortcutTalk: string;
  shortcutOpen: string;
  startAtSignIn: boolean;
  checkUpdates: boolean;
  /** Per-company fallback consent: consent key (e.g. "groq",
   *  "openrouter:google") -> allowed. A fallback company receives the
   *  screen ONLY when ticked here (brain provider_fallback_consent /
   *  FREEFALL_PROVIDER_FALLBACK_CONSENT). Default: none allowed. */
  fallbackConsent: Record<string, boolean>;
  /** Spoken-reply route: 'off' | 'sapi' | 'edge:<voice>' | 'openai:<model>'
   *  (brain FREEFALL_TTS). spokenReplies mirrors tts !== 'off'. */
  tts: string;
  /** Cloudflare account ID (identifier, not a secret). '' = unset. */
  providerAccountId: string;
  /** Advanced base-URL override for the selected provider. '' = catalog. */
  baseUrl: string;
  /** Live mode (0.1.3): click the buddy to start/stop a continuous
   *  voice + screen session. On by default, but a session only ever
   *  starts on an explicit click — never on launch. Off = buddy click
   *  falls back to one-shot voice (record, transcribe, run). */
  liveEnabled: boolean;
  /** Which company Live streams to. Gemini Live is the default. */
  liveProvider: LiveProviderId;
  /** Per-provider Live model override; ''/absent = provider default. */
  liveModels: Partial<Record<LiveProviderId, string>>;
  /** Microphone for Live; '' = system default microphone. */
  liveMicDeviceId: string;
  // Deprecated: Phase 0 persisted this and the UI claimed the key was saved.
  // It never was (session memory only). Kept so old stores parse; always
  // cleared on load/save. Phase 1: keys live in Windows Credential Manager.
  keySavedFor: string[];
}

const DEFAULTS: Settings = {
  theme: 'light', // light first, always — never follow the Windows theme
  providerId: 'gemini',
  model: '',
  decider: 'local',
  stt: 'gemini', // same key as the planner; local Parakeet stays a choice
  sttLanguage: '',
  spokenReplies: false,
  defaultMode: 'dry-run',
  allowDrive: false,
  confirmRisky: true,
  riskCheck: true,
  maxTurns: 0,
  maxSeconds: 120,
  perchSide: 'right',
  antics: 'normal',
  flightSpeed: 'normal',
  bubbleVerbosity: 'normal',
  letModelSeeParwaz: false,
  shareScope: 'screen',
  display: 'cursor',
  logSessions: false,
  shortcutTalk: 'Ctrl+Space',
  shortcutOpen: 'Ctrl+Shift+Space',
  startAtSignIn: false,
  checkUpdates: true,
  fallbackConsent: {},
  tts: 'off',
  providerAccountId: '',
  baseUrl: '',
  liveEnabled: true,
  liveProvider: 'gemini-live',
  liveModels: {},
  liveMicDeviceId: '',
  keySavedFor: [],
};

const SETTINGS_KEY = 'parwaz.settings.v1';
const HISTORY_KEY = 'parwaz.history.v1';
export const HISTORY_LIMIT = 100; // Badar's decision: keep the last 100 tasks

/** Apply the theme to this window: <html data-theme="light|dark">. */
export function applyTheme(theme: Theme): void {
  if (typeof document === 'undefined') return;
  document.documentElement.dataset.theme = theme;
  document.documentElement.style.colorScheme = theme;
}

export function loadSettings(): Settings {
  let settings: Settings = { ...DEFAULTS };
  try {
    const raw = localStorage.getItem(SETTINGS_KEY);
    if (raw) settings = { ...DEFAULTS, ...(JSON.parse(raw) as Partial<Settings>) };
  } catch { /* corrupted store: fall back to defaults */ }
  if (settings.theme !== 'dark') settings.theme = 'light';
  settings.keySavedFor = []; // never claim a key survived a restart (see above)
  if (!settings.fallbackConsent || typeof settings.fallbackConsent !== 'object') {
    settings.fallbackConsent = {};
  }
  if (typeof settings.tts !== 'string' || !settings.tts) settings.tts = 'off';
  if (typeof settings.liveEnabled !== 'boolean') settings.liveEnabled = true;
  if (settings.liveProvider !== 'openai-realtime') settings.liveProvider = 'gemini-live';
  if (!settings.liveModels || typeof settings.liveModels !== 'object') settings.liveModels = {};
  for (const id of ['gemini-live', 'openai-realtime'] as const) {
    const m = settings.liveModels[id];
    if (typeof m !== 'string') delete settings.liveModels[id];
  }
  if (typeof settings.liveMicDeviceId !== 'string') settings.liveMicDeviceId = '';
  settings.spokenReplies = settings.tts !== 'off';
  applyTheme(settings.theme);
  return settings;
}

let hostSyncTimer: number | undefined;
let hostSyncWarned = false;

/** Debounced save_settings to the host; local copy is already saved. */
function syncSettingsToHost(s: Settings): void {
  if (typeof window === 'undefined' || !('__TAURI__' in window)) return;
  window.clearTimeout(hostSyncTimer);
  const snapshot = { ...s, keySavedFor: [] as string[] };
  hostSyncTimer = window.setTimeout(() => {
    void import('./bridge').then(async ({ invokeRaw }) => {
      const r = await invokeRaw('save_settings', { settings: snapshot });
      if (!r.ok && !hostSyncWarned) {
        hostSyncWarned = true;
        console.warn('[parwaz] save_settings not accepted by host; settings kept locally', r.error);
      }
    });
  }, 400);
}

export function saveSettings(s: Settings): void {
  applyTheme(s.theme === 'dark' ? 'dark' : 'light');
  s.spokenReplies = s.tts !== 'off';
  try {
    localStorage.setItem(SETTINGS_KEY, JSON.stringify({ ...s, keySavedFor: [] }));
  } catch { /* storage full/blocked */ }
  syncSettingsToHost(s);
}

// Every window imports this module (directly or via views/shared), so the
// saved theme is applied before first render in main/command/companion/
// settings alike — no view needs its own theme code. The storage listener
// keeps already-open windows in sync when the theme changes in Settings.
if (typeof window !== 'undefined') {
  loadSettings();
  window.addEventListener('storage', (e) => {
    if (e.key !== SETTINGS_KEY) return;
    try {
      const next = JSON.parse(e.newValue ?? '{}') as Partial<Settings>;
      applyTheme(next.theme === 'dark' ? 'dark' : 'light');
    } catch { /* ignore malformed writes from other windows */ }
  });
}

export interface HistoryItem {
  id: string;
  text: string;
  mode: Mode;
  status: 'running' | 'done' | 'stopped' | 'failed';
  startedAt: number;
  steps: string[];
}

export function loadHistory(): HistoryItem[] {
  try {
    const raw = localStorage.getItem(HISTORY_KEY);
    if (raw) {
      const items = JSON.parse(raw) as HistoryItem[];
      // A task left "running" by a closed window did not finish.
      return items.map((i) => (i.status === 'running' ? { ...i, status: 'stopped' as const } : i));
    }
  } catch { /* ignore */ }
  return [];
}

export function saveHistory(items: HistoryItem[]): void {
  try {
    localStorage.setItem(HISTORY_KEY, JSON.stringify(items.slice(0, HISTORY_LIMIT)));
  } catch { /* ignore */ }
}

export function timeAgo(ts: number): string {
  const s = Math.max(0, Math.floor((Date.now() - ts) / 1000));
  if (s < 60) return 'just now';
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m ago`;
  const h = Math.floor(m / 60);
  if (h < 24) return `${h}h ago`;
  return `${Math.floor(h / 24)}d ago`;
}
