// Live mode client (0.1.3, Lane D — UI). Live is a continuous voice +
// screen session with one chosen company: click the buddy to start,
// click it again (or press Esc twice) to stop. No big window ever opens;
// typed input stays on right-click / Ctrl+Space.
//
// The exact host contract is ui/LIVE-CONTRACT.md. In short:
//   commands  start_live_session {source, provider, model, micDeviceId}
//             stop_live_session {source}
//             get_live_state {}
//             list_mic_devices {}
//             set_live_mic_device {deviceId}
//   event     'parwaz://live'  {kind, phase?, ...}   (see LiveEventUi)
//   logs      host writes lifecycle entries with source 'live' through
//             the existing log store ('parwaz://log' / get_logs).
//
// Honesty: this module never fakes a host result. In the browser preview
// (no Tauri host) callers may run a clearly labelled simulation; in the
// installed app a missing command is reported as "not available in this
// build yet", never as a working Live session.
import { invokeRaw, listenTauri } from './bridge';
import type { LiveProviderId, Settings } from './store';

export type { LiveProviderId };

export const LIVE_EVENT = 'parwaz://live';
/** Window CustomEvent mirror of LIVE_EVENT (same payload), for surfaces
 *  in the same window and for the labelled browser-preview simulation. */
export const LIVE_WINDOW_EVENT = 'parwaz:live';
/** Window CustomEvent {active, source} on every Live on/off change. */
export const LIVE_ACTIVE_WINDOW_EVENT = 'parwaz:live-active';

export interface LiveProvider {
  id: LiveProviderId;
  /** Product name shown in Settings. */
  label: string;
  /** Company that receives the voice + screen stream. */
  company: string;
  /** Existing API-key provider id (Model tab / Credential Manager). */
  keyProviderId: string;
  keyProviderLabel: string;
  note: string;
}

export const LIVE_PROVIDERS: LiveProvider[] = [
  {
    id: 'gemini-live',
    label: 'Gemini Live',
    company: 'Google',
    keyProviderId: 'gemini',
    keyProviderLabel: 'Google Gemini',
    note: 'Recommended. Uses your Gemini key from the Model tab.',
  },
  {
    id: 'openai-realtime',
    label: 'OpenAI Realtime',
    company: 'OpenAI',
    keyProviderId: 'openai',
    keyProviderLabel: 'OpenAI',
    note: 'Uses your OpenAI key from the Model tab. Paid usage.',
  },
];

export const DEFAULT_LIVE_PROVIDER: LiveProviderId = 'gemini-live';

export function liveProvider(id: string | undefined): LiveProvider {
  return LIVE_PROVIDERS.find((p) => p.id === id) ?? LIVE_PROVIDERS[0] as LiveProvider;
}

/** What the buddy is doing right now while Live is on (plus off/error). */
export type LivePhase =
  | 'off' | 'connecting' | 'listening' | 'thinking' | 'acting'
  | 'speaking' | 'waiting' | 'error' | 'stopped';

export const LIVE_PHASE_LABEL: Record<LivePhase, string> = {
  off: 'Live off',
  connecting: 'Live · Connecting',
  listening: 'Live · Listening',
  thinking: 'Live · Thinking',
  acting: 'Live · Acting',
  speaking: 'Live · Speaking',
  waiting: 'Live · Waiting for you',
  error: 'Live · Something went wrong',
  stopped: 'Live · Stopped',
};

export function isLivePhase(v: unknown): v is LivePhase {
  return v === 'off' || v === 'connecting' || v === 'listening'
    || v === 'thinking' || v === 'acting' || v === 'speaking'
    || v === 'waiting' || v === 'error' || v === 'stopped';
}

/** Phases in which the session is up (streaming / able to hear you). */
export function isLiveActivePhase(phase: LivePhase): boolean {
  return phase === 'connecting' || phase === 'listening' || phase === 'thinking'
    || phase === 'acting' || phase === 'speaking' || phase === 'waiting';
}

export interface LiveState {
  active: boolean;
  phase: LivePhase;
  provider?: LiveProviderId;
  /** Model actually in use; null/undefined = provider default. */
  model?: string | null;
  sessionId?: string;
  micDeviceId?: string | null;
  startedAtMs?: number;
}

export type LiveEventUi =
  | { kind: 'state'; phase: LivePhase; provider?: LiveProviderId; model?: string | null;
      sessionId?: string; label?: string }
  | { kind: 'transcript'; role: 'user' | 'assistant'; text: string; final: boolean }
  | { kind: 'say'; text: string }
  | { kind: 'action'; label: string; detail?: string }
  | { kind: 'error'; message: string; code?: string }
  | { kind: 'stopped'; reason: string; message?: string };

type Raw = Record<string, unknown>;

function str(r: Raw, ...keys: string[]): string {
  for (const k of keys) {
    const v = r[k];
    if (typeof v === 'string' && v) return v;
    if (typeof v === 'number' && Number.isFinite(v)) return String(v);
  }
  return '';
}

/** Normalize a host 'parwaz://live' payload (camelCase or snake_case,
 *  {kind:...} or {type:...}) into LiveEventUi, or null if unusable. */
export function normalizeLiveEvent(raw: unknown): LiveEventUi | null {
  if (!raw || typeof raw !== 'object') return null;
  const r = raw as Raw;
  const kind = str(r, 'kind', 'type').toLowerCase().replace(/_/g, '-');
  const providerRaw = str(r, 'provider', 'providerId', 'provider_id');
  const provider = LIVE_PROVIDERS.some((p) => p.id === providerRaw)
    ? (providerRaw as LiveProviderId) : undefined;
  const modelRaw = r.model;
  const model = typeof modelRaw === 'string' && modelRaw ? modelRaw : null;
  const sessionId = str(r, 'sessionId', 'session_id') || undefined;

  switch (kind) {
    case 'state':
    case 'phase':
    case 'status': {
      const phaseRaw = str(r, 'phase', 'state', 'status').toLowerCase();
      if (!isLivePhase(phaseRaw)) return null;
      return {
        kind: 'state', phase: phaseRaw, provider, model, sessionId,
        label: str(r, 'label', 'message') || undefined,
      };
    }
    case 'transcript': {
      const text = str(r, 'text', 'transcript');
      if (!text) return null;
      return {
        kind: 'transcript',
        role: str(r, 'role', 'speaker') === 'assistant' ? 'assistant' : 'user',
        text,
        final: r.final !== false,
      };
    }
    case 'say': {
      const text = str(r, 'text', 'message');
      return text ? { kind: 'say', text } : null;
    }
    case 'action':
    case 'step': {
      const label = str(r, 'label', 'text', 'message');
      return label
        ? { kind: 'action', label, detail: str(r, 'detail') || undefined }
        : null;
    }
    case 'error': {
      return {
        kind: 'error',
        message: str(r, 'message', 'error', 'reason')
          || 'Live ran into a problem. Click the buddy to try again, or right-click to type.',
        code: str(r, 'code') || undefined,
      };
    }
    case 'stopped':
    case 'stop': {
      return {
        kind: 'stopped',
        reason: str(r, 'reason', 'source') || 'host',
        message: str(r, 'message') || undefined,
      };
    }
    default:
      return null;
  }
}

function normalizeLiveState(raw: unknown): LiveState | null {
  if (!raw || typeof raw !== 'object') return null;
  const r = raw as Raw;
  const phaseRaw = str(r, 'phase', 'state', 'status').toLowerCase();
  const phase: LivePhase = isLivePhase(phaseRaw) ? phaseRaw : 'off';
  const providerRaw = str(r, 'provider', 'providerId', 'provider_id');
  return {
    active: r.active === true || isLiveActivePhase(phase),
    phase,
    provider: LIVE_PROVIDERS.some((p) => p.id === providerRaw)
      ? (providerRaw as LiveProviderId) : undefined,
    model: typeof r.model === 'string' && r.model ? r.model : null,
    sessionId: str(r, 'sessionId', 'session_id') || undefined,
    micDeviceId: str(r, 'micDeviceId', 'mic_device_id', 'deviceId') || null,
    startedAtMs: typeof r.startedAtMs === 'number' ? r.startedAtMs
      : typeof r.started_at_ms === 'number' ? r.started_at_ms : undefined,
  };
}

export interface LiveCommandResult {
  ok: boolean;
  /** True when there is no host, or the host has no such command yet. */
  missing: boolean;
  error?: string;
  state?: LiveState;
}

/** The Live choices a start request is built from (Settings snapshot). */
export function liveStartArgs(settings: Settings, source: string): {
  source: string;
  provider: LiveProviderId;
  model: string | null;
  micDeviceId: string | null;
} {
  const provider = liveProvider(settings.liveProvider).id;
  const model = (settings.liveModels[provider] ?? '').trim();
  return {
    source,
    provider,
    model: model || null, // null = host uses the provider default model
    micDeviceId: settings.liveMicDeviceId.trim() || null, // null = system default mic
  };
}

export async function startLiveSession(
  settings: Settings,
  source: string,
): Promise<LiveCommandResult> {
  const r = await invokeRaw<unknown>('start_live_session', { ...liveStartArgs(settings, source) });
  return {
    ok: r.ok,
    missing: r.missing,
    error: r.error,
    state: r.ok ? normalizeLiveState(r.value) ?? undefined : undefined,
  };
}

export async function stopLiveSession(source: string): Promise<LiveCommandResult> {
  const r = await invokeRaw<unknown>('stop_live_session', { source });
  return {
    ok: r.ok,
    missing: r.missing,
    error: r.error,
    state: r.ok ? normalizeLiveState(r.value) ?? undefined : undefined,
  };
}

export async function getLiveState(): Promise<LiveCommandResult> {
  const r = await invokeRaw<unknown>('get_live_state');
  return {
    ok: r.ok,
    missing: r.missing,
    error: r.error,
    state: r.ok ? normalizeLiveState(r.value) ?? undefined : undefined,
  };
}

export interface MicDevice {
  id: string;
  label: string;
  isDefault: boolean;
}

/** Microphone list from the host. Missing/failed is reported, not faked:
 *  the picker then offers only "System default microphone". */
export async function listMicDevices(): Promise<{
  ok: boolean; missing: boolean; error?: string; devices: MicDevice[];
}> {
  const r = await invokeRaw<unknown>('list_mic_devices');
  if (!r.ok) return { ok: false, missing: r.missing, error: r.error, devices: [] };
  const rows = Array.isArray(r.value)
    ? r.value
    : (r.value && typeof r.value === 'object'
      && Array.isArray((r.value as Raw).devices)
      ? (r.value as Raw).devices as unknown[] : []);
  const devices: MicDevice[] = [];
  for (const row of rows) {
    if (!row || typeof row !== 'object') continue;
    const d = row as Raw;
    const id = str(d, 'id', 'deviceId', 'device_id');
    if (!id) continue;
    devices.push({
      id,
      label: str(d, 'label', 'name') || 'Microphone',
      isDefault: d.isDefault === true || d.is_default === true || d.default === true,
    });
  }
  return { ok: true, missing: false, devices };
}

/** Tell the host which mic Live should use (null = system default).
 *  The choice is also persisted in Settings, so a missing command only
 *  means "applies when the host supports it", never a lost choice. */
export async function setLiveMicDevice(deviceId: string | null): Promise<LiveCommandResult> {
  const r = await invokeRaw<unknown>('set_live_mic_device', { deviceId });
  return { ok: r.ok, missing: r.missing, error: r.error };
}

/**
 * Listen for Live events from the host ('parwaz://live') and from this
 * window (LIVE_WINDOW_EVENT, used by the labelled preview simulation).
 * Returns a cleanup function.
 */
export function installLiveListener(handler: (e: LiveEventUi) => void): () => void {
  let disposed = false;
  let unlisten: (() => void) | null = null;
  void listenTauri(LIVE_EVENT, (raw) => {
    if (disposed) return;
    const e = normalizeLiveEvent(raw);
    if (e) handler(e);
  }).then((off) => {
    if (disposed) { off?.(); return; }
    unlisten = off;
  });
  const onWindow = (ev: Event): void => {
    const e = normalizeLiveEvent((ev as CustomEvent<unknown>).detail);
    if (e) handler(e);
  };
  window.addEventListener(LIVE_WINDOW_EVENT, onWindow);
  return () => {
    disposed = true;
    unlisten?.();
    window.removeEventListener(LIVE_WINDOW_EVENT, onWindow);
  };
}

/** Plain-English privacy copy, shared by Settings and onboarding so the
 *  promise is worded identically everywhere. `company` is Google/OpenAI. */
export function livePrivacyLines(company: string): { title: string; text: string }[] {
  return [
    {
      title: 'What streams, and to whom.',
      text: `While Live is on, your voice and your screen stream to ${company} so Parwaz can hear you, see what you see, talk back and act. Nothing streams while Live is off.`,
    },
    {
      title: 'Password fields are never read.',
      text: 'Parwaz never reads or sends what you type into a password field, in Live mode or any other mode.',
    },
    {
      title: 'You stop it.',
      text: 'Click the buddy again, or press Esc twice, and Live stops at once. Right-click the buddy or press Ctrl+Space any time to type instead.',
    },
  ];
}
