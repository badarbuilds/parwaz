// Consent + confirmation cards (Lane L) — compact bottom-center overlays,
// usable from the main, command, and companion-adjacent windows alike.
// Importing this module pulls in ../cards.css, so integration is one import;
// no main.ts edit is needed. Buttons/tokens come from the shared kit.
//
// ── What these cards are ────────────────────────────────────────────────────
// Consent: before Parwaz first sends the screen to an AI provider company,
// the user sees exactly what is sent and to whom, and picks
//   [Allow once] [Always allow this provider] [Cancel].
// Consent is PER COMPANY: fallback providers are listed with their own
// unchecked checkboxes and are never sent the screen unless ticked.
// "Always allow" applies to the primary provider only (its label says so);
// a ticked fallback is approved for this task only and will be asked about
// again before it is ever used on its own.
//
// Confirmation: before a risky step, the user sees what Parwaz is about to
// do and picks [Approve] [Deny]. A countdown ring + bar show the time left;
// on expiry the card auto-denies. Esc = deny. Deny is focused by default so
// a stray Enter can never approve a risky step.
//
// ── Coordinator / session integration ───────────────────────────────────────
// Decisions are delivered three ways (use whichever the session owns):
//   1. the returned Promise<…Result> (+ optional opts.onDecision callback);
//   2. a window CustomEvent: 'parwaz:consent-decision' /
//      'parwaz:confirm-decision', detail = the Result object;
//   3. a Tauri invoke (default on, opts.sendInvoke to disable) — names
//      aligned with PHASE1-CONTRACT.md §4 (Lane M integration):
//        consent_answer { requestId, accepted, decision, providerId,
//                         approvedProviderIds, alwaysAllowProviderIds }
//        confirmation_answer { confirmId, requestId, approved, reason }
//      Rust side (Tauri maps camelCase JS keys to snake_case params):
//        #[tauri::command]
//        fn consent_answer(request_id: String, accepted: bool,
//          decision: String, provider_id: String,
//          approved_provider_ids: Vec<String>,
//          always_allow_provider_ids: Vec<String>) -> Result<(), String>
//        #[tauri::command]
//        fn confirmation_answer(confirm_id: String, request_id: String,
//          approved: bool, reason: String) -> Result<(), String>
//      accepted = decision !== 'cancel' (the session's ConsentAnswer);
//      the richer fields let the host persist per-company consent.
//      decision ∈ "allow_once" | "always_allow" | "cancel";
//      reason   ∈ "approved" | "denied" | "timeout" | "escape" | "dismissed".
//      If the command is not registered yet the invoke fails soft: the card
//      still resolves locally and Result.invokeDelivered is false.
//
// Requests can also arrive from Rust: call installCardListeners() once per
// window and emit 'parwaz:consent-request' / 'parwaz:confirm-request' with
// the ConsentRequest / ConfirmRequest payload; the decision returns via the
// invokes above. Needs the Tauri event API (window.__TAURI__.event, i.e.
// withGlobalTauri); returns false when unavailable so the caller can wire
// its own transport and call showConsentCard/showConfirmationCard directly.
//
// show*Card calls are queued: one card at a time per window, in order, so a
// session that asks twice never stacks cards. create*Card mounts immediately
// (bypasses the queue) and returns a handle with dismiss().
//
// The countdown is a UI affordance only: the session must enforce its own
// deadline and ignore a late approval for an expired requestId.

import '../cards.css';
import { icon } from '../icons';
import { invokeRaw } from '../bridge';
import { esc, h } from './shared';

export const CONSENT_DECISION_EVENT = 'parwaz:consent-decision';
export const CONFIRM_DECISION_EVENT = 'parwaz:confirm-decision';
export const CONSENT_REQUEST_EVENT = 'parwaz:consent-request';
export const CONFIRM_REQUEST_EVENT = 'parwaz:confirm-request';
export const CONSENT_INVOKE = 'consent_answer';
export const CONFIRM_INVOKE = 'confirmation_answer';

/* ── Types ─────────────────────────────────────────────────────────────── */

export interface ConsentProvider {
  /** Stable provider id, e.g. "gemini" (catalog id). */
  id: string;
  /** Display name, e.g. "Google Gemini". */
  name: string;
  /** The company that receives the data, e.g. "Google". Defaults to name. */
  company?: string;
  /** Model that will see the screen, shown when known. */
  model?: string;
  /** True when the model runs on this PC — nothing leaves the computer. */
  local?: boolean;
  /** Provider privacy note (catalog privacyNote), shown verbatim. */
  privacyNote?: string;
}

export interface ConsentRequest {
  /** Correlation id echoed back in the result/invoke. Generated if omitted. */
  requestId?: string;
  /** The provider Parwaz wants to use first. */
  provider: ConsentProvider;
  /** Fallback providers, each needing its own tick. Deduped by id. */
  fallbacks?: ConsentProvider[];
  /** One line: what the user asked Parwaz to do. */
  taskSummary?: string;
  /** What is sent, as short lines. Sensible defaults when omitted. */
  whatSent?: string[];
  /** "screen" (whole display, default) or "app" (one app window). */
  scope?: 'screen' | 'app';
  /** App name when scope is "app". */
  appName?: string;
  /** Set false to hide "Always allow this provider". Default true. */
  allowAlways?: boolean;
}

export type ConsentDecision = 'allow_once' | 'always_allow' | 'cancel';

export interface ConsentResult {
  requestId: string;
  decision: ConsentDecision;
  /** Primary provider id. */
  providerId: string;
  /** Primary + ticked fallbacks approved for this task. Empty on cancel. */
  approvedProviderIds: string[];
  /** Providers to remember as always-allowed (primary only). Else empty. */
  alwaysAllowProviderIds: string[];
  /** False when the Tauri invoke was attempted and rejected. */
  invokeDelivered: boolean;
}

export type ConfirmRisk = 'medium' | 'high' | 'destructive';

export interface ConfirmRequest {
  requestId?: string;
  /** Card title. Default "Approve this step?". */
  title?: string;
  /** What Parwaz is about to do, in plain words. Required. */
  action: string;
  /** Extra context: why, what happens next, what could go wrong. */
  detail?: string;
  /** Exact target (file path, recipient, amount…) shown in a mono block. */
  target?: string;
  /** Default "high". "destructive" = cannot be undone; Approve turns red. */
  risk?: ConfirmRisk;
  /** Auto-deny after this long. Default 30s, clamped to 3s–5min. */
  timeoutMs?: number;
  approveLabel?: string;
  denyLabel?: string;
}

export type ConfirmReason = 'approved' | 'denied' | 'timeout' | 'escape' | 'dismissed';

export interface ConfirmResult {
  requestId: string;
  approved: boolean;
  reason: ConfirmReason;
  invokeDelivered: boolean;
}

export interface CardOptions<R> {
  /** Where to mount. Default document.body. */
  mount?: HTMLElement;
  /** Default "bottom-center" (compact, near the buddy/command bar). */
  position?: 'bottom-center' | 'center';
  /** Default: "dim" in main/settings, "none" in command/companion windows. */
  backdrop?: 'dim' | 'none';
  /** Send the decision via Tauri invoke. Default true. */
  sendInvoke?: boolean;
  onDecision?: (result: R) => void;
}

export interface CardHandle<R> {
  el: HTMLElement;
  result: Promise<R>;
  /** Close without a user choice: consent = cancel, confirm = denied. */
  dismiss: () => void;
}

/* ── Shared plumbing ───────────────────────────────────────────────────── */

let seq = 0;
const nextId = (kind: string): string => `${kind}-${Date.now().toString(36)}-${++seq}`;

// One card at a time per window for the show* entry points.
let queue: Promise<unknown> = Promise.resolve();
function enqueue<T>(fn: () => Promise<T>): Promise<T> {
  const run = queue.then(fn, fn);
  queue = run.then(() => undefined, () => undefined);
  return run;
}

function defaultBackdrop(): 'dim' | 'none' {
  const view = new URLSearchParams(window.location.search).get('view');
  return view === 'command' || view === 'companion' ? 'none' : 'dim';
}

interface Shell {
  overlay: HTMLElement;
  card: HTMLElement;
  /** Register the card's key handler (Esc etc.); Tab trapping is built in. */
  onKey: (fn: (e: KeyboardEvent) => void) => void;
  close: () => void;
}

function mountShell(opts: CardOptions<unknown>, titleId: string, descId: string): Shell {
  const backdrop = opts.backdrop ?? defaultBackdrop();
  const overlay = h(
    `<div class="pcard-overlay${backdrop === 'dim' ? ' pcard-overlay--dim' : ''}` +
    `${opts.position === 'center' ? ' pcard-overlay--center' : ''}"></div>`,
  );
  const card = h(
    `<div class="pcard" role="alertdialog" aria-modal="true" ` +
    `aria-labelledby="${titleId}" aria-describedby="${descId}"></div>`,
  );
  overlay.append(card);
  (opts.mount ?? document.body).append(overlay);

  const previouslyFocused = document.activeElement as HTMLElement | null;
  let keyFn: ((e: KeyboardEvent) => void) | null = null;

  const onKeydown = (e: KeyboardEvent): void => {
    if (e.key === 'Tab') {
      // Focus trap: cycle through the card's enabled controls.
      const focusables = Array.from(
        card.querySelectorAll<HTMLElement>('button:not(:disabled), input:not(:disabled), [href]'),
      );
      if (focusables.length === 0) { e.preventDefault(); return; }
      const first = focusables[0] as HTMLElement;
      const last = focusables[focusables.length - 1] as HTMLElement;
      if (e.shiftKey && document.activeElement === first) { e.preventDefault(); last.focus(); }
      else if (!e.shiftKey && document.activeElement === last) { e.preventDefault(); first.focus(); }
      return;
    }
    keyFn?.(e);
  };
  // Capture phase so Esc reaches the card before view-level Esc handlers
  // (e.g. the command bar's hide-on-Esc) can act on the same press.
  document.addEventListener('keydown', onKeydown, true);

  let closed = false;
  return {
    overlay,
    card,
    onKey: (fn) => { keyFn = fn; },
    close: () => {
      if (closed) return;
      closed = true;
      document.removeEventListener('keydown', onKeydown, true);
      card.classList.add('pcard--closing');
      window.setTimeout(() => overlay.remove(), 150);
      previouslyFocused?.focus?.();
    },
  };
}

async function deliver<R extends { invokeDelivered: boolean }>(
  result: R,
  eventName: string,
  invokeName: string,
  invokeArgs: Record<string, unknown>,
  opts: CardOptions<R>,
): Promise<R> {
  if (opts.sendInvoke !== false) {
    // invokeRaw (not bridge.invoke): the browser preview must not report
    // a delivery that never happened.
    result.invokeDelivered = (await invokeRaw(invokeName, invokeArgs)).ok;
  }
  window.dispatchEvent(new CustomEvent(eventName, { detail: result }));
  opts.onDecision?.(result);
  return result;
}

const companyOf = (p: ConsentProvider): string => p.company?.trim() || p.name;

/* ── Consent card ──────────────────────────────────────────────────────── */

export function createConsentCard(
  req: ConsentRequest,
  opts: CardOptions<ConsentResult> = {},
): CardHandle<ConsentResult> {
  const requestId = req.requestId ?? nextId('consent');
  const provider = req.provider;
  const company = companyOf(provider);
  const seen = new Set([provider.id]);
  const fallbacks = (req.fallbacks ?? []).filter((f) => {
    if (seen.has(f.id)) return false;
    seen.add(f.id);
    return true;
  });

  const uid = nextId('pcard');
  const shell = mountShell(opts as CardOptions<unknown>, `${uid}-title`, `${uid}-desc`);

  const scopeLine = req.scope === 'app'
    ? `A screenshot of ${req.appName ? `the ${req.appName} window` : 'the app window you picked'}`
    : 'A screenshot of your screen';
  const whatSent = req.whatSent ?? (provider.local
    ? [scopeLine, 'Your task text', 'The name of the active app']
    : [scopeLine, 'Your task text', 'The name of the active app and window title']);

  const title = provider.local
    ? 'Let Parwaz look at your screen?'
    : `Share your screen with ${company}?`;
  const sub = req.taskSummary
    ? `For: ${req.taskSummary}`
    : 'Parwaz needs to see your screen to do this task.';

  shell.card.innerHTML = `
    <div class="pcard-head">
      <span class="pcard-icon">${icon(provider.local ? 'monitor' : 'shield', 18)}</span>
      <div class="pcard-titles">
        <div class="pcard-title" id="${uid}-title">${esc(title)}</div>
        <div class="pcard-sub" id="${uid}-desc">${esc(sub)}</div>
      </div>
    </div>
    <div class="pcard-body">
      <div>
        <div class="pcard-section-label">${provider.local ? 'What Parwaz looks at' : `Sent to ${esc(company)}`}</div>
        <ul class="pcard-list" style="margin-top:var(--sp-2)">
          ${whatSent.map((line) => `<li>${icon('check', 14)}<span>${esc(line)}</span></li>`).join('')}
        </ul>
      </div>
      <div class="pcard-dest">
        <strong>${esc(provider.name)}</strong>
        ${provider.model ? `<span class="pcard-dest-model">${esc(provider.model)}</span>` : ''}
        ${provider.local
          ? '<span class="badge badge-free">On this PC</span>'
          : `<span class="badge">Company: ${esc(company)}</span>`}
      </div>
      ${provider.local
        ? '<p class="pcard-note">This model runs on your computer. Nothing leaves this PC.</p>'
        : `<p class="pcard-note">Sent only while the task runs, over an encrypted connection. Stop the task any time to end sharing.${provider.privacyNote ? ` ${esc(provider.privacyNote)}` : ''}</p>`}
      ${fallbacks.length > 0 ? `
      <div>
        <div class="pcard-section-label">If ${esc(provider.name)} is unavailable</div>
        <div class="pcard-fallbacks" style="margin-top:var(--sp-2)">
          ${fallbacks.map((f) => `
          <label class="pcard-fallback">
            <input type="checkbox" data-fallback-id="${esc(f.id)}" />
            <span class="pcard-fallback-text">
              <strong>${esc(f.name)}</strong>
              <span>— also allow sending the same to ${esc(companyOf(f))}${f.local ? ' (on this PC)' : ''} for this task.</span>
            </span>
          </label>`).join('')}
        </div>
        <p class="pcard-note" style="margin-top:var(--sp-2)">Each company needs its own OK. A company you do not tick is never sent your screen.</p>
      </div>` : ''}
    </div>
    <div class="pcard-foot">
      <button type="button" class="btn btn-ghost" data-act="cancel">Cancel</button>
      <span class="pcard-spacer"></span>
      ${req.allowAlways === false ? '' : '<button type="button" class="btn btn-secondary" data-act="always">Always allow this provider</button>'}
      <button type="button" class="btn btn-primary" data-act="once">Allow once</button>
    </div>
    <p class="pcard-hint">Press <span class="keycap">Esc</span> to cancel. You can change this later in Settings.</p>`;

  let resolveResult!: (r: ConsentResult) => void;
  const result = new Promise<ConsentResult>((res) => { resolveResult = res; });
  let settled = false;

  const finish = (decision: ConsentDecision): void => {
    if (settled) return;
    settled = true;
    const ticked = Array.from(
      shell.card.querySelectorAll<HTMLInputElement>('input[data-fallback-id]:checked'),
    ).map((input) => input.dataset.fallbackId as string);
    const approvedProviderIds = decision === 'cancel' ? [] : [provider.id, ...ticked];
    const base: ConsentResult = {
      requestId,
      decision,
      providerId: provider.id,
      approvedProviderIds,
      alwaysAllowProviderIds: decision === 'always_allow' ? [provider.id] : [],
      invokeDelivered: false,
    };
    shell.close();
    void deliver(base, CONSENT_DECISION_EVENT, CONSENT_INVOKE, {
      requestId,
      accepted: decision !== 'cancel',
      decision,
      providerId: provider.id,
      approvedProviderIds,
      alwaysAllowProviderIds: base.alwaysAllowProviderIds,
    }, opts).then(resolveResult);
  };

  shell.card.querySelector('[data-act="once"]')?.addEventListener('click', () => finish('allow_once'));
  shell.card.querySelector('[data-act="always"]')?.addEventListener('click', () => finish('always_allow'));
  shell.card.querySelector('[data-act="cancel"]')?.addEventListener('click', () => finish('cancel'));
  shell.overlay.addEventListener('mousedown', (e) => {
    if (e.target === shell.overlay) finish('cancel');
  });
  shell.onKey((e) => {
    if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); finish('cancel'); }
  });

  // The user just asked for a task, so the expected action takes focus;
  // Esc and the visible Cancel button remain the easy way out.
  (shell.card.querySelector('[data-act="once"]') as HTMLButtonElement | null)?.focus();

  return { el: shell.overlay, result, dismiss: () => finish('cancel') };
}

/** Queued consent card: waits for any card already on screen. */
export function showConsentCard(
  req: ConsentRequest,
  opts: CardOptions<ConsentResult> = {},
): Promise<ConsentResult> {
  return enqueue(() => createConsentCard(req, opts).result);
}

/* ── Confirmation card ─────────────────────────────────────────────────── */

const RING_R = 15.5;
const RING_C = 2 * Math.PI * RING_R;

export function createConfirmationCard(
  req: ConfirmRequest,
  opts: CardOptions<ConfirmResult> = {},
): CardHandle<ConfirmResult> {
  const requestId = req.requestId ?? nextId('confirm');
  const risk: ConfirmRisk = req.risk ?? 'high';
  const timeoutMs = Math.min(300_000, Math.max(3_000, req.timeoutMs ?? 30_000));
  const riskLabel = risk === 'destructive' ? 'Cannot be undone' : risk === 'high' ? 'High risk' : 'Medium risk';

  const uid = nextId('pcard');
  const shell = mountShell(opts as CardOptions<unknown>, `${uid}-title`, `${uid}-desc`);

  shell.card.innerHTML = `
    <div class="pcard-head">
      <span class="pcard-icon ${risk === 'medium' ? 'pcard-icon--hold' : 'pcard-icon--danger'}">${icon('alert', 18)}</span>
      <div class="pcard-titles">
        <div class="pcard-title" id="${uid}-title">${esc(req.title ?? 'Approve this step?')}</div>
        <div class="pcard-sub" id="${uid}-desc">Parwaz is paused and waiting for your decision.</div>
      </div>
      <div class="pcard-ring" role="timer" aria-label="Time left to decide">
        <svg viewBox="0 0 36 36" aria-hidden="true">
          <circle class="pcard-ring-track" cx="18" cy="18" r="${RING_R}"></circle>
          <circle class="pcard-ring-value" cx="18" cy="18" r="${RING_R}"
            stroke-dasharray="${RING_C.toFixed(2)}" stroke-dashoffset="0"></circle>
        </svg>
        <span class="pcard-ring-num">${Math.ceil(timeoutMs / 1000)}</span>
      </div>
    </div>
    <div class="pcard-body">
      <div>
        <span class="badge ${risk === 'medium' ? 'badge-phase' : ''}" ${risk === 'medium' ? '' : 'style="background:var(--danger-soft);color:var(--danger);border-color:transparent"'}>${esc(riskLabel)}</span>
        <p class="pcard-action" style="margin-top:var(--sp-2)">${esc(req.action)}</p>
      </div>
      ${req.target ? `<div class="pcard-target">${esc(req.target)}</div>` : ''}
      ${req.detail ? `<p class="pcard-note">${esc(req.detail)}</p>` : ''}
      <p class="pcard-note">If you do nothing, Parwaz will not do this — it auto-denies when the timer runs out.</p>
    </div>
    <div class="pcard-foot">
      <span class="pcard-spacer"></span>
      <button type="button" class="btn btn-secondary" data-act="deny">${esc(req.denyLabel ?? 'Deny')}</button>
      <button type="button" class="btn ${risk === 'medium' ? 'btn-primary' : 'btn-danger'}" data-act="approve">${esc(req.approveLabel ?? 'Approve')}</button>
    </div>
    <p class="pcard-hint">Press <span class="keycap">Esc</span> to deny.</p>
    <div class="pcard-bar" aria-hidden="true"><div class="pcard-bar-fill"></div></div>`;

  let resolveResult!: (r: ConfirmResult) => void;
  const result = new Promise<ConfirmResult>((res) => { resolveResult = res; });
  let settled = false;

  const ring = shell.card.querySelector('.pcard-ring') as HTMLElement;
  const ringValue = shell.card.querySelector('.pcard-ring-value') as unknown as SVGCircleElement;
  const ringNum = shell.card.querySelector('.pcard-ring-num') as HTMLElement;
  const barFill = shell.card.querySelector('.pcard-bar-fill') as HTMLElement;
  const deadline = Date.now() + timeoutMs;

  const tick = (): void => {
    const left = Math.max(0, deadline - Date.now());
    const frac = left / timeoutMs;
    ringValue.style.strokeDashoffset = String(RING_C * (1 - frac));
    barFill.style.transform = `scaleX(${frac})`;
    ringNum.textContent = String(Math.ceil(left / 1000));
    const urgent = left <= 5_000;
    ring.classList.toggle('pcard-ring--urgent', urgent);
    barFill.classList.toggle('pcard-bar-fill--urgent', urgent);
  };
  tick();
  // Interval + wall-clock deadline (not rAF): expiry still fires on time if
  // the window is hidden and animation frames are throttled.
  const ticker = window.setInterval(tick, 100);
  const expiry = window.setTimeout(() => finish(false, 'timeout'), timeoutMs);

  function finish(approved: boolean, reason: ConfirmReason): void {
    if (settled) return;
    settled = true;
    window.clearInterval(ticker);
    window.clearTimeout(expiry);
    const base: ConfirmResult = { requestId, approved, reason, invokeDelivered: false };
    shell.close();
    void deliver(base, CONFIRM_DECISION_EVENT, CONFIRM_INVOKE,
      { confirmId: requestId, requestId, approved, reason }, opts).then(resolveResult);
  }

  shell.card.querySelector('[data-act="approve"]')?.addEventListener('click', () => finish(true, 'approved'));
  shell.card.querySelector('[data-act="deny"]')?.addEventListener('click', () => finish(false, 'denied'));
  shell.overlay.addEventListener('mousedown', (e) => {
    if (e.target === shell.overlay) finish(false, 'dismissed');
  });
  shell.onKey((e) => {
    if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); finish(false, 'escape'); }
  });

  // Safe default: Deny takes focus, so Enter/Space can never approve by
  // accident. Approving is one Tab (or a click) away.
  (shell.card.querySelector('[data-act="deny"]') as HTMLButtonElement | null)?.focus();

  return { el: shell.overlay, result, dismiss: () => finish(false, 'dismissed') };
}

/** Queued confirmation card: waits for any card already on screen. */
export function showConfirmationCard(
  req: ConfirmRequest,
  opts: CardOptions<ConfirmResult> = {},
): Promise<ConfirmResult> {
  return enqueue(() => createConfirmationCard(req, opts).result);
}

/* ── Rust → UI request listeners ───────────────────────────────────────── */

interface TauriEventApi {
  listen: (event: string, handler: (e: { payload: unknown }) => void) => Promise<() => void>;
}

/**
 * Listen for 'parwaz:consent-request' / 'parwaz:confirm-request' Tauri
 * events and show the matching card; decisions return via the
 * consent_answer / confirmation_answer invokes. Returns an unlisten
 * function, or null when the Tauri event API is not exposed in this window
 * (browser preview, or withGlobalTauri off) — then wire requests manually.
 */
export async function installCardListeners(
  opts: CardOptions<ConsentResult> & CardOptions<ConfirmResult> = {},
): Promise<(() => void) | null> {
  const eventApi = (window as unknown as { __TAURI__?: { event?: TauriEventApi } }).__TAURI__?.event;
  if (!eventApi?.listen) return null;
  const unlisteners = await Promise.all([
    eventApi.listen(CONSENT_REQUEST_EVENT, (e) => {
      void showConsentCard(e.payload as ConsentRequest, opts);
    }),
    eventApi.listen(CONFIRM_REQUEST_EVENT, (e) => {
      void showConfirmationCard(e.payload as ConfirmRequest, opts);
    }),
  ]);
  return () => unlisteners.forEach((un) => un());
}
