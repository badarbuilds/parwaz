// Command bar: bottom-center floating bar. Mode control on top, input,
// mic (real capture -> transcribe_audio -> start_task source 'voice'),
// send/stop, history and settings buttons. Typed input submits
// start_task {source:'typed'}; fast commands run instantly in the host,
// bigger tasks use the AI provider with consent. The labelled simulation
// runs ONLY with no host / start_task unregistered. Activation re-runs
// on every show/focus (window is reused, not rebuilt).
import { Buddy } from '../buddy';
import { TaskRunner, hideWindow, inTauri, openSettings, showWindow } from '../bridge';
import { addHistory, updateHistory } from '../history-store';
import { icon } from '../icons';
import { PROVIDERS } from '../providers';
import {
  installSessionListener, newTaskId, setHostMode, stopTask as stopHostTask,
  submitTask, transcribeAudio, type SessionEventUi, type TaskSource,
} from '../session';
import { loadSettings, saveSettings, type Mode } from '../store';
import { VoiceError, blobToBase64, startVoiceCapture, type VoiceCapture } from '../voice';
import { installCardListeners, showConfirmationCard, showConsentCard } from './cards';
import { h, modeSegmented, onWindowShown, previewBadge, setPill, statusPill } from './shared';
import { loadSavedTarget } from './target-picker';

export function renderCommand(root: HTMLElement): void {
  const settings = loadSettings();
  let mode: Mode = settings.defaultMode;
  const runner = new TaskRunner();
  let running = false;
  let runningTaskId: string | null = null;
  let runningHistoryId: string | null = null;
  let simulated = false;
  let capture: VoiceCapture | null = null;
  let readyTimer: number | undefined;
  let stepTimer: number | undefined;

  root.innerHTML = '';
  const view = h(`<div class="command-view"></div>`);
  const card = h(`<div class="command-card"></div>`);

  const buddy = new Buddy({ size: 36, bubble: false, pill: false, antics: true });
  const pill = statusPill('Ready', 'ok', true);
  const top = h(`<div class="command-top"><span class="spacer"></span></div>`);
  const modeCtl = modeSegmented(mode, (m) => {
    mode = m;
    settings.defaultMode = m;
    saveSettings(settings);
    void setHostMode(m);
    input.focus();
  }, { driveAllowed: settings.allowDrive });
  top.prepend(modeCtl);
  top.append(previewBadge(), pill);

  const placeholder = inTauri()
    ? 'What should Parwaz do? e.g. Open Chrome'
    : 'What should Parwaz do? (browser preview: simulated)';
  const input = h(`<input class="field" type="text" placeholder="${placeholder}" aria-label="What should Parwaz do?" autocomplete="off" spellcheck="false" />`) as HTMLInputElement;
  const micBtn = h(`<button class="icon-btn mic-btn" type="button" title="Talk to Parwaz (click to start, click again to send)" aria-label="Talk to Parwaz">${icon('mic')}</button>`) as HTMLButtonElement;
  const wave = h(`<span class="wave" hidden><span></span><span></span><span></span><span></span><span></span></span>`);
  const sendBtn = h(`<button class="btn btn-primary btn-sm" type="button" style="height:36px">${icon('send', 15)}Send</button>`) as HTMLButtonElement;
  const historyBtn = h(`<button class="icon-btn" type="button" title="History" aria-label="History">${icon('history')}</button>`);
  historyBtn.addEventListener('click', () => void showWindow('main'));
  const settingsBtn = h(`<button class="icon-btn" type="button" title="Settings" aria-label="Settings">${icon('settings')}</button>`);
  settingsBtn.addEventListener('click', () => void openSettings());

  const row = h(`<div class="command-row"></div>`);
  row.append(buddy.element, input, wave, micBtn, sendBtn, historyBtn, settingsBtn);

  const stepLine = h(`<div class="command-step" aria-live="polite"></div>`);
  const hint = h(`
    <div class="command-hint">
      <span>${inTauri()
        ? 'Fast commands run instantly · bigger tasks ask before sharing your screen'
        : 'Browser preview — actions are simulated, nothing is clicked'}</span>
      <span class="spacer"></span>
      <span><span class="keycap">Enter</span> run · <span class="keycap">Esc</span> stop / close</span>
    </div>`);

  function showStep(html: string, text: string): void {
    stepLine.classList.add('show');
    stepLine.innerHTML = `${html}<span></span>`;
    (stepLine.lastElementChild as HTMLElement).textContent = text;
  }

  function finishUi(status: 'real' | 'simulated' | 'failed' | 'stopped', summary: string): void {
    if (runningHistoryId) updateHistory(runningHistoryId, { status });
    running = false;
    runningTaskId = null;
    runningHistoryId = null;
    simulated = false;
    buddy.setState(status === 'failed' ? 'error' : status === 'stopped' ? 'stopped' : 'done');
    if (summary) showStep(icon(status === 'failed' ? 'info' : 'check', 14), summary);
    setPill(pill, 'Ready', 'ok', true);
    sendBtn.innerHTML = `${icon('send', 15)}Send`;
    input.focus();
    input.select();
    window.clearTimeout(stepTimer);
    stepTimer = window.setTimeout(() => stepLine.classList.remove('show'), 5000);
  }

  function onSessionEvent(e: SessionEventUi): void {
    switch (e.kind) {
      case 'step':
        if (running && (!e.taskId || e.taskId === runningTaskId)) {
          buddy.setState('acting');
          showStep(`<span class="spinner"></span>`, e.text);
        }
        break;
      case 'label':
        if (running) setPill(pill, e.label, 'accent', true);
        break;
      case 'say':
        if (e.text) showStep(icon('info', 14), e.text);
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
          finishUi('real', e.summary || 'Done.');
        }
        break;
      case 'task-failed':
        if (running && (!e.taskId || e.taskId === runningTaskId)) {
          finishUi('failed', e.reason || 'That task failed.');
        }
        break;
      case 'status':
        if (e.state === 'failed' && running) finishUi('failed', e.reason || 'The session failed.');
        else if ((e.state === 'idle' || e.state === 'stopped') && running && !simulated) {
          finishUi('stopped', 'Stopped.');
        }
        break;
      default:
        break;
    }
  }
  installSessionListener(onSessionEvent);
  void installCardListeners({ backdrop: 'none' });

  function activate(): void {
    if (running) {
      input.focus();
      return;
    }
    window.clearTimeout(stepTimer);
    stepLine.classList.remove('show');
    stepLine.innerHTML = '';
    sendBtn.innerHTML = `${icon('send', 15)}Send`;
    setPill(pill, 'Ready', 'ok', true);
    buddy.setState('listening');
    window.clearTimeout(readyTimer);
    readyTimer = window.setTimeout(() => {
      if (!running && !capture) buddy.setState('idle');
    }, 2500);
    input.focus();
    input.select();
  }

  // ---- Voice: click mic to talk, click again (or silence) to send -----
  async function toggleVoice(): Promise<void> {
    if (running) return;
    if (capture) {
      const c = capture;
      capture = null;
      micBtn.classList.remove('listening');
      wave.hidden = true;
      try {
        const { blob, mime } = await c.stop();
        await transcribeAndRun(blob, mime);
      } catch (e) {
        voiceFailed(e);
      }
      return;
    }
    try {
      capture = await startVoiceCapture();
    } catch (e) {
      voiceFailed(e);
      return;
    }
    micBtn.classList.add('listening');
    wave.hidden = false;
    buddy.setState('listening', 'Listening');
    setPill(pill, 'Listening', 'accent', true);
    showStep(icon('mic', 14), 'Listening… click the mic again to send, or just stop talking.');
    const c = capture;
    c.done.then(async ({ blob, mime }) => {
      if (capture !== c) return; // manual stop path handles it
      capture = null;
      micBtn.classList.remove('listening');
      wave.hidden = true;
      await transcribeAndRun(blob, mime);
    }).catch((e: unknown) => {
      if (capture === c) capture = null;
      micBtn.classList.remove('listening');
      wave.hidden = true;
      voiceFailed(e);
    });
  }

  function voiceFailed(e: unknown): void {
    const message = e instanceof VoiceError
      ? e.message
      : 'Voice did not work. Type your task instead.';
    buddy.setState('error');
    setPill(pill, 'Ready', 'ok', true);
    showStep(icon('info', 14), message);
    input.focus();
  }

  async function transcribeAndRun(blob: Blob, mime: string): Promise<void> {
    buddy.setState('thinking', 'Transcribing');
    setPill(pill, 'Transcribing', 'accent', true);
    showStep(`<span class="spinner"></span>`, 'Turning your voice into text…');
    const r = await transcribeAudio(await blobToBase64(blob), mime);
    if (!r.ok || !r.text) {
      buddy.setState('error');
      setPill(pill, 'Ready', 'ok', true);
      showStep(icon('info', 14), r.missing
        ? 'Voice transcription is not available in this build yet. Type your task instead.'
        : r.error ?? 'No speech was recognised. Try again, or type instead.');
      input.focus();
      return;
    }
    input.value = r.text;
    await runTask(r.text, 'voice');
  }
  micBtn.addEventListener('click', () => void toggleVoice());

  function stopTask(): void {
    if (!running) return;
    setPill(pill, 'Stopping', 'hold', true);
    showStep(`<span class="spinner"></span>`, 'Stopping…');
    if (simulated) runner.stop();
    else void stopHostTask();
  }

  async function runTask(text: string, source: TaskSource = 'typed'): Promise<void> {
    const trimmed = text.trim();
    if (running) return;
    if (!trimmed) {
      setPill(pill, 'Type a task first', 'hold');
      showStep(icon('info', 14), 'Type what Parwaz should do, then press Enter.');
      input.focus();
      return;
    }
    const target = mode === 'background' ? loadSavedTarget() : null;
    if (mode === 'background' && !target) {
      setPill(pill, 'Pick an app first', 'hold');
      showStep(icon('info', 14), 'Background mode needs a target app — pick one in the main window first.');
      return;
    }
    window.clearTimeout(readyTimer);
    window.clearTimeout(stepTimer);
    running = true;
    simulated = false;
    runningTaskId = newTaskId();
    sendBtn.innerHTML = `${icon('stop', 15)}Stop`;
    setPill(pill, 'Working', 'accent', true);
    buddy.setState('thinking');
    showStep(`<span class="spinner"></span>`, `Starting: ${trimmed}`);
    runningHistoryId = addHistory({
      text: trimmed, mode, status: 'running',
      targetApp: target?.appName,
    }).id;

    const outcome = await submitTask({
      text: trimmed,
      source,
      mode,
      taskId: runningTaskId,
      targetApp: target?.appName ?? null,
      driveConsent: false,
    });
    if (outcome.status === 'started') return; // session events drive UI
    if (outcome.status === 'error') {
      finishUi('failed', outcome.error);
      return;
    }
    simulated = true;
    setPill(pill, 'Simulating (preview)', 'hold', true);
    const result = await runner.run(trimmed, mode, (e) => {
      showStep(`<span class="spinner"></span>`, e.text);
      if (e.kind === 'step') buddy.setState('acting');
      if (e.kind === 'thinking') buddy.setState('thinking');
    });
    finishUi(
      result === 'done' ? 'simulated' : 'stopped',
      result === 'done'
        ? 'Simulation complete — nothing was clicked.'
        : 'Simulation stopped. Nothing was clicked.',
    );
  }

  sendBtn.addEventListener('click', () => {
    if (running) stopTask();
    else void runTask(input.value);
  });
  input.addEventListener('input', () => {
    if (running || capture) return;
    buddy.setState('listening');
    window.clearTimeout(readyTimer);
    readyTimer = window.setTimeout(() => {
      if (!running && !capture) buddy.setState('idle');
    }, 1200);
  });
  window.addEventListener('keydown', (e) => {
    if (e.key === 'Escape') {
      e.preventDefault();
      if (capture) {
        capture.cancel();
        capture = null;
        micBtn.classList.remove('listening');
        wave.hidden = true;
        setPill(pill, 'Ready', 'ok', true);
        buddy.setState('idle');
      } else if (running) stopTask();
      else void hideWindow('command-bar');
    } else if (e.key === 'Enter' && !e.repeat) {
      const tag = (document.activeElement?.tagName ?? '').toLowerCase();
      if (tag !== 'button') {
        e.preventDefault();
        void runTask(input.value);
      }
    }
  });

  card.append(top, row, stepLine, hint);
  view.append(card);
  root.append(view);
  onWindowShown(activate);
  activate();
}
