// Command bar: bottom-center floating bar (ui-spec §3.2). Mode control on
// top, input, push-to-talk mic with listening waveform, send/stop, history
// and settings buttons. Mic capture + STT are Phase 2; the listening state
// and hold interaction are real UI, no audio is recorded in Phase 0.
import { Buddy } from '../buddy';
import { icon } from '../icons';
import { TaskRunner, hideWindow, openSettings, showWindow } from '../bridge';
import { loadSettings, saveSettings, type Mode } from '../store';
import { h, modeSegmented, setPill, statusPill } from './shared';

export function renderCommand(root: HTMLElement): void {
  const settings = loadSettings();
  let mode: Mode = settings.defaultMode;
  const runner = new TaskRunner();
  let running = false;
  let listening = false;

  root.innerHTML = '';
  const view = h(`<div class="command-view"></div>`);
  const card = h(`<div class="command-card"></div>`);

  const buddy = new Buddy({ size: 36, bubble: false, pill: false, antics: true });
  const pill = statusPill('Ready', 'ok');
  const top = h(`<div class="command-top"><span class="spacer"></span></div>`);
  const modeCtl = modeSegmented(mode, (m) => {
    mode = m;
    settings.defaultMode = m;
    saveSettings(settings);
  }, { driveAllowed: settings.allowDrive });
  top.prepend(modeCtl);
  top.append(pill);

  const input = h(`<input class="field" type="text" placeholder="What should Parwaz do?" aria-label="What should Parwaz do?" />`) as HTMLInputElement;
  const micBtn = h(`<button class="icon-btn mic-btn" type="button" title="Hold to talk" aria-label="Hold to talk">${icon('mic')}</button>`) as HTMLButtonElement;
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
      <span>Hold <span class="keycap">Ctrl</span> + <span class="keycap">Space</span> to talk</span>
      <span class="spacer"></span>
      <span>Esc to close · Esc twice stops a task</span>
    </div>`);

  function setListening(on: boolean): void {
    listening = on;
    micBtn.classList.toggle('listening', on);
    wave.hidden = !on;
    input.placeholder = on ? 'Listening… speak now' : 'What should Parwaz do?';
    buddy.setState(on ? 'listening' : 'idle');
    setPill(pill, on ? 'Listening' : 'Ready', on ? 'accent' : 'ok', on);
  }

  // Push-to-talk: hold the mic button. A quick click toggles instead.
  let downAt = 0;
  micBtn.addEventListener('pointerdown', () => {
    downAt = Date.now();
    if (!listening) setListening(true);
  });
  micBtn.addEventListener('pointerup', () => {
    const held = Date.now() - downAt;
    if (held > 350) setListening(false); // hold-to-talk released
    // quick click: stay listening until clicked again (handled below)
    else if (listening && held <= 350 && downAt !== 0) {
      // first quick click turned it on; a second quick click turns it off
      // via the toggle flag on the next pointerdown cycle.
      micBtn.dataset.toggled = micBtn.dataset.toggled === '1' ? '0' : '1';
      if (micBtn.dataset.toggled === '0') setListening(false);
    }
  });
  micBtn.addEventListener('pointerleave', () => {
    if (listening && Date.now() - downAt > 350) setListening(false);
  });

  async function runTask(): Promise<void> {
    const text = input.value.trim();
    if (!text || running) return;
    if (listening) setListening(false);
    running = true;
    sendBtn.innerHTML = `${icon('stop', 15)}Stop`;
    stepLine.classList.add('show');
    setPill(pill, 'Working', 'accent', true);
    buddy.setState('thinking');
    const result = await runner.run(text, mode, (e) => {
      stepLine.innerHTML = `<span class="spinner"></span><span></span>`;
      (stepLine.lastElementChild as HTMLElement).textContent = e.text;
      if (e.kind === 'step') buddy.setState('acting');
    });
    buddy.setState(result === 'done' ? 'done' : 'stopped');
    stepLine.innerHTML = `${icon(result === 'done' ? 'check' : 'stop', 14)}<span></span>`;
    (stepLine.lastElementChild as HTMLElement).textContent =
      result === 'done' ? 'Done.' : 'Stopped.';
    setPill(pill, 'Ready', 'ok');
    sendBtn.innerHTML = `${icon('send', 15)}Send`;
    running = false;
    window.setTimeout(() => stepLine.classList.remove('show'), 3200);
  }

  sendBtn.addEventListener('click', () => {
    if (running) runner.stop();
    else void runTask();
  });
  input.addEventListener('keydown', (e) => {
    if (e.key === 'Enter') void runTask();
    if (e.key === 'Escape' && !running) void hideWindow('command-bar');
  });

  card.append(top, row, stepLine, hint);
  view.append(card);
  root.append(view);
  input.focus();
}
