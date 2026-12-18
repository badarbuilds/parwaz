// Client-side state for Phase 0. Settings + history persist in localStorage.
// Phase 1: settings move to the brain config (config.toml / client.json via
// the Tauri shell) and API keys to Windows Credential Manager — keys are
// NEVER written here (see settings view; key values stay in memory only).

export type Mode = 'dry-run' | 'background' | 'drive' | 'guide';

export const MODES: { id: Mode; label: string; desc: string }[] = [
  { id: 'dry-run', label: 'Dry-run', desc: 'Plans the steps and shows where it would act. Clicks nothing.' },
  { id: 'background', label: 'Background', desc: 'Works inside the app you pick. Your pointer never moves.' },
  { id: 'drive', label: 'Drive', desc: 'Uses your real mouse and keyboard, like a person.' },
  { id: 'guide', label: 'Guide', desc: 'Explains, points and draws. Never clicks or types.' },
];

export interface Settings {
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
  keySavedFor: string[]; // provider ids with a key noted this session (no values)
}

const DEFAULTS: Settings = {
  providerId: 'gemini',
  model: '',
  decider: 'local',
  stt: 'local',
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
  keySavedFor: [],
};

const SETTINGS_KEY = 'parwaz.settings.v1';
const HISTORY_KEY = 'parwaz.history.v1';
export const HISTORY_LIMIT = 100; // Badar's decision: keep the last 100 tasks

export function loadSettings(): Settings {
  try {
    const raw = localStorage.getItem(SETTINGS_KEY);
    if (raw) return { ...DEFAULTS, ...(JSON.parse(raw) as Partial<Settings>) };
  } catch { /* corrupted store: fall back to defaults */ }
  return { ...DEFAULTS };
}

export function saveSettings(s: Settings): void {
  try { localStorage.setItem(SETTINGS_KEY, JSON.stringify(s)); } catch { /* storage full/blocked */ }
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
