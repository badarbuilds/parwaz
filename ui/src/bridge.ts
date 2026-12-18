// Session bridge between the web UI and the Tauri shell.
//
// Phase 0 status (honest stub): window show/hide commands are REAL (they call
// the Rust shell when running inside Tauri). Task execution is a local stub
// that walks through plausible steps and logs them — no brain, no screen
// capture, no clicking yet. Phase 1 replaces runTask() with an invoke() to
// the session thread (freefall core Client) and streams BrainEvents back via
// Tauri events; the StepEvent shape below is the contract the UI renders.

import type { Mode } from './store';

interface TauriGlobal {
  core?: { invoke: (cmd: string, args?: Record<string, unknown>) => Promise<unknown> };
}

function tauri(): TauriGlobal | undefined {
  return (window as unknown as { __TAURI__?: TauriGlobal }).__TAURI__;
}

export const inTauri = (): boolean => Boolean(tauri()?.core);

export async function invoke(cmd: string, args?: Record<string, unknown>): Promise<void> {
  const t = tauri();
  if (t?.core) {
    try { await t.core.invoke(cmd, args); } catch (e) { console.warn('[parwaz] invoke failed', cmd, e); }
  } else {
    console.info('[parwaz] (browser preview) would invoke', cmd, args ?? {});
  }
}

export const showWindow = (label: string): Promise<void> => invoke('show_window', { label });
export const hideWindow = (label: string): Promise<void> => invoke('hide_window', { label });
export const toggleCommandBar = (): Promise<void> => invoke('toggle_command_bar');
export const openSettings = (tab?: string): Promise<void> => invoke('open_settings', { tab: tab ?? null });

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

const wait = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));

export class TaskRunner {
  private cancelled = false;

  stop(): void { this.cancelled = true; }

  /** Stub session: emits step events on a timer. See file header. */
  async run(text: string, mode: Mode, onStep: (e: StepEvent) => void): Promise<'done' | 'stopped'> {
    this.cancelled = false;
    console.info('[parwaz] stub session start', { text, mode });
    onStep({ kind: 'thinking', text: 'Thinking' });
    await wait(900);
    const steps = planFor(text);
    for (const [i, step] of steps.entries()) {
      if (this.cancelled) {
        onStep({ kind: 'stopped', text: 'Stopped' });
        console.info('[parwaz] stub session stopped');
        return 'stopped';
      }
      const label = mode === 'dry-run' ? `Would: ${step.charAt(0).toLowerCase()}${step.slice(1)}` : step;
      onStep({ kind: 'step', text: `Step ${i + 1} of ${steps.length} — ${label}` });
      console.info('[parwaz] stub step', label);
      await wait(1100);
    }
    if (this.cancelled) {
      onStep({ kind: 'stopped', text: 'Stopped' });
      return 'stopped';
    }
    onStep({ kind: 'done', text: mode === 'dry-run' ? 'Done — dry run, nothing was clicked.' : 'Done.' });
    console.info('[parwaz] stub session done');
    return 'done';
  }
}
