//! Win32 side of [`crate::fastpath`]: ShellExecuteW launches, EnumWindows
//! matching (decisions in `crate::fastpath`), ShowWindow /
//! SetForegroundWindow, and WDA_EXCLUDEFROMCAPTURE. Compiled on Windows
//! only; checked from Linux with `cargo check --target
//! x86_64-pc-windows-msvc`, exercised on real Windows by the e2e lane.

use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumWindows, GetForegroundWindow, GetWindowThreadProcessId, IsIconic,
    SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SW_SHOWNORMAL, SetForegroundWindow, SetWindowDisplayAffinity, ShowWindow,
    WDA_EXCLUDEFROMCAPTURE, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW, GetWindowLongPtrW, GWL_EXSTYLE, IsWindowVisible,
};
use windows::core::{BOOL, PCWSTR};

use super::probe;
use crate::fastpath::{self, FastOutcome, WindowCandidate, WindowListEntry};
use crate::winlist;

/// NUL-terminated UTF-16 for a Win32 string parameter.
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// `ShellExecuteW(NULL, "open", target, NULL, NULL, SW_SHOWNORMAL)`.
/// A return value <= 32 is the documented error code.
fn shell_open(target: &str) -> Result<(), String> {
    let verb = wide("open");
    let file = wide(target);
    // SAFETY: both buffers are NUL-terminated and outlive the call; no
    // parameters or directory are passed.
    let h = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    let code = h.0 as isize;
    if code > 32 {
        Ok(())
    } else {
        Err(format!(
            "launch_failed: ShellExecuteW({target:?}) returned {code} ({})",
            match code {
                2 => "file not found",
                3 => "path not found",
                5 => "access denied",
                8 => "out of memory",
                11 => "invalid executable",
                26 => "sharing violation",
                27 => "incomplete association",
                28 => "timed out",
                29 => "DDE failed",
                30 => "DDE busy",
                31 => "no association",
                32 => "DLL not found",
                _ => "unknown error",
            }
        ))
    }
}

/// Every top-level window as a matcher candidate, topmost first. The exe
/// path is read once per owning pid (Store apps through their CoreWindow
/// owner, see `winlist::owner`).
fn candidates() -> Vec<WindowCandidate> {
    let mut images: std::collections::HashMap<u32, Option<String>> = std::collections::HashMap::new();
    probe::raw_windows()
        .into_iter()
        .map(|raw| {
            let (pid, _) = winlist::owner(&raw);
            let exe_path = images.entry(pid).or_insert_with(|| probe::image_path(pid)).clone();
            WindowCandidate {
                hwnd: raw.hwnd,
                title: probe::title(raw.hwnd),
                exe_path,
                visible: raw.visible,
                cloaked: raw.cloaked,
                iconic: raw.iconic,
                tool: raw.tool,
                class: raw.class,
                bounds: raw.bounds,
                pid,
            }
        })
        .collect()
}

fn own_pid() -> u32 {
    std::process::id()
}

/// Restore if minimized, then bring forward. SetForegroundWindow is
/// refused when this process has no foreground rights (the usual case for
/// a background agent), so attach to the current foreground thread's
/// input queue for the call — the documented workaround — and report
/// whether the window actually ended up foreground.
fn bring_forward(hwnd: isize) -> bool {
    let h = probe::hwnd(hwnd);
    // SAFETY: plain window-state calls on a handle EnumWindows just gave
    // us; a stale handle fails harmlessly. AttachThreadInput is detached
    // on every path before returning.
    unsafe {
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        let _ = BringWindowToTop(h);
        if SetForegroundWindow(h).as_bool() && GetForegroundWindow() == h {
            return true;
        }
        let fg = GetForegroundWindow();
        let fg_thread = GetWindowThreadProcessId(fg, None);
        let me = GetCurrentThreadId();
        let attached = fg_thread != 0 && fg_thread != me && AttachThreadInput(me, fg_thread, true).as_bool();
        let _ = BringWindowToTop(h);
        let _ = SetForegroundWindow(h);
        if attached {
            let _ = AttachThreadInput(me, fg_thread, false);
        }
        GetForegroundWindow() == h
    }
}

pub fn focus_app(query: &str) -> Result<FastOutcome, String> {
    let wins = candidates();
    let matches = fastpath::matching_windows(&wins, query, own_pid());
    let Some(top) = matches.first() else {
        return Err(format!("no_window: no window matches {query:?}"));
    };
    let (hwnd, title, center) = (top.hwnd, top.title.clone(), top.center());
    let focused = bring_forward(hwnd);
    Ok(FastOutcome::new(
        "focused",
        if focused {
            format!("brought {title:?} forward")
        } else {
            // Windows can still refuse (e.g. an elevated window has focus);
            // the window was restored and raised, say so plainly.
            format!("raised {title:?} but Windows kept another window in front")
        },
        Some(hwnd),
        1,
    )
    .at(center))
}

pub fn minimize_window(query: &str) -> Result<FastOutcome, String> {
    let wins = candidates();
    let matches = fastpath::matching_windows(&wins, query, own_pid());
    if matches.is_empty() {
        return Err(format!("no_window: no window matches {query:?}"));
    }
    let mut done = 0usize;
    let mut first = None;
    for m in &matches {
        if m.iconic {
            continue; // already minimized
        }
        // SAFETY: ShowWindow on a handle EnumWindows just gave us.
        let _ = unsafe { ShowWindow(probe::hwnd(m.hwnd), SW_MINIMIZE) };
        if first.is_none() {
            first = Some(m.hwnd);
        }
        done += 1;
    }
    Ok(FastOutcome::new(
        "minimized",
        if done == 0 {
            format!("{query:?} was already minimized")
        } else {
            format!("minimized {done} window(s) matching {query:?}")
        },
        first,
        done,
    ))
}

pub fn open_app(name: &str) -> Result<FastOutcome, String> {
    let target = fastpath::resolve_app(name)?;
    // Already running: focus instead of launching a second instance.
    // (URI targets like Settings have no exe to match; they launch, and
    // the shell reuses the existing window itself.)
    if target.exe_stem().is_some() {
        let wins = candidates();
        if let Some(top) = fastpath::matching_windows(&wins, name, own_pid()).first() {
            let (hwnd, title, center) = (top.hwnd, top.title.clone(), top.center());
            let focused = bring_forward(hwnd);
            return Ok(FastOutcome::new(
                "focused",
                format!(
                    "{} is already running; {} {title:?}",
                    target.display(),
                    if focused { "brought forward" } else { "raised" }
                ),
                Some(hwnd),
                1,
            )
            .at(center));
        }
    }
    shell_open(target.shell_target())?;
    Ok(FastOutcome::new(
        "launched",
        format!("launched {}", target.display()),
        None,
        0,
    ))
}

/// Maximize / restore the topmost matching window and bring it forward.
fn show_window(query: &str, action: &'static str) -> Result<FastOutcome, String> {
    let wins = candidates();
    let matches = fastpath::matching_windows(&wins, query, own_pid());
    let Some(top) = matches.first() else {
        return Err(format!("no_window: no window matches {query:?}"));
    };
    let (hwnd, title, center) = (top.hwnd, top.title.clone(), top.center());
    let cmd = if action == "maximized" { SW_MAXIMIZE } else { SW_RESTORE };
    // SAFETY: ShowWindow on a handle EnumWindows just gave us.
    let _ = unsafe { ShowWindow(probe::hwnd(hwnd), cmd) };
    let _ = bring_forward(hwnd);
    Ok(FastOutcome::new(action, format!("{action} {title:?}"), Some(hwnd), 1).at(center))
}

pub fn maximize_window(query: &str) -> Result<FastOutcome, String> {
    show_window(query, "maximized")
}

pub fn restore_window(query: &str) -> Result<FastOutcome, String> {
    show_window(query, "restored")
}

/// Minimize / maximize / restore the foreground window. Refuses our own
/// windows and shell surfaces, so "minimize this" while Parwaz has focus
/// falls through to the brain instead of minimizing Parwaz.
pub fn foreground_window_action(action: &'static str) -> Result<FastOutcome, String> {
    // SAFETY: plain query; null when no window has focus.
    let fg = unsafe { GetForegroundWindow() };
    if fg.0.is_null() || probe::pid_of(fg) == own_pid() {
        return Err("no_window: no other app's window is in front".into());
    }
    let hwnd = fg.0 as isize;
    let wins = candidates();
    let Some(c) = wins.iter().find(|c| c.hwnd == hwnd) else {
        return Err("no_window: foreground window is not a top-level app window".into());
    };
    if winlist::is_shell_window(&c.class) || c.tool {
        return Err("no_window: foreground window is a shell surface".into());
    }
    let (title, center) = (c.title.clone(), c.center());
    let cmd = match action {
        "minimized" => SW_MINIMIZE,
        "maximized" => SW_MAXIMIZE,
        _ => SW_RESTORE,
    };
    // SAFETY: ShowWindow on the foreground handle just checked.
    let _ = unsafe { ShowWindow(fg, cmd) };
    Ok(FastOutcome::new(action, format!("{action} {title:?}"), Some(hwnd), 1).at(center))
}

pub fn focus_hwnd(hwnd: isize) -> Result<FastOutcome, String> {
    if hwnd == 0 {
        return Err("bad_window: hwnd is null".into());
    }
    if probe::pid_of(probe::hwnd(hwnd)) == own_pid() {
        return Err("bad_window: that is Parwaz's own window".into());
    }
    let wins = candidates();
    let Some(c) = wins.iter().find(|c| c.hwnd == hwnd) else {
        return Err("no_window: that window is gone; list windows again".into());
    };
    let (title, center) = (c.title.clone(), c.center());
    let focused = bring_forward(hwnd);
    Ok(FastOutcome::new(
        "focused",
        if focused {
            format!("brought {title:?} forward")
        } else {
            format!("raised {title:?} but Windows kept another window in front")
        },
        Some(hwnd),
        1,
    )
    .at(center))
}

pub fn list_windows() -> Vec<WindowListEntry> {
    fastpath::picker_windows(&candidates(), own_pid())
}

pub fn open_url(url: &str) -> Result<FastOutcome, String> {
    let url = fastpath::validate_url(url)?;
    shell_open(&url)?;
    Ok(FastOutcome::new("opened_url", format!("opened {url}"), None, 0))
}

pub fn exclude_from_capture(hwnd: isize) -> Result<FastOutcome, String> {
    if hwnd == 0 {
        return Err("bad_window: hwnd is null".into());
    }
    // SAFETY: SetWindowDisplayAffinity on a caller-supplied handle; an
    // invalid or other-process handle returns an error, it cannot corrupt.
    unsafe { SetWindowDisplayAffinity(probe::hwnd(hwnd), WDA_EXCLUDEFROMCAPTURE) }
        .map_err(|e| format!("exclude_failed: SetWindowDisplayAffinity: {e}"))?;
    Ok(FastOutcome::new(
        "excluded",
        "window excluded from capture".into(),
        Some(hwnd),
        1,
    ))
}

unsafe extern "system" fn collect_own(h: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: lparam is the &mut Vec<HWND> passed to EnumWindows below,
    // alive for the call.
    let out = unsafe { &mut *(lparam.0 as *mut Vec<HWND>) };
    out.push(h);
    BOOL(1)
}

pub fn exclude_own_windows_from_capture() -> Result<FastOutcome, String> {
    let mut hwnds: Vec<HWND> = Vec::new();
    // SAFETY: the callback only pushes into `hwnds`, which outlives the call.
    unsafe { EnumWindows(Some(collect_own), LPARAM(&mut hwnds as *mut Vec<HWND> as isize)) }
        .map_err(|e| format!("exclude_failed: EnumWindows: {e}"))?;
    let me = own_pid();
    let mut done = 0usize;
    let mut first_error: Option<String> = None;
    for h in hwnds {
        // SAFETY: read-only queries; stale handles fail harmlessly.
        let (visible, ex) = unsafe { (IsWindowVisible(h).as_bool(), GetWindowLongPtrW(h, GWL_EXSTYLE) as u32) };
        let tool = ex & WS_EX_TOOLWINDOW.0 != 0 && ex & WS_EX_APPWINDOW.0 == 0;
        if probe::pid_of(h) != me || !visible || tool {
            continue;
        }
        match exclude_from_capture(h.0 as isize) {
            Ok(_) => done += 1,
            Err(e) => {
                if first_error.is_none() {
                    first_error = Some(e);
                }
            }
        }
    }
    if done == 0
        && let Some(e) = first_error
    {
        return Err(e);
    }
    Ok(FastOutcome::new(
        "excluded",
        format!("excluded {done} own window(s) from capture"),
        None,
        done,
    ))
}
