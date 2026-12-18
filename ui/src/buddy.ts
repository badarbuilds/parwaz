// The buddy — whichever buddy the user picked in Settings (buddies.ts),
// rendered through the one parametric SVG rig that shares the locked
// animation contract in buddy.css. Same rig in every surface (main,
// command bar, companion overlay, settings preview); selection/color
// changes sync live via subscribeBuddyChanges (storage + BroadcastChannel),
// so the desktop buddy changes the moment Settings does. The buddy never
// disappears; idle antics run whenever state is idle.
import './buddy.css';
import {
  getSelectedBuddy, renderBuddySVG, subscribeBuddyChanges, type BuddyDef,
} from './buddies';

export type BuddyState =
  | 'idle' | 'listening' | 'thinking' | 'acting' | 'speaking'
  | 'waiting' | 'done' | 'stopped' | 'error';

/** Live phases the buddy can show (live.ts LivePhase, mirrored here so
 *  buddy.ts stays dependency-free). */
export type BuddyLivePhase =
  | 'off' | 'connecting' | 'listening' | 'thinking' | 'acting'
  | 'speaking' | 'waiting' | 'error' | 'stopped';

const LIVE_PHASE_STATE: Record<BuddyLivePhase, BuddyState> = {
  off: 'idle', connecting: 'thinking', listening: 'listening',
  thinking: 'thinking', acting: 'acting', speaking: 'speaking',
  waiting: 'waiting', error: 'error', stopped: 'stopped',
};

const LIVE_PHASE_PILL: Record<BuddyLivePhase, string> = {
  off: 'Live off', connecting: 'Live · Connecting',
  listening: 'Live · Listening', thinking: 'Live · Thinking',
  acting: 'Live · Acting', speaking: 'Live · Speaking',
  waiting: 'Live · Waiting for you', error: 'Live · Something went wrong',
  stopped: 'Live · Stopped',
};

const ANTICS = [
  'wave', 'hop', 'spin', 'stretch', 'yawn', 'peek',
  'scratch', 'look', 'tilt', 'squash', 'think', 'wave', 'hop',
] as const;

// {name} is replaced with the selected buddy's name.
const GIGGLE_LINES = [
  'Hey! That tickles.',
  '{name} here — ready when you are.',
  'Click me and talk, or right-click to type.',
  'Fast commands run instantly. Bigger tasks ask first.',
  'Dry-run first, always safe.',
  'Esc twice stops everything.',
];

const STATE_LABEL: Record<BuddyState, string> = {
  idle: 'Idle', listening: 'Listening', thinking: 'Thinking',
  acting: 'Working', speaking: 'Speaking', waiting: 'Waiting for you',
  done: 'Done', stopped: 'Stopped', error: 'Something went wrong',
};

export interface BuddyOptions {
  size?: number;
  bubble?: boolean;       // speech bubble above the buddy
  pill?: boolean;         // status pill below the buddy
  interactive?: boolean;  // click giggle + hover eye-tracking
  antics?: boolean;       // idle antics loop (default on)
  onDoubleClick?: () => void;
  /** Follow the Settings buddy selection live. Default true. */
  followSelected?: boolean;
}

export class Buddy {
  readonly element: HTMLElement;
  private buddyEl: HTMLElement;
  private bubbleEl: HTMLElement | null;
  private pillEl: HTMLElement | null;
  private liveBadgeEl: HTMLElement | null;
  private livePhase: BuddyLivePhase = 'off';
  private pupilsEl: SVGGElement | null;
  private state: BuddyState = 'idle';
  private anticTimer: number | undefined;
  private bubbleTimer: number | undefined;
  private lastAntic = '';
  private giggleIndex = 0;
  private lastLineAt = 0;
  private lastHoverAt = 0;
  private reduced = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  private disposed = false;
  private def: BuddyDef = getSelectedBuddy();
  private size: number;
  private unsubscribeBuddy: (() => void) | null = null;

  constructor(opts: BuddyOptions = {}) {
    this.size = opts.size ?? 72;
    this.element = document.createElement('div');
    this.element.className = 'buddy-wrap';
    this.element.innerHTML = `
      ${opts.bubble ? '<div class="bubble buddy-bubble" hidden></div>' : ''}
      <div class="buddy" data-state="idle" data-live-phase="off" title="${this.def.name}">
        <div class="buddy-rings" aria-hidden="true"><span></span><span></span><span></span></div>
        <span class="buddy-svg"></span>
        <span class="buddy-live-badge" hidden aria-hidden="true"><span class="buddy-live-dot"></span>LIVE</span>
      </div>
      ${opts.pill ? '<div class="pill buddy-pill" hidden></div>' : ''}`;
    this.renderSvg();
    this.buddyEl = this.element.querySelector('.buddy') as HTMLElement;
    this.bubbleEl = this.element.querySelector('.buddy-bubble');
    this.pillEl = this.element.querySelector('.buddy-pill');
    this.liveBadgeEl = this.element.querySelector('.buddy-live-badge');
    this.element.dataset.livePhase = 'off';
    this.pupilsEl = this.element.querySelector('.pupils');

    if (opts.interactive !== false) {
      this.buddyEl.addEventListener('click', () => this.giggle());
      if (opts.onDoubleClick) this.buddyEl.addEventListener('dblclick', opts.onDoubleClick);
      // Instant hover reaction (wave, throttled) — the buddy must never
      // feel dead under the cursor. Companion overlay also drives this
      // from host cursor polling (see views/companion.ts).
      this.buddyEl.addEventListener('mouseenter', () => this.hoverReact());
      // Hover eye-tracking: pupils follow the cursor anywhere in the window.
      window.addEventListener('mousemove', this.trackEyes, { passive: true });
    }
    if (opts.antics !== false && !this.reduced) this.scheduleAntic(2500);
    if (opts.followSelected !== false) {
      this.unsubscribeBuddy = subscribeBuddyChanges((def) => {
        if (this.disposed) return;
        this.def = def;
        this.buddyEl.title = def.name;
        this.renderSvg();
        this.pupilsEl = this.element.querySelector('.pupils');
        this.playAntic('wave');
      });
    }
  }

  /** The buddy currently shown (name/shape/color from Settings). */
  getDef(): BuddyDef { return this.def; }
  get name(): string { return this.def.name; }

  private renderSvg(): void {
    const host = this.element.querySelector('.buddy-svg');
    if (host) host.innerHTML = renderBuddySVG(this.def, this.size);
  }

  /** Pupils look toward a point dx/dy logical px from the buddy centre.
   *  Used by the companion overlay with host-polled cursor offsets, where
   *  DOM mousemove does not exist while the overlay is click-through. */
  lookAt(dx: number, dy: number): void {
    if (!this.pupilsEl || this.state !== 'idle' || this.disposed || this.reduced) return;
    const dist = Math.hypot(dx, dy);
    const max = 3.2; // svg units
    const k = dist === 0 ? 0 : Math.min(1, dist / 220);
    const x = (dx / (dist || 1)) * max * k;
    const y = (dy / (dist || 1)) * max * 0.7 * k;
    this.pupilsEl.style.transform = `translate(${x.toFixed(2)}px, ${y.toFixed(2)}px)`;
  }

  /** Cursor arrived on/near the buddy: wave hello (throttled to 4s). */
  hoverReact(): void {
    if (this.state !== 'idle' || this.disposed) return;
    const now = Date.now();
    if (now - this.lastHoverAt < 4000) return;
    this.lastHoverAt = now;
    this.playAntic('wave');
  }

  /** Pointer pressed on the buddy: immediate squash so the click/drag
   *  feels acknowledged before pointerup decides click vs drag. */
  pressReact(): void {
    if (this.disposed) return;
    this.buddyEl.classList.remove('pressed');
    void this.buddyEl.offsetWidth; // restart animation
    this.buddyEl.classList.add('pressed');
    window.setTimeout(() => this.buddyEl.classList.remove('pressed'), 320);
  }

  /** Dragging pose (tilt + wings up + grabbing cursor) while parked-move
   *  is in progress; idle antics resume on release. */
  setDragging(dragging: boolean): void {
    this.buddyEl.classList.toggle('dragging', dragging);
    if (dragging) this.hideBubble();
  }

  private trackEyes = (e: MouseEvent): void => {
    if (!this.pupilsEl || this.state !== 'idle' || this.disposed || this.reduced) return;
    const r = this.buddyEl.getBoundingClientRect();
    if (r.width === 0) return;
    const dx = e.clientX - (r.left + r.width / 2);
    const dy = e.clientY - (r.top + r.height / 2);
    const dist = Math.hypot(dx, dy);
    const max = 3.2; // svg units
    const k = dist === 0 ? 0 : Math.min(1, dist / 220);
    const x = (dx / (dist || 1)) * max * k;
    const y = (dy / (dist || 1)) * max * 0.7 * k;
    this.pupilsEl.style.transform = `translate(${x.toFixed(2)}px, ${y.toFixed(2)}px)`;
    // Cursor close by: wave hello (throttled by the line timer).
    if (dist < 70 && Date.now() - this.lastLineAt > 12000) {
      this.lastLineAt = Date.now();
      this.playAntic('wave');
    }
  };

  private scheduleAntic(delay?: number): void {
    window.clearTimeout(this.anticTimer);
    const wait = delay ?? 6000 + Math.random() * 8000; // one antic every 6–14s
    this.anticTimer = window.setTimeout(() => {
      if (this.disposed) return;
      if (this.state === 'idle') {
        let next = ANTICS[Math.floor(Math.random() * ANTICS.length)] ?? 'wave';
        if (next === this.lastAntic) next = next === 'wave' ? 'hop' : 'wave';
        this.lastAntic = next;
        this.playAntic(next);
        if (next === 'yawn' && Math.random() < 0.4) this.say('…', 1600);
        if (next === 'think' && Math.random() < 0.35) {
          this.say(['Hmm, what shall we click today?', 'Thinking happy thoughts.'][Math.floor(Math.random() * 2)] ?? '', 2600);
        }
      }
      this.scheduleAntic();
    }, wait);
  }

  playAntic(name: string): void {
    if (this.reduced) return;
    const cls = `antic-${name}`;
    this.buddyEl.classList.remove(cls);
    void this.buddyEl.offsetWidth; // restart animation
    this.buddyEl.classList.add(cls);
    window.setTimeout(() => this.buddyEl.classList.remove(cls), 2000);
  }

  giggle(): void {
    if (this.state !== 'idle' && this.state !== 'done') return;
    this.buddyEl.classList.remove('giggle');
    void this.buddyEl.offsetWidth;
    this.buddyEl.classList.add('giggle');
    window.setTimeout(() => this.buddyEl.classList.remove('giggle'), 1500);
    if (Date.now() - this.lastLineAt > 3000) {
      this.lastLineAt = Date.now();
      const line = (GIGGLE_LINES[this.giggleIndex % GIGGLE_LINES.length] ?? '')
        .replace('{name}', this.def.name);
      this.giggleIndex += 1;
      this.say(line, 2800);
    }
  }

  setState(state: BuddyState, label?: string): void {
    this.state = state;
    this.buddyEl.dataset.state = state;
    if (this.pillEl) {
      if (state === 'idle') {
        this.pillEl.hidden = true;
        delete this.pillEl.dataset.phase;
      } else {
        this.pillEl.hidden = false;
        const dotClass = state === 'done' ? 'dot-ok'
          : state === 'speaking' ? 'dot-ok dot-pulse'
          : state === 'error' || state === 'stopped' ? 'dot-danger'
          : state === 'waiting' || state === 'thinking' ? 'dot-hold dot-pulse'
          : 'dot-accent dot-pulse';
        this.pillEl.innerHTML = `<span class="dot ${dotClass}"></span>${label ?? STATE_LABEL[state]}`;
      }
    }
    if (state === 'done' || state === 'stopped') {
      window.setTimeout(() => {
        if (this.state === state) this.setState('idle');
      }, 2600);
    }
  }

  getState(): BuddyState { return this.state; }

  /**
   * Live indicator: a solid LIVE badge on the buddy plus the status
   * pill naming the phase (Listening / Thinking / Acting / Speaking…),
   * with the matching pose. 'off' clears badge + pill back to idle;
   * 'stopped'/'error' show briefly, then the caller settles to 'off'
   * or idle. The badge is inside the buddy box, so companion geometry
   * (88px buddy, pill reserve) is unchanged.
   */
  setLivePhase(phase: BuddyLivePhase, label?: string): void {
    this.livePhase = phase;
    this.element.dataset.livePhase = phase;
    this.buddyEl.dataset.livePhase = phase;
    const active = phase !== 'off' && phase !== 'stopped' && phase !== 'error';
    if (this.liveBadgeEl) this.liveBadgeEl.hidden = !active;
    if (phase === 'off') {
      this.setState('idle');
      return;
    }
    this.setState(LIVE_PHASE_STATE[phase], label ?? LIVE_PHASE_PILL[phase]);
    if (this.pillEl) this.pillEl.dataset.phase = phase;
  }

  getLivePhase(): BuddyLivePhase { return this.livePhase; }

  say(text: string, ms = 3600): void {
    if (!this.bubbleEl || !text) return;
    this.bubbleEl.textContent = text;
    this.bubbleEl.hidden = false;
    window.clearTimeout(this.bubbleTimer);
    if (ms > 0) {
      this.bubbleTimer = window.setTimeout(() => {
        if (this.bubbleEl) this.bubbleEl.hidden = true;
      }, ms);
    }
  }

  hideBubble(): void {
    if (this.bubbleEl) this.bubbleEl.hidden = true;
  }

  dispose(): void {
    this.disposed = true;
    this.unsubscribeBuddy?.();
    this.unsubscribeBuddy = null;
    window.clearTimeout(this.anticTimer);
    window.clearTimeout(this.bubbleTimer);
    window.removeEventListener('mousemove', this.trackEyes);
  }
}
