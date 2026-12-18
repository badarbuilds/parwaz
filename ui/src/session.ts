// Real task session wiring (all-phases integration, Lane M).
//
// Submit: invoke('start_task', { text, source, mode, taskId, targetApp,
// driveConsent }) — source is 'typed' | 'voice' | 'fast-path'. The host
// runs fast commands (open/search/minimize/focus) instantly itself;
// anything bigger goes to the brain with the configured provider, which
// needs a saved API key and the user's screen-share consent (cards).
//
// Progress: Tauri event 'parwaz://session' carrying the SessionEvent DTO
// from PHASE1-CONTRACT.md §1/§4. The parser below tolerates the three
// serde shapes ({type:'Step',...}, {Step:{...}}, {kind:'step',...}) and
// camelCase or snake_case fields, so the Rust DTO has slack; the field
// names in SessionEventUi are the ones the UI renders.
//
// Fallback honesty: if there is no host (browser preview) or start_task
// is not registered yet, submitTask reports 'missing' and the caller may
// run bridge.TaskRunner as a CLEARLY LABELLED simulation. A real host
// error (no key, consent refused, ...) is reported as 'error' and is
// never masked by a simulation.
import { inTauri, invokeRaw, listenTauri } from './bridge';
import type { Mode } from './store';

export const SESSION_EVENT = 'parwaz://session';
/** Accepted alias if the host emits this name instead (deduplicated). */
export const SESSION_EVENT_ALIAS = 'parwaz://session-event';

export type TaskSource = 'typed' | 'voice' | 'fast-path';

export interface StartTaskInput {
  text: string;
  source: TaskSource;
  mode: Mode;
  /** Background-mode target app name; null/undefined = foreground. */
  targetApp?: string | null;
  /** Per-task Drive consent (never persisted). Default false. */
  driveConsent?: boolean;
  taskId?: string;
}

export type SubmitOutcome =
  | { status: 'started'; taskId: string }
  | { status: 'missing'; taskId: string; error: string }
  | { status: 'error'; taskId: string; error: string };

export const newTaskId = (): string =>
  `task-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;

export async function submitTask(input: StartTaskInput): Promise<SubmitOutcome> {
  const taskId = input.taskId ?? newTaskId();
  const r = await invokeRaw('start_task', {
    text: input.text,
    source: input.source,
    mode: input.mode,
    taskId,
    targetApp: input.targetApp ?? null,
    driveConsent: input.driveConsent === true,
  });
  if (r.ok) return { status: 'started', taskId };
  return {
    status: r.missing ? 'missing' : 'error',
    taskId,
    error: r.error ?? 'Parwaz could not start that task.',
  };
}

export async function stopTask(): Promise<boolean> {
  const r = await invokeRaw('stop_task');
  return r.ok;
}

export async function setHostMode(mode: Mode): Promise<void> {
  await invokeRaw('set_mode', { mode });
}

/** Transcribe recorded audio via the host/brain STT route. */
export async function transcribeAudio(
  audioBase64: string,
  mime: string,
): Promise<{ ok: boolean; text?: string; missing: boolean; error?: string }> {
  const r = await invokeRaw<unknown>('transcribe_audio', { audioBase64, mime });
  if (!r.ok) return { ok: false, missing: r.missing, error: r.error };
  const v = r.value;
  const text = typeof v === 'string'
    ? v
    : v && typeof v === 'object'
      ? String((v as Record<string, unknown>).text
        ?? (v as Record<string, unknown>).transcript ?? '')
      : '';
  return text.trim()
    ? { ok: true, text: text.trim(), missing: false }
    : { ok: false, missing: false, error: 'No speech was recognised.' };
}

/* ── Session events ─────────────────────────────────────────────────── */

export type SessionEventUi =
  | { kind: 'status'; state: string; taskId?: string; reason?: string }
  | { kind: 'log'; level: string; message: string }
  | { kind: 'consent-request'; requestId: string; consentKind: string; summary: string }
  | { kind: 'confirmation-request'; confirmId: string; summary: string; countdownS: number }
  | { kind: 'say'; text: string }
  | { kind: 'label'; label: string; detail?: string }
  | { kind: 'step'; taskId?: string; text: string }
  | { kind: 'buddy-target'; label: string; point?: [number, number] }
  | { kind: 'brain-ready'; provider?: string; stt?: string; verified: boolean }
  | { kind: 'task-done'; taskId?: string; summary: string }
  | { kind: 'task-failed'; taskId?: string; reason: string };

type Raw = Record<string, unknown>;

function str(r: Raw, ...keys: string[]): string {
  for (const k of keys) {
    const v = r[k];
    if (typeof v === 'string' && v) return v;
    if (typeof v === 'number' && Number.isFinite(v)) return String(v);
  }
  return '';
}

/** Normalize any SessionEvent DTO shape into SessionEventUi (or null). */
export function parseSessionEvent(payload: unknown): SessionEventUi | null {
  if (!payload || typeof payload !== 'object') return null;
  let r = payload as Raw;
  let type = str(r, 'type', 'kind', 'event');
  if (!type) {
    // Externally-tagged serde: { Step: { task_id, text } }
    const keys = Object.keys(r);
    if (keys.length === 1 && r[keys[0] as string] && typeof r[keys[0] as string] === 'object') {
      type = keys[0] as string;
      r = r[type] as Raw;
    }
  }
  const t = type.replace(/[-_\s]/g, '').toLowerCase();
  switch (t) {
    case 'status': {
      const stateRaw = r.state;
      const state = typeof stateRaw === 'string'
        ? stateRaw
        : stateRaw && typeof stateRaw === 'object'
          ? Object.keys(stateRaw as Raw)[0] ?? ''
          : str(r, 'state');
      const inner = stateRaw && typeof stateRaw === 'object'
        ? ((stateRaw as Raw)[state] as Raw | undefined) ?? {}
        : r;
      return {
        kind: 'status',
        state: state.toLowerCase(),
        taskId: str(inner, 'taskId', 'task_id') || str(r, 'taskId', 'task_id') || undefined,
        reason: str(inner, 'reason') || str(r, 'reason') || undefined,
      };
    }
    case 'logline':
    case 'log':
      return { kind: 'log', level: str(r, 'level') || 'info', message: str(r, 'message', 'text') };
    case 'consentrequest':
      return {
        kind: 'consent-request',
        requestId: str(r, 'requestId', 'request_id'),
        consentKind: str(r, 'kind', 'consentKind', 'consent_kind'),
        summary: str(r, 'summary', 'text'),
      };
    case 'confirmationrequest':
      return {
        kind: 'confirmation-request',
        confirmId: str(r, 'confirmId', 'confirm_id', 'requestId', 'request_id'),
        summary: str(r, 'summary', 'text', 'action'),
        countdownS: Number(r.countdownS ?? r.countdown_s ?? r.countdown ?? 30) || 30,
      };
    case 'say':
      return { kind: 'say', text: str(r, 'text', 'message') };
    case 'label':
      return { kind: 'label', label: str(r, 'label', 'text'), detail: str(r, 'detail') || undefined };
    case 'step':
      return { kind: 'step', taskId: str(r, 'taskId', 'task_id') || undefined, text: str(r, 'text', 'message') };
    case 'buddytarget': {
      const p = r.point;
      const point = Array.isArray(p) && p.length === 2
        ? [Number(p[0]), Number(p[1])] as [number, number]
        : undefined;
      return { kind: 'buddy-target', label: str(r, 'label', 'text'), point };
    }
    case 'brainready':
      return {
        kind: 'brain-ready',
        provider: str(r, 'provider') || undefined,
        stt: str(r, 'stt') || undefined,
        verified: r.verified === true,
      };
    case 'taskdone':
    case 'done':
      return { kind: 'task-done', taskId: str(r, 'taskId', 'task_id') || undefined, summary: str(r, 'summary', 'text') };
    case 'taskfailed':
    case 'failed':
      return { kind: 'task-failed', taskId: str(r, 'taskId', 'task_id') || undefined, reason: str(r, 'reason', 'summary', 'text') };
    default:
      return null;
  }
}

/**
 * Subscribe to host session events. Returns an unsubscribe function
 * (no-op in the browser preview). Consent/confirmation requests are
 * included; the caller shows the cards (see views/cards.ts) — answers go
 * back via consent_answer / confirmation_answer invokes from the cards.
 */
export function installSessionListener(
  handler: (e: SessionEventUi) => void,
): () => void {
  if (!inTauri()) return () => undefined;
  let lastKey = '';
  let lastAt = 0;
  const onPayload = (payload: unknown): void => {
    const ev = parseSessionEvent(payload);
    if (!ev) return;
    // Dedupe if the host ever emits both event names for one event.
    const key = JSON.stringify(ev);
    const now = Date.now();
    if (key === lastKey && now - lastAt < 600) return;
    lastKey = key;
    lastAt = now;
    handler(ev);
  };
  const unlisteners: Promise<(() => void) | null>[] = [
    listenTauri(SESSION_EVENT, onPayload),
    listenTauri(SESSION_EVENT_ALIAS, onPayload),
  ];
  return () => {
    for (const p of unlisteners) void p.then((un) => un?.());
  };
}
