// Parwaz the buddy — one locked character (ui-spec §4). Round canopy body,
// two dark eyes, small smile, stubby wing-arms, tiny feet. Same SVG rig in
// every surface (main, command bar, companion overlay, settings preview).
// The buddy never disappears; idle antics run whenever state is idle.
import './buddy.css';

export type BuddyState =
  | 'idle' | 'listening' | 'thinking' | 'acting'
  | 'waiting' | 'done' | 'stopped' | 'error';

const ANTICS = [
  'wave', 'hop', 'spin', 'stretch', 'yawn', 'peek',
  'scratch', 'look', 'tilt', 'squash', 'think', 'wave', 'hop',
] as const;

const GIGGLE_LINES = [
  'Hey! That tickles.',
  'Ready when you are.',
  'Hold Ctrl+Space and talk to me.',
  'I can click things. Just ask.',
  'Dry-run first, always safe.',
  'Esc twice stops everything.',
];

const STATE_LABEL: Record<BuddyState, string> = {
  idle: 'Idle', listening: 'Listening', thinking: 'Thinking',
  acting: 'Working', waiting: 'Waiting for you', done: 'Done',
  stopped: 'Stopped', error: 'Something went wrong',
};

function buddySvg(size: number): string {
  return `
  <svg width="${size}" height="${size}" viewBox="0 0 120 120" role="img" aria-label="Parwaz">
    <ellipse class="ground" cx="60" cy="110" rx="30" ry="5.5"/>
    <circle class="ring-burst" cx="60" cy="62" r="46"/>
    <g class="buddy-rig">
      <ellipse class="foot" cx="46" cy="105" rx="9" ry="4.5"/>
      <ellipse class="foot" cx="74" cy="105" rx="9" ry="4.5"/>
      <ellipse class="wing wing-l" cx="19" cy="70" rx="9" ry="16" transform="rotate(18 19 70)"/>
      <ellipse class="wing wing-r" cx="101" cy="70" rx="9" ry="16" transform="rotate(-18 101 70)"/>
      <g class="head-tilt">
        <path class="body" d="M60 10 C87 10 101 34 99.5 61 C98 89 82 105 60 105 C38 105 22 89 20.5 61 C19 34 33 10 60 10 Z"/>
        <ellipse class="belly" cx="60" cy="82" rx="24" ry="18"/>
        <path class="brow" d="M38 44 l11 4M82 44 l-11 4"/>
        <g class="eyes-wrap"><g class="pupils">
          <ellipse class="eye-ball" cx="46" cy="56" rx="5.2" ry="7"/>
          <ellipse class="eye-ball" cx="74" cy="56" rx="5.2" ry="7"/>
          <circle class="eye-hi" cx="47.8" cy="53.2" r="1.9"/>
          <circle class="eye-hi" cx="75.8" cy="53.2" r="1.9"/>
        </g></g>
        <path class="happy-eye" d="M39 57 q7 -7 14 0M67 57 q7 -7 14 0"/>
        <path class="dizzy-eye" d="M41 51 l10 10M51 51 l-10 10M69 51 l10 10M79 51 l-10 10"/>
        <path class="mouth" d="M51 72 q9 7 18 0"/>
        <ellipse class="mouth-open" cx="60" cy="74" rx="6" ry="7.5"/>
        <rect class="ear-cup" x="15" y="48" width="9" height="17" rx="4.5"/>
      </g>
      <circle class="thought thought-1" cx="88" cy="22" r="4"/>
      <circle class="thought thought-2" cx="97" cy="13" r="5.5"/>
      <circle class="thought thought-3" cx="108" cy="3" r="7.5"/>
      <g class="pause-badge"><circle cx="96" cy="94" r="11"/><rect x="91.5" y="88" width="3.4" height="12" rx="1.6"/><rect x="97.5" y="88" width="3.4" height="12" rx="1.6"/></g>
    </g>
  </svg>`;
}

export interface BuddyOptions {
  size?: number;
  bubble?: boolean;       // speech bubble above the buddy
  pill?: boolean;         // status pill below the buddy
  interactive?: boolean;  // click giggle + hover eye-tracking
  antics?: boolean;       // idle antics loop (default on)
  onDoubleClick?: () => void;
}

export class Buddy {
  readonly element: HTMLElement;
  private buddyEl: HTMLElement;
  private bubbleEl: HTMLElement | null;
  private pillEl: HTMLElement | null;
  private pupilsEl: SVGGElement | null;
  private state: BuddyState = 'idle';
  private anticTimer: number | undefined;
  private bubbleTimer: number | undefined;
  private lastAntic = '';
  private giggleIndex = 0;
  private lastLineAt = 0;
  private reduced = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  private disposed = false;

  constructor(opts: BuddyOptions = {}) {
    const size = opts.size ?? 72;
    this.element = document.createElement('div');
    this.element.className = 'buddy-wrap';
    this.element.innerHTML = `
      ${opts.bubble ? '<div class="bubble buddy-bubble" hidden></div>' : ''}
      <div class="buddy" data-state="idle" title="Parwaz">
        <div class="buddy-rings" aria-hidden="true"><span></span><span></span><span></span></div>
        ${buddySvg(size)}
      </div>
      ${opts.pill ? '<div class="pill buddy-pill" hidden></div>' : ''}`;
    this.buddyEl = this.element.querySelector('.buddy') as HTMLElement;
    this.bubbleEl = this.element.querySelector('.buddy-bubble');
    this.pillEl = this.element.querySelector('.buddy-pill');
    this.pupilsEl = this.element.querySelector('.pupils');

    if (opts.interactive !== false) {
      this.buddyEl.addEventListener('click', () => this.giggle());
      if (opts.onDoubleClick) this.buddyEl.addEventListener('dblclick', opts.onDoubleClick);
      // Hover eye-tracking: pupils follow the cursor anywhere in the window.
      window.addEventListener('mousemove', this.trackEyes, { passive: true });
    }
    if (opts.antics !== false && !this.reduced) this.scheduleAntic(2500);
  }

  private trackEyes = (e: MouseEvent): void => {
    if (!this.pupilsEl || this.state !== 'idle' || this.disposed) return;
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
      const line = GIGGLE_LINES[this.giggleIndex % GIGGLE_LINES.length] ?? '';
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
      } else {
        this.pillEl.hidden = false;
        const dotClass = state === 'done' ? 'dot-ok'
          : state === 'error' || state === 'stopped' ? 'dot-danger'
          : state === 'waiting' ? 'dot-hold' : 'dot-accent dot-pulse';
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
    window.clearTimeout(this.anticTimer);
    window.clearTimeout(this.bubbleTimer);
    window.removeEventListener('mousemove', this.trackEyes);
  }
}
