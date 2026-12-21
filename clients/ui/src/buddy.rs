//! The companion ("the Drop"): state, flight, pose and labels, ported from
//! the macOS app's `BuddyModel.swift` and `Flight.swift`. Pure math and state
//! only (no egui painting): unit-tested on any OS.

use crate::theme::{buddy as consts, palette};

pub const MAX_INK: usize = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BuddyState {
    Idle,
    Listening,
    Thinking,
    Working,
    Waiting,
    Paused,
    Error,
    Done,
}

impl BuddyState {
    /// From the brain's `computer.label.updated` label.
    pub fn from_label(label: &str) -> BuddyState {
        match label {
            "Listening" => BuddyState::Listening,
            "Thinking" => BuddyState::Thinking,
            "Working" => BuddyState::Working,
            "Paused" => BuddyState::Paused,
            "Waiting for you" => BuddyState::Waiting,
            _ => BuddyState::Idle,
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            BuddyState::Idle => "",
            BuddyState::Listening => "Listening",
            BuddyState::Thinking => "Thinking",
            BuddyState::Working => "Working",
            BuddyState::Waiting => "Waiting for you",
            BuddyState::Paused => "Paused",
            BuddyState::Error => "Error",
            BuddyState::Done => "Done",
        }
    }
}

/// A point in global screen coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Pt {
    pub x: f32,
    pub y: f32,
}

impl Pt {
    pub fn new(x: f32, y: f32) -> Self {
        Pt { x, y }
    }
}

/// A flight from S to T: a quadratic Bezier that arcs over the screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Flight {
    pub start: Pt,
    pub control: Pt,
    pub end: Pt,
    pub duration: f64,
    pub start_time: f64,
}

fn hypot(dx: f32, dy: f32) -> f32 {
    (dx * dx + dy * dy).sqrt()
}

impl Flight {
    pub fn plan(from: Pt, to: Pt, at: f64) -> Flight {
        let (dx, dy) = (to.x - from.x, to.y - from.y);
        let d = hypot(dx, dy).max(0.001);
        let mid = Pt::new((from.x + to.x) / 2.0, (from.y + to.y) / 2.0);
        let mut n = Pt::new(-dy / d, dx / d);
        if n.y > 0.0 || (n.y == 0.0 && n.x > 0.0) {
            n = Pt::new(-n.x, -n.y);
        }
        let lift = consts::arc_lift(d);
        let control = Pt::new(mid.x + n.x * lift, mid.y + n.y * lift);
        Flight {
            start: from,
            control,
            end: to,
            duration: consts::flight_duration(d),
            start_time: at,
        }
    }

    pub fn ease_in_out_cubic(u: f64) -> f64 {
        if u < 0.5 {
            4.0 * u * u * u
        } else {
            1.0 - (-2.0 * u + 2.0).powi(3) / 2.0
        }
    }

    pub fn progress(&self, time: f64) -> f64 {
        ((time - self.start_time) / self.duration).clamp(0.0, 1.0)
    }

    pub fn finished(&self, time: f64) -> bool {
        time >= self.start_time + self.duration
    }

    pub fn point(&self, e: f64) -> Pt {
        let (a, b, c) = ((1.0 - e) * (1.0 - e), 2.0 * (1.0 - e) * e, e * e);
        let (a, b, c) = (a as f32, b as f32, c as f32);
        Pt::new(
            a * self.start.x + b * self.control.x + c * self.end.x,
            a * self.start.y + b * self.control.y + c * self.end.y,
        )
    }

    pub fn tangent(&self, e: f64) -> Pt {
        let e = e as f32;
        Pt::new(
            2.0 * (1.0 - e) * (self.control.x - self.start.x) + 2.0 * e * (self.end.x - self.control.x),
            2.0 * (1.0 - e) * (self.control.y - self.start.y) + 2.0 * e * (self.end.y - self.control.y),
        )
    }

    /// Position, tilt (degrees) and scale of the Drop at `time`.
    pub fn pose(&self, time: f64) -> (Pt, f64, f64) {
        let u = self.progress(time);
        let e = Self::ease_in_out_cubic(u);
        let tan = self.tangent(e);
        let mut angle = (tan.y as f64).atan2(tan.x as f64).to_degrees() + 135.0;
        while angle > 180.0 {
            angle -= 360.0;
        }
        while angle < -180.0 {
            angle += 360.0;
        }
        let w = (std::f64::consts::PI * u).sin();
        let tilt = (angle * w).clamp(-consts::MAX_TILT, consts::MAX_TILT);
        (self.point(e), tilt, 1.0 + 0.12 * w)
    }

    /// Trail samples behind the Drop: (point, diameter, opacity), newest first.
    pub fn trail(&self, time: f64) -> Vec<(Pt, f32, f64)> {
        if self.finished(time) {
            return Vec::new();
        }
        let mut out = Vec::new();
        let n = consts::TRAIL_SAMPLES;
        for i in 1..=n {
            let t = time - i as f64 * consts::TRAIL_STEP;
            if t <= self.start_time {
                break;
            }
            let k = (i - 1) as f64 / (n - 1) as f64;
            out.push((
                self.point(Self::ease_in_out_cubic(self.progress(t))),
                (7.0 - 6.0 * k) as f32,
                0.45 * (1.0 - k),
            ));
        }
        out
    }
}

/// A polyline walked by length: ink pacing and the companion following the pen.
pub struct Polyline;

impl Polyline {
    pub fn length(pts: &[Pt]) -> f32 {
        pts.windows(2).map(|w| hypot(w[1].x - w[0].x, w[1].y - w[0].y)).sum()
    }

    /// The point `fraction` (0..1) of the way along.
    pub fn point(pts: &[Pt], fraction: f64) -> Option<Pt> {
        let first = *pts.first()?;
        let total = Self::length(pts);
        if total <= 0.0 {
            return Some(first);
        }
        let mut left = (fraction.clamp(0.0, 1.0) as f32) * total;
        for w in pts.windows(2) {
            let d = hypot(w[1].x - w[0].x, w[1].y - w[0].y);
            if left <= d {
                let k = if d == 0.0 { 0.0 } else { left / d };
                return Some(Pt::new(w[0].x + (w[1].x - w[0].x) * k, w[0].y + (w[1].y - w[0].y) * k));
            }
            left -= d;
        }
        pts.last().copied()
    }

    /// How long ink takes to draw at `speed` points per second (0.2-6 s).
    pub fn duration(pts: &[Pt], speed: f32) -> f64 {
        ((Self::length(pts) / speed.max(1.0)).clamp(0.2, 6.0)) as f64
    }
}

/// Catmull-Rom smoothing: one cubic segment per pair of points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CubicSegment {
    pub c1: Pt,
    pub c2: Pt,
    pub end: Pt,
}

pub struct Smooth;

impl Smooth {
    pub fn segments(pts: &[Pt]) -> Vec<CubicSegment> {
        if pts.len() < 2 {
            return Vec::new();
        }
        let mut out = Vec::new();
        for i in 0..pts.len() - 1 {
            let p0 = pts[i.saturating_sub(1)];
            let p1 = pts[i];
            let p2 = pts[i + 1];
            let p3 = pts[(i + 2).min(pts.len() - 1)];
            let c1 = Pt::new(p1.x + (p2.x - p0.x) / 6.0, p1.y + (p2.y - p0.y) / 6.0);
            let c2 = Pt::new(p2.x - (p3.x - p1.x) / 6.0, p2.y - (p3.y - p1.y) / 6.0);
            out.push(CubicSegment { c1, c2, end: p2 });
        }
        out
    }

    /// Evaluate the polyline at `u` in 0..1 (by segment, like a pen at a pace).
    pub fn point(pts: &[Pt], u: f64) -> Option<Pt> {
        if pts.is_empty() {
            return None;
        }
        if pts.len() == 1 {
            return Some(pts[0]);
        }
        let total = Polyline::length(pts);
        if total <= 0.0 {
            return Some(pts[0]);
        }
        let mut left = (u.clamp(0.0, 1.0) as f32) * total;
        for (i, w) in pts.windows(2).enumerate() {
            let d = hypot(w[1].x - w[0].x, w[1].y - w[0].y);
            if left <= d || i == pts.len() - 2 {
                let k = if d == 0.0 { 0.0 } else { left / d };
                return Some(Pt::new(w[0].x + (w[1].x - w[0].x) * k, w[0].y + (w[1].y - w[0].y) * k));
            }
            left -= d;
        }
        pts.last().copied()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TrailDot {
    pub point: Pt,
    pub size: f32,
    pub alpha: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BubbleStyle {
    Transcript,
    Say,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Bubble {
    pub text: String,
    pub style: BubbleStyle,
    pub start: f64,
}

impl Bubble {
    /// Characters visible at `time` (type-on 22 ms per char, capped 0.9 s).
    pub fn visible(&self, time: f64) -> usize {
        let n = self.text.chars().count();
        match self.style {
            BubbleStyle::Transcript => n,
            BubbleStyle::Say => {
                let per = 0.022_f64.min(0.9 / n.max(1) as f64);
                ((time - self.start) / per).max(0.0).min(n as f64) as usize
            }
        }
    }
    pub fn expired(&self, time: f64) -> bool {
        if self.style != BubbleStyle::Say {
            return false;
        }
        let typed = (0.022 * self.text.chars().count() as f64).min(0.9);
        let words = self.text.split_whitespace().count() as f64;
        time > self.start + typed + 3.0 + 0.04 * words + 0.40
    }
    pub fn opacity(&self, time: f64) -> f64 {
        if self.style != BubbleStyle::Say {
            return 1.0;
        }
        let typed = (0.022 * self.text.chars().count() as f64).min(0.9);
        let words = self.text.split_whitespace().count() as f64;
        let fade_start = self.start + typed + 3.0 + 0.04 * words;
        if time < fade_start {
            1.0
        } else {
            (1.0 - (time - fade_start) / 0.40).max(0.0)
        }
    }

    pub fn shown(&self, time: f64) -> String {
        self.text.chars().take(self.visible(time)).collect()
    }
}

/// A confirmation waiting for the user (the countdown pill).
#[derive(Debug, Clone, PartialEq)]
pub struct ConfirmView {
    pub id: String,
    pub summary: String,
    pub total: f64,
    pub start: f64,
    pub paused_for: f64,
    pub hover_start: Option<f64>,
}

impl ConfirmView {
    pub fn remaining(&self, time: f64) -> f64 {
        let paused = self.paused_for + self.hover_start.map(|h| time - h).unwrap_or(0.0);
        (self.total - (time - self.start - paused)).max(0.0)
    }
}

/// A transient ink mark from the brain (`ink.draw` or a v1 show line).
/// `rect` is in global points; `end` is the arrow head.
#[derive(Debug, Clone, PartialEq)]
pub struct Ink {
    pub shape: InkShape,
    pub rect: [f32; 4],
    pub end: Option<(f32, f32)>,
    pub text: Option<String>,
    pub until: f64,
    pub fade: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InkShape {
    Circle,
    Rect,
    Highlight,
    Arrow,
    Label,
    Text,
    Point,
}

impl Ink {
    pub fn opacity(&self, t: f64) -> f32 {
        if self.fade <= 0.0 {
            return if t < self.until { 1.0 } else { 0.0 };
        }
        (((self.until - t) / self.fade).clamp(0.0, 1.0)) as f32
    }
}

/// The companion's model, ported from `BuddyModel` in the macOS app.
pub struct BuddyModel {
    pub state: BuddyState,
    /// Flight speed 0..1 (0 careful / 0.5 normal / 1 fast): the same factor
    /// as the macOS app's `Theme.Buddy.Speed` (slow 0.65, normal 1, fast 1.6).
    pub speed: f64,
    pub label_text: String,
    pub tip: Pt,
    pub tilt: f64,
    pub scale: f64,
    pub breath: f64,
    pub trail: Vec<TrailDot>,
    pub shake: f32,
    pub time: f64,
    pub bubble: Option<Bubble>,
    pub confirm: Option<ConfirmView>,
    pub ink: Vec<Ink>,
    pub visible: bool,
    pub follow_pointer: bool,
    pub burst_start: Option<f64>,
    pub ripple: Option<(Pt, f64)>,
    hold_until: Option<f64>,
    previewing: bool,
    flight_ripples: bool,
    flight: Option<Flight>,
    velocity: Pt,
    last_advance: f64,
    last_state_change: f64,
    error_start: Option<f64>,
    state_reset: Option<f64>,
    trace_path: Option<(Vec<Pt>, f64, f64)>,
}

impl Default for BuddyModel {
    fn default() -> Self {
        Self::new()
    }
}

impl BuddyModel {
    /// Change the companion's flight speed (0..1, 0.5 normal): slower when
    /// careful, faster when the user picks Fast.
    pub fn set_speed(&mut self, speed: f64) {
        self.speed = speed.clamp(0.0, 1.0);
    }

    /// The flight-duration factor for the current speed: 0.65 (careful),
    /// 1.0 (normal), 1.6 (fast), interpolated linearly between the settings.
    pub fn speed_factor(&self) -> f64 {
        if self.speed <= 0.5 {
            0.65 + (self.speed / 0.5) * (1.0 - 0.65)
        } else {
            1.0 + ((self.speed - 0.5) / 0.5) * (1.6 - 1.0)
        }
    }

    pub fn new() -> Self {
        BuddyModel {
            state: BuddyState::Idle,
            speed: 0.5,
            label_text: String::new(),
            tip: Pt::new(consts::REST_OFFSET.0, consts::REST_OFFSET.1),
            tilt: 0.0,
            scale: 1.0,
            breath: 0.0,
            trail: Vec::new(),
            shake: 0.0,
            time: 0.0,
            bubble: None,
            confirm: None,
            ink: Vec::new(),
            visible: true,
            follow_pointer: true,
            burst_start: None,
            ripple: None,
            hold_until: None,
            previewing: false,
            flight_ripples: true,
            flight: None,
            velocity: Pt::default(),
            last_advance: 0.0,
            last_state_change: 0.0,
            error_start: None,
            state_reset: None,
            trace_path: None,
        }
    }

    pub fn set_label(&mut self, label: &str, detail: Option<&str>, now: f64) {
        let s = BuddyState::from_label(label);
        let text = if s == BuddyState::Working {
            (detail.unwrap_or(label)).chars().take(28).collect()
        } else if s == BuddyState::Idle {
            String::new()
        } else {
            label.to_string()
        };
        self.set_state(s, Some(text), now);
    }

    pub fn set_state(&mut self, s: BuddyState, text: Option<String>, now: f64) {
        let changed = s != self.state;
        self.state = s;
        self.label_text = text.unwrap_or_else(|| s.word().to_string());
        if changed {
            self.last_state_change = now;
        }
        self.error_start = (s == BuddyState::Error).then_some(now);
        if s == BuddyState::Done {
            self.burst_start = Some(now);
        }
        self.state_reset = (s == BuddyState::Error || s == BuddyState::Done).then_some(now + 4.0);
        if s != BuddyState::Waiting && self.confirm.is_some() {
            // Never drop a pending confirmation silently: the brain is
            // blocked on the reply, so leaving the state answers no.
            self.confirm = None;
            self.previewing = false;
            self.hold_until = None;
            self.flight = None;
        }
    }

    pub fn show_error(&mut self, text: &str, now: f64) {
        self.set_state(BuddyState::Error, Some(fit_notice(text)), now);
    }

    pub fn say(&mut self, text: &str, now: f64) {
        self.bubble = Some(Bubble {
            text: text.to_string(),
            style: BubbleStyle::Say,
            start: now,
        });
    }

    pub fn transcript(&mut self, text: &str, now: f64) {
        self.bubble = Some(Bubble {
            text: text.to_string(),
            style: BubbleStyle::Transcript,
            start: now,
        });
    }

    /// Show a confirm pill and enter the waiting state.
    pub fn request_confirm(&mut self, id: &str, summary: &str, countdown: f64, now: f64) {
        self.confirm = Some(ConfirmView {
            id: id.to_string(),
            summary: summary.to_string(),
            total: countdown.max(1.0),
            start: now,
            paused_for: 0.0,
            hover_start: None,
        });
        self.set_state(BuddyState::Waiting, Some("Waiting for you".into()), now);
    }

    /// Approvals count only after the settle window, never in the first
    /// 0.5 s (an input already on its way may still arrive).
    pub const APPROVE_SETTLE: f64 = 0.5;

    pub fn can_approve(&self, now: f64) -> bool {
        self.confirm
            .as_ref()
            .is_some_and(|c| now - c.start >= Self::APPROVE_SETTLE)
    }

    pub fn hover_confirm(&mut self, inside: bool, now: f64) {
        if let Some(c) = &mut self.confirm {
            if inside && c.hover_start.is_none() {
                c.hover_start = Some(now);
            } else if !inside {
                if let Some(h) = c.hover_start.take() {
                    c.paused_for += now - h;
                }
            }
        }
    }

    pub fn add_ink(&mut self, i: Ink) {
        self.ink.push(i);
        if self.ink.len() > MAX_INK {
            self.ink.remove(0);
        }
    }

    pub fn clear_ink(&mut self) {
        self.ink.clear();
        self.hold_until = None;
    }

    /// Guide: fly to a target and stay there for `hold` seconds.
    pub fn point_to(&mut self, target: Pt, now: f64) {
        self.fly(target, now);
        let dur = self.flight.map(|f| f.duration).unwrap_or(0.0);
        self.hold_until = Some(now + 6.0 + dur);
    }

    /// Safety gate preview: fly there now without a ripple; `cancel_preview`
    /// takes it back when the line does not run.
    pub fn preview_to(&mut self, target: Pt, now: f64) {
        self.fly(target, now);
        self.flight_ripples = false;
        self.previewing = true;
    }

    pub fn cancel_preview(&mut self, pointer: Pt, now: f64) {
        if !self.previewing {
            return;
        }
        self.previewing = false;
        self.hold_until = None;
        let home = Pt::new(pointer.x + consts::REST_OFFSET.0, pointer.y + consts::REST_OFFSET.1);
        self.trail.clear();
        self.tilt = 0.0;
        self.scale = 1.0;
        let mut flight = Flight::plan(self.tip, home, now);
        flight.duration /= self.speed_factor().max(0.01);
        self.flight = Some(flight);
        self.flight_ripples = false;
    }

    pub fn fly(&mut self, target: Pt, now: f64) {
        self.hold_until = None;
        self.previewing = false;
        self.flight_ripples = true;
        let mut flight = Flight::plan(self.tip, target, now);
        flight.duration /= self.speed_factor().max(0.01);
        self.flight = Some(flight);
    }

    /// Ink pacing: fly to the first point, then move along them over
    /// `duration` seconds. Returns when the ink starts (seconds from now).
    pub fn trace(&mut self, points: &[Pt], duration: f64, now: f64) -> f64 {
        let Some(first) = points.first().copied() else {
            return 0.0;
        };
        self.fly(first, now);
        let begin = self.flight.map(|f| f.start_time + f.duration).unwrap_or(now) + 0.05;
        self.hold_until = Some(begin + duration + 1.5);
        self.trace_path = Some((points.to_vec(), begin, duration));
        begin - now
    }

    /// Auto-clear a confirmation when its countdown runs out (returns true
    /// when it expired now, so the caller can send the "no" reply).
    pub fn take_expired_confirm(&mut self, pointer: Pt, now: f64) -> Option<String> {
        let c = self.confirm.as_ref()?;
        if c.remaining(now) > 0.0 {
            return None;
        }
        let id = c.id.clone();
        self.confirm = None;
        self.cancel_preview(pointer, now);
        self.set_state(BuddyState::Idle, None, now);
        Some(id)
    }
}

/// Fit a notice into a short line (the pill shows few words).
pub fn fit_notice(text: &str) -> String {
    let clean: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.chars().count() <= 40 {
        return clean;
    }
    let cut: String = clean.chars().take(38).collect();
    match cut.rfind(' ') {
        Some(i) if i > 12 => format!("{}…", &cut[..i]),
        _ => format!("{cut}…"),
    }
}

// `trace_path` lives in the struct above; this keeps the impl block together
// while `BuddyModel::advance` lives here so the struct literal stays minimal.
impl BuddyModel {
    /// Advance the model by one frame, toward `pointer` (global coordinates).
    pub fn advance(&mut self, pointer: Pt, now: f64) {
        let dt = if self.last_advance == 0.0 {
            1.0 / 60.0
        } else {
            (now - self.last_advance).clamp(0.0, 0.05)
        };
        self.last_advance = now;
        self.time = now;
        let trace = self.trace_path.clone();
        if let Some((points, start, duration)) = trace
            && now >= start
            && self.flight.map(|f| f.finished(now)).unwrap_or(true)
        {
            self.flight = None;
            let done = now >= start + duration;
            if let Some(p) = if done {
                points.last().copied()
            } else {
                Polyline::point(&points, (now - start) / duration.max(0.01))
            } {
                self.tip = p;
            }
            self.trail.clear();
            self.tilt = 0.0;
            self.scale = 1.0;
            if done {
                self.trace_path = None;
            }
        } else if let Some(f) = self.flight {
            let (p, tilt, scale) = f.pose(now);
            self.tip = p;
            self.tilt = tilt;
            self.scale = scale;
            self.trail = f
                .trail(now)
                .into_iter()
                .map(|(point, size, alpha)| TrailDot { point, size, alpha })
                .collect();
            if f.finished(now) {
                self.flight = None;
                self.trail.clear();
                self.tilt = 0.0;
                self.scale = 1.0;
                if self.flight_ripples {
                    self.ripple = Some((f.end, now));
                }
            }
        } else if self.follow_pointer
            && self.state != BuddyState::Working
            && self.state != BuddyState::Waiting
            && !self.hold_until.map(|h| now < h).unwrap_or(false)
        {
            let target = Pt::new(pointer.x + consts::REST_OFFSET.0, pointer.y + consts::REST_OFFSET.1);
            let k = 120.0_f32;
            let damp = 2.0 * k.sqrt() * 0.72;
            let ax = k * (target.x - self.tip.x) - damp * self.velocity.x;
            let ay = k * (target.y - self.tip.y) - damp * self.velocity.y;
            self.velocity.x += ax * dt as f32;
            self.velocity.y += ay * dt as f32;
            self.tip.x += self.velocity.x * dt as f32;
            self.tip.y += self.velocity.y * dt as f32;
            self.trail.clear();
        }
        if self.flight.is_none() && now - self.last_state_change > 2.0 {
            self.breath = (1.0
                - (2.0 * std::f64::consts::PI * (now - self.last_state_change - 2.0) / consts::BREATH_PERIOD).cos())
                / 2.0;
        } else {
            self.breath = 0.0;
        }
        if let Some(e) = self.error_start
            && now - e < 0.4
        {
            self.shake =
                (6.0 * (((now - e) / 0.4 * 3.0 * 2.0 * std::f64::consts::PI).sin() * (1.0 - (now - e) / 0.4))) as f32;
        } else {
            self.shake = 0.0;
        }
        if let Some(r) = self.state_reset
            && now > r
        {
            self.state_reset = None;
            self.set_state(BuddyState::Idle, Some(String::new()), now);
        }
        if self.bubble.as_ref().is_some_and(|b| b.expired(now)) {
            self.bubble = None;
        }
        let expired_confirm = self.confirm.as_ref().is_some_and(|c| c.remaining(now) <= 0.0);
        if expired_confirm {
            self.confirm = None;
            self.cancel_preview(pointer, now);
            self.set_state(BuddyState::Idle, None, now);
        }
        if self.ink.iter().any(|i| i.until < now) {
            self.ink.retain(|i| i.until >= now);
        }
        if let Some(h) = self.hold_until
            && now >= h
        {
            self.hold_until = None;
            self.velocity = Pt::default();
        }
        if let Some((_, t)) = self.ripple
            && now - t > 0.6
        {
            self.ripple = None;
        }
        if let Some(b) = self.burst_start
            && now - b > 0.7
        {
            self.burst_start = None;
        }
        // Outline colour by state is resolved at paint time (theme.rs).
        let _ = palette::CANOPY;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flight_arcs_up_and_lands_on_the_target() {
        let f = Flight::plan(Pt::new(100.0, 500.0), Pt::new(700.0, 500.0), 10.0);
        assert!(f.control.y < 500.0, "arcs up the screen: {:?}", f.control);
        let at_end = f.pose(10.0 + f.duration + 1.0);
        assert!((at_end.0.x - 700.0).abs() < 0.5 && (at_end.0.y - 500.0).abs() < 0.5);
        assert!(f.finished(10.0 + f.duration + 0.01));
        assert!(f.trail(10.0).is_empty());
        assert!(!f.trail(10.0 + f.duration * 0.5).is_empty());
    }

    #[test]
    fn a_confirm_needs_the_settle_window_and_a_timeout_means_no() {
        let mut m = BuddyModel::new();
        m.request_confirm("k1", "press return (send)", 10.0, 100.0);
        assert_eq!(m.state, BuddyState::Waiting);
        assert!(!m.can_approve(100.2));
        assert!(m.can_approve(100.6));
        assert!((m.confirm.as_ref().unwrap().remaining(104.0) - 6.0).abs() < 1e-6);
        // Hover pauses the countdown.
        m.hover_confirm(true, 104.0);
        assert!((m.confirm.as_ref().unwrap().remaining(112.0) - 6.0).abs() < 1e-6);
        // Leaving the pill resumes the countdown; when the time is up it goes.
        m.hover_confirm(false, 112.0);
        m.advance(Pt::new(0.0, 0.0), 117.5);
        assert!(m.confirm.is_some(), "still 0.5 s left");
        m.advance(Pt::new(0.0, 0.0), 118.1);
        assert!(m.confirm.is_none());
        assert_eq!(m.state, BuddyState::Idle);
    }

    #[test]
    fn labels_map_and_errors_fit_forty_chars() {
        assert_eq!(BuddyState::from_label("Listening"), BuddyState::Listening);
        assert_eq!(BuddyState::from_label("Waiting for you"), BuddyState::Waiting);
        assert_eq!(BuddyState::from_label("something else"), BuddyState::Idle);
        let mut m = BuddyModel::new();
        m.set_label("Working", Some("Search for Jev in Directory"), 1.0);
        assert_eq!(m.label_text, "Search for Jev in Directory");
        assert_eq!(m.label_text.chars().count(), 27);
        let fitted = fit_notice("Freefall cannot press buttons or type in live mode because Accessibility is off");
        assert!(fitted.chars().count() <= 41, "{fitted}");
        assert!(fitted.ends_with('…'));
    }

    #[test]
    fn a_say_bubble_types_on_then_fades() {
        let b = Bubble {
            text: "Hello world".to_string(),
            style: BubbleStyle::Say,
            start: 10.0,
        };
        assert_eq!(b.visible(10.0), 0);
        assert!(b.visible(10.5) >= 10);
        assert!(!b.expired(10.5));
        assert!(b.expired(60.0));
        assert_eq!(b.opacity(60.0), 0.0);
    }

    #[test]
    fn polyline_walks_by_length_and_smoothing_keeps_the_ends() {
        let pts = [Pt::new(0.0, 0.0), Pt::new(10.0, 0.0), Pt::new(10.0, 10.0)];
        assert!((Polyline::length(&pts) - 20.0).abs() < 1e-5);
        let mid = Polyline::point(&pts, 0.5).unwrap();
        assert!((mid.x - 10.0).abs() < 1e-4 && mid.y.abs() < 1e-4);
        assert_eq!(Polyline::point(&pts, 1.0), Some(Pt::new(10.0, 10.0)));
        let segs = Smooth::segments(&pts);
        assert_eq!(segs.len(), 2);
        assert_eq!(segs[1].end, Pt::new(10.0, 10.0));
    }

    #[test]
    fn a_preview_flight_has_no_ripple_and_cancels_home() {
        let mut m = BuddyModel::new();
        m.tip = Pt::new(100.0, 100.0);
        m.preview_to(Pt::new(400.0, 300.0), 1.0);
        assert!(m.previewing);
        let f = m.flight.unwrap();
        m.advance(Pt::new(10.0, 10.0), 1.0 + f.duration + 0.01);
        assert!(m.ripple.is_none(), "a preview never ripples");
        m.preview_to(Pt::new(400.0, 300.0), 10.0);
        m.cancel_preview(Pt::new(10.0, 10.0), 10.0);
        assert!(!m.previewing);
        let home = m.flight.unwrap();
        assert_eq!(home.end, Pt::new(34.0, 30.0), "back to the pointer's rest spot");
    }
}
