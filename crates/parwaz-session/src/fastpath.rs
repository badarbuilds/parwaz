//! Deterministic local fast path for the commands Badar named first:
//! "open Chrome", "search <query>", "open <site/link>", "minimize Chrome".
//!
//! Pure parsing only — no OS calls here, so it is fully testable on
//! Linux. Execution is injected by the shell (`FastPathExecutor`,
//! Lane H's Windows ShellExecute/ShowWindow code). The parser is
//! deliberately conservative: anything ambiguous, multi-step, or
//! needing screen context ("search this", "open the first website")
//! returns `None` and goes to brain planning instead. A wrong fast
//! action is worse than a slow right one.

/// One local action the shell can execute in well under a second.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FastAction {
    /// Launch or focus an installed app by name ("open chrome").
    OpenApp {
        name: String,
    },
    /// Open an http/https URL in the default browser.
    OpenSite {
        url: String,
    },
    /// Web search; `url` is prebuilt and percent-encoded.
    SearchWeb {
        query: String,
        url: String,
    },
    /// Minimize an app's window; `None` = the foreground window.
    MinimizeApp {
        name: Option<String>,
    },
    MaximizeApp {
        name: Option<String>,
    },
    RestoreApp {
        name: Option<String>,
    },
    /// Bring an already-running app to the front ("switch to chrome").
    FocusApp {
        name: String,
    },
}

impl FastAction {
    /// Log-safe action kind: variant only, never the app name,
    /// query, or URL the user asked for.
    pub fn kind(&self) -> &'static str {
        match self {
            FastAction::OpenApp { .. } => "open_app",
            FastAction::OpenSite { .. } => "open_site",
            FastAction::SearchWeb { .. } => "search_web",
            FastAction::MinimizeApp { .. } => "minimize_app",
            FastAction::MaximizeApp { .. } => "maximize_app",
            FastAction::RestoreApp { .. } => "restore_app",
            FastAction::FocusApp { .. } => "focus_app",
        }
    }

    /// Short activity line for the buddy/status pill ("Opening Chrome").
    pub fn step_text(&self) -> String {
        match self {
            FastAction::OpenApp { name } => format!("Opening {}", title(name)),
            FastAction::OpenSite { url } => format!("Opening {url}"),
            FastAction::SearchWeb { query, .. } => format!("Searching for {query}"),
            FastAction::MinimizeApp { name } => match name {
                Some(n) => format!("Minimizing {}", title(n)),
                None => "Minimizing this window".into(),
            },
            FastAction::MaximizeApp { name } => match name {
                Some(n) => format!("Maximizing {}", title(n)),
                None => "Maximizing this window".into(),
            },
            FastAction::RestoreApp { name } => match name {
                Some(n) => format!("Restoring {}", title(n)),
                None => "Restoring this window".into(),
            },
            FastAction::FocusApp { name } => format!("Switching to {}", title(name)),
        }
    }
}

/// What the executor reports back. `target_point` is in screen points,
/// for buddy flight; `None` when the executor cannot locate the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FastOutcome {
    pub summary: String,
    pub target_label: Option<String>,
    pub target_point: Option<(i64, i64)>,
}

impl FastOutcome {
    pub fn simple(summary: impl Into<String>) -> Self {
        FastOutcome {
            summary: summary.into(),
            target_label: None,
            target_point: None,
        }
    }
}

/// Injected by lib.rs, wrapping Lane H's Windows implementation.
/// Runs on the session thread; must be quick (<1 s) and must not block
/// on UI. `Err` makes the session fall through to brain planning.
pub type FastPathExecutor = Box<dyn FnMut(&FastAction) -> Result<FastOutcome, String> + Send>;

/// Named sites Badar is likely to say without a TLD. Anything else
/// without a dot is treated as an app name, not a guessed domain.
const KNOWN_SITES: &[(&str, &str)] = &[
    ("youtube", "https://www.youtube.com"),
    ("gmail", "https://mail.google.com"),
    ("google", "https://www.google.com"),
    ("github", "https://github.com"),
    ("whatsapp web", "https://web.whatsapp.com"),
    ("chatgpt", "https://chatgpt.com"),
    ("facebook", "https://www.facebook.com"),
    ("instagram", "https://www.instagram.com"),
    ("twitter", "https://x.com"),
    ("x", "https://x.com"),
    ("linkedin", "https://www.linkedin.com"),
    ("stackoverflow", "https://stackoverflow.com"),
    ("wikipedia", "https://www.wikipedia.org"),
];

/// Words that make a phrase a model task, not a fast command.
const TASKY: &[&str] = &[
    " and ", " then ", " after ", " before ", " with ", " into ", " onto ", " about ", " that ",
    " which ", " if ", ",", ";", ":", "?", "!",
];

/// Parse one utterance/typed command. `None` = not a fast command.
pub fn parse(text: &str) -> Option<FastAction> {
    let cleaned = normalize(text);
    if cleaned.is_empty() {
        return None;
    }
    let lower = cleaned.to_lowercase();

    // Search first: "search for X" must not be read as opening an app.
    for prefix in ["search for ", "search ", "google "] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            return parse_search(rest);
        }
    }
    if lower == "search" || lower == "search this" || lower == "search that" {
        return None; // needs screen context -> brain
    }

    for (verbs, make) in [
        (&["minimize ", "minimise "][..], 0u8),
        (&["maximize ", "maximise "][..], 1),
        (&["restore "][..], 2),
    ] {
        for verb in verbs {
            if let Some(rest) = lower.strip_prefix(verb) {
                let name = window_name(rest)?;
                return Some(match make {
                    0 => FastAction::MinimizeApp { name },
                    1 => FastAction::MaximizeApp { name },
                    _ => FastAction::RestoreApp { name },
                });
            }
        }
    }
    if matches!(lower.as_str(), "minimize" | "minimise") {
        return Some(FastAction::MinimizeApp { name: None });
    }

    for prefix in ["switch to ", "go to ", "bring up ", "focus "] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let name = app_name(rest)?;
            return Some(FastAction::FocusApp { name });
        }
    }

    for prefix in ["open ", "launch ", "start ", "run "] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            return parse_open(rest);
        }
    }
    None
}

fn parse_search(rest: &str) -> Option<FastAction> {
    let mut query = rest.trim().to_string();
    // "search cats in chrome" / "search cats on google": strip the tail.
    for tail in [
        " in chrome",
        " on chrome",
        " in the browser",
        " on google",
        " in google",
    ] {
        if let Some(q) = query.strip_suffix(tail) {
            query = q.trim().to_string();
        }
    }
    if query.is_empty()
        || matches!(
            query.as_str(),
            "this" | "that" | "it" | "this page" | "the page"
        )
        || query.split_whitespace().count() > 12
    {
        return None;
    }
    let url = format!("https://www.google.com/search?q={}", percent_encode(&query));
    Some(FastAction::SearchWeb { query, url })
}

fn parse_open(rest: &str) -> Option<FastAction> {
    let rest = strip_article(rest.trim());
    if rest.is_empty() {
        return None;
    }
    // Explicit URL first: URLs legitimately contain ':' and '?'.
    // Only http/https ever fast-paths; other schemes (file:,
    // ms-settings:, …) go to the brain/confirmation flow.
    if let Some(url) = explicit_url(rest) {
        return Some(FastAction::OpenSite { url });
    }
    if TASKY.iter().any(|t| rest.contains(t)) {
        return None;
    }
    if rest.contains("://") || rest.contains(':') {
        return None;
    }
    // Bare domain: "youtube.com", "docs.google.com/spreadsheets".
    if is_bare_domain(rest) {
        return Some(FastAction::OpenSite {
            url: format!("https://{rest}"),
        });
    }
    // "open the first website/link/result" needs the screen.
    if rest.split_whitespace().any(|w| {
        matches!(
            w,
            "first" | "second" | "third" | "website" | "link" | "result" | "tab" | "page"
        )
    }) {
        return None;
    }
    if let Some((_, url)) = KNOWN_SITES.iter().find(|(name, _)| *name == rest) {
        return Some(FastAction::OpenSite {
            url: (*url).to_string(),
        });
    }
    // "open youtube in chrome" -> site; the browser tail is not an app.
    for tail in [" in chrome", " in the browser"] {
        if let Some(head) = rest.strip_suffix(tail) {
            return parse_open(head);
        }
    }
    let name = app_name(rest)?;
    Some(FastAction::OpenApp { name })
}

/// App names: 1–4 plain words ("chrome", "visual studio code").
fn app_name(rest: &str) -> Option<String> {
    let name = strip_article(rest.trim());
    let name = name.strip_suffix(".exe").unwrap_or(name);
    if name.is_empty()
        || name.contains('.')
        || name.split_whitespace().count() > 4
        || TASKY.iter().any(|t| name.contains(t))
        || !name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '+' | '.' | '&' | '\''))
        || matches!(name, "this" | "that" | "it" | "settings and" | "the")
    {
        return None;
    }
    Some(name.to_string())
}

/// Window target for minimize/maximize/restore. `Some(None)` in the
/// outer Option means "the foreground window".
fn window_name(rest: &str) -> Option<Option<String>> {
    let rest = strip_article(rest.trim());
    if matches!(
        rest,
        "this" | "that" | "it" | "this window" | "the window" | "window" | "this app" | "the app"
    ) {
        return Some(None);
    }
    // "minimize the chrome window"
    let rest = rest.strip_suffix(" window").unwrap_or(rest);
    app_name(rest).map(Some)
}

fn explicit_url(rest: &str) -> Option<String> {
    let lower = rest.to_lowercase();
    if (lower.starts_with("https://") || lower.starts_with("http://"))
        && !rest.contains(char::is_whitespace)
        && rest.len() > "https://".len()
    {
        Some(rest.to_string())
    } else {
        None
    }
}

fn is_bare_domain(rest: &str) -> bool {
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if host.contains(char::is_whitespace) || !host.contains('.') {
        return false;
    }
    let tld = host.rsplit('.').next().unwrap_or_default();
    // Real-looking TLD, and not a file name ("notes.txt", "setup.exe").
    tld.len() >= 2
        && tld.chars().all(|c| c.is_ascii_alphabetic())
        && !matches!(
            tld.to_lowercase().as_str(),
            "txt" | "exe" | "md" | "pdf" | "docx" | "xlsx" | "png" | "jpg" | "zip" | "app" | "csv"
        )
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.'))
}

fn normalize(text: &str) -> String {
    let mut s = text
        .trim()
        .trim_end_matches(['.', '!', '?'])
        .trim()
        .to_string();
    // Politeness / wake words, English only for the fast path.
    loop {
        let lower = s.to_lowercase();
        let mut stripped = false;
        for prefix in [
            "please ",
            "hey parwaz ",
            "parwaz ",
            "can you ",
            "could you ",
        ] {
            if lower.starts_with(prefix) {
                s = s[prefix.len()..].trim_start().to_string();
                stripped = true;
                break;
            }
        }
        if !stripped {
            break;
        }
    }
    if let Some(head) = s.to_lowercase().strip_suffix(" please") {
        s = s[..head.len()].trim_end().to_string();
    }
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn strip_article(s: &str) -> &str {
    for article in ["the ", "a ", "an ", "my "] {
        if let Some(rest) = s.strip_prefix(article) {
            return rest.trim();
        }
    }
    s
}

fn title(name: &str) -> String {
    name.split_whitespace()
        .map(|w| {
            let mut chars = w.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// RFC 3986 unreserved set; everything else percent-encoded (UTF-8).
pub fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for byte in s.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn badars_named_commands_parse() {
        assert_eq!(
            parse("open Chrome"),
            Some(FastAction::OpenApp {
                name: "chrome".into()
            })
        );
        assert_eq!(
            parse("please open google chrome"),
            Some(FastAction::OpenApp {
                name: "google chrome".into()
            })
        );
        assert_eq!(
            parse("minimize Chrome"),
            Some(FastAction::MinimizeApp {
                name: Some("chrome".into())
            })
        );
        assert_eq!(
            parse("minimise this window"),
            Some(FastAction::MinimizeApp { name: None })
        );
        assert_eq!(
            parse("search for best budget phone in pakistan"),
            Some(FastAction::SearchWeb {
                query: "best budget phone in pakistan".into(),
                url: "https://www.google.com/search?q=best%20budget%20phone%20in%20pakistan".into(),
            })
        );
        assert_eq!(
            parse("open youtube.com"),
            Some(FastAction::OpenSite {
                url: "https://youtube.com".into()
            })
        );
        assert_eq!(
            parse("open youtube"),
            Some(FastAction::OpenSite {
                url: "https://www.youtube.com".into()
            })
        );
        assert_eq!(
            parse("open https://example.com/a?b=c"),
            Some(FastAction::OpenSite {
                url: "https://example.com/a?b=c".into()
            })
        );
    }

    #[test]
    fn screen_context_and_tasky_phrases_go_to_the_brain() {
        for text in [
            "search this",
            "open the first website",
            "open the first link",
            "open chrome and search for cats",
            "open the settings and turn on dark mode",
            "type a reply to Anna",
            "what is on my screen",
            "open notes.txt",
            "open file:///C:/secret",
            "open ms-settings:privacy",
            "",
        ] {
            assert_eq!(parse(text), None, "{text:?} must not fast-path");
        }
    }

    #[test]
    fn search_encoding_and_tails() {
        assert_eq!(
            parse("search rust & tauri in chrome"),
            Some(FastAction::SearchWeb {
                query: "rust & tauri".into(),
                url: "https://www.google.com/search?q=rust%20%26%20tauri".into(),
            })
        );
        assert_eq!(percent_encode("a+b c/d"), "a%2Bb%20c%2Fd");
    }

    #[test]
    fn window_and_focus_verbs() {
        assert_eq!(
            parse("switch to notepad"),
            Some(FastAction::FocusApp {
                name: "notepad".into()
            })
        );
        assert_eq!(
            parse("maximize the chrome window"),
            Some(FastAction::MaximizeApp {
                name: Some("chrome".into())
            })
        );
        assert_eq!(
            parse("launch visual studio code"),
            Some(FastAction::OpenApp {
                name: "visual studio code".into()
            })
        );
    }
}

/// Ready-made executor wrapping Lane H's Windows fast paths
/// (`freefall_windows::fastpath`). lib.rs passes this as
/// `SessionConfig.fast_path`. `target_point` is the acted-on window's
/// centre in physical screen pixels (Lane H `FastOutcome.center`),
/// for buddy flight; `None` for launches/multi-window actions.
pub fn windows_executor() -> FastPathExecutor {
    Box::new(|action: &FastAction| {
        use freefall_windows::fastpath as win_fast;
        let outcome = match action {
            FastAction::OpenApp { name } => win_fast::open_app(name),
            FastAction::OpenSite { url } => win_fast::open_url(url),
            FastAction::SearchWeb { url, .. } => win_fast::open_url(url),
            FastAction::MinimizeApp { name: Some(name) } => win_fast::minimize_window(name),
            FastAction::MinimizeApp { name: None } => win_fast::minimize_foreground(),
            FastAction::MaximizeApp { name: Some(name) } => win_fast::maximize_window(name),
            FastAction::MaximizeApp { name: None } => win_fast::maximize_foreground(),
            FastAction::RestoreApp { name: Some(name) } => win_fast::restore_window(name),
            FastAction::RestoreApp { name: None } => win_fast::restore_foreground(),
            FastAction::FocusApp { name } => win_fast::focus_app(name),
        }?;
        Ok(FastOutcome {
            summary: outcome.detail.clone(),
            target_label: Some(outcome.detail),
            target_point: outcome.center,
        })
    })
}
