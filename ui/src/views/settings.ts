// Settings window: six tabs (ui-spec §7). Controls are real and bound to
// local state (localStorage via store.ts). Phase 1 persistence: brain config
// (config.toml) + client.json through the Tauri shell, API keys in Windows
// Credential Manager. Key VALUES are never stored here — saving a key keeps
// it in memory for the session only and records just that one was provided.
import { Buddy } from '../buddy';
import { icon, type IconName } from '../icons';
import { PROVIDERS, type Provider } from '../providers';
import { loadSettings, saveSettings, type Settings } from '../store';
import { esc, h, modeSegmented, segmented, settingRow, toggle } from './shared';

type TabId = 'model' | 'voice' | 'modes' | 'privacy' | 'shortcut' | 'about';
const TABS: { id: TabId; label: string; icon: IconName }[] = [
  { id: 'model', label: 'Model & Providers', icon: 'cpu' },
  { id: 'voice', label: 'Voice', icon: 'waveform' },
  { id: 'modes', label: 'Modes & Safety', icon: 'shield' },
  { id: 'privacy', label: 'Privacy', icon: 'lock' },
  { id: 'shortcut', label: 'Shortcut', icon: 'keyboard' },
  { id: 'about', label: 'About', icon: 'info' },
];

// Session-only key values (never persisted). Phase 1: Credential Manager.
const sessionKeys = new Map<string, string>();

export function renderSettings(root: HTMLElement, initialTab?: string): void {
  const settings = loadSettings();
  const save = (): void => saveSettings(settings);
  let tab: TabId = TABS.some((t) => t.id === initialTab) ? (initialTab as TabId) : 'model';

  root.innerHTML = '';
  const view = h(`<div class="settings-view"></div>`);
  const sidebar = h(`<aside class="settings-sidebar"><h1>Settings</h1></aside>`);
  const content = h(`<main class="settings-content scroll"></main>`);

  const tabButtons = new Map<TabId, HTMLButtonElement>();
  for (const t of TABS) {
    const b = h(`<button class="tab-btn" type="button" role="tab" aria-selected="${t.id === tab}">${icon(t.icon, 16)}${esc(t.label)}</button>`) as HTMLButtonElement;
    b.addEventListener('click', () => {
      tab = t.id;
      tabButtons.forEach((btn, id) => btn.setAttribute('aria-selected', String(id === tab)));
      renderTab();
    });
    tabButtons.set(t.id, b);
    sidebar.append(b);
  }
  const miniBuddy = new Buddy({ size: 36, bubble: false, pill: false });
  const foot = h(`<div class="sidebar-foot"><span class="pill"><span class="dot dot-ok"></span>Ready</span></div>`);
  foot.prepend(miniBuddy.element);
  sidebar.append(foot);
  view.append(sidebar, content);
  root.append(view);

  function renderTab(): void {
    content.innerHTML = '';
    const inner = h(`<div class="settings-inner"></div>`);
    content.append(inner);
    ({ model: tabModel, voice: tabVoice, modes: tabModes, privacy: tabPrivacy, shortcut: tabShortcut, about: tabAbout })[tab](inner);
    content.scrollTop = 0;
  }

  function head(inner: HTMLElement, title: string, sub: string): void {
    inner.append(h(`<div><h2>${esc(title)}</h2><div class="settings-sub">${esc(sub)}</div></div>`));
  }

  function group(inner: HTMLElement, title: string): HTMLElement {
    inner.append(h(`<div class="group-title">${esc(title)}</div>`));
    const card = h(`<section class="card"></section>`);
    inner.append(card);
    return card;
  }

  // ---------- Model & Providers ----------
  function tabModel(inner: HTMLElement): void {
    head(inner, 'Model & Providers', 'Pick the model that sees your screen and plans each task. Gemini is the recommended free default.');
    const list = h(`<div class="provider-list" role="radiogroup" aria-label="Provider"></div>`);
    inner.append(list);
    const detail = h(`<div></div>`);
    inner.append(detail);

    const renderDetail = (p: Provider): void => {
      detail.innerHTML = '';
      const card = group(detail, `${p.name} settings`);
      // Model picker
      const modelWrap = h(`<div style="min-width:240px"></div>`);
      if (p.models.length > 1) {
        const sel = h(`<select class="field" aria-label="Model"></select>`) as HTMLSelectElement;
        for (const m of p.models) {
          const o = document.createElement('option');
          o.value = m; o.textContent = m;
          if ((settings.model || p.defaultModel) === m) o.selected = true;
          sel.append(o);
        }
        sel.addEventListener('change', () => { settings.model = sel.value; save(); });
        modelWrap.append(sel);
      } else {
        const inp = h(`<input class="field" type="text" aria-label="Model" placeholder="${esc(p.defaultModel || 'Model name')}" value="${esc(settings.providerId === p.id ? settings.model : '')}" />`) as HTMLInputElement;
        inp.addEventListener('change', () => { settings.model = inp.value.trim(); save(); });
        modelWrap.append(inp);
      }
      card.append(settingRow('Model', p.vision ? 'This model can see your screen.' : 'This model cannot see your screen.', modelWrap));

      // API key (masked; value never persisted — see file header)
      if (p.keyRequired) {
        const hasKey = sessionKeys.has(p.id) || settings.keySavedFor.includes(p.id);
        const keyArea = h(`<div style="min-width:300px"></div>`);
        if (hasKey) {
          const row = h(`<div class="key-row"><span class="pill"><span class="dot dot-ok"></span>Saved ••••</span></div>`);
          const replace = h(`<button class="btn btn-secondary btn-sm" type="button">Replace</button>`);
          replace.addEventListener('click', () => {
            sessionKeys.delete(p.id);
            settings.keySavedFor = settings.keySavedFor.filter((x) => x !== p.id);
            save(); renderDetail(p);
          });
          const remove = h(`<button class="btn btn-ghost btn-sm" type="button">Remove</button>`);
          remove.addEventListener('click', () => {
            sessionKeys.delete(p.id);
            settings.keySavedFor = settings.keySavedFor.filter((x) => x !== p.id);
            save(); renderDetail(p);
          });
          row.append(replace, remove);
          keyArea.append(row);
        } else {
          const wrap = h(`<div class="field-wrap"></div>`);
          const inp = h(`<input class="field" type="password" placeholder="Paste your API key" aria-label="API key" autocomplete="off" />`) as HTMLInputElement;
          const eye = h(`<button class="icon-btn" type="button" aria-label="Show key">${icon('eye', 16)}</button>`);
          eye.addEventListener('click', () => {
            inp.type = inp.type === 'password' ? 'text' : 'password';
            eye.innerHTML = icon(inp.type === 'password' ? 'eye' : 'eyeOff', 16);
          });
          wrap.append(inp, eye);
          const saveBtn = h(`<button class="btn btn-primary btn-sm" type="button" style="height:32px">Save key</button>`) as HTMLButtonElement;
          saveBtn.addEventListener('click', () => {
            const v = inp.value.trim();
            if (!v) { inp.focus(); return; }
            sessionKeys.set(p.id, v);
            if (!settings.keySavedFor.includes(p.id)) settings.keySavedFor.push(p.id);
            save();
            inp.value = '';
            renderDetail(p);
          });
          const row = h(`<div class="key-row"></div>`);
          row.append(wrap, saveBtn);
          keyArea.append(row);
        }
        card.append(settingRow('API key', 'Stored in Windows Credential Manager, never in a file. Sent only to this provider.', keyArea));
        if (p.getKeyUrl) {
          const linkRow = h(`<div class="row"><div class="row-text"><div class="row-desc">No key yet?</div></div><a href="${esc(p.getKeyUrl)}" target="_blank" rel="noreferrer">Get a free key ${icon('external', 13)}</a></div>`);
          card.append(linkRow);
        }
      }
      if (p.quotaNote) card.append(settingRow('Free tier', p.quotaNote, h(`<span class="badge badge-free">Free</span>`)));
      if (p.privacyNote) card.append(settingRow('Privacy', p.privacyNote, h(`<span>${icon('shield', 18)}</span>`)));
    };

    const renderList = (): void => {
      list.innerHTML = '';
      for (const p of PROVIDERS) {
        const selected = settings.providerId === p.id;
        const card = h(`
          <button class="radio-card" type="button" role="radio" aria-checked="${selected}">
            <span class="radio-dot"></span>
            <span style="flex:1;min-width:0">
              <span class="provider-head">
                <span class="provider-name">${esc(p.name)}</span>
                ${p.recommended ? '<span class="badge badge-default">Recommended</span>' : ''}
                ${p.free ? '<span class="badge badge-free">Free</span>' : ''}
                ${p.vision ? '<span class="badge badge-vision">Vision</span>' : ''}
                ${p.local ? '<span class="badge">On this PC</span>' : ''}
              </span>
              <span class="provider-notes">${esc(p.quotaNote || p.privacyNote)}</span>
            </span>
          </button>`);
        card.addEventListener('click', () => {
          settings.providerId = p.id;
          settings.model = '';
          save();
          renderList();
          renderDetail(p);
        });
        list.append(card);
      }
    };
    renderList();
    renderDetail(PROVIDERS.find((p) => p.id === settings.providerId) ?? PROVIDERS[0] as Provider);

    const safety = group(inner, 'Safety check');
    const deciderSel = h(`
      <select class="field" style="min-width:240px" aria-label="Safety check model">
        <option value="local">On this computer (offline, free)</option>
        <option value="structured">Same as planner</option>
        <option value="hosted">Hosted safety check</option>
      </select>`) as HTMLSelectElement;
    deciderSel.value = settings.decider;
    deciderSel.addEventListener('change', () => { settings.decider = deciderSel.value; save(); });
    safety.append(settingRow('Safety check model',
      'Checks risky actions and whether steps are done. A hosted check sends the action and frame to that company — only if you pick one here.',
      deciderSel));
  }

  // ---------- Voice ----------
  function tabVoice(inner: HTMLElement): void {
    head(inner, 'Voice', 'Hold Ctrl+Space anywhere and speak. Typing always works too.');
    const card = group(inner, 'Push-to-talk');
    card.append(settingRow('Talk shortcut', 'Change it in the Shortcut tab.',
      h(`<span><span class="keycap">${esc(settings.shortcutTalk.split('+')[0] ?? 'Ctrl')}</span> + <span class="keycap">${esc(settings.shortcutTalk.split('+').slice(1).join('+') || 'Space')}</span></span>`)));
    const micTest = h(`<button class="btn btn-secondary btn-sm" type="button">${icon('mic', 14)}Hold to test mic</button>`);
    const wave = h(`<span class="wave" hidden><span></span><span></span><span></span><span></span><span></span></span>`);
    const micWrap = h(`<span style="display:inline-flex;gap:8px;align-items:center"></span>`);
    micWrap.append(wave, micTest);
    micTest.addEventListener('pointerdown', () => { wave.hidden = false; });
    micTest.addEventListener('pointerup', () => { wave.hidden = true; });
    micTest.addEventListener('pointerleave', () => { wave.hidden = true; });
    card.append(settingRow('Microphone test', 'The mic opens only while you hold this button.', micWrap));

    const sttCard = group(inner, 'Speech to text');
    const sttSel = h(`
      <select class="field" style="min-width:240px" aria-label="Speech to text engine">
        <option value="local">On this PC (private, free)</option>
        <option value="gemini">Google Gemini</option>
        <option value="openai">OpenAI</option>
        <option value="off">Off — type only</option>
      </select>`) as HTMLSelectElement;
    sttSel.value = settings.stt;
    sttSel.addEventListener('change', () => { settings.stt = sttSel.value; save(); });
    sttCard.append(settingRow('Engine', 'With a local engine your voice stays on this PC. The text of your request still goes to your planner model.', sttSel));
    const langSel = h(`
      <select class="field" style="min-width:240px" aria-label="Spoken language">
        <option value="">Auto-detect</option>
        <option value="en">English</option>
        <option value="ur">Urdu</option>
        <option value="hi">Hindi</option>
        <option value="es">Spanish</option>
        <option value="ar">Arabic</option>
      </select>`) as HTMLSelectElement;
    langSel.value = settings.sttLanguage;
    langSel.addEventListener('change', () => { settings.sttLanguage = langSel.value; save(); });
    sttCard.append(settingRow('Spoken language', 'The language you speak in. Commands stay in English.', langSel));
    sttCard.append(settingRow('Spoken replies', 'Replies are written in the speech bubble for now. Spoken replies arrive in an update.',
      toggle(false, () => undefined, 'Spoken replies', true)));
  }

  // ---------- Modes & Safety ----------
  function tabModes(inner: HTMLElement): void {
    head(inner, 'Modes & Safety', 'How Parwaz acts, and when it must ask first. Esc twice stops everything, in every mode.');
    const card = group(inner, 'Modes');
    card.append(settingRow('Default mode', 'The mode new tasks start in. Dry-run clicks nothing.',
      modeSegmented(settings.defaultMode, (m) => { settings.defaultMode = m; save(); }, { driveAllowed: settings.allowDrive })));
    card.append(settingRow('Allow Drive mode', 'Drive uses your real mouse and keyboard. You take over by moving the mouse or typing.',
      toggle(settings.allowDrive, (v) => { settings.allowDrive = v; save(); renderTab(); }, 'Allow Drive mode')));

    const safety = group(inner, 'Safety');
    safety.append(settingRow('Ask before risky actions', 'Parwaz asks before sending, deleting, paying, or entering a password.',
      toggle(settings.confirmRisky, (v) => { settings.confirmRisky = v; save(); }, 'Ask before risky actions')));
    safety.append(settingRow('Safety check', 'Check mutating actions before they run. Deny rules always apply.',
      toggle(settings.riskCheck, (v) => { settings.riskCheck = v; save(); }, 'Safety check')));
    const turns = h(`<input class="field" type="number" min="0" max="50" value="${settings.maxTurns}" aria-label="Max steps" />`) as HTMLInputElement;
    turns.addEventListener('change', () => { settings.maxTurns = Math.max(0, Number(turns.value) || 0); save(); });
    safety.append(settingRow('Max steps per task', '0 uses the mode default (6, or 10 in Drive).', turns));
    const secs = h(`<input class="field" type="number" min="10" max="1800" step="10" value="${settings.maxSeconds}" aria-label="Max seconds" />`) as HTMLInputElement;
    secs.addEventListener('change', () => { settings.maxSeconds = Math.max(10, Number(secs.value) || 120); save(); });
    safety.append(settingRow('Max seconds per task', 'A task stops on its own after this long.', secs));

    const comp = group(inner, 'Companion');
    const preview = new Buddy({ size: 72, bubble: true, pill: false });
    const previewRow = h(`<div class="row"><div class="row-text"><div class="row-label">Parwaz is always with you</div><div class="row-desc">Click Parwaz — go on. The companion never disappears; it only rests in its corner.</div></div></div>`);
    previewRow.append(preview.element);
    comp.append(previewRow);
    comp.append(settingRow('Perch side', 'Where Parwaz rests above the taskbar.',
      segmented([{ id: 'left', label: 'Left' }, { id: 'right', label: 'Right' }], settings.perchSide,
        (v) => { settings.perchSide = v; save(); }, 'Perch side')));
    comp.append(settingRow('Idle antics', 'How often Parwaz waves, hops and spins while waiting.',
      segmented([{ id: 'calm', label: 'Calm' }, { id: 'normal', label: 'Normal' }, { id: 'playful', label: 'Playful' }], settings.antics,
        (v) => { settings.antics = v; save(); }, 'Idle antics')));
    comp.append(settingRow('Flight speed', 'How fast Parwaz flies to each target.',
      segmented([{ id: 'slow', label: 'Slow' }, { id: 'normal', label: 'Normal' }, { id: 'fast', label: 'Fast' }], settings.flightSpeed,
        (v) => { settings.flightSpeed = v; save(); }, 'Flight speed')));
    comp.append(settingRow('Speech bubble', 'Quiet shows only answers, done and errors — no giggle lines.',
      segmented([{ id: 'normal', label: 'Normal' }, { id: 'quiet', label: 'Quiet' }], settings.bubbleVerbosity,
        (v) => { settings.bubbleVerbosity = v; save(); }, 'Speech bubble')));
    comp.append(settingRow('Let the model see Parwaz', 'Off keeps the buddy and command bar out of screen capture (and out of screenshots).',
      toggle(settings.letModelSeeParwaz, (v) => { settings.letModelSeeParwaz = v; save(); }, 'Let the model see Parwaz')));
  }

  // ---------- Privacy ----------
  function tabPrivacy(inner: HTMLElement): void {
    head(inner, 'Privacy', 'Exactly what leaves this computer, and who receives it. No telemetry, ever.');
    const card = group(inner, 'What Parwaz shares');
    card.append(settingRow('Capture', 'Private mode shares only the one app you pick, and never falls back to the whole screen.',
      segmented([{ id: 'screen', label: 'Whole screen' }, { id: 'app', label: 'Private: one app' }], settings.shareScope,
        (v) => { settings.shareScope = v; save(); }, 'Capture scope')));
    const provider = PROVIDERS.find((p) => p.id === settings.providerId);
    card.append(settingRow('Screen goes to', provider?.local
      ? 'Nothing leaves this computer with your current provider.'
      : `While a task runs, your screen and request go to ${provider?.name ?? 'your provider'}. Password fields are never read or sent.`,
      h(`<span class="pill"><span class="dot ${provider?.local ? 'dot-ok' : 'dot-hold'}"></span>${esc(provider?.name ?? '—')}</span>`)));
    const displaySel = h(`
      <select class="field" style="min-width:220px" aria-label="Display">
        <option value="cursor">Display under cursor</option>
        <option value="1">Display 1</option>
        <option value="2">Display 2</option>
      </select>`) as HTMLSelectElement;
    displaySel.value = settings.display;
    displaySel.addEventListener('change', () => { settings.display = displaySel.value; save(); });
    card.append(settingRow('Display', 'Full-screen capture uses the primary monitor; Private mode uses the monitor showing your app.', displaySel));

    const data = group(inner, 'Your data');
    data.append(settingRow('Keep session timing logs', 'Logs stay on this PC and help diagnose problems.',
      toggle(settings.logSessions, (v) => { settings.logSessions = v; save(); }, 'Keep session timing logs')));
    const reset = h(`<button class="btn btn-secondary btn-sm" type="button">Reset consent</button>`);
    const resetNote = h(`<span class="note"></span>`);
    reset.addEventListener('click', () => { resetNote.textContent = 'Parwaz will ask again before the next task.'; });
    const resetWrap = h(`<span style="display:inline-flex;gap:8px;align-items:center"></span>`);
    resetWrap.append(resetNote, reset);
    data.append(settingRow('Consent', 'Before the first frame is shared, Parwaz names every recipient and asks. Reset to be asked again.', resetWrap));
    data.append(settingRow('History', 'The last 100 tasks are kept on this PC only. Nothing is uploaded.',
      h(`<span class="badge">Last 100 tasks</span>`)));
  }

  // ---------- Shortcut ----------
  function tabShortcut(inner: HTMLElement): void {
    head(inner, 'Shortcut', 'Global keys that work in any app.');
    const card = group(inner, 'Keys');
    const recorder = (current: string, apply: (v: string) => void): HTMLButtonElement => {
      const b = h(`<button class="btn btn-secondary btn-sm recorder" type="button">${esc(current)}</button>`) as HTMLButtonElement;
      b.addEventListener('click', () => {
        b.textContent = 'Press keys…';
        b.classList.add('recording');
        const onKey = (e: KeyboardEvent): void => {
          e.preventDefault();
          if (['Control', 'Shift', 'Alt', 'Meta'].includes(e.key)) return;
          window.removeEventListener('keydown', onKey, true);
          b.classList.remove('recording');
          if (e.key === 'Escape') { b.textContent = current; return; }
          const parts: string[] = [];
          if (e.ctrlKey) parts.push('Ctrl');
          if (e.altKey) parts.push('Alt');
          if (e.shiftKey) parts.push('Shift');
          if (e.metaKey) parts.push('Win');
          if (parts.length === 0) { b.textContent = 'Add Ctrl or Alt'; return; }
          parts.push(e.key === ' ' ? 'Space' : e.key.length === 1 ? e.key.toUpperCase() : e.key);
          const combo = parts.join('+');
          b.textContent = combo;
          apply(combo);
        };
        window.addEventListener('keydown', onKey, true);
      });
      return b;
    };
    card.append(settingRow('Talk (hold)', 'Hold to talk, release to send. A quick tap opens the command bar. Note: Ctrl+Space can clash with some keyboard language switching.',
      recorder(settings.shortcutTalk, (v) => { settings.shortcutTalk = v; save(); })));
    card.append(settingRow('Open command bar', 'Tap to open or close the command bar.',
      recorder(settings.shortcutOpen, (v) => { settings.shortcutOpen = v; save(); })));
    card.append(settingRow('Stop everything', 'Fixed for safety — it cannot be rebound.',
      h(`<span><span class="keycap">Esc</span> <span class="keycap">Esc</span></span>`)));
    const restore = h(`<button class="btn btn-ghost btn-sm" type="button">Restore defaults</button>`);
    restore.addEventListener('click', () => {
      settings.shortcutTalk = 'Ctrl+Space';
      settings.shortcutOpen = 'Ctrl+Shift+Space';
      save(); renderTab();
    });
    card.append(settingRow('Defaults', 'Ctrl+Space to talk, Ctrl+Shift+Space for the command bar.', restore));

    const app = group(inner, 'App');
    app.append(settingRow('Start Parwaz at sign-in', 'Parwaz waits in the tray with the buddy on screen.',
      toggle(settings.startAtSignIn, (v) => { settings.startAtSignIn = v; save(); }, 'Start Parwaz at sign-in')));
    app.append(settingRow('Check for updates daily', 'Updates install only when you say so.',
      toggle(settings.checkUpdates, (v) => { settings.checkUpdates = v; save(); }, 'Check for updates daily')));
  }

  // ---------- About ----------
  function tabAbout(inner: HTMLElement): void {
    const hero = h(`<div class="about-hero"></div>`);
    const heroBuddy = new Buddy({ size: 96, bubble: true, pill: false });
    hero.append(heroBuddy.element, h(`
      <div>
        <h2>Parwaz</h2>
        <div class="note">Version 0.1.0 · Talk. It clicks. On Windows.</div>
      </div>`));
    inner.append(hero);
    const card = group(inner, 'About');
    card.append(settingRow('Built on Freefall', 'Parwaz is built on the open-source Freefall agent (MIT licence). No account, no sign-in, no telemetry.',
      h(`<span class="badge">MIT</span>`)));
    const check = h(`<button class="btn btn-secondary btn-sm" type="button">${icon('refresh', 14)}Check for updates</button>`);
    const checkNote = h(`<span class="note"></span>`);
    check.addEventListener('click', () => { checkNote.textContent = 'You are on version 0.1.0.'; });
    const checkWrap = h(`<span style="display:inline-flex;gap:8px;align-items:center"></span>`);
    checkWrap.append(checkNote, check);
    card.append(settingRow('Updates', 'Parwaz ships unsigned for now; Windows may show a SmartScreen prompt on first install.', checkWrap));
    card.append(settingRow('Your keys', 'API keys live in Windows Credential Manager and are handed only to the brain Parwaz starts.',
      h(`<span>${icon('key', 18)}</span>`)));
  }

  renderTab();
}
