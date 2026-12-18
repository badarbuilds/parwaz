// One frontend bundle, one surface per Tauri window label (ui-spec §2).
// The shell loads index.html?view=main|command|companion|settings;
// ?tab= deep-links a settings tab. Browser preview works the same way.
// First run: the main window shows onboarding until it is finished or
// skipped (parwaz.onboarded); ?onboarding=1 forces it for QA.
import './tokens.css';
import './components.css';
import './app.css';
import './logs.css';
import './live.css';
import { inTauri, invokeRaw } from './bridge';
import { renderMain } from './views/main';
import { renderCommand } from './views/command';
import { renderCompanion } from './views/companion';
import { isOnboarded, renderOnboarding } from './views/onboarding';
import { renderSettings } from './views/settings';

// Forward uncaught frontend errors to the host log (frontend_log,
// source "ui") so Settings -> Logs shows them next to host/brain
// entries. Installed before any view renders, in every window.
// Guarded: browser preview is a no-op, reporting never throws, and a
// burst of identical errors is reported once (a render loop must not
// flood the log it is trying to write to).
function installFrontendErrorForwarding(viewName: string): void {
  if (!inTauri()) return;
  const seen = new Set<string>();
  let reported = 0;
  const report = (message: string, detail?: string): void => {
    try {
      const clean = (message || 'Unknown frontend error').slice(0, 500);
      const key = `${clean}|${(detail ?? '').slice(0, 200)}`;
      if (seen.has(key) || reported >= 50) return;
      seen.add(key);
      reported += 1;
      void invokeRaw('frontend_log', {
        level: 'error',
        source: 'ui',
        message: `[${viewName}] ${clean}`,
        detail: detail ? detail.slice(0, 4000) : null,
      }).catch(() => undefined);
    } catch {
      // Logging must never break the window it is logging for.
    }
  };
  window.addEventListener('error', (event) => {
    const err = event.error instanceof Error ? event.error : null;
    report(
      err?.message ?? event.message ?? 'Uncaught error',
      err?.stack ?? (event.filename
        ? `${event.filename}:${event.lineno}:${event.colno}`
        : undefined),
    );
  });
  window.addEventListener('unhandledrejection', (event) => {
    const reason: unknown = event.reason;
    if (reason instanceof Error) {
      report(`Unhandled rejection: ${reason.message}`, reason.stack);
    } else {
      report(`Unhandled rejection: ${String(reason)}`);
    }
  });
}

const params = new URLSearchParams(window.location.search);
const view = params.get('view') ?? 'main';
installFrontendErrorForwarding(view);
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
