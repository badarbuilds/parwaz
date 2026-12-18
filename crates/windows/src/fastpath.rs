//! Deterministic fast paths: open / focus / minimize an app and open a URL
//! without the brain, UIA, or synthetic input. Everything that decides
//! something (app-name resolution, URL validation, window matching) is
//! pure and tested on any OS; the Win32 calls live in `win::fastpath`.
//!
//! Public API for the session lane (all return [`FastOutcome`] or a stable
//! `prefix: detail` error string):
//!
//! - [`open_app`]`(name)` — focus the app's topmost window if it is already
//!   running, otherwise launch it with `ShellExecuteW`.
//! - [`focus_app`]`(query)` — bring the best-matching window forward
//!   (restoring it if minimized). Never launches.
//! - [`minimize_window`]`(query)` — minimize every best-matching window.
//! - [`open_url`]`(url)` — open an http(s) URL in the default browser.
//! - [`exclude_from_capture`]`(hwnd)` / [`exclude_own_windows_from_capture`] —
//!   `WDA_EXCLUDEFROMCAPTURE` so Parwaz's own windows stay out of frames.
//!
//! `query` matches an app name (`"chrome"`), an exe stem (`"chrome.exe"`),
//! or window-title text (`"notes.txt"`); see [`matching_windows`] for the
//! exact scoring. On non-Windows every entry point returns an error; the
//! pure helpers ([`resolve_app`], [`validate_url`], [`matching_windows`])
//! work everywhere.

use crate::winlist;

/// What a fast-path call did. `windows` counts the windows acted on
/// (minimize can act on several; the others act on at most one).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FastOutcome {
    /// `"launched"`, `"focused"`, `"minimized"`, `"opened_url"`, `"excluded"`.
    pub action: &'static str,
    /// Human-readable detail for logs / the reply to the user.
    pub detail: String,
    /// The window acted on, when there is exactly one.
    pub hwnd: Option<isize>,
    pub windows: usize,
    /// Center of that window in physical screen pixels (buddy flight /
    /// pointing), when known. None for launches and multi-window actions.
    pub center: Option<(i64, i64)>,
}

// Constructed by win::fastpath; unused on other OSes.
#[allow(dead_code)]
impl FastOutcome {
    pub(crate) fn new(action: &'static str, detail: String, hwnd: Option<isize>, windows: usize) -> Self {
        Self {
            action,
            detail,
            hwnd,
            windows,
            center: None,
        }
    }

    pub(crate) fn at(mut self, center: Option<(i64, i64)>) -> Self {
        self.center = center;
        self
    }
}

/// How an app name launches: an executable ShellExecute resolves through
/// the App Paths registry key / PATH, a protocol URI, or a literal path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppTarget {
    Exe { exe: String, display: String },
    Uri { uri: String, display: String },
    Path { path: String, display: String },
}

impl AppTarget {
    /// The string handed to `ShellExecuteW` as the file to open.
    pub fn shell_target(&self) -> &str {
        match self {
            AppTarget::Exe { exe, .. } => exe,
            AppTarget::Uri { uri, .. } => uri,
            AppTarget::Path { path, .. } => path,
        }
    }

    pub fn display(&self) -> &str {
        match self {
            AppTarget::Exe { display, .. } | AppTarget::Uri { display, .. } | AppTarget::Path { display, .. } => {
                display
            }
        }
    }

    /// The exe file stem used to recognise the app's already-running
    /// windows (`chrome` for `chrome.exe`). None for URIs and paths whose
    /// file name is not an exe.
    pub fn exe_stem(&self) -> Option<String> {
        let file = match self {
            AppTarget::Exe { exe, .. } => exe.as_str(),
            AppTarget::Path { path, .. } => path.rsplit(['\\', '/']).next().unwrap_or(path),
            AppTarget::Uri { .. } => return None,
        };
        file.strip_suffix(".exe")
            .or_else(|| file.strip_suffix(".EXE"))
            .map(str::to_ascii_lowercase)
    }
}

/// Known apps: normalized alias -> (shell target, display name). Targets
/// ending in `.exe` launch via App Paths; the rest are protocol URIs.
const KNOWN_APPS: &[(&str, &str, &str)] = &[
    ("chrome", "chrome.exe", "Google Chrome"),
    ("google chrome", "chrome.exe", "Google Chrome"),
    ("edge", "msedge.exe", "Microsoft Edge"),
    ("microsoft edge", "msedge.exe", "Microsoft Edge"),
    ("firefox", "firefox.exe", "Mozilla Firefox"),
    ("mozilla firefox", "firefox.exe", "Mozilla Firefox"),
    ("brave", "brave.exe", "Brave"),
    ("opera", "opera.exe", "Opera"),
    ("notepad", "notepad.exe", "Notepad"),
    ("paint", "mspaint.exe", "Paint"),
    ("mspaint", "mspaint.exe", "Paint"),
    ("calculator", "calc.exe", "Calculator"),
    ("calc", "calc.exe", "Calculator"),
    ("explorer", "explorer.exe", "File Explorer"),
    ("file explorer", "explorer.exe", "File Explorer"),
    ("windows explorer", "explorer.exe", "File Explorer"),
    ("settings", "ms-settings:", "Settings"),
    ("windows settings", "ms-settings:", "Settings"),
    ("microsoft store", "ms-windows-store:", "Microsoft Store"),
    ("store", "ms-windows-store:", "Microsoft Store"),
    ("terminal", "wt.exe", "Windows Terminal"),
    ("windows terminal", "wt.exe", "Windows Terminal"),
    ("cmd", "cmd.exe", "Command Prompt"),
    ("command prompt", "cmd.exe", "Command Prompt"),
    ("powershell", "powershell.exe", "PowerShell"),
    ("task manager", "taskmgr.exe", "Task Manager"),
    ("taskmgr", "taskmgr.exe", "Task Manager"),
    ("control panel", "control.exe", "Control Panel"),
    ("code", "code.exe", "Visual Studio Code"),
    ("vs code", "code.exe", "Visual Studio Code"),
    ("vscode", "code.exe", "Visual Studio Code"),
    ("visual studio code", "code.exe", "Visual Studio Code"),
    ("word", "winword.exe", "Microsoft Word"),
    ("microsoft word", "winword.exe", "Microsoft Word"),
    ("excel", "excel.exe", "Microsoft Excel"),
    ("microsoft excel", "excel.exe", "Microsoft Excel"),
    ("powerpoint", "powerpnt.exe", "Microsoft PowerPoint"),
    ("microsoft powerpoint", "powerpnt.exe", "Microsoft PowerPoint"),
    ("outlook", "outlook.exe", "Microsoft Outlook"),
    ("onenote", "onenote.exe", "Microsoft OneNote"),
    ("teams", "ms-teams.exe", "Microsoft Teams"),
    ("microsoft teams", "ms-teams.exe", "Microsoft Teams"),
    ("spotify", "spotify.exe", "Spotify"),
    ("discord", "discord.exe", "Discord"),
    ("telegram", "telegram.exe", "Telegram"),
    ("whatsapp", "whatsapp.exe", "WhatsApp"),
    ("zoom", "zoom.exe", "Zoom"),
    ("slack", "slack.exe", "Slack"),
    ("vlc", "vlc.exe", "VLC"),
    ("obs", "obs64.exe", "OBS Studio"),
    ("obs studio", "obs64.exe", "OBS Studio"),
    ("photoshop", "photoshop.exe", "Adobe Photoshop"),
    ("adobe photoshop", "photoshop.exe", "Adobe Photoshop"),
    ("premiere", "Adobe Premiere Pro.exe", "Adobe Premiere Pro"),
    ("adobe premiere pro", "Adobe Premiere Pro.exe", "Adobe Premiere Pro"),
    ("snipping tool", "snippingtool.exe", "Snipping Tool"),
    ("wordpad", "wordpad.exe", "WordPad"),
];

/// Lowercase, trim, collapse inner whitespace, drop a trailing `.exe`.
pub fn normalize_name(name: &str) -> String {
    let joined = name.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_lowercase();
    joined.strip_suffix(".exe").unwrap_or(&joined).to_string()
}

fn known(normalized: &str) -> Option<AppTarget> {
    // "microsoft word" is in the table; also retry without a vendor prefix
    // so "google chrome"-style names work for apps listed bare.
    let bare = ["microsoft ", "google ", "adobe ", "mozilla "]
        .iter()
        .find_map(|p| normalized.strip_prefix(p));
    for candidate in [Some(normalized), bare].into_iter().flatten() {
        if let Some((_, target, display)) = KNOWN_APPS.iter().find(|(alias, _, _)| *alias == candidate) {
            let display = display.to_string();
            return Some(if target.ends_with(".exe") {
                AppTarget::Exe {
                    exe: target.to_string(),
                    display,
                }
            } else {
                AppTarget::Uri {
                    uri: target.to_string(),
                    display,
                }
            });
        }
    }
    None
}

/// Resolve an app name the user said ("open Chrome") to a launch target.
/// Deterministic: known-app table first, then a literal path / `.exe` /
/// `.lnk` as written, then a single bare word as `<word>.exe` (ShellExecute
/// resolves it via App Paths / PATH and reports failure if it cannot).
/// An unknown multi-word name is an error, never a guess — the caller can
/// fall back to the brain.
pub fn resolve_app(name: &str) -> Result<AppTarget, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 512 || trimmed.chars().any(char::is_control) {
        return Err(format!("unknown_app: {name:?} is not an app name"));
    }
    if let Some(target) = known(&normalize_name(trimmed)) {
        return Ok(target);
    }
    let lower = trimmed.to_ascii_lowercase();
    if trimmed.contains(['\\', '/']) || lower.ends_with(".exe") || lower.ends_with(".lnk") {
        return Ok(AppTarget::Path {
            path: trimmed.to_string(),
            display: trimmed.to_string(),
        });
    }
    if !trimmed.contains(char::is_whitespace)
        && trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'))
    {
        return Ok(AppTarget::Exe {
            exe: format!("{}.exe", normalize_name(trimmed)),
            display: trimmed.to_string(),
        });
    }
    Err(format!("unknown_app: no known app named {trimmed:?}"))
}

/// Validate a URL for [`open_url`]: http/https only, no credentials, no
/// whitespace or control characters. A bare domain (`youtube.com/watch`)
/// gains `https://`. Anything else (`file:`, `ms-settings:`, a search
/// phrase) is refused — opening arbitrary protocol handlers from a voice
/// command is exactly what this fast path must not do.
pub fn validate_url(url: &str) -> Result<String, String> {
    let trimmed = url.trim();
    let bad = || format!("bad_url: {url:?} is not an http(s) URL");
    if trimmed.is_empty()
        || trimmed.chars().count() > 2048
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(bad());
    }
    let (scheme, rest) = match trimmed.split_once("://") {
        Some((scheme, rest)) => {
            let scheme = scheme.to_ascii_lowercase();
            if scheme != "http" && scheme != "https" {
                return Err(bad());
            }
            (scheme, rest)
        }
        None => {
            // A colon before any slash is another scheme (file:, data:,
            // javascript:) — refused, not treated as a host.
            let head = trimmed.split(['/', '?', '#']).next().unwrap_or(trimmed);
            if head.contains(':') {
                return Err(bad());
            }
            ("https".to_string(), trimmed)
        }
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let host = authority.rsplit('@').next().unwrap_or(authority);
    if authority.contains('@') || host.is_empty() || !(host.contains('.') || host == "localhost") {
        return Err(bad());
    }
    Ok(format!("{scheme}://{rest}"))
}

/// One top-level window as the matcher sees it. The Windows backend fills
/// these from EnumWindows (`win::fastpath`); tests fill them directly.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WindowCandidate {
    pub hwnd: isize,
    /// Owning app process (a Store app's own pid, not the frame host's).
    pub pid: u32,
    pub title: String,
    /// Full image path of the owning process, when readable.
    pub exe_path: Option<String>,
    pub visible: bool,
    pub cloaked: bool,
    pub iconic: bool,
    pub tool: bool,
    pub class: String,
    /// `[left, top, right, bottom]` physical pixels; zeros when unknown.
    pub bounds: [i32; 4],
}

impl WindowCandidate {
    pub fn center(&self) -> Option<(i64, i64)> {
        let [l, t, r, b] = self.bounds;
        (r > l && b > t).then(|| ((l as i64 + r as i64) / 2, (t as i64 + b as i64) / 2))
    }
}

/// How well a window matches `query`; None = not a match. Excluded
/// outright: our own process, invisible / cloaked / tool windows, and the
/// shell's desktop and taskbar windows. Scores: exe-stem exact 100,
/// title exact 90, title prefix 70, title contains 50, exe-stem contains 40.
pub fn match_score(c: &WindowCandidate, query: &str, own_pid: u32) -> Option<u32> {
    if c.pid == own_pid || !c.visible || c.cloaked || c.tool || winlist::is_shell_window(&c.class) {
        return None;
    }
    let q = normalize_name(query);
    if q.is_empty() {
        return None;
    }
    // A known app name matches by its exe, so "chrome" finds chrome.exe
    // windows even when no title mentions Chrome.
    let want_stem = resolve_app(query)
        .ok()
        .and_then(|t| t.exe_stem())
        .unwrap_or_else(|| q.clone());
    let stem = c
        .exe_path
        .as_deref()
        .and_then(|p| p.rsplit(['\\', '/']).next())
        .map(|f| normalize_name(f));
    let title = c.title.trim().to_ascii_lowercase();
    let mut score = 0;
    if stem.as_deref() == Some(want_stem.as_str()) {
        score = score.max(100);
    }
    if title == q {
        score = score.max(90);
    } else if title.starts_with(&q) {
        score = score.max(70);
    } else if title.contains(&q) {
        score = score.max(50);
    }
    if stem.as_deref().is_some_and(|s| s.contains(&q)) {
        score = score.max(40);
    }
    (score > 0).then_some(score)
}

/// The best-matching windows for `query`, topmost first (input order is
/// z-order and is preserved). Only windows tied at the top score are
/// returned, so "minimize chrome" minimizes Chrome's windows, not a
/// browser tab whose title happens to mention Chrome.
pub fn matching_windows<'a>(
    candidates: &'a [WindowCandidate],
    query: &str,
    own_pid: u32,
) -> Vec<&'a WindowCandidate> {
    let scored: Vec<(u32, &WindowCandidate)> = candidates
        .iter()
        .filter_map(|c| match_score(c, query, own_pid).map(|s| (s, c)))
        .collect();
    let Some(best) = scored.iter().map(|(s, _)| *s).max() else {
        return Vec::new();
    };
    scored
        .into_iter()
        .filter(|(s, _)| *s == best)
        .map(|(_, c)| c)
        .collect()
}

/// One row of the target picker (`list_windows` host command). Field
/// names map to the UI's `{id, title, appName, pid}`; `id` is the HWND as
/// a string (exact in JSON, unlike a number). Ids are only valid until
/// the window closes — re-list before acting on one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowListEntry {
    pub id: String,
    pub hwnd: isize,
    pub title: String,
    /// Display name of the owning app ("Google Chrome", else exe stem).
    pub app_name: String,
    /// Exe file stem ("chrome"), for binding a Private-mode target.
    pub exe_stem: Option<String>,
    pub pid: u32,
    pub minimized: bool,
}

/// Display name for an exe stem: the known-app name when we have one.
pub fn app_display_name(exe_stem: &str) -> String {
    let stem = normalize_name(exe_stem);
    KNOWN_APPS
        .iter()
        .find(|(_, target, _)| {
            target
                .strip_suffix(".exe")
                .is_some_and(|t| t.eq_ignore_ascii_case(&stem))
        })
        .map(|(_, _, display)| display.to_string())
        .unwrap_or(stem)
}

/// The picker's rows from raw candidates: real top-level app windows
/// only — no own-process, shell, tool, cloaked or invisible windows, and
/// no untitled ones. Minimized windows are kept (flagged), z-order kept.
pub fn picker_windows(candidates: &[WindowCandidate], own_pid: u32) -> Vec<WindowListEntry> {
    candidates
        .iter()
        .filter(|c| {
            c.pid != own_pid
                && c.visible
                && !c.cloaked
                && !c.tool
                && !winlist::is_shell_window(&c.class)
                && !c.title.trim().is_empty()
        })
        .map(|c| {
            let exe_stem = c
                .exe_path
                .as_deref()
                .and_then(|p| p.rsplit(['\\', '/']).next())
                .map(normalize_name)
                .filter(|s| !s.is_empty());
            WindowListEntry {
                id: c.hwnd.to_string(),
                hwnd: c.hwnd,
                title: c.title.trim().to_string(),
                app_name: exe_stem
                    .as_deref()
                    .map(app_display_name)
                    .unwrap_or_else(|| c.title.trim().to_string()),
                exe_stem,
                pid: c.pid,
                minimized: c.iconic,
            }
        })
        .collect()
}

// ---- Entry points: Win32 on Windows, a plain refusal elsewhere. ----

#[cfg(windows)]
pub fn open_app(name: &str) -> Result<FastOutcome, String> {
    crate::win::fastpath::open_app(name)
}

#[cfg(windows)]
pub fn focus_app(query: &str) -> Result<FastOutcome, String> {
    crate::win::fastpath::focus_app(query)
}

#[cfg(windows)]
pub fn minimize_window(query: &str) -> Result<FastOutcome, String> {
    crate::win::fastpath::minimize_window(query)
}

#[cfg(windows)]
pub fn maximize_window(query: &str) -> Result<FastOutcome, String> {
    crate::win::fastpath::maximize_window(query)
}

#[cfg(windows)]
pub fn restore_window(query: &str) -> Result<FastOutcome, String> {
    crate::win::fastpath::restore_window(query)
}

/// Minimize / maximize / restore the foreground window ("minimize this").
/// Refuses when the foreground window is Parwaz's own or a shell surface.
#[cfg(windows)]
pub fn minimize_foreground() -> Result<FastOutcome, String> {
    crate::win::fastpath::foreground_window_action("minimized")
}

#[cfg(windows)]
pub fn maximize_foreground() -> Result<FastOutcome, String> {
    crate::win::fastpath::foreground_window_action("maximized")
}

#[cfg(windows)]
pub fn restore_foreground() -> Result<FastOutcome, String> {
    crate::win::fastpath::foreground_window_action("restored")
}

/// Bring one window (HWND from [`list_windows`]) forward.
#[cfg(windows)]
pub fn focus_hwnd(hwnd: isize) -> Result<FastOutcome, String> {
    crate::win::fastpath::focus_hwnd(hwnd)
}

/// Open app windows for the target picker, topmost first. Empty off
/// Windows (the picker then shows its honest unavailable state).
#[cfg(windows)]
pub fn list_windows() -> Result<Vec<WindowListEntry>, String> {
    Ok(crate::win::fastpath::list_windows())
}

#[cfg(not(windows))]
pub fn list_windows() -> Result<Vec<WindowListEntry>, String> {
    Ok(Vec::new())
}

#[cfg(windows)]
pub fn open_url(url: &str) -> Result<FastOutcome, String> {
    crate::win::fastpath::open_url(url)
}

/// Keep one window (by HWND as isize) out of screen capture:
/// `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)`. Windows 10 2004+;
/// older Windows returns an error. The window stays fully visible to the
/// user — only capture (ours and other apps') sees through it.
#[cfg(windows)]
pub fn exclude_from_capture(hwnd: isize) -> Result<FastOutcome, String> {
    crate::win::fastpath::exclude_from_capture(hwnd)
}

/// Exclude every visible top-level window of this process from capture.
/// Call after the UI windows exist (and again for any created later, or
/// use [`exclude_from_capture`] per window). Returns how many were set.
#[cfg(windows)]
pub fn exclude_own_windows_from_capture() -> Result<FastOutcome, String> {
    crate::win::fastpath::exclude_own_windows_from_capture()
}

#[cfg(not(windows))]
macro_rules! windows_only {
    ($name:ident($($arg:ident: $ty:ty),*)) => {
        pub fn $name($($arg: $ty),*) -> Result<FastOutcome, String> {
            $(let _ = $arg;)*
            Err("unsupported: fast paths run on Windows only".into())
        }
    };
}

#[cfg(not(windows))]
windows_only!(open_app(name: &str));
#[cfg(not(windows))]
windows_only!(focus_app(query: &str));
#[cfg(not(windows))]
windows_only!(minimize_window(query: &str));
#[cfg(not(windows))]
windows_only!(maximize_window(query: &str));
#[cfg(not(windows))]
windows_only!(restore_window(query: &str));
#[cfg(not(windows))]
windows_only!(minimize_foreground());
#[cfg(not(windows))]
windows_only!(maximize_foreground());
#[cfg(not(windows))]
windows_only!(restore_foreground());
#[cfg(not(windows))]
windows_only!(focus_hwnd(hwnd: isize));
#[cfg(not(windows))]
windows_only!(open_url(url: &str));
#[cfg(not(windows))]
windows_only!(exclude_from_capture(hwnd: isize));
#[cfg(not(windows))]
windows_only!(exclude_own_windows_from_capture());

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_apps_resolve_by_alias_case_and_vendor_prefix() {
        for (said, exe) in [
            ("Chrome", "chrome.exe"),
            ("google chrome", "chrome.exe"),
            ("  Microsoft   Edge ", "msedge.exe"),
            ("VS Code", "code.exe"),
            ("File Explorer", "explorer.exe"),
            ("Task Manager", "taskmgr.exe"),
            ("Adobe Photoshop", "photoshop.exe"),
            ("notepad.exe", "notepad.exe"),
        ] {
            let t = resolve_app(said).unwrap();
            assert_eq!(t.shell_target(), exe, "{said}");
            assert_eq!(t.exe_stem().as_deref(), Some(exe.trim_end_matches(".exe")), "{said}");
        }
        assert_eq!(resolve_app("Settings").unwrap().shell_target(), "ms-settings:");
        assert_eq!(resolve_app("Settings").unwrap().exe_stem(), None);
    }

    #[test]
    fn unknown_names_fall_back_deterministically_or_refuse() {
        // One bare word: <word>.exe via App Paths.
        assert_eq!(resolve_app("Telegram").unwrap().shell_target(), "telegram.exe");
        assert_eq!(resolve_app("foobar").unwrap().shell_target(), "foobar.exe");
        // A path or exe as written passes through.
        let p = resolve_app(r"C:\Tools\My App.exe").unwrap();
        assert_eq!(p.shell_target(), r"C:\Tools\My App.exe");
        assert_eq!(p.exe_stem().as_deref(), Some("my app"));
        assert_eq!(resolve_app("setup.lnk").unwrap().exe_stem(), None);
        // Unknown multi-word names are never guessed.
        assert!(resolve_app("some random program").unwrap_err().starts_with("unknown_app:"));
        assert!(resolve_app("").is_err());
        assert!(resolve_app("chrome; rm").is_err());
        assert!(resolve_app("a\nb").is_err());
    }

    #[test]
    fn urls_are_http_only_and_bare_domains_gain_https() {
        assert_eq!(validate_url("https://youtube.com/watch?v=1").unwrap(), "https://youtube.com/watch?v=1");
        assert_eq!(validate_url("youtube.com").unwrap(), "https://youtube.com");
        assert_eq!(validate_url("HTTP://Example.COM/a").unwrap(), "http://Example.COM/a");
        assert_eq!(validate_url("localhost:8080/x").unwrap_err().starts_with("bad_url:"), true);
        for bad in [
            "file:///C:/secret",
            "ms-settings:privacy",
            "javascript:alert(1)",
            "data:text/html,x",
            "https://user:pass@example.com/",
            "https://exa mple.com/",
            "search words here",
            "https://",
            "",
        ] {
            assert!(validate_url(bad).is_err(), "{bad}");
        }
    }

    fn cand(hwnd: isize, pid: u32, title: &str, exe: &str) -> WindowCandidate {
        WindowCandidate {
            hwnd,
            pid,
            title: title.into(),
            exe_path: Some(format!(r"C:\Apps\{exe}")),
            visible: true,
            ..Default::default()
        }
    }

    #[test]
    fn matching_prefers_exe_over_title_and_keeps_z_order() {
        let wins = vec![
            cand(1, 10, "Chrome downloads - File Explorer", "explorer.exe"),
            cand(2, 11, "YouTube - Google Chrome", "chrome.exe"),
            cand(3, 11, "GitHub - Google Chrome", "chrome.exe"),
            cand(4, 12, "notes.txt - Notepad", "notepad.exe"),
        ];
        let m = matching_windows(&wins, "chrome", 99);
        assert_eq!(m.iter().map(|c| c.hwnd).collect::<Vec<_>>(), [2, 3]);
        // Title text matches when no exe does.
        let m = matching_windows(&wins, "notes.txt", 99);
        assert_eq!(m.iter().map(|c| c.hwnd).collect::<Vec<_>>(), [4]);
        assert!(matching_windows(&wins, "spotify", 99).is_empty());
        assert!(matching_windows(&wins, "  ", 99).is_empty());
    }

    #[test]
    fn matching_excludes_own_shell_tool_and_hidden_windows() {
        let mut own = cand(1, 99, "Parwaz", "parwaz.exe");
        let mut shell = cand(2, 20, "", "explorer.exe");
        shell.class = "Shell_TrayWnd".into();
        let mut tool = cand(3, 21, "Chrome tooltip", "chrome.exe");
        tool.tool = true;
        let mut cloaked = cand(4, 22, "Chrome", "chrome.exe");
        cloaked.cloaked = true;
        let mut hidden = cand(5, 23, "Chrome", "chrome.exe");
        hidden.visible = false;
        own.class = "Tauri Window".into();
        let wins = vec![own, shell, tool, cloaked, hidden];
        assert!(matching_windows(&wins, "chrome", 99).is_empty());
        assert!(matching_windows(&wins, "parwaz", 99).is_empty(), "never act on ourselves");
    }

    #[test]
    fn iconic_windows_still_match_so_focus_can_restore_them() {
        let mut c = cand(7, 11, "YouTube - Google Chrome", "chrome.exe");
        c.iconic = true;
        let wins = vec![c];
        assert_eq!(matching_windows(&wins, "chrome", 99).len(), 1);
    }

    #[test]
    fn picker_lists_app_windows_without_own_or_shell() {
        let mut own = cand(1, 99, "Parwaz", "parwaz.exe");
        own.class = "Tauri Window".into();
        let mut shell = cand(2, 20, "Taskbar", "explorer.exe");
        shell.class = "Shell_TrayWnd".into();
        let mut minimized = cand(4, 12, "notes.txt - Notepad", "notepad.exe");
        minimized.iconic = true;
        let wins = vec![
            own,
            shell,
            cand(3, 11, "YouTube - Google Chrome", "chrome.exe"),
            minimized,
            cand(5, 13, "  ", "foo.exe"),
        ];
        let rows = picker_windows(&wins, 99);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, "3");
        assert_eq!(rows[0].app_name, "Google Chrome");
        assert_eq!(rows[0].exe_stem.as_deref(), Some("chrome"));
        assert_eq!(rows[0].pid, 11);
        assert!(rows[1].minimized);
        assert_eq!(app_display_name("unknownapp"), "unknownapp");
    }

    #[cfg(not(windows))]
    #[test]
    fn entry_points_refuse_off_windows() {
        assert!(open_app("chrome").unwrap_err().contains("Windows only"));
        assert!(open_url("https://example.com").is_err());
        assert!(exclude_own_windows_from_capture().is_err());
    }
}
