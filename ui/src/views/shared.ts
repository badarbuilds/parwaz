import { icon, type IconName } from '../icons';
import { MODES, type Mode } from '../store';

export function h(html: string): HTMLElement {
  const t = document.createElement('template');
  t.innerHTML = html.trim();
  return t.content.firstElementChild as HTMLElement;
}

export function esc(s: string): string {
  return s.replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c] ?? c));
}

const MODE_ICONS: Record<Mode, IconName> = {
  'dry-run': 'flask', background: 'layers', drive: 'hand', guide: 'compass',
};

/** Mode segmented control (Dry-run / Background / Drive / Guide). */
export function modeSegmented(
  current: Mode,
  onChange: (m: Mode) => void,
  opts: { driveAllowed?: boolean; disabled?: boolean } = {},
): HTMLElement {
  const el = h(`<div class="segmented" role="group" aria-label="Mode"></div>`);
  for (const m of MODES) {
    const b = h(
      `<button type="button" aria-pressed="${m.id === current}" title="${esc(m.desc)}">${icon(MODE_ICONS[m.id], 14)}${m.label}</button>`,
    ) as HTMLButtonElement;
    if (opts.disabled || (m.id === 'drive' && opts.driveAllowed === false)) {
      b.disabled = true;
      if (m.id === 'drive' && opts.driveAllowed === false) {
        b.title = 'Allow Drive mode in Settings first';
      }
    }
    b.addEventListener('click', () => {
      el.querySelectorAll('button').forEach((x) => x.setAttribute('aria-pressed', 'false'));
      b.setAttribute('aria-pressed', 'true');
      onChange(m.id);
    });
    el.append(b);
  }
  return el;
}

export function segmented<T extends string>(
  options: { id: T; label: string }[],
  current: T,
  onChange: (v: T) => void,
  label: string,
): HTMLElement {
  const el = h(`<div class="segmented" role="group" aria-label="${esc(label)}"></div>`);
  for (const o of options) {
    const b = h(`<button type="button" aria-pressed="${o.id === current}">${esc(o.label)}</button>`);
    b.addEventListener('click', () => {
      el.querySelectorAll('button').forEach((x) => x.setAttribute('aria-pressed', 'false'));
      b.setAttribute('aria-pressed', 'true');
      onChange(o.id);
    });
    el.append(b);
  }
  return el;
}

export function toggle(
  checked: boolean,
  onChange: (v: boolean) => void,
  label: string,
  disabled = false,
): HTMLButtonElement {
  const b = h(
    `<button type="button" class="toggle" role="switch" aria-checked="${checked}" aria-label="${esc(label)}" ${disabled ? 'disabled' : ''}></button>`,
  ) as HTMLButtonElement;
  b.addEventListener('click', () => {
    const next = b.getAttribute('aria-checked') !== 'true';
    b.setAttribute('aria-checked', String(next));
    onChange(next);
  });
  return b;
}

/** Settings-style row: label + description left, control right. */
export function settingRow(label: string, desc: string, control: HTMLElement): HTMLElement {
  const row = h(`
    <div class="row">
      <div class="row-text">
        <div class="row-label">${esc(label)}</div>
        ${desc ? `<div class="row-desc">${esc(desc)}</div>` : ''}
      </div>
    </div>`);
  row.append(control);
  return row;
}

export function statusPill(text: string, dot: 'ok' | 'accent' | 'hold' | 'danger' | 'idle' = 'ok', pulse = false): HTMLElement {
  const cls = dot === 'idle' ? 'dot' : `dot dot-${dot}${pulse ? ' dot-pulse' : ''}`;
  return h(`<span class="pill"><span class="${cls}"></span><span class="pill-text">${esc(text)}</span></span>`);
}

export function setPill(pill: HTMLElement, text: string, dot: 'ok' | 'accent' | 'hold' | 'danger' | 'idle', pulse = false): void {
  const cls = dot === 'idle' ? 'dot' : `dot dot-${dot}${pulse ? ' dot-pulse' : ''}`;
  pill.innerHTML = `<span class="${cls}"></span><span class="pill-text">${esc(text)}</span>`;
}
