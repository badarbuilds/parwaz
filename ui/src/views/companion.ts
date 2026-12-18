// Companion overlay: transparent, always-on-top, click-through window with
// only the buddy in it (ui-spec §4). Fix round 1 (Lane B): the buddy is
// smaller (88px) and draggable to any screen position. SPEED IS CORE
// (Badar): a single click makes the BUDDY ITSELF active instantly —
// listening ring/pulse + tiny status pill on the buddy, NO command
// window. Voice-first; typed input is the small optional fallback via
// right-click on the buddy or Ctrl+Space (small command bar). Single
// and double click must NEVER open the command bar.
//
// How interaction works despite click-through: the Rust host polls the
// global cursor every 16ms and enables cursor events ONLY while the cursor
// is over the buddy hit rect (src-tauri/src/lib.rs, "Companion buddy"
// section). So this view receives real pointer events on the buddy, and
// clicks anywhere else pass through to the app underneath. The host also
// streams `parwaz://buddy-pointer` {hovering, dx, dy} so the buddy can
// eye-track and wave as the cursor approaches, before it is hoverable.
//
// Click vs drag: pointerdown reacts instantly (squash). Moving past 6px
// starts a host-assisted drag (begin_companion_drag / drag_companion /
// end_companion_drag — host moves the window by cursor delta and persists
// the parked position in the app config dir). Releasing without dragging
// is a click: toggle the buddy active/listening in the same frame.
// A second click within 350ms (double-click) is ignored so it cannot
// toggle straight back off; click again after that to deactivate.
//
// Activation events for Phase 1 session/voice to hook into:
//   host command  set_buddy_active {active, source}
//   Tauri events  parwaz://buddy-activated   {active:true,  source}
//                 parwaz://buddy-deactivated {active:false, source}
//                 parwaz://buddy-active-changed {active, source}
//   window event  parwaz:buddy-active (CustomEvent, same detail)
// Live mode (0.1.3, ui/LIVE-CONTRACT.md): with Live on in Settings >
// Voice / Live (the default), a buddy click toggles a continuous Live
// session — start_live_session / stop_live_session — with NO big
// screen. The buddy shows a LIVE badge and a pill naming the phase
// (Connecting / Listening / Thinking / Acting / Speaking / Waiting),
// driven by host 'parwaz://live' events. Click again or Esc twice
// stops; right-click / Ctrl+Space still opens the typed command bar.
// Turning Live off in Settings stops a running session. If the host
// has no Live commands yet, the bubble says so plainly — Live is never
// faked in the installed app (browser preview runs a labelled
// simulation so the indicators can be checked).
//
// Voice fallback (Live off in Settings): activating the buddy starts
// real mic capture in this window (voice.ts); a second click, ~1.6s of
// silence, or the 30s cap stops it, the audio goes to
// invoke('transcribe_audio') and the transcript is submitted as
// start_task {source:'voice'}. States are honest: Listening ->
// Transcribing -> Working/Done, and failures say so in the bubble with
// the typed fallback (right-click). Session events
// ('parwaz://session') drive the buddy pose/pill/bubble (inside Live
// they move the Live phase, never end the session); consent /
// confirmation requests open the main window where the card lives.
//
// Geometry contract (keep in sync with buddy.css + lib.rs): buddy 88x88
// logical px, centred horizontally, bottom edge 36px above the window
// bottom. Recommended companion window size: 208x240 logical px (60px
// side padding, 116px above the buddy — jump/spin/stretch antics and the
// speech bubble never clip at the window edge), transparent: true,
// decorations: false, shadow: false, alwaysOnTop: true, skipTaskbar:
// true, focusable: false (clicking the buddy must not steal focus; the
// command bar takes focus on activation).
import { Buddy, type BuddyState } from '../buddy';
import { activateCommandBar, inTauri, invoke, showWindow } from '../bridge';
import { addHistory, updateHistory } from '../history-store';
import {
  installSessionListener, newTaskId, stopTask as stopHostTask, submitTask,
  transcribeAudio, type SessionEventUi,
} from '../session';
import {
  LIVE_ACTIVE_WINDOW_EVENT, getLiveState, installLiveListener, isLiveActivePhase,
  liveProvider, startLiveSession, stopLiveSession,
  type LiveEventUi, type LivePhase,
} from '../live';
import { loadSettings } from '../store';
import { VoiceError, blobToBase64, startVoiceCapture, type VoiceCapture } from '../voice';
import { h } from './shared';
import { loadSavedTarget } from './target-picker';

const BUDDY_SIZE = 88;
const DRAG_THRESHOLD_PX = 6;
const CLICK_MAX_MS = 1000;
const TOGGLE_DEDUPE_MS = 350; // double-click cannot toggle back off
const DRAG_HEARTBEAT_MS = 2000;

interface BuddyPointerPayload {
  hovering: boolean;
  dx: number;
  dy: number;
}

interface TauriEventGlobal {
  event?: {
    listen: (
      event: string,
      handler: (e: { payload: BuddyPointerPayload }) => void,
    ) => Promise<() => void>;
  };
}

export function renderCompanion(root: HTMLElement): void {
  root.innerHTML = '';
  const view = h(`<div class="companion-view"></div>`);
  // app.css centres with flex + bottom padding; the geometry contract
  // above needs exact anchoring, so neutralise that inline (buddy.css
  // positions .buddy-wrap absolutely inside this view).
  view.style.display = 'block';
  view.style.padding = '0';
  // Truly transparent overlay, no visible box (Badar's PC test): inline
  // styles win over any global theme background, whatever order the
  // stylesheets load in. buddy.css carries the matching !important rules.
  for (const el of [document.documentElement, document.body, root, view]) {
    el.style.background = 'transparent';
    el.style.border = 'none';
    el.style.boxShadow = 'none';
    el.style.outline = 'none';
  }
  view.style.overflow = 'visible';

  const buddy = new Buddy({ size: BUDDY_SIZE, bubble: true, pill: true });

  // ---- Instant activation on the buddy itself (no window) ---------------
  let active = false;
  let lastToggleAt = 0;
  let capture: VoiceCapture | null = null;
  let voiceBusy = false; // transcribing / task running from voice
  let runningTaskId: string | null = null;
  let runningHistoryId: string | null = null;

  const setActiveUi = (next: boolean, source: string): void => {
    const t0 = performance.now();
    active = next;
    view.dataset.active = String(active);
    window.dispatchEvent(
      new CustomEvent('parwaz:buddy-active', { detail: { active, source } }),
    );
    void invoke('set_buddy_active', { active, source });
    const appliedMs = performance.now() - t0;
    view.dataset.activationAppliedMs = appliedMs.toFixed(2);
    requestAnimationFrame(() => {
      const paintedMs = performance.now() - t0;
      view.dataset.activationMs = paintedMs.toFixed(2);
      (window as unknown as { __parwazActivationMs?: number }).__parwazActivationMs = paintedMs;
      console.info(
        `[parwaz] buddy ${active ? 'activated' : 'deactivated'} (${source}) ` +
          `applied ${appliedMs.toFixed(2)}ms, painted ${paintedMs.toFixed(2)}ms`,
      );
    });
  };

  // ---- Live mode: buddy click toggles the session, no big screen -------
  let liveActive = false;
  let livePhase: LivePhase = 'off';
  let livePreviewTimers: number[] = [];
  let liveSettleTimer: number | undefined;

  const clearLivePreview = (): void => {
    for (const id of livePreviewTimers) window.clearTimeout(id);
    livePreviewTimers = [];
  };

  /** One place that paints a Live phase: badge + pill + pose on the
   *  buddy, dataset for QC, and the shared active flag (set_buddy_active
   *  + parwaz:buddy-active) kept in step for older host lanes. */
  const applyLivePhase = (phase: LivePhase, source: string, label?: string): void => {
    livePhase = phase;
    const nowActive = isLiveActivePhase(phase);
    view.dataset.live = String(nowActive);
    view.dataset.livePhase = phase;
    buddy.setLivePhase(phase, label);
    if (nowActive !== liveActive) {
      liveActive = nowActive;
      window.dispatchEvent(
        new CustomEvent(LIVE_ACTIVE_WINDOW_EVENT, { detail: { active: liveActive, source } }),
      );
    }
    if (nowActive !== active) setActiveUi(nowActive, source);
  };

  /** Error/stopped pill shows briefly, then the buddy settles to idle. */
  const settleLiveOff = (phase: 'error' | 'stopped', source: string, label?: string): void => {
    applyLivePhase(phase, source, label);
    window.clearTimeout(liveSettleTimer);
    liveSettleTimer = window.setTimeout(() => {
      if (livePhase === phase && !liveActive) applyLivePhase('off', source);
    }, 3200);
  };

  const startLivePreview = (source: string): void => {
    // Browser preview only (no host): labelled simulation so the LIVE
    // badge and Listening/Thinking/Speaking indicators can be checked.
    // Nothing is recorded or streamed here.
    applyLivePhase('listening', source, 'Live · Listening (preview)');
    buddy.say('Live preview (simulated) — nothing is streaming. Click me to stop.', 4200);
    const cycle = (): void => {
      if (!liveActive) return;
      livePreviewTimers.push(window.setTimeout(() => {
        if (!liveActive) return;
        applyLivePhase('thinking', source, 'Live · Thinking (preview)');
        livePreviewTimers.push(window.setTimeout(() => {
          if (!liveActive) return;
          applyLivePhase('speaking', source, 'Live · Speaking (preview)');
          buddy.say('This is how Live will look and sound. Click me to stop.', 3600);
          livePreviewTimers.push(window.setTimeout(() => {
            if (!liveActive) return;
            applyLivePhase('listening', source, 'Live · Listening (preview)');
            cycle();
          }, 3800));
        }, 2200));
      }, 5200));
    };
    cycle();
  };

  const startLive = async (source: string): Promise<void> => {
    const settings = loadSettings();
    const provider = liveProvider(settings.liveProvider);
    // Same-frame feedback: badge + Connecting pill before any await.
    window.clearTimeout(liveSettleTimer);
    applyLivePhase('connecting', source);
    buddy.say(
      `Live on — your voice and screen stream to ${provider.company} until you click me again or press Esc twice.`,
      4600,
    );
    const r = await startLiveSession(settings, source);
    if (!liveActive && livePhase !== 'connecting') return; // stopped meanwhile
    if (r.ok) {
      // Host accepted. Its 'parwaz://live' state events own the phase
      // from here; the returned state (if any) paints immediately.
      if (r.state && r.state.phase !== 'off') applyLivePhase(r.state.phase, source);
      else applyLivePhase('listening', source);
      return;
    }
    if (r.missing && !inTauri()) {
      startLivePreview(source);
      return;
    }
    settleLiveOff('error', 'live-start-failed');
    buddy.say(
      r.missing
        ? 'Live is not available in this build yet. Right-click me to type instead.'
        : `Live could not start: ${r.error ?? 'unknown error'} Right-click me to type instead.`,
      5200,
    );
  };

  const stopLive = async (source: string): Promise<void> => {
    clearLivePreview();
    settleLiveOff('stopped', source);
    buddy.say(
      source === 'esc-twice'
        ? 'Live stopped. Click me to start again.'
        : 'Live off — nothing is streaming. Click me to start again.',
      3000,
    );
    const r = await stopLiveSession(source);
    if (!r.ok && inTauri() && !r.missing) {
      // The session may still be up host-side; say so, never claim off.
      settleLiveOff('error', 'live-stop-failed');
      buddy.say(
        'I asked Live to stop but could not confirm it. Press Esc twice to stop everything.',
        5200,
      );
    }
  };

  const onLiveEvent = (e: LiveEventUi): void => {
    switch (e.kind) {
      case 'state':
        if (e.phase === 'off' || e.phase === 'stopped') {
          clearLivePreview();
          settleLiveOff('stopped', 'live-event');
        } else if (e.phase === 'error') {
          clearLivePreview();
          settleLiveOff('error', 'live-event', e.label);
        } else {
          applyLivePhase(e.phase, 'live-event', e.label);
        }
        break;
      case 'transcript':
        if (e.role === 'user') {
          if (e.final) buddy.say(`You said: ${e.text}`, 3600);
          if (liveActive) applyLivePhase('thinking', 'live-event');
        } else {
          if (liveActive) applyLivePhase('speaking', 'live-event');
          buddy.say(e.text, 4600);
        }
        break;
      case 'say':
        if (liveActive) applyLivePhase('speaking', 'live-event');
        buddy.say(e.text, 4600);
        break;
      case 'action':
        if (liveActive) applyLivePhase('acting', 'live-event');
        buddy.say(e.label, 3600);
        break;
      case 'error':
        clearLivePreview();
        settleLiveOff('error', 'live-error');
        buddy.say(e.message, 5200);
        break;
      case 'stopped':
        clearLivePreview();
        settleLiveOff('stopped', e.reason);
        buddy.say(
          e.message
            ?? (e.reason === 'esc-twice'
              ? 'Live stopped. Click me to start again.'
              : 'Live off — nothing is streaming. Click me to start again.'),
          3400,
        );
        break;
      default:
        break;
    }
  };
  installLiveListener(onLiveEvent);

  // A session may already be up (companion window reloaded): adopt it.
  void getLiveState().then((r) => {
    if (r.ok && r.state?.active) {
      applyLivePhase(r.state.phase, 'live-state');
      buddy.say('Live is on. Click me to stop, or just talk.', 3800);
    }
  });

  // Turning Live off in Settings stops a running session at once.
  window.addEventListener('storage', (e) => {
    if (e.key !== 'parwaz.settings.v1' || !liveActive) return;
    try {
      const next = JSON.parse(e.newValue ?? '{}') as { liveEnabled?: boolean };
      if (next.liveEnabled === false) void stopLive('settings-off');
    } catch { /* ignore malformed writes */ }
  });

  // Esc twice stops Live (host owns the global shortcut; this covers
  // the moments this window actually receives keys).
  let lastEscAt = 0;
  window.addEventListener('keydown', (e) => {
    if (e.key !== 'Escape' || !liveActive) return;
    const now = Date.now();
    if (now - lastEscAt < 650) {
      lastEscAt = 0;
      void stopLive('esc-twice');
    } else {
      lastEscAt = now;
    }
  });

  const voiceFailed = (e: unknown): void => {
    voiceBusy = false;
    setActiveUi(false, 'voice-error');
    buddy.setState('error', 'Voice did not work');
    buddy.say(
      e instanceof VoiceError
        ? e.message
        : 'Voice did not work. Right-click me to type instead.',
      4200,
    );
  };

  const transcribeAndRun = async (blob: Blob, mime: string): Promise<void> => {
    voiceBusy = true;
    buddy.setState('thinking', 'Transcribing');
    buddy.say('Turning your voice into text…', 2600);
    const r = await transcribeAudio(await blobToBase64(blob), mime);
    if (!r.ok || !r.text) {
      voiceBusy = false;
      setActiveUi(false, 'transcribe-failed');
      buddy.setState('error', 'Not heard');
      buddy.say(
        r.missing
          ? 'Voice transcription is not available in this build yet. Right-click me to type.'
          : r.error ?? 'No speech was recognised. Click me and try again.',
        4200,
      );
      return;
    }
    const settings = loadSettings();
    const target = settings.defaultMode === 'background' ? loadSavedTarget() : null;
    buddy.setState('thinking', 'Working');
    buddy.say(`You said: ${r.text}`, 3000);
    runningTaskId = newTaskId();
    runningHistoryId = addHistory({
      text: r.text, mode: settings.defaultMode, status: 'running',
      targetApp: target?.appName,
    }).id;
    const outcome = await submitTask({
      text: r.text,
      source: 'voice',
      mode: settings.defaultMode,
      taskId: runningTaskId,
      targetApp: target?.appName ?? null,
      driveConsent: false,
    });
    if (outcome.status === 'started') return; // session events finish it
    voiceBusy = false;
    if (runningHistoryId) {
      updateHistory(runningHistoryId, {
        status: outcome.status === 'error' ? 'failed' : 'simulated',
      });
    }
    runningTaskId = null;
    runningHistoryId = null;
    setActiveUi(false, 'task-not-started');
    buddy.setState(outcome.status === 'error' ? 'error' : 'stopped',
      outcome.status === 'error' ? 'Could not start' : 'Preview only');
    buddy.say(
      outcome.status === 'error'
        ? outcome.error
        : 'Preview only — I heard you, but tasks cannot run here yet. Right-click me to type.',
      4600,
    );
  };

  const startListening = async (source: string): Promise<void> => {
    setActiveUi(true, source);
    buddy.setState('listening', 'Listening');
    buddy.say('Listening… click me again when done.', 2600);
    try {
      capture = await startVoiceCapture();
    } catch (e) {
      capture = null;
      voiceFailed(e);
      return;
    }
    const c = capture;
    c.done.then(async ({ blob, mime }) => {
      if (capture !== c) return; // manual stop handles it
      capture = null;
      await transcribeAndRun(blob, mime);
    }).catch((e: unknown) => {
      if (capture === c) capture = null;
      if (active) voiceFailed(e);
    });
  };

  const stopListening = async (): Promise<void> => {
    const c = capture;
    capture = null;
    if (!c) {
      setActiveUi(false, 'buddy-click');
      buddy.setState('idle');
      buddy.say('Okay, resting. Click me to talk.', 2200);
      return;
    }
    try {
      const { blob, mime } = await c.stop();
      await transcribeAndRun(blob, mime);
    } catch (e) {
      voiceFailed(e);
    }
  };

  const setActive = (next: boolean, source: string): void => {
    if (next) {
      if (liveActive || capture) return;
      if (voiceBusy) {
        buddy.say('One moment — still working on that.', 2200);
        return;
      }
      // Live on (default): click toggles the Live session. Live off:
      // the one-shot voice fallback, exactly as before.
      if (loadSettings().liveEnabled) void startLive(source);
      else void startListening(source);
    } else if (liveActive) {
      void stopLive(source);
    } else if (capture) {
      void stopListening();
    } else {
      if (runningTaskId) void stopHostTask();
      setActiveUi(false, source);
      buddy.setState('idle');
      buddy.say('Okay, resting. Click me to talk.', 2200);
    }
  };
  const toggleActive = (source: string): void => {
    const now = Date.now();
    if (now - lastToggleAt < TOGGLE_DEDUPE_MS) return;
    lastToggleAt = now;
    // A click while Live is up always stops Live (even mid-action);
    // a click while one-shot capture is up sends it (stopListening).
    if (liveActive) void stopLive(source);
    else setActive(!active, source);
  };
  const openCommandBar = (): void => {
    void invoke('activate_command_bar', { source: 'buddy-right-click' }).then((ok) => {
      if (!ok) void activateCommandBar(); // bridge fallback chain
    });
  };
  view.append(buddy.element);
  root.append(view);

  // ---- Pointer: click = toggle active, drag = move, right-click = type --
  // Browser-preview fallback (no Tauri host): drag translates the buddy
  // element and persists the offset in localStorage, so the interaction
  // is still testable in `npm run dev`.
  const PREVIEW_POS_KEY = 'parwaz:companion-preview-pos';
  let previewOffset = { x: 0, y: 0 };
  if (!inTauri()) {
    try {
      const saved = JSON.parse(localStorage.getItem(PREVIEW_POS_KEY) ?? 'null') as
        | { x: number; y: number }
        | null;
      if (saved && Number.isFinite(saved.x) && Number.isFinite(saved.y)) {
        previewOffset = saved;
        buddy.element.style.translate = `${saved.x}px ${saved.y}px`;
      }
    } catch {
      /* preview only; ignore */
    }
  }

  let press: { id: number; x: number; y: number; at: number } | null = null;
  let dragging = false;
  let dragMoveQueued = false;
  let heartbeat: number | undefined;
  let suppressNextClick = false;

  const queueDragMove = (): void => {
    if (dragMoveQueued) return;
    dragMoveQueued = true;
    requestAnimationFrame(() => {
      dragMoveQueued = false;
      if (dragging) void invoke('drag_companion');
    });
  };

  const endPress = (cancelled: boolean): void => {
    if (!press) return;
    const wasDragging = dragging;
    const heldMs = Date.now() - press.at;
    press = null;
    dragging = false;
    window.clearInterval(heartbeat);
    buddy.setDragging(false);
    if (wasDragging) {
      suppressNextClick = true;
      if (inTauri()) {
        void invoke('end_companion_drag'); // host persists parked position
      } else {
        try {
          localStorage.setItem(PREVIEW_POS_KEY, JSON.stringify(previewOffset));
        } catch {
          /* preview only; ignore */
        }
      }
      buddy.say('Parked here. Click me anytime.', 2200);
    } else if (!cancelled && heldMs <= CLICK_MAX_MS) {
      toggleActive('buddy-click');
    }
  };

  buddy.element.addEventListener('pointerdown', (e) => {
    if (e.button !== 0 || press) return;
    // Bubble/pill are display-only; the hit pad around the buddy counts.
    if ((e.target as HTMLElement).closest('.buddy-bubble, .buddy-pill')) return;
    press = { id: e.pointerId, x: e.clientX, y: e.clientY, at: Date.now() };
    buddy.pressReact(); // instant feedback, before click/drag is decided
    try {
      buddy.element.setPointerCapture(e.pointerId);
    } catch {
      /* capture is best-effort; host keeps events enabled during drag */
    }
    e.preventDefault();
  });

  buddy.element.addEventListener('pointermove', (e) => {
    if (!press || e.pointerId !== press.id) return;
    const dx = e.clientX - press.x;
    const dy = e.clientY - press.y;
    if (!dragging && Math.hypot(dx, dy) > DRAG_THRESHOLD_PX) {
      dragging = true;
      buddy.setDragging(true);
      if (inTauri()) {
        void invoke('begin_companion_drag');
        // Keep the host drag alive while held still (host expires a
        // drag after 5s without activity so it can never stick).
        heartbeat = window.setInterval(() => void invoke('drag_companion'), DRAG_HEARTBEAT_MS);
      }
    }
    if (dragging) {
      if (inTauri()) {
        queueDragMove(); // host reads the real cursor; no coords needed
      } else {
        previewOffset = { x: previewOffset.x + e.movementX, y: previewOffset.y + e.movementY };
        buddy.element.style.translate = `${previewOffset.x}px ${previewOffset.y}px`;
      }
    }
  });

  buddy.element.addEventListener('pointerup', (e) => {
    if (press && e.pointerId === press.id) endPress(false);
  });
  buddy.element.addEventListener('pointercancel', (e) => {
    if (press && e.pointerId === press.id) endPress(true);
  });
  // Buddy's own click-giggle must not fire after a drag (click still
  // fires on pointerup). Capture phase on the wrap runs first.
  buddy.element.addEventListener(
    'click',
    (e) => {
      if (suppressNextClick) {
        suppressNextClick = false;
        e.stopPropagation();
        e.preventDefault();
      }
    },
    { capture: true },
  );
  // Right-click = typed-input fallback: small command bar. (Ctrl+Space
  // does the same host-side.) Left click never opens it.
  buddy.element.addEventListener('contextmenu', (e) => {
    e.preventDefault();
    openCommandBar();
  });

  // ---- Host cursor stream: eye-tracking + hover wave ---------------------
  // DOM mousemove does not exist while click-through; the host polls and
  // emits offsets. If event listening is unavailable, DOM hover (once the
  // host enables events over the buddy) still drives wave + giggle.
  const tauriEvent = (window as unknown as { __TAURI__?: TauriEventGlobal }).__TAURI__?.event;
  if (tauriEvent?.listen) {
    tauriEvent
      .listen('parwaz://buddy-pointer', ({ payload }) => {
        if (!payload || dragging) return;
        buddy.lookAt(payload.dx, payload.dy);
        if (payload.hovering) buddy.hoverReact();
      })
      .catch((err: unknown) => console.warn('[parwaz] buddy-pointer listen failed', err));
  }

  // ---- State / speech seam (Phase 1 brain events) ------------------------
  window.addEventListener('parwaz:state', (e) => {
    const detail = (e as CustomEvent<{ state: BuddyState; label?: string }>).detail;
    if (!detail?.state) return;
    if (liveActive) {
      // Inside Live, pose requests move the Live phase; 'idle'/'done'
      // never end the session (only click / Esc twice / host stopped).
      const phase: Partial<Record<BuddyState, LivePhase>> = {
        listening: 'listening', thinking: 'thinking',
        acting: 'acting', speaking: 'speaking', waiting: 'waiting',
      };
      const next = phase[detail.state];
      if (next) applyLivePhase(next, 'parwaz:state', detail.label);
      return;
    }
    buddy.setState(detail.state, detail.label);
    if (detail.state === 'idle') active = false;
    if (detail.state === 'listening') active = true;
    view.dataset.active = String(active);
  });
  // Phase 1 / other surfaces can drive activation without a click.
  window.addEventListener('parwaz:activate', (e) => {
    const detail = (e as CustomEvent<{ active?: boolean }>).detail;
    setActive(detail?.active ?? !active, 'parwaz:activate');
  });
  window.addEventListener('parwaz:say', (e) => {
    const detail = (e as CustomEvent<{ text: string; ms?: number }>).detail;
    if (detail?.text) buddy.say(detail.text, detail.ms ?? 3600);
  });

  // ---- Host session events drive the buddy ------------------------------
  const onSessionEvent = (e: SessionEventUi): void => {
    switch (e.kind) {
      case 'step':
        if (!runningTaskId || !e.taskId || e.taskId === runningTaskId) {
          if (liveActive) {
            applyLivePhase('acting', 'session-event');
            buddy.say(e.text, 3600);
          } else {
            buddy.setState('acting', e.text.length > 34 ? 'Working' : e.text);
          }
        }
        break;
      case 'label':
        if (liveActive) {
          applyLivePhase('acting', 'session-event');
          buddy.say(e.label, 3600);
        } else {
          buddy.setState('acting', e.label);
        }
        break;
      case 'say':
        if (e.text) {
          if (liveActive) applyLivePhase('speaking', 'session-event');
          buddy.say(e.text, 4200);
        }
        break;
      case 'consent-request':
      case 'confirmation-request':
        if (liveActive) applyLivePhase('waiting', 'session-event');
        else buddy.setState('waiting', 'Waiting for you');
        buddy.say('I need your OK first — check the Parwaz window.', 4200);
        void showWindow('main');
        break;
      case 'task-done':
        if (runningTaskId && (!e.taskId || e.taskId === runningTaskId)) {
          if (runningHistoryId) updateHistory(runningHistoryId, { status: 'real' });
          runningTaskId = null;
          runningHistoryId = null;
          voiceBusy = false;
          if (!liveActive) setActiveUi(false, 'task-done');
        }
        // Inside Live a finished action returns to Listening — the
        // session (and the stream) continues until the user stops it.
        if (liveActive) applyLivePhase('listening', 'session-event');
        else buddy.setState('done', 'Done');
        if (e.summary) buddy.say(e.summary, 4200);
        break;
      case 'task-failed':
        if (runningTaskId && (!e.taskId || e.taskId === runningTaskId)) {
          if (runningHistoryId) updateHistory(runningHistoryId, { status: 'failed' });
          runningTaskId = null;
          runningHistoryId = null;
          voiceBusy = false;
          if (!liveActive) setActiveUi(false, 'task-failed');
        }
        if (liveActive) applyLivePhase('listening', 'session-event');
        else buddy.setState('error', 'Something went wrong');
        if (e.reason) buddy.say(e.reason, 4600);
        break;
      case 'status':
        if ((e.state === 'idle' || e.state === 'stopped' || e.state === 'failed')
          && runningTaskId) {
          if (runningHistoryId) {
            updateHistory(runningHistoryId, {
              status: e.state === 'failed' ? 'failed' : 'stopped',
            });
          }
          runningTaskId = null;
          runningHistoryId = null;
          voiceBusy = false;
          if (liveActive) {
            applyLivePhase('listening', 'session-event');
          } else {
            setActiveUi(false, 'session-status');
            buddy.setState(e.state === 'failed' ? 'error' : 'stopped');
          }
        }
        break;
      default:
        break;
    }
  };
  installSessionListener(onSessionEvent);

  window.setTimeout(() => {
    if (active) return;
    buddy.say(
      loadSettings().liveEnabled
        ? `Hi, I am ${buddy.name}! Click me to start Live and talk — right-click to type, drag me anywhere.`
        : `Hi, I am ${buddy.name}! Click me and talk — drag me anywhere.`,
      4200,
    );
  }, 900);
}
