// History view — the last 100 tasks (history-store.ts), newest first.
//
// Drop-in section for the main window or a settings tab: renderHistory
// builds its own section head + card and keeps itself fresh via
// onHistoryChange (this window and others) and onWindowShown. Returns a
// cleanup function that removes its listeners.
//
// Status wording is honest by construction: 'simulated' says Simulated,
// only a task the engine really executed may say Real.
import { icon } from '../icons';
import {
  clearHistory, listHistory, onHistoryChange, removeHistory,
  type HistoryEntry, type TaskStatus,
} from '../history-store';
import { MODES, timeAgo, type Mode } from '../store';
import { esc, h, onWindowShown, segmented } from './shared';

type Filter = 'all' | 'simulated' | 'real' | 'failed';

const STATUS_LABEL: Record<TaskStatus, string> = {
  running: 'Running',
  simulated: 'Simulated',
  real: 'Real',
  failed: 'Failed',
  stopped: 'Stopped',
};

const STATUS_DOT: Record<TaskStatus, string> = {
  running: 'dot-accent dot-pulse',
  simulated: 'dot-hold',
  real: 'dot-ok',
  failed: 'dot-danger',
  stopped: 'dot-hold',
};

export interface HistoryViewOptions {
  /** Show a "Run again" button per row that hands the task back. */
  onRunAgain?: (text: string, mode: Mode) => void;
  /** Heading text. Default 'History'. */
  title?: string;
}

function formatWhen(ts: number): string {
  const d = new Date(ts);
  const date = d.toLocaleDateString(undefined, { month: 'short', day: 'numeric' });
  const time = d.toLocaleTimeString(undefined, { hour: 'numeric', minute: '2-digit' });
  return `${date}, ${time}`;
}

export function renderHistory(root: HTMLElement, opts: HistoryViewOptions = {}): () => void {
  let filter: Filter = 'all';
  let confirmClear = false;
  let confirmTimer: number | undefined;
  const expanded = new Set<string>();

  const section = h(`<section></section>`);
  const head = h(`<div class="section-head"><h2>${esc(opts.title ?? 'History')}</h2></div>`);
  const headActions = h(
    `<div style="display:flex;align-items:center;gap:var(--sp-2);flex-wrap:wrap"></div>`,
  );
  const count = h(`<span class="caption"></span>`);
  const clearBtn = h(
    `<button class="btn btn-ghost btn-sm" type="button">${icon('trash', 14)}Clear</button>`,
  ) as HTMLButtonElement;
  headActions.append(count, clearBtn);
  head.append(headActions);

  const filterRow = h(`<div style="margin:var(--sp-2) 0"></div>`);
  filterRow.append(segmented<Filter>(
    [
      { id: 'all', label: 'All' },
      { id: 'simulated', label: 'Simulated' },
      { id: 'real', label: 'Real' },
      { id: 'failed', label: 'Failed' },
    ],
    filter,
    (v) => { filter = v; render(); },
    'Filter history by status',
  ));

  const card = h(`<div class="card"><div class="history-list"></div></div>`);
  const list = card.querySelector('.history-list') as HTMLElement;
  section.append(head, filterRow, card);
  root.append(section);

  function resetClear(): void {
    confirmClear = false;
    window.clearTimeout(confirmTimer);
    clearBtn.innerHTML = `${icon('trash', 14)}Clear`;
  }

  clearBtn.addEventListener('click', () => {
    if (!confirmClear) {
      // Two-step confirm in place — no modal, no accidental wipe.
      confirmClear = true;
      clearBtn.textContent = 'Clear all history?';
      confirmTimer = window.setTimeout(resetClear, 4000);
      return;
    }
    resetClear();
    clearHistory(); // keeps a still-running task, see history-store
    render();
  });

  function rowFor(item: HistoryEntry): HTMLElement {
    const modeLabel = MODES.find((m) => m.id === item.mode)?.label ?? item.mode;
    const meta = [
      modeLabel,
      item.targetApp ? `in ${item.targetApp}` : '',
      formatWhen(item.startedAt),
      timeAgo(item.startedAt),
    ].filter(Boolean).join(' · ');
    const row = h(`
      <div class="history-item">
        <span class="dot ${STATUS_DOT[item.status]}"></span>
        <div class="h-text">
          <div class="h-title" title="${esc(item.text)}">${esc(item.text)}</div>
          <div class="h-meta">${esc(meta)}</div>
        </div>
        <span class="badge">${STATUS_LABEL[item.status]}</span>
      </div>`);

    if (item.steps.length > 0) {
      const toggleBtn = h(
        `<button class="icon-btn" type="button" title="Show steps" aria-label="Show steps" aria-expanded="${expanded.has(item.id)}">${icon('chevronRight', 16)}</button>`,
      ) as HTMLButtonElement;
      toggleBtn.addEventListener('click', () => {
        if (expanded.has(item.id)) expanded.delete(item.id);
        else expanded.add(item.id);
        render();
      });
      row.append(toggleBtn);
    }

    if (opts.onRunAgain) {
      const again = h(
        `<button class="icon-btn" type="button" title="Run again" aria-label="Run again">${icon('refresh', 16)}</button>`,
      ) as HTMLButtonElement;
      again.addEventListener('click', () => opts.onRunAgain?.(item.text, item.mode));
      row.append(again);
    }

    const remove = h(
      `<button class="icon-btn" type="button" title="Remove from history" aria-label="Remove from history">${icon('x', 16)}</button>`,
    ) as HTMLButtonElement;
    remove.addEventListener('click', () => {
      removeHistory(item.id);
      render();
    });
    row.append(remove);

    if (!expanded.has(item.id) || item.steps.length === 0) return row;

    const wrap = h(`<div></div>`);
    const steps = h(`<div class="step-log" style="padding:0 var(--sp-4) var(--sp-3) var(--sp-8)"></div>`);
    for (const step of item.steps) {
      steps.append(h(
        `<div class="step-line">${icon('check', 14)}<span>${esc(step)}</span></div>`,
      ));
    }
    wrap.append(row, steps);
    return wrap;
  }

  function render(): void {
    const all = listHistory();
    const visible = filter === 'all' ? all : all.filter((e) => e.status === filter);
    count.textContent = all.length === 0
      ? ''
      : `${all.length} of 100 kept on this PC`;
    clearBtn.disabled = all.length === 0;
    list.innerHTML = '';
    if (visible.length === 0) {
      list.append(h(`
        <div class="empty">
          <div style="font-weight:600;color:var(--ink)">${all.length === 0 ? 'No tasks yet' : 'Nothing here'}</div>
          <div>${all.length === 0
            ? 'Tasks you run will appear here — the last 100, kept only on this PC.'
            : `No ${filter} tasks in history.`}</div>
        </div>`));
      return;
    }
    for (const item of visible) list.append(rowFor(item));
  }

  render();
  const offChange = onHistoryChange(render);
  onWindowShown(render);
  return () => {
    offChange();
    window.clearTimeout(confirmTimer);
    section.remove();
  };
}
