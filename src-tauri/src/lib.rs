//! Parwaz Tauri v2 shell (Phase 0).
//!
//! Real today: four windows (main, command-bar, companion, settings), tray
//! icon + menu, single-instance, Ctrl+Space global shortcut toggling the
//! command bar, bottom-center / bottom-right positioning, click-through
//! companion overlay, close-to-tray (Quit is explicit from the tray).
//!
//! Phase 1 adds: the session thread (vendored freefall core + Windows
//! backends), brain sidecar spawn from the bundled `brain/` resources tree
//! (brain/python/python.exe layout, staged by packaging), consent and
//! confirmation cards, cursor polling for buddy hover/click hit-testing
//! (ui-spec §4.6), and WDA_EXCLUDEFROMCAPTURE on floating surfaces.

use std::sync::atomic::{AtomicBool, Ordering};

use tauri::{
    menu::{IsMenuItem, Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Manager, PhysicalPosition, WebviewWindow, WindowEvent,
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

fn show(app: &AppHandle, label: &str) {
    if let Some(w) = window(app, label) {
        let _ = w.show();
        if label != COMPANION {
            let _ = w.set_focus();
        }
    }
}

fn hide(app: &AppHandle, label: &str) {
    if let Some(w) = window(app, label) {
        let _ = w.hide();
    }
}

/// Position a floating window on the primary monitor. Tauri does not expose
/// the Windows work area, so bottom offsets include an allowance for the
/// taskbar (~48 logical px) plus the spec margin (ui-spec §3.2/§4.3).
/// Phase 1: anchor to the monitor under the cursor / capture monitor and
/// read the real work area via the windows crate.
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

fn position_companion(app: &AppHandle) {
    // Perch: bottom-right above the taskbar.
    position_bottom(app, COMPANION, true, 56.0);
}

fn toggle_command_bar_window(app: &AppHandle) {
    if let Some(w) = window(app, COMMAND_BAR) {
        if w.is_visible().unwrap_or(false) {
            let _ = w.hide();
        } else {
            position_command_bar(app);
            let _ = w.show();
            let _ = w.set_focus();
        }
    }
}

fn open_settings_tab(app: &AppHandle, tab: Option<&str>) {
    show(app, SETTINGS);
    // Deep-link the tab by reloading the settings surface with ?tab=.
    // Whitelisted values only; never interpolate untrusted input into eval.
    if let Some(tab) = tab {
        if ["model", "voice", "modes", "privacy", "shortcut", "about"].contains(&tab) {
            if let Some(w) = window(app, SETTINGS) {
                let _ = w.eval(&format!(
                    "if (!location.search.includes('tab={tab}')) location.search = '?view=settings&tab={tab}';"
                ));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Commands invoked from the web UI (see ui/src/bridge.ts)
// ---------------------------------------------------------------------------

#[tauri::command]
fn show_window(app: AppHandle, label: String) {
    match label.as_str() {
        COMMAND_BAR => {
            position_command_bar(&app);
            show(&app, COMMAND_BAR);
        }
        COMPANION => {
            position_companion(&app);
            show(&app, COMPANION);
        }
        MAIN | SETTINGS => show(&app, &label),
        _ => {}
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

#[tauri::command]
fn open_settings(app: AppHandle, tab: Option<String>) {
    open_settings_tab(&app, tab.as_deref());
}

#[tauri::command]
fn set_companion_click_through(app: AppHandle, enabled: bool) {
    if let Some(w) = window(&app, COMPANION) {
        let _ = w.set_ignore_cursor_events(enabled);
    }
}

#[tauri::command]
fn quit_app(app: AppHandle) {
    QUITTING.store(true, Ordering::SeqCst);
    app.exit(0);
}

// ---------------------------------------------------------------------------
// Tray
// ---------------------------------------------------------------------------

fn build_tray(app: &AppHandle) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "Open Parwaz", true, None::<&str>)?;
    let command = MenuItem::with_id(app, "command", "Open command bar\tCtrl+Space", true, None::<&str>)?;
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
                QUITTING.store(true, Ordering::SeqCst);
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
    tauri::Builder::default()
        // One Parwaz only: a second launch focuses the main window
        // (one buddy, one brain, one input monitor — ui-spec §2).
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show(app, MAIN);
        }))
        // Ctrl+Space toggles the command bar. Phase 2 adds hold-to-talk
        // (key-down starts mic, key-up ends the utterance) and a
        // configurable binding from Settings → Shortcut.
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, _shortcut, event| {
                    if event.state() == ShortcutState::Pressed {
                        toggle_command_bar_window(app);
                    }
                })
                .build(),
        )
        .invoke_handler(tauri::generate_handler![
            show_window,
            hide_window,
            toggle_command_bar,
            open_settings,
            set_companion_click_through,
            quit_app
        ])
        .setup(|app| {
            let handle = app.handle().clone();
            build_tray(&handle)?;

            // Companion: perched bottom-right, click-through so it never
            // blocks the app underneath. Phase 1 polls the cursor host-side
            // to re-enable events only over the buddy rect (ui-spec §4.6).
            position_companion(&handle);
            if let Some(w) = window(&handle, COMPANION) {
                let _ = w.set_ignore_cursor_events(true);
                let _ = w.show();
            }
            position_command_bar(&handle);

            let talk = Shortcut::new(Some(Modifiers::CONTROL), Code::Space);
            if let Err(e) = handle.global_shortcut().register(talk) {
                // Another app may own Ctrl+Space; Parwaz still works via
                // tray/main window. Settings → Shortcut will surface this.
                eprintln!("parwaz: could not register Ctrl+Space: {e}");
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                if !QUITTING.load(Ordering::SeqCst) {
                    // Close hides to tray; the buddy stays alive.
                    // Quit is explicit (tray → Quit Parwaz).
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running Parwaz");
}
