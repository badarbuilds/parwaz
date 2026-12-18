// Logs view — live tail of the host log (Rust lane contract).
//
// Host commands (via bridge.invokeRaw, never faked):
//   get_logs {limit} -> LogEntry[]        clear_logs {}
//   export_logs {} -> string              open_log_folder {}
//   log_stats {} -> {error_count, warn_count, total, log_dir}
//   copy_diagnostics {} -> string
// Live entries arrive on the Tauri event 'parwaz://log' (LogEntry
// payload) through bridge.listenTauri — @tauri-apps/api is not a
// dependency of this UI, the bridge helper is the established pattern.
//
// Live mode (0.1.3, ui/LIVE-CONTRACT.md): the host logs the Live
// lifecycle (started / listening / acting / speaking / stopped /
// error, with provider + model in detail) as ordinary entries with
// source 'live'. They render with a LIVE badge and an accent edge so
// a session can be followed at a glance, and the source filter offers
// them as "live (Live mode)". No second event channel is rendered
// here, so a Live event can never appear twice.
//
// Honesty rule: demo entries exist ONLY in the plain-browser preview
// (no Tauri host) and are labelled as demo data in the header, the
// banner, exports and diagnostics. In the installed app a missing or
// failing host command shows an error state with Retry — never samples.
//
// Drop-in section (main window or a settings tab): renderLogs builds
// its own header + toolbar + internally scrolling list and returns a
// cleanup function (unlistens, clears timers, removes the section).
// Pair with `import './logs.css'` once in main.ts.
import { inTauri, invokeRaw, listenTauri } from '../bridge';
import { icon } from '../icons';
import { esc, h, segmented } from './shared';

export type LogLevel = 'debug' | 'info' | 'warn' | 'error';

export interface LogEntry {
  id: number;
  ts_ms: number;
  level: LogLevel;
  source: string;
  message: string;
  detail: string | null;
}

export interface LogStats {
  error_count: number;
  warn_count: number;
  total: number;
  log_dir: string;
}

export interface LogsViewOptions {
  /** Heading text. Default 'Logs'. */
  title?: string;
  /** Set false when the host surface already renders a heading
   *  (e.g. a settings tab using its own head()). Badges and the live
   *  pill still show in a slim row. Default true. */
  showHeader?: boolean;
  /** How many entries to request from get_logs. Default 500. */
  limit?: number;
  /** Called whenever the known error count changes (nav badge sync). */
  onErrorCountChange?: (errorCount: number) => void;
}

type LevelFilter = 'all' | LogLevel;

const LOG_EVENT = 'parwaz://log';
const DEFAULT_LIMIT = 500;
/** In-memory cap so a chatty live tail cannot grow the DOM forever. */
const MAX_ENTRIES = 1000;

const LEVEL_LABEL: Record<LogLevel, string> = {
  debug: 'DEBUG',
  info: 'INFO',
  warn: 'WARN',
  error: 'ERROR',
};

/** Live-mode entries carry source 'live' (ui/LIVE-CONTRACT.md). */
export function isLiveLogEntry(e: Pick<LogEntry, 'source'>): boolean {
  return e.source.trim().toLowerCase() === 'live';
}

function isLogLevel(v: unknown): v is LogLevel {
  return v === 'debug' || v === 'info' || v === 'warn' || v === 'error';
}

/** Defensive normalisation — the contract is exact, but a malformed
 *  entry must never break the whole list. */
function normalizeEntry(raw: unknown): LogEntry | null {
  if (!raw || typeof raw !== 'object') return null;
  const r = raw as Record<string, unknown>;
  const id = typeof r.id === 'number' && Number.isFinite(r.id) ? r.id : null;
  const ts = typeof r.ts_ms === 'number' && Number.isFinite(r.ts_ms) ? r.ts_ms : null;
  if (id === null || ts === null) return null;
  return {
    id,
    ts_ms: ts,
    level: isLogLevel(r.level) ? r.level : 'info',
    source: typeof r.source === 'string' && r.source.trim() ? r.source : 'app',
    message: typeof r.message === 'string' ? r.message : String(r.message ?? ''),
    detail: typeof r.detail === 'string' && r.detail ? r.detail : null,
  };
}

const pad2 = (n: number): string => String(n).padStart(2, '0');

/** HH:MM:SS (24-hour) plus a short date, e.g. "19 Dec 2026 · 01:26:09". */
function formatWhen(tsMs: number): { date: string; time: string; full: string } {
  const d = new Date(tsMs);
  const time = `${pad2(d.getHours())}:${pad2(d.getMinutes())}:${pad2(d.getSeconds())}`;
  const date = d.toLocaleDateString('en-GB', { day: '2-digit', month: 'short', year: 'numeric' });
  return { date, time, full: `${date} ${time}` };
}

function formatLine(e: LogEntry): string {
  const head = `[${formatWhen(e.ts_ms).full}] ${LEVEL_LABEL[e.level]} ${e.source}: ${e.message}`;
  return e.detail ? `${head}\n${e.detail.split('\n').map((l) => `    ${l}`).join('\n')}` : head;
}

async function copyText(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    // WebView clipboard permission can refuse; fall back to a temp field.
    const ta = document.createElement('textarea');
    ta.value = text;
    ta.style.position = 'fixed';
    ta.style.opacity = '0';
    document.body.append(ta);
    ta.select();
    let ok = false;
    try { ok = document.execCommand('copy'); } catch { ok = false; }
    ta.remove();
    return ok;
  }
}

function downloadText(filename: string, text: string): void {
  const url = URL.createObjectURL(new Blob([text], { type: 'text/plain;charset=utf-8' }));
  const a = document.createElement('a');
  a.href = url;
  a.download = filename;
  document.body.append(a);
  a.click();
  a.remove();
  window.setTimeout(() => URL.revokeObjectURL(url), 1000);
}

function exportFilename(demo: boolean): string {
  const d = new Date();
  const stamp = `${d.getFullYear()}${pad2(d.getMonth() + 1)}${pad2(d.getDate())}-${pad2(d.getHours())}${pad2(d.getMinutes())}${pad2(d.getSeconds())}`;
  return `parwaz-logs-${stamp}${demo ? '-demo' : ''}.log`;
}

/** Browser-preview samples ONLY. Every surface that can show these
 *  labels them demo data; they are never used when a host exists. */
function demoEntries(): LogEntry[] {
  const now = Date.now();
  const rows: [number, LogLevel, string, string, string | null][] = [
    [420, 'info', 'host', 'Parwaz started (demo data)', null],
    [398, 'debug', 'host', 'Windows registered: main, command-bar, companion, settings', null],
    [371, 'info', 'settings', 'Settings loaded; theme light', null],
    [340, 'info', 'session', 'Fast command ready: open, search, minimize', null],
    [305, 'warn', 'provider', 'Provider answered slowly (4.2s); still within the limit', 'provider=gemini model=gemini-2.5-flash latency_ms=4210'],
    [268, 'info', 'session', 'Task started: open Chrome', null],
    [240, 'debug', 'brain', 'Plan received: 3 steps', '1. Find the Chrome window\n2. Bring it to the front\n3. Verify it is focused'],
    [205, 'info', 'session', 'Task finished in 2.8s', null],
    [188, 'info', 'live', 'Live started (demo data)', 'provider=gemini-live model=default mic=system-default source=buddy-click'],
    [180, 'info', 'live', 'Live listening (demo data)', null],
    [171, 'info', 'live', 'Live acting: Open Chrome (demo data)', 'action=open target=Chrome'],
    [163, 'info', 'live', 'Live speaking (demo data)', null],
    [154, 'info', 'live', 'Live stopped: Esc twice (demo data)', 'reason=esc-twice duration_s=34'],
    [140, 'error', 'voice', 'Microphone test failed: no input device answered', 'Error: NotFoundError — no audio input device\nCheck Windows Settings > Privacy > Microphone.'],
    [128, 'warn', 'updater', 'Update check skipped: no connection', null],
    [92, 'info', 'updater', 'Update check finished: already on the latest version', null],
    [55, 'debug', 'buddy', 'Buddy idle antics: wave', null],
    [24, 'info', 'session', 'Waiting for the next task', null],
  ];
  return rows.map(([agoSec, level, source, message, detail], i) => ({
    id: i + 1,
    ts_ms: now - agoSec * 1000,
    level,
    source,
    message,
    detail,
  }));
}

const DEMO_LIVE: [LogLevel, string, string][] = [
  ['debug', 'buddy', 'Buddy idle antics: hop (demo)'],
  ['info', 'live', 'Live listening (demo)'],
  ['info', 'session', 'Heartbeat: host is responsive (demo)'],
  ['debug', 'host', 'Window focus unchanged (demo)'],
  ['warn', 'provider', 'Provider latency above 3s (demo)'],
  ['info', 'live', 'Live stopped: buddy click (demo)'],
  ['info', 'session', 'Waiting for the next task (demo)'],
];

export function renderLogs(container: HTMLElement, opts: LogsViewOptions = {}): () => void {
  const demo = !inTauri();
  const limit = Math.max(1, opts.limit ?? DEFAULT_LIMIT);

  let entries: LogEntry[] = [];
  let pending: LogEntry[] = []; // arrived while paused
  let stats: LogStats | null = null;
  let levelFilter: LevelFilter = 'all';
  let sourceFilter = 'all';
  let search = '';
  let paused = false;
  let loading = !demo;
  let hostError: string | null = null;
  let stickToBottom = true;
  let unseen = 0;
  let disposed = false;
  let lastErrorCount = -1;
  const expanded = new Set<number>();
  const timers = new Set<number>();
  let unlisten: (() => void) | null = null;

  const later = (fn: () => void, ms: number): void => {
    const id = window.setTimeout(() => { timers.delete(id); if (!disposed) fn(); }, ms);
    timers.add(id);
  };

  // ---------- Skeleton ----------
  const section = h(`<section class="logs-view"></section>`);

  const errorBadge = h(`<span class="badge logs-badge-error" hidden></span>`);
  const livePill = h(`<span class="pill"><span class="dot dot-ok dot-pulse"></span><span class="pill-text">Live</span></span>`);
  const countCaption = h(`<span class="caption"></span>`);

  if (opts.showHeader !== false) {
    const head = h(`<div class="section-head logs-head"></div>`);
    const titleWrap = h(`<div class="logs-title-wrap"><h2>${esc(opts.title ?? 'Logs')}</h2></div>`);
    titleWrap.append(errorBadge);
    if (demo) titleWrap.append(h(`<span class="badge badge-phase">Demo data</span>`));
    const headRight = h(`<div class="logs-head-right"></div>`);
    headRight.append(countCaption, livePill);
    head.append(titleWrap, headRight);
    section.append(head);
    section.append(h(
      `<div class="logs-sub">What Parwaz has been doing on this PC. Logs stay on this PC — export or copy diagnostics only when you want to share them.</div>`,
    ));
  } else {
    const slim = h(`<div class="logs-head logs-head-slim"></div>`);
    const left = h(`<div class="logs-title-wrap"></div>`);
    left.append(errorBadge);
    if (demo) left.append(h(`<span class="badge badge-phase">Demo data</span>`));
    const right = h(`<div class="logs-head-right"></div>`);
    right.append(countCaption, livePill);
    slim.append(left, right);
    section.append(slim);
  }

  if (demo) {
    section.append(h(
      `<div class="phase-note logs-demo-note">${icon('info', 16)}<span><strong>Demo data.</strong> This is the browser preview, so these entries are samples for layout checks. In the installed app this page shows the real log from this PC.</span></div>`,
    ));
  }

  // Toolbar: level filter, then search + source, then actions.
  const toolbar = h(`<div class="logs-toolbar"></div>`);
  toolbar.append(segmented<LevelFilter>(
    [
      { id: 'all', label: 'All' },
      { id: 'error', label: 'Errors' },
      { id: 'warn', label: 'Warnings' },
      { id: 'info', label: 'Info' },
      { id: 'debug', label: 'Debug' },
    ],
    levelFilter,
    (v) => { levelFilter = v; renderList(true); },
    'Filter logs by level',
  ));

  const searchWrap = h(`<div class="field-wrap logs-search"></div>`);
  const searchInput = h(
    `<input class="field" type="search" placeholder="Search message, source or detail" aria-label="Search logs" autocomplete="off" spellcheck="false" />`,
  ) as HTMLInputElement;
  searchWrap.append(searchInput);
  const sourceSelect = h(
    `<select class="field logs-source" aria-label="Filter logs by source"><option value="all">All sources</option></select>`,
  ) as HTMLSelectElement;
  const filterRow = h(`<div class="logs-filter-row"></div>`);
  filterRow.append(searchWrap, sourceSelect);
  toolbar.append(filterRow);

  const pauseBtn = h(
    `<button class="btn btn-secondary btn-sm" type="button" aria-pressed="false">${icon('pause', 14)}Pause</button>`,
  ) as HTMLButtonElement;
  const copyAllBtn = h(
    `<button class="btn btn-secondary btn-sm" type="button">${icon('copy', 14)}Copy all</button>`,
  ) as HTMLButtonElement;
  const exportBtn = h(
    `<button class="btn btn-secondary btn-sm" type="button">${icon('download', 14)}Export log file</button>`,
  ) as HTMLButtonElement;
  const folderBtn = h(
    `<button class="btn btn-secondary btn-sm" type="button">${icon('external', 14)}Open log folder</button>`,
  ) as HTMLButtonElement;
  const diagnosticsBtn = h(
    `<button class="btn btn-secondary btn-sm" type="button">${icon('copy', 14)}Copy diagnostics</button>`,
  ) as HTMLButtonElement;
  const clearBtn = h(
    `<button class="btn btn-ghost btn-sm logs-clear" type="button">${icon('trash', 14)}Clear logs</button>`,
  ) as HTMLButtonElement;
  const confirmWrap = h(`<span class="logs-confirm" hidden></span>`);
  const confirmText = h(`<span class="note">Clear all logs?</span>`);
  const confirmYes = h(`<button class="btn btn-danger btn-sm" type="button">Clear</button>`) as HTMLButtonElement;
  const confirmNo = h(`<button class="btn btn-ghost btn-sm" type="button">Cancel</button>`) as HTMLButtonElement;
  confirmWrap.append(confirmText, confirmYes, confirmNo);

  const actions = h(`<div class="logs-actions"></div>`);
  actions.append(pauseBtn, copyAllBtn, exportBtn, folderBtn, diagnosticsBtn, clearBtn, confirmWrap);
  toolbar.append(actions);
  section.append(toolbar);

  const status = h(`<div class="note logs-status" role="status"></div>`);
  section.append(status);

  const card = h(`<div class="card logs-card"></div>`);
  const list = h(`<div class="logs-list scroll" role="log" aria-label="Log entries"></div>`);
  const jumpBtn = h(
    `<button class="btn btn-secondary btn-sm logs-jump" type="button" hidden></button>`,
  ) as HTMLButtonElement;
  card.append(list, jumpBtn);
  section.append(card);

  const footer = h(`<div class="caption logs-footer"></div>`);
  section.append(footer);
  container.append(section);

  // ---------- Helpers ----------
  function setStatus(message: string, isError = false): void {
    status.textContent = message;
    status.classList.toggle('note-error', isError);
  }

  function flashButton(btn: HTMLButtonElement, label: string): void {
    const original = btn.innerHTML;
    btn.innerHTML = `${icon('check', 14)}${esc(label)}`;
    later(() => { btn.innerHTML = original; }, 1800);
  }

  function matches(e: LogEntry): boolean {
    if (levelFilter !== 'all' && e.level !== levelFilter) return false;
    if (sourceFilter !== 'all' && e.source !== sourceFilter) return false;
    if (search) {
      const hay = `${e.level} ${e.source} ${isLiveLogEntry(e) ? 'live mode' : ''} ${e.message} ${e.detail ?? ''}`.toLowerCase();
      if (!hay.includes(search)) return false;
    }
    return true;
  }

  const filtered = (): LogEntry[] => entries.filter(matches);

  function errorCount(): number {
    return stats ? stats.error_count : entries.filter((e) => e.level === 'error').length;
  }

  function updateChrome(): void {
    const errors = errorCount();
    errorBadge.hidden = errors === 0;
    errorBadge.textContent = errors === 1 ? '1 error' : `${errors} errors`;
    if (errors !== lastErrorCount) {
      lastErrorCount = errors;
      opts.onErrorCountChange?.(errors);
    }
    const shown = filtered().length;
    countCaption.textContent = loading
      ? ''
      : `${shown} of ${entries.length} shown${stats && stats.total > entries.length ? ` · ${stats.total} total` : ''}`;
    footer.textContent = demo
      ? 'Demo data — no log folder in the browser preview.'
      : stats?.log_dir
        ? `Log folder: ${stats.log_dir}`
        : '';
    copyAllBtn.disabled = shown === 0;
    clearBtn.disabled = entries.length === 0 && !loading;
    jumpBtn.hidden = unseen === 0;
    if (unseen > 0) jumpBtn.textContent = unseen === 1 ? '1 new entry — jump to latest' : `${unseen} new entries — jump to latest`;
  }

  function rebuildSources(): void {
    const sources = [...new Set(entries.map((e) => e.source))].sort((a, b) => a.localeCompare(b));
    if (sourceFilter !== 'all' && !sources.includes(sourceFilter)) sourceFilter = 'all';
    sourceSelect.innerHTML = '';
    const all = document.createElement('option');
    all.value = 'all';
    all.textContent = 'All sources';
    sourceSelect.append(all);
    for (const s of sources) {
      const o = document.createElement('option');
      o.value = s;
      o.textContent = s.trim().toLowerCase() === 'live' ? 'live (Live mode)' : s;
      sourceSelect.append(o);
    }
    sourceSelect.value = sourceFilter;
  }

  function scrollToBottom(): void {
    list.scrollTop = list.scrollHeight;
    stickToBottom = true;
    unseen = 0;
    updateChrome();
  }

  function rowFor(e: LogEntry): HTMLElement {
    const when = formatWhen(e.ts_ms);
    const live = isLiveLogEntry(e);
    const row = h(`<div class="logs-row logs-level-${e.level}${live ? ' logs-live' : ''}"></div>`);
    const main = h(`
      <div class="logs-row-main">
        <time class="logs-time" datetime="${esc(new Date(e.ts_ms).toISOString())}" title="${esc(when.full)}">
          <span class="logs-date">${esc(when.date)}</span>
          <span class="logs-clock">${esc(when.time)}</span>
        </time>
        <span class="badge logs-level-badge logs-badge-${e.level}">${LEVEL_LABEL[e.level]}</span>
        ${live ? '<span class="badge logs-live-badge" title="Live mode">LIVE</span>' : ''}
        <span class="logs-source-name" title="${esc(e.source)}">${esc(e.source)}</span>
        <span class="logs-message">${esc(e.message)}</span>
      </div>`);
    row.append(main);

    if (e.detail) {
      const isOpen = expanded.has(e.id);
      const toggleBtn = h(
        `<button class="icon-btn logs-toggle" type="button" title="${isOpen ? 'Hide detail' : 'Show detail'}" aria-label="${isOpen ? 'Hide detail' : 'Show detail'}" aria-expanded="${isOpen}">${icon('chevronRight', 16)}</button>`,
      ) as HTMLButtonElement;
      const detail = h(`<pre class="logs-detail" ${isOpen ? '' : 'hidden'}>${esc(e.detail)}</pre>`);
      const toggle = (): void => {
        const open = detail.hidden;
        detail.hidden = !open;
        if (open) expanded.add(e.id);
        else expanded.delete(e.id);
        toggleBtn.setAttribute('aria-expanded', String(open));
        toggleBtn.title = open ? 'Hide detail' : 'Show detail';
        toggleBtn.setAttribute('aria-label', toggleBtn.title);
        row.classList.toggle('is-open', open);
      };
      toggleBtn.addEventListener('click', (ev) => { ev.stopPropagation(); toggle(); });
      main.addEventListener('click', () => {
        // Clicking the row expands, unless the user is selecting text.
        if (window.getSelection()?.toString()) return;
        toggle();
      });
      main.classList.add('has-detail');
      row.classList.toggle('is-open', isOpen);
      main.append(toggleBtn);
      row.append(detail);
    }
    return row;
  }

  function emptyState(): HTMLElement {
    if (loading) {
      return h(`<div class="empty logs-empty"><span class="spinner" aria-hidden="true"></span><div>Loading logs…</div></div>`);
    }
    if (hostError) {
      const wrap = h(`
        <div class="empty logs-empty">
          <div class="logs-empty-title">Logs could not be loaded</div>
          <div>${esc(hostError)}</div>
        </div>`);
      const retry = h(`<button class="btn btn-secondary btn-sm" type="button">${icon('refresh', 14)}Retry</button>`) as HTMLButtonElement;
      retry.addEventListener('click', () => { void load(); });
      wrap.append(retry);
      return wrap;
    }
    if (entries.length === 0) {
      return h(`
        <div class="empty logs-empty">
          <div class="logs-empty-title">No log entries yet</div>
          <div>When Parwaz runs tasks, what it does will be recorded here.</div>
        </div>`);
    }
    const wrap = h(`
      <div class="empty logs-empty">
        <div class="logs-empty-title">Nothing matches</div>
        <div>No entries match the current level, source and search.</div>
      </div>`);
    const reset = h(`<button class="btn btn-secondary btn-sm" type="button">Clear filters</button>`) as HTMLButtonElement;
    reset.addEventListener('click', () => {
      levelFilter = 'all';
      sourceFilter = 'all';
      search = '';
      searchInput.value = '';
      sourceSelect.value = 'all';
      toolbar.querySelectorAll('.segmented button').forEach((b, i) => {
        b.setAttribute('aria-pressed', String(i === 0));
      });
      renderList(true);
    });
    wrap.append(reset);
    return wrap;
  }

  function renderList(toBottom: boolean): void {
    const keepScroll = list.scrollTop;
    const visible = filtered();
    list.innerHTML = '';
    if (visible.length === 0) list.append(emptyState());
    else for (const e of visible) list.append(rowFor(e));
    if (toBottom) scrollToBottom();
    else list.scrollTop = keepScroll;
    updateChrome();
  }

  /** Insert keeping chronological order; returns true if it landed last. */
  function insertEntry(e: LogEntry): boolean {
    if (entries.some((x) => x.id === e.id)) return false;
    let i = entries.length;
    while (i > 0) {
      const prev = entries[i - 1];
      if (!prev || prev.ts_ms < e.ts_ms || (prev.ts_ms === e.ts_ms && prev.id < e.id)) break;
      i -= 1;
    }
    entries.splice(i, 0, e);
    if (entries.length > MAX_ENTRIES) {
      const dropped = entries.splice(0, entries.length - MAX_ENTRIES);
      for (const d of dropped) expanded.delete(d.id);
      return true; // trimming shifts rows; caller re-renders
    }
    return i === entries.length - 1;
  }

  function noteStats(e: LogEntry): void {
    if (!stats) return;
    stats = {
      ...stats,
      total: stats.total + 1,
      error_count: stats.error_count + (e.level === 'error' ? 1 : 0),
      warn_count: stats.warn_count + (e.level === 'warn' ? 1 : 0),
    };
  }

  function addLive(e: LogEntry): void {
    const hadVisible = filtered().length > 0;
    const isLast = insertEntry(e);
    noteStats(e);
    if (![...sourceSelect.options].some((o) => o.value === e.source)) rebuildSources();
    if (!matches(e)) { updateChrome(); return; }
    if (isLast && hadVisible && entries.length <= MAX_ENTRIES) {
      list.append(rowFor(e));
      if (stickToBottom) scrollToBottom();
      else { unseen += 1; updateChrome(); }
    } else {
      renderList(stickToBottom);
      if (!stickToBottom) { unseen += 1; updateChrome(); }
    }
  }

  function onLive(raw: unknown): void {
    if (disposed) return;
    const e = normalizeEntry(raw);
    if (!e) return;
    if (paused) {
      if (!pending.some((x) => x.id === e.id) && !entries.some((x) => x.id === e.id)) {
        pending.push(e);
        updatePauseUi();
      }
      return;
    }
    addLive(e);
  }

  // ---------- Pause / resume ----------
  function updatePauseUi(): void {
    pauseBtn.setAttribute('aria-pressed', String(paused));
    pauseBtn.innerHTML = paused
      ? `${icon('play', 14)}Resume${pending.length ? ` (${pending.length} new)` : ''}`
      : `${icon('pause', 14)}Pause`;
    livePill.innerHTML = paused
      ? `<span class="dot dot-hold"></span><span class="pill-text">Paused${pending.length ? ` · ${pending.length} new` : ''}</span>`
      : `<span class="dot dot-ok dot-pulse"></span><span class="pill-text">Live</span>`;
  }

  pauseBtn.addEventListener('click', () => {
    paused = !paused;
    if (!paused && pending.length > 0) {
      const flush = pending;
      pending = [];
      for (const e of flush) { insertEntry(e); noteStats(e); }
      rebuildSources();
      renderList(true);
      setStatus(flush.length === 1 ? 'Resumed — 1 new entry added.' : `Resumed — ${flush.length} new entries added.`);
    } else {
      setStatus(paused ? 'Live tail paused. New entries are held until you resume.' : 'Live tail resumed.');
    }
    updatePauseUi();
    updateChrome();
  });

  list.addEventListener('scroll', () => {
    stickToBottom = list.scrollHeight - list.scrollTop - list.clientHeight < 80;
    if (stickToBottom && unseen > 0) { unseen = 0; updateChrome(); }
  });
  jumpBtn.addEventListener('click', scrollToBottom);

  // ---------- Filters ----------
  let searchTimer: number | undefined;
  searchInput.addEventListener('input', () => {
    window.clearTimeout(searchTimer);
    searchTimer = window.setTimeout(() => {
      search = searchInput.value.trim().toLowerCase();
      renderList(true);
    }, 120);
    timers.add(searchTimer);
  });
  sourceSelect.addEventListener('change', () => {
    sourceFilter = sourceSelect.value;
    renderList(true);
  });

  // ---------- Actions ----------
  copyAllBtn.addEventListener('click', () => {
    const visible = filtered();
    if (visible.length === 0) { setStatus('Nothing to copy — no entries match the current filters.'); return; }
    const text = `${demo ? 'Parwaz logs (demo data, browser preview)\n' : ''}${visible.map(formatLine).join('\n')}`;
    void copyText(text).then((ok) => {
      if (ok) {
        flashButton(copyAllBtn, 'Copied');
        setStatus(visible.length === 1 ? 'Copied 1 entry.' : `Copied ${visible.length} entries.`);
      } else setStatus('Copying was refused by the system. Select the text and copy it manually.', true);
    });
  });

  exportBtn.addEventListener('click', () => {
    void (async () => {
      exportBtn.disabled = true;
      try {
        if (demo) {
          downloadText(exportFilename(true), `Parwaz logs (demo data, browser preview)\n\n${entries.map(formatLine).join('\n')}\n`);
          setStatus('Demo log file exported.');
          return;
        }
        const r = await invokeRaw<string>('export_logs');
        if (disposed) return;
        if (r.ok && typeof r.value === 'string') {
          downloadText(exportFilename(false), r.value);
          flashButton(exportBtn, 'Exported');
          setStatus('Log file exported.');
        } else {
          setStatus(r.missing
            ? 'Export is not available in this build yet.'
            : `Export failed: ${r.error ?? 'unknown error'}`, true);
        }
      } finally {
        exportBtn.disabled = false;
      }
    })();
  });

  folderBtn.addEventListener('click', () => {
    if (demo) { setStatus('No log folder in the browser preview — this works in the installed app.'); return; }
    void invokeRaw('open_log_folder').then((r) => {
      if (disposed) return;
      if (r.ok) setStatus(stats?.log_dir ? `Opened the log folder: ${stats.log_dir}` : 'Opened the log folder.');
      else setStatus(r.missing
        ? 'Opening the log folder is not available in this build yet.'
        : `Could not open the log folder: ${r.error ?? 'unknown error'}`, true);
    });
  });

  diagnosticsBtn.addEventListener('click', () => {
    void (async () => {
      diagnosticsBtn.disabled = true;
      try {
        let text: string | null = null;
        if (demo) {
          text = [
            'Parwaz diagnostics (demo data, browser preview)',
            `Entries: ${entries.length}`,
            `Errors: ${errorCount()}`,
            '',
            ...entries.slice(-10).map(formatLine),
          ].join('\n');
        } else {
          const r = await invokeRaw<string>('copy_diagnostics');
          if (disposed) return;
          if (r.ok && typeof r.value === 'string' && r.value) text = r.value;
          else {
            setStatus(r.missing
              ? 'Diagnostics are not available in this build yet.'
              : `Diagnostics failed: ${r.error ?? 'unknown error'}`, true);
            return;
          }
        }
        const ok = await copyText(text);
        if (ok) {
          flashButton(diagnosticsBtn, 'Copied');
          setStatus('Diagnostics copied — paste them wherever you are reporting the problem.');
        } else setStatus('Copying was refused by the system.', true);
      } finally {
        diagnosticsBtn.disabled = false;
      }
    })();
  });

  // Clear: inline two-step confirm, like History — no modal.
  let confirmTimer: number | undefined;
  const endConfirm = (): void => {
    window.clearTimeout(confirmTimer);
    confirmWrap.hidden = true;
    clearBtn.hidden = false;
  };
  clearBtn.addEventListener('click', () => {
    clearBtn.hidden = true;
    confirmWrap.hidden = false;
    confirmYes.focus();
    confirmTimer = window.setTimeout(endConfirm, 6000);
    timers.add(confirmTimer);
  });
  confirmNo.addEventListener('click', endConfirm);
  confirmYes.addEventListener('click', () => {
    void (async () => {
      confirmYes.disabled = true;
      try {
        if (!demo) {
          const r = await invokeRaw('clear_logs');
          if (disposed) return;
          if (!r.ok) {
            setStatus(r.missing
              ? 'Clearing logs is not available in this build yet.'
              : `Clearing failed: ${r.error ?? 'unknown error'}`, true);
            return;
          }
        }
        entries = [];
        pending = [];
        expanded.clear();
        unseen = 0;
        if (stats) stats = { ...stats, error_count: 0, warn_count: 0, total: 0 };
        rebuildSources();
        renderList(true);
        updatePauseUi();
        setStatus(demo ? 'Demo logs cleared.' : 'Logs cleared.');
      } finally {
        confirmYes.disabled = false;
        endConfirm();
      }
    })();
  });

  // ---------- Load ----------
  async function load(): Promise<void> {
    if (demo) {
      entries = demoEntries();
      stats = {
        error_count: entries.filter((e) => e.level === 'error').length,
        warn_count: entries.filter((e) => e.level === 'warn').length,
        total: entries.length,
        log_dir: '',
      };
      loading = false;
      rebuildSources();
      renderList(true);
      return;
    }
    loading = true;
    hostError = null;
    renderList(false);
    const [logsResult, statsResult] = await Promise.all([
      invokeRaw<unknown>('get_logs', { limit }),
      invokeRaw<LogStats>('log_stats'),
    ]);
    if (disposed) return;
    loading = false;
    if (statsResult.ok && statsResult.value && typeof statsResult.value === 'object') {
      const s = statsResult.value;
      stats = {
        error_count: typeof s.error_count === 'number' ? s.error_count : 0,
        warn_count: typeof s.warn_count === 'number' ? s.warn_count : 0,
        total: typeof s.total === 'number' ? s.total : 0,
        log_dir: typeof s.log_dir === 'string' ? s.log_dir : '',
      };
    }
    if (logsResult.ok && Array.isArray(logsResult.value)) {
      const seen = new Set<number>();
      entries = logsResult.value
        .map(normalizeEntry)
        .filter((e): e is LogEntry => e !== null && !seen.has(e.id) && (seen.add(e.id), true))
        .sort((a, b) => a.ts_ms - b.ts_ms || a.id - b.id)
        .slice(-MAX_ENTRIES);
      hostError = null;
    } else {
      entries = [];
      hostError = logsResult.missing
        ? 'This build does not provide logs yet. Update Parwaz, or check again after restarting.'
        : `The host answered with an error: ${logsResult.error ?? 'unknown error'}`;
    }
    rebuildSources();
    renderList(true);
  }

  updatePauseUi();
  void load();

  if (demo) {
    // Slow demo heartbeat so Pause/Resume and the live tail can be
    // checked in the browser preview. Labelled demo, preview only.
    let tick = 0;
    let nextId = 1000;
    const interval = window.setInterval(() => {
      if (disposed) return;
      const [level, source, message] = DEMO_LIVE[tick % DEMO_LIVE.length] ?? DEMO_LIVE[0]!;
      tick += 1;
      nextId += 1;
      onLive({ id: nextId, ts_ms: Date.now(), level, source, message, detail: null });
    }, 9000);
    timers.add(interval);
  } else {
    void listenTauri(LOG_EVENT, onLive).then((off) => {
      if (disposed) { off?.(); return; }
      unlisten = off;
    });
  }

  return () => {
    disposed = true;
    unlisten?.();
    for (const id of timers) { window.clearTimeout(id); window.clearInterval(id); }
    timers.clear();
    section.remove();
  };
}

/**
 * Small error-count badge for a Logs nav item / settings tab button.
 * Appends a hidden-until-needed badge span to `target`, seeds it from
 * log_stats, increments on live error entries, and re-checks stats
 * every 30s (so a Clear elsewhere is picked up). Returns cleanup.
 * In the browser preview it stays hidden — demo errors are not real.
 */
export function mountLogsNavBadge(
  target: HTMLElement,
  opts: { pollMs?: number } = {},
): () => void {
  const badge = h(`<span class="badge logs-nav-badge" hidden></span>`);
  target.append(badge);
  if (!inTauri()) return () => badge.remove();

  let count: number | null = null;
  let disposed = false;
  let unlisten: (() => void) | null = null;

  const show = (): void => {
    const n = count ?? 0;
    badge.hidden = n === 0;
    badge.textContent = n > 99 ? '99+' : String(n);
    badge.title = n === 1 ? '1 error in logs' : `${n} errors in logs`;
  };
  const refresh = (): void => {
    void invokeRaw<LogStats>('log_stats').then((r) => {
      if (disposed || !r.ok || !r.value) return;
      if (typeof r.value.error_count === 'number') {
        count = r.value.error_count;
        show();
      }
    });
  };
  refresh();
  void listenTauri(LOG_EVENT, (raw) => {
    const e = normalizeEntry(raw);
    if (!e || e.level !== 'error') return;
    count = (count ?? 0) + 1;
    show();
  }).then((off) => {
    if (disposed) { off?.(); return; }
    unlisten = off;
  });
  const pollMs = opts.pollMs ?? 30_000;
  const interval = pollMs > 0 ? window.setInterval(refresh, pollMs) : undefined;

  return () => {
    disposed = true;
    unlisten?.();
    if (interval !== undefined) window.clearInterval(interval);
    badge.remove();
  };
}
