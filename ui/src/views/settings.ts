// Settings window (all-phases integration). Controls are bound to
// store.ts settings: saved locally at once and synced to the host via
// invoke('save_settings', {settings}) debounced (store.ts), so the brain
// config follows. On open, get_settings hydrates from the host when it
// answers. API keys go to the host only — set_api_key / has_api_key /
// delete_api_key {provider} (Windows Credential Manager); the UI claims
// "saved" only when the host confirms, otherwise it says plainly the key
// is session-only. Theme is light by default, synced across windows.
import { APP_VERSION, inTauri, invokeRaw, showWindow } from '../bridge';
import { Buddy } from '../buddy';
import { icon, type IconName } from '../icons';
import {
  LIVE_PHASE_LABEL, LIVE_PROVIDERS, getLiveState, installLiveListener,
  isLiveActivePhase, listMicDevices, livePrivacyLines, liveProvider,
  setLiveMicDevice, startLiveSession, stopLiveSession,
  type LivePhase, type LiveProviderId,
} from '../live';
import { PROVIDERS, type Provider } from '../providers';
import { applyTheme, loadSettings, saveSettings, type Settings, type Theme } from '../store';
import {
  UPDATE_STRINGS, checkForUpdates, installUpdate, type UpdateCheck,
} from '../updater';
import { renderBuddySettings } from './buddy-settings';
import { mountLogsNavBadge, renderLogs } from './logs';
import { resetOnboarding } from './onboarding';
import { esc, h, modeSegmented, segmented, settingRow, toggle } from './shared';

type TabId = 'general' | 'buddy' | 'model' | 'voice' | 'modes' | 'privacy' | 'shortcut' | 'logs' | 'about';
const TABS: { id: TabId; label: string; icon: IconName }[] = [
  { id: 'general', label: 'General', icon: 'settings' },
  { id: 'buddy', label: 'Buddy', icon: 'smile' },
  { id: 'model', label: 'Model', icon: 'cpu' },
  { id: 'voice', label: 'Voice / Live', icon: 'waveform' },
  { id: 'modes', label: 'Modes & Safety', icon: 'shield' },
  { id: 'privacy', label: 'Privacy', icon: 'lock' },
  { id: 'shortcut', label: 'Shortcuts', icon: 'keyboard' },
  { id: 'logs', label: 'Logs', icon: 'layers' },
  { id: 'about', label: 'About', icon: 'info' },
];

// Session-only key values: used ONLY when the host cannot store the key
// (browser preview / set_api_key unregistered) and labelled as such.
const sessionKeys = new Map<string, string>();
// Host-confirmed saved keys (has_api_key / list_api_key_status).
const hostKeys = new Map<string, boolean>();

export function renderSettings(root: HTMLElement, initialTab?: string): void {
  const settings: Settings = loadSettings();
  const save = (): void => saveSettings(settings);
  // Default open tab stays Model (the one thing every user must set up);
  // General is first in the list and holds Appearance.
  let tab: TabId = initialTab === 'live' ? 'voice'
    : TABS.some((t) => t.id === initialTab) ? (initialTab as TabId) : 'model';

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
    // Error-count badge on the Logs tab (hidden in browser preview and
    // when there are no errors); lives as long as the settings window.
    if (t.id === 'logs') mountLogsNavBadge(b);
  }

  // Theme switch pinned in the sidebar: visible from every tab, instant.
  const setTheme = (theme: Theme): void => {
    settings.theme = theme;
    applyTheme(theme);
    save();
    view.querySelectorAll<HTMLButtonElement>('[data-theme-option]').forEach((b) => {
      b.setAttribute('aria-pressed', String(b.dataset.themeOption === theme));
    });
  };
  const themeSwitch = (extraClass = ''): HTMLElement => {
    const el = h(`<div class="segmented theme-switch ${extraClass}" role="group" aria-label="Appearance"></div>`);
    for (const opt of [{ id: 'light', label: 'Light' }, { id: 'dark', label: 'Dark' }] as const) {
      const b = h(`<button type="button" data-theme-option="${opt.id}" aria-pressed="${settings.theme === opt.id}">${opt.label}</button>`) as HTMLButtonElement;
      b.addEventListener('click', () => setTheme(opt.id));
      el.append(b);
    }
    return el;
  };

  const miniBuddy = new Buddy({ size: 36, bubble: false, pill: false });
  const foot = h(`<div class="sidebar-foot"></div>`);
  const buddyRow = h(`<div class="buddy-row"><span class="pill"><span class="dot dot-ok"></span>Ready</span></div>`);
  buddyRow.prepend(miniBuddy.element);
  foot.append(themeSwitch(), buddyRow);
  sidebar.append(foot);
  view.append(sidebar, content);
  root.append(view);

  let tabDispose: (() => void) | null = null;
  function renderTab(): void {
    tabDispose?.();
    tabDispose = null;
    content.innerHTML = '';
    const inner = h(`<div class="settings-inner"></div>`);
    content.append(inner);
    ({
      general: tabGeneral, buddy: tabBuddy, model: tabModel, voice: tabVoice,
      modes: tabModes, privacy: tabPrivacy, shortcut: tabShortcut, logs: tabLogs, about: tabAbout,
    })[tab](inner);
    content.scrollTop = 0;
  }

  // Hydrate from the host (source of truth for the brain config) and
  // learn which keys are already saved, then re-render once.
  void (async () => {
    const [hostSettings, keyStatus] = await Promise.all([
      invokeRaw<Partial<Settings>>('get_settings'),
      invokeRaw<Record<string, boolean>>('list_api_key_status'),
    ]);
    let changed = false;
    if (hostSettings.ok && hostSettings.value && typeof hostSettings.value === 'object') {
      Object.assign(settings, hostSettings.value);
      if (settings.theme !== 'dark') settings.theme = 'light';
      applyTheme(settings.theme);
      changed = true;
    }
    if (keyStatus.ok && keyStatus.value) {
      for (const [id, has] of Object.entries(keyStatus.value)) hostKeys.set(id, has === true);
      changed = true;
    }
    if (changed) renderTab();
  })();

  function head(inner: HTMLElement, title: string, sub: string): void {
    inner.append(h(`<div><h2>${esc(title)}</h2><div class="settings-sub">${esc(sub)}</div></div>`));
  }

  function group(inner: HTMLElement, title: string): HTMLElement {
    inner.append(h(`<div class="group-title">${esc(title)}</div>`));
    const card = h(`<section class="card"></section>`);
    inner.append(card);
    return card;
  }

  /** Info banner (safety / honesty notes). */
  function phaseNote(inner: HTMLElement, title: string, text: string): void {
    inner.append(h(
      `<div class="phase-note">${icon('info', 16)}<span><strong>${esc(title)}.</strong> ${esc(text)}</span></div>`,
    ));
  }

  /** Label + helper above, wide control below — never clipped at 760px. */
  function stackRow(label: string, desc: string, control: HTMLElement): HTMLElement {
    const row = h(`
      <div class="setting-stack">
        <div class="row-text">
          <div class="row-label">${esc(label)}</div>
          ${desc ? `<div class="row-desc">${esc(desc)}</div>` : ''}
        </div>
      </div>`);
    row.append(control);
    return row;
  }

  const controlWrap = (el: HTMLElement, wide = false): HTMLElement => {
    const wrap = h(`<div class="${wide ? 'setting-control-wide' : 'setting-control'}"></div>`);
    wrap.append(el);
    return wrap;
  };

  // ---------- General ----------
  function tabGeneral(inner: HTMLElement): void {
    head(inner, 'General', 'Appearance, your companion, and how Parwaz starts.');

    const appearance = group(inner, 'Appearance');
    appearance.append(stackRow('Theme',
      'Light is the default. Your choice applies to every Parwaz window right away and is remembered.',
      controlWrap(themeSwitch())));

    const comp = group(inner, 'Companion');
    const preview = new Buddy({ size: 72, bubble: true, pill: false });
    const previewRow = h(`<div class="row"><div class="row-text"><div class="row-label">${esc(preview.name)} is always with you</div><div class="row-desc">Click ${esc(preview.name)} — go on. The companion never disappears; it only rests in its corner. Pick a different buddy or color in the Buddy tab.</div></div></div>`);
    previewRow.append(preview.element);
    comp.append(previewRow);
    comp.append(stackRow('Where Parwaz rests', 'The corner above the taskbar.',
      segmented([{ id: 'left', label: 'Left' }, { id: 'right', label: 'Right' }], settings.perchSide,
        (v) => { settings.perchSide = v; save(); }, 'Where Parwaz rests')));
    comp.append(stackRow('Idle antics', 'How often Parwaz waves, hops and spins while waiting.',
      segmented([{ id: 'calm', label: 'Calm' }, { id: 'normal', label: 'Normal' }, { id: 'playful', label: 'Playful' }], settings.antics,
        (v) => { settings.antics = v; save(); }, 'Idle antics')));
    comp.append(stackRow('Flight speed', 'How fast Parwaz flies to each target.',
      segmented([{ id: 'slow', label: 'Slow' }, { id: 'normal', label: 'Normal' }, { id: 'fast', label: 'Fast' }], settings.flightSpeed,
        (v) => { settings.flightSpeed = v; save(); }, 'Flight speed')));
    comp.append(stackRow('Speech bubble', 'Quiet shows only answers, done and errors — no giggle lines.',
      segmented([{ id: 'normal', label: 'Normal' }, { id: 'quiet', label: 'Quiet' }], settings.bubbleVerbosity,
        (v) => { settings.bubbleVerbosity = v; save(); }, 'Speech bubble')));
    comp.append(settingRow('Let the model see Parwaz', 'Off keeps the buddy and command bar out of screen capture (and out of screenshots).',
      toggle(settings.letModelSeeParwaz, (v) => { settings.letModelSeeParwaz = v; save(); }, 'Let the model see Parwaz')));

    const app = group(inner, 'App');
    app.append(settingRow('Start Parwaz when I sign in to Windows',
      'Your buddy is ready as soon as you sign in.',
      toggle(settings.startAtSignIn, (v) => { settings.startAtSignIn = v; save(); }, 'Start Parwaz at sign-in')));
    app.append(settingRow('Check for updates every day',
      'Updates install only when you say so.',
      toggle(settings.checkUpdates, (v) => { settings.checkUpdates = v; save(); }, 'Check for updates daily')));
    updatesSection(inner);
  }

  // ---------- Buddy ----------
  function tabBuddy(inner: HTMLElement): void {
    head(inner, 'Buddy', 'Choose who sits on your desktop, give it a color, or create your own.');
    const host = h(`<div></div>`);
    inner.append(host);
    tabDispose = renderBuddySettings(host);
  }

  // ---------- Updates (General + About share this) ----------
  function updatesSection(inner: HTMLElement): void {
    const card = group(inner, 'Updates');
    const status = h(`<span class="note" role="status"></span>`);
    const checkBtn = h(`<button class="btn btn-secondary btn-sm" type="button">${icon('refresh', 14)}${esc(UPDATE_STRINGS.checkButton)}</button>`) as HTMLButtonElement;
    const installBtn = h(`<button class="btn btn-primary btn-sm" type="button" hidden>${icon('download', 14)}${esc(UPDATE_STRINGS.installButton)}</button>`) as HTMLButtonElement;
    let pending: UpdateCheck | null = null;
    checkBtn.addEventListener('click', () => {
      checkBtn.disabled = true;
      installBtn.hidden = true;
      status.textContent = UPDATE_STRINGS.checking;
      void checkForUpdates().then((r) => {
        pending = r;
        status.textContent = r.message
          + (r.state === 'available' && r.notes ? ` ${r.notes}` : '');
        installBtn.hidden = !(r.state === 'available' && r.update);
        checkBtn.disabled = false;
      });
    });
    installBtn.addEventListener('click', () => {
      if (!pending?.update) return;
      installBtn.disabled = true;
      checkBtn.disabled = true;
      status.textContent = UPDATE_STRINGS.downloading;
      void installUpdate(pending.update, (prog) => {
        status.textContent = prog.phase === 'installing'
          ? UPDATE_STRINGS.installing
          : prog.percent !== null
            ? UPDATE_STRINGS.downloadingPercent(prog.percent)
            : UPDATE_STRINGS.downloading;
      }).catch((e: unknown) => {
        console.warn('[parwaz] update install failed', e);
        status.textContent = UPDATE_STRINGS.failed;
        installBtn.disabled = false;
        checkBtn.disabled = false;
      });
    });
    const controls = h(`<span style="display:inline-flex;gap:8px;align-items:center;flex-wrap:wrap"></span>`);
    controls.append(status, installBtn, checkBtn);
    card.append(settingRow('Parwaz updates',
      `You are on version ${APP_VERSION}. Updates are signed and install in place; Parwaz restarts when done.`,
      controls));
  }

  // ---------- Model ----------
  function tabModel(inner: HTMLElement): void {
    head(inner, 'Model',
      'The model sees your screen and plans each task. Pick a provider and its setup opens right under it. Gemini is free and recommended.');

    const GROUPS: { id: Provider['group'] | 'trial-paid'; title: string }[] = [
      { id: 'free', title: 'Free — start here' },
      { id: 'trial-paid', title: 'Trial or paid' },
      { id: 'local', title: 'On this PC — nothing leaves your computer' },
    ];
    const inGroup = (p: Provider, id: string): boolean =>
      id === 'trial-paid' ? p.group === 'trial' || p.group === 'paid' : p.group === id;

    const list = h(`<div class="provider-list" role="radiogroup" aria-label="Provider"></div>`);
    inner.append(list);

    const badgesFor = (p: Provider): string => [
      p.recommended ? '<span class="badge badge-default">Recommended</span>' : '',
      p.free ? '<span class="badge badge-free">Free</span>' : '',
      p.vision ? '<span class="badge badge-vision">Vision</span>' : '',
      p.local ? '<span class="badge">On this PC</span>' : '',
      !p.keyRequired && !p.local ? '<span class="badge">No key needed</span>' : '',
    ].join('');

    /** Setup panel rendered directly under the selected provider card. */
    const setupPanel = (p: Provider): HTMLElement => {
      const panel = h(`<div class="provider-setup"></div>`);

      // Model picker
      const modelField = h(`<div class="setup-field"><label class="setup-label">Model</label></div>`);
      if (p.models.length > 0) {
        const sel = h(`<select class="field" aria-label="Model"></select>`) as HTMLSelectElement;
        for (const m of p.models) {
          const o = document.createElement('option');
          o.value = m; o.textContent = m;
          if ((settings.model || p.defaultModel) === m) o.selected = true;
          sel.append(o);
        }
        sel.addEventListener('change', () => { settings.model = sel.value; save(); });
        modelField.append(sel);
      } else {
        const inp = h(`<input class="field" type="text" aria-label="Model" placeholder="${esc(p.defaultModel || 'Type the model name')}" value="${esc(settings.providerId === p.id ? settings.model : '')}" />`) as HTMLInputElement;
        inp.addEventListener('change', () => { settings.model = inp.value.trim(); save(); });
        modelField.append(inp);
      }
      modelField.append(h(`<div class="setup-help">${p.vision
        ? 'This model can see your screen, so Parwaz can point and click.'
        : 'This model cannot see your screen, so it can only plan — it cannot point or click.'}</div>`));
      panel.append(modelField);

      // API key: saved by the host (set_api_key -> Windows Credential
      // Manager) and only claimed saved when it confirms. If the host
      // cannot store it, the key is session-only and labelled so.
      if (p.keyRequired) {
        const keyField = h(`<div class="setup-field"><label class="setup-label">API key</label></div>`);
        const keyNote = h(`<div class="setup-help" role="status"></div>`);
        const savedOnHost = hostKeys.get(p.id) === true;
        if (savedOnHost || sessionKeys.has(p.id)) {
          const row = h(`<div class="key-row"><span class="pill"><span class="dot dot-ok"></span>${savedOnHost
            ? 'Key saved on this PC'
            : 'Key ready for this session only — not saved'}</span></div>`);
          const replace = h(`<button class="btn btn-secondary btn-sm" type="button">Replace</button>`);
          replace.addEventListener('click', () => {
            sessionKeys.delete(p.id);
            hostKeys.set(p.id, false);
            renderList(false);
          });
          const remove = h(`<button class="btn btn-ghost btn-sm" type="button">Remove</button>`);
          remove.addEventListener('click', () => {
            sessionKeys.delete(p.id);
            void invokeRaw('delete_api_key', { provider: p.id }).then((r) => {
              hostKeys.set(p.id, r.ok ? false : hostKeys.get(p.id) === true);
              renderList(false);
            });
          });
          row.append(replace, remove);
          keyField.append(row);
        } else {
          const wrap = h(`<div class="field-wrap"></div>`);
          const inp = h(`<input class="field" type="password" placeholder="Paste your ${esc(p.name)} API key" aria-label="API key" autocomplete="off" spellcheck="false" />`) as HTMLInputElement;
          const eye = h(`<button class="icon-btn" type="button" aria-label="Show key">${icon('eye', 16)}</button>`);
          eye.addEventListener('click', () => {
            inp.type = inp.type === 'password' ? 'text' : 'password';
            eye.innerHTML = icon(inp.type === 'password' ? 'eye' : 'eyeOff', 16);
            eye.setAttribute('aria-label', inp.type === 'password' ? 'Show key' : 'Hide key');
          });
          wrap.append(inp, eye);
          const useBtn = h(`<button class="btn btn-primary" type="button">Save key</button>`) as HTMLButtonElement;
          const useKey = (): void => {
            const v = inp.value.trim();
            if (!v) { inp.focus(); return; }
            useBtn.disabled = true;
            keyNote.textContent = 'Saving…';
            void invokeRaw('set_api_key', { provider: p.id, key: v }).then((r) => {
              inp.value = '';
              if (r.ok) {
                hostKeys.set(p.id, true);
                sessionKeys.delete(p.id);
                renderList(false);
              } else {
                // Honest fallback: keep for this session, say not saved.
                sessionKeys.set(p.id, v);
                hostKeys.set(p.id, false);
                renderList(false);
              }
            });
          };
          useBtn.addEventListener('click', useKey);
          inp.addEventListener('keydown', (e) => { if (e.key === 'Enter') useKey(); });
          const row = h(`<div class="key-row"></div>`);
          row.append(wrap, useBtn);
          keyField.append(row);
          if (p.getKeyUrl) {
            const getRow = h(`<div class="get-key-row"><span class="setup-help">No key yet?</span></div>`);
            getRow.append(h(
              `<a class="btn btn-secondary btn-sm" href="${esc(p.getKeyUrl)}" target="_blank" rel="noreferrer">Get a ${p.free ? 'free ' : ''}key ${icon('external', 13)}</a>`,
            ));
            keyField.append(getRow);
          }
          // Ask the host once whether a key is already saved.
          if (!hostKeys.has(p.id) && inTauri()) {
            void invokeRaw<boolean>('has_api_key', { provider: p.id }).then((r) => {
              if (r.ok) {
                hostKeys.set(p.id, r.value === true);
                if (r.value === true) renderList(false);
              }
            });
          }
        }
        keyNote.textContent = savedOnHost
          ? `Stored in Windows Credential Manager, never in a file, and sent only to ${p.name}.`
          : sessionKeys.has(p.id)
            ? 'Not saved: secure storage was not available, so this key is kept only until Parwaz closes. Add it again after restarting.'
            : `Saved in Windows Credential Manager, never in a file, and sent only to ${p.name}.`;
        keyField.append(keyNote);
        if (p.badges.some((b) => /account id/i.test(b)) || p.id === 'cloudflare') {
          const acctField = h(`<div class="setup-field"><label class="setup-label">Account ID</label></div>`);
          const acct = h(`<input class="field" type="text" aria-label="Account ID" placeholder="Your ${esc(p.name)} account ID" value="${esc(settings.providerAccountId)}" autocomplete="off" spellcheck="false" />`) as HTMLInputElement;
          acct.addEventListener('change', () => {
            settings.providerAccountId = acct.value.trim();
            save();
          });
          acctField.append(acct, h(`<div class="setup-help">This provider needs your account ID as well as the key. It is an identifier, not a secret.</div>`));
          keyField.append(acctField);
        }
        panel.append(keyField);
      } else {
        panel.append(h(
          `<div class="setup-field"><div class="key-row"><span class="pill"><span class="dot dot-ok"></span>No API key needed</span></div></div>`,
        ));
      }

      // Test connection (host pings the provider with the saved key).
      const testField = h(`<div class="setup-field"></div>`);
      const testBtn = h(`<button class="btn btn-secondary btn-sm" type="button">${icon('refresh', 14)}Test connection</button>`) as HTMLButtonElement;
      const testNote = h(`<span class="setup-help" role="status"></span>`);
      testBtn.addEventListener('click', () => {
        testBtn.disabled = true;
        testNote.textContent = `Testing ${p.name}…`;
        void invokeRaw<{ ok?: boolean; message?: string }>('test_provider_connection', {
          provider: p.id,
          model: settings.model || p.defaultModel || null,
        }).then((r) => {
          testBtn.disabled = false;
          if (r.ok) {
            testNote.textContent = r.value?.message
              ?? (r.value?.ok === false ? 'The provider refused the test.' : 'Connection works.');
          } else {
            testNote.textContent = r.missing
              ? 'Connection testing is not available in this build yet.'
              : r.error ?? 'The connection test failed.';
          }
        });
      });
      const testRow = h(`<div class="key-row"></div>`);
      testRow.append(testBtn, testNote);
      testField.append(testRow);
      panel.append(testField);

      // Extra catalog badges + quota / privacy facts
      const extraBadges = p.badges.filter(
        (b) => !['Free', 'Vision', 'Recommended', 'Local'].includes(b),
      );
      if (extraBadges.length > 0) {
        panel.append(h(
          `<div class="setup-badges">${extraBadges.map((b) => `<span class="badge">${esc(b)}</span>`).join('')}</div>`,
        ));
      }
      const facts = h(`<div class="setup-facts"></div>`);
      if (p.quotaNote) {
        facts.append(h(`<div class="setup-fact">${icon('info', 15)}<span><strong>${p.free ? 'Free tier: ' : 'Cost: '}</strong>${esc(p.quotaNote)}</span></div>`));
      }
      if (p.privacyNote) {
        facts.append(h(`<div class="setup-fact">${icon('shield', 15)}<span><strong>Privacy: </strong>${esc(p.privacyNote)}</span></div>`));
      }
      if (facts.childElementCount > 0) panel.append(facts);
      return panel;
    };

    const renderList = (scrollToSelected: boolean): void => {
      list.innerHTML = '';
      let selectedItem: HTMLElement | null = null;
      for (const g of GROUPS) {
        const providers = PROVIDERS.filter((p) => inGroup(p, g.id));
        if (providers.length === 0) continue;
        list.append(h(`<div class="provider-group-title">${esc(g.title)}</div>`));
        for (const p of providers) {
          const selected = settings.providerId === p.id;
          const item = h(`<div class="provider-item${selected ? ' is-open' : ''}"></div>`);
          const card = h(`
            <button class="radio-card" type="button" role="radio" aria-checked="${selected}" aria-expanded="${selected}">
              <span class="radio-dot"></span>
              <span style="flex:1;min-width:0">
                <span class="provider-head">
                  <span class="provider-name">${esc(p.name)}</span>${badgesFor(p)}
                </span>
                <span class="provider-notes">${esc(p.quotaNote || p.privacyNote)}</span>
              </span>
              <span class="provider-chevron">${icon('chevronRight', 16)}</span>
            </button>`);
          card.addEventListener('click', () => {
            if (settings.providerId !== p.id) {
              settings.providerId = p.id;
              settings.model = '';
              save();
            }
            renderList(true);
          });
          item.append(card);
          if (selected) {
            item.append(setupPanel(p));
            selectedItem = item;
          }
          list.append(item);
        }
      }
      if (scrollToSelected && selectedItem) {
        // Keep the just-opened setup on screen without yanking the page.
        selectedItem.scrollIntoView({ block: 'nearest', behavior: 'smooth' });
      }
    };
    renderList(false);

    // Fallback consent, per company: if the main provider is busy or out
    // of quota, Parwaz may fall over ONLY to companies ticked here (brain
    // provider_fallback_consent). Unticked = your screen never goes there,
    // even if a key for it is saved. Consent keys match the brain chain:
    // groq, openrouter:google, cloudflare, sambanova, ovh, gemini.
    const fallback = group(inner, 'If your provider is busy');
    fallback.append(h(`<div class="row-desc" style="padding:var(--sp-2) 0">Parwaz can try a backup provider when yours is rate-limited. Tick only the companies you allow to receive your screen. Nothing is ticked by default.</div>`));
    const FALLBACKS: { key: string; label: string; note: string }[] = [
      { key: 'gemini', label: 'Google Gemini', note: 'Free tier; screen goes to Google.' },
      { key: 'groq', label: 'Groq', note: 'Free tier; screen goes to Groq.' },
      { key: 'openrouter:google', label: 'OpenRouter → Google model', note: 'Screen goes to OpenRouter and Google.' },
      { key: 'cloudflare', label: 'Cloudflare Workers AI', note: 'Screen goes to Cloudflare. Needs account ID + key.' },
      { key: 'sambanova', label: 'SambaNova', note: 'Screen goes to SambaNova.' },
      { key: 'ovh', label: 'OVHcloud AI', note: 'No key needed; screen goes to OVHcloud.' },
    ];
    for (const f of FALLBACKS) {
      const box = h(`<input type="checkbox" aria-label="Allow ${esc(f.label)} as a backup" ${settings.fallbackConsent[f.key] ? 'checked' : ''} style="width:16px;height:16px;accent-color:var(--accent);cursor:pointer" />`) as HTMLInputElement;
      box.addEventListener('change', () => {
        if (box.checked) settings.fallbackConsent[f.key] = true;
        else delete settings.fallbackConsent[f.key];
        save();
      });
      const row = h(`<label class="row" style="cursor:pointer"></label>`);
      row.append(box, h(`<div class="row-text"><div class="row-label">Allow ${esc(f.label)}</div><div class="row-desc">${esc(f.note)}</div></div>`));
      fallback.append(row);
    }

    const safety = group(inner, 'Extra safety check');
    const deciderSel = h(`
      <select class="field" aria-label="Extra safety check">
        <option value="local">On this PC — private and free (recommended)</option>
        <option value="structured">Use the same model as above</option>
        <option value="hosted" disabled>Separate hosted service — not available yet</option>
      </select>`) as HTMLSelectElement;
    deciderSel.value = settings.decider === 'hosted' ? 'local' : settings.decider;
    deciderSel.addEventListener('change', () => { settings.decider = deciderSel.value; save(); });
    safety.append(stackRow('Who double-checks risky steps?',
      'Before a risky step, Parwaz asks this checker "is this safe, and did the last step work?" On this PC means nothing extra leaves your computer.',
      controlWrap(deciderSel, true)));
  }

  // ---------- Live mode (0.1.3) ----------
  // Contract: ui/LIVE-CONTRACT.md (client in live.ts). Settings persist
  // locally + save_settings like everything else; start/stop/mic go
  // through start_live_session / stop_live_session / list_mic_devices /
  // set_live_mic_device, and live phase arrives on 'parwaz://live'.
  function liveSection(inner: HTMLElement): void {
    const provider = liveProvider(settings.liveProvider);
    const card = group(inner, 'Live mode');
    let disposed = false;
    let phase: LivePhase = 'off';
    let busy = false;

    const statusPill = h(`<span class="pill"><span class="dot"></span><span class="pill-text">Live off</span></span>`);
    const statusNote = h(`<span class="live-status-note" role="status"></span>`);
    const startStopBtn = h(`<button class="btn btn-secondary btn-sm" type="button">Start Live</button>`) as HTMLButtonElement;

    const paintStatus = (note?: string, isError = false): void => {
      const active = isLiveActivePhase(phase);
      statusPill.className = active ? 'pill pill-live' : 'pill';
      statusPill.innerHTML = `<span class="dot ${active ? 'dot-pulse' : phase === 'error' ? 'dot-danger' : ''}"></span>`
        + `<span class="pill-text">${esc(active || phase === 'error' || phase === 'stopped' ? LIVE_PHASE_LABEL[phase] : 'Live off')}</span>`;
      startStopBtn.textContent = active ? 'Stop Live' : 'Start Live';
      startStopBtn.disabled = busy || (!active && !settings.liveEnabled);
      if (note !== undefined) {
        statusNote.textContent = note;
        statusNote.classList.toggle('is-error', isError);
      }
    };

    const statusRow = h(`<div class="live-status-row"></div>`);
    statusRow.append(statusPill, startStopBtn, statusNote);

    card.append(settingRow('Live mode',
      'Click your buddy to start a live conversation: Parwaz listens, talks back and acts on your screen until you click again or press Esc twice. Off means a click records one voice command at a time instead.',
      toggle(settings.liveEnabled, (v) => {
        settings.liveEnabled = v;
        save();
        if (!v && isLiveActivePhase(phase)) {
          void stopLiveSession('settings-off');
          phase = 'stopped';
          paintStatus('Live turned off — the session was stopped.');
        } else {
          paintStatus(v
            ? 'Live is ready. Click your buddy, or press Start Live.'
            : 'Live is off. Buddy clicks record one voice command at a time.');
        }
        renderTab();
      }, 'Live mode')));
    card.append(settingRow('Live right now',
      'The buddy on your desktop shows the same state: a LIVE badge plus Listening, Thinking, Acting or Speaking.',
      statusRow));

    startStopBtn.addEventListener('click', () => {
      if (busy) return;
      busy = true;
      if (isLiveActivePhase(phase)) {
        phase = 'stopped';
        paintStatus('Stopping Live…');
        void stopLiveSession('settings').then((r) => {
          busy = false;
          if (disposed) return;
          if (r.ok || r.missing) {
            phase = 'off';
            paintStatus(r.missing && inTauri()
              ? 'Live is not available in this build yet.'
              : 'Live off — nothing is streaming.');
          } else {
            phase = 'error';
            paintStatus(`Could not confirm Live stopped: ${r.error ?? 'unknown error'} Press Esc twice.`, true);
          }
        });
      } else {
        phase = 'connecting';
        paintStatus(`Connecting to ${provider.label}…`);
        void startLiveSession(settings, 'settings').then((r) => {
          busy = false;
          if (disposed) return;
          if (r.ok) {
            phase = r.state?.phase && r.state.phase !== 'off' ? r.state.phase : 'listening';
            paintStatus(`Live is on with ${provider.label}. Just talk — click your buddy or press Esc twice to stop.`);
          } else if (r.missing) {
            phase = 'off';
            paintStatus(inTauri()
              ? 'Live is not available in this build yet. Typing and one-shot voice still work.'
              : 'Browser preview — Live runs in the installed app. Click the buddy in the companion preview to see the indicators.');
          } else {
            phase = 'error';
            paintStatus(`Live could not start: ${r.error ?? 'unknown error'}`, true);
          }
        });
      }
    });

    // Provider choice: Gemini Live (default) or OpenAI Realtime.
    const providerSeg = segmented<LiveProviderId>(
      LIVE_PROVIDERS.map((p) => ({ id: p.id, label: p.label })),
      provider.id,
      (v) => {
        if (settings.liveProvider === v) return;
        settings.liveProvider = v;
        save();
        renderTab(); // privacy company, model field and key note follow
      },
      'Live provider',
    );
    providerSeg.classList.add('live-provider-segmented');
    const keyPill = h(`<span class="pill"><span class="dot"></span><span class="pill-text">Checking key…</span></span>`);
    const providerControls = h(`<div style="display:flex;flex-direction:column;gap:var(--sp-2);align-items:flex-start"></div>`);
    providerControls.append(providerSeg, keyPill);
    card.append(stackRow('Who Live talks to',
      `${provider.note} While Live is on, your voice and screen stream to ${provider.company}.`
        + (isLiveActivePhase(phase) ? ' Changes apply the next time Live starts.' : ''),
      controlWrap(providerControls, true)));
    const paintKey = (has: boolean | null): void => {
      if (disposed) return;
      keyPill.innerHTML = has === null
        ? `<span class="dot dot-hold"></span><span class="pill-text">Add your ${esc(provider.keyProviderLabel)} key in the Model tab</span>`
        : has
          ? `<span class="dot dot-ok"></span><span class="pill-text">${esc(provider.keyProviderLabel)} key saved on this PC</span>`
          : `<span class="dot dot-hold"></span><span class="pill-text">No ${esc(provider.keyProviderLabel)} key saved yet — add it in the Model tab</span>`;
    };
    if (hostKeys.has(provider.keyProviderId)) {
      paintKey(hostKeys.get(provider.keyProviderId) === true);
    } else if (inTauri()) {
      void invokeRaw<boolean>('has_api_key', { provider: provider.keyProviderId }).then((r) => {
        if (r.ok) {
          hostKeys.set(provider.keyProviderId, r.value === true);
          paintKey(r.value === true);
        } else paintKey(null);
      });
    } else {
      paintKey(null);
    }

    // Model field: blank = provider default (host picks).
    const modelInput = h(
      `<input class="field" type="text" aria-label="Live model" autocomplete="off" spellcheck="false" `
      + `placeholder="Provider default (recommended)" value="${esc(settings.liveModels[provider.id] ?? '')}" />`,
    ) as HTMLInputElement;
    modelInput.addEventListener('change', () => {
      const v = modelInput.value.trim();
      if (v) settings.liveModels[provider.id] = v;
      else delete settings.liveModels[provider.id];
      save();
      paintStatus(isLiveActivePhase(phase)
        ? 'Model saved — it applies the next time Live starts.'
        : 'Model saved.');
    });
    card.append(stackRow('Live model',
      `Leave blank and Parwaz uses the ${provider.label} default model. Only change this if you know the exact model name.`,
      controlWrap(modelInput, true)));

    // Microphone picker: host list via list_mic_devices; until the host
    // answers, only the system default is offered and the note says so.
    const micSelect = h(
      `<select class="field" aria-label="Live microphone"><option value="">System default microphone</option></select>`,
    ) as HTMLSelectElement;
    if (settings.liveMicDeviceId) {
      const saved = document.createElement('option');
      saved.value = settings.liveMicDeviceId;
      saved.textContent = 'Saved microphone';
      saved.selected = true;
      micSelect.append(saved);
    }
    const micRefresh = h(`<button class="btn btn-secondary btn-sm" type="button">${icon('refresh', 14)}Refresh</button>`) as HTMLButtonElement;
    const micNote = h(`<div class="setup-help" role="status">Loading microphones…</div>`);
    const micRow = h(`<div class="live-mic-row"></div>`);
    micRow.append(micSelect, micRefresh);
    const micWrap = h(`<div style="display:flex;flex-direction:column;gap:6px"></div>`);
    micWrap.append(micRow, micNote);
    card.append(stackRow('Microphone for Live',
      'Which microphone Live listens to. The system default is right for most PCs.',
      controlWrap(micWrap, true)));

    const loadMics = (): void => {
      micRefresh.disabled = true;
      micNote.textContent = 'Loading microphones…';
      void listMicDevices().then((r) => {
        if (disposed) return;
        micRefresh.disabled = false;
        if (!r.ok) {
          micNote.textContent = r.missing
            ? 'The microphone list is not available in this build yet — Live will use the system default microphone.'
            : `Microphones could not be listed: ${r.error ?? 'unknown error'} Live will use the system default.`;
          return;
        }
        const current = settings.liveMicDeviceId;
        micSelect.innerHTML = '';
        const def = document.createElement('option');
        def.value = '';
        def.textContent = 'System default microphone';
        micSelect.append(def);
        for (const d of r.devices) {
          const o = document.createElement('option');
          o.value = d.id;
          o.textContent = d.isDefault ? `${d.label} (system default)` : d.label;
          micSelect.append(o);
        }
        micSelect.value = [...micSelect.options].some((o) => o.value === current) ? current : '';
        if (micSelect.value !== current) {
          settings.liveMicDeviceId = '';
          save();
        }
        micNote.textContent = r.devices.length === 0
          ? 'No microphones were found. Live will try the system default.'
          : 'Saved on this PC and used the next time Live starts.';
      });
    };
    micRefresh.addEventListener('click', loadMics);
    micSelect.addEventListener('change', () => {
      settings.liveMicDeviceId = micSelect.value;
      save();
      micNote.textContent = 'Saving microphone choice…';
      void setLiveMicDevice(micSelect.value || null).then((r) => {
        if (disposed) return;
        micNote.textContent = r.ok
          ? 'Microphone saved. It applies the next time Live starts.'
          : 'Microphone choice saved on this PC. It applies when Live next starts.';
      });
    });
    loadMics();

    // Plain-English privacy, worded identically to onboarding (live.ts).
    const privacy = h(`<div class="live-privacy"></div>`);
    privacy.append(h(`<div class="live-privacy-title">What Live shares — in plain English</div>`));
    const privacyIcons = ['monitor', 'lock', 'stop'] as const;
    livePrivacyLines(provider.company).forEach((line, i) => {
      privacy.append(h(
        `<div class="setup-fact">${icon(privacyIcons[i] ?? 'shield', 15)}<span><strong>${esc(line.title)}</strong> ${esc(line.text)}</span></div>`,
      ));
    });
    privacy.append(h(
      `<div class="live-keys"><span>Click buddy: start / stop Live</span><span aria-hidden="true">·</span>`
      + `<span>Right-click buddy or</span><span><span class="keycap">Ctrl</span> + <span class="keycap">Space</span></span><span>type instead</span>`
      + `<span aria-hidden="true">·</span><span><span class="keycap">Esc</span> <span class="keycap">Esc</span></span><span>stop everything</span></div>`,
    ));
    card.append(privacy);

    // Current phase + live updates while this tab is open.
    paintStatus(settings.liveEnabled
      ? 'Live is ready. Click your buddy, or press Start Live.'
      : 'Live is off. Buddy clicks record one voice command at a time.');
    void getLiveState().then((r) => {
      if (disposed || !r.ok || !r.state) return;
      phase = r.state.phase;
      paintStatus(isLiveActivePhase(phase)
        ? `Live is on${r.state.provider ? ` with ${liveProvider(r.state.provider).label}` : ''}. Just talk — click your buddy or press Esc twice to stop.`
        : undefined);
    });
    const uninstall = installLiveListener((e) => {
      if (disposed) return;
      if (e.kind === 'state') {
        phase = e.phase;
        paintStatus(isLiveActivePhase(phase) ? undefined : 'Live off — nothing is streaming.');
      } else if (e.kind === 'stopped') {
        phase = 'off';
        paintStatus('Live off — nothing is streaming.');
      } else if (e.kind === 'error') {
        phase = 'error';
        paintStatus(e.message, true);
      } else if (e.kind === 'action') {
        phase = 'acting';
        paintStatus(e.label);
      } else if (e.kind === 'transcript' && e.role === 'assistant') {
        phase = 'speaking';
        paintStatus();
      } else if (e.kind === 'transcript' && e.final) {
        phase = 'thinking';
        paintStatus();
      }
    });
    tabDispose = () => {
      disposed = true;
      uninstall();
    };
  }

  // ---------- Voice / Live ----------
  function tabVoice(inner: HTMLElement): void {
    head(inner, 'Voice / Live',
      'Click your buddy and talk. Live keeps listening, talking back and acting until you stop it; typing always works too.');

    liveSection(inner);

    const card = group(inner, 'How you talk');
    card.append(settingRow('Click your buddy and speak',
      settings.liveEnabled
        ? 'That starts Live. Click again (or press Esc twice) to stop. Right-click the buddy or press Ctrl+Space to type instead.'
        : 'Live is off, so a click records one command; a second click (or a short silence) sends it. Right-click the buddy or press Ctrl+Space to type instead.',
      h(`<span><span class="keycap">${esc(settings.shortcutTalk.split('+')[0] ?? 'Ctrl')}</span> + <span class="keycap">${esc(settings.shortcutTalk.split('+').slice(1).join('+') || 'Space')}</span></span>`)));
    const micNote = h(`<span class="note" role="status"></span>`);
    const micTest = h(`<button class="btn btn-secondary btn-sm" type="button">${icon('mic', 14)}Test microphone</button>`) as HTMLButtonElement;
    micTest.addEventListener('click', () => {
      micTest.disabled = true;
      micNote.textContent = 'Asking for the microphone…';
      void import('../voice').then(async ({ startVoiceCapture, VoiceError }) => {
        try {
          const capture = await startVoiceCapture();
          micNote.textContent = 'Listening — say something (stops on silence)…';
          const { blob } = await capture.done;
          micNote.textContent = `Microphone works (${Math.max(1, Math.round(blob.size / 1024))} KB recorded, not sent anywhere).`;
        } catch (e) {
          micNote.textContent = e instanceof VoiceError
            ? e.message
            : 'The microphone test failed.';
        } finally {
          micTest.disabled = false;
        }
      });
    });
    const micControls = h(`<span style="display:inline-flex;gap:8px;align-items:center;flex-wrap:wrap"></span>`);
    micControls.append(micNote, micTest);
    card.append(settingRow('Microphone test', 'Check that Parwaz can hear you. The test recording stays on this PC.', micControls));

    const sttCard = group(inner, 'Turning speech into text (when Live is off)');
    const sttSel = h(`
      <select class="field" aria-label="Speech to text">
        <option value="gemini">Google Gemini — uses your Gemini key (recommended)</option>
        <option value="groq">Groq Whisper — fast, uses your Groq key</option>
        <option value="local">On this PC (Parakeet) — private, needs the local model</option>
        <option value="openai">OpenAI — paid, uses your OpenAI key</option>
        <option value="off">Off — I will type only</option>
      </select>`) as HTMLSelectElement;
    sttSel.value = ['gemini', 'groq', 'local', 'openai', 'off'].includes(settings.stt)
      ? settings.stt : 'gemini';
    if (settings.stt !== sttSel.value) { settings.stt = sttSel.value; save(); }
    sttSel.addEventListener('change', () => { settings.stt = sttSel.value; save(); });
    sttCard.append(stackRow('Who listens?', 'For one-shot voice commands. With a cloud choice your voice recording is sent to that company to turn into text. On this PC keeps your voice on your computer. Live mode uses the Live provider above instead.',
      controlWrap(sttSel, true)));
    const langSel = h(`
      <select class="field" aria-label="Language you speak">
        <option value="">Detect automatically</option>
        <option value="en">English</option>
        <option value="ur">Urdu</option>
        <option value="hi">Hindi</option>
        <option value="es">Spanish</option>
        <option value="ar">Arabic</option>
      </select>`) as HTMLSelectElement;
    langSel.value = settings.sttLanguage;
    langSel.addEventListener('change', () => { settings.sttLanguage = langSel.value; save(); });
    sttCard.append(stackRow('Language you speak', 'Parwaz still shows its replies in English.',
      controlWrap(langSel, true)));

    const ttsCard = group(inner, 'Spoken replies (when Live is off)');
    const ttsSel = h(`
      <select class="field" aria-label="Spoken replies">
        <option value="off">Off — replies in the speech bubble only</option>
        <option value="sapi">Windows voice — offline, on this PC (recommended)</option>
        <option value="edge:en-US-AriaNeural">Microsoft Edge voice (English) — reply text goes to Microsoft</option>
        <option value="edge:ur-PK-UzmaNeural">Microsoft Edge voice (Urdu) — reply text goes to Microsoft</option>
        <option value="openai:gpt-4o-mini-tts">OpenAI voice — paid, uses your OpenAI key</option>
      </select>`) as HTMLSelectElement;
    ttsSel.value = ['off', 'sapi', 'edge:en-US-AriaNeural', 'edge:ur-PK-UzmaNeural', 'openai:gpt-4o-mini-tts']
      .includes(settings.tts) ? settings.tts : 'off';
    ttsSel.addEventListener('change', () => { settings.tts = ttsSel.value; save(); });
    ttsCard.append(stackRow('Read replies out loud', 'The Windows voice never leaves this PC. Cloud voices receive the reply text, which can quote your screen.',
      controlWrap(ttsSel, true)));
  }

  // ---------- Modes & Safety ----------
  function tabModes(inner: HTMLElement): void {
    head(inner, 'Modes & Safety', 'How much Parwaz may do on its own, and when it must ask you first.');
    phaseNote(inner, 'Safety',
      'Fast commands (open, search, minimize) run instantly in every acting mode. Bigger tasks ask before sharing your screen, and pressing Esc twice always stops everything.');

    const card = group(inner, 'Mode');
    card.append(stackRow('Start new tasks in this mode',
      'Dry-run only plans and shows where it would click — it clicks nothing. Guide explains and points, never clicks. Background works inside one app without moving your pointer. Drive uses your real mouse and keyboard.',
      modeSegmented(settings.defaultMode, (m) => { settings.defaultMode = m; save(); }, { driveAllowed: settings.allowDrive })));
    card.append(settingRow('Allow Drive mode', 'Drive uses your real mouse and keyboard, like a person. Moving the mouse or typing takes control back instantly.',
      toggle(settings.allowDrive, (v) => { settings.allowDrive = v; save(); renderTab(); }, 'Allow Drive mode')));

    const safety = group(inner, 'Safety');
    safety.append(settingRow('Ask me first', 'Parwaz asks before sending, deleting, paying, or typing a password.',
      toggle(settings.confirmRisky, (v) => { settings.confirmRisky = v; save(); }, 'Ask me first')));
    safety.append(settingRow('Double-check risky steps', 'Each risky step is checked before it runs. Some actions are always blocked.',
      toggle(settings.riskCheck, (v) => { settings.riskCheck = v; save(); }, 'Double-check risky steps')));
    const turns = h(`<input class="field" type="number" min="0" max="50" value="${settings.maxTurns}" aria-label="Stop after this many steps" />`) as HTMLInputElement;
    turns.addEventListener('change', () => { settings.maxTurns = Math.max(0, Number(turns.value) || 0); save(); });
    safety.append(settingRow('Stop after this many steps', '0 means the mode default (6 steps, or 10 in Drive).', turns));
    const secs = h(`<input class="field" type="number" min="10" max="1800" step="10" value="${settings.maxSeconds}" aria-label="Stop after this many seconds" />`) as HTMLInputElement;
    secs.addEventListener('change', () => { settings.maxSeconds = Math.max(10, Number(secs.value) || 120); save(); });
    safety.append(settingRow('Stop after this many seconds', 'A task that takes longer stops on its own.', secs));
  }

  // ---------- Privacy ----------
  function tabPrivacy(inner: HTMLElement): void {
    head(inner, 'Privacy', 'Exactly what leaves this computer, and who receives it. No telemetry, ever.');
    const card = group(inner, 'What Parwaz shares');
    card.append(stackRow('What the model can see',
      'Private mode shares only the one app you pick, and never falls back to the whole screen.',
      segmented([{ id: 'screen', label: 'Whole screen' }, { id: 'app', label: 'Private: one app' }], settings.shareScope,
        (v) => { settings.shareScope = v; save(); }, 'What the model can see')));
    const provider = PROVIDERS.find((p) => p.id === settings.providerId);
    card.append(settingRow('Your screen goes to', provider?.local
      ? 'Nothing leaves this computer with your current provider.'
      : `While a task runs, your screen and request go to ${provider?.name ?? 'your provider'}. Password fields are never read or sent.`,
      h(`<span class="pill"><span class="dot ${provider?.local ? 'dot-ok' : 'dot-hold'}"></span>${esc(provider?.name ?? '—')}</span>`)));
    const displaySel = h(`
      <select class="field" aria-label="Display">
        <option value="cursor">Display under cursor</option>
        <option value="1">Display 1</option>
        <option value="2">Display 2</option>
      </select>`) as HTMLSelectElement;
    displaySel.value = settings.display;
    displaySel.addEventListener('change', () => { settings.display = displaySel.value; save(); });
    card.append(stackRow('Display', 'Whole-screen capture uses the main monitor; Private mode uses the monitor showing your app.',
      controlWrap(displaySel, true)));

    const data = group(inner, 'Your data');
    data.append(settingRow('Keep timing logs on this PC', 'Logs never leave this computer and help diagnose problems.',
      toggle(settings.logSessions, (v) => { settings.logSessions = v; save(); }, 'Keep timing logs')));
    const reset = h(`<button class="btn btn-secondary btn-sm" type="button">Ask me again</button>`);
    const resetNote = h(`<span class="note"></span>`);
    reset.addEventListener('click', () => { resetNote.textContent = 'Parwaz will ask again before the next task.'; });
    const resetWrap = h(`<span style="display:inline-flex;gap:8px;align-items:center;flex-wrap:wrap"></span>`);
    resetWrap.append(resetNote, reset);
    data.append(settingRow('Permission to share my screen', 'Before the first frame is shared, Parwaz names every recipient and asks. Reset to be asked again.', resetWrap));
    data.append(settingRow('Task history', 'The last 100 tasks are kept on this PC only. Nothing is uploaded.',
      h(`<span class="badge">Last 100 tasks</span>`)));
  }

  // ---------- Shortcuts ----------
  function tabShortcut(inner: HTMLElement): void {
    head(inner, 'Shortcuts', 'Keys that work in any app.');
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
    card.append(settingRow('Talk (hold)', 'Hold to talk, release to send. A quick tap opens the command bar. Note: Ctrl+Space can clash with keyboard language switching on some PCs.',
      recorder(settings.shortcutTalk, (v) => { settings.shortcutTalk = v; save(); })));
    card.append(settingRow('Open command bar', 'Tap to open or close the command bar.',
      recorder(settings.shortcutOpen, (v) => { settings.shortcutOpen = v; save(); })));
    card.append(settingRow('Stop everything', 'Fixed for safety — it cannot be changed.',
      h(`<span><span class="keycap">Esc</span> <span class="keycap">Esc</span></span>`)));
    const restore = h(`<button class="btn btn-ghost btn-sm" type="button">Restore defaults</button>`);
    restore.addEventListener('click', () => {
      settings.shortcutTalk = 'Ctrl+Space';
      settings.shortcutOpen = 'Ctrl+Shift+Space';
      save(); renderTab();
    });
    card.append(settingRow('Defaults', 'Ctrl+Space to talk, Ctrl+Shift+Space for the command bar.', restore));
  }

  // ---------- Logs ----------
  function tabLogs(inner: HTMLElement): void {
    head(inner, 'Logs',
      'What Parwaz has been doing, newest at the bottom. Logs stay on this PC and secrets are hidden automatically. Copy diagnostics when you need help.');
    const host = h(`<div></div>`);
    inner.append(host);
    // renderLogs owns its toolbar + internally scrolling list; the
    // returned cleanup unlistens and stops its timers on tab switch.
    tabDispose = renderLogs(host, { showHeader: false });
  }

  // ---------- About ----------
  function tabAbout(inner: HTMLElement): void {
    const hero = h(`<div class="about-hero"></div>`);
    const heroBuddy = new Buddy({ size: 96, bubble: true, pill: false });
    hero.append(heroBuddy.element, h(`
      <div>
        <h2>Parwaz</h2>
        <div class="note">Version ${APP_VERSION} · Talk. It clicks. On Windows.</div>
      </div>`));
    inner.append(hero);
    const card = group(inner, 'About');
    card.append(settingRow('Built on Freefall', 'Parwaz is built on the open-source Freefall agent (MIT licence). No account, no sign-in, no telemetry.',
      h(`<span class="badge">MIT</span>`)));
    card.append(settingRow('Your API keys',
      'Keys are stored in Windows Credential Manager, never in a file, and sent only to the provider you picked.',
      h(`<span>${icon('key', 18)}</span>`)));
    const setupNote = h(`<span class="note" role="status"></span>`);
    const setupBtn = h(`<button class="btn btn-secondary btn-sm" type="button">Run setup again</button>`);
    setupBtn.addEventListener('click', () => {
      resetOnboarding();
      setupNote.textContent = 'Setup will run in the main window.';
      void showWindow('main');
    });
    const setupControls = h(`<span style="display:inline-flex;gap:8px;align-items:center;flex-wrap:wrap"></span>`);
    setupControls.append(setupNote, setupBtn);
    card.append(settingRow('First-run setup', 'Provider, key and safety choices, step by step.', setupControls));
    updatesSection(inner);
  }

  renderTab();
}
