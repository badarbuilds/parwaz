//! Guide ink: the pure scene model for drawing on the user's screen.
//!
//! # Assessment (2026-12-18, Lane H)
//!
//! Nothing draws ink today, on any layer:
//!
//! - Core: `crates/core/src/lines.rs` has `TODO(draw)`; the parser does not
//!   know the draw verbs, and `session.rs` never sends the `draw`
//!   capability, so the brain only ever sends `point` plus the four v1 ink
//!   lines (`circle X Y R`, `arrow X1 Y1 X2 Y2`, `highlight X Y W H`,
//!   `clear`) — which the parser currently rejects as unknown verbs.
//! - Windows backend: no overlay window exists in `win/`; capture, UIA,
//!   input and hooks only.
//! - UI: the companion overlay is a transparent click-through Tauri window
//!   for the buddy, with no drawing surface.
//!
//! This module is the feasible small slice: the OS-neutral scene (shapes,
//! `@id` replacement, the protocol's client limits, ~6 s fade, v1 line
//! parsing) that whichever overlay renders it will consume. It is tested
//! on any OS. Coordinates are frame pixels, as on the wire.
//!
//! # Remaining work to make ink visible (exact, in order)
//!
//! 1. Core (session lane): parse the draw grammar from
//!    `crates/protocol/freefall-protocol.v1.json` (`x-draw.lines` +
//!    options: `@id`, `color=`, `keep`, `width=`, `speed=`, `straight`),
//!    acknowledge with `observed.via = "overlay"`, never post input, and
//!    add `"draw"` to `session.create` capabilities only once rendering
//!    works. Until then, route the four v1 lines to [`parse_v1`] +
//!    [`Scene`] instead of rejecting them.
//! 2. Rendering, one of:
//!    a. Tauri (UI lane, preferred — reuses the companion overlay): a
//!       transparent, always-on-top, click-through window per display
//!       (or one spanning the virtual desktop) with a `<canvas>`; the
//!       session sends it the scene (this module's types, serialized);
//!       frame-pixel -> CSS-pixel mapping uses the capture region/scale
//!       the frame guard already computes. DPI: Tauri reports logical
//!       pixels, capture is physical — the scale factor must come from
//!       the same monitor the frame came from.
//!    b. Native (this crate): a layered window
//!       (`WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST |
//!       WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`) per display on its own
//!       message-loop thread, painted with `UpdateLayeredWindow` from a
//!       premultiplied-alpha DIB (GDI shapes/text, or Direct2D — new
//!       `windows` crate features). More code, no webview dependency.
//! 3. Capture interaction: the overlay must be excluded from frames
//!    (`fastpath::exclude_from_capture`) unless the `draw.visible`
//!    capability is sent, in which case it must be *included* so the
//!    model sees its own marks. Decide per capability, not by accident.
//! 4. User controls from the spec: one Esc clears all (`draw.event
//!    cleared`; Esc twice still stops — the hooks in `win::monitor`
//!    already see Esc), click-to-dismiss and context menu on a drawing
//!    (needs the overlay to take hit-testing on the drawing's outline,
//!    i.e. not fully click-through), drawings following their window /
//!    element (`draw.event moved`), `draw_paused` toggle,
//!    `draw_secure_field` refusal over password fields (UIA already
//!    knows them; never read their values).
//! 5. Animation: `pen`/`marker`/`stroke` draw at a pace (`speed=`), fade
//!    is a per-drawing alpha ramp over the last part of [`FADE_MS`];
//!    this module only decides *whether* a drawing is alive.
//!
//! Items 2a/2b are the bulk; 1 is small; 4 is where the spec gets long.
//! Do not send the `draw` capability before 1+2+3 work end to end on a
//! real Windows machine — the brain will immediately use the full grammar.

/// Client limit from the protocol: drawings on screen at once.
pub const MAX_DRAWINGS: usize = 24;
/// Client limit from the protocol: `keep` drawings at once.
pub const MAX_KEPT: usize = 8;
/// A drawing without `keep` fades after about 6 s.
pub const FADE_MS: u64 = 6_000;

/// One shape, in frame pixels.
#[derive(Debug, Clone, PartialEq)]
pub enum Shape {
    /// `box` / `highlight`: outline rectangle.
    Box { x: f64, y: f64, w: f64, h: f64 },
    Circle { x: f64, y: f64, r: f64 },
    Ellipse { x: f64, y: f64, w: f64, h: f64 },
    Line { x1: f64, y1: f64, x2: f64, y2: f64 },
    Arrow { x1: f64, y1: f64, x2: f64, y2: f64, straight: bool },
    /// `stroke` / `pen` / `marker`: a polyline (marker = highlighter).
    Stroke { points: Vec<(f64, f64)>, marker: bool },
    /// Numbered badge, K 1-99.
    Step { k: u32, x: f64, y: f64 },
    Label { x: f64, y: f64, text: String },
    /// Glass card / written answer.
    Card { x: f64, y: f64, text: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Drawing {
    /// `@id` (1-24 of `[A-Za-z0-9_-]`); a later drawing with the same id
    /// replaces this one.
    pub id: Option<String>,
    pub shape: Shape,
    pub label: Option<String>,
    /// `#RRGGBB[AA]` or a protocol color name; None = renderer default.
    pub color: Option<String>,
    /// Line width in points, 1..=24; None = renderer default.
    pub width: Option<u32>,
    /// Stays until erased/cleared/dismissed instead of fading.
    pub keep: bool,
    /// When it was added, ms on the caller's clock (monotonic).
    pub created_ms: u64,
}

impl Drawing {
    pub fn new(shape: Shape, created_ms: u64) -> Self {
        Self {
            id: None,
            shape,
            label: None,
            color: None,
            width: None,
            keep: false,
            created_ms,
        }
    }

    pub fn alive(&self, now_ms: u64) -> bool {
        self.keep || now_ms.saturating_sub(self.created_ms) < FADE_MS
    }
}

/// What a v1 ink line asks for.
#[derive(Debug, Clone, PartialEq)]
pub enum InkLine {
    Draw(Drawing),
    Clear,
}

/// Parse one of the four v1 ink lines the brain sends clients without the
/// `draw` capability: `circle X Y R`, `arrow X1 Y1 X2 Y2`,
/// `highlight X Y W H`, `clear`. Anything else is an error (the full draw
/// grammar belongs to core's parser; see the module docs).
pub fn parse_v1(line: &str, now_ms: u64) -> Result<InkLine, String> {
    let mut toks = line.split_whitespace();
    let verb = toks.next().unwrap_or_default().to_ascii_lowercase();
    let nums = |toks: &mut std::str::SplitWhitespace<'_>, n: usize| -> Result<Vec<f64>, String> {
        let v: Vec<f64> = toks
            .by_ref()
            .take(n)
            .map(|t| t.parse::<f64>().map_err(|_| format!("bad_command: {line:?}")))
            .collect::<Result<_, _>>()?;
        if v.len() != n || v.iter().any(|x| !x.is_finite()) {
            return Err(format!("bad_command: {line:?}"));
        }
        Ok(v)
    };
    let shape = match verb.as_str() {
        "clear" => return Ok(InkLine::Clear),
        "circle" => {
            let v = nums(&mut toks, 3)?;
            Shape::Circle { x: v[0], y: v[1], r: v[2] }
        }
        "arrow" => {
            let v = nums(&mut toks, 4)?;
            Shape::Arrow {
                x1: v[0],
                y1: v[1],
                x2: v[2],
                y2: v[3],
                straight: false,
            }
        }
        "highlight" => {
            let v = nums(&mut toks, 4)?;
            Shape::Box {
                x: v[0],
                y: v[1],
                w: v[2],
                h: v[3],
            }
        }
        _ => return Err(format!("bad_command: unknown ink line {line:?}")),
    };
    Ok(InkLine::Draw(Drawing::new(shape, now_ms)))
}

/// The drawings currently on screen, oldest first.
#[derive(Debug, Default)]
pub struct Scene {
    drawings: Vec<Drawing>,
}

impl Scene {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn drawings(&self) -> &[Drawing] {
        &self.drawings
    }

    /// Add a drawing, enforcing the protocol's client limits: a same-`@id`
    /// drawing replaces the old one; over [`MAX_DRAWINGS`] the oldest
    /// non-`keep` drawing fades first; over [`MAX_KEPT`] kept drawings is
    /// `draw_limit`.
    pub fn add(&mut self, drawing: Drawing) -> Result<(), String> {
        if let Some(id) = &drawing.id {
            self.drawings.retain(|d| d.id.as_ref() != Some(id));
        }
        if drawing.keep && self.drawings.iter().filter(|d| d.keep).count() >= MAX_KEPT {
            return Err("draw_limit".into());
        }
        while self.drawings.len() >= MAX_DRAWINGS {
            match self.drawings.iter().position(|d| !d.keep) {
                Some(i) => {
                    self.drawings.remove(i);
                }
                None => return Err("draw_limit".into()),
            }
        }
        self.drawings.push(drawing);
        Ok(())
    }

    /// `erase @id`. Returns whether anything was removed.
    pub fn erase(&mut self, id: &str) -> bool {
        let before = self.drawings.len();
        self.drawings.retain(|d| d.id.as_deref() != Some(id));
        self.drawings.len() != before
    }

    pub fn clear(&mut self) {
        self.drawings.clear();
    }

    /// Drop faded drawings; returns how many were dropped. The renderer
    /// calls this on its frame tick and repaints when it returns > 0 (or
    /// animates alpha from `created_ms` itself).
    pub fn expire(&mut self, now_ms: u64) -> usize {
        let before = self.drawings.len();
        self.drawings.retain(|d| d.alive(now_ms));
        before - self.drawings.len()
    }

    /// Apply one v1 line.
    pub fn apply_v1(&mut self, line: &str, now_ms: u64) -> Result<(), String> {
        match parse_v1(line, now_ms)? {
            InkLine::Draw(d) => self.add(d),
            InkLine::Clear => {
                self.clear();
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_four_v1_lines() {
        let mut s = Scene::new();
        s.apply_v1("circle 100 200 40", 0).unwrap();
        s.apply_v1("arrow 0 0 50 60", 0).unwrap();
        s.apply_v1("highlight 10 10 200 30", 0).unwrap();
        assert_eq!(s.drawings().len(), 3);
        assert!(matches!(s.drawings()[0].shape, Shape::Circle { r: 40.0, .. }));
        s.apply_v1("clear", 0).unwrap();
        assert!(s.drawings().is_empty());
        for bad in ["circle 1 2", "box 1 2 3 4", "circle a b c", "pen 1 2 3 4", ""] {
            assert!(parse_v1(bad, 0).is_err(), "{bad}");
        }
    }

    #[test]
    fn drawings_fade_unless_kept() {
        let mut s = Scene::new();
        s.add(Drawing::new(Shape::Circle { x: 0.0, y: 0.0, r: 5.0 }, 1_000)).unwrap();
        let mut kept = Drawing::new(Shape::Label { x: 0.0, y: 0.0, text: "hi".into() }, 1_000);
        kept.keep = true;
        s.add(kept).unwrap();
        assert_eq!(s.expire(1_000 + FADE_MS - 1), 0);
        assert_eq!(s.expire(1_000 + FADE_MS), 1);
        assert_eq!(s.drawings().len(), 1, "the kept drawing stays");
    }

    #[test]
    fn same_id_replaces_and_erase_removes() {
        let mut s = Scene::new();
        let mut d = Drawing::new(Shape::Circle { x: 0.0, y: 0.0, r: 5.0 }, 0);
        d.id = Some("target".into());
        s.add(d.clone()).unwrap();
        d.shape = Shape::Circle { x: 9.0, y: 9.0, r: 5.0 };
        s.add(d).unwrap();
        assert_eq!(s.drawings().len(), 1);
        assert!(matches!(s.drawings()[0].shape, Shape::Circle { x: 9.0, .. }));
        assert!(s.erase("target"));
        assert!(!s.erase("target"));
    }

    #[test]
    fn protocol_limits_hold() {
        let mut s = Scene::new();
        for i in 0..MAX_DRAWINGS {
            s.add(Drawing::new(Shape::Circle { x: i as f64, y: 0.0, r: 1.0 }, 0)).unwrap();
        }
        // One more: the oldest non-keep fades, count stays at the limit.
        s.add(Drawing::new(Shape::Circle { x: 999.0, y: 0.0, r: 1.0 }, 0)).unwrap();
        assert_eq!(s.drawings().len(), MAX_DRAWINGS);
        assert!(matches!(s.drawings()[0].shape, Shape::Circle { x: 1.0, .. }));

        let mut s = Scene::new();
        for _ in 0..MAX_KEPT {
            let mut d = Drawing::new(Shape::Circle { x: 0.0, y: 0.0, r: 1.0 }, 0);
            d.keep = true;
            s.add(d).unwrap();
        }
        let mut d = Drawing::new(Shape::Circle { x: 0.0, y: 0.0, r: 1.0 }, 0);
        d.keep = true;
        assert_eq!(s.add(d).unwrap_err(), "draw_limit");
    }
}
