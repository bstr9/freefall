//! Painting the `draw` capability's drawings (protocol `x-draw`): shapes,
//! ink, notes and the answer card, ported from the macOS app's
//! `DrawLayer.swift`. Pure painting against an `egui::Painter` in
//! window-local logical points from board items in global points (the
//! session's coordinates: physical pixels on Windows, logical on X11).

use std::sync::Arc;

use egui::{Align2, Color32, FontId, Pos2, Rect, Stroke, StrokeKind, Vec2};

use crate::theme::{corner, palette};
use freefall_client_core::draw::{
    self, AnswerBlock, DrawBoard, DrawItem, DrawPlacement, DrawShape, arrow_control, edge_point, head_angle,
    head_corners, parse_answer,
};

/// What the user clicked on the drawing layer this frame.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DrawActions {
    /// A drawing was clicked (dismissed): its id.
    pub dismiss_id: Option<String>,
    /// The answer card's Copy button: the plain markdown text.
    pub copy_text: Option<String>,
    /// The user cleared every drawing (right click on a drawing, or a menu).
    pub clear_all: bool,
}

#[derive(Debug, Clone, Copy)]
struct View {
    origin: Pos2,
    ppp: f32,
    clip: Rect,
}

impl View {
    fn point(&self, p: (f64, f64)) -> Pos2 {
        Pos2::new(
            (p.0 as f32) / self.ppp - self.origin.x,
            (p.1 as f32) / self.ppp - self.origin.y,
        )
    }
    fn rect(&self, r: [f64; 4]) -> Rect {
        let a = self.point((r[0], r[1]));
        let b = self.point((r[0] + r[2], r[1] + r[3]));
        Rect::from_min_max(a, b)
    }
}

fn color_of(item: &DrawItem, dark: bool) -> Color32 {
    match item.color() {
        Some((r, g, b, a)) => Color32::from_rgba_unmultiplied(
            (r * 255.0).round() as u8,
            (g * 255.0).round() as u8,
            (b * 255.0).round() as u8,
            (a * 255.0).round() as u8,
        ),
        None => palette::CANOPY.get(dark),
    }
}

fn with_alpha(c: Color32, a: f32) -> Color32 {
    let a = (a * (c.a() as f32 / 255.0)).clamp(0.0, 1.0);
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), (a * 255.0).round() as u8)
}

/// Paint every drawing of `board` on this display (global points in `origin`
/// logical coordinates; `ppp` device pixel ratio). Returns what was clicked.
#[allow(clippy::too_many_arguments)]
pub fn paint(
    ctx: &egui::Context,
    board: &DrawBoard,
    origin: Pos2,
    ppp: f32,
    now: f64,
    dark: bool,
    hover: Option<&str>,
    pointer_global: Option<(f64, f64)>,
    layer_id: &str,
) -> DrawActions {
    let mut acts = DrawActions::default();
    let ppp = ppp.max(0.01);
    let screen = ctx.content_rect();
    // When this answer card was copied (flashes "Copied" for 2 s).
    let copied_at: Option<f64> = ctx.data(|d| d.get_temp::<f64>(egui::Id::new("freefall_answer_copied_at")));
    let view = View {
        origin,
        ppp,
        clip: screen,
    };
    let painter = ctx
        .layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new(layer_id)))
        .with_clip_rect(screen);
    for item in &board.items {
        let alpha = item.opacity(now) as f32;
        if alpha <= 0.001 {
            continue;
        }
        let k = item.progress(now) as f32;
        let color = color_of(item, dark);
        // Is the item on this display? Cards by their placed box, others by
        // their rect or anchor.
        let on_display = {
            let r = view.rect(item.place.rect).expand(40.0);
            screen.intersects(r) || view.rect(item.place.rect).contains(Pos2::new(0.0, 0.0))
        };
        if !on_display {
            continue;
        }
        match item.spec.shape {
            DrawShape::Card | DrawShape::Answer => {
                paint_card(
                    ctx,
                    &painter,
                    &view,
                    item,
                    alpha,
                    k,
                    dark,
                    now,
                    pointer_global,
                    copied_at,
                    &mut acts,
                );
            }
            DrawShape::Step => paint_step(&painter, &view, item, alpha, k, color, dark),
            DrawShape::Label => paint_label(
                &painter,
                item.spec.text.as_deref().unwrap_or(""),
                view.point(item.place.anchor),
                color,
                alpha,
                dark,
            ),
            DrawShape::Text => paint_text(
                &painter,
                &view,
                item.spec.text.as_deref().unwrap_or(""),
                item.place.anchor,
                color,
                alpha,
            ),
            _ => paint_shape(&painter, &view, item, alpha, k, color, dark),
        }
        // The close button on the hovered drawing.
        if hover == Some(item.id.as_str()) && !item.is_card() {
            paint_close(&painter, &view, close_rect(item), alpha, dark);
        }
    }
    acts
}

/// Paint the answer/note cards' text (with their Copy and close buttons);
/// returns the click, if any.
#[allow(clippy::too_many_arguments)]
fn paint_card(
    ctx: &egui::Context,
    painter: &egui::Painter,
    view: &View,
    item: &DrawItem,
    alpha: f32,
    _k: f32,
    dark: bool,
    now: f64,
    pointer_global: Option<(f64, f64)>,
    copied_at: Option<f64>,
    acts: &mut DrawActions,
) {
    let r = view.rect(item.place.rect);
    // Connector to the target, for cards placed at a point or element.
    if item.spec.element.is_some() || !item.spec.nums.is_empty() {
        let target = if item.spec.element.is_some() {
            view.rect(item.place.rect)
        } else {
            Rect::from_min_size(view.point(item.place.anchor), Vec2::ZERO).expand(1.0)
        };
        let from = edge_point(
            item.place.rect,
            (item.place.anchor.0, item.place.anchor.1),
            (
                item.place.rect[0] + item.place.rect[2] / 2.0,
                item.place.rect[1] + item.place.rect[3] / 2.0,
            ),
        );
        let to = edge_point(
            [
                target.min.x as f64,
                target.min.y as f64,
                target.width() as f64,
                target.height() as f64,
            ],
            from,
            (item.place.anchor.0, item.place.anchor.1),
        );
        let a = view.point(from);
        let b = view.point(to);
        if a.distance(b) > 12.0 {
            let c = with_alpha(color_of(item, dark), alpha * 0.8);
            painter.add(egui::Shape::dashed_line(&[a, b], Stroke::new(1.5_f32, c), 4.0, 4.0));
            painter.circle_filled(b, 3.0, c);
        }
    }
    // A soft shadow, the glass surface and its hairline.
    painter.rect_filled(
        r.expand(3.0).translate(Vec2::new(0.0, 4.0)),
        corner(12),
        Color32::from_black_alpha((22.0 * alpha) as u8),
    );
    let surface = with_alpha(palette::SURFACE.get(dark), alpha * 0.97);
    painter.rect_filled(r, corner(12), surface);
    painter.rect_stroke(
        r,
        corner(12),
        Stroke::new(0.6_f32, with_alpha(palette::HAIRLINE_STRONG.get(dark), alpha)),
        StrokeKind::Inside,
    );
    // Header: the Freefall mark, word, Copy and close.
    let ink = with_alpha(palette::INK.get(dark), alpha);
    let ink2 = with_alpha(palette::INK2.get(dark), alpha);
    let accent = with_alpha(color_of(item, dark), alpha);
    let header_y = r.min.y + 18.0;
    painter.circle_filled(Pos2::new(r.min.x + 18.0, header_y), 7.0, accent);
    painter.text(
        Pos2::new(r.min.x + 18.0, header_y),
        Align2::CENTER_CENTER,
        "F",
        FontId::proportional(9.0),
        Color32::WHITE,
    );
    painter.text(
        Pos2::new(r.min.x + 30.0, header_y),
        Align2::LEFT_CENTER,
        "Freefall",
        FontId::proportional(11.0),
        ink2,
    );
    let close_c = Pos2::new(r.max.x - 16.0, header_y);
    painter.line_segment(
        [close_c + Vec2::new(-4.0, -4.0), close_c + Vec2::new(4.0, 4.0)],
        Stroke::new(1.5_f32, ink2),
    );
    painter.line_segment(
        [close_c + Vec2::new(4.0, -4.0), close_c + Vec2::new(-4.0, 4.0)],
        Stroke::new(1.5_f32, ink2),
    );
    let copy_r = Rect::from_min_max(
        Pos2::new(r.max.x - 68.0, header_y - 10.0),
        Pos2::new(r.max.x - 32.0, header_y + 10.0),
    );
    if item.spec.shape == DrawShape::Answer {
        let copied = copied_at.is_some_and(|t| now - t <= 2.0);
        painter.rect_filled(copy_r, corner(10), with_alpha(palette::INK.get(dark), alpha * 0.06));
        painter.text(
            copy_r.center(),
            Align2::CENTER_CENTER,
            if copied { "Copied" } else { "Copy" },
            FontId::proportional(10.5),
            if copied {
                with_alpha(palette::LANDED.get(dark), alpha)
            } else {
                ink2
            },
        );
    }
    let text = item.spec.text.as_deref().unwrap_or("");
    let body = Rect::from_min_max(
        Pos2::new(r.min.x + 14.0, r.min.y + 30.0),
        Pos2::new(r.max.x - 14.0, r.max.y - 10.0),
    );
    if item.spec.shape == DrawShape::Answer {
        paint_answer(ctx, painter, body, text, ink, ink2, accent, dark, alpha);
    } else {
        let galley = painter.layout(text.to_string(), FontId::proportional(12.5), ink, body.width());
        painter.galley(body.min, galley, ink);
    }
    // A click on the card: Copy, close, or dismiss.
    if let Some((px, py)) = pointer_global {
        let p = view.point((px, py));
        if r.contains(p) {
            // The click is handled by the caller through `hit`; the buttons
            // here record what they mean when the pointer is over them.
            if item.spec.shape == DrawShape::Answer && copy_r.contains(p) && acts.copy_text.is_none() {
                acts.copy_text = Some(text.to_string());
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_answer(
    ctx: &egui::Context,
    painter: &egui::Painter,
    body: Rect,
    text: &str,
    ink: Color32,
    ink2: Color32,
    accent: Color32,
    dark: bool,
    alpha: f32,
) {
    let _ = ctx;
    let mut y = body.min.y;
    let width = body.width();
    let line_h = 19.0;
    for block in parse_answer(text) {
        if y > body.max.y {
            break;
        }
        match block {
            AnswerBlock::Heading { level, text } => {
                let size = if level == 1 { 15.0 } else { 13.5 };
                let g = painter.layout(text, FontId::proportional(size), ink, width);
                let h = g.size().y;
                if y + h > body.max.y + 60.0 {
                    break;
                }
                painter.galley(Pos2::new(body.min.x, y), g, ink);
                y += h + 5.0;
            }
            AnswerBlock::Paragraph(text) => {
                let g = painter.layout(text, FontId::proportional(13.0), ink, width);
                let h = g.size().y;
                painter.galley(Pos2::new(body.min.x, y), g, ink);
                y += h + 6.0;
            }
            AnswerBlock::Bullet(text) => {
                painter.circle_filled(Pos2::new(body.min.x + 3.0, y + 8.0), 2.5, accent);
                let g = painter.layout(text, FontId::proportional(13.0), ink, width - 14.0);
                let h = g.size().y;
                painter.galley(Pos2::new(body.min.x + 14.0, y), g, ink);
                y += h + 5.0;
            }
            AnswerBlock::Numbered { n, text } => {
                painter.circle_filled(Pos2::new(body.min.x + 9.0, y + 9.0), 9.0, accent);
                painter.text(
                    Pos2::new(body.min.x + 9.0, y + 9.0),
                    Align2::CENTER_CENTER,
                    format!("{n}"),
                    FontId::proportional(11.0),
                    Color32::WHITE,
                );
                let g = painter.layout(text, FontId::proportional(13.0), ink, width - 26.0);
                let h = g.size().y;
                painter.galley(Pos2::new(body.min.x + 26.0, y), g, ink);
                y += h.max(18.0) + 5.0;
            }
            AnswerBlock::Code(text) => {
                let g = painter.layout(text, FontId::monospace(11.5), ink, width - 16.0);
                let h = g.size().y + 16.0;
                let r = Rect::from_min_size(Pos2::new(body.min.x, y), Vec2::new(width, h));
                painter.rect_filled(r, corner(6), with_alpha(palette::SURFACE_SUNKEN.get(dark), alpha));
                painter.galley(Pos2::new(body.min.x + 8.0, y + 8.0), g, ink);
                y += h + 6.0;
            }
            AnswerBlock::Rule => {
                painter.line_segment(
                    [Pos2::new(body.min.x, y + 6.0), Pos2::new(body.max.x, y + 6.0)],
                    Stroke::new(0.6_f32, with_alpha(ink2, alpha * 0.4)),
                );
                y += 12.0 + 6.0;
            }
        }
        let _ = line_h;
    }
}

fn paint_label(painter: &egui::Painter, text: &str, top_center: Pos2, color: Color32, alpha: f32, _dark: bool) {
    if text.is_empty() {
        return;
    }
    let a = top_center;
    let font = FontId::proportional(12.5);
    let galley = painter.layout_no_wrap(text.to_string(), font, Color32::WHITE);
    let w = galley.size().x + 20.0 + 18.0;
    let h = galley.size().y.max(16.0) + 8.0;
    let r = Rect::from_min_size(Pos2::new(a.x - w / 2.0, a.y), Vec2::new(w, h));
    let c = with_alpha(color, alpha);
    painter.rect_filled(
        r.expand(1.0).translate(Vec2::new(0.0, 1.0)),
        corner(11),
        Color32::from_black_alpha((40.0 * alpha) as u8),
    );
    painter.rect_filled(r, corner(11), c);
    painter.rect_stroke(
        r,
        corner(11),
        Stroke::new(1.0_f32, Color32::from_white_alpha((216.0 * alpha) as u8)),
        StrokeKind::Inside,
    );
    // The Freefall mark, then the text.
    painter.circle_filled(
        Pos2::new(r.min.x + 15.0, r.center().y),
        7.0,
        with_alpha(Color32::WHITE, alpha),
    );
    painter.text(
        Pos2::new(r.min.x + 15.0, r.center().y),
        Align2::CENTER_CENTER,
        "F",
        FontId::proportional(9.0),
        c,
    );
    painter.galley(
        Pos2::new(r.min.x + 26.0, r.center().y - galley.size().y / 2.0),
        galley,
        Color32::WHITE,
    );
}

fn paint_text(painter: &egui::Painter, view: &View, text: &str, anchor: (f64, f64), color: Color32, alpha: f32) {
    let p = view.point(anchor);
    let c = with_alpha(color, alpha);
    let galley = painter.layout_no_wrap(text.to_string(), FontId::proportional(15.0), c);
    // Halo behind the words, then the Freefall mark and the text.
    let pos = Pos2::new(p.x + 18.0, p.y - galley.size().y / 2.0);
    for off in [
        Vec2::new(-1.0, 0.0),
        Vec2::new(1.0, 0.0),
        Vec2::new(0.0, -1.0),
        Vec2::new(0.0, 1.0),
    ] {
        painter.galley(
            pos + off,
            galley.clone(),
            Color32::from_black_alpha((140.0 * alpha) as u8),
        );
    }
    painter.circle_filled(p, 7.0, c);
    painter.text(p, Align2::CENTER_CENTER, "F", FontId::proportional(9.0), Color32::WHITE);
    painter.galley(pos, galley, c);
}

fn paint_step(painter: &egui::Painter, view: &View, item: &DrawItem, alpha: f32, k: f32, color: Color32, dark: bool) {
    let p = view.point(item.place.anchor);
    // A small pop: 0.6 -> 1.08 -> 1.
    let s = if k < 0.7 {
        0.6 + 0.48 * k / 0.7
    } else {
        1.08 - 0.08 * (k - 0.7) / 0.3
    };
    let d = 26.0 * s;
    let c = with_alpha(color, alpha);
    painter.circle_filled(p, d / 2.0, c);
    painter.circle_stroke(p, d / 2.0, Stroke::new(2.0_f32, with_alpha(Color32::WHITE, alpha)));
    painter.text(
        p,
        Align2::CENTER_CENTER,
        format!("{}", item.spec.step.unwrap_or(1)),
        FontId::proportional(13.0 * s),
        with_alpha(Color32::WHITE, alpha),
    );
    if let Some(label) = &item.spec.text
        && !label.is_empty()
        && k > 0.5
    {
        let size = label_size(painter, label);
        let left = Pos2::new(p.x - 13.0 - 6.0 - size.x / 2.0, p.y - size.y / 2.0);
        let show_left = left.x - size.x / 2.0 >= view.clip.min.x + 8.0;
        let top_center = if show_left {
            Pos2::new(left.x + size.x / 2.0, left.y)
        } else {
            Pos2::new(p.x + 13.0 + 6.0 + size.x / 2.0 + size.x / 2.0, p.y - size.y / 2.0)
        };
        paint_label(painter, label, top_center, color, alpha, dark);
    }
}

fn label_size(painter: &egui::Painter, text: &str) -> Vec2 {
    let g = painter.layout_no_wrap(text.to_string(), FontId::proportional(12.5), Color32::WHITE);
    Vec2::new(g.size().x + 38.0, g.size().y.max(16.0) + 8.0)
}

/// Where a shape's label goes (local logical points): beside it (right),
/// else below, else above.
fn label_pos_local(item: &DrawItem, view: &View, size: Vec2) -> Pos2 {
    let p = &item.place;
    match item.spec.shape {
        DrawShape::Arrow | DrawShape::Line => {
            let a = p.points.first().copied().unwrap_or(p.anchor);
            let b = p.points.last().copied().unwrap_or(p.anchor);
            let up = a.1 <= b.1;
            let y = if up { a.1 - size.y as f64 - 8.0 } else { a.1 + 8.0 };
            view.point((a.0, y))
        }
        _ => {
            let rect = view.rect(p.rect);
            let right = Pos2::new(rect.max.x + 10.0 + size.x / 2.0, rect.center().y - size.y / 2.0);
            if right.x + size.x / 2.0 <= view.clip.max.x - 8.0 {
                right
            } else {
                let below = rect.max.y + 8.0;
                let y = if below + size.y + 8.0 > view.clip.max.y {
                    rect.min.y - size.y - 8.0
                } else {
                    below
                };
                Pos2::new(rect.center().x, y)
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_shape(painter: &egui::Painter, view: &View, item: &DrawItem, alpha: f32, k: f32, color: Color32, dark: bool) {
    let c = with_alpha(color, alpha);
    let w = item.line_width();
    let r = view.rect(item.place.rect);
    let is_ink = item.spec.shape.is_ink();
    match item.spec.shape {
        DrawShape::Box | DrawShape::Highlight => {
            let cr = (r.width().min(r.height()) / 3.0).min(8.0);
            let halo = with_alpha(color, alpha * 0.25);
            painter.rect_stroke(r, corner(cr as u8), Stroke::new(w + 4.0_f32, halo), StrokeKind::Middle);
            painter.rect_stroke(r, corner(cr as u8), Stroke::new(w, c), StrokeKind::Middle);
            if k >= 1.0 {
                painter.rect_filled(r, corner(cr as u8), with_alpha(color, alpha * 0.08));
            }
        }
        DrawShape::Circle | DrawShape::Ellipse => {
            let ctr = r.center();
            let (rx, ry) = (r.width() / 2.0, r.height() / 2.0);
            let n = 72usize;
            let steps = ((n as f32 * k).ceil() as usize).max(1);
            let pts: Vec<Pos2> = (0..=steps.min(n))
                .map(|i| {
                    let a = -std::f32::consts::FRAC_PI_2 + std::f32::consts::TAU * (i as f32 / n as f32) * k;
                    Pos2::new(ctr.x + rx * a.cos(), ctr.y + ry * a.sin())
                })
                .collect();
            painter.add(egui::Shape::line(
                pts.clone(),
                Stroke::new(w + 4.0_f32, with_alpha(color, alpha * 0.25)),
            ));
            painter.add(egui::Shape::line(pts, Stroke::new(w, c)));
        }
        DrawShape::Line => {
            if let (Some(a), Some(b)) = (item.place.points.first(), item.place.points.last()) {
                let (a, b) = (view.point(*a), view.point(*b));
                let end = Pos2::new(a.x + (b.x - a.x) * k, a.y + (b.y - a.y) * k);
                painter.line_segment([a, end], Stroke::new(w + 3.0_f32, with_alpha(color, alpha * 0.25)));
                painter.line_segment([a, end], Stroke::new(w, c));
            }
        }
        DrawShape::Arrow => {
            if let (Some(&a), Some(&b)) = (item.place.points.first(), item.place.points.last()) {
                let ctrl = arrow_control(a, b, item.spec.straight);
                let steps = ((16.0 * k).ceil() as usize).max(1);
                let mut pts = Vec::new();
                for i in 0..=steps {
                    let u = i as f64 / 16.0;
                    let p = match ctrl {
                        Some(cc) => (
                            (1.0 - u) * (1.0 - u) * a.0 + 2.0 * (1.0 - u) * u * cc.0 + u * u * b.0,
                            (1.0 - u) * (1.0 - u) * a.1 + 2.0 * (1.0 - u) * u * cc.1 + u * u * b.1,
                        ),
                        None => (a.0 + (b.0 - a.0) * u, a.1 + (b.1 - a.1) * u),
                    };
                    pts.push(view.point(p));
                }
                painter.add(egui::Shape::line(
                    pts.clone(),
                    Stroke::new(w + 3.0_f32, with_alpha(color, alpha * 0.25)),
                ));
                painter.add(egui::Shape::line(pts, Stroke::new(w, c)));
                if k > 0.8 {
                    let tip = view.point(b);
                    let angle = head_angle(a, b, ctrl) as f32;
                    let size = 11.0 + w as f64 * 1.6;
                    let (l, rt) = head_corners(b, angle as f64, size);
                    let head = vec![tip, view.point(l), view.point(rt)];
                    painter.add(egui::Shape::convex_polygon(
                        head,
                        with_alpha(color, alpha * ((k - 0.8) / 0.2).min(1.0)),
                        Stroke::NONE,
                    ));
                }
            }
        }
        DrawShape::Stroke | DrawShape::Pen | DrawShape::Marker | DrawShape::Erase => {
            let pts = &item.place.points;
            if pts.len() < 2 {
                return;
            }
            // Walk the path by length up to the drawn fraction `k`.
            let local: Vec<Pos2> = pts.iter().map(|p| view.point(*p)).collect();
            let total: f32 = local.windows(2).map(|w| w[0].distance(w[1])).sum();
            let mut left = total * k.clamp(0.0, 1.0);
            let mut drawn = vec![local[0]];
            for wv in local.windows(2) {
                let d = wv[0].distance(wv[1]);
                if left >= d {
                    drawn.push(wv[1]);
                    left -= d;
                } else {
                    let t = if d > 0.0 { left / d } else { 0.0 };
                    drawn.push(wv[0] + (wv[1] - wv[0]) * t);
                    break;
                }
            }
            let stroke = if item.spec.shape == DrawShape::Marker {
                Stroke::new(w, with_alpha(color, alpha * 0.38))
            } else {
                Stroke::new(w, c)
            };
            if item.spec.shape != DrawShape::Marker {
                painter.add(egui::Shape::line(
                    drawn.clone(),
                    Stroke::new(w + 4.0_f32, with_alpha(color, alpha * 0.25)),
                ));
            }
            painter.add(egui::Shape::line(drawn, stroke));
        }
        _ => {}
    }
    // The shape's label pill, once the stroke is mostly drawn.
    if let Some(label) = &item.spec.text
        && !label.is_empty()
        && !matches!(item.spec.shape, DrawShape::Step | DrawShape::Label | DrawShape::Text)
    {
        let a = ((k - 0.6) / 0.4).clamp(0.0, 1.0) * alpha;
        if k > 0.6 {
            let size = label_size(painter, label);
            let top = label_pos_local(item, view, size);
            paint_label(painter, label, top, color, a, dark);
        }
    }
    let _ = (is_ink, dark);
}

fn paint_close(painter: &egui::Painter, view: &View, global: [f64; 4], alpha: f32, dark: bool) {
    let r = view.rect(global);
    painter.circle_filled(r.center(), 9.0, with_alpha(palette::SURFACE.get(dark), alpha * 0.95));
    painter.circle_stroke(
        r.center(),
        9.0,
        Stroke::new(0.6_f32, with_alpha(palette::HAIRLINE_STRONG.get(dark), alpha)),
    );
    let ink = with_alpha(palette::INK.get(dark), alpha * 0.8);
    let c = r.center();
    painter.line_segment(
        [c + Vec2::new(-3.0, -3.0), c + Vec2::new(3.0, 3.0)],
        Stroke::new(1.6_f32, ink),
    );
    painter.line_segment(
        [c + Vec2::new(3.0, -3.0), c + Vec2::new(-3.0, 3.0)],
        Stroke::new(1.6_f32, ink),
    );
}

/// The close button of a drawing, in global points.
pub fn close_rect(item: &DrawItem) -> [f64; 4] {
    let a = match item.spec.shape {
        DrawShape::Arrow | DrawShape::Line => item.place.points.first().copied().unwrap_or(item.place.anchor),
        DrawShape::Step | DrawShape::Label | DrawShape::Text => {
            (item.place.anchor.0 + 14.0, item.place.anchor.1 - 14.0)
        }
        _ => (item.place.rect[0] + item.place.rect[2], item.place.rect[1]),
    };
    [a.0 - 9.0, a.1 - 9.0, 18.0, 18.0]
}

/// What is under a pointer in global points: the id of a drawing or its
/// close button. Cards take the whole box; shapes their outline, label or
/// close button.
pub fn hit(board: &DrawBoard, pointer: (f64, f64), now: f64, hover: Option<&str>) -> Option<String> {
    if let Some(h) = hover
        && let Some(it) = board.items.iter().find(|i| i.id == h)
        && !it.is_card()
    {
        let r = close_rect(it);
        if pointer.0 >= r[0] - 3.0
            && pointer.0 <= r[0] + r[2] + 3.0
            && pointer.1 >= r[1] - 3.0
            && pointer.1 <= r[1] + r[3] + 3.0
        {
            return Some(it.id.clone());
        }
    }
    board.hit(pointer, now).map(|it| it.id.clone())
}

/// Whether a click at `pointer` is on a card's Copy button (an answer card).
pub fn is_copy_click(board: &DrawBoard, pointer: (f64, f64), now: f64) -> Option<String> {
    let it = board.hit(pointer, now)?;
    if it.spec.shape != DrawShape::Answer {
        return None;
    }
    let r = it.place.rect;
    let copy = [r[0] + r[2] - 68.0, r[1] + 8.0, 36.0, 20.0];
    (pointer.0 >= copy[0] && pointer.0 <= copy[0] + copy[2] && pointer.1 >= copy[1] && pointer.1 <= copy[1] + copy[3])
        .then(|| it.spec.text.clone().unwrap_or_default())
}

/// Whether a click at `pointer` is on the given drawing's close button.
pub fn is_close_click(board: &DrawBoard, id: &str, pointer: (f64, f64)) -> bool {
    let Some(it) = board.items.iter().find(|i| i.id == id && !i.is_card()) else {
        return false;
    };
    let r = close_rect(it);
    pointer.0 >= r[0] - 3.0
        && pointer.0 <= r[0] + r[2] + 3.0
        && pointer.1 >= r[1] - 3.0
        && pointer.1 <= r[1] + r[3] + 3.0
}

/// The label/answer plain text as the Copy button writes it.
pub fn plain_answer(text: &str) -> String {
    text.trim().to_string()
}

/// Re-export for the native app's size estimates.
pub fn item_rect(item: &DrawItem) -> DrawPlacement {
    item.place.clone()
}

/// Unused import guard: `draw` is the core's module; keep the path explicit.
pub fn shape_name(shape: DrawShape) -> &'static str {
    let _ = draw::DrawShape::Box;
    shape.name()
}

#[allow(dead_code)]
fn _unused(_: Arc<()>) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_close_button_is_the_top_right_corner() {
        let spec = draw::parse_draw(r#"box 10 10 50 50"#, None, None, None).unwrap();
        let place = DrawPlacement {
            rect: [10.0, 20.0, 30.0, 40.0],
            points: Vec::new(),
            anchor: (25.0, 60.0),
        };
        let item = DrawItem::new("a".into(), spec, place, 0.0, draw::LIFE_SECONDS, 0.45);
        let r = close_rect(&item);
        assert_eq!(r, [31.0, 11.0, 18.0, 18.0]);
    }

    #[test]
    fn hit_prefers_the_hovered_close_button_and_the_topmost_drawing() {
        let mut board = DrawBoard::new();
        let spec = draw::parse_draw(r#"box 10 10 50 50 @a"#, None, None, None).unwrap();
        let place = DrawPlacement {
            rect: [0.0, 0.0, 60.0, 60.0],
            points: Vec::new(),
            anchor: (0.0, 0.0),
        };
        board
            .add(DrawItem::new("a".into(), spec, place, 0.0, draw::LIFE_SECONDS, 0.0))
            .unwrap();
        // On the outline: hit; in the hollow centre: nothing.
        assert_eq!(hit(&board, (0.0, 0.0), 1.0, None).as_deref(), Some("a"));
        assert!(hit(&board, (30.0, 30.0), 1.0, None).is_none());
        // The hovered drawing's close button is its top-right corner (+-9).
        assert!(is_close_click(&board, "a", (60.0, 0.0)));
        assert!(!is_close_click(&board, "a", (5.0, 5.0)));
        // With a hover, a click on the close button or the outline is the drawing.
        assert_eq!(hit(&board, (60.0, 0.0), 1.0, Some("a")).as_deref(), Some("a"));
        assert_eq!(hit(&board, (0.0, 0.0), 1.0, Some("a")).as_deref(), Some("a"));
    }
}
