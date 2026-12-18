// Multiple buddies (fix round 1, Lane E): built-in + user-created buddies,
// all rendered through ONE parametric SVG rig that shares the locked
// animation contract in buddy.css, so idle antics, blink, eye-tracking,
// hover wave, click giggle, drag pose and state poses work for every buddy.
//
// CLASS CONTRACT (must stay in sync with buddy.css / buddy.ts):
//   .buddy-rig        breathing / hop / spin / squash / drag transforms
//   .head-tilt        listening tilt, thinking tilt, tilt antic
//   .eyes-wrap        blink (scaleY)          .pupils  eye-tracking translate
//   .eye-ball/.eye-hi eyes                    .happy-eye/.dizzy-eye  alt eyes
//   .brow             waiting/error            .mouth/.mouth-open     smile/yawn
//   .wing-l/.wing-r   wave/stretch/scratch/drag arms (transform-origins set
//                     in buddy.css — keep wings at the same coordinates)
//   .body             main fill  -> var(--buddy)      (waiting/error override)
//   .wing/.foot       deep fill  -> var(--buddy-deep) (waiting/error override)
//   .belly            soft white belly patch
//   .ear-cup          listening accessory      .thought/.thought-1..3 thinking
//   .pause-badge      paused badge             .ring-burst/.ground    done/shadow
// Shape-specific extras (ears, antenna, leaves, star points) reuse .body or
// .wing so recoloring and the waiting/error state colors apply to them too.
// The SVG carries inline --buddy / --buddy-deep custom properties, so it is
// correctly colored even in a bare preview; buddy.css rules are scoped under
// `.buddy`, so previews must sit inside an element with class `buddy`
// (the Buddy class in buddy.ts already provides that wrapper).
//
// PERSISTENCE (localStorage, same mechanism store.ts uses for theme):
//   parwaz.buddy.selected   string id of the selected buddy
//   parwaz.buddies.custom   JSON array of custom BuddyDef
//   parwaz.buddy.colors     JSON map { buddyId: "#rrggbb" } color overrides
//                           (applies to built-in and custom buddies alike;
//                           removing an override restores the buddy's own
//                           color)
//
// CROSS-WINDOW SYNC: every Parwaz window (main, command, companion,
// settings) is served from the same Tauri origin, so they share one
// localStorage — store.ts already relies on this for theme sync, and the
// `storage` event fires in every OTHER window when a key changes. The
// window that made the change does not get a `storage` event, so writes
// also post on BroadcastChannel('parwaz-buddy') and dispatch a same-window
// CustomEvent('parwaz:buddy-changed'). subscribeBuddyChanges() listens to
// all three and de-duplicates, so the companion buddy updates immediately
// when the selection/color changes in Settings.
// Fallback note: if a future Tauri config ever isolates storage per window
// (separate origins/profiles), `storage` + BroadcastChannel would stop
// crossing windows; the coordinator would then need the Rust host to relay
// a Tauri event (e.g. emit 'parwaz://buddy-changed' on selection change and
// listen for it in companion.ts). Nothing in the current config does that.

export type BuddyShape =
  | 'canopy' | 'orb' | 'cat' | 'robot' | 'sprout' | 'star' | 'wisp';

export interface BuddyDef {
  id: string;
  name: string;
  shape: BuddyShape;
  /** Base body color, "#rrggbb". Wings/feet use a darkened shade. */
  color: string;
  custom?: boolean;
}

export const BUDDY_SHAPES: { id: BuddyShape; label: string }[] = [
  { id: 'canopy', label: 'Canopy (classic Parwaz)' },
  { id: 'orb', label: 'Round orb' },
  { id: 'cat', label: 'Cat ears' },
  { id: 'robot', label: 'Robot' },
  { id: 'sprout', label: 'Sprout' },
  { id: 'star', label: 'Star' },
  { id: 'wisp', label: 'Wisp' },
];

/** Original built-in buddies. Parwaz stays the default, unchanged. */
export const BUILTIN_BUDDIES: BuddyDef[] = [
  { id: 'parwaz', name: 'Parwaz', shape: 'canopy', color: '#ff6233' },
  { id: 'miso', name: 'Miso', shape: 'cat', color: '#f2a65a' },
  { id: 'bolt', name: 'Bolt', shape: 'robot', color: '#4f7dd1' },
  { id: 'fern', name: 'Fern', shape: 'sprout', color: '#3da35d' },
  { id: 'nova', name: 'Nova', shape: 'star', color: '#f2c230' },
  { id: 'wisp', name: 'Wisp', shape: 'wisp', color: '#8b7fd4' },
];

export const DEFAULT_BUDDY_ID = 'parwaz';
export const MAX_CUSTOM_BUDDIES = 24;
export const MAX_BUDDY_NAME = 24;

/** Preset palette offered in Settings (solid colors, no gradients). */
export const BUDDY_COLOR_PRESETS: { name: string; color: string }[] = [
  { name: 'Canopy orange', color: '#ff6233' },
  { name: 'Coral red', color: '#e5484d' },
  { name: 'Rose pink', color: '#e56ba1' },
  { name: 'Plum purple', color: '#8b5cc7' },
  { name: 'Sky blue', color: '#3e8fd9' },
  { name: 'Deep blue', color: '#3b5bdb' },
  { name: 'Teal', color: '#14919b' },
  { name: 'Leaf green', color: '#3da35d' },
  { name: 'Lime', color: '#8fbf2f' },
  { name: 'Sunny yellow', color: '#f2c230' },
  { name: 'Amber', color: '#f28c28' },
  { name: 'Warm brown', color: '#a06a42' },
  { name: 'Slate grey', color: '#6b7280' },
  { name: 'Charcoal', color: '#33373f' },
];

export const BUDDY_SELECTED_KEY = 'parwaz.buddy.selected';
export const BUDDY_CUSTOM_KEY = 'parwaz.buddies.custom';
export const BUDDY_COLORS_KEY = 'parwaz.buddy.colors';
const BUDDY_CHANNEL = 'parwaz-buddy';
export const BUDDY_CHANGED_EVENT = 'parwaz:buddy-changed';

// ---------- color helpers ----------

export function isValidHexColor(v: unknown): v is string {
  return typeof v === 'string' && /^#[0-9a-fA-F]{6}$/.test(v);
}

export function normalizeHexColor(v: string, fallback = '#ff6233'): string {
  return isValidHexColor(v) ? v.toLowerCase() : fallback;
}

/** Darkened shade used for wings/feet/accents (--buddy-deep). */
export function buddyDeepColor(hex: string): string {
  const c = normalizeHexColor(hex);
  const n = parseInt(c.slice(1), 16);
  const shade = (v: number): number => Math.max(0, Math.round(v * 0.82));
  const r = shade((n >> 16) & 0xff);
  const g = shade((n >> 8) & 0xff);
  const b = shade(n & 0xff);
  return `#${((r << 16) | (g << 8) | b).toString(16).padStart(6, '0')}`;
}

function escAttr(s: string): string {
  return s.replace(/[&<>"]/g, (c) =>
    ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c] ?? c));
}

// ---------- parametric rig ----------

/** Shape-specific body + accessories. Face/wings/feet are shared below, at
 *  the exact coordinates buddy.css transform-origins expect. */
function shapeBody(shape: BuddyShape): string {
  switch (shape) {
    case 'orb':
      return `
        <circle class="body" cx="60" cy="60" r="44"/>
        <ellipse class="belly" cx="60" cy="82" rx="24" ry="17"/>`;
    case 'cat':
      return `
        <path class="body" d="M30 38 L26 12 L50 26 Z"/>
        <path class="body" d="M90 38 L94 12 L70 26 Z"/>
        <path class="belly" d="M33 33 L31 20 L44 27 Z"/>
        <path class="belly" d="M87 33 L89 20 L76 27 Z"/>
        <path class="body" d="M60 18 C86 18 100 40 99 64 C98 90 82 105 60 105 C38 105 22 90 21 64 C20 40 34 18 60 18 Z"/>
        <ellipse class="belly" cx="60" cy="84" rx="22" ry="16"/>`;
    case 'robot':
      return `
        <rect class="wing" x="57" y="6" width="6" height="14" rx="3"/>
        <circle class="body" cx="60" cy="8" r="6"/>
        <rect class="wing" x="14" y="52" width="9" height="20" rx="4"/>
        <rect class="wing" x="97" y="52" width="9" height="20" rx="4"/>
        <rect class="body" x="22" y="20" width="76" height="84" rx="20"/>
        <rect class="belly" x="40" y="80" width="40" height="16" rx="8"/>
        <circle class="wing" cx="52" cy="88" r="3"/>
        <circle class="wing" cx="68" cy="88" r="3"/>`;
    case 'sprout':
      return `
        <path class="wing" d="M60 26 C60 18 60 14 60 10" fill="none" stroke-width="5" stroke-linecap="round" style="stroke:var(--buddy-deep)"/>
        <path class="body" d="M60 12 C48 12 40 4 39 -4 C50 -4 59 2 60 12 Z" transform="translate(0 8)"/>
        <path class="body" d="M60 12 C72 12 80 4 81 -4 C70 -4 61 2 60 12 Z" transform="translate(0 8)"/>
        <path class="body" d="M60 24 C85 24 99 44 98 66 C97 91 81 105 60 105 C39 105 23 91 22 66 C21 44 35 24 60 24 Z"/>
        <ellipse class="belly" cx="60" cy="84" rx="22" ry="16"/>`;
    case 'star':
      return `
        <path class="body" d="M60 6 L72 38 L106 40 L79 61 L88 95 L60 76 L32 95 L41 61 L14 40 L48 38 Z" stroke-linejoin="round" style="stroke:var(--buddy);stroke-width:7"/>
        <ellipse class="belly" cx="60" cy="82" rx="17" ry="12"/>`;
    case 'wisp':
      return `
        <path class="body" d="M60 12 C84 12 98 32 98 58 L98 98 L86 88 L74 98 L62 88 L50 98 L38 88 L26 98 L22 98 L22 58 C22 32 36 12 60 12 Z" stroke-linejoin="round" style="stroke:var(--buddy);stroke-width:5"/>
        <ellipse class="belly" cx="60" cy="80" rx="20" ry="14"/>`;
    case 'canopy':
    default:
      // The original locked Parwaz body, verbatim from buddy.ts.
      return `
        <path class="body" d="M60 10 C87 10 101 34 99.5 61 C98 89 82 105 60 105 C38 105 22 89 20.5 61 C19 34 33 10 60 10 Z"/>
        <ellipse class="belly" cx="60" cy="82" rx="24" ry="18"/>`;
  }
}

/**
 * Render any buddy through the shared rig. Returns an SVG string; place it
 * inside an element with class `buddy` (Buddy class wrapper or a preview
 * div) so buddy.css animations/states apply. `def.color` should already be
 * the resolved color (see resolveBuddy) — it is baked in as --buddy /
 * --buddy-deep so previews are colored even without extra wiring.
 */
export function renderBuddySVG(def: BuddyDef, size = 72): string {
  const color = normalizeHexColor(def.color);
  const deep = buddyDeepColor(color);
  const feet = def.shape === 'wisp'
    ? ''
    : `<ellipse class="foot" cx="46" cy="105" rx="9" ry="4.5"/>
       <ellipse class="foot" cx="74" cy="105" rx="9" ry="4.5"/>`;
  return `
  <svg width="${size}" height="${size}" viewBox="0 0 120 120" role="img"
       aria-label="${escAttr(def.name)}" data-buddy-id="${escAttr(def.id)}"
       data-buddy-shape="${def.shape}"
       style="--buddy:${color};--buddy-deep:${deep};overflow:visible;display:block">
    <ellipse class="ground" cx="60" cy="110" rx="30" ry="5.5"/>
    <circle class="ring-burst" cx="60" cy="62" r="46"/>
    <g class="buddy-rig">
      ${feet}
      <ellipse class="wing wing-l" cx="19" cy="70" rx="9" ry="16" transform="rotate(18 19 70)"/>
      <ellipse class="wing wing-r" cx="101" cy="70" rx="9" ry="16" transform="rotate(-18 101 70)"/>
      <g class="head-tilt">
        ${shapeBody(def.shape)}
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

/** Set --buddy/--buddy-deep on a live buddy element (e.g. Buddy.element or
 *  its .buddy child) so a color change applies without re-rendering. */
export function applyBuddyColor(el: HTMLElement, def: BuddyDef): void {
  const color = normalizeHexColor(def.color);
  el.style.setProperty('--buddy', color);
  el.style.setProperty('--buddy-deep', buddyDeepColor(color));
}

// ---------- persistence ----------

function readJSON<T>(key: string, fallback: T): T {
  try {
    const raw = localStorage.getItem(key);
    return raw ? (JSON.parse(raw) as T) : fallback;
  } catch {
    return fallback;
  }
}

function writeJSON(key: string, value: unknown): void {
  try {
    localStorage.setItem(key, JSON.stringify(value));
  } catch { /* storage full/blocked: selection still applies this session */ }
  notifyBuddyChanged();
}

let channel: BroadcastChannel | null = null;
function notifyBuddyChanged(): void {
  try {
    channel ??= new BroadcastChannel(BUDDY_CHANNEL);
    channel.postMessage({ type: 'buddy-changed', at: Date.now() });
  } catch { /* BroadcastChannel unavailable: storage event still syncs */ }
  window.dispatchEvent(new CustomEvent(BUDDY_CHANGED_EVENT));
}

function sanitizeCustom(raw: unknown): BuddyDef[] {
  if (!Array.isArray(raw)) return [];
  const shapes = new Set(BUDDY_SHAPES.map((s) => s.id));
  const out: BuddyDef[] = [];
  for (const item of raw) {
    if (!item || typeof item !== 'object') continue;
    const d = item as Partial<BuddyDef>;
    if (typeof d.id !== 'string' || !d.id.startsWith('custom-')) continue;
    if (typeof d.name !== 'string' || !d.name.trim()) continue;
    if (!d.shape || !shapes.has(d.shape)) continue;
    out.push({
      id: d.id,
      name: d.name.trim().slice(0, MAX_BUDDY_NAME),
      shape: d.shape,
      color: normalizeHexColor(String(d.color ?? '')),
      custom: true,
    });
    if (out.length >= MAX_CUSTOM_BUDDIES) break;
  }
  return out;
}

export function loadCustomBuddies(): BuddyDef[] {
  return sanitizeCustom(readJSON<unknown>(BUDDY_CUSTOM_KEY, []));
}

export function loadColorOverrides(): Record<string, string> {
  const raw = readJSON<Record<string, unknown>>(BUDDY_COLORS_KEY, {});
  const out: Record<string, string> = {};
  if (raw && typeof raw === 'object') {
    for (const [id, color] of Object.entries(raw)) {
      if (isValidHexColor(color)) out[id] = color.toLowerCase();
    }
  }
  return out;
}

/** Buddy with its color override (if any) applied — use for rendering. */
export function resolveBuddy(
  def: BuddyDef,
  overrides: Record<string, string> = loadColorOverrides(),
): BuddyDef {
  const override = overrides[def.id];
  return override ? { ...def, color: override } : def;
}

export function getAllBuddies(): BuddyDef[] {
  const overrides = loadColorOverrides();
  return [...BUILTIN_BUDDIES, ...loadCustomBuddies()].map((d) =>
    resolveBuddy(d, overrides));
}

export function getSelectedBuddyId(): string {
  try {
    return localStorage.getItem(BUDDY_SELECTED_KEY) || DEFAULT_BUDDY_ID;
  } catch {
    return DEFAULT_BUDDY_ID;
  }
}

/** The buddy to show right now (resolved color included). Falls back to
 *  Parwaz if the saved id no longer exists (e.g. custom buddy deleted). */
export function getSelectedBuddy(): BuddyDef {
  const all = getAllBuddies();
  return all.find((d) => d.id === getSelectedBuddyId())
    ?? all.find((d) => d.id === DEFAULT_BUDDY_ID)
    ?? BUILTIN_BUDDIES[0]!;
}

export function selectBuddy(id: string): BuddyDef {
  const def = getAllBuddies().find((d) => d.id === id) ?? getSelectedBuddy();
  try {
    localStorage.setItem(BUDDY_SELECTED_KEY, def.id);
  } catch { /* ignore */ }
  notifyBuddyChanged();
  return def;
}

/** Set (or, with null, reset) one buddy's color. Persists + syncs. */
export function setBuddyColor(id: string, color: string | null): void {
  const overrides = loadColorOverrides();
  if (color === null) delete overrides[id];
  else overrides[id] = normalizeHexColor(color);
  writeJSON(BUDDY_COLORS_KEY, overrides);
}

export function createCustomBuddy(input: {
  name: string;
  shape: BuddyShape;
  color: string;
}): BuddyDef {
  const customs = loadCustomBuddies();
  if (customs.length >= MAX_CUSTOM_BUDDIES) {
    throw new Error(`You can keep up to ${MAX_CUSTOM_BUDDIES} custom buddies. Delete one first.`);
  }
  const name = input.name.trim().slice(0, MAX_BUDDY_NAME);
  if (!name) throw new Error('Give your buddy a name first.');
  const def: BuddyDef = {
    id: `custom-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 7)}`,
    name,
    shape: BUDDY_SHAPES.some((s) => s.id === input.shape) ? input.shape : 'orb',
    color: normalizeHexColor(input.color),
    custom: true,
  };
  writeJSON(BUDDY_CUSTOM_KEY, [...customs, def]);
  return def;
}

export function deleteCustomBuddy(id: string): void {
  writeJSON(BUDDY_CUSTOM_KEY, loadCustomBuddies().filter((d) => d.id !== id));
  const overrides = loadColorOverrides();
  if (id in overrides) {
    delete overrides[id];
    writeJSON(BUDDY_COLORS_KEY, overrides);
  }
  if (getSelectedBuddyId() === id) selectBuddy(DEFAULT_BUDDY_ID);
}

// ---------- cross-window subscription ----------

/**
 * Call `cb` with the newly selected (resolved) buddy whenever selection,
 * custom buddies, or colors change — in this window or any other Parwaz
 * window. Returns an unsubscribe function. De-duplicated: one user action
 * may arrive via storage + BroadcastChannel + CustomEvent, cb fires once
 * per distinct resolved buddy (id + shape + name + color).
 */
export function subscribeBuddyChanges(
  cb: (buddy: BuddyDef) => void,
): () => void {
  const keyOf = (b: BuddyDef): string => `${b.id}|${b.shape}|${b.name}|${b.color}`;
  let lastKey = keyOf(getSelectedBuddy()); // only fire on actual change
  const fire = (): void => {
    const buddy = getSelectedBuddy();
    const key = keyOf(buddy);
    if (key === lastKey) return;
    lastKey = key;
    cb(buddy);
  };
  const onStorage = (e: StorageEvent): void => {
    if (
      e.key === BUDDY_SELECTED_KEY
      || e.key === BUDDY_CUSTOM_KEY
      || e.key === BUDDY_COLORS_KEY
      || e.key === null // storage cleared
    ) fire();
  };
  const onLocal = (): void => fire();
  let bc: BroadcastChannel | null = null;
  try {
    bc = new BroadcastChannel(BUDDY_CHANNEL);
    bc.onmessage = () => fire();
  } catch { /* storage event alone still syncs other windows */ }
  window.addEventListener('storage', onStorage);
  window.addEventListener(BUDDY_CHANGED_EVENT, onLocal);
  return () => {
    window.removeEventListener('storage', onStorage);
    window.removeEventListener(BUDDY_CHANGED_EVENT, onLocal);
    bc?.close();
  };
}
