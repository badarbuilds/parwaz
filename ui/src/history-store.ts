// Task history store — the last 100 tasks, persisted in localStorage.
//
// This is the shared history API for every surface (main window, command
// bar, onboarding demo, History view). It deliberately reads/writes the
// SAME key store.ts already uses ('parwaz.history.v1') so existing saved
// history carries over; entries written by older builds are normalized on
// read (see normalizeStatus). store.ts loadHistory/saveHistory remain for
// the current main view until the coordinator swaps it to this module —
// both write the same key, so nothing is lost either way. One visible
// difference until that swap: an entry saved here has status 'simulated'
// (etc.), which the old main-view row renders with a hold dot and the meta
// text "simulated · simulated". Harmless, and it disappears once the main
// view uses views/history.ts.
//
// Status model: the three terminal outcomes are 'simulated' (preview /
// dry-run, nothing was clicked), 'real' (the engine actually acted) and
// 'failed'. 'running' and 'stopped' cover the in-between states so a task
// can be recorded the moment it starts and finished in place.

import { HISTORY_LIMIT, type Mode } from './store';

export type TaskStatus = 'running' | 'simulated' | 'real' | 'failed' | 'stopped';

export interface HistoryEntry {
  id: string;
  text: string;
  mode: Mode;
  status: TaskStatus;
  /** Epoch ms when the task started. */
  startedAt: number;
  /** Epoch ms when the task reached a terminal status, if it has. */
  finishedAt?: number;
  /** Step lines shown while the task ran, oldest first. */
  steps: string[];
  /** Background-mode target app name, when the task had one. */
  targetApp?: string;
}

export interface NewHistoryEntry {
  text: string;
  mode: Mode;
  status?: TaskStatus;
  steps?: string[];
  targetApp?: string;
  startedAt?: number;
}

export const HISTORY_KEY = 'parwaz.history.v1';
export { HISTORY_LIMIT };

const CHANGE_EVENT = 'parwaz:history-changed';
const MODES: Mode[] = ['dry-run', 'background', 'drive', 'guide'];

// In-memory fallback for environments without localStorage (tests, blocked
// storage). History then lasts for the session only — never throws.
let memoryFallback: HistoryEntry[] | null = null;

function readRaw(): unknown {
  try {
    const raw = localStorage.getItem(HISTORY_KEY);
    return raw ? (JSON.parse(raw) as unknown) : null;
  } catch {
    return memoryFallback;
  }
}

function writeAll(entries: HistoryEntry[]): void {
  const capped = entries.slice(0, HISTORY_LIMIT);
  try {
    localStorage.setItem(HISTORY_KEY, JSON.stringify(capped));
    memoryFallback = null;
  } catch {
    memoryFallback = capped;
  }
  if (typeof window !== 'undefined') {
    window.dispatchEvent(new CustomEvent(CHANGE_EVENT));
  }
}

/**
 * Map any stored status to the current model. Legacy values come from
 * store.ts-era entries: 'done' always meant a finished SIMULATION in the
 * preview build (nothing real ever ran), so it becomes 'simulated' —
 * claiming 'real' would be a lie. Unknown values become 'failed' rather
 * than being silently dropped with the whole entry.
 */
function normalizeStatus(value: unknown): TaskStatus {
  switch (value) {
    case 'running':
    case 'simulated':
    case 'real':
    case 'failed':
    case 'stopped':
      return value;
    case 'done':
      return 'simulated';
    default:
      return 'failed';
  }
}

function normalizeEntry(raw: unknown): HistoryEntry | null {
  if (!raw || typeof raw !== 'object') return null;
  const r = raw as Record<string, unknown>;
  if (typeof r.text !== 'string' || !r.text.trim()) return null;
  const startedAt = typeof r.startedAt === 'number' && Number.isFinite(r.startedAt)
    ? r.startedAt
    : Date.now();
  const entry: HistoryEntry = {
    id: typeof r.id === 'string' && r.id ? r.id : `${startedAt}-${Math.random().toString(36).slice(2, 8)}`,
    text: r.text,
    mode: MODES.includes(r.mode as Mode) ? (r.mode as Mode) : 'dry-run',
    status: normalizeStatus(r.status),
    startedAt,
    steps: Array.isArray(r.steps) ? r.steps.filter((s): s is string => typeof s === 'string') : [],
  };
  if (typeof r.finishedAt === 'number' && Number.isFinite(r.finishedAt)) {
    entry.finishedAt = r.finishedAt;
  }
  if (typeof r.targetApp === 'string' && r.targetApp) entry.targetApp = r.targetApp;
  return entry;
}

/** All saved tasks, newest first, at most HISTORY_LIMIT (100). */
export function listHistory(): HistoryEntry[] {
  const raw = readRaw();
  if (!Array.isArray(raw)) return [];
  return raw
    .map(normalizeEntry)
    .filter((e): e is HistoryEntry => e !== null)
    .sort((a, b) => b.startedAt - a.startedAt)
    .slice(0, HISTORY_LIMIT);
}

/**
 * Record a task at the head of history and return the stored entry.
 * Call this when the task STARTS (status 'running') and finish it with
 * updateHistory, or once at the end with a terminal status.
 */
export function addHistory(input: NewHistoryEntry): HistoryEntry {
  const entry: HistoryEntry = {
    id: `${Date.now()}-${Math.random().toString(36).slice(2, 8)}`,
    text: input.text.trim(),
    mode: input.mode,
    status: input.status ?? 'running',
    startedAt: input.startedAt ?? Date.now(),
    steps: input.steps ? [...input.steps] : [],
  };
  if (input.targetApp) entry.targetApp = input.targetApp;
  if (entry.status !== 'running') entry.finishedAt = Date.now();
  writeAll([entry, ...listHistory()]);
  return entry;
}

/** Patch one entry in place (status, steps, finishedAt, ...). No-op if gone. */
export function updateHistory(
  id: string,
  patch: Partial<Omit<HistoryEntry, 'id'>>,
): HistoryEntry | null {
  const entries = listHistory();
  const index = entries.findIndex((e) => e.id === id);
  const current = entries[index];
  if (index < 0 || !current) return null;
  const next: HistoryEntry = { ...current, ...patch, id: current.id };
  if (next.status !== 'running' && next.finishedAt === undefined) {
    next.finishedAt = Date.now();
  }
  entries[index] = next;
  writeAll(entries);
  return next;
}

/** Remove one entry. Returns true if it existed. */
export function removeHistory(id: string): boolean {
  const entries = listHistory();
  const next = entries.filter((e) => e.id !== id);
  if (next.length === entries.length) return false;
  writeAll(next);
  return true;
}

/**
 * Clear history. By default a task that is still running is kept, so
 * clearing mid-task cannot orphan its updateHistory call; pass
 * { keepRunning: false } to wipe everything.
 */
export function clearHistory(opts: { keepRunning?: boolean } = {}): void {
  const keep = opts.keepRunning === false
    ? []
    : listHistory().filter((e) => e.status === 'running');
  writeAll(keep);
}

/**
 * Subscribe to history changes from this window (custom event) and other
 * windows (storage event). Returns an unsubscribe function.
 */
export function onHistoryChange(cb: () => void): () => void {
  if (typeof window === 'undefined') return () => undefined;
  const onStorage = (e: StorageEvent): void => {
    if (e.key === HISTORY_KEY) cb();
  };
  window.addEventListener(CHANGE_EVENT, cb);
  window.addEventListener('storage', onStorage);
  return () => {
    window.removeEventListener(CHANGE_EVENT, cb);
    window.removeEventListener('storage', onStorage);
  };
}
