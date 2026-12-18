// Settings → Buddy section (fix round 1, Lane E): gallery of built-in and
// custom buddies, color picker (presets + custom color), and a
// "Create your buddy" form. Selection/color persist via buddies.ts and sync
// to the companion window immediately (storage + BroadcastChannel).
//
// No new CSS file: reuses the existing design system classes (.card,
// .group-title, .row-label/.row-desc, .field, .btn, .badge, .setup-label,
// .setup-help) plus minimal inline layout styles, so no main.ts import
// wiring is needed. Previews sit in a `.buddy` wrapper so buddy.css rig
// animations (breathe/blink) run exactly as on the desktop.
import {
  BUDDY_COLOR_PRESETS, BUDDY_SHAPES, createCustomBuddy, deleteCustomBuddy,
  getAllBuddies, getSelectedBuddy, getSelectedBuddyId, loadColorOverrides,
  normalizeHexColor, renderBuddySVG, selectBuddy, setBuddyColor,
  subscribeBuddyChanges, type BuddyDef, type BuddyShape,
} from '../buddies';
import { esc, h } from './shared';

export interface BuddySettingsOptions {
  /** Called after any selection/color/custom change made in this section. */
  onChange?: (buddy: BuddyDef) => void;
}

/** Live preview: `.buddy` wrapper (buddy.css scope) + parametric rig SVG. */
function preview(def: BuddyDef, size: number): HTMLElement {
  const wrap = h(`<div class="buddy" data-state="idle" aria-hidden="true"></div>`);
  wrap.style.lineHeight = '0';
  wrap.innerHTML = renderBuddySVG(def, size);
  return wrap;
}

function sectionHead(title: string, desc: string): HTMLElement {
  const el = h(`<div>
    <div class="row-label">${esc(title)}</div>
    <div class="row-desc">${esc(desc)}</div>
  </div>`);
  el.style.marginBottom = 'var(--sp-3)';
  return el;
}

/**
 * Build the Buddy section into `container` (cleared first). Returns a
 * dispose function that removes the cross-window subscription; call it
 * when the Settings tab/view is torn down.
 */
export function renderBuddySettings(
  container: HTMLElement,
  opts: BuddySettingsOptions = {},
): () => void {
  container.innerHTML = '';

  // ---- Choose your buddy (gallery) ---------------------------------------
  const galleryCard = h(`<section class="card"></section>`);
  galleryCard.append(sectionHead(
    'Choose your buddy',
    'Pick who sits on your desktop. Your choice applies right away and is remembered.',
  ));
  const gallery = h(`<div role="radiogroup" aria-label="Choose your buddy"></div>`);
  gallery.style.cssText =
    'display:grid;grid-template-columns:repeat(auto-fill,minmax(104px,1fr));gap:var(--sp-3)';
  galleryCard.append(gallery);

  // ---- Buddy color --------------------------------------------------------
  const colorCard = h(`<section class="card"></section>`);
  colorCard.style.marginTop = 'var(--sp-4)';
  const colorBody = h(`<div></div>`);
  colorCard.append(colorBody);

  // ---- Create your buddy --------------------------------------------------
  const createCard = h(`<section class="card"></section>`);
  createCard.style.marginTop = 'var(--sp-4)';
  createCard.append(sectionHead(
    'Create your buddy',
    'Name it, pick a shape and a color. It is saved on this PC and joins the gallery above.',
  ));

  const form = h(`<div></div>`);
  form.style.cssText = 'display:flex;gap:var(--sp-4);flex-wrap:wrap;align-items:flex-start';
  const fields = h(`<div></div>`);
  fields.style.cssText = 'flex:1;min-width:220px;display:flex;flex-direction:column;gap:var(--sp-3)';

  const nameField = h(`<div class="setup-field"><label class="setup-label" for="buddy-create-name">Name</label></div>`);
  const nameInput = h(
    `<input class="field" id="buddy-create-name" type="text" maxlength="24"
            placeholder="For example: Sunny" aria-label="Buddy name" autocomplete="off" />`,
  ) as HTMLInputElement;
  nameField.append(nameInput);

  const shapeField = h(`<div class="setup-field"><label class="setup-label" for="buddy-create-shape">Shape</label></div>`);
  const shapeSelect = h(`<select class="field" id="buddy-create-shape" aria-label="Buddy shape"></select>`) as HTMLSelectElement;
  for (const s of BUDDY_SHAPES) {
    const o = document.createElement('option');
    o.value = s.id;
    o.textContent = s.label;
    if (s.id === 'orb') o.selected = true;
    shapeSelect.append(o);
  }
  shapeField.append(shapeSelect);

  const draft: { shape: BuddyShape; color: string } = { shape: 'orb', color: '#14919b' };
  const createColorField = h(`<div class="setup-field"><label class="setup-label">Color</label></div>`);
  const createSwatches = h(`<div role="group" aria-label="New buddy color"></div>`);
  createSwatches.style.cssText = 'display:flex;gap:8px;flex-wrap:wrap;align-items:center';
  createColorField.append(createSwatches);

  const errorLine = h(`<div class="setup-help" role="alert" hidden></div>`);
  errorLine.style.color = 'var(--danger)';
  const saveBtn = h(`<button class="btn btn-primary" type="button">Save my buddy</button>`) as HTMLButtonElement;
  const saveRow = h(`<div></div>`);
  saveRow.append(saveBtn);
  fields.append(nameField, shapeField, createColorField, errorLine, saveRow);

  const draftPreviewBox = h(`<div></div>`);
  draftPreviewBox.style.cssText =
    'display:flex;flex-direction:column;align-items:center;gap:var(--sp-2);' +
    'background:var(--surface-sunken);border:1px solid var(--hairline);' +
    'border-radius:var(--r-card);padding:var(--sp-4);min-width:132px';
  const draftPreview = h(`<div></div>`);
  const draftName = h(`<div class="row-label">Your buddy</div>`);
  draftPreviewBox.append(draftPreview, draftName);
  form.append(fields, draftPreviewBox);
  createCard.append(form);

  container.append(
    h(`<div class="group-title">Buddy</div>`),
    galleryCard, colorCard, createCard,
  );

  // ---- rendering ----------------------------------------------------------

  function swatchButton(
    color: string, label: string, active: boolean, onPick: () => void,
  ): HTMLButtonElement {
    const b = h(
      `<button type="button" aria-label="${esc(label)}" title="${esc(label)}"
               aria-pressed="${active}"></button>`,
    ) as HTMLButtonElement;
    b.style.cssText =
      `width:28px;height:28px;border-radius:50%;background:${color};flex:none;` +
      `border:1px solid var(--hairline-strong);` +
      (active ? 'box-shadow:0 0 0 2px var(--surface),0 0 0 4px var(--ink);' : '');
    b.addEventListener('click', onPick);
    return b;
  }

  function customColorInput(
    value: string, label: string, onPick: (color: string) => void,
  ): HTMLElement {
    const wrap = h(`<span></span>`);
    wrap.style.cssText = 'display:inline-flex;align-items:center;gap:8px';
    const input = h(
      `<input type="color" value="${normalizeHexColor(value)}" aria-label="${esc(label)}" />`,
    ) as HTMLInputElement;
    input.style.cssText =
      'width:36px;height:28px;padding:2px;border:1px solid var(--hairline-strong);' +
      'border-radius:var(--r-field);background:var(--surface);cursor:pointer';
    input.addEventListener('input', () => onPick(input.value));
    const text = h(`<span class="setup-help">Custom color</span>`);
    wrap.append(input, text);
    return wrap;
  }

  function renderGallery(): void {
    const selectedId = getSelectedBuddyId();
    gallery.innerHTML = '';
    for (const def of getAllBuddies()) {
      const selected = def.id === selectedId;
      const cell = h(`<div></div>`);
      cell.style.cssText = 'display:flex;flex-direction:column;gap:6px';
      const card = h(
        `<button type="button" role="radio" aria-checked="${selected}"
                 aria-label="Choose ${esc(def.name)}"></button>`,
      ) as HTMLButtonElement;
      card.style.cssText =
        'display:flex;flex-direction:column;align-items:center;gap:6px;' +
        'padding:var(--sp-3) var(--sp-2);border-radius:var(--r-card);' +
        'background:var(--surface);text-align:center;width:100%;' +
        (selected
          ? 'border:2px solid var(--ink);'
          : 'border:1px solid var(--hairline-strong);');
      card.append(preview(def, 64));
      const nameRow = h(`<span class="row-label">${esc(def.name)}</span>`);
      card.append(nameRow);
      if (selected) card.append(h(`<span class="badge badge-default">Selected</span>`));
      else if (def.custom) card.append(h(`<span class="badge">Custom</span>`));
      card.addEventListener('click', () => {
        selectBuddy(def.id);
        refresh();
        opts.onChange?.(getSelectedBuddy());
      });
      cell.append(card);
      if (def.custom) {
        const del = h(`<button class="btn btn-ghost btn-sm" type="button">Delete</button>`) as HTMLButtonElement;
        let armed = false;
        let armTimer: number | undefined;
        del.addEventListener('click', () => {
          if (!armed) {
            armed = true;
            del.textContent = 'Confirm delete';
            armTimer = window.setTimeout(() => {
              armed = false;
              del.textContent = 'Delete';
            }, 3000);
            return;
          }
          window.clearTimeout(armTimer);
          deleteCustomBuddy(def.id);
          refresh();
          opts.onChange?.(getSelectedBuddy());
        });
        cell.append(del);
      }
      gallery.append(cell);
    }
  }

  function renderColor(): void {
    const buddy = getSelectedBuddy();
    const hasOverride = buddy.id in loadColorOverrides();
    colorBody.innerHTML = '';
    colorBody.append(sectionHead(
      `Buddy color — ${buddy.name}`,
      'Change the color of the selected buddy. It updates on your desktop right away.',
    ));
    const row = h(`<div role="group" aria-label="Buddy color"></div>`);
    row.style.cssText = 'display:flex;gap:8px;flex-wrap:wrap;align-items:center';
    for (const preset of BUDDY_COLOR_PRESETS) {
      row.append(swatchButton(
        preset.color, preset.name,
        normalizeHexColor(buddy.color) === preset.color,
        () => {
          setBuddyColor(buddy.id, preset.color);
          refresh();
          opts.onChange?.(getSelectedBuddy());
        },
      ));
    }
    row.append(customColorInput(buddy.color, 'Custom buddy color', (color) => {
      setBuddyColor(buddy.id, color);
      // Light refresh only: rebuilding the color row mid-drag would close
      // the native color picker, so update gallery + notify, not this row.
      renderGallery();
      opts.onChange?.(getSelectedBuddy());
    }));
    colorBody.append(row);
    if (hasOverride) {
      const reset = h(
        `<button class="btn btn-ghost btn-sm" type="button">Reset to original color</button>`,
      ) as HTMLButtonElement;
      reset.style.marginTop = 'var(--sp-2)';
      reset.addEventListener('click', () => {
        setBuddyColor(buddy.id, null);
        refresh();
        opts.onChange?.(getSelectedBuddy());
      });
      colorBody.append(reset);
    }
  }

  function renderDraft(): void {
    draftPreview.innerHTML = '';
    draftPreview.append(preview(
      { id: 'draft', name: nameInput.value.trim() || 'Your buddy', shape: draft.shape, color: draft.color },
      88,
    ));
    draftName.textContent = nameInput.value.trim() || 'Your buddy';
    createSwatches.innerHTML = '';
    for (const preset of BUDDY_COLOR_PRESETS) {
      createSwatches.append(swatchButton(
        preset.color, preset.name, draft.color === preset.color,
        () => { draft.color = preset.color; renderDraft(); },
      ));
    }
    createSwatches.append(customColorInput(draft.color, 'Custom color for new buddy', (color) => {
      draft.color = normalizeHexColor(color);
      draftPreview.innerHTML = '';
      draftPreview.append(preview(
        { id: 'draft', name: nameInput.value.trim() || 'Your buddy', shape: draft.shape, color: draft.color },
        88,
      ));
    }));
  }

  function refresh(): void {
    renderGallery();
    renderColor();
  }

  // ---- create form wiring ---------------------------------------------------
  nameInput.addEventListener('input', () => {
    errorLine.hidden = true;
    draftName.textContent = nameInput.value.trim() || 'Your buddy';
  });
  shapeSelect.addEventListener('change', () => {
    draft.shape = shapeSelect.value as BuddyShape;
    renderDraft();
  });
  saveBtn.addEventListener('click', () => {
    try {
      const def = createCustomBuddy({
        name: nameInput.value, shape: draft.shape, color: draft.color,
      });
      selectBuddy(def.id);
      nameInput.value = '';
      errorLine.hidden = true;
      renderDraft();
      refresh();
      opts.onChange?.(getSelectedBuddy());
    } catch (err) {
      errorLine.textContent = err instanceof Error ? err.message : 'Could not save your buddy.';
      errorLine.hidden = false;
      nameInput.focus();
    }
  });

  renderDraft();
  refresh();

  // Another window (or this one) changed the buddy: keep gallery/color in
  // step. The create form is left untouched so typing is never clobbered.
  const unsubscribe = subscribeBuddyChanges(() => refresh());
  return unsubscribe;
}
