// One frontend bundle, one surface per Tauri window label (ui-spec §2).
// The shell loads index.html?view=main|command|companion|settings;
// ?tab= deep-links a settings tab. Browser preview works the same way.
// First run: the main window shows onboarding until it is finished or
// skipped (parwaz.onboarded); ?onboarding=1 forces it for QA.
import './tokens.css';
import './components.css';
import './app.css';
import { renderMain } from './views/main';
import { renderCommand } from './views/command';
import { renderCompanion } from './views/companion';
import { isOnboarded, renderOnboarding } from './views/onboarding';
import { renderSettings } from './views/settings';

const params = new URLSearchParams(window.location.search);
const view = params.get('view') ?? 'main';
document.body.classList.add(`view-${view}`);
document.title = view === 'settings' ? 'Parwaz Settings' : 'Parwaz';

const root = document.getElementById('app') as HTMLElement;
switch (view) {
  case 'command':
    renderCommand(root);
    break;
  case 'companion':
    renderCompanion(root);
    break;
  case 'settings':
    renderSettings(root, params.get('tab') ?? undefined);
    break;
  default:
    if (!isOnboarded() || params.get('onboarding') === '1') {
      renderOnboarding(root, { onDone: () => renderMain(root) });
    } else {
      renderMain(root);
    }
}
