// Session bridge between the web UI and the Tauri shell.
//
// Real session (all-phases integration): task submit goes through
// session.ts -> invoke('start_task', {text, source, mode, taskId,
// targetApp, driveConsent}); progress returns on the Tauri event
// 'parwaz://session' (PHASE1-CONTRACT.md §4). Fast commands
// (open/search/minimize) run instantly in the host; bigger tasks use the
// configured AI provider and need a saved key + screen-share consent.
// TaskRunner below is ONLY a clearly-labelled fallback simulation, used
// when there is no host (browser preview) or the host does not register
// start_task yet — never to mask a real host error.
//
// HOST COMMANDS contract (src-tauri, Rust lane registers):
//   show_window {label} / hide_window {label} / toggle_command_bar /
//   open_settings {tab} / activate_command_bar {source?} /
//   set_buddy_active {active, source}            — existing (Lane B)
//   start_task {text, source, mode, taskId, targetApp, driveConsent}
//   stop_task {} / set_mode {mode}
//   consent_answer {requestId, accepted, decision, providerId,
//                   approvedProviderIds, alwaysAllowProviderIds}
//   confirmation_answer {confirmId, approved, reason}
//   set_api_key {provider, key} / has_api_key {provider} -> bool /
//   delete_api_key {provider} / list_api_key_status {} -> {id: bool}
//   get_settings {} -> Settings / save_settings {settings} -> Settings
//   test_provider_connection {provider, model} -> {ok, message, ...}
//   list_windows {} -> [{id, title, appName, pid?}]
//   transcribe_audio {audioBase64, mime} -> string | {text}
//   Live mode 0.1.3 (ui/LIVE-CONTRACT.md, client in live.ts):
//   start_live_session {source, provider, model, micDeviceId}
//     provider 'gemini-live'|'openai-realtime'; model/micDeviceId null
//     = provider default model / system default mic -> LiveState
//   stop_live_session {source} -> LiveState
//   get_live_state {} -> LiveState {active, phase, provider, model,
//     sessionId, micDeviceId, startedAtMs}
//   list_mic_devices {} -> [{id, label, isDefault}]
//   set_live_mic_device {deviceId}   (null = system default)
// HOST EVENTS: 'parwaz://session' (SessionEvent DTO, see session.ts),
//   'parwaz://buddy-activated'/'-deactivated'/'-active-changed',
//   'parwaz://buddy-pointer', 'parwaz://activated',
//   'parwaz://live' {kind:'state'|'transcript'|'say'|'action'|'error'|
//     'stopped', phase?, ...} (live.ts LiveEventUi). Live lifecycle is
//     also logged with source 'live' via 'parwaz://log' / get_logs.

import type { Mode } from './store';

/** True while task execution is simulated (Phase 0). UI labels rely on it. */
export const APP_VERSION = '0.1.3';

/** True only in the browser preview (no Tauri host): tasks simulate. */
export const IS_PREVIEW = typeof window === 'undefined' || !('__TAURI__' in window);

interface TauriGlobal {
  core?: { invoke: (cmd: string, args?: Record<string, unknown>) => Promise<unknown> };
  event?: {
    listen: (
      event: string,
      handler: (e: { payload: unknown }) => void,
    ) => Promise<() => void>;
  };
}

function tauri(): TauriGlobal | undefined {
  return (window as unknown as { __TAURI__?: TauriGlobal }).__TAURI__;
}

export const inTauri = (): boolean => Boolean(tauri()?.core);

/** Invoke a host command. Resolves false only if the host rejected it
 *  (e.g. command not registered yet) so callers can fall back. */
export async function invoke(cmd: string, args?: Record<string, unknown>): Promise<boolean> {
  const t = tauri();
  if (t?.core) {
    try {
      await t.core.invoke(cmd, args);
      return true;
    } catch (e) {
      console.warn('[parwaz] invoke failed', cmd, e);
      return false;
    }
  }
  console.info('[parwaz] (browser preview) would invoke', cmd, args ?? {});
  return true;
}

/** Result of a host call that needs its payload / error, not just ok. */
export interface InvokeResult<T = unknown> {
  ok: boolean;
  value?: T;
  /** True when there is no host, or the host has no such command yet. */
  missing: boolean;
  error?: string;
}

const MISSING_RE = /not found|unknown command|not registered|no such command/i;

/**
 * Invoke and keep the payload + error. Unlike invoke(), the browser
 * preview reports ok:false/missing:true (it never fakes a host result),
 * so callers can fall back honestly (labelled simulation, session-only
 * key, local settings) instead of claiming success.
 */
export async function invokeRaw<T = unknown>(
  cmd: string,
  args?: Record<string, unknown>,
): Promise<InvokeResult<T>> {
  const t = tauri();
  if (!t?.core) return { ok: false, missing: true, error: 'No Parwaz host (browser preview).' };
  try {
    const value = (await t.core.invoke(cmd, args)) as T;
    return { ok: true, missing: false, value };
  } catch (e) {
    const error = e instanceof Error ? e.message : String(e);
    console.warn('[parwaz] invoke failed', cmd, e);
    return { ok: false, missing: MISSING_RE.test(error), error };
  }
}

/** Listen to a Tauri event. Resolves null when the event API is absent. */
export async function listenTauri(
  event: string,
  handler: (payload: unknown) => void,
): Promise<(() => void) | null> {
  const api = tauri()?.event;
  if (!api?.listen) return null;
  try {
    return await api.listen(event, (e) => handler(e.payload));
  } catch (e) {
    console.warn('[parwaz] listen failed', event, e);
    return null;
  }
}

export const showWindow = (label: string): Promise<boolean> => invoke('show_window', { label });
export const hideWindow = (label: string): Promise<boolean> => invoke('hide_window', { label });
export const toggleCommandBar = (): Promise<boolean> => invoke('toggle_command_bar');
export const openSettings = (tab?: string): Promise<boolean> => invoke('open_settings', { tab: tab ?? null });

/**
 * Activate (never toggle-off) the command bar: show + focus + ready state.
 * This is what clicking Parwaz / the Command bar button must feel like —
 * instant. Falls back to the existing show_window until the host registers
 * activate_command_bar (see contract above).
 */
export async function activateCommandBar(): Promise<void> {
  const ok = await invoke('activate_command_bar');
  if (!ok) await showWindow('command-bar');
}

export type StepKind = 'thinking' | 'step' | 'say' | 'done' | 'stopped' | 'error';
export interface StepEvent { kind: StepKind; text: string }

const PLANS: Record<string, string[]> = {
  scroll: ['Look at the current window', 'Scroll down', 'Check the new position'],
  open: ['Find the app', 'Open it', 'Wait for the window'],
  find: ['Scan the screen', 'Locate the target', 'Point at it'],
  default: ['Look at the screen', 'Plan the steps', 'Act on the target', 'Verify the result'],
};

function planFor(text: string): string[] {
  const t = text.toLowerCase();
  if (t.includes('scroll')) return PLANS.scroll ?? [];
  if (t.includes('open') || t.includes('launch')) return PLANS.open ?? [];
  if (t.includes('find') || t.includes('where')) return PLANS.find ?? [];
  return PLANS.default ?? [];
}

export class TaskRunner {
  private cancelled = false;

  stop(): void { this.cancelled = true; }

  /** Interruptible wait: resolves within ~40ms of stop() so Stop/Esc feel
   *  instant instead of waiting out the current simulated step. */
  private async wait(ms: number): Promise<void> {
    const end = Date.now() + ms;
    while (!this.cancelled && Date.now() < end) {
      await new Promise((r) => setTimeout(r, Math.min(40, end - Date.now())));
    }
  }

  /**
   * Fallback simulation: emits labelled step events on a timer.
   * First event fires synchronously on call — Enter must produce visible
   * feedback in the same frame, never after a dead delay. Steps then tick
   * fast (~450ms) so the preview feels responsive, not theatrical.
   */
  async run(text: string, mode: Mode, onStep: (e: StepEvent) => void): Promise<'done' | 'stopped'> {
    this.cancelled = false;
    console.info('[parwaz] simulated session start', { text, mode });
    onStep({ kind: 'thinking', text: `Simulating: ${text}` });
    await this.wait(350);
    const steps = planFor(text);
    for (const [i, step] of steps.entries()) {
      if (this.cancelled) return this.finishStopped(onStep);
      const label = mode === 'dry-run'
        ? `Would: ${step.charAt(0).toLowerCase()}${step.slice(1)}`
        : step;
      onStep({ kind: 'step', text: `Simulated step ${i + 1} of ${steps.length} — ${label}` });
      console.info('[parwaz] simulated step', label);
      await this.wait(450);
    }
    if (this.cancelled) return this.finishStopped(onStep);
    onStep({
      kind: 'done',
      text: 'Simulation complete — nothing was clicked or opened. This was only a preview.',
    });
    console.info('[parwaz] simulated session done');
    return 'done';
  }

  private finishStopped(onStep: (e: StepEvent) => void): 'stopped' {
    onStep({ kind: 'stopped', text: 'Simulation stopped. Nothing was clicked.' });
    console.info('[parwaz] simulated session stopped');
    return 'stopped';
  }
}
