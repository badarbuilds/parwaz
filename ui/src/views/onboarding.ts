// First-run onboarding: welcome -> provider -> API key -> consent ->
// dry-run demo -> done. Persists 'parwaz.onboarded' so it runs once;
// Settings can offer "Run setup again" via resetOnboarding().
//
// Honesty rules:
//  - The API key is handed to the host command `set_api_key`
//    { provider, key } (secrets.rs param name) and ONLY claimed saved if
//    that call resolves — the host stores it in Windows Credential
//    Manager. If the command is missing (browser preview / older build)
//    the key step says plainly that the key was NOT saved and where to
//    add it later. The key value is never written to localStorage and
//    the field is cleared after every attempt.
//  - The demo is a labelled dry-run simulation (bridge.TaskRunner); it
//    clicks nothing and is recorded in history as 'simulated'.
import { Buddy } from '../buddy';
import { TaskRunner } from '../bridge';
import { icon } from '../icons';
import { addHistory, updateHistory } from '../history-store';
import { PROVIDERS, type Provider } from '../providers';
import { MODES, loadSettings, saveSettings, type Settings } from '../store';
import { esc, h, previewBanner, toggle } from './shared';

export const ONBOARDED_KEY = 'parwaz.onboarded';

export interface OnboardingRecord {
  /** Epoch ms when onboarding finished or was skipped. */
  at: number;
  providerId: string;
  /** 'host' only if set_api_key resolved; otherwise the key was not saved. */
  keyStored: 'host' | 'none';
  skipped: boolean;
}

export function readOnboarding(): OnboardingRecord | null {
  try {
    const raw = localStorage.getItem(ONBOARDED_KEY);
    if (!raw) return null;
    const r = JSON.parse(raw) as Partial<OnboardingRecord>;
    return {
      at: typeof r.at === 'number' ? r.at : 0,
      providerId: typeof r.providerId === 'string' ? r.providerId : '',
      keyStored: r.keyStored === 'host' ? 'host' : 'none',
      skipped: r.skipped === true,
    };
  } catch {
    return null;
  }
}

export const isOnboarded = (): boolean => readOnboarding() !== null;

/** Forget onboarding so it runs again (Settings -> "Run setup again"). */
export function resetOnboarding(): void {
  try {
    localStorage.removeItem(ONBOARDED_KEY);
  } catch { /* storage blocked: nothing to forget */ }
}

interface TauriGlobal {
  core?: { invoke: (cmd: string, args?: Record<string, unknown>) => Promise<unknown> };
}

/** True only if the host accepted and stored the key. Never faked. */
async function storeKeyWithHost(providerId: string, key: string): Promise<boolean> {
  const t = (window as unknown as { __TAURI__?: TauriGlobal }).__TAURI__;
  if (!t?.core) return false; // browser preview: no secure store exists
  try {
    await t.core.invoke('set_api_key', { provider: providerId, key });
    return true;
  } catch (e) {
    console.warn('[parwaz] set_api_key unavailable', e);
    return false;
  }
}

type StepId = 'welcome' | 'provider' | 'key' | 'consent' | 'demo' | 'done';
const STEPS: { id: StepId; label: string }[] = [
  { id: 'welcome', label: 'Welcome' },
  { id: 'provider', label: 'Provider' },
  { id: 'key', label: 'API key' },
  { id: 'consent', label: 'Safety' },
  { id: 'demo', label: 'Try it' },
  { id: 'done', label: 'Done' },
];

const BUDDY_LINES: Record<StepId, string> = {
  welcome: 'Hi, I am Parwaz. Setup takes a minute.',
  provider: 'Gemini is free and recommended.',
  key: 'Your key stays on this PC.',
  consent: 'You stay in control. Always.',
  demo: 'Dry-run first — I click nothing.',
  done: 'Ready when you are.',
};

export interface OnboardingOptions {
  /** Called after Finish (or Skip) with the persisted record. */
  onDone?: (record: OnboardingRecord) => void;
}

export function renderOnboarding(root: HTMLElement, opts: OnboardingOptions = {}): void {
  const settings: Settings = loadSettings();
  let stepIndex = 0;
  let provider: Provider =
    PROVIDERS.find((p) => p.id === settings.providerId) ??
    PROVIDERS.find((p) => p.recommended) ??
    PROVIDERS[0] as Provider;
  let keyStored: OnboardingRecord['keyStored'] = 'none';
  let demoRunning = false;
  let demoDone = false;
  const runner = new TaskRunner();

  root.innerHTML = '';
  const view = h(`<div class="main-view"></div>`);
  const scroll = h(`<div class="main-scroll scroll"><div class="main-inner"></div></div>`);
  const inner = scroll.querySelector('.main-inner') as HTMLElement;

  const buddy = new Buddy({ size: 72, bubble: true, pill: false });
  const header = h(`
    <header class="main-header">
      <div class="titles">
        <h1>Set up Parwaz</h1>
        <div class="tagline">Talk. It clicks. On Windows.</div>
      </div>
    </header>`);
  header.prepend(buddy.element);

  const progress = h(
    `<div style="display:flex;align-items:center;gap:var(--sp-2)" aria-label="Setup progress"></div>`,
  );
  const card = h(
    `<section class="card" style="padding:var(--sp-5);display:flex;flex-direction:column;gap:var(--sp-4)"></section>`,
  );
  const footer = h(
    `<div style="display:flex;align-items:center;gap:var(--sp-2);flex-wrap:wrap"></div>`,
  );
  inner.append(header, previewBanner(), progress, card, footer);
  view.append(scroll);
  root.append(view);

  function persist(skipped: boolean): OnboardingRecord {
    const record: OnboardingRecord = {
      at: Date.now(),
      providerId: provider.id,
      keyStored,
      skipped,
    };
    try {
      localStorage.setItem(ONBOARDED_KEY, JSON.stringify(record));
    } catch { /* storage blocked: onboarding will simply run again */ }
    return record;
  }

  function finish(skipped: boolean): void {
    saveSettings(settings);
    opts.onDone?.(persist(skipped));
  }

  function renderProgress(): void {
    progress.innerHTML = '';
    STEPS.forEach((s, i) => {
      const dotCls = i < stepIndex ? 'dot dot-ok' : i === stepIndex ? 'dot dot-accent' : 'dot';
      progress.append(h(`<span class="${dotCls}" title="${esc(s.label)}"></span>`));
    });
    const current = STEPS[stepIndex];
    progress.append(h(
      `<span class="caption">Step ${stepIndex + 1} of ${STEPS.length} · ${esc(current?.label ?? '')}</span>`,
    ));
  }

  function heading(text: string, sub: string): HTMLElement {
    return h(`
      <div>
        <h2 tabindex="-1" style="font-family:var(--font-display);font-size:20px;line-height:26px;font-weight:600">${esc(text)}</h2>
        <p class="note" style="margin-top:4px">${esc(sub)}</p>
      </div>`);
  }

  function factRow(iconName: Parameters<typeof icon>[0], title: string, desc: string): HTMLElement {
    return h(`
      <div class="setup-fact">${icon(iconName, 16)}<span><strong>${esc(title)}</strong> ${esc(desc)}</span></div>`);
  }

  // ---------- Steps ----------

  function stepWelcome(body: HTMLElement): void {
    body.append(
      heading('Welcome to Parwaz',
        'Tell Parwaz what to do and it works your Windows apps for you — opening, scrolling, typing and clicking. Setup is four short choices and a safe demo.'),
      factRow('flask', 'Dry-run by default.',
        'Parwaz first plans and shows where it would act. It clicks nothing until you allow a mode that does.'),
      factRow('shield', 'You approve the risky steps.',
        'Sending, deleting and paying always ask first, and Esc stops a task instantly.'),
      factRow('key', 'Bring your own free key.',
        'Gemini is free and recommended. Your key is stored on this PC and sent only to the provider you pick.'),
      factRow('waveform', 'Live mode: click your buddy and talk.',
        'Live listens, talks back and acts until you click again or press Esc twice. While Live is on, your voice and screen stream to the company you choose (Gemini Live by default); password fields are never read. You can turn Live off any time in Settings → Voice / Live.'),
    );
  }

  function stepProvider(body: HTMLElement): void {
    body.append(heading('Pick a provider',
      'The model sees your screen and plans each task. Gemini is free and recommended — you can change this any time in Settings.'));
    const list = h(
      `<div class="provider-list scroll" role="radiogroup" aria-label="Provider" style="max-height:340px;overflow-y:auto;padding-right:2px"></div>`,
    );
    const ordered = [...PROVIDERS].sort((a, b) =>
      Number(b.recommended) - Number(a.recommended) || Number(b.free) - Number(a.free));
    for (const p of ordered) {
      const badges = [
        p.recommended ? '<span class="badge badge-default">Recommended</span>' : '',
        p.free ? '<span class="badge badge-free">Free</span>' : '',
        p.vision ? '<span class="badge badge-vision">Vision</span>' : '',
        p.local ? '<span class="badge">On this PC</span>' : '',
        !p.keyRequired && !p.local ? '<span class="badge">No key needed</span>' : '',
      ].join('');
      const cardBtn = h(`
        <button class="radio-card" type="button" role="radio" aria-checked="${p.id === provider.id}">
          <span class="radio-dot"></span>
          <span style="flex:1;min-width:0">
            <span class="provider-head"><span class="provider-name">${esc(p.name)}</span>${badges}</span>
            <span class="provider-notes">${esc(p.quotaNote || p.privacyNote)}</span>
          </span>
        </button>`) as HTMLButtonElement;
      cardBtn.addEventListener('click', () => {
        provider = p;
        settings.providerId = p.id;
        settings.model = p.defaultModel;
        saveSettings(settings);
        list.querySelectorAll('.radio-card').forEach((el) =>
          el.setAttribute('aria-checked', String(el === cardBtn)));
      });
      list.append(cardBtn);
    }
    body.append(list);
  }

  // Key step state lives outside the step renderer so Back/Next keeps it.
  let keyMessage: { kind: 'ok' | 'warn'; text: string } | null = null;

  function stepKey(body: HTMLElement, rerender: () => void): void {
    body.append(heading(`Add your ${provider.name} key`,
      provider.keyRequired
        ? 'Paste your API key. It is stored on this PC in Windows Credential Manager and sent only to ' +
          `${provider.name} while a task runs.`
        : `${provider.name} needs no API key. Nothing to paste — continue when ready.`));

    if (!provider.keyRequired) {
      body.append(h(
        `<div class="key-row"><span class="pill"><span class="dot dot-ok"></span>No API key needed</span></div>`,
      ));
    } else if (keyStored === 'host') {
      body.append(h(
        `<div class="key-row"><span class="pill"><span class="dot dot-ok"></span>Key saved securely on this PC</span></div>`,
      ));
    } else {
      const wrap = h(`<div class="field-wrap"></div>`);
      const input = h(
        `<input class="field" type="password" placeholder="Paste your ${esc(provider.name)} API key" aria-label="API key" autocomplete="off" spellcheck="false" />`,
      ) as HTMLInputElement;
      const eye = h(
        `<button class="icon-btn" type="button" aria-label="Show key">${icon('eye', 16)}</button>`,
      ) as HTMLButtonElement;
      eye.addEventListener('click', () => {
        input.type = input.type === 'password' ? 'text' : 'password';
        eye.innerHTML = icon(input.type === 'password' ? 'eye' : 'eyeOff', 16);
        eye.setAttribute('aria-label', input.type === 'password' ? 'Show key' : 'Hide key');
      });
      wrap.append(input, eye);
      const saveBtn = h(
        `<button class="btn btn-primary" type="button">Save key</button>`,
      ) as HTMLButtonElement;
      const save = async (): Promise<void> => {
        const value = input.value.trim();
        if (!value) {
          input.focus();
          return;
        }
        saveBtn.disabled = true;
        saveBtn.textContent = 'Saving…';
        const stored = await storeKeyWithHost(provider.id, value);
        input.value = ''; // never keep the value around after an attempt
        if (stored) {
          keyStored = 'host';
          keyMessage = {
            kind: 'ok',
            text: `Key saved in Windows Credential Manager. It is sent only to ${provider.name}.`,
          };
        } else {
          keyStored = 'none';
          keyMessage = {
            kind: 'warn',
            text: 'Secure key storage is not available in this build yet, so your key was not saved ' +
              'and was not kept anywhere. You can finish setup now and add the key later in ' +
              'Settings → Model, once storage lands.',
          };
        }
        rerender();
      };
      saveBtn.addEventListener('click', () => void save());
      input.addEventListener('keydown', (e) => {
        if (e.key === 'Enter') void save();
      });
      const row = h(`<div class="key-row"></div>`);
      row.append(wrap, saveBtn);
      body.append(row);
      if (provider.getKeyUrl) {
        const getRow = h(`<div class="get-key-row"><span class="setup-help">No key yet?</span></div>`);
        getRow.append(h(
          `<a class="btn btn-secondary btn-sm" href="${esc(provider.getKeyUrl)}" target="_blank" rel="noreferrer">Get a ${provider.free ? 'free ' : ''}key ${icon('external', 13)}</a>`,
        ));
        body.append(getRow);
      }
    }

    if (keyMessage) {
      body.append(h(`
        <div class="phase-note" style="margin-bottom:0">${icon(keyMessage.kind === 'ok' ? 'check' : 'alert', 16)}<span>${esc(keyMessage.text)}</span></div>`));
    }
    if (provider.privacyNote) {
      body.append(factRow('shield', 'Privacy:', provider.privacyNote));
    }
  }

  function stepConsent(body: HTMLElement): void {
    body.append(heading('How Parwaz acts — and your control',
      'Parwaz has four modes. It starts in Dry-run, and the two switches below are yours to change now or later in Settings.'));
    const modes = h(`<div style="display:flex;flex-direction:column;gap:var(--sp-2)"></div>`);
    const modeIcons = { 'dry-run': 'flask', background: 'layers', drive: 'hand', guide: 'compass' } as const;
    for (const m of MODES) {
      modes.append(factRow(modeIcons[m.id], `${m.label}.`, m.desc));
    }
    body.append(modes);

    const switches = h(`<div class="card" style="box-shadow:none"></div>`);
    const confirmRow = h(`
      <div class="row">
        <div class="row-text">
          <div class="row-label">Ask before risky steps</div>
          <div class="row-desc">Sending, deleting, paying or closing without saving always needs your OK.</div>
        </div>
      </div>`);
    confirmRow.append(toggle(settings.confirmRisky, (v) => {
      settings.confirmRisky = v;
      saveSettings(settings);
    }, 'Ask before risky steps'));
    const driveRow = h(`
      <div class="row">
        <div class="row-text">
          <div class="row-label">Allow Drive mode</div>
          <div class="row-desc">Drive uses your real mouse and keyboard. Moving the mouse or typing takes control back instantly. Off is the safe default.</div>
        </div>
      </div>`);
    driveRow.append(toggle(settings.allowDrive, (v) => {
      settings.allowDrive = v;
      saveSettings(settings);
    }, 'Allow Drive mode'));
    switches.append(confirmRow, driveRow);
    body.append(
      switches,
      factRow('monitor', 'Your screen.',
        `While a task runs, your screen is sent to ${provider.name} so the model can see where to act. Nothing is captured when no task is running.`),
      factRow('history', 'History stays local.',
        'The last 100 tasks are kept on this PC only, and you can clear them any time.'),
      factRow('stop', 'Stop any time.',
        'Press Esc twice (or click your buddy during Live) and everything stops immediately.'),
    );
  }

  function stepDemo(body: HTMLElement, rerender: () => void): void {
    body.append(heading('Try a dry-run demo',
      'This plans a task and shows each step — it clicks nothing and opens nothing. Watch how a task will look.'));
    const row = h(`<div class="task-input-row"></div>`);
    const input = h(
      `<input class="field" type="text" value="Open Notepad and type a hello note" aria-label="Demo task" autocomplete="off" spellcheck="false" />`,
    ) as HTMLInputElement;
    const runBtn = h(
      `<button class="btn btn-primary" type="button">${icon('play', 16)}Run dry-run</button>`,
    ) as HTMLButtonElement;
    row.append(input, runBtn);
    const log = h(`<div class="step-log" aria-live="polite"></div>`);
    body.append(row, log);
    if (demoDone) {
      log.append(h(
        `<div class="step-line">${icon('check', 14)}<span>Demo finished — nothing was clicked. It is in your history as Simulated.</span></div>`,
      ));
    }

    runBtn.addEventListener('click', () => {
      if (demoRunning) {
        runner.stop();
        return;
      }
      const text = input.value.trim() || 'Open Notepad and type a hello note';
      demoRunning = true;
      demoDone = false;
      input.disabled = true;
      runBtn.innerHTML = `${icon('stop', 16)}Stop`;
      buddy.setState('thinking');
      log.innerHTML = '';
      const entry = addHistory({ text, mode: 'dry-run', status: 'running' });
      const steps: string[] = [];
      void runner.run(text, 'dry-run', (e) => {
        steps.push(e.text);
        log.querySelectorAll('.step-line.is-current').forEach((el) => el.classList.remove('is-current'));
        log.append(h(
          `<div class="step-line is-current">${icon(e.kind === 'done' ? 'check' : 'play', 14)}<span>${esc(e.text)}</span></div>`,
        ));
      }).then((result) => {
        updateHistory(entry.id, {
          status: result === 'done' ? 'simulated' : 'stopped',
          steps,
        });
        demoRunning = false;
        demoDone = result === 'done';
        buddy.setState(result === 'done' ? 'done' : 'stopped');
        rerender();
      });
      rerenderFooter();
    });
  }

  function stepDone(body: HTMLElement): void {
    const keyLine = !provider.keyRequired
      ? 'No key needed'
      : keyStored === 'host'
        ? 'Saved securely on this PC'
        : 'Not saved yet — add it in Settings → Model';
    body.append(
      heading('You are set',
        'Click your buddy to start Live and just talk, or press Ctrl+Space to type. Dry-run stays the default until you pick another mode.'),
      factRow('waveform', 'Live mode:',
        settings.liveEnabled
          ? 'On — click your buddy to start, click again or press Esc twice to stop. Right-click your buddy to type instead.'
          : 'Off — turn it on in Settings → Voice / Live whenever you are ready.'),
      factRow('cpu', 'Provider:', `${provider.name}${settings.model ? ` · ${settings.model}` : ''}`),
      factRow('key', 'API key:', keyLine),
      factRow('shield', 'Safety:',
        `${settings.confirmRisky ? 'Asks before risky steps' : 'Does not ask before risky steps'} · Drive mode ${settings.allowDrive ? 'allowed' : 'off'}`),
      factRow('flask', 'Default mode:', 'Dry-run — plans first, clicks nothing.'),
    );
  }

  // ---------- Frame ----------

  function rerenderFooter(): void {
    footer.innerHTML = '';
    const step = STEPS[stepIndex]?.id ?? 'welcome';

    if (stepIndex > 0 && step !== 'done') {
      const back = h(`<button class="btn btn-ghost" type="button">Back</button>`) as HTMLButtonElement;
      back.disabled = demoRunning;
      back.addEventListener('click', () => {
        stepIndex -= 1;
        render();
      });
      footer.append(back);
    }
    footer.append(h(`<span style="flex:1"></span>`));

    if (step === 'welcome') {
      const skip = h(`<button class="btn btn-ghost" type="button">Skip setup</button>`);
      skip.addEventListener('click', () => finish(true));
      footer.append(skip);
    }
    if (step === 'key' && provider.keyRequired && keyStored !== 'host') {
      const skipKey = h(`<button class="btn btn-ghost" type="button">Skip for now</button>`);
      skipKey.addEventListener('click', () => {
        stepIndex += 1;
        render();
      });
      footer.append(skipKey);
    }
    if (step === 'demo' && !demoDone) {
      const skipDemo = h(`<button class="btn btn-ghost" type="button">Skip demo</button>`) as HTMLButtonElement;
      skipDemo.disabled = demoRunning;
      skipDemo.addEventListener('click', () => {
        stepIndex += 1;
        render();
      });
      footer.append(skipDemo);
    }

    const primaryLabel: Record<StepId, string> = {
      welcome: 'Get started',
      provider: 'Continue',
      key: 'Continue',
      consent: 'I understand',
      demo: 'Continue',
      done: 'Finish',
    };
    const primary = h(
      `<button class="btn btn-primary btn-lg" type="button">${primaryLabel[step]}</button>`,
    ) as HTMLButtonElement;
    primary.disabled = demoRunning || (step === 'demo' && !demoDone);
    primary.addEventListener('click', () => {
      if (step === 'done') {
        finish(false);
        return;
      }
      if (step === 'provider') {
        settings.providerId = provider.id;
        settings.model = provider.defaultModel;
        saveSettings(settings);
      }
      stepIndex += 1;
      render();
    });
    footer.append(primary);
  }

  function render(): void {
    renderProgress();
    const step = STEPS[stepIndex]?.id ?? 'welcome';
    buddy.setState(step === 'done' ? 'done' : 'idle');
    buddy.say(BUDDY_LINES[step], 3200);
    card.innerHTML = '';
    const body = h(`<div style="display:flex;flex-direction:column;gap:var(--sp-4)"></div>`);
    switch (step) {
      case 'welcome': stepWelcome(body); break;
      case 'provider': stepProvider(body); break;
      case 'key': stepKey(body, render); break;
      case 'consent': stepConsent(body); break;
      case 'demo': stepDemo(body, render); break;
      case 'done': stepDone(body); break;
    }
    card.append(body);
    rerenderFooter();
    card.querySelector<HTMLElement>('h2')?.focus({ preventScroll: true });
    scroll.scrollTop = 0;
  }

  render();
}
