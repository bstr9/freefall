//! Drawing on the client's overlay: the full `draw` capability (protocol
//! `x-draw`: shapes, ink, notes and the written answer card). This is the
//! pure client half of `freefall/draw.py`'s output: the Rust brain's line
//! parser (`freefall-lines`' `draw`) parses and formats the lines; here they
//! are decoded into draw specs, checked against the client limits, placed in
//! global points, stored on the board and hit-tested for clicks.
//!
//! Drawings never post input and are never sent as actions. Everything is
//! pure (no OS, no egui): unit-tested on any OS, painted by `clients/ui`.

use std::collections::BTreeSet;

use freefall_lines::commands::{self, Elements, Parsed};
use freefall_lines::draw as parser;
use serde_json::Value;

/// A drawing's shape (protocol `x-draw`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DrawShape {
    #[default]
    Box,
    Highlight,
    Circle,
    Ellipse,
    Line,
    Arrow,
    Stroke,
    Step,
    Label,
    Card,
    Text,
    Pen,
    Marker,
    Erase,
    Answer,
}

impl DrawShape {
    pub fn parse(s: &str) -> Option<DrawShape> {
        Some(match s {
            "box" => DrawShape::Box,
            "highlight" => DrawShape::Highlight,
            "circle" => DrawShape::Circle,
            "ellipse" => DrawShape::Ellipse,
            "line" => DrawShape::Line,
            "arrow" => DrawShape::Arrow,
            "stroke" => DrawShape::Stroke,
            "step" => DrawShape::Step,
            "label" => DrawShape::Label,
            "card" => DrawShape::Card,
            "text" => DrawShape::Text,
            "pen" => DrawShape::Pen,
            "marker" => DrawShape::Marker,
            "erase" => DrawShape::Erase,
            "answer" => DrawShape::Answer,
            _ => return None,
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            DrawShape::Box => "box",
            DrawShape::Highlight => "highlight",
            DrawShape::Circle => "circle",
            DrawShape::Ellipse => "ellipse",
            DrawShape::Line => "line",
            DrawShape::Arrow => "arrow",
            DrawShape::Stroke => "stroke",
            DrawShape::Step => "step",
            DrawShape::Label => "label",
            DrawShape::Card => "card",
            DrawShape::Text => "text",
            DrawShape::Pen => "pen",
            DrawShape::Marker => "marker",
            DrawShape::Erase => "erase",
            DrawShape::Answer => "answer",
        }
    }
    /// Ink drawn at a pace, with the companion moving along it.
    pub fn is_ink(self) -> bool {
        matches!(self, DrawShape::Pen | DrawShape::Marker)
    }
}

/// One draw line decoded from its canonical text.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DrawSpec {
    pub shape: DrawShape,
    pub nums: Vec<i64>,
    pub element: Option<u32>,
    pub step: Option<i64>,
    pub text: Option<String>,
    pub id: Option<String>,
    pub color: Option<String>,
    pub keep: bool,
    pub icon: Option<String>,
    pub width: Option<i64>,
    pub speed: Option<i64>,
    pub straight: bool,
    /// The element's rect (from the table), used to place `#N` lines.
    pub element_rect: Option<[f64; 4]>,
}

impl DrawSpec {
    /// The drawing's `@id`, if it had one.
    pub fn name(&self) -> Option<&str> {
        self.id.as_deref()
    }
}

/// The de-aliased drawing verb of a line (`box`, `pen`, `clear`, ...),
/// including the `ink ` prefix and aliases (`rect` -> `box`). `None` for any
/// other line. It does not validate the line; [`parse_draw`] does.
pub fn draw_verb(line: &str) -> Option<String> {
    let trimmed = line.trim();
    let mut words = trimmed.split_whitespace();
    let first = words.next()?;
    let word = |w: &str| -> Option<String> {
        if w.is_empty() || !w.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return None;
        }
        let lower = w.to_ascii_lowercase();
        Some(parser::alias(&lower))
    };
    let verb = word(first)?;
    if verb == "ink" {
        let sub = word(words.next()?)?;
        return parser::is_draw_verb(&sub).then_some(sub);
    }
    parser::is_draw_verb(&verb).then_some(verb)
}

/// Parse a draw line (including the `ink ` prefix and aliases) with the Rust
/// brain's own line grammar; `Err` carries the parser's reason. Element
/// coordinates in the table are frame pixels (`table` resolves `#N`).
pub fn try_parse_draw(
    line: &str,
    width: Option<i64>,
    height: Option<i64>,
    table: Option<&Elements>,
) -> Result<DrawSpec, String> {
    let trimmed = line.trim();
    let parsed = commands::parse_line(trimmed, width, height, 0, table, cfg!(windows))
        .ok_or_else(|| "not a drawing line".to_string())?;
    let cmd = match parsed {
        Parsed::Command(cmd) => cmd,
        Parsed::Rejected(r) => return Err(r.reason),
    };
    let verb = parser::base_verb(&cmd.verb);
    if verb == "clear" {
        return Err("clear is not a shape".into());
    }
    let shape = DrawShape::parse(verb).ok_or_else(|| format!("unknown drawing {verb}"))?;
    let a = &cmd.args;
    let nums: Vec<i64> = match shape {
        DrawShape::Box | DrawShape::Highlight | DrawShape::Ellipse | DrawShape::Erase => ["x", "y", "w", "h"]
            .iter()
            .filter_map(|k| a.get(*k).and_then(Value::as_i64))
            .collect(),
        DrawShape::Circle => ["x", "y", "r"]
            .iter()
            .filter_map(|k| a.get(*k).and_then(Value::as_i64))
            .collect(),
        DrawShape::Line | DrawShape::Arrow => ["x1", "y1", "x2", "y2"]
            .iter()
            .filter_map(|k| a.get(*k).and_then(Value::as_i64))
            .collect(),
        DrawShape::Step | DrawShape::Label | DrawShape::Card | DrawShape::Text | DrawShape::Answer => ["x", "y"]
            .iter()
            .filter_map(|k| a.get(*k).and_then(Value::as_i64))
            .collect(),
        DrawShape::Stroke => {
            let mut out = Vec::new();
            if let Some(Value::Array(pts)) = a.get("pts") {
                for p in pts {
                    if let Some(pair) = p.as_array() {
                        out.extend(pair.iter().filter_map(Value::as_i64));
                    }
                }
            }
            out
        }
        DrawShape::Pen | DrawShape::Marker => {
            let mut out = vec![
                a.get("x").and_then(Value::as_i64).unwrap_or(0),
                a.get("y").and_then(Value::as_i64).unwrap_or(0),
            ];
            if let Some(Value::Array(moves)) = a.get("moves") {
                for m in moves {
                    if let Some(pair) = m.as_array() {
                        out.extend(pair.iter().filter_map(Value::as_i64));
                    }
                }
            }
            out
        }
    };
    let text = a
        .get("text")
        .or_else(|| a.get("label"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let element = a.get("el").and_then(Value::as_u64).map(|n| n as u32);
    let element_rect = a.get("element").and_then(|el| {
        let x = el.get("x")?.as_f64()?;
        let y = el.get("y")?.as_f64()?;
        let w = el.get("w")?.as_f64()?;
        let h = el.get("h")?.as_f64()?;
        Some([x, y, w, h])
    });
    Ok(DrawSpec {
        shape,
        nums,
        element,
        step: a.get("n").and_then(Value::as_i64),
        text,
        id: a.get("id").and_then(Value::as_str).map(str::to_string),
        color: a.get("color").and_then(Value::as_str).map(str::to_string),
        keep: a.get("keep").and_then(Value::as_bool).unwrap_or(false),
        icon: a.get("icon").and_then(Value::as_str).map(str::to_string),
        width: a.get("width").and_then(Value::as_i64),
        speed: a.get("speed").and_then(Value::as_i64),
        straight: a.get("straight").and_then(Value::as_bool).unwrap_or(false),
        element_rect,
    })
}

/// [`try_parse_draw`], `None` when the line is not a valid drawing.
pub fn parse_draw(line: &str, width: Option<i64>, height: Option<i64>, table: Option<&Elements>) -> Option<DrawSpec> {
    try_parse_draw(line, width, height, table).ok()
}

/// Where a drawing lands, in global points.
#[derive(Debug, Clone, PartialEq)]
pub struct DrawPlacement {
    /// Bounds of the shape (`[x, y, w, h]`).
    pub rect: [f64; 4],
    /// Line and arrow ends, stroke and ink points (absolute).
    pub points: Vec<(f64, f64)>,
    /// Where text, badges and cards attach.
    pub anchor: (f64, f64),
}

impl DrawPlacement {
    pub fn offset(&mut self, dx: f64, dy: f64) {
        self.rect[0] += dx;
        self.rect[1] += dy;
        for p in &mut self.points {
            p.0 += dx;
            p.1 += dy;
        }
        self.anchor.0 += dx;
        self.anchor.1 += dy;
    }
}

fn bounding(pts: &[(f64, f64)]) -> [f64; 4] {
    let Some(first) = pts.first() else {
        return [0.0; 4];
    };
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (first.0, first.1, first.0, first.1);
    for p in pts {
        min_x = min_x.min(p.0);
        min_y = min_y.min(p.1);
        max_x = max_x.max(p.0);
        max_y = max_y.max(p.1);
    }
    [min_x, min_y, max_x - min_x, max_y - min_y]
}

/// Where the segment from `p` to the centre `c` enters the rect `r`.
pub fn edge_point(r: [f64; 4], from: (f64, f64), center: (f64, f64)) -> (f64, f64) {
    let (dx, dy) = (from.0 - center.0, from.1 - center.1);
    if dx == 0.0 && dy == 0.0 {
        return center;
    }
    let tx = if dx == 0.0 {
        f64::INFINITY
    } else {
        (r[2] / 2.0) / dx.abs()
    };
    let ty = if dy == 0.0 {
        f64::INFINITY
    } else {
        (r[3] / 2.0) / dy.abs()
    };
    let t = tx.min(ty).min(1.0);
    (center.0 + dx * t, center.1 + dy * t)
}

/// An arrow that comes in from outside an element (up-left first, then the
/// other corners) and stops just short of its edge.
pub fn arrow_to_element(el: [f64; 4], bounds: Option<[f64; 4]>, reach: f64) -> ((f64, f64), (f64, f64)) {
    let c = (el[0] + el[2] / 2.0, el[1] + el[3] / 2.0);
    let mut start = (el[0] - reach, el[1] - reach * 0.6);
    for (dx, dy) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
        let x = if dx < 0.0 { el[0] } else { el[0] + el[2] } + dx * reach;
        let y = if dy < 0.0 { el[1] } else { el[1] + el[3] } + dy * reach * 0.6;
        let inside =
            bounds.map(|b| x >= b[0] + 12.0 && x <= b[0] + b[2] - 12.0 && y >= b[1] + 12.0 && y <= b[1] + b[3] - 12.0);
        if inside.unwrap_or(true) {
            start = (x, y);
            break;
        }
    }
    let end = edge_point([el[0] - 6.0, el[1] - 6.0, el[2] + 12.0, el[3] + 12.0], start, c);
    (start, end)
}

/// Control point of a curved arrow (quadratic), bending up the screen;
/// `None` when straight.
pub fn arrow_control(from: (f64, f64), to: (f64, f64), straight: bool) -> Option<(f64, f64)> {
    if straight {
        return None;
    }
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let d = (dx * dx + dy * dy).sqrt();
    if d <= 1.0 {
        return None;
    }
    let mut n = (-dy / d, dx / d);
    if n.1 > 0.0 || (n.1 == 0.0 && n.0 > 0.0) {
        n = (-n.0, -n.1);
    }
    let bend = (d * 0.2).min(80.0);
    Some(((from.0 + to.0) / 2.0 + n.0 * bend, (from.1 + to.1) / 2.0 + n.1 * bend))
}

/// Direction (radians) the arrow head points.
pub fn head_angle(from: (f64, f64), to: (f64, f64), control: Option<(f64, f64)>) -> f64 {
    let start = control.unwrap_or(from);
    (to.1 - start.1).atan2(to.0 - start.0)
}

/// The two back corners of an arrow head at `tip`.
pub fn head_corners(tip: (f64, f64), angle: f64, size: f64) -> ((f64, f64), (f64, f64)) {
    let spread = std::f64::consts::PI / 7.0;
    (
        (
            tip.0 - (angle - spread).cos() * size,
            tip.1 - (angle - spread).sin() * size,
        ),
        (
            tip.0 - (angle + spread).cos() * size,
            tip.1 - (angle + spread).sin() * size,
        ),
    )
}

/// Where `spec` lands in global points (`map`: the frame it was written for).
/// `element`: the element's frame (global points) for `#N` lines. `bounds`:
/// the display the drawing is on. `None`: no mapping (free answer card).
pub fn place(
    spec: &DrawSpec,
    map: Option<(&crate::plan::Mapping, [f64; 4])>,
    element: Option<[f64; 4]>,
) -> Option<DrawPlacement> {
    if let Some(el) = element {
        return place_on_element(spec, el);
    }
    let n = &spec.nums;
    if spec.shape == DrawShape::Answer && n.is_empty() {
        return None; // the client picks the place
    }
    let (m, _display) = map?;
    let g = |x: i64, y: i64| m.to_global(x, y).ok();
    let len = |dx: i64, dy: i64| -> (f64, f64) {
        let (sx, sy) = m.scale();
        (dx as f64 * sx, dy as f64 * sy)
    };
    let placement = match spec.shape {
        DrawShape::Box | DrawShape::Highlight | DrawShape::Ellipse | DrawShape::Erase => {
            if n.len() != 4 {
                return None;
            }
            let a = g(n[0], n[1])?;
            let s = len(n[2], n[3]);
            let half = len(1, 1);
            let r = [a.0 - half.0 / 2.0, a.1 - half.1 / 2.0, s.0, s.1];
            DrawPlacement {
                rect: r,
                points: Vec::new(),
                anchor: (r[0] + r[2] / 2.0, r[1] + r[3]),
            }
        }
        DrawShape::Circle => {
            if n.len() != 3 {
                return None;
            }
            let c = g(n[0], n[1])?;
            let (sx, _) = m.scale();
            let r = n[2] as f64 * sx;
            let rect = [c.0 - r, c.1 - r, 2.0 * r, 2.0 * r];
            DrawPlacement {
                rect,
                points: Vec::new(),
                anchor: (c.0, c.1 + r),
            }
        }
        DrawShape::Line | DrawShape::Arrow => {
            if n.len() != 4 {
                return None;
            }
            let a = g(n[0], n[1])?;
            let b = g(n[2], n[3])?;
            let pts = vec![a, b];
            DrawPlacement {
                rect: bounding(&pts),
                anchor: a,
                points: pts,
            }
        }
        DrawShape::Stroke => {
            if n.len() < 4 || n.len() % 2 != 0 {
                return None;
            }
            let mut pts = Vec::new();
            for pair in n.chunks(2) {
                pts.push(g(pair[0], pair[1])?);
            }
            DrawPlacement {
                rect: bounding(&pts),
                anchor: (0.0, 0.0),
                points: pts,
            }
        }
        DrawShape::Pen | DrawShape::Marker => {
            if n.len() < 4 || n.len() % 2 != 0 {
                return None;
            }
            let (mut x, mut y) = (n[0], n[1]);
            let mut pts = vec![g(x, y)?];
            for pair in n[2..].chunks(2) {
                x += pair[0];
                y += pair[1];
                pts.push(g(x, y)?);
            }
            DrawPlacement {
                rect: bounding(&pts),
                anchor: (0.0, 0.0),
                points: pts,
            }
        }
        DrawShape::Step | DrawShape::Label | DrawShape::Card | DrawShape::Text | DrawShape::Answer => {
            if n.len() != 2 {
                return None;
            }
            let p = g(n[0], n[1])?;
            DrawPlacement {
                rect: [p.0 - 13.0, p.1 - 13.0, 26.0, 26.0],
                points: Vec::new(),
                anchor: p,
            }
        }
    };
    let mut placement = placement;
    if placement.anchor == (0.0, 0.0) && !placement.rect.iter().all(|v| *v == 0.0) {
        placement.anchor = (
            placement.rect[0] + placement.rect[2],
            placement.rect[1] + placement.rect[3],
        );
    }
    Some(placement)
}

fn place_on_element(spec: &DrawSpec, el: [f64; 4]) -> Option<DrawPlacement> {
    let c = (el[0] + el[2] / 2.0, el[1] + el[3] / 2.0);
    let rect = |r: [f64; 4]| DrawPlacement {
        rect: r,
        points: Vec::new(),
        anchor: (r[0] + r[2] / 2.0, r[1] + r[3]),
    };
    Some(match spec.shape {
        DrawShape::Box | DrawShape::Highlight => rect([el[0] - 4.0, el[1] - 4.0, el[2] + 8.0, el[3] + 8.0]),
        DrawShape::Ellipse => rect([el[0] - 10.0, el[1] - 8.0, el[2] + 20.0, el[3] + 16.0]),
        DrawShape::Circle => {
            let r = (el[2] * el[2] + el[3] * el[3]).sqrt() / 2.0 + 4.0;
            rect([c.0 - r, c.1 - r, 2.0 * r, 2.0 * r])
        }
        DrawShape::Arrow => {
            let (a, b) = arrow_to_element(el, None, 90.0);
            let pts = vec![a, b];
            DrawPlacement {
                rect: bounding(&pts),
                points: pts,
                anchor: a,
            }
        }
        DrawShape::Step => {
            let p = (el[0] - 4.0, c.1);
            DrawPlacement {
                rect: [p.0 - 13.0, p.1 - 13.0, 26.0, 26.0],
                points: Vec::new(),
                anchor: p,
            }
        }
        DrawShape::Label => DrawPlacement {
            rect: el,
            points: Vec::new(),
            anchor: (c.0, el[1] + el[3] + 6.0),
        },
        DrawShape::Card | DrawShape::Answer => DrawPlacement {
            rect: el,
            points: Vec::new(),
            anchor: (el[0] + el[2] + 12.0, el[1]),
        },
        _ => return None,
    })
}

/// Keep a `size` box near `anchor` inside `bounds` (margin 16, top inset
/// 40): to the right of the anchor, else left, else below; then clamped.
/// `anchor`: the target rect (its origin is used as a point when zero-sized).
pub fn place_card(
    size: (f64, f64),
    anchor: Option<[f64; 4]>,
    bounds: [f64; 4],
    margin: f64,
    top_inset: f64,
) -> [f64; 4] {
    let area = [
        bounds[0] + margin,
        bounds[1] + top_inset,
        (bounds[2] - 2.0 * margin).max(1.0),
        (bounds[3] - top_inset - margin).max(1.0),
    ];
    let mut r = if let Some(a) = anchor {
        let right = [a[0] + a[2] + 14.0, a[1], size.0, size.1];
        let left = [a[0] - 14.0 - size.0, a[1], size.0, size.1];
        let below = [a[0], a[1] + a[3] + 14.0, size.0, size.1];
        let fits = |c: [f64; 4]| {
            c[0] >= area[0] && c[0] + c[2] <= area[0] + area[2] && c[1] >= area[1] && c[1] <= area[1] + area[3]
        };
        if fits(right) {
            right
        } else if fits(left) {
            left
        } else if fits(below) {
            below
        } else {
            right
        }
    } else {
        // No target: the top-right corner of the display.
        [area[0] + area[2] - size.0, area[1], size.0, size.1]
    };
    r[0] = r[0].clamp(area[0], (area[0] + area[2] - size.0).max(area[0]));
    r[1] = r[1].clamp(area[1], (area[1] + area[3] - size.1).max(area[1]));
    r
}

/// A card's or answer's estimated size `(w, h)` for placement and hit testing.
pub fn card_size(spec: &DrawSpec) -> (f64, f64) {
    let text = spec.text.as_deref().unwrap_or("");
    let width = if spec.shape == DrawShape::Answer { 380.0 } else { 260.0 };
    let inner = width - 36.0;
    let char_w = 7.0;
    let mut lines = 0.0;
    for raw in text.lines() {
        let n = raw.chars().count() as f64;
        lines += (n * char_w / inner).ceil().max(1.0);
    }
    if spec.shape == DrawShape::Answer {
        let h = (lines * 19.0 + 50.0 + 8.0).clamp(120.0, 420.0);
        (width, h)
    } else {
        let h = lines * 17.0 + 22.0 + 24.0;
        (width, h.max(60.0))
    }
}

/// The bounds of the display holding `p` (else the first display).
pub fn display_bounds_for(p: (f64, f64), displays: &[[f64; 4]], fallback: [f64; 4]) -> [f64; 4] {
    for d in displays {
        if p.0 >= d[0] && p.0 < d[0] + d[2] && p.1 >= d[1] && p.1 < d[1] + d[3] {
            return *d;
        }
    }
    displays.first().copied().unwrap_or(fallback)
}

/// Place a card or answer card inside `bounds`: its `place.rect` becomes the
/// card's box and its `anchor` stays where the card attaches.
pub fn place_card_spec(mut place: DrawPlacement, spec: &DrawSpec, bounds: [f64; 4], free: bool) -> DrawPlacement {
    let size = card_size(spec);
    let near = if free {
        None
    } else if spec.shape == DrawShape::Answer && spec.element.is_none() && spec.nums.len() == 2 {
        // `answer X Y "..."`: the point anchor.
        Some([place.anchor.0, place.anchor.1, 0.0, 0.0])
    } else if spec.element.is_some() {
        Some(place.rect)
    } else {
        Some([place.anchor.0, place.anchor.1, 0.0, 0.0])
    };
    let (margin, top) = if spec.shape == DrawShape::Answer {
        (16.0, 40.0)
    } else {
        (8.0, 8.0)
    };
    let rect = place_card(size, near, bounds, margin, top);
    place.rect = rect;
    place
}

/// Place a whole drawing, including `map` for `#N` lines that carry an
/// element rect (its own table frame) and for coordinate lines.
pub fn place_spec(spec: &DrawSpec, map: Option<&crate::plan::Mapping>) -> Option<DrawPlacement> {
    let element = spec.element_rect.and_then(|r| {
        map.map(|m| {
            let (sx, sy) = m.scale();
            let (x, y) = m.edge_to_global(r[0], r[1]);
            [x, y, r[2] * sx, r[3] * sy]
        })
    });
    place(spec, map.map(|m| (m, [0.0; 4])), element)
}

/// Colours by name or `#RRGGBB[AA]`, as sRGB `(r, g, b, a)` in 0..1.
pub fn color_rgba(s: Option<&str>) -> Option<(f32, f32, f32, f32)> {
    let s = s?.to_ascii_lowercase();
    color_named_or_hex(&s)
}

fn color_named_or_hex(s: &str) -> Option<(f32, f32, f32, f32)> {
    match s {
        "red" => Some((1.0, 0.231, 0.188, 1.0)),
        "orange" => Some((1.0, 0.584, 0.0, 1.0)),
        "yellow" => Some((1.0, 0.8, 0.0, 1.0)),
        "green" => Some((0.204, 0.78, 0.349, 1.0)),
        "mint" => Some((0.0, 0.78, 0.745, 1.0)),
        "teal" => Some((0.188, 0.69, 0.78, 1.0)),
        "cyan" => Some((0.196, 0.678, 0.902, 1.0)),
        "blue" => Some((0.0, 0.478, 1.0, 1.0)),
        "indigo" => Some((0.345, 0.337, 0.839, 1.0)),
        "purple" => Some((0.686, 0.322, 0.871, 1.0)),
        "pink" => Some((1.0, 0.176, 0.333, 1.0)),
        "brown" => Some((0.635, 0.518, 0.369, 1.0)),
        "gray" => Some((0.557, 0.557, 0.576, 1.0)),
        "white" => Some((1.0, 1.0, 1.0, 1.0)),
        "black" => Some((0.0, 0.0, 0.0, 1.0)),
        _ => {
            let hex = s.strip_prefix('#')?;
            if hex.len() != 6 && hex.len() != 8 {
                return None;
            }
            let v = u32::from_str_radix(hex, 16).ok()?;
            if hex.len() == 6 {
                Some((
                    ((v >> 16) & 0xFF) as f32 / 255.0,
                    ((v >> 8) & 0xFF) as f32 / 255.0,
                    (v & 0xFF) as f32 / 255.0,
                    1.0,
                ))
            } else {
                Some((
                    ((v >> 24) & 0xFF) as f32 / 255.0,
                    ((v >> 16) & 0xFF) as f32 / 255.0,
                    ((v >> 8) & 0xFF) as f32 / 255.0,
                    ((v & 0xFF).max(parser::MIN_ALPHA as u32) as f32) / 255.0,
                ))
            }
        }
    }
}

/// Every drawing on screen, with the client limits (at most 24 on screen and
/// 8 kept; the oldest non-kept one is evicted first).
#[derive(Debug, Clone, PartialEq)]
pub struct DrawItem {
    pub id: String,
    pub spec: DrawSpec,
    pub place: DrawPlacement,
    pub start: f64,
    /// When it starts fading; `f64::INFINITY` when kept.
    pub until: f64,
    /// Draw-on time (ink: its pace; shapes: a short stroke-in).
    pub draw_time: f64,
    pub window: Option<u32>,
    pub on_element: bool,
}

impl DrawItem {
    pub const FADE_IN: f64 = 0.15;
    pub const FADE_OUT: f64 = 0.8;

    pub fn new(id: String, spec: DrawSpec, place: DrawPlacement, start: f64, life: f64, draw_time: f64) -> DrawItem {
        let on_element = spec.element.is_some();
        let until = if spec.keep || spec.shape == DrawShape::Answer {
            f64::INFINITY
        } else {
            start + draw_time + life
        };
        DrawItem {
            id,
            spec,
            place,
            start,
            until,
            draw_time,
            window: None,
            on_element,
        }
    }
    pub fn name(&self) -> Option<&str> {
        self.spec.name()
    }
    pub fn keep(&self) -> bool {
        self.until.is_infinite()
    }
    pub fn is_card(&self) -> bool {
        matches!(self.spec.shape, DrawShape::Card | DrawShape::Answer)
    }
    /// 0..1: fades in, holds, fades out over its last 0.8 s.
    pub fn opacity(&self, t: f64) -> f64 {
        let in_k = ((t - self.start) / Self::FADE_IN).clamp(0.0, 1.0);
        let out_k = if self.until.is_infinite() {
            1.0
        } else {
            ((self.until + Self::FADE_OUT - t) / Self::FADE_OUT).clamp(0.0, 1.0)
        };
        in_k * out_k
    }
    /// 0..1 of the stroke drawn so far (ease-out; ink is linear).
    pub fn progress(&self, t: f64) -> f64 {
        if self.draw_time <= 0.0 {
            return 1.0;
        }
        let u = ((t - self.start) / self.draw_time).clamp(0.0, 1.0);
        if self.spec.shape.is_ink() || self.spec.shape == DrawShape::Stroke {
            u
        } else {
            1.0 - (1.0 - u).powi(3)
        }
    }
    pub fn gone(&self, t: f64) -> bool {
        t > self.until + Self::FADE_OUT
    }
    pub fn color(&self) -> Option<(f32, f32, f32, f32)> {
        color_rgba(self.spec.color.as_deref())
    }
    pub fn line_width(&self) -> f32 {
        if let Some(w) = self.spec.width {
            return w as f32;
        }
        match self.spec.shape {
            DrawShape::Marker => 16.0,
            DrawShape::Arrow | DrawShape::Stroke | DrawShape::Pen => 3.5,
            _ => 3.0,
        }
    }
}

/// Limits of the board.
pub const MAX_ON_SCREEN: usize = 24;
pub const MAX_KEPT: usize = 8;
pub const LIFE_SECONDS: f64 = 6.0;
pub const FADE_MS: u64 = 8000;

/// The board and a user's draw event for the brain (`draw.event`).
#[derive(Debug, Clone, PartialEq)]
pub struct DrawEvent {
    pub kind: String,
    pub ids: Vec<String>,
    pub by_user: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct DrawBoard {
    pub items: Vec<DrawItem>,
    pub max_on_screen: usize,
    pub max_kept: usize,
    next_id: u64,
}

impl DrawBoard {
    pub fn new() -> DrawBoard {
        DrawBoard {
            items: Vec::new(),
            max_on_screen: MAX_ON_SCREEN,
            max_kept: MAX_KEPT,
            next_id: 0,
        }
    }
    pub fn kept(&self) -> usize {
        self.items.iter().filter(|i| i.keep()).count()
    }
    /// Add (or replace the drawing with the same `@id`). Returns the ids of
    /// drawings it pushed out; an error naming `draw_limit` when over a limit.
    pub fn add(&mut self, mut item: DrawItem) -> Result<Vec<String>, String> {
        if item.id.is_empty() {
            self.next_id += 1;
            item.id = format!("d{}", self.next_id);
        }
        if let Some(name) = item.name().map(str::to_string)
            && let Some(i) = self.items.iter().position(|it| it.name() == Some(name.as_str()))
        {
            let was_kept = self.items[i].keep();
            if item.keep() && !was_kept && self.kept() >= self.max_kept {
                return Err(format!(
                    "draw_limit: at most {} kept drawings; erase some first",
                    self.max_kept
                ));
            }
            self.items[i] = item;
            return Ok(Vec::new());
        }
        if item.keep() && self.kept() >= self.max_kept {
            return Err(format!(
                "draw_limit: at most {} kept drawings; erase some first",
                self.max_kept
            ));
        }
        let mut evicted = Vec::new();
        while self.items.len() >= self.max_on_screen {
            let Some(i) = self.items.iter().position(|it| !it.keep()) else {
                return Err(format!(
                    "draw_limit: {} drawings on screen; clear first",
                    self.max_on_screen
                ));
            };
            evicted.push(self.items.remove(i).id);
        }
        self.items.push(item);
        Ok(evicted)
    }
    pub fn erase(&mut self, name: &str) -> Option<DrawItem> {
        let i = self.items.iter().position(|it| it.name() == Some(name))?;
        Some(self.items.remove(i))
    }
    /// The eraser: every drawing whose bounds touch `rect`.
    pub fn erase_touching(&mut self, rect: [f64; 4]) -> Vec<DrawItem> {
        let touch = |r: [f64; 4]| {
            r[0] - 2.0 <= rect[0] + rect[2]
                && rect[0] <= r[0] + r[2] + 2.0
                && r[1] - 2.0 <= rect[1] + rect[3]
                && rect[1] <= r[1] + r[3] + 2.0
        };
        let hit: Vec<String> = self
            .items
            .iter()
            .filter(|it| {
                touch(it.place.rect)
                    || (it.place.anchor.0 >= rect[0]
                        && it.place.anchor.0 <= rect[0] + rect[2]
                        && it.place.anchor.1 >= rect[1]
                        && it.place.anchor.1 <= rect[1] + rect[3])
            })
            .map(|it| it.id.clone())
            .collect();
        let mut gone = Vec::new();
        self.items.retain(|it| {
            if hit.contains(&it.id) {
                gone.push(it.clone());
                false
            } else {
                true
            }
        });
        gone
    }
    pub fn dismiss(&mut self, id: &str) -> Option<DrawItem> {
        let i = self.items.iter().position(|it| it.id == id)?;
        Some(self.items.remove(i))
    }
    /// Clear all; returns the number removed and the named ones.
    pub fn clear(&mut self) -> (usize, Vec<String>) {
        let n = self.items.len();
        let names = self
            .items
            .iter()
            .filter_map(|it| it.name().map(str::to_string))
            .collect();
        self.items.clear();
        (n, names)
    }
    pub fn expire(&mut self, t: f64) {
        self.items.retain(|it| !it.gone(t));
    }
    pub fn move_window(&mut self, window: u32, dx: f64, dy: f64) -> Vec<String> {
        let mut moved = Vec::new();
        for it in &mut self.items {
            if it.window == Some(window) && !it.on_element {
                it.place.offset(dx, dy);
                moved.push(it.id.clone());
            }
        }
        moved
    }
    pub fn drop_window(&mut self, window: u32) -> Vec<DrawItem> {
        let mut gone = Vec::new();
        self.items.retain(|it| {
            if it.window == Some(window) {
                gone.push(it.clone());
                false
            } else {
                true
            }
        });
        gone
    }
    pub fn set_place(&mut self, id: &str, place: DrawPlacement) {
        if let Some(it) = self.items.iter_mut().find(|it| it.id == id) {
            it.place = place;
        }
    }
    /// The topmost non-card drawing at `p` (its outline band, label, badge or
    /// close button), or a card at `p`.
    pub fn hit(&self, p: (f64, f64), t: f64) -> Option<&DrawItem> {
        for it in self.items.iter().rev() {
            if it.opacity(t) <= 0.3 {
                continue;
            }
            if it.is_card() {
                if p.0 >= it.place.rect[0]
                    && p.0 <= it.place.rect[0] + it.place.rect[2]
                    && p.1 >= it.place.rect[1]
                    && p.1 <= it.place.rect[1] + it.place.rect[3]
                {
                    return Some(it);
                }
                continue;
            }
            if self
                .solids(it)
                .iter()
                .any(|r| p.0 >= r[0] && p.0 <= r[0] + r[2] && p.1 >= r[1] && p.1 <= r[1] + r[3])
            {
                return Some(it);
            }
            if near_path(it, p) {
                return Some(it);
            }
        }
        None
    }
    fn solids(&self, it: &DrawItem) -> Vec<[f64; 4]> {
        let a = it.place.anchor;
        match it.spec.shape {
            DrawShape::Step => {
                let mut out = vec![[a.0 - 13.0, a.1 - 13.0, 26.0, 26.0]];
                if let Some(l) = &it.spec.text
                    && !l.is_empty()
                {
                    let w = label_width(l);
                    out.push([a.0 + 18.0, a.1 - 14.0, w, 28.0]);
                }
                out
            }
            DrawShape::Label => {
                let w = label_width(it.spec.text.as_deref().unwrap_or(""));
                vec![[a.0 - w / 2.0, a.1, w, 28.0]]
            }
            DrawShape::Text => {
                let w = label_width(it.spec.text.as_deref().unwrap_or("")) + 18.0;
                vec![[a.0, a.1 - 12.0, w, 24.0]]
            }
            _ => {
                if let Some(l) = &it.spec.text
                    && !l.is_empty()
                {
                    let w = label_width(l);
                    vec![[a.0 - w / 2.0, a.1, w, 24.0]]
                } else {
                    Vec::new()
                }
            }
        }
    }
}

fn label_width(text: &str) -> f64 {
    (text.chars().count() as f64 * 7.5 + 34.0).min(300.0)
}

/// Is `p` within 8 points of a drawing's outline or path?
fn near_path(it: &DrawItem, p: (f64, f64)) -> bool {
    let band = f64::from((it.line_width() + 8.0).max(12.0) / 2.0);
    let near = |a: (f64, f64), b: (f64, f64)| -> bool {
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len2 = dx * dx + dy * dy;
        let t = if len2 <= 1e-9 {
            0.0
        } else {
            (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0.0, 1.0)
        };
        let q = (a.0 + dx * t, a.1 + dy * t);
        ((p.0 - q.0).powi(2) + (p.1 - q.1).powi(2)).sqrt() <= band
    };
    match it.spec.shape {
        DrawShape::Box | DrawShape::Highlight | DrawShape::Erase => {
            let [x, y, w, h] = it.place.rect;
            let corners = [(x, y), (x + w, y), (x + w, y + h), (x, y + h)];
            (0..4).any(|i| near(corners[i], corners[(i + 1) % 4]))
        }
        DrawShape::Circle | DrawShape::Ellipse => {
            let [x, y, w, h] = it.place.rect;
            let (cx, cy, rx, ry) = (x + w / 2.0, y + h / 2.0, (w / 2.0).max(1.0), (h / 2.0).max(1.0));
            let d = (((p.0 - cx) / rx).powi(2) + ((p.1 - cy) / ry).powi(2)).sqrt();
            let scale = ((rx + ry) / 2.0).max(1.0);
            (d * scale - scale).abs() <= band
        }
        DrawShape::Line | DrawShape::Arrow => {
            let pts = &it.place.points;
            if pts.len() >= 2 {
                let (a, b) = (pts[0], *pts.last().unwrap());
                if let Some(c) = arrow_control(a, b, it.spec.straight || it.spec.shape == DrawShape::Line) {
                    let mut prev = a;
                    for i in 1..=12 {
                        let u = i as f64 / 12.0;
                        let q = (
                            (1.0 - u) * (1.0 - u) * a.0 + 2.0 * (1.0 - u) * u * c.0 + u * u * b.0,
                            (1.0 - u) * (1.0 - u) * a.1 + 2.0 * (1.0 - u) * u * c.1 + u * u * b.1,
                        );
                        if near(prev, q) {
                            return true;
                        }
                        prev = q;
                    }
                    false
                } else {
                    near(a, b)
                }
            } else {
                false
            }
        }
        DrawShape::Stroke | DrawShape::Pen | DrawShape::Marker => it.place.points.windows(2).any(|w| near(w[0], w[1])),
        _ => false,
    }
}

/// True when `place` (and its shape) would cover part of a password field.
/// `fields`: the secure fields' global rects (frames only; values are never
/// read).
pub fn covers_secure_field(place: &DrawPlacement, shape: DrawShape, fields: &[[f64; 4]]) -> bool {
    if fields.is_empty() {
        return false;
    }
    let r = match shape {
        DrawShape::Step | DrawShape::Label | DrawShape::Text | DrawShape::Card | DrawShape::Answer => {
            let a = place.anchor;
            let badge = [a.0 - 14.0, a.1 - 14.0, 28.0, 28.0];
            let [x, y, w, h] = place.rect;
            [
                x.min(badge[0]),
                y.min(badge[1]),
                (x + w).max(badge[0] + 28.0) - x.min(badge[0]),
                (y + h).max(badge[1] + 28.0) - y.min(badge[1]),
            ]
        }
        _ => {
            let [x, y, w, h] = place.rect;
            [x - 4.0, y - 4.0, w + 8.0, h + 8.0]
        }
    };
    fields
        .iter()
        .any(|f| r[0] < f[0] + f[2] && f[0] < r[0] + r[2] && r[1] < f[1] + f[3] && f[1] < r[1] + r[3])
}

/// The pace (seconds) ink takes to draw: 0.2 to 6 s by length / speed.
pub fn polyline_duration(points: &[(f64, f64)], speed: f64) -> f64 {
    let mut len = 0.0;
    for w in points.windows(2) {
        len += ((w[1].0 - w[0].0).powi(2) + (w[1].1 - w[0].1).powi(2)).sqrt();
    }
    (len / speed.max(1.0)).clamp(0.2, 6.0)
}

/// The default ink speed for a shape (points per second).
pub fn ink_speed(spec: &DrawSpec) -> f64 {
    spec.speed.map(|s| s as f64).unwrap_or(match spec.shape {
        DrawShape::Marker => 900.0,
        DrawShape::Stroke => 1400.0,
        _ => 700.0,
    })
}

/// Plain words for the history list ("Drew a box \"Save\"").
pub fn words(spec: &DrawSpec) -> String {
    let what = match spec.shape {
        DrawShape::Box | DrawShape::Highlight => "Highlighted",
        DrawShape::Circle | DrawShape::Ellipse => "Circled",
        DrawShape::Line => "Drew a line",
        DrawShape::Arrow => "Drew an arrow",
        DrawShape::Stroke | DrawShape::Pen => "Drew",
        DrawShape::Marker => "Marked",
        DrawShape::Step => return format!("Showed step {}", spec.step.unwrap_or(1)),
        DrawShape::Label | DrawShape::Text => "Labelled",
        DrawShape::Card => "Showed a note",
        DrawShape::Erase => return "Erased a drawing".into(),
        DrawShape::Answer => return "Answered".into(),
    };
    match &spec.text {
        Some(t) if !t.is_empty() && spec.shape != DrawShape::Card => {
            let short: String = t.chars().take(40).collect();
            format!("{what} \"{short}\"")
        }
        _ => what.into(),
    }
}

/// The markdown blocks of an answer card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnswerBlock {
    Heading { level: usize, text: String },
    Paragraph(String),
    Bullet(String),
    Numbered { n: i64, text: String },
    Code(String),
    Rule,
}

/// Parse the answer card's markdown subset.
pub fn parse_answer(text: &str) -> Vec<AnswerBlock> {
    let mut out = Vec::new();
    let mut para: Vec<String> = Vec::new();
    let mut code: Option<Vec<String>> = None;
    let flush = |para: &mut Vec<String>, out: &mut Vec<AnswerBlock>| {
        if !para.is_empty() {
            out.push(AnswerBlock::Paragraph(para.join(" ")));
            para.clear();
        }
    };
    let normalized = text.replace("\r\n", "\n");
    for raw in normalized.split('\n') {
        let line = raw.trim();
        if line.starts_with("```") {
            match &mut code {
                Some(c) => {
                    out.push(AnswerBlock::Code(c.join("\n")));
                    code = None;
                }
                None => {
                    flush(&mut para, &mut out);
                    code = Some(Vec::new());
                }
            }
            continue;
        }
        if let Some(c) = &mut code {
            c.push(raw.to_string());
            continue;
        }
        if line.is_empty() {
            flush(&mut para, &mut out);
            continue;
        }
        if let Some((level, rest)) = heading(line) {
            flush(&mut para, &mut out);
            out.push(AnswerBlock::Heading {
                level,
                text: rest.to_string(),
            });
        } else if line == "---" || line == "***" {
            flush(&mut para, &mut out);
            out.push(AnswerBlock::Rule);
        } else if let Some(rest) = bullet(line) {
            flush(&mut para, &mut out);
            out.push(AnswerBlock::Bullet(rest.to_string()));
        } else if let Some((n, rest)) = numbered(line) {
            flush(&mut para, &mut out);
            out.push(AnswerBlock::Numbered {
                n,
                text: rest.to_string(),
            });
        } else {
            para.push(line.to_string());
        }
    }
    if let Some(c) = code {
        out.push(AnswerBlock::Code(c.join("\n")));
    }
    flush(&mut para, &mut out);
    out
}

fn heading(line: &str) -> Option<(usize, &str)> {
    let hashes = line.chars().take_while(|c| *c == '#').count();
    if (1..=3).contains(&hashes) && line[hashes..].starts_with(char::is_whitespace) {
        Some((hashes, line[hashes..].trim_start()))
    } else {
        None
    }
}

fn bullet(line: &str) -> Option<&str> {
    let mut chars = line.chars();
    let first = chars.next()?;
    if matches!(first, '-' | '*' | '•') && chars.next().is_some_and(char::is_whitespace) {
        Some(line[first.len_utf8()..].trim_start())
    } else {
        None
    }
}

fn numbered(line: &str) -> Option<(i64, &str)> {
    let digits: String = line.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() || digits.len() > 3 {
        return None;
    }
    let rest = &line[digits.len()..];
    let mut r = rest.chars();
    if matches!(r.next(), Some('.' | ')')) && r.next().is_some_and(char::is_whitespace) {
        Some((digits.parse().ok()?, rest[1..].trim_start()))
    } else {
        None
    }
}

/// The board's kept-id set is used by the UI status line.
pub fn kept_names(board: &DrawBoard) -> BTreeSet<String> {
    board
        .items
        .iter()
        .filter_map(|i| i.name().map(str::to_string))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::Mapping;

    fn map() -> Mapping {
        Mapping {
            region: [100.0, 50.0, 640.0, 400.0],
            frame: [1280, 800],
        }
    }

    #[test]
    fn a_hand_placed_box_lands_where_the_frame_maps() {
        let spec = parse_draw(
            "box 100 100 200 100 \"Save\" @b color=red keep",
            Some(1280),
            Some(800),
            None,
        )
        .unwrap();
        assert_eq!(spec.shape, DrawShape::Box);
        assert_eq!(spec.nums, [100, 100, 200, 100]);
        assert_eq!(spec.text.as_deref(), Some("Save"));
        assert_eq!(spec.id.as_deref(), Some("b"));
        assert_eq!(spec.color.as_deref(), Some("red"));
        assert!(spec.keep);
        let p = place_spec(&spec, Some(&map())).unwrap();
        // x: 100 + 100.5 * 0.5 = 150.25, y: 50 + 100.5 * 0.5 = 100.25; w=100, h=50
        assert!((p.rect[0] - 150.0).abs() < 0.3, "{:?}", p.rect);
        assert!((p.rect[2] - 100.0).abs() < 0.3, "{:?}", p.rect);
        assert!((p.rect[3] - 50.0).abs() < 0.3, "{:?}", p.rect);
        assert_eq!(color_rgba(Some("red")), Some((1.0, 0.231, 0.188, 1.0)));
        assert_eq!(color_rgba(Some("#ff000080")).unwrap().3, 128.0 / 255.0);
        assert_eq!(
            color_rgba(Some("#ff000010")).unwrap().3,
            parser::MIN_ALPHA as f32 / 255.0
        );
        assert!(color_rgba(Some("chartreuse")).is_none());
    }

    #[test]
    fn every_shape_parses_like_the_brain_and_ink_walks_its_moves() {
        for (line, shape) in [
            ("highlight 1 1 5 5", DrawShape::Highlight),
            ("ellipse 10 10 30 20", DrawShape::Ellipse),
            ("circle 64 48 12 \"here\"", DrawShape::Circle),
            ("line 0 0 50 50 width=6", DrawShape::Line),
            ("arrow 10 80 40 18 \"Go\" straight", DrawShape::Arrow),
            ("stroke 1 1 20 20 40 5 speed=slow", DrawShape::Stroke),
            ("step 2 40 40 \"Then this\"", DrawShape::Step),
            ("label 30 30 \"Here\" icon=star.fill", DrawShape::Label),
            ("card 30 30 \"Line one\\nLine two\"", DrawShape::Card),
            ("text 10 10 \"hi\" blue", DrawShape::Text),
            ("pen 10 10 20 0 0 20 speed=fast width=3", DrawShape::Pen),
            ("highlighter 5 5 40 0", DrawShape::Marker),
            ("erase @s", DrawShape::Erase),
            ("answer \"## Steps\\n1. Open\\n2. Click\"", DrawShape::Answer),
            ("ink box 1 1 5 5", DrawShape::Box),
        ] {
            let spec = parse_draw(line, None, None, None).unwrap_or_else(|| panic!("{line}"));
            assert_eq!(spec.shape, shape, "{line}");
        }
        let pen = parse_draw("pen 10 10 20 0 0 20 speed=fast width=3", None, None, None).unwrap();
        assert_eq!(pen.nums, [10, 10, 20, 0, 0, 20]);
        assert_eq!(pen.speed, Some(1600));
        let p = place_spec(&pen, Some(&map())).unwrap();
        // (10,10) -> (10.5,20.5), +20 x -> (20.5, ...), +0 x then +20 y.
        assert_eq!(p.points.len(), 3);
        assert!((p.points[2].1 - p.points[0].1).abs() - 10.0 < 0.4, "{:?}", p.points);
        // A drawing is never an acting line; prose and acting lines are not drawings.
        assert!(
            parse_draw("box 8 8 5 5", Some(10), Some(10), None).is_none(),
            "outside the frame"
        );
        assert!(parse_draw("click 1 2", None, None, None).is_none());
        assert!(parse_draw("Box it up", None, None, None).is_none());
        assert!(parse_draw(r#"label 5 5 "Enter your password""#, None, None, None).is_none());
        assert!(parse_draw(r#"box 1 1 5 5 "x" icon=apple.logo"#, None, None, None).is_none());
    }

    #[test]
    fn element_lines_use_the_tables_rect_and_follow_the_element() {
        let mut items = std::collections::BTreeMap::new();
        items.insert(
            2,
            serde_json::json!({"role":"AXButton","title":"Save","x":640,"y":200,"w":80,"h":30}),
        );
        let table = Elements {
            table: serde_json::json!("t1"),
            items,
        };
        let spec = parse_draw(r#"box #2 "Save" @go"#, Some(1280), Some(800), Some(&table)).unwrap();
        assert_eq!(spec.element, Some(2));
        assert_eq!(spec.element_rect, Some([640.0, 200.0, 80.0, 30.0]));
        let p = place_spec(&spec, Some(&map())).unwrap();
        // edge_to_global: x = 100 + 640 * 0.5 = 420; w = 80 * 0.5 = 40; inset by 4.
        assert!(
            (p.rect[0] - 416.0).abs() < 0.01 && (p.rect[1] - 146.0).abs() < 0.01,
            "{:?}",
            p.rect
        );
        assert!((p.rect[2] - 48.0).abs() < 0.01, "{:?}", p.rect);
        // Without a table, the element line is refused.
        assert!(parse_draw(r#"box #2 "Save""#, Some(1280), Some(800), None).is_none());
        // Arrows to an element come in from its up-left and stop short.
        let (a, b) = arrow_to_element([400.0, 300.0, 80.0, 40.0], Some([0.0, 0.0, 1280.0, 800.0]), 90.0);
        assert!(a.0 < 400.0 && a.1 < 300.0, "comes in from up-left: {a:?}");
        assert!(
            b.0 < 400.0 && b.0 > 390.0 && b.1 < 300.0 && b.1 > 290.0,
            "stops 6 pt short of the edge: {b:?}"
        );
        let (a, _) = arrow_to_element([100.0, 100.0, 80.0, 40.0], Some([0.0, 0.0, 1280.0, 800.0]), 90.0);
        assert!(a.0 > 180.0, "up-left would leave the display, so another corner: {a:?}");
    }

    #[test]
    fn the_board_limits_replaces_erases_expires_and_hits() {
        let spec = parse_draw(r#"box 10 10 50 50 "Here""#, None, None, None).unwrap();
        let mut board = DrawBoard::new();
        board.max_on_screen = 3;
        board.max_kept = 2;
        let item = |spec: DrawSpec, start: f64| {
            let p = place_spec(&spec, Some(&map())).unwrap();
            DrawItem::new(String::new(), spec, p, start, LIFE_SECONDS, 0.45)
        };
        let named = |id: &str, keep: bool| {
            let mut s = spec.clone();
            s.id = Some(id.into());
            s.keep = keep;
            s
        };
        assert!(board.add(item(named("a", false), 0.0)).unwrap().is_empty());
        board.add(item(named("k", true), 0.0)).unwrap();
        board.add(item(named("k2", true), 0.0)).unwrap();
        let err = board.add(item(named("k3", true), 0.0)).unwrap_err();
        assert!(err.starts_with("draw_limit:"), "{err}");
        // Replacing the same @id keeps one copy and does not count as new.
        let mut again = named("a", false);
        again.text = Some("Again".into());
        assert!(board.add(item(again, 0.0)).unwrap().is_empty());
        assert_eq!(board.items.iter().filter(|i| i.name() == Some("a")).count(), 1);
        assert_eq!(board.items.len(), 3);
        // A new drawing on a full screen evicts the oldest non-kept one.
        let evicted = board.add(item(named("b", false), 0.0)).unwrap();
        assert_eq!(evicted.len(), 1);
        assert_eq!(board.items.len(), 3);
        // Hit test: the outline band, not the hollow inside of a box.
        let placed = place_spec(&spec, Some(&map())).unwrap();
        let r = placed.rect;
        assert_eq!(
            board.hit((r[0] + 0.5, r[1] + 0.5), 3.0).map(|i| i.spec.shape),
            Some(DrawShape::Box)
        );
        assert!(
            board.hit((r[0] + r[2] / 2.0, r[1] + r[3] / 2.0), 3.0).is_none(),
            "inside a box stays click-through"
        );
        // Erase by name and touching rect.
        assert!(board.erase("k").is_some());
        assert!(board.erase("nope").is_none());
        let gone = board.erase_touching([r[0] - 10.0, r[1] - 10.0, 100.0, 100.0]);
        assert_eq!(gone.len(), 2, "every drawing whose bounds touch the rect: {gone:?}");
        assert!(board.items.is_empty());
        // Expiry: fade out over 0.8 s after life, then gone; kept stays.
        board.add(item(named("t", false), 0.0)).unwrap();
        board.add(item(named("keep", true), 0.0)).unwrap();
        board.expire(0.45 + LIFE_SECONDS + 0.81);
        assert_eq!(board.items.len(), 1);
        assert_eq!(board.items[0].name(), Some("keep"));
        // Clear returns the named drawings.
        let (n, names) = board.clear();
        assert_eq!(n, 1);
        assert_eq!(names, vec!["keep".to_string()]);
    }

    #[test]
    fn password_fields_are_never_drawn_over() {
        let place = DrawPlacement {
            rect: [100.0, 100.0, 80.0, 30.0],
            points: Vec::new(),
            anchor: (140.0, 130.0),
        };
        let field = [110.0, 105.0, 60.0, 20.0];
        assert!(covers_secure_field(&place, DrawShape::Box, &[field]));
        assert!(!covers_secure_field(
            &place,
            DrawShape::Box,
            &[[500.0, 500.0, 60.0, 20.0]]
        ));
        assert!(!covers_secure_field(&place, DrawShape::Box, &[]));
        // A label anchored just outside the field still covers it within 14 pt.
        let label = DrawPlacement {
            rect: [0.0, 0.0, 0.0, 0.0],
            points: Vec::new(),
            anchor: (120.0, 95.0),
        };
        assert!(covers_secure_field(&label, DrawShape::Label, &[field]));
        assert!(covers_secure_field(&label, DrawShape::Text, &[field]));
    }

    #[test]
    fn answers_parse_their_markdown_blocks_and_words_are_plain() {
        let blocks = parse_answer("## Steps\n1. Open\n2. Click\n- note\n\n```\ncode\n```\n---\nend");
        assert_eq!(
            blocks,
            vec![
                AnswerBlock::Heading {
                    level: 2,
                    text: "Steps".into()
                },
                AnswerBlock::Numbered {
                    n: 1,
                    text: "Open".into()
                },
                AnswerBlock::Numbered {
                    n: 2,
                    text: "Click".into()
                },
                AnswerBlock::Bullet("note".into()),
                AnswerBlock::Code("code".into()),
                AnswerBlock::Rule,
                AnswerBlock::Paragraph("end".into()),
            ]
        );
        let spec = parse_draw(r#"box 1 1 5 5 "Save""#, None, None, None).unwrap();
        assert_eq!(words(&spec), "Highlighted \"Save\"");
        let spec = parse_draw("answer \"x\"", None, None, None).unwrap();
        assert_eq!(words(&spec), "Answered");
        assert_eq!(polyline_duration(&[(0.0, 0.0), (300.0, 400.0)], 700.0), 500.0 / 700.0);
        assert_eq!(polyline_duration(&[(0.0, 0.0), (1.0, 0.0)], 700.0), 0.2);
    }
}
