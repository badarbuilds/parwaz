// Background-mode target picker: choose which open app Parwaz works in.
//
// HOST COMMAND NEEDED (src-tauri/src/lib.rs — not registered yet):
//   list_windows() -> Array<{
//     id: string,          // stable window handle, e.g. HWND as string
//     title: string,       // window title, e.g. "Untitled - Notepad"
//     appName: string,     // owning app, e.g. "Notepad" (or process/exe)
//     pid?: number,
//   }>
//   Only real top-level app windows: no Parwaz's own windows, no shell
//   surfaces. The normalizer below also accepts { windows: [...] } and
//   alias fields (name/process/exe/hwnd) so the host has some slack.
//
// Until that command exists — or in the browser preview — the picker says
// so plainly and falls back to typing the app name by hand. It never
// invents a list of "running apps".
import { icon } from '../icons';
import { esc, h } from './shared';

export interface TargetApp {
  /** Host window id, or `manual:<name>` for a typed-in app. */
  id: string;
  /** Window title (host) or the typed name (manual). */
  title: string;
  /** Owning app / process name. */
  appName: string;
  source: 'host' | 'manual';
  pid?: number;
}

export type TargetListSource = 'host' | 'unavailable';

export const TARGET_STORAGE_KEY = 'parwaz.backgroundTarget.v1';

interface TauriGlobal {
  core?: { invoke: (cmd: string, args?: Record<string, unknown>) => Promise<unknown> };
}

function rawInvoke(cmd: string): Promise<unknown> | null {
  const t = (window as unknown as { __TAURI__?: TauriGlobal }).__TAURI__;
  // bridge.invoke() only reports success/failure; listing windows needs the
  // payload, so call the Tauri global directly (same access pattern).
  return t?.core ? t.core.invoke(cmd) : null;
}

function str(r: Record<string, unknown>, ...keys: string[]): string {
  for (const k of keys) {
    const v = r[k];
    if (typeof v === 'string' && v.trim()) return v.trim();
    if (typeof v === 'number' && Number.isFinite(v)) return String(v);
  }
  return '';
}

function normalizeWindows(payload: unknown): TargetApp[] {
  const list: unknown[] = Array.isArray(payload)
    ? payload
    : Array.isArray((payload as Record<string, unknown>)?.windows)
      ? ((payload as Record<string, unknown>).windows as unknown[])
      : [];
  const out: TargetApp[] = [];
  for (const item of list) {
    if (!item || typeof item !== 'object') continue;
    const r = item as Record<string, unknown>;
    const title = str(r, 'title', 'name', 'windowTitle');
    const appName = str(r, 'appName', 'app', 'process', 'processName', 'exe');
    if (!title && !appName) continue;
    const app: TargetApp = {
      id: str(r, 'id', 'hwnd', 'handle') || `host:${appName}:${title}`,
      title: title || appName,
      appName: appName || title,
      source: 'host',
    };
    if (typeof r.pid === 'number' && Number.isFinite(r.pid)) app.pid = r.pid;
    out.push(app);
  }
  return out;
}

/**
 * Ask the host for open app windows. Resolves source 'unavailable' when
 * there is no host (browser preview) or the command is not registered yet
 * (invoke rejects) — the caller must show the honest empty state then.
 */
export async function listTargetApps(): Promise<{ apps: TargetApp[]; source: TargetListSource }> {
  const pending = rawInvoke('list_windows');
  if (!pending) return { apps: [], source: 'unavailable' };
  try {
    return { apps: normalizeWindows(await pending), source: 'host' };
  } catch (e) {
    console.warn('[parwaz] list_windows unavailable', e);
    return { apps: [], source: 'unavailable' };
  }
}

export function loadSavedTarget(): TargetApp | null {
  try {
    const raw = localStorage.getItem(TARGET_STORAGE_KEY);
    if (!raw) return null;
    const r = JSON.parse(raw) as Partial<TargetApp>;
    if (typeof r.id === 'string' && typeof r.appName === 'string' && r.appName) {
      return {
        id: r.id,
        title: typeof r.title === 'string' && r.title ? r.title : r.appName,
        appName: r.appName,
        source: r.source === 'host' ? 'host' : 'manual',
        ...(typeof r.pid === 'number' ? { pid: r.pid } : {}),
      };
    }
  } catch { /* corrupted store: no saved target */ }
  return null;
}

export function saveTarget(target: TargetApp | null): void {
  try {
    if (target) localStorage.setItem(TARGET_STORAGE_KEY, JSON.stringify(target));
    else localStorage.removeItem(TARGET_STORAGE_KEY);
  } catch { /* storage full/blocked: selection still applies this session */ }
}

export interface TargetPickerOptions {
  onPick: (target: TargetApp) => void;
  /** Pre-selected target; defaults to the saved one. */
  selected?: TargetApp | null;
  /** Persist picks to localStorage (default true). */
  persist?: boolean;
}

/**
 * Render the picker into root. Returns a refresh function (re-ask the
 * host) so the parent can re-list when the surface is shown again.
 */
export function renderTargetPicker(
  root: HTMLElement,
  opts: TargetPickerOptions,
): { refresh: () => Promise<void> } {
  let selected: TargetApp | null = opts.selected ?? loadSavedTarget();
  let apps: TargetApp[] = [];
  let source: TargetListSource = 'unavailable';
  let loading = true;
  let filter = '';

  const wrap = h(`<div style="display:flex;flex-direction:column;gap:var(--sp-3);min-width:0"></div>`);
  const head = h(`
    <div style="display:flex;align-items:center;gap:var(--sp-2);flex-wrap:wrap">
      <span style="font-weight:600;font-size:var(--text-headline);flex:1;min-width:0">Work inside this app</span>
    </div>`);
  const refreshBtn = h(
    `<button class="btn btn-ghost btn-sm" type="button">${icon('refresh', 14)}Refresh</button>`,
  ) as HTMLButtonElement;
  head.append(refreshBtn);

  const note = h(`<div></div>`);
  const searchWrap = h(`<div class="field-wrap"></div>`);
  const search = h(
    `<input class="field" type="text" placeholder="Filter open apps" aria-label="Filter open apps" autocomplete="off" spellcheck="false" />`,
  ) as HTMLInputElement;
  searchWrap.append(search);
  const list = h(
    `<div class="provider-list" role="radiogroup" aria-label="Open apps"></div>`,
  );

  const manual = h(`<div class="setup-field"></div>`);
  manual.append(h(`<label class="setup-label">Or type an app name</label>`));
  const manualRow = h(`<div class="key-row"></div>`);
  const manualInput = h(
    `<input class="field" type="text" placeholder="e.g. Notepad, Excel, Chrome" aria-label="App name" autocomplete="off" spellcheck="false" style="flex:1 1 200px;min-width:0" />`,
  ) as HTMLInputElement;
  const manualBtn = h(
    `<button class="btn btn-secondary" type="button">Use this app</button>`,
  ) as HTMLButtonElement;
  manualRow.append(manualInput, manualBtn);
  manual.append(manualRow, h(
    `<div class="setup-help">Background mode works inside the app you pick and never moves your pointer. ` +
    `In this preview the choice is saved, but nothing runs in the app yet.</div>`,
  ));

  wrap.append(head, note, searchWrap, list, manual);
  root.append(wrap);

  function pick(target: TargetApp): void {
    selected = target;
    if (opts.persist !== false) saveTarget(target);
    opts.onPick(target);
    render();
  }

  function useManual(): void {
    const name = manualInput.value.trim();
    if (!name) {
      manualInput.focus();
      return;
    }
    pick({ id: `manual:${name.toLowerCase()}`, title: name, appName: name, source: 'manual' });
  }
  manualBtn.addEventListener('click', useManual);
  manualInput.addEventListener('keydown', (e) => {
    if (e.key === 'Enter') useManual();
  });
  search.addEventListener('input', () => {
    filter = search.value.trim().toLowerCase();
    renderList();
  });
  refreshBtn.addEventListener('click', () => void refresh());

  function renderNote(): void {
    note.innerHTML = '';
    if (loading) {
      note.append(h(
        `<div class="note" style="display:flex;align-items:center;gap:var(--sp-2)"><span class="spinner"></span>Looking for open apps…</div>`,
      ));
      return;
    }
    if (source === 'unavailable') {
      note.append(h(`
        <div class="phase-note" style="margin-bottom:0">${icon('info', 16)}<span>
          <strong>Open apps cannot be listed yet.</strong>
          This build has no host command to enumerate your windows, so Parwaz will not guess.
          Type the app name below instead — your choice is saved for Background mode.
        </span></div>`));
      return;
    }
    if (apps.length === 0) {
      note.append(h(
        `<div class="note">No open app windows found. Open the app first, then refresh — or type its name below.</div>`,
      ));
    }
  }

  function renderList(): void {
    list.innerHTML = '';
    searchWrap.style.display = apps.length > 6 ? '' : 'none';
    const visible = filter
      ? apps.filter((a) => `${a.title} ${a.appName}`.toLowerCase().includes(filter))
      : apps;
    if (apps.length > 0 && visible.length === 0) {
      list.append(h(`<div class="note">No open app matches “${esc(filter)}”.</div>`));
      return;
    }
    for (const app of visible) {
      const isSelected = selected?.id === app.id;
      const card = h(`
        <button class="radio-card" type="button" role="radio" aria-checked="${isSelected}">
          <span class="radio-dot"></span>
          <span style="flex:1;min-width:0">
            <span class="provider-head">
              ${icon('appWindow', 15)}
              <span class="provider-name">${esc(app.title)}</span>
              <span class="badge badge-free">Open</span>
            </span>
            <span class="provider-notes">${esc(app.appName)}${app.pid ? ` · process ${app.pid}` : ''}</span>
          </span>
        </button>`) as HTMLButtonElement;
      card.addEventListener('click', () => pick(app));
      list.append(card);
    }
    // A saved manual pick stays visible (and selected) even with a host list.
    if (selected?.source === 'manual' && !apps.some((a) => a.id === selected?.id)) {
      list.append(h(`
        <div class="note" style="display:flex;align-items:center;gap:var(--sp-2)">
          <span class="dot dot-ok"></span>
          <span>Selected: <strong>${esc(selected.appName)}</strong> (typed in)</span>
        </div>`));
    }
  }

  function render(): void {
    renderNote();
    renderList();
  }

  async function refresh(): Promise<void> {
    loading = true;
    refreshBtn.disabled = true;
    render();
    const result = await listTargetApps();
    apps = result.apps;
    source = result.source;
    loading = false;
    refreshBtn.disabled = false;
    render();
  }

  render();
  void refresh();
  return { refresh };
}
