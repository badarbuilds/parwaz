// Companion overlay: transparent window, buddy only + status pill + speech
// bubble (ui-spec §4). The Rust shell makes this window click-through and
// positions it bottom-right above the taskbar; in a browser preview it is
// fully interactive (hover eye-tracking, click giggle, double-click opens
// the command bar). Phase 1 drives states from brain label events — the
// 'parwaz:state' / 'parwaz:say' window events below are that seam.
import { Buddy, type BuddyState } from '../buddy';
import { toggleCommandBar } from '../bridge';
import { h } from './shared';

export function renderCompanion(root: HTMLElement): void {
  root.innerHTML = '';
  const view = h(`<div class="companion-view"></div>`);
  const buddy = new Buddy({
    size: 96,
    bubble: true,
    pill: true,
    onDoubleClick: () => void toggleCommandBar(),
  });
  view.append(buddy.element);
  root.append(view);

  window.addEventListener('parwaz:state', (e) => {
    const detail = (e as CustomEvent<{ state: BuddyState; label?: string }>).detail;
    if (detail?.state) buddy.setState(detail.state, detail.label);
  });
  window.addEventListener('parwaz:say', (e) => {
    const detail = (e as CustomEvent<{ text: string; ms?: number }>).detail;
    if (detail?.text) buddy.say(detail.text, detail.ms ?? 3600);
  });

  window.setTimeout(() => buddy.say('Hi! Hold Ctrl+Space and talk to me.', 3800), 900);
}
