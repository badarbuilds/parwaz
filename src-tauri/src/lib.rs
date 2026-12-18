//! Parwaz Tauri v2 shell.
//!
//! Windows/tray/shortcut/buddy overlay: Lane B (see "Companion buddy"
//! below). Lane N wires the real session: the parwaz-session engine
//! thread (vendored freefall core + Windows backends + Lane H fast
//! paths), brain spawn from the bundled `brain/` resources with
//! settings/secrets env + `--config`, consent/confirmation card
//! events, WDA_EXCLUDEFROMCAPTURE on Parwaz's own windows, updater +
//! process + opener plugins, host speech (Windows SAPI) and host
//! transcription (Groq Whisper, else Gemini audio) for push-to-talk.
//!
//! Host contract for the UI (Lane M):
//! - Commands (Lane M contract): start_task {text, source, mode,
//!   taskId, targetApp, driveConsent} -> taskId; stop_task;
//!   set_mode {mode}; consent_answer {requestId, accepted, decision,
//!   providerId, approvedProviderIds, alwaysAllowProviderIds};
//!   confirmation_answer {confirmId, requestId, approved, reason};
//!   set_api_key {provider, key}; has_api_key; delete_api_key;
//!   list_api_key_status; get_settings; save_settings {settings}
//!   (incl. fallbackConsent + tts); test_provider_connection
//!   {provider, model}; list_windows -> [{id, title, appName, pid}];
//!   transcribe_audio {audioBase64, mime} -> string. Extras:
//!   consent_decision/confirm_decision (cards.ts invoke names, same
//!   handlers), refresh_settings, speak_text/stop_speaking,
//!   open_external_url, Lane B window/buddy commands.
//! - Logs (Lane A): commands get_logs {limit?} -> LogEntry[]
//!   (newest last), clear_logs, export_logs -> string,
//!   open_log_folder, log_stats -> {error_count, warn_count, total,
//!   log_dir}, copy_diagnostics -> string, frontend_log {level,
//!   source, message, detail?}; live event `parwaz://log` carries
//!   one LogEntry {id, ts_ms, level, source, message, detail}.
//!   Files rotate under %APPDATA%\Parwaz\logs\; secrets are
//!   redacted in logging.rs before storage. See that module.
//! - Events: `parwaz://session`, SessionEvent DTO with PascalCase
//!   `kind` (Status/LogLine/ConsentRequest/ConfirmationRequest/Say/
//!   Label/Step/BuddyTarget/BrainReady/TaskDone/TaskFailed) and
//!   camelCase fields. ConsentRequest/ConfirmationRequest carry the
//!   card payload fields (provider/fallbacks or title/action/
//!   timeoutMs) so cards are driven from these events; Drive consent
//!   is a ConsentRequest with consentKind "drive" answered via
//!   confirmation_answer/confirm_decision or consent_answer.

mod logging;
mod secrets;
mod settings_bridge;

/// Lane C: route one brain stderr/stdout line into the structured
/// log (source "brain", redacted + capped). The brain process is
/// spawned in crates/parwaz-session, so session lines normally
/// arrive here as SessionEvent::LogLine and are routed in
/// `on_session_event`; this is the direct route for any brain
/// output read inside src-tauri.
pub use logging::log_brain_line;

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use parwaz_session::{
    ConfirmMode, ConsentKind, GuiCommand, LogLevel, SessionConfig, SessionEvent, SessionHandle,
    SessionState, SettingsSnapshot, TaskSource,
};

use tauri::{
    menu::{IsMenuItem, Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Manager, PhysicalPosition, WebviewWindow, WindowEvent,
};
use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};

/// Set only by the tray Quit item; window close buttons hide to tray instead.
static QUITTING: AtomicBool = AtomicBool::new(false);

const MAIN: &str = "main";
const COMMAND_BAR: &str = "command-bar";
const COMPANION: &str = "companion";
const SETTINGS: &str = "settings";

// ---------------------------------------------------------------------------
// Window helpers
// ---------------------------------------------------------------------------

fn window(app: &AppHandle, label: &str) -> Option<WebviewWindow> {
    app.get_webview_window(label)
}

/// Tell a surface it was just shown so it can reset to its instant ready
/// state (Lane C contract: window event `parwaz:shown`, see ui/src/bridge.ts
/// and views/shared.ts `onWindowShown`). Only main / command-bar listen.
fn dispatch_shown(w: &WebviewWindow) {
    let _ = w.eval("window.dispatchEvent(new CustomEvent('parwaz:shown'));");
}

fn show(app: &AppHandle, label: &str) {
    if let Some(w) = window(app, label) {
        if let Err(e) = w.show() {
            logging::warn("window", &format!("could not show window {label}: {e}"));
        }
        maybe_exclude_from_capture(app, label);
        if label != COMPANION {
            let _ = w.set_focus();
            dispatch_shown(&w);
        }
    }
}

fn hide(app: &AppHandle, label: &str) {
    if let Some(w) = window(app, label) {
        let _ = w.hide();
    }
}

/// Position a floating window on the primary monitor. Tauri does not expose
/// the Windows work area here, so bottom offsets include an allowance for
/// the taskbar (~48 logical px) plus the spec margin (ui-spec §3.2/§4.3).
/// Phase 1: anchor to the monitor under the cursor / capture monitor.
fn position_bottom(app: &AppHandle, label: &str, align_right: bool, bottom_margin_logical: f64) {
    let Some(w) = window(app, label) else { return };
    let monitor = match w.current_monitor() {
        Ok(Some(m)) => Some(m),
        _ => w.primary_monitor().ok().flatten(),
    };
    let Some(monitor) = monitor else { return };
    let scale = monitor.scale_factor();
    let mon_pos = *monitor.position();
    let mon_size = *monitor.size();
    let win_size = w.outer_size().unwrap_or(tauri::PhysicalSize::new(0, 0));
    let margin = (24.0 * scale) as i32;
    let bottom = (bottom_margin_logical * scale) as i32;
    let x = if align_right {
        mon_pos.x + mon_size.width as i32 - win_size.width as i32 - margin
    } else {
        mon_pos.x + (mon_size.width as i32 - win_size.width as i32) / 2
    };
    let y = mon_pos.y + mon_size.height as i32 - win_size.height as i32 - bottom;
    let _ = w.set_position(PhysicalPosition::new(x.max(mon_pos.x), y.max(mon_pos.y)));
}

fn position_command_bar(app: &AppHandle) {
    // 24px above the taskbar (taskbar allowance included in the offset).
    position_bottom(app, COMMAND_BAR, false, 72.0);
}

fn position_companion_default(app: &AppHandle) {
    // Default perch only (first run / no saved position): bottom-right.
    // The buddy's feet sit BUDDY_BOTTOM_OFFSET_LOGICAL (36) above the
    // window's bottom edge (status-pill reserve), so a 24px bottom margin
    // (= 48 taskbar allowance − 24) perches the feet ~12px above the
    // taskbar. A user-dragged position is restored instead — see
    // `restore_companion_position`; never re-perch over a saved spot.
    position_bottom(app, COMPANION, true, 24.0);
}

/// Activate (never toggle-off) the command bar: position if hidden, show,
/// focus, dispatch `parwaz:shown` in that window, and emit the Tauri event
/// `parwaz://activated` with `{ "source": <source> }`. Typed-input
/// fallback only: buddy RIGHT-click, Ctrl+Space, tray, and the
/// `activate_command_bar` / `show_command_bar` commands. A left click on
/// the buddy never opens this — it activates the buddy itself instantly
/// (see `set_buddy_active`).
fn activate_command_bar_window(app: &AppHandle, source: &str) {
    if let Some(w) = window(app, COMMAND_BAR) {
        if !w.is_visible().unwrap_or(false) {
            position_command_bar(app);
            let _ = w.show();
        }
        let _ = w.set_focus();
        dispatch_shown(&w);
        let _ = app.emit(
            "parwaz://activated",
            serde_json::json!({ "source": source }),
        );
    }
}

fn toggle_command_bar_window(app: &AppHandle) {
    if let Some(w) = window(app, COMMAND_BAR) {
        if w.is_visible().unwrap_or(false) {
            let _ = w.hide();
        } else {
            activate_command_bar_window(app, "toggle");
        }
    }
}

fn open_settings_tab(app: &AppHandle, tab: Option<&str>) {
    show(app, SETTINGS);
    // Deep-link the tab by reloading the settings surface with ?tab=.
    // Whitelisted values only; never interpolate untrusted input into eval.
    if let Some(tab) = tab {
        if [
            "general", "buddy", "model", "voice", "modes", "privacy", "shortcut", "logs", "about",
        ]
        .contains(&tab)
        {
            if let Some(w) = window(app, SETTINGS) {
                let _ = w.eval(&format!(
                    "if (!location.search.includes('tab={tab}')) location.search = '?view=settings&tab={tab}';"
                ));
            }
        }
    }
}

// ===========================================================================
// Companion buddy: hover / click / drag over a click-through overlay
// (Lane B, fix round 1)
//
// Root cause of "buddy stuck, cannot move, double-click does nothing": the
// companion window had `set_ignore_cursor_events(true)` permanently, so no
// pointer event ever reached the webview. Fix: a host thread polls the
// global cursor position every 16ms and enables cursor events ONLY while
// the cursor is over the buddy's hit rect; everywhere else the overlay
// stays click-through and never blocks the app underneath. The webview
// then receives real pointer events and distinguishes click vs drag by a
// movement threshold (ui/src/views/companion.ts). Dragging itself is
// host-assisted: the webview calls begin/drag/end commands and the host
// moves the window by the cursor delta — no reliance on the webview
// knowing screen coordinates, and the end of the drag is unambiguous so
// the position can be persisted exactly then.
//
// Geometry contract with ui/src/buddy.css (.companion-view rules) and
// ui/src/views/companion.ts — keep these three in sync:
//   * buddy visual: 88x88 logical px, horizontally centred in the window;
//   * buddy bottom edge: 36 logical px above the window's bottom edge
//     (24px status pill + 6px gap + 6px bottom padding, reserved always
//     so the buddy never jumps when the pill appears);
//   * recommended companion window size: 208x240 logical px — buddy
//     stays 88px, the rest is transparent padding (60px sides, 116px
//     above) so jump/spin/stretch antics and the speech bubble never
//     clip at the window edge (Badar's PC test: visible box / clipped
//     buddy). Set in tauri.conf.json by the coordinator with
//     transparent:true, decorations:false, shadow:false,
//     alwaysOnTop:true, skipTaskbar:true, focusable:false. The hit rect
//     below is derived from the ACTUAL window size, so other sizes still
//     hit-test right as long as the CSS anchoring above holds.
//
// Honest limits: polling adds up to ~16ms hover latency; multi-monitor
// with mixed DPI and dragging across monitor boundaries are reasoned
// about (physical px throughout, clamp to the monitor under the cursor)
// but were not testable from the Linux build environment — verify on
// Windows. The buddy rect (not the whole transparent window) is clamped
// inside the work area, so the speech bubble can clip at a screen edge
// if the buddy is parked flush against it.
// ===========================================================================

/// Buddy visual size, logical px. Mirrors `size: 88` in companion.ts.
const BUDDY_LOGICAL_SIZE: f64 = 88.0;
/// Buddy bottom edge above the window bottom edge, logical px (pill reserve).
const BUDDY_BOTTOM_OFFSET_LOGICAL: f64 = 36.0;
/// Extra hit slop around the buddy visual, logical px.
const BUDDY_HIT_PAD_LOGICAL: f64 = 8.0;
/// Cursor polling interval for the hit-test thread.
const BUDDY_POLL_INTERVAL: Duration = Duration::from_millis(16);
/// Within this distance (logical px from buddy centre) the host streams
/// pointer offsets so the buddy can eye-track / wave as you approach,
/// even though the overlay is click-through there.
const BUDDY_PROXIMITY_LOGICAL: f64 = 190.0;
/// A drag with no begin/move/heartbeat for this long is treated as dead
/// (webview crash / lost pointerup) so the overlay cannot get stuck
/// non-click-through. The webview heartbeats every 2s while pressed.
const BUDDY_DRAG_STALE_AFTER: Duration = Duration::from_secs(5);

struct CompanionDrag {
    start_cursor: (f64, f64),
    start_window: PhysicalPosition<i32>,
    last_activity: Instant,
}

static COMPANION_DRAG: Mutex<Option<CompanionDrag>> = Mutex::new(None);

/// Buddy hit rect in logical px relative to the window's top-left, given
/// the window's logical size. Expanded by the hit pad.
fn buddy_hit_rect_logical(win_w: f64, win_h: f64) -> (f64, f64, f64, f64) {
    let x = (win_w - BUDDY_LOGICAL_SIZE) / 2.0 - BUDDY_HIT_PAD_LOGICAL;
    let y = win_h - BUDDY_BOTTOM_OFFSET_LOGICAL - BUDDY_LOGICAL_SIZE - BUDDY_HIT_PAD_LOGICAL;
    let side = BUDDY_LOGICAL_SIZE + 2.0 * BUDDY_HIT_PAD_LOGICAL;
    (x, y, side, side)
}

/// Cursor position relative to the buddy centre, in logical px, plus
/// whether it is inside the hit rect. None if geometry is unavailable.
fn buddy_pointer(app: &AppHandle) -> Option<(f64, f64, bool)> {
    let w = window(app, COMPANION)?;
    let cursor = app.cursor_position().ok()?;
    let pos = w.outer_position().ok()?;
    let size = w.outer_size().ok()?;
    let scale = w.scale_factor().ok().filter(|s| *s > 0.0)?;
    let win_w = size.width as f64 / scale;
    let win_h = size.height as f64 / scale;
    let rel_x = (cursor.x - pos.x as f64) / scale;
    let rel_y = (cursor.y - pos.y as f64) / scale;
    let (hx, hy, hw, hh) = buddy_hit_rect_logical(win_w, win_h);
    let hovering = rel_x >= hx && rel_x <= hx + hw && rel_y >= hy && rel_y <= hy + hh;
    let centre_x = win_w / 2.0;
    let centre_y = win_h - BUDDY_BOTTOM_OFFSET_LOGICAL - BUDDY_LOGICAL_SIZE / 2.0;
    Some((rel_x - centre_x, rel_y - centre_y, hovering))
}

fn companion_drag_active() -> bool {
    let mut guard = COMPANION_DRAG.lock().unwrap_or_else(|e| e.into_inner());
    match guard.as_ref() {
        Some(drag) if drag.last_activity.elapsed() <= BUDDY_DRAG_STALE_AFTER => true,
        Some(_) => {
            *guard = None; // stale: webview died mid-drag; unstick overlay
            false
        }
        None => false,
    }
}

/// Host hit-test thread: toggles click-through based on cursor-over-buddy
/// and streams `parwaz://buddy-pointer` `{hovering, dx, dy}` (dx/dy =
/// logical px from buddy centre) to the companion window on hover change
/// and, throttled, while the cursor is near the buddy. Runs for the life
/// of the process; exits with the app.
fn spawn_companion_hit_test(app: AppHandle) {
    std::thread::spawn(move || {
        let mut last_hovering = false;
        let mut last_near = false;
        let mut last_sent = (f64::MAX, f64::MAX);
        let mut last_emit = Instant::now() - Duration::from_secs(1);
        loop {
            std::thread::sleep(BUDDY_POLL_INTERVAL);
            let Some(w) = window(&app, COMPANION) else {
                continue;
            };
            if !w.is_visible().unwrap_or(false) {
                continue;
            }
            if companion_drag_active() {
                // Mid-drag the overlay must keep receiving pointer events
                // even if the cursor momentarily outruns the window.
                let _ = w.set_ignore_cursor_events(false);
                last_hovering = true;
                continue;
            }
            let Some((dx, dy, hovering)) = buddy_pointer(&app) else {
                continue;
            };
            if hovering != last_hovering {
                let _ = w.set_ignore_cursor_events(!hovering);
                last_hovering = hovering;
            }
            let near = dx.hypot(dy) <= BUDDY_PROXIMITY_LOGICAL;
            let moved = (dx - last_sent.0).abs() >= 2.0 || (dy - last_sent.1).abs() >= 2.0;
            let state_changed = near != last_near;
            if (near || state_changed)
                && (moved || state_changed)
                && last_emit.elapsed() >= Duration::from_millis(33)
            {
                last_sent = (dx, dy);
                last_near = near;
                last_emit = Instant::now();
                let _ = app.emit_to(
                    COMPANION,
                    "parwaz://buddy-pointer",
                    serde_json::json!({ "hovering": hovering, "dx": dx, "dy": dy }),
                );
            }
        }
    });
}

/// Clamp a proposed companion window position (physical px) so the BUDDY
/// rect stays inside a monitor work area. Prefers the monitor under
/// `cursor_hint`, then the monitor the window mostly overlaps, then the
/// primary monitor. Returns the input unchanged if no monitor is known.
fn clamp_companion_position(
    app: &AppHandle,
    pos: PhysicalPosition<i32>,
    cursor_hint: Option<(f64, f64)>,
) -> PhysicalPosition<i32> {
    let Some(w) = window(app, COMPANION) else {
        return pos;
    };
    let Ok(size) = w.outer_size() else { return pos };
    let scale = w.scale_factor().unwrap_or(1.0).max(0.1);

    let monitor = cursor_hint
        .and_then(|(x, y)| app.monitor_from_point(x, y).ok().flatten())
        .or_else(|| {
            // Monitor with the largest overlap with the proposed rect.
            let monitors = app.available_monitors().unwrap_or_default();
            monitors.into_iter().max_by_key(|m| {
                let wa = m.work_area();
                let overlap_w = (pos.x + size.width as i32)
                    .min(wa.position.x + wa.size.width as i32)
                    - pos.x.max(wa.position.x);
                let overlap_h = (pos.y + size.height as i32)
                    .min(wa.position.y + wa.size.height as i32)
                    - pos.y.max(wa.position.y);
                (overlap_w.max(0) as i64) * (overlap_h.max(0) as i64)
            })
        })
        .or_else(|| app.primary_monitor().ok().flatten());
    let Some(monitor) = monitor else { return pos };

    let wa = monitor.work_area();
    let buddy = BUDDY_LOGICAL_SIZE * scale;
    // Buddy rect offset inside the window (physical px).
    let offset_x = (size.width as f64 - buddy) / 2.0;
    let offset_y = size.height as f64 - BUDDY_BOTTOM_OFFSET_LOGICAL * scale - buddy;
    let margin = 2.0 * scale;
    let min_buddy_x = wa.position.x as f64 + margin;
    let max_buddy_x = (wa.position.x + wa.size.width as i32) as f64 - buddy - margin;
    let min_buddy_y = wa.position.y as f64 + margin;
    let max_buddy_y = (wa.position.y + wa.size.height as i32) as f64 - buddy - margin;
    let buddy_x = (pos.x as f64 + offset_x).clamp(min_buddy_x, max_buddy_x.max(min_buddy_x));
    let buddy_y = (pos.y as f64 + offset_y).clamp(min_buddy_y, max_buddy_y.max(min_buddy_y));
    PhysicalPosition::new(
        (buddy_x - offset_x).round() as i32,
        (buddy_y - offset_y).round() as i32,
    )
}

fn companion_position_path(app: &AppHandle) -> Option<std::path::PathBuf> {
    app.path()
        .app_config_dir()
        .ok()
        .map(|dir| dir.join("companion-position.json"))
}

/// Persist the companion window position (physical px) in the app config
/// dir so the buddy reappears where the user parked it.
fn save_companion_position(app: &AppHandle) {
    let (Some(path), Some(w)) = (companion_position_path(app), window(app, COMPANION)) else {
        return;
    };
    let Ok(pos) = w.outer_position() else { return };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let body = serde_json::json!({ "x": pos.x, "y": pos.y }).to_string();
    let _ = std::fs::write(path, body);
}

/// Restore a previously dragged position, clamped onto a current monitor
/// (handles unplugged monitors / resolution changes). False if there is
/// no usable saved position — caller falls back to the default perch.
fn restore_companion_position(app: &AppHandle) -> bool {
    let Some(path) = companion_position_path(app) else {
        return false;
    };
    let Ok(body) = std::fs::read_to_string(path) else {
        return false;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&body) else {
        return false;
    };
    let (Some(x), Some(y)) = (
        value.get("x").and_then(|v| v.as_i64()),
        value.get("y").and_then(|v| v.as_i64()),
    ) else {
        return false;
    };
    let Some(w) = window(app, COMPANION) else {
        return false;
    };
    let clamped = clamp_companion_position(app, PhysicalPosition::new(x as i32, y as i32), None);
    w.set_position(clamped).is_ok()
}

// ---------------------------------------------------------------------------
// Commands invoked from the web UI (see ui/src/bridge.ts)
// ---------------------------------------------------------------------------

#[tauri::command]
fn show_window(app: AppHandle, label: String) {
    match label.as_str() {
        COMMAND_BAR => activate_command_bar_window(&app, "show_window"),
        COMPANION => {
            // Never re-perch over a user-dragged spot.
            if !restore_companion_position(&app) {
                position_companion_default(&app);
            }
            show(&app, COMPANION);
        }
        MAIN | SETTINGS => show(&app, &label),
        _ => logging::warn("window", &format!("show_window: unknown label {label}")),
    }
}

#[tauri::command]
fn hide_window(app: AppHandle, label: String) {
    // The buddy never disappears (ui-spec §0.3): companion hide is refused.
    if label != COMPANION {
        hide(&app, &label);
    }
}

#[tauri::command]
fn toggle_command_bar(app: AppHandle) {
    toggle_command_bar_window(&app);
}

/// Canonical activate command (Lane C contract): show + focus the command
/// bar, dispatch `parwaz:shown` in it, emit `parwaz://activated`.
/// `source` is optional ("buddy-right-click", "main-button", …) for logging /
/// future routing; omitting it is fine.
#[tauri::command]
fn activate_command_bar(app: AppHandle, source: Option<String>) {
    activate_command_bar_window(&app, source.as_deref().unwrap_or("activate_command_bar"));
}

/// Alias of `activate_command_bar` under the plainer name.
#[tauri::command]
fn show_command_bar(app: AppHandle, source: Option<String>) {
    activate_command_bar_window(&app, source.as_deref().unwrap_or("show_command_bar"));
}

/// Buddy left-click activation (speed is core): the buddy itself becomes
/// active/listening in its own overlay — NO command window. The webview
/// applies the visual state synchronously; this command only broadcasts
/// for Phase 1 session/voice to hook into:
///   parwaz://buddy-activated      {active:true,  source}
///   parwaz://buddy-deactivated    {active:false, source}
///   parwaz://buddy-active-changed {active, source}
#[tauri::command]
fn set_buddy_active(app: AppHandle, active: bool, source: Option<String>) {
    let source = source.unwrap_or_else(|| "buddy-click".to_string());
    logging::debug(
        "buddy",
        &format!(
            "buddy {} via {source}",
            if active { "activated" } else { "deactivated" }
        ),
    );
    let payload = serde_json::json!({ "active": active, "source": source });
    let _ = app.emit(
        if active {
            "parwaz://buddy-activated"
        } else {
            "parwaz://buddy-deactivated"
        },
        payload.clone(),
    );
    let _ = app.emit("parwaz://buddy-active-changed", payload);
}

#[tauri::command]
fn open_settings(app: AppHandle, tab: Option<String>) {
    open_settings_tab(&app, tab.as_deref());
}

/// Legacy/manual override. Note the hit-test thread reasserts the correct
/// click-through state within ~16ms based on cursor-over-buddy, so this
/// is only useful for debugging; the buddy hover/drag path does not need it.
#[tauri::command]
fn set_companion_click_through(app: AppHandle, enabled: bool) {
    if let Some(w) = window(&app, COMPANION) {
        let _ = w.set_ignore_cursor_events(enabled);
    }
}

/// Pointer pressed on the buddy and moved past the drag threshold
/// (webview decides click vs drag). Records the grab point; the host
/// moves the window from here so screen coordinates stay host-side.
#[tauri::command]
fn begin_companion_drag(app: AppHandle) {
    let (Ok(cursor), Some(w)) = (app.cursor_position(), window(&app, COMPANION)) else {
        return;
    };
    let Ok(start_window) = w.outer_position() else {
        return;
    };
    let _ = w.set_ignore_cursor_events(false);
    let mut guard = COMPANION_DRAG.lock().unwrap_or_else(|e| e.into_inner());
    *guard = Some(CompanionDrag {
        start_cursor: (cursor.x, cursor.y),
        start_window,
        last_activity: Instant::now(),
    });
}

/// Pointer moved (or heartbeat) during a buddy drag: move the window by
/// the cursor delta from the grab point, clamped to the work area of the
/// monitor under the cursor.
#[tauri::command]
fn drag_companion(app: AppHandle) {
    let Ok(cursor) = app.cursor_position() else {
        return;
    };
    let target = {
        let mut guard = COMPANION_DRAG.lock().unwrap_or_else(|e| e.into_inner());
        let Some(drag) = guard.as_mut() else { return };
        drag.last_activity = Instant::now();
        PhysicalPosition::new(
            drag.start_window.x + (cursor.x - drag.start_cursor.0).round() as i32,
            drag.start_window.y + (cursor.y - drag.start_cursor.1).round() as i32,
        )
    };
    if let Some(w) = window(&app, COMPANION) {
        let clamped = clamp_companion_position(&app, target, Some((cursor.x, cursor.y)));
        let _ = w.set_position(clamped);
    }
}

/// Pointer released after a buddy drag: persist the parked position and
/// hand click-through control back to the hit-test thread.
#[tauri::command]
fn end_companion_drag(app: AppHandle) {
    {
        let mut guard = COMPANION_DRAG.lock().unwrap_or_else(|e| e.into_inner());
        *guard = None;
    }
    save_companion_position(&app);
    if let Some(w) = window(&app, COMPANION) {
        let hovering = buddy_pointer(&app).map(|(_, _, h)| h).unwrap_or(false);
        let _ = w.set_ignore_cursor_events(!hovering);
    }
}

#[tauri::command]
fn quit_app(app: AppHandle) {
    logging::info("app", "quit requested from UI");
    QUITTING.store(true, Ordering::SeqCst);
    shutdown_session(&app);
    stop_speech_child();
    app.exit(0);
}

// ===========================================================================
// Structured logs (Lane A): commands + live event over logging.rs
//
// LogEntry DTO fields are snake_case exactly as contracted with the
// logs UI: {id, ts_ms, level, source, message, detail}. Live event
// `parwaz://log` emits one DTO per new entry. Files rotate under
// %APPDATA%\Parwaz\logs\ (see resolve_log_dir); redaction happens
// in logging.rs before storage, never here.
// ===========================================================================

#[derive(Clone, serde::Serialize)]
struct LogEntryDto {
    id: u64,
    ts_ms: i64,
    level: &'static str,
    source: String,
    message: String,
    detail: Option<String>,
}

impl From<&logging::LogEntry> for LogEntryDto {
    fn from(entry: &logging::LogEntry) -> LogEntryDto {
        LogEntryDto {
            id: entry.id,
            ts_ms: entry.ts_ms,
            level: entry.level.as_str(),
            source: entry.source.clone(),
            message: entry.message.clone(),
            detail: entry.detail.clone(),
        }
    }
}

#[derive(serde::Serialize)]
struct LogStatsDto {
    error_count: usize,
    warn_count: usize,
    total: usize,
    log_dir: String,
}

/// Log dir: %APPDATA%\Parwaz\logs on Windows (the same Parwaz
/// folder settings live in, via settings_bridge::parwaz_config_dir
/// — Tauri's app_data_dir would give %APPDATA%\com.parwaz.app
/// instead). Falls back to the Tauri app data dir, then temp.
fn resolve_log_dir(app: Option<&AppHandle>) -> std::path::PathBuf {
    if let Ok(dir) = settings_bridge::parwaz_config_dir() {
        return dir.join("logs");
    }
    if let Some(app) = app {
        if let Ok(dir) = app.path().app_data_dir() {
            return dir.join("logs");
        }
    }
    std::env::temp_dir().join("Parwaz").join("logs")
}

/// Init before the Tauri builder so startup/panic errors land in
/// the log; the live-event sink is wired in setup once an
/// AppHandle exists.
fn init_logging() {
    logging::init(Some(resolve_log_dir(None)), env!("CARGO_PKG_VERSION"));
    logging::install_panic_hook();
}

fn wire_log_sink(app: &AppHandle) {
    // Re-resolve with the app handle (app-data fallback) and point
    // the file writer there; normally the same dir as init_logging.
    logging::init(
        Some(resolve_log_dir(Some(app))),
        &app.package_info().version.to_string(),
    );
    let sink_app = app.clone();
    logging::set_sink(std::sync::Arc::new(move |entry: &logging::LogEntry| {
        let _ = sink_app.emit("parwaz://log", LogEntryDto::from(entry));
    }));
}

/// Newest last; `limit` omitted = whole ring buffer (2000 max).
#[tauri::command]
fn get_logs(limit: Option<usize>) -> Vec<LogEntryDto> {
    logging::get_logs(limit)
        .iter()
        .map(LogEntryDto::from)
        .collect()
}

/// Clears the ring buffer and the persisted log files.
#[tauri::command]
fn clear_logs() {
    logging::clear_logs();
}

/// Full redacted log text (persisted files, oldest first).
#[tauri::command]
fn export_logs() -> String {
    logging::export_logs()
}

#[tauri::command]
fn open_log_folder() -> Result<(), String> {
    let dir = logging::ensure_log_dir()?;
    #[cfg(windows)]
    let mut command = {
        let mut c = std::process::Command::new("explorer.exe");
        c.arg(&dir);
        c
    };
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut c = std::process::Command::new("open");
        c.arg(&dir);
        c
    };
    #[cfg(not(any(windows, target_os = "macos")))]
    let mut command = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(&dir);
        c
    };
    // Spawn only: explorer.exe exits 1 even on success.
    command
        .spawn()
        .map(|_| ())
        .map_err(|_| "Could not open the log folder.".to_string())
}

/// Counts are over this session's in-memory ring buffer.
#[tauri::command]
fn log_stats() -> LogStatsDto {
    let stats = logging::log_stats();
    LogStatsDto {
        error_count: stats.error_count,
        warn_count: stats.warn_count,
        total: stats.total,
        log_dir: stats.log_dir,
    }
}

/// Redacted summary for support reports: version, OS, provider
/// name only (never a key), counts, recent errors.
#[tauri::command]
fn copy_diagnostics() -> String {
    let provider = settings_bridge::load_settings()
        .ok()
        .map(|settings| settings.provider_id);
    logging::diagnostics(provider.as_deref())
}

/// UI errors land in the same log. `source` defaults to "ui";
/// known tags (updater, voice, window, ...) pass through.
#[tauri::command]
fn frontend_log(level: String, source: Option<String>, message: String, detail: Option<String>) {
    let source = source
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "ui".to_string());
    logging::log(
        logging::Level::parse(&level),
        &source,
        &message,
        detail.as_deref(),
    );
}

// ===========================================================================
// Lane N: session engine, card events, buddy flight, speech, transcription
// ===========================================================================

struct HostState {
    session: Mutex<Option<SessionHandle>>,
    task_seq: AtomicU64,
    /// Fallback companies approved on the last consent card (consent
    /// keys). Per-task approval: replaced on every consent_decision.
    fallback_consent: Mutex<Vec<String>>,
    /// Request ids of Drive-consent cards currently up (they ride the
    /// confirm card, so confirm_decision routes by id).
    drive_consent_ids: Arc<Mutex<HashSet<String>>>,
    /// Bumped per buddy flight; a stale animation thread stops.
    flight_gen: Arc<AtomicU64>,
}

impl HostState {
    fn new() -> Self {
        HostState {
            session: Mutex::new(None),
            task_seq: AtomicU64::new(0),
            fallback_consent: Mutex::new(Vec::new()),
            drive_consent_ids: Arc::new(Mutex::new(HashSet::new())),
            flight_gen: Arc::new(AtomicU64::new(0)),
        }
    }

    fn send(&self, cmd: GuiCommand) -> Result<(), String> {
        let guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
        match guard.as_ref() {
            Some(handle) => handle.send(cmd),
            None => Err("Parwaz session is not running yet".into()),
        }
    }
}

/// Settings + secrets -> session snapshot. Key values only ever enter
/// the snapshot env (brain child process); never the UI or logs.
fn build_snapshot(
    state: &HostState,
) -> Result<(settings_bridge::Settings, SettingsSnapshot), String> {
    let settings = settings_bridge::load_settings()?;
    let mut env = secrets::env_for_brain().map_err(|e| e.0)?;
    // Presence signal for the brain's missing-key wording (names only).
    env.push((
        "FREEFALL_APP_KEYS".into(),
        secrets::app_keys_env_value().map_err(|e| e.0)?,
    ));
    env.extend(settings_bridge::extra_env_for_brain(&settings));
    let snapshot = SettingsSnapshot {
        provider_spec: Some(settings_bridge::app_provider_spec(&settings)),
        // Always named: the brain default STT is a hosted OpenAI model.
        stt_spec: Some(settings_bridge::stt_spec(&settings)),
        confirm_mode: if settings.confirm_risky {
            ConfirmMode::Ask
        } else {
            ConfirmMode::Approve
        },
        fast_path_enabled: true,
        // Standing Settings consent union per-task card ticks.
        fallback_consent: {
            let mut consent = settings.fallback_consent.clone();
            for key in state
                .fallback_consent
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
            {
                if !consent.contains(key) {
                    consent.push(key.clone());
                }
            }
            consent
        },
        tts_spec: Some(settings_bridge::tts_spec(&settings)),
        env,
    };
    Ok((settings, snapshot))
}

/// Push a fresh snapshot to the session (brain restarts before the
/// next task if provider/STT/TTS/consent/keys changed). Called on
/// start_task and consent_decision, so Settings saves and key changes
/// apply without the UI having to notify the host separately.
fn refresh_session_settings(state: &HostState) -> Result<settings_bridge::Settings, String> {
    let (settings, snapshot) = build_snapshot(state)?;
    state.send(GuiCommand::SettingsSnapshot(snapshot))?;
    Ok(settings)
}

/// Make sure config.toml exists before the brain is spawned with
/// `--config <path>` (an explicit missing config is a brain error).
fn ensure_settings_files() {
    if let Ok(path) = settings_bridge::config_path() {
        if !path.is_file() {
            let settings = settings_bridge::load_settings().unwrap_or_default();
            if let Err(e) = settings_bridge::persist_settings(settings) {
                logging::error("app", &format!("could not create settings file: {e}"));
                eprintln!("parwaz: could not create settings file: {e}");
            }
        }
    }
}

fn brain_python_path(app: &AppHandle) -> Option<std::path::PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(resource_dir) = app.path().resource_dir() {
        candidates.push(resource_dir.join("brain").join("python").join("python.exe"));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("brain").join("python").join("python.exe"));
            candidates.push(
                dir.join("..")
                    .join("brain")
                    .join("python")
                    .join("python.exe"),
            );
        }
    }
    candidates.into_iter().find(|p| p.is_file())
}

fn spawn_session(app: &AppHandle) {
    ensure_settings_files();
    let state = app.state::<HostState>();
    let (settings, snapshot) = match build_snapshot(&state) {
        Ok(pair) => pair,
        Err(e) => {
            logging::error("session", &format!("session not started: {e}"));
            eprintln!("parwaz: session not started: {e}");
            return;
        }
    };
    // Provider name only — keys never enter the log.
    logging::info(
        "session",
        &format!(
            "starting session engine (provider {})",
            settings.provider_id
        ),
    );
    let consent_path = settings_bridge::parwaz_config_dir()
        .ok()
        .map(|dir| dir.join("consent.json"));
    let cfg = SessionConfig {
        brain_url: freefall_protocol_url(),
        exe_path: std::env::current_exe().unwrap_or_default(),
        brain_python: brain_python_path(app),
        brain_config_path: settings_bridge::config_path().ok(),
        consent_path,
        settings: snapshot,
        use_fake_backends: false,
        fast_path: Some(parwaz_session::fastpath::windows_executor()),
        task_timeout: Duration::from_secs_f64(settings.max_seconds.clamp(30.0, 1800.0)),
    };
    let sink_app = app.clone();
    let drive_ids = state.drive_consent_ids.clone();
    let flight_gen = state.flight_gen.clone();
    let handle = SessionHandle::spawn(
        cfg,
        Box::new(move |event| on_session_event(&sink_app, &drive_ids, &flight_gen, event)),
    );
    *state.session.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
}

/// The brain's default loopback URL (protocol constant, via session
/// config default so lib.rs needs no protocol dependency).
fn freefall_protocol_url() -> String {
    SessionConfig::new(std::path::PathBuf::new()).brain_url
}

fn shutdown_session(app: &AppHandle) {
    if let Some(state) = app.try_state::<HostState>() {
        if let Some(handle) = state
            .session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            // Brain also exits on stdin close (FREEFALL_EXIT_WITH_APP),
            // so not joining here cannot orphan it.
            let _ = handle.send(GuiCommand::Shutdown);
        }
    }
}

/// Session event -> UI: the ONLY session event channel is
/// `parwaz://session` (Lane M contract). Drive-consent ids are
/// recorded for answer routing; BuddyTarget flies the buddy host-side.
fn on_session_event(
    app: &AppHandle,
    drive_ids: &Arc<Mutex<HashSet<String>>>,
    flight_gen: &Arc<AtomicU64>,
    event: SessionEvent,
) {
    if let SessionEvent::ConsentRequest {
        request_id,
        kind: ConsentKind::Drive,
        ..
    } = &event
    {
        drive_ids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(request_id.clone());
    }
    if let SessionEvent::BuddyTarget {
        point: Some(point), ..
    } = &event
    {
        fly_buddy(app.clone(), *point, flight_gen.clone());
    }
    log_session_event(&event);
    let _ = app.emit("parwaz://session", session_event_json(&event));
}

/// Session event -> structured log. Only short kinds/results are
/// recorded: task text, Say text, consent/confirmation summaries
/// and TaskDone summaries are content and never logged. LogLine
/// messages are diagnostics by contract (no keys/titles/screen
/// content) and are redacted again in logging.rs.
fn log_session_event(event: &SessionEvent) {
    match event {
        SessionEvent::LogLine {
            level,
            source,
            message,
        } => {
            let level = match level {
                LogLevel::Info => logging::Level::Info,
                LogLevel::Warn => logging::Level::Warn,
                LogLevel::Error => logging::Level::Error,
            };
            logging::log(level, source.as_str(), message, None);
        }
        SessionEvent::Status {
            state: SessionState::Failed { reason },
        } => logging::error("session", &format!("session failed: {reason}")),
        SessionEvent::Status { state } => {
            let name = match state {
                SessionState::Idle => "idle",
                SessionState::Starting => "starting",
                SessionState::Running { .. } => "running",
                SessionState::Stopping => "stopping",
                SessionState::Stopped => "stopped",
                SessionState::Failed { .. } => "failed",
            };
            logging::debug("session", &format!("status {name}"));
        }
        SessionEvent::ConsentRequest { kind, .. } => {
            let kind = match kind {
                ConsentKind::Drive => "drive",
                ConsentKind::RecipientDisclosure => "recipient_disclosure",
            };
            logging::info("consent", &format!("consent requested ({kind})"));
        }
        SessionEvent::ConfirmationRequest { countdown_s, .. } => logging::info(
            "consent",
            &format!("confirmation requested (timeout {countdown_s}s)"),
        ),
        SessionEvent::BrainReady {
            provider,
            stt,
            verified,
        } => logging::info(
            "brain",
            &format!(
                "brain ready provider={} stt={} verified={verified}",
                provider.as_deref().unwrap_or("unknown"),
                stt.as_deref().unwrap_or("unknown")
            ),
        ),
        SessionEvent::Step { text, .. } => {
            // Short command kind only ("Opening Chrome", "click").
            logging::debug("fastpath", &format!("step: {text}"));
        }
        SessionEvent::BuddyTarget { label, .. } => {
            logging::debug("buddy", &format!("buddy target: {label}"));
        }
        SessionEvent::TaskDone { .. } => logging::info("session", "task done"),
        SessionEvent::TaskFailed { reason, .. } => {
            logging::error("session", &format!("task failed: {reason}"))
        }
        // Say / Label carry spoken/status content; not logged.
        SessionEvent::Say { .. } | SessionEvent::Label { .. } => {}
    }
}

/// SessionEvent DTO (Lane M): PascalCase kind in `type` (mirrored in
/// `kind`, except ConsentRequest where `kind`/`consentKind` carry
/// "drive"|"recipient_disclosure" for the UI normalizer), camelCase
/// fields.
/// ConsentRequest/ConfirmationRequest also carry the cards.ts payload
/// fields so the UI drives cards from these events alone.
fn session_event_json(event: &SessionEvent) -> serde_json::Value {
    match event {
        SessionEvent::Status { state } => {
            let (name, task_id, reason) = match state {
                SessionState::Idle => ("idle", None, None),
                SessionState::Starting => ("starting", None, None),
                SessionState::Running { task_id } => ("running", Some(task_id.as_str()), None),
                SessionState::Stopping => ("stopping", None, None),
                SessionState::Stopped => ("stopped", None, None),
                SessionState::Failed { reason } => ("failed", None, Some(reason.as_str())),
            };
            serde_json::json!({ "kind": "Status", "type": "Status", "state": name, "taskId": task_id, "reason": reason })
        }
        SessionEvent::LogLine {
            level,
            source,
            message,
        } => serde_json::json!({
            "kind": "LogLine", "type": "LogLine",
            "level": match level { LogLevel::Info => "info", LogLevel::Warn => "warn", LogLevel::Error => "error" },
            "source": source.as_str(),
            "message": message,
        }),
        SessionEvent::ConsentRequest {
            request_id,
            kind: ConsentKind::Drive,
            summary,
        } => serde_json::json!({
            "kind": "drive", "type": "ConsentRequest",
            "requestId": request_id,
            "consentKind": "drive",
            "summary": summary,
            // Confirm-card fields (cards.ts ConfirmRequest shape).
            "title": "Let Parwaz drive?",
            "action": summary,
            "risk": "medium",
            "timeoutMs": 120_000,
            "approveLabel": "Allow for this task",
            "denyLabel": "Cancel",
        }),
        SessionEvent::ConsentRequest {
            request_id,
            kind: ConsentKind::RecipientDisclosure,
            summary,
        } => {
            let mut payload = consent_card_payload(request_id, summary);
            payload["kind"] = serde_json::json!("recipient_disclosure");
            payload["type"] = serde_json::json!("ConsentRequest");
            payload["consentKind"] = serde_json::json!("recipient_disclosure");
            payload["summary"] = serde_json::json!(summary);
            payload
        }
        SessionEvent::ConfirmationRequest {
            confirm_id,
            summary,
            countdown_s,
        } => serde_json::json!({
            "kind": "ConfirmationRequest", "type": "ConfirmationRequest",
            "confirmId": confirm_id,
            "requestId": confirm_id,
            "summary": summary,
            "countdownS": countdown_s,
            // Confirm-card fields (cards.ts ConfirmRequest shape).
            "title": "Approve this step?",
            "action": summary,
            "risk": "high",
            "timeoutMs": countdown_s.saturating_mul(1000),
        }),
        SessionEvent::Say { text } => {
            serde_json::json!({ "kind": "Say", "type": "Say", "text": text })
        }
        SessionEvent::Label { label, detail } => {
            serde_json::json!({ "kind": "Label", "type": "Label", "label": label, "detail": detail })
        }
        SessionEvent::Step { task_id, text } => {
            serde_json::json!({ "kind": "Step", "type": "Step", "taskId": task_id, "text": text })
        }
        SessionEvent::BuddyTarget { label, point } => serde_json::json!({
            "kind": "BuddyTarget", "type": "BuddyTarget",
            "label": label,
            "point": point.map(|(x, y)| serde_json::json!([x, y])),
        }),
        SessionEvent::BrainReady {
            provider,
            stt,
            verified,
        } => serde_json::json!({
            "kind": "BrainReady", "type": "BrainReady", "provider": provider, "stt": stt, "verified": verified,
        }),
        SessionEvent::TaskDone { task_id, summary } => {
            serde_json::json!({ "kind": "TaskDone", "type": "TaskDone", "taskId": task_id, "summary": summary })
        }
        SessionEvent::TaskFailed { task_id, reason } => {
            serde_json::json!({ "kind": "TaskFailed", "type": "TaskFailed", "taskId": task_id, "reason": reason })
        }
    }
}

fn provider_display(id: &str) -> (&'static str, &'static str) {
    // (display name, company) for the consent card. Host-side mirror
    // of the catalog's headline providers; unknown ids show as-is.
    match id {
        "gemini" => ("Google Gemini", "Google"),
        "groq" => ("Groq", "Groq"),
        "openrouter" => ("OpenRouter", "OpenRouter"),
        "cloudflare" => ("Cloudflare Workers AI", "Cloudflare"),
        "sambanova" => ("SambaNova", "SambaNova"),
        "ovh" => ("OVHcloud AI", "OVHcloud"),
        "openai" => ("OpenAI", "OpenAI"),
        "anthropic" => ("Claude", "Anthropic"),
        "demo" => ("Demo (offline)", "This PC"),
        _ => ("", ""),
    }
}

/// cards.ts ConsentRequest payload for recipient disclosure. The
/// fallback list mirrors the brain's DEFAULT_PROVIDER_FALLBACKS
/// companies; each needs its own tick and is approved per task only.
fn consent_card_payload(request_id: &str, summary: &str) -> serde_json::Value {
    let settings = settings_bridge::load_settings().unwrap_or_default();
    let primary = settings.provider_id.clone();
    let (name, company) = provider_display(&primary);
    let fallbacks: Vec<serde_json::Value> = [
        "gemini",
        "groq",
        "openrouter",
        "cloudflare",
        "sambanova",
        "ovh",
    ]
    .into_iter()
    .filter(|id| *id != primary)
    .map(|id| {
        let (name, company) = provider_display(id);
        serde_json::json!({ "id": id, "name": name, "company": company })
    })
    .collect();
    serde_json::json!({
        "requestId": request_id,
        "provider": {
            "id": primary,
            "name": if name.is_empty() { primary.as_str() } else { name },
            "company": if company.is_empty() { primary.as_str() } else { company },
            "model": settings_bridge::effective_model(&settings),
            "local": primary == "demo",
        },
        "fallbacks": fallbacks,
        "taskSummary": summary,
        "whatSent": ["A screenshot of your screen", "Your task text"],
        "scope": "screen",
        "allowAlways": true,
    })
}

/// Fly the companion window so the buddy lands beside `point`
/// (physical screen px; brain target points are display points, exact
/// at 100% scaling — see report limits). Smooth host-side animation;
/// a user drag or a newer flight cancels it.
fn fly_buddy(app: AppHandle, point: (i64, i64), flight_gen: Arc<AtomicU64>) {
    let my_gen = flight_gen.fetch_add(1, Ordering::SeqCst) + 1;
    std::thread::spawn(move || {
        let Some(w) = window(&app, COMPANION) else {
            return;
        };
        let (Ok(start), Ok(size), Ok(scale)) =
            (w.outer_position(), w.outer_size(), w.scale_factor())
        else {
            return;
        };
        let scale = scale.max(0.1);
        // Buddy centre inside the window (physical px), mirroring the
        // hit-rect geometry: centred, bottom edge 36 logical above base.
        let centre_x = size.width as f64 / 2.0;
        let centre_y =
            size.height as f64 - (BUDDY_BOTTOM_OFFSET_LOGICAL + BUDDY_LOGICAL_SIZE / 2.0) * scale;
        // Land beside the target, not on top of it.
        let desired = PhysicalPosition::new(
            (point.0 as f64 - centre_x + 72.0 * scale).round() as i32,
            (point.1 as f64 - centre_y).round() as i32,
        );
        let target =
            clamp_companion_position(&app, desired, Some((point.0 as f64, point.1 as f64)));
        const STEPS: u32 = 28;
        for step in 1..=STEPS {
            if flight_gen.load(Ordering::SeqCst) != my_gen || companion_drag_active() {
                return;
            }
            let t = step as f64 / STEPS as f64;
            let eased = 1.0 - (1.0 - t).powi(3);
            let x = start.x as f64 + (target.x - start.x) as f64 * eased;
            let y = start.y as f64 + (target.y - start.y) as f64 * eased;
            let _ = w.set_position(PhysicalPosition::new(x.round() as i32, y.round() as i32));
            std::thread::sleep(Duration::from_millis(16));
        }
        save_companion_position(&app);
    });
}

/// WDA_EXCLUDEFROMCAPTURE for one own window (Windows 10 2004+), so
/// Parwaz surfaces stay out of captured frames. Skipped when the user
/// enabled "let the model see Parwaz" in Settings.
fn maybe_exclude_from_capture(app: &AppHandle, label: &str) {
    #[cfg(windows)]
    {
        let let_model_see = settings_bridge::load_settings()
            .map(|s| s.let_model_see_parwaz)
            .unwrap_or(false);
        if let_model_see {
            return;
        }
        if let Some(w) = window(app, label) {
            if let Ok(hwnd) = w.hwnd() {
                let _ = freefall_windows::fastpath::exclude_from_capture(hwnd.0 as isize);
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (app, label);
    }
}

// ---------------------------------------------------------------------------
// Session commands (UI contract in the module docs)
// ---------------------------------------------------------------------------

#[tauri::command]
fn start_task(
    state: tauri::State<'_, HostState>,
    text: String,
    source: Option<String>,
    mode: Option<String>,
    task_id: Option<String>,
    drive_consent: Option<bool>,
    target_app: Option<String>,
) -> Result<String, String> {
    let text = text.trim().to_string();
    if text.is_empty() {
        return Err("Say or type what Parwaz should do first.".into());
    }
    if text.chars().count() > 4000 {
        return Err("That task is too long (4000 characters max).".into());
    }
    // Fresh keys/settings/consent apply to this task.
    let settings = refresh_session_settings(&state).map_err(|e| {
        logging::error("session", &format!("task not started: {e}"));
        e
    })?;
    let mode_name = mode
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .unwrap_or(&settings.default_mode);
    let mode = parwaz_session::mode_from_str(mode_name).ok_or_else(|| {
        logging::warn(
            "session",
            &format!("task not started: unknown mode {mode_name}"),
        );
        format!("Unknown mode \"{mode_name}\".")
    })?;
    let task_id = task_id
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| {
            let seq = state.task_seq.fetch_add(1, Ordering::SeqCst) + 1;
            let millis = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0);
            format!("task-{millis}-{seq}")
        });
    let task_source = match source.as_deref() {
        Some("voice") => TaskSource::Voice,
        Some("fastpath") | Some("fast-path") => TaskSource::FastPath,
        _ => TaskSource::Typed,
    };
    // Kind/mode only — the task text itself is never logged.
    logging::info(
        if task_source == TaskSource::FastPath {
            "fastpath"
        } else if task_source == TaskSource::Voice {
            "voice"
        } else {
            "session"
        },
        &format!("task started (mode {mode_name})"),
    );
    state
        .send(GuiCommand::StartTask {
            task_id: task_id.clone(),
            text,
            mode,
            // Per-task Drive consent comes from the card; the engine asks
            // when this is false in Drive mode. Never persisted always-on.
            drive_consent: drive_consent.unwrap_or(false),
            source: task_source,
            target_app: target_app
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty()),
        })
        .map_err(|e| {
            logging::error("session", &format!("task not started: {e}"));
            e
        })?;
    Ok(task_id)
}

#[tauri::command]
fn stop_task(state: tauri::State<'_, HostState>) -> Result<(), String> {
    logging::info("session", "task stop requested");
    state.send(GuiCommand::StopTask).map_err(|e| {
        logging::warn("session", &format!("stop failed: {e}"));
        e
    })
}

#[tauri::command]
fn set_mode(state: tauri::State<'_, HostState>, mode: String) -> Result<(), String> {
    let mode = parwaz_session::mode_from_str(mode.trim())
        .ok_or_else(|| format!("Unknown mode \"{}\".", mode.trim()))?;
    state.send(GuiCommand::SetMode { mode })
}

/// Shared consent-answer handling. Approved fallbacks become this
/// task's card consent (union with standing Settings fallbackConsent
/// in the snapshot; brain restarts before the task if they changed);
/// cancel approves nothing. Standing consent is managed in Settings,
/// not persisted from a card tick.
fn handle_consent_answer(
    state: &HostState,
    request_id: String,
    accepted: bool,
    provider_id: Option<String>,
    approved_provider_ids: Option<Vec<String>>,
) -> Result<(), String> {
    state
        .drive_consent_ids
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&request_id);
    let mut approved: Vec<String> = Vec::new();
    if accepted {
        for id in approved_provider_ids.unwrap_or_default() {
            let id = id.trim().to_ascii_lowercase();
            let valid = !id.is_empty()
                && id.len() <= 64
                && id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.'));
            if valid && Some(&id) != provider_id.as_ref() && !approved.contains(&id) {
                approved.push(id);
            }
        }
    }
    *state
        .fallback_consent
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = approved;
    // Apply before answering, so the restarted brain (if any) is the
    // one the task runs on.
    if let Err(e) = refresh_session_settings(state) {
        logging::warn(
            "consent",
            &format!("settings refresh before consent answer failed: {e}"),
        );
    }
    logging::info(
        "consent",
        if accepted {
            "consent accepted"
        } else {
            "consent refused"
        },
    );
    state
        .send(GuiCommand::ConsentAnswer {
            request_id,
            accepted,
        })
        .map_err(|e| {
            logging::error("consent", &format!("consent answer not delivered: {e}"));
            e
        })
}

/// Lane M: consent_answer {requestId, accepted, decision, providerId,
/// approvedProviderIds, alwaysAllowProviderIds}. `decision`
/// ("allow_once"|"always_allow"|"cancel", cards.ts) wins over
/// `accepted` when both are sent.
#[tauri::command]
fn consent_answer(
    state: tauri::State<'_, HostState>,
    request_id: String,
    accepted: Option<bool>,
    decision: Option<String>,
    provider_id: Option<String>,
    approved_provider_ids: Option<Vec<String>>,
    always_allow_provider_ids: Option<Vec<String>>,
) -> Result<(), String> {
    let _ = always_allow_provider_ids; // Gate persists the recipient set itself.
    let accepted = match decision.as_deref() {
        Some(decision) => decision != "cancel",
        None => accepted.unwrap_or(false),
    };
    handle_consent_answer(
        &state,
        request_id,
        accepted,
        provider_id,
        approved_provider_ids,
    )
}

/// cards.ts invoke name, same handler shape as consent_answer.
#[tauri::command]
fn consent_decision(
    state: tauri::State<'_, HostState>,
    request_id: String,
    decision: String,
    provider_id: Option<String>,
    approved_provider_ids: Option<Vec<String>>,
    always_allow_provider_ids: Option<Vec<String>>,
) -> Result<(), String> {
    let _ = always_allow_provider_ids;
    handle_consent_answer(
        &state,
        request_id,
        decision != "cancel",
        provider_id,
        approved_provider_ids,
    )
}

/// Shared confirmation-answer handling. Drive-consent cards are
/// answered through this path too and routed back as consent answers
/// by request id.
fn handle_confirmation_answer(state: &HostState, id: String, approved: bool) -> Result<(), String> {
    logging::info(
        "consent",
        if approved {
            "confirmation approved"
        } else {
            "confirmation refused"
        },
    );
    let was_drive = state
        .drive_consent_ids
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&id);
    if was_drive {
        state.send(GuiCommand::ConsentAnswer {
            request_id: id,
            accepted: approved,
        })
    } else {
        state.send(GuiCommand::ConfirmationAnswer {
            confirm_id: id,
            approved,
        })
    }
}

/// Lane M: confirmation_answer {confirmId, requestId, approved,
/// reason}. Either id may carry the correlation id.
#[tauri::command]
fn confirmation_answer(
    state: tauri::State<'_, HostState>,
    confirm_id: Option<String>,
    request_id: Option<String>,
    approved: bool,
    reason: Option<String>,
) -> Result<(), String> {
    let _ = reason;
    let id = confirm_id
        .filter(|id| !id.trim().is_empty())
        .or_else(|| request_id.filter(|id| !id.trim().is_empty()))
        .ok_or("confirmation_answer needs confirmId or requestId")?;
    handle_confirmation_answer(&state, id, approved)
}

/// cards.ts invoke name, same handler.
#[tauri::command]
fn confirm_decision(
    state: tauri::State<'_, HostState>,
    request_id: String,
    approved: bool,
    reason: Option<String>,
) -> Result<(), String> {
    let _ = reason;
    handle_confirmation_answer(&state, request_id, approved)
}

/// Re-read Settings + keys and push a snapshot (e.g. after a Settings
/// save, so the brain restarts before the next task, not during it).
#[tauri::command]
fn refresh_settings(state: tauri::State<'_, HostState>) -> Result<(), String> {
    refresh_session_settings(&state).map(|_| ())
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct WindowListItem {
    id: String,
    title: String,
    app_name: String,
    pid: u32,
}

/// Target picker rows (ui/src/views/target-picker.ts contract).
/// Empty off Windows — the picker shows its honest unavailable state.
#[tauri::command]
fn list_windows() -> Result<Vec<WindowListItem>, String> {
    Ok(freefall_windows::fastpath::list_windows()
        .map_err(|e| {
            logging::warn("fastpath", &format!("list_windows failed: {e}"));
            e
        })?
        .into_iter()
        .map(|entry| WindowListItem {
            id: entry.id,
            title: entry.title,
            app_name: entry.app_name,
            pid: entry.pid,
        })
        .collect())
}

/// Open an http(s) link in the default browser (opener plugin).
/// Other schemes are refused here even though opener:default would
/// allow mailto/tel from JS — the host command is http(s) only.
#[tauri::command]
fn open_external_url(app: AppHandle, url: String) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    let url = url.trim();
    let lower = url.to_ascii_lowercase();
    let authority = url
        .split("://")
        .nth(1)
        .and_then(|rest| rest.split(['/', '?', '#']).next())
        .unwrap_or_default();
    let host = authority.rsplit('@').next().unwrap_or_default();
    if !(lower.starts_with("https://") || lower.starts_with("http://"))
        || url.chars().any(|c| c.is_whitespace() || c.is_control())
        || authority.contains('@')
        || host.is_empty()
        || !(host.contains('.') || host.starts_with("localhost"))
    {
        logging::warn("app", "external link refused (not a plain http(s) URL)");
        return Err("Only http(s) links can be opened.".into());
    }
    app.opener().open_url(url, None::<String>).map_err(|e| {
        logging::warn("app", &format!("could not open external link: {e}"));
        "Could not open that link in your browser.".to_string()
    })
}

// ---------------------------------------------------------------------------
// Host speech (SAPI) + transcription (Groq Whisper / Gemini audio)
// ---------------------------------------------------------------------------

static SPEECH_CHILD: Mutex<Option<std::process::Child>> = Mutex::new(None);

fn stop_speech_child() {
    if let Some(mut child) = SPEECH_CHILD
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
    {
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// Speak text with the offline Windows voice. Text goes over stdin,
/// never into a command line. A new call replaces current speech.
#[tauri::command]
fn speak_text(text: String) -> Result<(), String> {
    let text = text.trim().chars().take(2000).collect::<String>();
    if text.is_empty() {
        return Ok(());
    }
    #[cfg(windows)]
    {
        use std::io::Write;
        use std::os::windows::process::CommandExt;
        stop_speech_child();
        let mut child = std::process::Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "Add-Type -AssemblyName System.Speech; \
                 $s = New-Object System.Speech.Synthesis.SpeechSynthesizer; \
                 $s.Speak([Console]::In.ReadToEnd())",
            ])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .spawn()
            .map_err(|e| {
                logging::warn("voice", &format!("Windows speech could not start: {e}"));
                "Windows speech could not start on this PC.".to_string()
            })?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(text.as_bytes());
        }
        *SPEECH_CHILD.lock().unwrap_or_else(|e| e.into_inner()) = Some(child);
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = text;
        logging::warn("voice", "spoken replies unavailable on this platform");
        Err("Spoken replies use the Windows voice and are not available on this platform.".into())
    }
}

#[tauri::command]
fn stop_speaking() {
    stop_speech_child();
}

/// Push-to-talk transcription: Groq Whisper when a Groq key is saved,
/// else Gemini audio with the Gemini key. Keys/audio are never logged
/// or echoed in errors.
#[tauri::command]
async fn transcribe_audio(audio_base64: String, mime: Option<String>) -> Result<String, String> {
    let result = tauri::async_runtime::spawn_blocking(move || {
        transcribe_blocking(&audio_base64, mime.as_deref().unwrap_or("audio/webm"))
    })
    .await
    .map_err(|_| "Transcription did not finish.".to_string())?;
    if let Err(e) = &result {
        logging::warn("voice", &format!("transcription failed: {e}"));
    }
    result
}

fn transcribe_blocking(audio_base64: &str, mime: &str) -> Result<String, String> {
    let mime = mime.trim().to_ascii_lowercase();
    let ext = match mime.as_str() {
        "audio/webm" => "webm",
        "audio/ogg" => "ogg",
        "audio/wav" | "audio/x-wav" | "audio/wave" => "wav",
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/mp4" | "audio/m4a" | "audio/x-m4a" => "m4a",
        "audio/flac" => "flac",
        _ => return Err("That audio format is not supported for transcription.".into()),
    };
    let cleaned = audio_base64
        .trim()
        .strip_prefix("data:")
        .and_then(|rest| rest.split_once(',').map(|(_, data)| data))
        .unwrap_or_else(|| audio_base64.trim());
    let audio = decode_base64(cleaned)?;
    if audio.len() < 100 {
        return Err("That recording was too short to transcribe.".into());
    }
    if audio.len() > 10 * 1024 * 1024 {
        return Err("That recording is too long to transcribe (10 MB max).".into());
    }
    if let Some(key) = secrets::get_key("groq").map_err(|e| e.0)? {
        return transcribe_groq(&key, &audio, &mime, ext);
    }
    if let Some(key) = secrets::get_key("gemini").map_err(|e| e.0)? {
        return transcribe_gemini(&key, cleaned, &mime);
    }
    Err("No Groq or Gemini API key is saved yet. Add one in Settings, or type instead.".into())
}

fn transcribe_agent() -> ureq::Agent {
    settings_bridge::install_tls_provider();
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(90)))
        .http_status_as_error(false)
        .max_redirects(0)
        .user_agent(concat!("Parwaz/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

fn transcription_http_error(provider: &str, status: u16) -> String {
    match status {
        401 | 403 => format!("{provider} rejected the saved key. Check it in Settings."),
        429 => format!("{provider} rate limit hit. Wait a moment and try again."),
        _ => format!("{provider} could not transcribe that (HTTP {status})."),
    }
}

fn transcribe_groq(key: &str, audio: &[u8], mime: &str, ext: &str) -> Result<String, String> {
    let boundary = format!(
        "parwaz-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let mut body = Vec::with_capacity(audio.len() + 512);
    let mut field = |name: &str, value: &str| {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    };
    field("model", "whisper-large-v3-turbo");
    field("response_format", "json");
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; \
             filename=\"audio.{ext}\"\r\nContent-Type: {mime}\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(audio);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let agent = transcribe_agent();
    let mut response = agent
        .post("https://api.groq.com/openai/v1/audio/transcriptions")
        .header("authorization", &format!("Bearer {key}"))
        .header(
            "content-type",
            &format!("multipart/form-data; boundary={boundary}"),
        )
        .send(&body[..])
        .map_err(|_| "Could not reach Groq. Check your connection and try again.".to_string())?;
    let status = response.status().as_u16();
    let text = response
        .body_mut()
        .with_config()
        .limit(256 * 1024)
        .read_to_string()
        .unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err(transcription_http_error("Groq", status));
    }
    let value: serde_json::Value = serde_json::from_str(&text)
        .map_err(|_| "Groq returned an unreadable transcript.".to_string())?;
    let transcript = value
        .get("text")
        .and_then(|t| t.as_str())
        .unwrap_or_default()
        .trim()
        .to_string();
    if transcript.is_empty() {
        return Err("No speech was heard in that recording.".into());
    }
    Ok(transcript)
}

fn transcribe_gemini(key: &str, audio_base64: &str, mime: &str) -> Result<String, String> {
    let settings = settings_bridge::load_settings().unwrap_or_default();
    let model = if settings.provider_id == "gemini" {
        let model = settings_bridge::effective_model(&settings);
        if model.is_empty() {
            "gemini-3.5-flash-lite".to_string()
        } else {
            model
        }
    } else {
        "gemini-3.5-flash-lite".to_string()
    };
    let url =
        format!("https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent");
    let body = serde_json::json!({
        "contents": [{
            "parts": [
                { "text": "Transcribe this audio exactly, in the language spoken. \
                           Reply with the transcript only, no quotes or explanation." },
                { "inline_data": { "mime_type": mime, "data": audio_base64 } },
            ],
        }],
    });
    let agent = transcribe_agent();
    let mut response = agent
        .post(&url)
        .header("x-goog-api-key", key)
        .send_json(&body)
        .map_err(|_| "Could not reach Gemini. Check your connection and try again.".to_string())?;
    let status = response.status().as_u16();
    let text = response
        .body_mut()
        .with_config()
        .limit(256 * 1024)
        .read_to_string()
        .unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err(transcription_http_error("Gemini", status));
    }
    let value: serde_json::Value = serde_json::from_str(&text)
        .map_err(|_| "Gemini returned an unreadable transcript.".to_string())?;
    let transcript = value
        .pointer("/candidates/0/content/parts")
        .and_then(|parts| parts.as_array())
        .map(|parts| {
            parts
                .iter()
                .filter_map(|part| part.get("text").and_then(|t| t.as_str()))
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default()
        .trim()
        .to_string();
    if transcript.is_empty() {
        return Err("No speech was heard in that recording.".into());
    }
    Ok(transcript)
}

/// Standard base64 (with padding, whitespace tolerated). Hand-rolled
/// to avoid a new dependency for one decoder.
fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    fn value(byte: u8) -> Option<u32> {
        match byte {
            b'A'..=b'Z' => Some((byte - b'A') as u32),
            b'a'..=b'z' => Some((byte - b'a' + 26) as u32),
            b'0'..=b'9' => Some((byte - b'0' + 52) as u32),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if bytes.is_empty() || bytes.len() % 4 != 0 {
        return Err("That recording could not be read.".into());
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.chunks_exact(4) {
        let pad = chunk.iter().filter(|b| **b == b'=').count();
        if pad > 2 || (pad > 0 && chunk[..4 - pad].contains(&b'=')) {
            return Err("That recording could not be read.".into());
        }
        let mut acc: u32 = 0;
        for (i, byte) in chunk.iter().enumerate() {
            let v = if *byte == b'=' {
                0
            } else {
                value(*byte).ok_or("That recording could not be read.")?
            };
            acc |= v << (18 - 6 * i);
        }
        out.push((acc >> 16) as u8);
        if pad < 2 {
            out.push((acc >> 8) as u8);
        }
        if pad < 1 {
            out.push(acc as u8);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod lane_n_tests {
    use super::*;

    #[test]
    fn base64_round_trip_shapes() {
        assert_eq!(decode_base64("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(decode_base64("aGVsbG8td29ybGQ=").unwrap(), b"hello-world");
        assert_eq!(decode_base64("YQ==").unwrap(), b"a");
        assert_eq!(decode_base64("YWI=").unwrap(), b"ab");
        assert!(decode_base64("not!base64").is_err());
        assert!(decode_base64("abc").is_err());
        assert!(decode_base64("").is_err());
    }

    #[test]
    fn session_event_dto_shapes() {
        let value = session_event_json(&SessionEvent::BuddyTarget {
            label: "click".into(),
            point: Some((10, 20)),
        });
        assert_eq!(value["kind"], "BuddyTarget");
        assert_eq!(value["point"][0], 10);
        let value = session_event_json(&SessionEvent::Status {
            state: SessionState::Running {
                task_id: "t1".into(),
            },
        });
        assert_eq!(value["state"], "running");
        assert_eq!(value["taskId"], "t1");
    }
}

// ---------------------------------------------------------------------------
// Tray
// ---------------------------------------------------------------------------

fn build_tray(app: &AppHandle) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "Open Parwaz", true, None::<&str>)?;
    let command = MenuItem::with_id(
        app,
        "command",
        "Open command bar\tCtrl+Space",
        true,
        None::<&str>,
    )?;
    let settings = MenuItem::with_id(app, "settings", "Settings…", true, None::<&str>)?;
    let history = MenuItem::with_id(app, "history", "History", true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;
    let quit = MenuItem::with_id(app, "quit", "Quit Parwaz", true, None::<&str>)?;
    let menu = Menu::with_items(
        app,
        &[
            &open as &dyn IsMenuItem<tauri::Wry>,
            &command,
            &history,
            &settings,
            &sep,
            &quit,
        ],
    )?;

    let mut builder = TrayIconBuilder::new()
        .tooltip("Parwaz — Idle")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" | "history" => show(app, MAIN),
            "command" => toggle_command_bar_window(app),
            "settings" => open_settings_tab(app, None),
            "quit" => {
                logging::info("app", "quit requested from tray");
                QUITTING.store(true, Ordering::SeqCst);
                shutdown_session(app);
                stop_speech_child();
                app.exit(0);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                toggle_command_bar_window(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

pub fn run() {
    // Logger first: startup and panic errors must be captured.
    init_logging();
    logging::info(
        "app",
        &format!(
            "Parwaz {} starting on {} ({})",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            std::env::consts::ARCH
        ),
    );
    let result = tauri::Builder::default()
        .manage(HostState::new())
        // In-app auto-update (Lane D): signed artifacts from GitHub
        // Releases (plugins.updater in tauri.conf.json); process
        // provides relaunch() after install. Opener (Lane N): external
        // links in the default browser.
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_opener::init())
        // One Parwaz only: a second launch focuses the main window
        // (one buddy, one brain, one input monitor — ui-spec §2).
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            logging::info("app", "second launch ignored; focusing main window");
            show(app, MAIN);
        }))
        // Ctrl+Space toggles the command bar. Phase 2 adds hold-to-talk
        // (key-down starts mic, key-up ends the utterance) and a
        // configurable binding from Settings → Shortcut.
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, _shortcut, event| {
                    if event.state() == ShortcutState::Pressed {
                        logging::debug("window", "Ctrl+Space shortcut pressed");
                        toggle_command_bar_window(app);
                    }
                })
                .build(),
        )
        .invoke_handler(tauri::generate_handler![
            show_window,
            hide_window,
            toggle_command_bar,
            activate_command_bar,
            show_command_bar,
            set_buddy_active,
            open_settings,
            set_companion_click_through,
            begin_companion_drag,
            drag_companion,
            end_companion_drag,
            quit_app,
            // Lane A structured logs
            get_logs,
            clear_logs,
            export_logs,
            open_log_folder,
            log_stats,
            copy_diagnostics,
            frontend_log,
            // Lane N session + host commands
            start_task,
            stop_task,
            set_mode,
            consent_decision,
            confirm_decision,
            consent_answer,
            confirmation_answer,
            refresh_settings,
            list_windows,
            open_external_url,
            speak_text,
            stop_speaking,
            transcribe_audio,
            // Lane J secrets + settings bridge
            secrets::set_api_key,
            secrets::has_api_key,
            secrets::delete_api_key,
            secrets::list_api_key_status,
            settings_bridge::get_settings,
            settings_bridge::save_settings,
            settings_bridge::test_provider_connection
        ])
        .setup(|app| {
            let handle = app.handle().clone();
            wire_log_sink(&handle);
            if let Err(e) = build_tray(&handle) {
                logging::error("app", &format!("tray setup failed: {e}"));
                return Err(e.into());
            }
            // Updater plugin is registered above; update checks run
            // from the UI and report failures via frontend_log
            // (source "updater").
            logging::info("updater", "updater ready");

            // Companion: restore the user-parked position (or default
            // perch), start click-through, then let the hit-test thread
            // enable events only over the buddy (Lane B section above).
            if !restore_companion_position(&handle) {
                position_companion_default(&handle);
            }
            if let Some(w) = window(&handle, COMPANION) {
                let _ = w.set_ignore_cursor_events(true);
                let _ = w.show();
            }
            spawn_companion_hit_test(handle.clone());
            position_command_bar(&handle);

            // Lane N: keep Parwaz's own windows out of captured
            // frames (all four exist now, hidden ones included), then
            // start the session engine thread.
            for label in [MAIN, COMMAND_BAR, COMPANION, SETTINGS] {
                maybe_exclude_from_capture(&handle, label);
            }
            spawn_session(&handle);

            let talk = Shortcut::new(Some(Modifiers::CONTROL), Code::Space);
            if let Err(e) = handle.global_shortcut().register(talk) {
                // Another app may own Ctrl+Space; Parwaz still works via
                // tray/main window. Settings → Shortcut will surface this.
                logging::error("window", &format!("could not register Ctrl+Space: {e}"));
                eprintln!("parwaz: could not register Ctrl+Space: {e}");
            }
            logging::info("app", "startup complete");
            Ok(())
        })
        .on_window_event(|window, event| match event {
            WindowEvent::CloseRequested { api, .. } => {
                if !QUITTING.load(Ordering::SeqCst) {
                    // Close hides to tray; the buddy stays alive.
                    // Quit is explicit (tray → Quit Parwaz).
                    logging::debug(
                        "window",
                        &format!("window {} hidden to tray", window.label()),
                    );
                    api.prevent_close();
                    if let Err(e) = window.hide() {
                        logging::warn(
                            "window",
                            &format!("could not hide window {}: {e}", window.label()),
                        );
                    }
                }
            }
            WindowEvent::Destroyed => {
                logging::warn("window", &format!("window {} destroyed", window.label()));
            }
            _ => {}
        })
        .run(tauri::generate_context!());
    if let Err(e) = result {
        logging::error("app", &format!("error while running Parwaz: {e}"));
        eprintln!("error while running Parwaz: {e}");
        std::process::exit(1);
    }
}
