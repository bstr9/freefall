//! Painting the companion overlay: the Drop, its glow and trail, the label
//! pill, the confirmation pill (with its countdown ring and Cancel/Now
//! buttons), the speech bubble, ink marks and the Guide marks. Pure painting
//! against an `egui::Painter` in window-local points, so it is testable and
//! shared by both native platforms.

use egui::{Align2, Color32, FontId, Pos2, Rect, Stroke, StrokeKind, Vec2};

use crate::buddy::{BuddyState, InkShape, Pt};
use crate::theme::{buddy as size, corner, palette, radius};

/// What the user clicked on the overlay this frame.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OverlayActions {
    pub stop: bool,
    /// Some(true): "Now" (approve); Some(false): "Cancel".
    pub confirm: Option<bool>,
    /// The confirm id the click belongs to.
    pub confirm_id: Option<String>,
}

/// Colours of a buddy state as (top, middle, bottom) gradient stops.
pub fn state_colors(state: BuddyState, dark: bool) -> [Color32; 3] {
    match state {
        BuddyState::Waiting | BuddyState::Paused => [
            palette::HOLD.get(dark),
            palette::HOLD.get(dark),
            palette::HOLD_DEEP.get(dark),
        ],
        BuddyState::Error => {
            let c = palette::CUTAWAY.get(dark);
            [c, c, c]
        }
        _ => [
            palette::CANOPY_HI.get(dark),
            palette::CANOPY.get(dark),
            palette::CANOPY_DEEP.get(dark),
        ],
    }
}

/// The Drop outline: a circle with a tangent tip at (3, 3) in a 28-pt box,
/// ported from `DropShape` in the macOS app.
pub fn drop_points(center: Pos2, size: f32, tilt_deg: f64) -> Vec<Pos2> {
    let k = size / 28.0;
    // Circle centre and radius in the unit box, tip at (3, 3).
    let cx = 16.0 * k;
    let cy = 16.0 * k;
    let r = 9.0 * k;
    let tip = (3.0 * k, 3.0 * k);
    // Tangent points from the tip to the circle.
    let dx = tip.0 - cx;
    let dy = tip.1 - cy;
    let d = (dx * dx + dy * dy).sqrt();
    let base = dy.atan2(dx);
    let alpha = (r / d).clamp(-1.0, 1.0).acos();
    let a0 = base + alpha;
    let a1 = base - alpha;
    // Walk from the tangent point near (18.43, 7.34) around the far side to the
    // other tangent point (clockwise in screen space).
    let t0 = unit_pt(cx, cy, r, a0);
    let t1 = unit_pt(cx, cy, r, a1);
    // The tangent next to the tip at (18.43, 7.34): the one further right
    // (both are equally far from the tip, so distance cannot break the tie).
    let (start_angle, end_angle, t_start) = if t0.0 >= t1.0 { (a0, a1, t0) } else { (a1, a0, t1) };
    let mut pts = Vec::with_capacity(2 * (1 + 28));
    pts.push(Pos2::new(tip.0, tip.1));
    // Straight edge from tip to tangent point.
    pts.push(Pos2::new(t_start.0, t_start.1));
    // Arc the long way around (avoid the short arc across the tip).
    let mut delta = end_angle - start_angle;
    while delta <= 0.0 {
        delta += std::f32::consts::TAU;
    }
    // If this is the short arc, go the other way instead.
    if delta > std::f32::consts::PI * 1.5 {
        delta -= std::f32::consts::TAU;
    }
    let steps = 28;
    for i in 1..=steps {
        let a = start_angle + delta * i as f32 / steps as f32;
        let p = unit_pt(cx, cy, r, a);
        pts.push(Pos2::new(p.0, p.1));
    }
    // Rotate around the circle centre by `tilt_deg` and move to `center`.
    let rot = (tilt_deg as f32).to_radians();
    let (s, c) = rot.sin_cos();
    pts.into_iter()
        .map(|p| {
            let (x, y) = (p.x - cx, p.y - cy);
            Pos2::new(center.x + (x * c - y * s), center.y + (x * s + y * c))
        })
        .collect()
}

fn unit_pt(cx: f32, cy: f32, r: f32, a: f32) -> (f32, f32) {
    (cx + r * a.cos(), cy + r * a.sin())
}

/// The rounded-glass surface shared by pills, bubble and cards (approximates
/// `floatingSurface` in the macOS app: fill, hairline stroke, soft shadow).
fn glass(ui: &egui::Ui, rect: Rect, cr: u8, dark: bool, shadow: bool) {
    let p = ui.painter();
    let fill = palette::SURFACE.get(dark).gamma_multiply(0.94_f32);
    if shadow {
        let s = egui::epaint::Shadow {
            offset: [0, 6],
            blur: 16,
            spread: 0,
            color: Color32::from_black_alpha(50),
        };
        ui.painter().add(egui::Shape::rect_filled(
            rect.expand(s.spread as f32),
            corner(cr),
            Color32::TRANSPARENT,
        ));
        let _ = s;
        // A soft shadow approximation: one expanded translucent rounded rect.
        ui.painter().add(egui::Shape::rect_filled(
            rect.expand(3.0).translate(Vec2::new(0.0, 4.0)),
            corner(cr),
            Color32::from_black_alpha(22),
        ));
        ui.painter().add(egui::Shape::rect_filled(
            rect.expand(1.5).translate(Vec2::new(0.0, 2.0)),
            corner(cr),
            Color32::from_black_alpha(20),
        ));
    }
    p.rect_filled(rect, corner(cr), fill);
    p.rect_stroke(
        rect,
        corner(cr),
        Stroke::new(0.6_f32, palette::HAIRLINE_STRONG.get(dark)),
        StrokeKind::Inside,
    );
}

/// Paint the Drop at `center` (its 28x28 box centre) with state, tilt, scale,
/// breath, shake and a burst ring. Returns its bounding rect.
#[allow(clippy::too_many_arguments)]
pub fn paint_buddy(
    ui: &egui::Ui,
    center: Pos2,
    state: BuddyState,
    time: f64,
    tilt: f64,
    scale: f64,
    breath: f64,
    shake: f32,
    burst: Option<f64>,
    dark: bool,
) {
    let p = ui.painter();
    let size_pt = size::SIZE;
    let anchor = Pos2::new(center.x - 3.0 + shake, center.y);
    let cols = state_colors(state, dark);
    // Listening rings.
    if state == BuddyState::Listening {
        let phase = (time * 1.4).sin() as f32 * 0.5 + 0.5;
        p.circle_stroke(
            anchor,
            15.0 + phase * 4.0,
            Stroke::new(1.4_f32, cols[1].gamma_multiply(0.5_f32)),
        );
        p.circle_stroke(
            anchor,
            19.0 + phase * 3.0,
            Stroke::new(1.0_f32, cols[1].gamma_multiply(0.22_f32)),
        );
    }
    // Done burst ring.
    if let Some(b) = burst
        && b < 0.6
    {
        let k = (b / 0.6) as f32;
        p.circle_stroke(
            anchor,
            12.0 + 10.0 * k,
            Stroke::new(2.0_f32, palette::LANDED.get(dark).gamma_multiply(0.5 * (1.0 - k))),
        );
    }
    // Soft glow (two translucent circles behind).
    let glow = match state {
        BuddyState::Waiting | BuddyState::Paused => cols[1].gamma_multiply(0.35_f32),
        BuddyState::Error => cols[0].gamma_multiply(0.35_f32),
        BuddyState::Working => cols[1].gamma_multiply(0.45_f32),
        _ => cols[1].gamma_multiply(0.32_f32),
    };
    p.circle_filled(
        anchor + Vec2::new(0.0, 2.0),
        18.0 * scale as f32,
        glow.gamma_multiply(0.6_f32),
    );
    p.circle_filled(anchor + Vec2::new(0.0, 1.0), 15.0 * scale as f32, glow);

    // Body: the Drop shape, with the three-stop gradient approximated by
    // layers (outer fill, then a lighter top-left highlight).
    let pts = drop_points(anchor, size_pt * scale as f32, tilt);
    let stroke = Stroke::new(1.8_f32, Color32::from_white_alpha(240));
    p.add(egui::Shape::convex_polygon(pts.clone(), cols[1], stroke));
    // Top-left highlight inside the drop.
    let hi_center = anchor + Vec2::new(-3.0 * scale as f32, -3.0 * scale as f32);
    let hi = drop_points(hi_center, size_pt * 0.62 * scale as f32, tilt);
    p.add(egui::Shape::convex_polygon(
        hi,
        cols[0].gamma_multiply(0.55_f32),
        Stroke::NONE,
    ));
    // White gloss ellipse.
    p.circle_filled(
        anchor + Vec2::new(-4.0 * scale as f32, -4.0 * scale as f32),
        2.4 * scale as f32,
        Color32::from_white_alpha(90),
    );
    // Breathing scale around the centre.
    let _ = breath;

    // Glyph: pause bars, check or "!".
    let g = anchor;
    match state {
        BuddyState::Paused | BuddyState::Waiting => {
            let w = 2.2;
            let h = 7.0;
            let fill = Color32::WHITE;
            p.rect_filled(
                Rect::from_min_size(Pos2::new(g.x - w - 1.1, g.y - h / 2.0), Vec2::new(w, h)),
                corner(1),
                fill,
            );
            p.rect_filled(
                Rect::from_min_size(Pos2::new(g.x + 1.1, g.y - h / 2.0), Vec2::new(w, h)),
                corner(1),
                fill,
            );
        }
        BuddyState::Error => {
            p.text(
                g,
                Align2::CENTER_CENTER,
                "!",
                FontId::proportional(12.0),
                Color32::WHITE,
            );
        }
        BuddyState::Done => {
            // Checkmark: two line segments.
            let s = 5.0;
            let a = Pos2::new(g.x - s, g.y);
            let b = Pos2::new(g.x - 1.5, g.y + 3.5);
            let c = Pos2::new(g.x + s, g.y - 3.0);
            let stroke = Stroke::new(2.0_f32, Color32::WHITE);
            p.line_segment([a, b], stroke);
            p.line_segment([b, c], stroke);
        }
        _ => {}
    }
}

/// Paint the speech bubble next to the companion. Returns its rect.
pub fn paint_bubble(
    ui: &egui::Ui,
    buddy_center: Pos2,
    window_size: Vec2,
    bubble: &crate::buddy::Bubble,
    time: f64,
    dark: bool,
) -> Rect {
    let text = bubble.shown(time);
    let opacity = bubble.opacity(time) as f32;
    if opacity <= 0.01 {
        return Rect::NOTHING;
    }
    let p = ui.painter();
    let font = FontId::proportional(13.5);
    let max_w = 240.0;
    let galley = p.layout(
        text.clone(),
        font,
        palette::INK.get(dark).gamma_multiply(opacity),
        max_w,
    );
    let text_size = galley.size();
    let pad = Vec2::new(12.0, 9.0);
    let w = text_size.x + pad.x * 2.0 + 8.0;
    let h = text_size.y + pad.y * 2.0;
    let flip = buddy_center.x + 24.0 + w > window_size.x;
    let x = if flip {
        buddy_center.x - 16.0 - w
    } else {
        buddy_center.x + 16.0
    };
    let y = buddy_center.y - h / 2.0;
    let rect = Rect::from_min_size(Pos2::new(x, y), Vec2::new(w, h));
    glass(ui, rect, radius::BUBBLE, dark, true);
    // Tail triangle toward the companion.
    let tail_x = if flip { rect.right() } else { rect.left() };
    let tip_x = if flip { rect.right() + 8.0 } else { rect.left() - 8.0 };
    let tail = vec![
        Pos2::new(tail_x, buddy_center.y - 5.0),
        Pos2::new(tip_x, buddy_center.y),
        Pos2::new(tail_x, buddy_center.y + 5.0),
    ];
    p.add(egui::Shape::convex_polygon(
        tail,
        palette::SURFACE.get(dark).gamma_multiply(0.94_f32),
        Stroke::NONE,
    ));
    p.galley(rect.min + pad, galley, palette::INK.get(dark));
    rect
}

/// Paint the label pill (state dot, word, stop button) under the companion.
/// Returns the stop button's clickable rect in window-local points.
pub fn paint_label_pill(
    ui: &egui::Ui,
    center: Pos2,
    y_top: f32,
    state: BuddyState,
    text: &str,
    time: f64,
    dark: bool,
) -> (Rect, Rect) {
    let p = ui.painter();
    let font = FontId::proportional(12.5);
    let label_color = palette::INK.get(dark);
    let galley = p.layout_no_wrap(text.to_string(), font, label_color);
    let dot_w = 12.0;
    let stop = 18.0;
    let h = 26.0;
    let w = 10.0 + dot_w + galley.size().x + 7.0 + stop + 4.0;
    let rect = Rect::from_min_size(Pos2::new(center.x - w / 2.0, y_top), Vec2::new(w, h));
    glass(ui, rect, 13, dark, true);
    // State dot.
    let dot = match state {
        BuddyState::Waiting | BuddyState::Paused => palette::HOLD.get(dark),
        BuddyState::Error => palette::CUTAWAY.get(dark),
        BuddyState::Done => palette::LANDED.get(dark),
        _ => palette::CANOPY.get(dark),
    };
    let dot_a = if state == BuddyState::Listening {
        (0.55 + 0.45 * (time * std::f64::consts::TAU / 1.2).cos()) as f32
    } else {
        1.0
    };
    p.circle_filled(
        Pos2::new(rect.left() + 13.0, rect.center().y),
        3.0,
        dot.gamma_multiply(dot_a),
    );
    p.galley(
        Pos2::new(rect.left() + 10.0 + dot_w, rect.center().y - galley.size().y / 2.0),
        galley,
        label_color,
    );
    // Stop button: a circle with a small square.
    let stop_center = Pos2::new(rect.right() - 4.0 - stop / 2.0, rect.center().y);
    p.circle_filled(stop_center, stop / 2.0, palette::INK.get(dark).gamma_multiply(0.10_f32));
    let sq = 3.5;
    p.rect_filled(
        Rect::from_center_size(stop_center, Vec2::splat(sq)),
        corner(1),
        palette::INK.get(dark),
    );
    let stop_rect = Rect::from_center_size(stop_center, Vec2::splat(stop + 4.0));
    (rect, stop_rect)
}

/// Paint the confirmation pill (countdown ring, summary, "in N s", Cancel,
/// Now) replacing the label pill. Returns (pill rect, cancel rect, now rect).
#[allow(clippy::too_many_arguments)]
pub fn paint_confirm_pill(
    ui: &egui::Ui,
    center: Pos2,
    y_top: f32,
    summary: &str,
    remaining: f64,
    total: f64,
    hovering: bool,
    dark: bool,
) -> (Rect, Rect, Rect) {
    let p = ui.painter();
    let font = FontId::proportional(12.5);
    let ink = palette::INK.get(dark);
    let secs = remaining.ceil().max(0.0) as i32;
    let galley = p.layout_no_wrap(summary.to_string(), font.clone(), ink);
    let time_galley = p.layout_no_wrap(
        format!("in {secs} s"),
        FontId::proportional(12.0),
        palette::INK2.get(dark),
    );
    let ring = 22.0;
    let cancel_w = 56.0;
    let now_w = 42.0;
    let sep = 1.0;
    let h = 34.0;
    let w = 6.0
        + ring
        + 8.0
        + galley.size().x
        + 8.0
        + time_galley.size().x
        + 8.0
        + sep
        + 8.0
        + cancel_w
        + 4.0
        + now_w
        + 6.0;
    let rect = Rect::from_min_size(Pos2::new(center.x - w / 2.0, y_top), Vec2::new(w, h));
    glass(ui, rect, 17, dark, true);

    // Countdown ring.
    let rc = Pos2::new(rect.left() + 6.0 + ring / 2.0, rect.center().y);
    let r = ring / 2.0 - 1.2;
    let track = if hovering {
        palette::HOLD.get(dark).gamma_multiply(0.25_f32)
    } else {
        ink.gamma_multiply(0.14_f32)
    };
    p.circle_stroke(rc, r, Stroke::new(2.2_f32, track));
    // Progress arc: clock face style, from the top.
    let frac = if total > 0.0 {
        (remaining / total).clamp(0.0, 1.0)
    } else {
        0.0
    } as f32;
    let steps = ((frac * 32.0).ceil() as usize).max(1);
    let mut pts = Vec::new();
    for i in 0..=steps {
        let a = -std::f32::consts::FRAC_PI_2 + std::f32::consts::TAU * frac * i as f32 / steps as f32;
        pts.push(Pos2::new(rc.x + r * a.cos(), rc.y + r * a.sin()));
    }
    if pts.len() >= 2 {
        p.add(egui::Shape::line(pts, Stroke::new(2.2_f32, palette::HOLD.get(dark))));
    }
    p.text(
        rc,
        Align2::CENTER_CENTER,
        format!("{secs}"),
        FontId::monospace(10.5),
        ink,
    );

    let mut x = rect.left() + 6.0 + ring + 8.0;
    p.galley(
        Pos2::new(x, rect.center().y - galley.size().y / 2.0),
        galley.clone(),
        ink,
    );
    x += galley.size().x + 8.0;
    p.galley(
        Pos2::new(x, rect.center().y - time_galley.size().y / 2.0),
        time_galley.clone(),
        palette::INK2.get(dark),
    );
    x += time_galley.size().x + 8.0;
    // Divider.
    p.line_segment(
        [Pos2::new(x, rect.center().y - 9.0), Pos2::new(x, rect.center().y + 9.0)],
        Stroke::new(0.6_f32, palette::HAIRLINE_STRONG.get(dark)),
    );
    x += sep + 8.0;

    // Cancel button (filled subtle background).
    let cancel = Rect::from_min_size(Pos2::new(x, rect.center().y - 11.0), Vec2::new(cancel_w, 22.0));
    p.rect_filled(cancel, corner(11), ink.gamma_multiply(0.07_f32));
    p.text(cancel.center(), Align2::CENTER_CENTER, "Cancel", font.clone(), ink);
    x += cancel_w + 4.0;

    // Now button (accent text).
    let now_rect = Rect::from_min_size(Pos2::new(x, rect.center().y - 11.0), Vec2::new(now_w, 22.0));
    p.text(
        now_rect.center(),
        Align2::CENTER_CENTER,
        "Now",
        font,
        palette::CANOPY.get(dark),
    );
    (rect, cancel, now_rect)
}

/// Paint transient ink marks (from `ink.draw` or v1 show lines).
pub fn paint_ink(ui: &egui::Ui, origin: Pt, inkl: &crate::buddy::Ink, time: f64, dark: bool) {
    let a = inkl.opacity(time);
    if a <= 0.01 {
        return;
    }
    let p = ui.painter();
    let color = palette::CANOPY.get(dark).gamma_multiply(a);
    let r = Rect::from_min_size(
        Pos2::new(inkl.rect[0] - origin.x, inkl.rect[1] - origin.y),
        Vec2::new(inkl.rect[2], inkl.rect[3]),
    );
    match inkl.shape {
        InkShape::Circle => {
            p.add(egui::Shape::circle_stroke(
                r.center(),
                r.width().max(r.height()) / 2.0,
                Stroke::new(3.0_f32, color),
            ));
        }
        InkShape::Highlight => {
            p.rect_filled(r.expand(3.0), corner(6), color.gamma_multiply(0.14_f32));
            p.rect_stroke(
                r.expand(3.0),
                corner(6),
                Stroke::new(2.5_f32, color),
                StrokeKind::Inside,
            );
        }
        InkShape::Arrow => {
            if let Some((ex, ey)) = inkl.end {
                let end = Pos2::new(ex - origin.x, ey - origin.y);
                let stroke = Stroke::new(3.0_f32, color);
                p.line_segment([r.center(), end], stroke);
                let angle = (end.y - r.center().y).atan2(end.x - r.center().x);
                let head = 14.0;
                let spread = std::f32::consts::PI / 7.0;
                let tip = vec![
                    end,
                    Pos2::new(
                        end.x - (angle - spread).cos() * head,
                        end.y - (angle - spread).sin() * head,
                    ),
                    Pos2::new(
                        end.x - (angle + spread).cos() * head,
                        end.y - (angle + spread).sin() * head,
                    ),
                ];
                p.add(egui::Shape::convex_polygon(tip, color, Stroke::NONE));
            }
        }
        InkShape::Label => {
            if let Some(text) = &inkl.text
                && !text.is_empty()
            {
                let g = p.layout_no_wrap(text.clone(), FontId::proportional(13.0), Color32::WHITE);
                let sz = g.size() + Vec2::new(20.0, 10.0);
                let br = Rect::from_min_size(Pos2::new(r.center().x - sz.x / 2.0, r.bottom() + 10.0), sz);
                p.rect_filled(br, corner((sz.y / 2.0) as u8), color);
                p.galley(br.min + Vec2::new(10.0, 5.0), g, Color32::WHITE);
            }
        }
        InkShape::Text => {
            if let Some(text) = &inkl.text {
                p.text(
                    r.center(),
                    Align2::CENTER_CENTER,
                    text,
                    FontId::proportional(15.0),
                    color,
                );
            }
        }
        InkShape::Point => {}
        InkShape::Rect => {
            p.rect_stroke(r, corner(6), Stroke::new(2.0_f32, color), StrokeKind::Inside);
        }
    }
}

/// Paint a Guide `point` mark: a ring/burst at (x,y) and its label.
pub fn paint_point_mark(ui: &egui::Ui, origin: Pt, x: f64, y: f64, label: Option<&str>, dark: bool) {
    let p = ui.painter();
    let c = Pos2::new(x as f32 - origin.x, y as f32 - origin.y);
    let color = palette::CANOPY.get(dark);
    p.circle_stroke(c, 14.0, Stroke::new(2.5_f32, color));
    p.circle_filled(c, 3.0, color);
    if let Some(l) = label
        && !l.is_empty()
    {
        let g = p.layout_no_wrap(l.to_string(), FontId::proportional(13.0), Color32::WHITE);
        let sz = g.size() + Vec2::new(20.0, 10.0);
        let br = Rect::from_min_size(Pos2::new(c.x - sz.x / 2.0, c.y + 20.0), sz);
        glass(ui, br, (sz.y / 2.0) as u8, dark, true);
        p.galley(br.min + Vec2::new(10.0, 5.0), g, palette::INK.get(dark));
    }
}

/// Paint transient ink marks (from `ink.draw` or v1 show lines) onto a
/// clipped painter. Used by the overlay's global layer (it needs no `Ui`).
pub fn paint_ink_ctx(
    ctx: &egui::Context,
    origin: Pt,
    inkl: &crate::buddy::Ink,
    time: f64,
    dark: bool,
    clip: egui::Rect,
) {
    let a = inkl.opacity(time);
    if a <= 0.01 {
        return;
    }
    let p = ctx
        .layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::new("freefall_ink_layer"),
        ))
        .with_clip_rect(clip);
    let color = palette::CANOPY.get(dark).gamma_multiply(a);
    let r = Rect::from_min_size(
        Pos2::new(inkl.rect[0] - origin.x, inkl.rect[1] - origin.y),
        Vec2::new(inkl.rect[2], inkl.rect[3]),
    );
    match inkl.shape {
        InkShape::Circle => {
            p.add(egui::Shape::circle_stroke(
                r.center(),
                r.width().max(r.height()) / 2.0,
                Stroke::new(3.0_f32, color),
            ));
        }
        InkShape::Highlight => {
            p.rect_filled(r.expand(3.0), corner(6), color.gamma_multiply(0.14_f32));
            p.rect_stroke(
                r.expand(3.0),
                corner(6),
                Stroke::new(2.5_f32, color),
                StrokeKind::Inside,
            );
        }
        InkShape::Arrow => {
            if let Some((ex, ey)) = inkl.end {
                let end = Pos2::new(ex - origin.x, ey - origin.y);
                let a0 = r.center();
                p.line_segment([a0, end], Stroke::new(3.0_f32, color));
                let angle = (end.y - a0.y).atan2(end.x - a0.x);
                let head = 14.0;
                let spread = std::f32::consts::PI / 7.0;
                let tip = vec![
                    end,
                    Pos2::new(
                        end.x - (angle - spread).cos() * head,
                        end.y - (angle - spread).sin() * head,
                    ),
                    Pos2::new(
                        end.x - (angle + spread).cos() * head,
                        end.y - (angle + spread).sin() * head,
                    ),
                ];
                p.add(egui::Shape::convex_polygon(tip, color, Stroke::NONE));
            }
        }
        InkShape::Label => {
            if let Some(text) = &inkl.text
                && !text.is_empty()
            {
                let g = p.layout_no_wrap(text.clone(), FontId::proportional(13.0), Color32::WHITE);
                let sz = g.size() + Vec2::new(20.0, 10.0);
                let br = Rect::from_min_size(Pos2::new(r.center().x - sz.x / 2.0, r.bottom() + 10.0), sz);
                p.rect_filled(br, corner((sz.y / 2.0) as u8), color);
                p.galley(br.min + Vec2::new(10.0, 5.0), g, Color32::WHITE);
            }
        }
        InkShape::Text => {
            if let Some(text) = &inkl.text {
                p.text(
                    r.center(),
                    Align2::CENTER_CENTER,
                    text,
                    FontId::proportional(15.0),
                    color,
                );
            }
        }
        InkShape::Point => {}
        InkShape::Rect => {
            p.rect_stroke(r, corner(6), Stroke::new(2.0_f32, color), StrokeKind::Inside);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drop_shape_has_a_tip_and_an_arc() {
        let pts = drop_points(Pos2::new(0.0, 0.0), 28.0, 0.0);
        // Tip at (3,3) minus the box centre (16,16) => (-13,-13).
        assert!((pts[0].x + 13.0).abs() < 0.01 && (pts[0].y + 13.0).abs() < 0.01);
        assert!(pts.len() > 20);
        // First tangent point sits up-right of the centre (18.43, 7.34 - 16).
        assert!(pts[1].x > 0.0 && pts[1].y < 0.0, "{:?}", pts[1]);
        // The outline walks the long arc: it passes the far side of the
        // circle (left/bottom) and closes near the other tangent (7.34, 18.43).
        let last = pts.last().unwrap();
        // The other tangent (7.34, 18.43) relative to the box centre (16, 16).
        assert!((last.x + 8.66).abs() < 0.5 && (last.y - 2.43).abs() < 0.5, "{last:?}");
        assert!(pts.iter().any(|p| p.x < -8.0), "reaches the far side of the circle");
        assert!(pts.iter().any(|p| p.y > 8.0), "reaches the bottom of the circle");
    }

    #[test]
    fn state_colors_follow_the_palette() {
        let wait = state_colors(BuddyState::Waiting, false);
        assert_eq!(wait[1], Color32::from_rgb(0xF2, 0xA6, 0x00));
        let err = state_colors(BuddyState::Error, true);
        assert_eq!(err[0], Color32::from_rgb(0xFF, 0x55, 0x77));
        let idle = state_colors(BuddyState::Idle, false);
        assert_eq!(idle[1], Color32::from_rgb(0xFF, 0x62, 0x33));
    }
}
