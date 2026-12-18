// Main window: header, mode, task input, step log, history (last 100).
// Task execution goes through bridge.TaskRunner (Phase 0 stub; Phase 1 wires
// the real session thread). Demo chips exercise that same path.
import { Buddy } from '../buddy';
import { icon } from '../icons';
import { TaskRunner, hideWindow, openSettings, toggleCommandBar } from '../bridge';
import {
  MODES, loadHistory, loadSettings, saveHistory, saveSettings, timeAgo,
  type HistoryItem, type Mode,
} from '../store';
import { esc, h, modeSegmented, setPill, statusPill } from './shared';

const DEMO_TASKS = [
  'Scroll down',
  'Open Notepad',
  'Find the Apply button',
  'Summarize what is on screen',
];

export function renderMain(root: HTMLElement): void {
  const settings = loadSettings();
  let mode: Mode = settings.defaultMode;
  let history = loadHistory();
  const runner = new TaskRunner();
  let running = false;

  root.innerHTML = '';
  const view = h(`<div class="main-view"></div>`);
  const scroll = h(`<div class="main-scroll scroll"><div class="main-inner"></div></div>`);
  const inner = scroll.querySelector('.main-inner') as HTMLElement;

  const buddy = new Buddy({ size: 64, bubble: true, pill: false });
  const pill = statusPill('Ready', 'ok');
  const header = h(`
    <header class="main-header">
      <div class="titles">
        <h1>Parwaz</h1>
        <div class="tagline">Talk. It clicks. On Windows.</div>
      </div>
      <div class="main-actions"></div>
    </header>`);
  header.prepend(buddy.element);
  const actions = header.querySelector('.main-actions') as HTMLElement;
  const barBtn = h(`<button class="btn btn-secondary" type="button">${icon('keyboard', 16)}Command bar</button>`);
  barBtn.addEventListener('click', () => void toggleCommandBar());
  const settingsBtn = h(`<button class="btn btn-secondary" type="button">${icon('settings', 16)}Settings</button>`);
  settingsBtn.addEventListener('click', () => void openSettings());
  actions.append(pill, barBtn, settingsBtn);

  // Mode + task card
  const modeDesc = h(`<div class="mode-desc"></div>`);
  const setDesc = (): void => {
    modeDesc.textContent = MODES.find((m) => m.id === mode)?.desc ?? '';
  };
  setDesc();
  const modeCtl = modeSegmented(mode, (m) => {
    mode = m;
    settings.defaultMode = m;
    saveSettings(settings);
    setDesc();
  }, { driveAllowed: settings.allowDrive });

  const input = h(`<input class="field" type="text" placeholder="Ask Parwaz to do something…" aria-label="Task" />`) as HTMLInputElement;
  const sendBtn = h(`<button class="btn btn-primary" type="button">${icon('send', 16)}Send</button>`) as HTMLButtonElement;
  const stepLog = h(`<div class="step-log" aria-live="polite"></div>`);
  const chips = h(`<div class="chips"></div>`);
  for (const demo of DEMO_TASKS) {
    const chip = h(`<button class="chip" type="button">${esc(demo)}</button>`);
    chip.addEventListener('click', () => {
      input.value = demo;
      void runTask(demo);
    });
    chips.append(chip);
  }
  const taskCard = h(`<section class="card task-card"></section>`);
  const inputRow = h(`<div class="task-input-row"></div>`);
  inputRow.append(input, sendBtn);
  taskCard.append(modeCtl, modeDesc, inputRow, chips, stepLog);

  // History
  const historyCard = h(`<section class="card"><div class="history-list"></div></section>`);
  const historyList = historyCard.querySelector('.history-list') as HTMLElement;
  const clearBtn = h(`<button class="btn btn-ghost btn-sm" type="button">${icon('trash', 14)}Clear</button>`);
  clearBtn.addEventListener('click', () => {
    history = history.filter((i) => i.status === 'running');
    saveHistory(history);
    renderHistory();
  });
  const sectionHead = h(`<div class="section-head"><h2>History</h2></div>`);
  sectionHead.append(clearBtn);

  function renderHistory(): void {
    historyList.innerHTML = '';
    if (history.length === 0) {
      historyList.append(h(`
        <div class="empty">
          <div style="font-weight:600;color:var(--ink)">No tasks yet</div>
          <div>Hold Ctrl+Space and ask for something — try “scroll down”.</div>
        </div>`));
      return;
    }
    for (const item of history) {
      const dot = item.status === 'done' ? 'dot-ok'
        : item.status === 'running' ? 'dot-accent dot-pulse'
        : item.status === 'failed' ? 'dot-danger' : 'dot-hold';
      const modeLabel = MODES.find((m) => m.id === item.mode)?.label ?? item.mode;
      const row = h(`
        <div class="history-item">
          <span class="dot ${dot}"></span>
          <div class="h-text">
            <div class="h-title">${esc(item.text)}</div>
            <div class="h-meta">${esc(modeLabel)} · ${esc(item.status)} · ${timeAgo(item.startedAt)}</div>
          </div>
          <button class="icon-btn" type="button" title="Run again" aria-label="Run again">${icon('refresh')}</button>
        </div>`);
      (row.querySelector('button') as HTMLButtonElement).addEventListener('click', () => {
        input.value = item.text;
        input.focus();
      });
      historyList.append(row);
    }
  }
  renderHistory();

  async function runTask(text: string): Promise<void> {
    const trimmed = text.trim();
    if (!trimmed || running) return;
    running = true;
    sendBtn.innerHTML = `${icon('stop', 16)}Stop`;
    setPill(pill, 'Working', 'accent', true);
    buddy.setState('thinking');
    stepLog.innerHTML = '';

    const item: HistoryItem = {
      id: `${Date.now()}-${Math.random().toString(36).slice(2, 8)}`,
      text: trimmed, mode, status: 'running', startedAt: Date.now(), steps: [],
    };
    history = [item, ...history].slice(0, 100);
    saveHistory(history);
    renderHistory();

    const result = await runner.run(trimmed, mode, (e) => {
      if (e.kind === 'thinking') buddy.setState('thinking');
      if (e.kind === 'step') buddy.setState('acting', e.text.length > 34 ? 'Working' : e.text);
      item.steps.push(e.text);
      stepLog.querySelectorAll('.step-line.is-current').forEach((el) => {
        el.classList.remove('is-current');
        const ic = el.querySelector('svg');
        if (ic) ic.outerHTML = icon('check', 14);
      });
      const line = h(`<div class="step-line is-current">${icon(e.kind === 'done' ? 'check' : 'play', 14)}<span>${esc(e.text)}</span></div>`);
      stepLog.append(line);
      saveHistory(history);
    });

    item.status = result === 'done' ? 'done' : 'stopped';
    saveHistory(history);
    renderHistory();
    buddy.setState(result === 'done' ? 'done' : 'stopped');
    buddy.say(result === 'done'
      ? (mode === 'dry-run' ? 'Done — dry run, I clicked nothing.' : 'Done!')
      : 'Stopped. Nothing more will happen.', 3400);
    setPill(pill, 'Ready', 'ok');
    sendBtn.innerHTML = `${icon('send', 16)}Send`;
    running = false;
  }

  sendBtn.addEventListener('click', () => {
    if (running) runner.stop();
    else void runTask(input.value);
  });
  input.addEventListener('keydown', (e) => {
    if (e.key === 'Enter') void runTask(input.value);
  });

  const footer = h(`
    <footer class="main-footer">
      <span>Hold <span class="keycap">Ctrl</span> + <span class="keycap">Space</span> to talk</span>
      <span class="spacer"></span>
      <span>Esc twice stops everything</span>
      <button class="btn btn-ghost btn-sm" type="button">Hide</button>
    </footer>`);
  (footer.querySelector('button') as HTMLButtonElement).addEventListener('click', () => void hideWindow('main'));

  inner.append(header, taskCard, sectionHead, historyCard);
  view.append(scroll, footer);
  root.append(view);
  window.setTimeout(() => buddy.say('Hi, I am Parwaz. Ask me to do something.', 3600), 700);
}
