// Main window: header, honest status banner, mode, task input, step log,
// history (last 100, history-store + views/history).
//
// Task flow (all-phases integration): submit -> invoke('start_task',
// {text, source:'typed', mode, taskId, targetApp, driveConsent}) via
// session.ts. Fast commands run instantly in the host; bigger tasks use
// the AI provider (saved key + consent card). Progress streams back on
// 'parwaz://session' and renders in the step log + buddy + history.
// ONLY when there is no host / start_task is not registered does the
// labelled simulation (bridge.TaskRunner) run, and history records it
// as 'simulated'. A real host error is shown, never simulated over.
//
// Background mode shows the target picker (which open app to work in).
// Consent/confirmation cards are installed here (installCardListeners +
// session-event requests). Activation re-runs on every show/focus.
import { Buddy } from '../buddy';
import { TaskRunner, activateCommandBar, hideWindow, inTauri, invokeRaw, openSettings } from '../bridge';
import { addHistory, updateHistory } from '../history-store';
import { icon } from '../icons';
import { PROVIDERS } from '../providers';
import {
  installSessionListener, newTaskId, setHostMode, stopTask as stopHostTask,
  submitTask, type SessionEventUi,
} from '../session';
import { MODES, loadSettings, saveSettings, type Mode } from '../store';
import { initUpdaterAutoCheck } from '../updater';
import { installCardListeners, showConfirmationCard, showConsentCard } from './cards';
import { mountLogsNavBadge } from './logs';
import { renderHistory } from './history';
import { esc, h, modeSegmented, onWindowShown, previewBanner, setPill, statusPill } from './shared';
import { loadSavedTarget, renderTargetPicker, type TargetApp } from './target-picker';

const EXAMPLE_TASKS = [
  'Open Notepad',
  'Search for the weather in Lahore',
  'Minimize Chrome',
  'Summarize what is on screen',
];

export function renderMain(root: HTMLElement): void {
  const settings = loadSettings();
  let mode: Mode = settings.defaultMode;
  const runner = new TaskRunner();
  let running = false;
  let runningTaskId: string | null = null;
  let runningHistoryId: string | null = null;
  let simulated = false;
  let target: TargetApp | null = loadSavedTarget();

  root.innerHTML = '';
  const view = h(`<div class="main-view"></div>`);
  const scroll = h(`<div class="main-scroll scroll"><div class="main-inner"></div></div>`);
  const inner = scroll.querySelector('.main-inner') as HTMLElement;

  const buddy = new Buddy({ size: 64, bubble: true, pill: false });
  const pill = statusPill('Ready', 'ok', true);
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
  barBtn.addEventListener('click', () => void activateCommandBar());
  const settingsBtn = h(`<button class="btn btn-secondary" type="button">${icon('settings', 16)}Settings</button>`);
  settingsBtn.addEventListener('click', () => void openSettings());
  const logsBtn = h(`<button class="btn btn-secondary" type="button">${icon('layers', 16)}Logs</button>`) as HTMLButtonElement;
  logsBtn.addEventListener('click', () => {
    if (inTauri()) {
      void openSettings('logs');
    } else {
      // Browser preview has no settings window; navigate to the surface.
      window.location.search = '?view=settings&tab=logs';
    }
  });
  // Error-count badge (hidden when zero / in preview), same as Settings.
  mountLogsNavBadge(logsBtn);
  actions.append(pill, barBtn, logsBtn, settingsBtn);

  // Auto-update check, main window only, ~10s after startup and never
  // blocking it. Only an available signed update is visible (built-in
  // banner: Download and install -> Restart Parwaz); every outcome is
  // written to the host log under source "updater". The toggle is read
  // when the delayed check fires, so Settings changes are honoured.
  initUpdaterAutoCheck({
    enabled: () => loadSettings().checkUpdates,
    onResult: (result) => {
      if (!inTauri()) return;
      void invokeRaw('frontend_log', {
        level: result.state === 'available' || result.state === 'up-to-date' ? 'info' : 'warn',
        source: 'updater',
        message: `Update check: ${result.state}${result.version ? ` (${result.version})` : ''} — ${result.message}`,
        detail: null,
      }).catch(() => undefined);
    },
  });

  const modeDesc = h(`<div class="mode-desc"></div>`);
  const targetWrap = h(`<div hidden></div>`);
  let targetRefresh: (() => Promise<void>) | null = null;
  const setDesc = (): void => {
    const desc = MODES.find((m) => m.id === mode)?.desc ?? '';
    modeDesc.textContent = inTauri() ? desc : `${desc} (Simulated in this browser preview.)`;
    const showTarget = mode === 'background';
    targetWrap.hidden = !showTarget;
    if (showTarget) void targetRefresh?.();
  };
  const modeCtl = modeSegmented(mode, (m) => {
    mode = m;
    settings.defaultMode = m;
    saveSettings(settings);
    void setHostMode(m);
    setDesc();
  }, { driveAllowed: settings.allowDrive });
  targetRefresh = renderTargetPicker(targetWrap, {
    selected: target,
    onPick: (t) => { target = t; },
  }).refresh;

  const input = h(`<input class="field" type="text" style="height:48px;font-size:16px" placeholder="What should Parwaz do? e.g. Open Notepad" aria-label="What should Parwaz do?" autocomplete="off" spellcheck="false" />`) as HTMLInputElement;
  const sendBtn = h(`<button class="btn btn-primary btn-lg" type="button" style="height:48px">${icon('send', 16)}Send</button>`) as HTMLButtonElement;
  const taskHead = h(`
    <div style="display:flex;align-items:baseline;gap:var(--sp-2);flex-wrap:wrap">
      <span style="font-weight:600;font-size:var(--text-headline)">What should Parwaz do?</span>
      <span style="color:var(--ink-3);font-size:var(--text-callout)">Type here and press Enter — or click ${esc(buddy.name)} and talk, or press <span class="keycap">Ctrl</span> + <span class="keycap">Space</span> for the command bar.</span>
    </div>`);
  const stepLog = h(`<div class="step-log" aria-live="polite"></div>`);
  const chips = h(`<div class="chips"></div>`);
  for (const example of EXAMPLE_TASKS) {
    const chip = h(`<button class="chip" type="button">${esc(example)}</button>`);
    chip.addEventListener('click', () => {
      input.value = example;
      void runTask(example);
    });
    chips.append(chip);
  }
  const taskCard = h(`<section class="card task-card"></section>`);
  const inputRow = h(`<div class="task-input-row"></div>`);
  inputRow.append(input, sendBtn);
  taskCard.append(taskHead, inputRow, modeCtl, modeDesc, targetWrap, chips, stepLog);
  setDesc();

  const historyHost = h(`<div></div>`);
  renderHistory(historyHost, {
    onRunAgain: (text, m) => {
      input.value = text;
      if (m !== mode) {
        mode = m;
        settings.defaultMode = m;
        saveSettings(settings);
        setDesc();
      }
      input.focus();
      input.select();
    },
  });

  function addStep(text: string, kind: 'current' | 'done' | 'error' | 'info' = 'current'): void {
    stepLog.querySelectorAll('.step-line.is-current').forEach((el) => {
      el.classList.remove('is-current');
      const ic = el.querySelector('svg');
      if (ic) ic.outerHTML = icon('check', 14);
    });
    const ic = kind === 'done' ? 'check' : kind === 'error' ? 'info' : 'play';
    const line = h(`<div class="step-line${kind === 'current' ? ' is-current' : ''}">${icon(ic, 14)}<span>${esc(text)}</span></div>`);
    stepLog.append(line);
    if (runningHistoryId) {
      const entrySteps = Array.from(stepLog.querySelectorAll('.step-line span'))
        .map((el) => el.textContent ?? '');
      updateHistory(runningHistoryId, { steps: entrySteps });
    }
  }

  function finishUi(status: 'real' | 'simulated' | 'failed' | 'stopped', summary: string): void {
    if (runningHistoryId) updateHistory(runningHistoryId, { status });
    running = false;
    runningTaskId = null;
    runningHistoryId = null;
    simulated = false;
    buddy.setState(status === 'failed' ? 'error' : status === 'stopped' ? 'stopped' : 'done');
    if (summary) buddy.say(summary, 3600);
    setPill(pill, 'Ready', 'ok', true);
    sendBtn.innerHTML = `${icon('send', 16)}Send`;
    input.focus();
    input.select();
  }

  function onSessionEvent(e: SessionEventUi): void {
    switch (e.kind) {
      case 'step':
        if (running && (!e.taskId || e.taskId === runningTaskId)) {
          buddy.setState('acting');
          addStep(e.text);
        }
        break;
      case 'label':
        if (running) setPill(pill, e.label, 'accent', true);
        break;
      case 'say':
        if (e.text) buddy.say(e.text, 4200);
        break;
      case 'log':
        console.info('[parwaz] session', e.level, e.message);
        break;
      case 'brain-ready':
        setPill(pill, running ? 'Working' : 'Ready', running ? 'accent' : 'ok', true);
        break;
      case 'consent-request': {
        const provider = PROVIDERS.find((p) => p.id === settings.providerId)
          ?? PROVIDERS[0] as (typeof PROVIDERS)[number];
        buddy.setState('waiting', 'Waiting for you');
        void showConsentCard({
          requestId: e.requestId || undefined,
          provider: {
            id: provider.id, name: provider.name, company: provider.name,
            model: settings.model || provider.defaultModel,
            local: provider.local, privacyNote: provider.privacyNote,
          },
          taskSummary: e.summary || undefined,
          scope: settings.shareScope === 'app' ? 'app' : 'screen',
          appName: target?.appName,
        });
        break;
      }
      case 'confirmation-request':
        buddy.setState('waiting', 'Waiting for you');
        void showConfirmationCard({
          requestId: e.confirmId || undefined,
          action: e.summary || 'Parwaz wants to take a risky step.',
          timeoutMs: Math.max(3, e.countdownS) * 1000,
        });
        break;
      case 'task-done':
        if (running && (!e.taskId || e.taskId === runningTaskId)) {
          addStep(e.summary || 'Done.', 'done');
          finishUi('real', e.summary || 'Done.');
        }
        break;
      case 'task-failed':
        if (running && (!e.taskId || e.taskId === runningTaskId)) {
          addStep(e.reason || 'That task failed.', 'error');
          finishUi('failed', e.reason || 'That task failed.');
        }
        break;
      case 'status':
        if (e.state === 'failed' && running) {
          addStep(e.reason || 'The session failed.', 'error');
          finishUi('failed', e.reason || 'The session failed.');
        } else if ((e.state === 'idle' || e.state === 'stopped') && running && !simulated) {
          finishUi('stopped', 'Stopped.');
        }
        break;
      case 'buddy-target':
        break;
    }
  }
  installSessionListener(onSessionEvent);
  void installCardListeners();

  function stopTask(): void {
    if (!running) return;
    setPill(pill, 'Stopping', 'hold', true);
    buddy.say('Stopping…', 1600);
    if (simulated) runner.stop();
    else void stopHostTask();
  }

  async function runTask(text: string): Promise<void> {
    const trimmed = text.trim();
    if (running) return;
    if (!trimmed) {
      setPill(pill, 'Type a task first', 'hold');
      stepLog.innerHTML = '';
      addStep('Type what Parwaz should do, then press Enter.', 'info');
      input.focus();
      return;
    }
    if (mode === 'background' && !target) {
      setPill(pill, 'Pick an app first', 'hold');
      stepLog.innerHTML = '';
      addStep('Background mode works inside one app — pick it above first.', 'info');
      targetWrap.scrollIntoView({ block: 'nearest', behavior: 'smooth' });
      return;
    }
    running = true;
    simulated = false;
    runningTaskId = newTaskId();
    sendBtn.innerHTML = `${icon('stop', 16)}Stop`;
    setPill(pill, 'Working', 'accent', true);
    buddy.setState('thinking');
    stepLog.innerHTML = '';
    addStep(`Starting: ${trimmed}`);

    const entry = addHistory({
      text: trimmed,
      mode,
      status: 'running',
      targetApp: mode === 'background' ? target?.appName : undefined,
    });
    runningHistoryId = entry.id;

    const outcome = await submitTask({
      text: trimmed,
      source: 'typed',
      mode,
      taskId: runningTaskId,
      targetApp: mode === 'background' ? target?.appName ?? null : null,
      driveConsent: false,
    });

    if (outcome.status === 'started') {
      buddy.say('On it.', 1800);
      return;
    }
    if (outcome.status === 'error') {
      addStep(outcome.error, 'error');
      finishUi('failed', outcome.error);
      return;
    }
    simulated = true;
    setPill(pill, 'Simulating (preview)', 'hold', true);
    buddy.say('Preview only — simulating, nothing will be clicked.', 3000);
    const result = await runner.run(trimmed, mode, (e) => {
      if (e.kind === 'thinking') buddy.setState('thinking');
      if (e.kind === 'step') buddy.setState('acting');
      addStep(e.text, e.kind === 'done' ? 'done' : 'current');
    });
    finishUi(
      result === 'done' ? 'simulated' : 'stopped',
      result === 'done'
        ? 'Simulation complete — I clicked nothing.'
        : 'Simulation stopped. Nothing was clicked.',
    );
  }

  sendBtn.addEventListener('click', () => {
    if (running) stopTask();
    else void runTask(input.value);
  });
  let typeTimer: number | undefined;
  input.addEventListener('input', () => {
    if (running) return;
    buddy.setState('listening');
    window.clearTimeout(typeTimer);
    typeTimer = window.setTimeout(() => { if (!running) buddy.setState('idle'); }, 1200);
  });
  window.addEventListener('keydown', (e) => {
    if (e.key === 'Escape' && running) {
      e.preventDefault();
      stopTask();
    } else if (e.key === 'Enter' && !e.repeat && document.activeElement === input) {
      e.preventDefault();
      void runTask(input.value);
    }
  });

  const footer = h(`
    <footer class="main-footer">
      <span>Click ${esc(buddy.name)} and talk · <span class="keycap">Ctrl</span> + <span class="keycap">Space</span> command bar · right-click buddy to type</span>
      <span class="spacer"></span>
      <span>Esc stops a running task</span>
      <button class="btn btn-ghost btn-sm" type="button">Hide</button>
    </footer>`);
  (footer.querySelector('button') as HTMLButtonElement).addEventListener('click', () => void hideWindow('main'));

  inner.append(header, previewBanner(), taskCard, historyHost);
  view.append(scroll, footer);
  root.append(view);

  let readyTimer: number | undefined;
  function activate(): void {
    if (running) return;
    setPill(pill, 'Ready', 'ok', true);
    buddy.setState('listening');
    window.clearTimeout(readyTimer);
    readyTimer = window.setTimeout(() => { if (!running) buddy.setState('idle'); }, 2500);
    input.focus();
    input.select();
  }
  onWindowShown(activate);
  activate();
  window.setTimeout(() => {
    buddy.say(
      inTauri()
        ? `Hi, I am ${buddy.name}. Ask me to open something — fast commands run instantly.`
        : `Hi, I am ${buddy.name}. This browser preview simulates actions — try one below.`,
      4200,
    );
  }, 700);
}
