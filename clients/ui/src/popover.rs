//! The popover panel: header, ask field, mode selector, Now (steps), answer
//! card, Recent list and footer, ported from `PopoverView.swift` and
//! `Components.swift` of the macOS app.

use egui::{
    Align, Color32, CornerRadius, FontId, Layout, Margin, RichText, ScrollArea, Sense, Stroke, StrokeKind, Ui, Vec2,
};

use crate::buddy::BuddyState;
use crate::overlay::{OverlayActions, paint_buddy};
use crate::theme::{corner, palette, radius};
use crate::ui_state::{
    AnswerKind, AppState, ConnectionStatus, RecentItem, StatusDot, Step, StepStatus, TaskRecord, ago_text,
    elapsed_text, mode_note, mode_title,
};
use freefall_client_core::protocol::Mode;

/// Intents the popover emits to the native app.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PopoverActions {
    pub ask: Option<String>,
    pub stop: bool,
    pub reconnect: bool,
    pub mode_changed: Option<Mode>,
    pub drive_consent_changed: bool,
    pub dismiss_answer: bool,
    pub copy_answer: bool,
    pub open_history: bool,
    pub close_history: bool,
    pub open_settings: bool,
    pub close_settings: bool,
    pub quit: bool,
    pub target_app_changed: bool,
    pub brain_url_changed: bool,
    /// Model, key, voice or safety changes: save and restart the session
    /// (and the bundled brain when its model or key changed).
    pub settings_changed: bool,
    /// The model or key changed: the brain this UI started must restart.
    pub restart_brain: bool,
    /// The talk button: start listening (Some(true)) or stop (Some(false)).
    pub talk: Option<bool>,
    /// The answer card's "Type it" button: `answer.insert` into the focused field.
    pub insert_answer: bool,
    /// Replay a finished task from the Recent list in dry-run (task.activate).
    pub replay_task: Option<String>,
    /// Live mode switch: Some(true) start, Some(false) stop.
    pub live: Option<bool>,
    /// Memory cleared from Settings.
    pub clear_memory: bool,
    /// The explicit Run button for a saved routine (`run <name>`, routine_only).
    pub run_routine: Option<String>,
    /// Save the offered routine candidate under this name.
    pub save_routine: Option<String>,
    /// Dismiss the offered routine candidate.
    pub dismiss_routine: bool,
    /// Remove a saved routine by name (Settings).
    pub remove_routine: Option<String>,
    /// Per-app notes: add (app, note) or remove an app's notes.
    pub add_note: Option<(String, String)>,
    /// Remove every note for an app (asks first in the UI).
    pub remove_note: Option<String>,
    /// Reopen the first-run onboarding (Settings > General).
    pub run_onboarding: bool,
    /// Close the onboarding window.
    pub close_onboarding: bool,
    /// Next / Back page of the onboarding.
    pub onboarding_next: bool,
    pub onboarding_back: bool,
    /// "Copy a report": the app builds the report and copies it.
    pub copy_report: bool,
    /// "Check for updates": asks the brain for a newer release.
    pub check_updates: bool,
    /// Launch at login changed: the platform layer applies it.
    pub launch_at_login_changed: bool,
    /// Shortcuts changed: the platform layer registers them again.
    pub shortcuts_changed: bool,
    /// Microphone changed: the next talk uses it.
    pub microphone_changed: bool,
}

/// Fixed width of the popover (points), matching the macOS app.
pub const POPOVER_WIDTH: f32 = 360.0;

fn t(size: f32, _strong: bool) -> FontId {
    FontId::proportional(size)
}

/// A small "F" disc mark (the Drop as a brand mark).
fn drop_mark(ui: &mut Ui, size: f32, dark: bool) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let p = ui.painter();
    let c = rect.center();
    // A simple triangular drop with the canopy gradient's mid colour.
    let pts = vec![
        egui::Pos2::new(c.x - size * 0.42, c.y - size * 0.42),
        egui::Pos2::new(c.x + size * 0.38, c.y - size * 0.08),
        egui::Pos2::new(c.x + size * 0.05, c.y + size * 0.38),
        egui::Pos2::new(c.x - size * 0.18, c.y + size * 0.05),
    ];
    p.add(egui::Shape::convex_polygon(
        pts,
        palette::CANOPY.get(dark),
        Stroke::new(1.0_f32, Color32::from_white_alpha(230)),
    ));
}

fn status_color(dot: StatusDot, dark: bool) -> Color32 {
    match dot {
        StatusDot::Ok => palette::LANDED.get(dark),
        StatusDot::Hold => palette::HOLD.get(dark),
        StatusDot::Error => palette::CUTAWAY.get(dark),
        StatusDot::Muted => palette::INK3.get(dark),
    }
}

/// One clickable pill-text button ("Cancel", "Now", "Dismiss", "Copy"...).
fn pill_button(ui: &mut Ui, text: &str, accent: bool, filled: bool, dark: bool) -> egui::Response {
    let font = FontId::proportional(12.5);
    let color = if accent {
        palette::CANOPY.get(dark)
    } else {
        palette::INK.get(dark)
    };
    let galley = ui.painter().layout_no_wrap(text.to_string(), font, color);
    let w = galley.size().x + 18.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 22.0), Sense::click());
    let bg = if filled {
        palette::INK
            .get(dark)
            .gamma_multiply(if resp.hovered() { 0.14 } else { 0.07 })
    } else if resp.hovered() {
        palette::INK.get(dark).gamma_multiply(0.06_f32)
    } else {
        Color32::TRANSPARENT
    };
    if bg != Color32::TRANSPARENT {
        ui.painter().rect_filled(rect, corner(11), bg);
    }
    ui.painter().galley(
        egui::Pos2::new(
            rect.center().x - galley.size().x / 2.0,
            rect.center().y - galley.size().y / 2.0,
        ),
        galley,
        color,
    );
    resp
}

fn link_button(ui: &mut Ui, text: &str, dark: bool) -> egui::Response {
    let color = palette::INK2.get(dark);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), FontId::proportional(12.0), color);
    let (rect, resp) = ui.allocate_exact_size(galley.size() + Vec2::new(4.0, 4.0), Sense::click());
    let c = if resp.hovered() { palette::INK.get(dark) } else { color };
    ui.painter().text(
        rect.left_center() + Vec2::new(2.0, 0.0),
        egui::Align2::LEFT_CENTER,
        text,
        FontId::proportional(12.0),
        c,
    );
    resp
}

fn section_header(ui: &mut Ui, text: &str, dark: bool) {
    ui.label(
        RichText::new(text)
            .font(FontId::proportional(11.0))
            .color(palette::INK3.get(dark)),
    );
}

fn card_frame(dark: bool) -> egui::Frame {
    egui::Frame::NONE
        .fill(palette::SURFACE_SUNKEN.get(dark))
        .corner_radius(corner(radius::CARD))
        .inner_margin(Margin::same(10))
}

/// Step glyph: check, pulsing dot, ring, hollow circle or x.
fn step_glyph(ui: &mut Ui, status: StepStatus, time: f64, dark: bool) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
    let p = ui.painter();
    let c = rect.center();
    let canopy = palette::CANOPY.get(dark);
    match status {
        StepStatus::Done => {
            p.circle_filled(c, 8.0, palette::CANOPY_SOFT.get(dark));
            p.text(c, egui::Align2::CENTER_CENTER, "✓", FontId::proportional(9.5), canopy);
        }
        StepStatus::Active => {
            p.circle_filled(c, 8.0, palette::CANOPY_SOFT.get(dark));
            let a = 0.5 + 0.5 * (time * 4.0).cos() as f32;
            p.circle_filled(c, 3.0, canopy.gamma_multiply(a));
        }
        StepStatus::Waiting => {
            p.circle_stroke(c, 6.0, Stroke::new(2.0_f32, palette::HOLD.get(dark)));
        }
        StepStatus::Todo => {
            p.circle_stroke(c, 6.5, Stroke::new(1.0_f32, palette::INK3.get(dark)));
        }
        StepStatus::Failed => {
            p.circle_filled(c, 8.0, palette::CUTAWAY.get(dark).gamma_multiply(0.14_f32));
            p.text(
                c,
                egui::Align2::CENTER_CENTER,
                "✕",
                FontId::proportional(9.5),
                palette::CUTAWAY.get(dark),
            );
        }
    }
}

/// Segmented control: Dry-run | Background | Drive | Guide.
fn mode_segments(ui: &mut Ui, state: &mut AppState, actions: &mut PopoverActions, dark: bool) {
    let modes = [Mode::DryRun, Mode::Background, Mode::Drive, Mode::Guide];
    let current = state.settings.mode;
    let full_w = ui.available_width();
    let (track, _) = ui.allocate_exact_size(Vec2::new(full_w, 28.0), Sense::hover());
    ui.painter()
        .rect_filled(track, corner(9), palette::SURFACE_SUNKEN.get(dark));
    let inner = track.shrink(2.0);
    let seg_w = inner.width() / modes.len() as f32;
    for (i, m) in modes.iter().enumerate() {
        let disabled = *m == Mode::Drive && !state.settings.drive_consent;
        let r = egui::Rect::from_min_size(
            egui::Pos2::new(inner.left() + seg_w * i as f32, inner.top()),
            Vec2::new(seg_w, inner.height()),
        );
        let resp = ui.interact(r, ui.id().with(("mode", i)), Sense::click());
        if current == *m {
            ui.painter().rect_filled(r, corner(7), palette::SURFACE.get(dark));
            ui.painter().rect_stroke(
                r,
                corner(7),
                Stroke::new(0.5_f32, palette::HAIRLINE_STRONG.get(dark)),
                StrokeKind::Inside,
            );
        }
        let color = if disabled {
            palette::INK3.get(dark)
        } else {
            palette::INK.get(dark)
        };
        ui.painter().text(
            r.center(),
            egui::Align2::CENTER_CENTER,
            mode_title(*m),
            FontId::proportional(12.0),
            color,
        );
        if resp.clicked() && !disabled && current != *m {
            state.settings.mode = *m;
            actions.mode_changed = Some(*m);
        }
        if resp.hovered() {
            let tip = if disabled {
                "Turn on Allow Drive mode in Settings first".to_string()
            } else {
                mode_note(*m).to_string()
            };
            resp.on_hover_text(tip);
        }
    }
}

/// Paint the popover contents (the root window body). Returns the actions
/// the native app should run (ask, stop, mode change...).
pub fn draw_popover(ui: &mut Ui, state: &mut AppState, actions: &mut PopoverActions) {
    let dark = ui.visuals().dark_mode;
    let time = state.now();
    let ink = palette::INK.get(dark);
    let ink2 = palette::INK2.get(dark);
    let ink3 = palette::INK3.get(dark);
    let hairline = palette::HAIRLINE.get(dark);

    // Header.
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(8.0, 0.0);
        drop_mark(ui, 16.0, dark);
        ui.label(
            RichText::new("Freefall")
                .font(FontId::proportional(15.0))
                .strong()
                .color(ink),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let gear = link_button(ui, "⚙", dark);
            if gear.clicked() {
                actions.open_settings = true;
            }
            let (text, dot) = state.status_text();
            ui.label(RichText::new(text).font(FontId::proportional(11.0)).color(ink2));
            let (r, _) = ui.allocate_exact_size(Vec2::splat(6.0), Sense::hover());
            ui.painter().circle_filled(r.center(), 3.0, status_color(dot, dark));
        });
    });
    ui.add_space(10.0);

    // Brain problem note + Retry.
    if state.status == ConnectionStatus::Unreachable && !state.status_note.is_empty() {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(format!("⚠ {}", state.status_note))
                    .font(FontId::proportional(12.0))
                    .color(palette::CUTAWAY.get(dark)),
            );
            if link_button(ui, "Retry", dark).clicked() {
                actions.reconnect = true;
            }
        });
        ui.add_space(8.0);
    } else if state.status == ConnectionStatus::Connecting {
        ui.label(
            RichText::new("Connecting to the brain…")
                .font(FontId::proportional(12.0))
                .color(ink2),
        );
        ui.add_space(8.0);
    }

    // Ask field.
    let field = egui::Frame::NONE
        .fill(palette::SURFACE_SUNKEN.get(dark))
        .corner_radius(corner(radius::FIELD))
        .inner_margin(Margin::symmetric(8, 6))
        .stroke(Stroke::new(14.0_f32.max(0.6), hairline));
    field.show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(8.0, 0.0);
            // Push to talk: click to start listening, click again to stop
            // (or hold the talk shortcut, Ctrl+Shift+M).
            let listening = state.listening;
            let (mr, talk) = ui.allocate_exact_size(Vec2::new(28.0, 28.0), Sense::click());
            if listening {
                ui.painter().circle_filled(mr.center(), 13.5, palette::CANOPY.get(dark));
            } else {
                ui.painter()
                    .circle_stroke(mr.center(), 13.5, Stroke::new(1.2_f32, palette::CANOPY.get(dark)));
            }
            ui.painter().text(
                mr.center(),
                egui::Align2::CENTER_CENTER,
                "🎤",
                FontId::proportional(12.0),
                if listening {
                    Color32::WHITE
                } else {
                    palette::CANOPY.get(dark)
                },
            );
            if talk.clicked() {
                actions.talk = Some(!listening);
            }
            talk.on_hover_text(if listening {
                "Stop listening and send the recording"
            } else {
                "Talk: click to start (or hold Ctrl+Shift+M), click again to send"
            });
            let edit = egui::TextEdit::singleline(&mut state.draft)
                .hint_text("Ask Freefall to do something")
                .frame(false)
                .desired_width(ui.available_width() - 10.0)
                .font(FontId::proportional(13.0));
            let resp = ui.add(edit);
            if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                if let Some(text) = state.submit_draft() {
                    actions.ask = Some(text);
                }
                resp.request_focus();
            }
        });
    });
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        if state.listening {
            ui.label(
                RichText::new("Listening… click the mic again to send")
                    .font(FontId::proportional(11.0))
                    .color(palette::CANOPY.get(dark)),
            );
        } else {
            ui.label(
                RichText::new("Hold Ctrl+Shift+M (or the mic) to talk")
                    .font(FontId::proportional(11.0))
                    .color(ink2),
            );
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(
                RichText::new("Instant: \u{201c}scroll down\u{201d}")
                    .font(FontId::proportional(11.0))
                    .color(ink3),
            );
        });
    });
    ui.add_space(10.0);

    // Mode selector and note.
    mode_segments(ui, state, actions, dark);
    ui.add_space(7.0);
    ui.label(
        RichText::new(mode_note(state.settings.mode))
            .font(FontId::proportional(12.0))
            .color(ink2),
    );
    // The picked model needs a key and has none: say so and offer Settings.
    if let Some(name) = state.key_missing() {
        ui.add_space(8.0);
        card_frame(dark).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(format!("{name} needs a key before it can work."))
                        .font(FontId::proportional(12.0))
                        .color(palette::HOLD.get(dark)),
                );
                if link_button(ui, "Open Settings", dark).clicked() {
                    actions.open_settings = true;
                }
            });
        });
    }
    // A routine candidate (Private mode, successful user task): offer it for
    // review and explicit saving; nothing is saved until the user names it.
    if let Some((title, plan)) = state.routine_candidate.clone() {
        ui.add_space(8.0);
        card_frame(dark).show(ui, |ui| {
            ui.horizontal(|ui| {
                section_header(ui, "SAVE AS A ROUTINE?", dark);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if link_button(ui, "Not now", dark).clicked() {
                        actions.dismiss_routine = true;
                    }
                });
            });
            ui.label(
                RichText::new(format!(
                    "{title} — {} step(s) in {}: replays the same clicks and typed word without a model; a changed screen hands the rest to the planner.",
                    plan.steps.len(),
                    plan.target
                ))
                .font(FontId::proportional(11.5))
                .color(ink2),
            );
            for (i, step) in plan.steps.iter().enumerate() {
                ui.label(
                    RichText::new(format!(
                        "{}. {}",
                        i + 1,
                        freefall_client_core::routines::step_words(step)
                    ))
                    .font(FontId::proportional(11.5))
                    .color(ink2),
                );
            }
            ui.add_space(4.0);
            let key = egui::Id::new("freefall_routine_name");
            let mut name: String = ui.data_mut(|d| d.get_temp(key).unwrap_or_default());
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut name)
                        .hint_text("Name, e.g. weekly report")
                        .desired_width(170.0),
                );
                ui.data_mut(|d| d.insert_temp(key, name.clone()));
                if pill_button(ui, "Save routine", true, false, dark).clicked() && !name.trim().is_empty() {
                    actions.save_routine = Some(name.trim().to_string());
                }
            });
            if let Some(err) = &state.notes_error {
                ui.label(
                    RichText::new(err)
                        .font(FontId::proportional(11.0))
                        .color(palette::CUTAWAY.get(dark)),
                );
            }
            ui.label(
                RichText::new("Say or type \u{201c}run <name>\u{201d} in the same target app. Secrets are never saved.")
                    .font(FontId::proportional(11.0))
                    .color(ink3),
            );
        });
    }
    // Live mode: the mic streams continuously to a live model that watches
    // the screen and acts through the same safety gate and modes.
    ui.add_space(8.0);
    {
        let live = state.live;
        card_frame(dark).show(ui, |ui| {
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(Vec2::splat(6.0), Sense::hover());
                let dot = if live {
                    palette::CANOPY.get(dark)
                } else {
                    palette::INK3.get(dark)
                };
                ui.painter().circle_filled(r.center(), 3.0, dot);
                ui.label(
                    RichText::new("Live")
                        .font(FontId::proportional(12.5))
                        .strong()
                        .color(ink),
                );
                let detail = if live {
                    state
                        .live_detail
                        .clone()
                        .unwrap_or_else(|| "Listening and watching".into())
                } else {
                    "Talk while it watches and acts".into()
                };
                ui.label(RichText::new(detail).font(FontId::proportional(11.0)).color(ink2));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let label = if live { "Stop" } else { "Start" };
                    if pill_button(ui, label, live, true, dark).clicked() {
                        actions.live = Some(!live);
                    }
                });
            });
            if live {
                if let Some(who) = &state.live_who {
                    ui.label(
                        RichText::new(format!("{who} is speaking…"))
                            .font(FontId::proportional(11.0))
                            .color(palette::HOLD.get(dark)),
                    );
                }
                if let Some((role, text, final_)) = &state.live_transcript {
                    ui.label(
                        RichText::new(format!(
                            "{}: {}{}",
                            if role == "user" { "You" } else { "Freefall" },
                            text,
                            if *final_ { "" } else { "…" }
                        ))
                        .font(FontId::proportional(11.5))
                        .color(ink2),
                    );
                }
            }
        });
    }
    ui.add_space(10.0);
    ui.separator();
    ui.add_space(8.0);

    // Answer card.
    if let Some(ans) = state.answer.clone() {
        card_frame(dark).show(ui, |ui| {
            ui.horizontal(|ui| {
                let title = match ans.kind {
                    AnswerKind::Say => "Answer",
                    AnswerKind::Problem => "What happened",
                };
                section_header(ui, title, dark);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if link_button(ui, "Dismiss", dark).clicked() {
                        actions.dismiss_answer = true;
                    }
                });
            });
            ui.add_space(4.0);
            ui.label(
                RichText::new(ans.text.clone())
                    .font(FontId::proportional(13.0))
                    .color(ink),
            );
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if pill_button(ui, "Copy", false, false, dark).clicked() {
                    actions.copy_answer = true;
                }
                if pill_button(ui, "Type it", false, false, dark)
                    .on_hover_text("Type the answer into the field focused in the app (asks first)")
                    .clicked()
                {
                    actions.insert_answer = true;
                }
            });
            if actions.dismiss_answer {
                state.answer = None;
            }
        });
        ui.add_space(8.0);
    }

    // Now: the active task with its steps.
    if let Some(task) = state.current().cloned() {
        ui.horizontal(|ui| {
            section_header(ui, "Now", dark);
        });
        card_frame(dark).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(task.title.clone())
                        .font(FontId::proportional(13.0))
                        .strong()
                        .color(ink),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if pill_button(ui, "■ Stop", false, true, dark).clicked() {
                        actions.stop = true;
                    }
                    ui.label(
                        RichText::new(elapsed_text(task.duration(time)))
                            .font(FontId::monospace(11.0))
                            .color(ink2),
                    );
                });
            });
            ui.add_space(6.0);
            for (i, step) in task.steps.iter().enumerate() {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(8.0, 0.0);
                    step_glyph(ui, step.status, time, dark);
                    let strong = matches!(step.status, StepStatus::Active | StepStatus::Waiting);
                    let color = if step.status == StepStatus::Todo { ink3 } else { ink };
                    let mut rt = RichText::new(step.text.clone())
                        .font(FontId::proportional(13.0))
                        .color(color);
                    if strong {
                        rt = rt.strong();
                    }
                    ui.label(rt);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if step.status == StepStatus::Waiting {
                            ui.label(
                                RichText::new("waiting")
                                    .font(FontId::monospace(11.0))
                                    .color(palette::HOLD.get(dark)),
                            );
                        } else if step.total_ms() > 0.0 {
                            ui.label(
                                RichText::new(format!("{:.1} s", step.total_ms() / 1000.0))
                                    .font(FontId::monospace(11.0))
                                    .color(ink3),
                            );
                        }
                    });
                });
                let _ = i;
                ui.add_space(2.0);
            }
        });
        ui.add_space(8.0);
    }

    // Saved routines: one Run button each (sets routine_only: a stale name
    // is refused instead of becoming a new prompt).
    let routine_names = state.routine_names();
    if !routine_names.is_empty() {
        ui.horizontal(|ui| {
            section_header(ui, "ROUTINES", dark);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if link_button(ui, "Manage", dark).clicked() {
                    actions.open_settings = true;
                }
            });
        });
        card_frame(dark).show(ui, |ui| {
            for (i, name) in routine_names.iter().enumerate() {
                if i > 0 {
                    ui.add_space(2.0);
                }
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("run {name}"))
                            .font(FontId::proportional(12.5))
                            .color(ink),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if pill_button(ui, "Run", false, false, dark).clicked() {
                            actions.run_routine = Some(name.clone());
                        }
                    });
                });
            }
        });
        ui.add_space(8.0);
    }

    // Recent list.
    let recent = state.recent(4);
    ui.horizontal(|ui| {
        section_header(ui, "Recent", dark);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if link_button(ui, "See all", dark).clicked() {
                actions.open_history = true;
            }
        });
    });
    if recent.is_empty() {
        ui.label(
            RichText::new("Nothing yet. Ask for something above.")
                .font(FontId::proportional(12.0))
                .color(ink2),
        );
    } else {
        for item in &recent {
            let RecentItem {
                title,
                landed,
                duration,
                started,
                run,
            } = item.clone();
            let row = ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 0.0);
                step_glyph(
                    ui,
                    if landed { StepStatus::Done } else { StepStatus::Failed },
                    time,
                    dark,
                );
                ui.label(RichText::new(&title).font(FontId::proportional(13.0)).color(ink));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(ago_text(started, time))
                            .font(FontId::proportional(11.0))
                            .color(ink3),
                    );
                    ui.label(
                        RichText::new(format!("{:.0}s", duration))
                            .font(FontId::monospace(11.0))
                            .color(ink3),
                    );
                });
            });
            let resp = row.response.interact(Sense::click());
            if resp.clicked() && !run.is_empty() {
                actions.replay_task = Some(run.clone());
            }
            resp.on_hover_text("Ask again");
            ui.add_space(2.0);
        }
    }

    ui.add_space(8.0);
    ui.separator();
    ui.add_space(6.0);
    // Footer.
    ui.horizontal(|ui| {
        if link_button(ui, "History", dark).clicked() {
            actions.open_history = true;
        }
        if link_button(ui, "Settings", dark).clicked() {
            actions.open_settings = true;
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if link_button(ui, "Quit", dark).clicked() {
                actions.quit = true;
            }
        });
    });
}

/// Settings (a modal-ish window): general, mode, safety, model and key,
/// voice, drawings and brain sections. The API key typed here lives in this
/// process only (never saved, never logged) and is handed only to the brain
/// this UI starts, as an environment variable.
pub fn draw_settings(ctx: &egui::Context, state: &mut AppState, actions: &mut PopoverActions) {
    use crate::ui_state::{KeySource, vendor_of};
    let dark = ctx.style().visuals.dark_mode;
    if !state.settings_open {
        return;
    }
    let ink = palette::INK.get(dark);
    let ink2 = palette::INK2.get(dark);
    let mut open = true;
    egui::Window::new("Settings")
        .collapsible(false)
        .resizable(false)
        .default_width(332.0)
        .max_width(352.0)
        .default_pos([4.0, 4.0])
        .open(&mut open)
        .show(ctx, |ui| {
            ScrollArea::vertical().max_height(520.0).show(ui, |ui| {
                let mut s = state.settings.clone();
                let before = s.clone();
                let mut restart = false;
                let key_before = state.api_key.value.clone();
                section_header(ui, "GENERAL", dark);
                ui.checkbox(&mut s.show_buddy, "Show the companion");
                ui.checkbox(&mut s.follow_pointer, "Follow the pointer when idle");
                ui.checkbox(&mut s.spoken_replies, "Speak answers and Live replies aloud");
                ui.checkbox(&mut s.drawings_paused, "Pause drawing on screen");
                ui.label(
                    RichText::new("While paused the overlay shows no drawings and the brain is told. Esc clears the drawings.")
                        .font(FontId::proportional(11.5))
                        .color(ink2),
                );
                ui.add_space(8.0);

                section_header(ui, "DRAWINGS IN THE FRAMES", dark);
                ui.checkbox(
                    &mut s.drawings_visible,
                    "Let the model see the overlay and its drawings in the screenshots (draw.visible)",
                );
                ui.add_enabled_ui(!s.drawings_visible, |ui| {
                    ui.checkbox(
                        &mut s.hide_own_overlay,
                        "Keep Freefall's overlay out of the screenshots (Windows: WDA_EXCLUDEFROMCAPTURE; Linux X11: not supported)",
                    );
                });
                ui.add_space(8.0);

                section_header(ui, "MEMORY", dark);
                ui.checkbox(
                    &mut s.memory_enabled,
                    "Remember my recent tasks and stated preferences (~/.freefall/memory.json)",
                );
                ui.label(
                    RichText::new(format!(
                        "{} remembered task(s), {} preference(s). Sent to the planner only while memory is on.",
                        state.memory.contents.tasks.len(),
                        state.memory.contents.preferences.len()
                    ))
                    .font(FontId::proportional(11.5))
                    .color(ink2),
                );
                if pill_button(ui, "Clear memory", false, false, dark).clicked() {
                    actions.clear_memory = true;
                }
                ui.add_space(8.0);

                section_header(ui, "NOTES FOR ONE APP", dark);
                ui.checkbox(
                    &mut s.app_notes,
                    "Send per-app notes to the model (session.create.app_notes)",
                );
                ui.label(
                    RichText::new("Instructions the model follows in one app only, such as how to sign emails. An app's notes are sent only while that app is the one Freefall works in or the one in front, never for other apps. They never turn confirmations off. Stored in ~/.freefall/app-notes.json.")
                        .font(FontId::proportional(11.5))
                        .color(ink2),
                );
                let notes_recipient = state.created.as_ref().and_then(|c| {
                    freefall_client_core::disclosure::notes_recipient(c, &freefall_client_core::disclosure::env_base_url)
                });
                ui.label(
                    RichText::new(freefall_client_core::disclosure::app_notes_line(
                        notes_recipient.as_deref(),
                    ))
                    .font(FontId::proportional(11.5))
                    .color(ink2),
                );
                for (app, lines) in &state.notes_list.clone() {
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.label(
                                RichText::new(app)
                                    .font(FontId::proportional(12.0))
                                    .strong()
                                    .color(ink),
                            );
                            for line in lines {
                                ui.label(
                                    RichText::new(format!("• {line}"))
                                        .font(FontId::proportional(11.5))
                                        .color(ink2),
                                );
                            }
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if pill_button(ui, "Remove", false, false, dark).clicked() {
                                actions.remove_note = Some(app.clone());
                            }
                        });
                    });
                }
                if let Some(err) = &state.notes_error {
                    ui.label(
                        RichText::new(err)
                            .font(FontId::proportional(11.0))
                            .color(palette::CUTAWAY.get(dark)),
                    );
                }
                let note_id = egui::Id::new("freefall_note_form");
                let (mut app, mut text): (String, String) =
                    ui.data_mut(|d| d.get_temp(note_id).unwrap_or_default());
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut app)
                            .hint_text("App, e.g. Mail")
                            .desired_width(100.0),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut text)
                            .hint_text("One line, up to 200 characters")
                            .desired_width(180.0),
                    );
                    ui.data_mut(|d| d.insert_temp(note_id, (app.clone(), text.clone())));
                    let ok = !app.trim().is_empty() && !text.trim().is_empty();
                    if ui
                        .add_enabled(ok, egui::Button::new(RichText::new("Add note").color(ink)))
                        .clicked()
                    {
                        actions.add_note = Some((app.trim().to_string(), text.trim().to_string()));
                        ui.data_mut(|d| d.insert_temp(note_id, (app.clone(), String::new())));
                    }
                });
                ui.add_space(8.0);

                section_header(ui, "SAVED ROUTINES", dark);
                if state.routines.routines.is_empty() {
                    ui.label(
                        RichText::new("No saved routines yet. In Private mode, a finished task offers its steps to save.")
                            .font(FontId::proportional(11.5))
                            .color(ink2),
                    );
                }
                for r in state.routines.routines.clone() {
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.label(
                                RichText::new(&r.name)
                                    .font(FontId::proportional(12.0))
                                    .strong()
                                    .color(ink),
                            );
                            ui.label(
                                RichText::new(format!(
                                    "{}: {} step(s), target {}",
                                    r.plan.request,
                                    r.plan.steps.len(),
                                    r.plan.target
                                ))
                                .font(FontId::proportional(11.0))
                                .color(ink2),
                            );
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if pill_button(ui, "Remove", false, false, dark).clicked() {
                                actions.remove_routine = Some(r.name.clone());
                            }
                            if pill_button(ui, "Run", true, false, dark).clicked() {
                                actions.run_routine = Some(r.name.clone());
                            }
                        });
                    });
                }
                ui.label(
                    RichText::new("Say or type \u{201c}run <name>\u{201d}, or pick Run in the popover. A Run button never turns a missing name into a new prompt.")
                        .font(FontId::proportional(11.0))
                        .color(ink2),
                );
                ui.add_space(8.0);

                section_header(ui, "MODE", dark);
                ui.checkbox(&mut s.private_mode, "Private mode (one app only)");
                ui.add_enabled_ui(s.private_mode, |ui| {
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut s.target_app)
                            .hint_text("App name, e.g. notepad")
                            .desired_width(f32::INFINITY),
                    );
                    if resp.changed() {
                        actions.target_app_changed = true;
                    }
                });
                ui.add_space(6.0);
                let drive_before = s.drive_consent;
                ui.checkbox(
                    &mut s.drive_consent,
                    "Allow Drive mode (uses your real mouse and keyboard)",
                );
                if s.drive_consent != drive_before {
                    actions.drive_consent_changed = true;
                    if !s.drive_consent && s.mode == Mode::Drive {
                        s.mode = Mode::Background;
                        actions.mode_changed = Some(Mode::Background);
                    }
                }
                ui.label(
                    RichText::new("Drive uses your real mouse and keyboard. Esc twice stops it.")
                        .font(FontId::proportional(12.0))
                        .color(ink2),
                );
                ui.add_space(8.0);

                section_header(ui, "SAFETY", dark);
                ui.checkbox(
                    &mut s.confirmations,
                    "Ask before sending, deleting, paying or entering a password",
                );
                ui.label(
                    RichText::new("Off: Freefall asks only before quitting an app or closing a window or tab.")
                        .font(FontId::proportional(12.0))
                        .color(ink2),
                );
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Countdown").color(ink));
                    ui.add(
                        egui::DragValue::new(&mut s.confirm_countdown)
                            .range(1..=10)
                            .suffix(" s"),
                    );
                    ui.label(
                        RichText::new("How long a confirmation waits. If you don't choose Now, Freefall does not do it.")
                            .font(FontId::proportional(11.0))
                            .color(ink2),
                    );
                });
                ui.add_space(8.0);

                section_header(ui, "MODEL", dark);
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut s.provider)
                        .hint_text("vendor:model, e.g. openrouter:anthropic/claude-haiku-5.5")
                        .desired_width(f32::INFINITY),
                );
                if resp.changed() {
                    restart = true;
                    // A key for another vendor does not carry over.
                    if state.api_key.vendor != vendor_of(&s.provider).to_ascii_lowercase() {
                        state.api_key.value.clear();
                    }
                    state.api_key.vendor = vendor_of(&s.provider).to_ascii_lowercase();
                }
                if s.provider.trim().is_empty() {
                    ui.label(
                        RichText::new("Empty: the brain's config file and environment pick the model.")
                            .font(FontId::proportional(11.5))
                            .color(ink2),
                    );
                }
                // The key: status, and a password field when the model needs one.
                let needs_key = s.provider_spec().is_some() && !crate::ui_state::needs_no_key(s.provider_spec().unwrap());
                if needs_key {
                    let env = crate::ui_state::key_env_name(&s.provider).unwrap_or("the provider's key variable");
                    match state.key_source() {
                        KeySource::Typed => {
                            ui.label(
                                RichText::new("Key: typed here, this run only. Never saved to disk or logs.")
                                    .font(FontId::proportional(11.5))
                                    .color(palette::LANDED.get(dark)),
                            );
                        }
                        KeySource::Env(name) => {
                            ui.label(
                                RichText::new(format!("Key: from ${name} in this environment."))
                                    .font(FontId::proportional(11.5))
                                    .color(palette::LANDED.get(dark)),
                            );
                        }
                        KeySource::None => {
                            ui.label(
                                RichText::new(format!("Key: none yet. Paste it here (this run only) or set {env}."))
                                    .font(FontId::proportional(11.5))
                                    .color(palette::HOLD.get(dark)),
                            );
                        }
                    }
                    let vendor = vendor_of(&s.provider).to_ascii_lowercase();
                    let key_resp = ui.add(
                        egui::TextEdit::singleline(&mut state.api_key.value)
                            .hint_text("Paste the API key (not saved)")
                            .password(true)
                            .desired_width(f32::INFINITY),
                    );
                    if key_resp.changed() {
                        state.api_key.vendor = vendor;
                        restart = true;
                    }
                    if key_resp.has_focus() || !state.api_key.value.is_empty() {
                        ui.label(
                            RichText::new("The key goes only to the brain this app starts, as its environment; clear the field to remove it.")
                                .font(FontId::proportional(11.0))
                                .color(ink2),
                        );
                    }
                } else if s.provider_spec().is_some() {
                    ui.label(
                        RichText::new("This model needs no key (it runs on this computer or is scripted).")
                            .font(FontId::proportional(11.5))
                            .color(ink2),
                    );
                }
                ui.add_space(8.0);

                section_header(ui, "LIVE", dark);
                let lv = ui.add(
                    egui::TextEdit::singleline(&mut s.live_provider)
                        .hint_text("Live model, e.g. gemini-live:gemini-live-1 (empty: the brain's choice)")
                        .desired_width(f32::INFINITY),
                );
                if lv.changed() {
                    restart = true;
                }
                ui.label(
                    RichText::new("Live streams the screen and the microphone to this model continuously. Spoken replies come back with it.")
                        .font(FontId::proportional(11.0))
                        .color(ink2),
                );
                ui.add_space(8.0);

                section_header(ui, "VOICE & SAFETY CHECK", dark);
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut s.stt)
                        .hint_text("off | whisper-local | parakeet:v3 | openai:gpt-4o-mini-transcribe")
                        .desired_width(f32::INFINITY),
                );
                if resp.changed() {
                    restart = true;
                }
                let lang = ui.add(
                    egui::TextEdit::singleline(&mut s.stt_language)
                        .hint_text("Language, e.g. en or zh (auto if empty)")
                        .desired_width(f32::INFINITY),
                );
                if lang.changed() {
                    restart = true;
                }
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut s.decider)
                        .hint_text("Safety check: local (default) or openai:gpt-6-luna")
                        .desired_width(f32::INFINITY),
                );
                if resp.changed() {
                    restart = true;
                }
                ui.add_space(8.0);

                section_header(ui, "STARTUP", dark);
                let login_before = s.launch_at_login;
                ui.checkbox(&mut s.launch_at_login, "Open Freefall at login");
                if s.launch_at_login != login_before {
                    actions.launch_at_login_changed = true;
                }
                if let Some(note) = &state.launch_note {
                    ui.label(
                        RichText::new(note)
                            .font(FontId::proportional(11.0))
                            .color(ink2),
                    );
                }
                ui.checkbox(
                    &mut s.update_daily,
                    "Check for updates once a day (asks GitHub, only tells you)",
                );
                ui.horizontal(|ui| {
                    if pill_button(ui, "Check for updates", false, false, dark).clicked() {
                        actions.check_updates = true;
                    }
                    if let Some(note) = &state.update_note {
                        ui.label(
                            RichText::new(note)
                                .font(FontId::proportional(11.5))
                                .color(ink2),
                        );
                    }
                });
                ui.horizontal(|ui| {
                    if pill_button(ui, "Run onboarding again", false, false, dark).clicked() {
                        actions.run_onboarding = true;
                    }
                    ui.label(
                        RichText::new("Opens the first-run setup from the start. Your settings and consent stay.")
                            .font(FontId::proportional(11.0))
                            .color(ink2),
                    );
                });
                ui.add_space(8.0);

                section_header(ui, "KEYS", dark);
                let open_before = s.open_shortcut.clone();
                let talk_before = s.talk_shortcut.clone();
                let stop_before = s.stop_shortcut.clone();
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Open the command box").color(ink));
                    ui.add(
                        egui::TextEdit::singleline(&mut s.open_shortcut)
                            .hint_text("control+shift+space")
                            .desired_width(160.0),
                    );
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Push to talk (hold)").color(ink));
                    ui.add(
                        egui::TextEdit::singleline(&mut s.talk_shortcut)
                            .hint_text("control+shift+m")
                            .desired_width(160.0),
                    );
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Stop everything (also with)").color(ink));
                    ui.add(
                        egui::TextEdit::singleline(&mut s.stop_shortcut)
                            .hint_text("control+shift+escape")
                            .desired_width(160.0),
                    );
                });
                if s.open_shortcut != open_before
                    || s.talk_shortcut != talk_before
                    || s.stop_shortcut != stop_before
                {
                    actions.shortcuts_changed = true;
                }
                ui.label(
                    RichText::new("Esc twice always stops everything and cannot be changed. Shortcuts use the global-hotkey names, e.g. control+shift+space; an empty one is not registered.")
                        .font(FontId::proportional(11.0))
                        .color(ink2),
                );
                ui.add_space(8.0);

                section_header(ui, "MICROPHONE", dark);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Device").color(ink));
                    let before = s.microphone.clone();
                    egui::ComboBox::from_id_salt("freefall_mic_device")
                        .selected_text(if s.microphone.is_empty() {
                            "System default".to_string()
                        } else {
                            s.microphone.clone()
                        })
                        .width(180.0)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut s.microphone, String::new(), "System default");
                            for d in &state.mic_devices {
                                ui.selectable_value(&mut s.microphone, d.clone(), d);
                            }
                        });
                    ui.add(
                        egui::TextEdit::singleline(&mut s.microphone)
                            .hint_text("or type a device name or id")
                            .desired_width(160.0),
                    );
                    if s.microphone != before {
                        actions.microphone_changed = true;
                    }
                });
                ui.label(
                    RichText::new("The microphone opens while you hold the talk keys and stays open while Live is on. Format: 24 kHz mono, 40 ms chunks. A device that cannot be opened falls back to the error bubble.")
                        .font(FontId::proportional(11.0))
                        .color(ink2),
                );
                ui.add_space(8.0);

                section_header(ui, "ABOUT", dark);
                ui.horizontal(|ui| {
                    if pill_button(ui, "Copy a report", false, false, dark).clicked() {
                        actions.copy_report = true;
                    }
                    if let Some(note) = &state.about_note {
                        ui.label(
                            RichText::new(note)
                                .font(FontId::proportional(11.5))
                                .color(ink2),
                        );
                    }
                });
                ui.label(
                    RichText::new("Copies the app version, system, mode, model name, whether a key is saved, the last task's state and error lines from the brain logs, for a GitHub issue. No keys, no request text and nothing seen on screen.")
                        .font(FontId::proportional(11.0))
                        .color(ink2),
                );
                ui.add_space(8.0);

                section_header(ui, "BRAIN", dark);
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut s.brain_url)
                        .hint_text("ws://127.0.0.1:8765/v1/session")
                        .desired_width(f32::INFINITY),
                );
                if resp.changed() {
                    actions.brain_url_changed = true;
                    restart = true;
                }
                ui.label(
                    RichText::new(format!("Session: {}", state.session.as_deref().unwrap_or("none")))
                        .font(FontId::proportional(12.0))
                        .color(ink2),
                );
                ui.label(
                    RichText::new(format!("Brain: {}", state.brain.as_deref().unwrap_or("none")))
                        .font(FontId::proportional(12.0))
                        .color(ink2),
                );
                if s != before || state.api_key.value != key_before {
                    actions.settings_changed = true;
                }
                if restart {
                    // Model, key, voice or safety changed: the brain picks
                    // them up only when it starts with the new arguments.
                    actions.restart_brain = true;
                }
                state.settings = s;
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if pill_button(ui, "Close", false, true, dark).clicked() {
                    actions.close_settings = true;
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if pill_button(ui, "Reconnect", false, false, dark).clicked() {
                        actions.reconnect = true;
                    }
                });
            });
        });
    if !open || actions.close_settings {
        state.settings_open = false;
        actions.close_settings = false;
    }
}

/// History: tasks grouped by day with a search box; each action with its
/// six clocks (See, Send, Think, Act, App, Check), "Replay in Dry-run" and
/// "Copy log", ported from the macOS `HistoryView.swift`.
pub fn draw_history(ctx: &egui::Context, state: &mut AppState, actions: &mut PopoverActions) {
    let dark = ctx.style().visuals.dark_mode;
    if !state.history_open {
        return;
    }
    let ink = palette::INK.get(dark);
    let ink2 = palette::INK2.get(dark);
    let ink3 = palette::INK3.get(dark);
    let mut open = true;
    egui::Window::new("History")
        .collapsible(false)
        .resizable(false)
        .default_width(332.0)
        .max_width(352.0)
        .default_pos([4.0, 4.0])
        .open(&mut open)
        .show(ctx, |ui| {
            let qid = egui::Id::new("freefall_history_query");
            let sel_id = egui::Id::new("freefall_history_selection");
            let mut query: String = ui.data_mut(|d| d.get_temp(qid).unwrap_or_default());
            let mut selected: Option<String> = ui.data_mut(|d| d.get_temp(sel_id));
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut query)
                        .hint_text("Search tasks")
                        .desired_width(f32::INFINITY),
                );
                ui.data_mut(|d| d.insert_temp(qid, query.clone()));
            });
            let term = query.trim().to_lowercase();
            let visible: Vec<TaskRecord> = state
                .tasks
                .iter()
                .filter(|t| term.is_empty() || t.title.to_lowercase().contains(&term))
                .cloned()
                .collect();
            if visible.is_empty() {
                ui.label(
                    RichText::new(if term.is_empty() {
                        "No tasks yet."
                    } else {
                        "No tasks match your search."
                    })
                    .color(ink2),
                );
            }
            if let Some(id) = &selected
                && !visible.iter().any(|t| &t.run == id)
            {
                selected = None;
            }
            if selected.is_none() {
                selected = visible
                    .iter()
                    .find(|t| t.state != "active")
                    .or_else(|| visible.first())
                    .map(|t| t.run.clone());
            }
            let now = state.now();
            ui.horizontal(|ui| {
                // The list.
                ui.allocate_ui_with_layout(Vec2::new(190.0, 360.0), Layout::top_down(Align::Min), |ui| {
                    ScrollArea::vertical().id_salt("freefall_history_list").show(ui, |ui| {
                        let mut last_group = "";
                        for t in &visible {
                            let group = if t.started < 86400.0 {
                                "Today"
                            } else if t.started < 2.0 * 86400.0 {
                                "Yesterday"
                            } else {
                                "Earlier"
                            };
                            if group != last_group {
                                last_group = group;
                                section_header(ui, &group.to_uppercase(), dark);
                            }
                            let is_sel = selected.as_deref() == Some(t.run.as_str());
                            let (rect, resp) =
                                ui.allocate_exact_size(Vec2::new(ui.available_width(), 30.0), Sense::click());
                            if is_sel {
                                ui.painter().rect_filled(
                                    rect,
                                    corner(6),
                                    palette::CANOPY.get(dark).gamma_multiply(0.12_f32),
                                );
                            }
                            let glyph = if t.state == "active" {
                                StepStatus::Active
                            } else if t.landed() {
                                StepStatus::Done
                            } else {
                                StepStatus::Failed
                            };
                            let gx = rect.left() + 10.0;
                            let icon = match glyph {
                                StepStatus::Active => "\u{25cf}",
                                StepStatus::Done => "\u{2713}",
                                _ => "\u{2715}",
                            };
                            let gc = match glyph {
                                StepStatus::Active => palette::CANOPY.get(dark),
                                StepStatus::Done => palette::LANDED.get(dark),
                                _ => palette::CUTAWAY.get(dark),
                            };
                            ui.painter().text(
                                egui::Pos2::new(gx, rect.center().y),
                                egui::Align2::CENTER_CENTER,
                                icon,
                                FontId::proportional(11.0),
                                gc,
                            );
                            ui.painter().text(
                                egui::Pos2::new(gx + 12.0, rect.center().y),
                                egui::Align2::LEFT_CENTER,
                                t.title.chars().take(24).collect::<String>(),
                                FontId::proportional(12.5),
                                ink,
                            );
                            ui.painter().text(
                                egui::Pos2::new(rect.right() - 6.0, rect.center().y),
                                egui::Align2::RIGHT_CENTER,
                                format!("{:.0}s", t.duration(now)),
                                FontId::monospace(10.5),
                                ink3,
                            );
                            if resp.clicked() {
                                selected = Some(t.run.clone());
                            }
                        }
                    });
                });
                ui.separator();
                // The detail.
                ui.allocate_ui_with_layout(Vec2::new(290.0, 380.0), Layout::top_down(Align::Min), |ui| {
                    let Some(t) = visible.iter().find(|t| selected.as_deref() == Some(t.run.as_str())) else {
                        return;
                    };
                    ScrollArea::vertical()
                        .id_salt("freefall_history_detail")
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(&t.title)
                                    .font(FontId::proportional(15.0))
                                    .strong()
                                    .color(ink),
                            );
                            ui.label(
                                RichText::new(format!(
                                    "{} \u{b7} {} \u{b7} {} actions \u{b7} {:.1} s",
                                    if t.state == "active" { "Active" } else { &t.state },
                                    t.mode,
                                    t.steps.len(),
                                    t.duration(now)
                                ))
                                .font(FontId::proportional(11.0))
                                .color(ink2),
                            );
                            ui.add_space(6.0);
                            // The clock legend.
                            ui.horizontal_wrapped(|ui| {
                                for (name, color) in [
                                    ("See", ink3),
                                    ("Send", ink3.gamma_multiply(0.5_f32)),
                                    ("Think", palette::CANOPY.get(dark)),
                                    ("Act", palette::CANOPY_HI.get(dark)),
                                    ("App", palette::SKY.get(dark)),
                                    ("Check", palette::SKY.get(dark).gamma_multiply(0.45_f32)),
                                ] {
                                    let (r, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                                    ui.painter().rect_filled(r, corner(2), color);
                                    ui.label(RichText::new(name).font(FontId::proportional(10.5)).color(ink2));
                                    ui.add_space(4.0);
                                }
                            });
                            ui.add_space(4.0);
                            let scale = t.steps.iter().map(|s| s.total_ms()).fold(1.0_f64, f64::max);
                            let bar_w = (ui.available_width() - 130.0).max(40.0) as f64;
                            for (i, s) in t.steps.iter().enumerate() {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(format!("{}", i + 1))
                                            .font(FontId::monospace(10.5))
                                            .color(ink3),
                                    );
                                    ui.vertical(|ui| {
                                        ui.label(RichText::new(&s.line).font(FontId::monospace(11.0)).color(ink));
                                        ui.label(RichText::new(&s.text).font(FontId::proportional(10.5)).color(ink3));
                                        ui.horizontal(|ui| {
                                            let values = [s.see, s.send, s.think, s.act, s.app, s.check];
                                            let colors = [
                                                ink3,
                                                ink3.gamma_multiply(0.5_f32),
                                                palette::CANOPY.get(dark),
                                                palette::CANOPY_HI.get(dark),
                                                palette::SKY.get(dark),
                                                palette::SKY.get(dark).gamma_multiply(0.45_f32),
                                            ];
                                            for (v, c) in values.iter().zip(colors) {
                                                let w = v.unwrap_or(0.0) / scale * bar_w;
                                                if w > 0.0 {
                                                    let (r, _) = ui.allocate_exact_size(
                                                        Vec2::new(w.max(1.5) as f32, 9.0),
                                                        Sense::hover(),
                                                    );
                                                    ui.painter().rect_filled(r, corner(2), c);
                                                }
                                            }
                                        });
                                    });
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        ui.label(
                                            RichText::new(format!("{:.2} s", s.total_ms() / 1000.0))
                                                .font(FontId::monospace(11.0))
                                                .color(ink),
                                        );
                                        if !s.ok {
                                            ui.label(
                                                RichText::new("\u{2715}")
                                                    .font(FontId::proportional(10.0))
                                                    .color(palette::CUTAWAY.get(dark)),
                                            );
                                        }
                                    });
                                });
                                ui.separator();
                            }
                            ui.horizontal(|ui| {
                                if pill_button(ui, "Replay in Dry-run", false, true, dark).clicked()
                                    && !t.run.is_empty()
                                {
                                    actions.replay_task = Some(t.run.clone());
                                    actions.close_history = true;
                                }
                                if pill_button(ui, "Copy log", false, false, dark).clicked() {
                                    let log = t
                                        .steps
                                        .iter()
                                        .map(|s| format!("{}\t{:.2} s", s.line, s.total_ms() / 1000.0))
                                        .collect::<Vec<_>>()
                                        .join("\n");
                                    ui.ctx().copy_text(log);
                                    state.about_note = Some("Log copied".into());
                                }
                            });
                        });
                });
            });
            ui.data_mut(|d| d.insert_temp(sel_id, selected));
            ui.add_space(4.0);
            if pill_button(ui, "Close", false, true, dark).clicked() {
                actions.close_history = true;
            }
        });
    if !open || actions.close_history {
        state.history_open = false;
        actions.close_history = false;
    }
}

/// Draw the companion overlay window (a transparent full-display viewport).
/// `overlay_rect`: this display's global rect in logical points (egui space).
/// `ppp`: device pixel ratio (client coordinates are physical pixels on
/// Windows, logical on X11; egui paints in logical points).
/// Returns what the user clicked.
#[allow(clippy::too_many_arguments)]
pub fn draw_overlay(
    ctx: &egui::Context,
    model: &mut crate::buddy::BuddyModel,
    overlay_rect: [f32; 4],
    _pointer_global: crate::buddy::Pt,
    window_size: Vec2,
    ppp: f32,
    dark: bool,
    hover_pill: bool,
    now: f64,
) -> OverlayActions {
    let mut actions = OverlayActions::default();
    let ppp = ppp.max(0.01);
    let origin_logical = crate::buddy::Pt::new(overlay_rect[0], overlay_rect[1]);
    let to_local = |p: crate::buddy::Pt| -> egui::Pos2 {
        egui::Pos2::new(p.x / ppp - origin_logical.x, p.y / ppp - origin_logical.y)
    };
    let view = egui::Rect::from_min_size(egui::Pos2::ZERO, window_size);
    // Ink and Guide marks are painted on a clipped layer (never interactive).
    for ink in &model.ink {
        let mut local = ink.clone();
        local.rect = [
            ink.rect[0] / ppp,
            ink.rect[1] / ppp,
            ink.rect[2] / ppp,
            ink.rect[3] / ppp,
        ];
        local.end = ink.end.map(|(x, y)| (x / ppp, y / ppp));
        crate::overlay::paint_ink_ctx(ctx, origin_logical, &local, now, dark, view);
    }
    let tip = model.tip;
    let center = egui::Pos2::new(
        tip.x / ppp - origin_logical.x + crate::theme::buddy::TIP_TO_CENTER.0,
        tip.y / ppp - origin_logical.y + crate::theme::buddy::TIP_TO_CENTER.1,
    );
    let in_view = view.expand(60.0).contains(center);
    egui::Area::new(egui::Id::new("freefall_overlay_area"))
        .order(egui::Order::Foreground)
        .fixed_pos(egui::Pos2::new(0.0, 0.0))
        .interactable(in_view)
        .show(ctx, |ui| {
            let child = ui.new_child(egui::UiBuilder::new().max_rect(view));
            if !in_view {
                return;
            }
            // Trail dots and the landing ripple.
            if !model.trail.is_empty() {
                for d in &model.trail {
                    let pos = to_local(d.point);
                    child.painter().circle_filled(
                        pos,
                        d.size / 2.0,
                        palette::CANOPY.get(dark).gamma_multiply(d.alpha as f32),
                    );
                }
            }
            if let Some((rp, t)) = model.ripple {
                let k = ((now - t) / 0.6).clamp(0.0, 1.0) as f32;
                let pos = to_local(rp);
                child.painter().circle_stroke(
                    pos,
                    13.0 * (0.4 + 1.2 * k),
                    Stroke::new(2.0_f32, palette::CANOPY.get(dark).gamma_multiply(0.7 * (1.0 - k))),
                );
            }
            let burst = model.burst_start.map(|b| now - b);
            paint_buddy(
                &child,
                center,
                model.state,
                now,
                model.tilt,
                model.scale,
                model.breath,
                model.shake,
                burst,
                dark,
            );
            if let Some(b) = &model.bubble {
                crate::overlay::paint_bubble(&child, center, window_size, b, now, dark);
            }
            let y_top = center.y + crate::theme::buddy::PILL_GAP + 15.0;
            if let Some(c) = model.confirm.clone() {
                let rem = c.remaining(now);
                let (pill_rect, cancel, now_rect) = crate::overlay::paint_confirm_pill(
                    &child,
                    center,
                    y_top,
                    &c.summary,
                    rem,
                    c.total,
                    c.hover_start.is_some() || hover_pill,
                    dark,
                );
                let cancel_resp = child.interact(cancel, egui::Id::new("freefall_confirm_cancel"), Sense::click());
                let now_resp = child.interact(now_rect, egui::Id::new("freefall_confirm_now"), Sense::click());
                if cancel_resp.clicked() {
                    actions.confirm = Some(false);
                    actions.confirm_id = Some(c.id.clone());
                }
                if now_resp.clicked() {
                    actions.confirm = Some(true);
                    actions.confirm_id = Some(c.id.clone());
                }
                model.hover_confirm(hover_pill, now);
                let _ = pill_rect;
            } else if model.state != BuddyState::Idle && !model.label_text.is_empty() {
                let (_pill_rect, stop_rect) =
                    crate::overlay::paint_label_pill(&child, center, y_top, model.state, &model.label_text, now, dark);
                let stop_resp = child.interact(stop_rect, egui::Id::new("freefall_label_stop"), Sense::click());
                if stop_resp.clicked() {
                    actions.stop = true;
                }
            }
        });
    actions
}

/// Where the pill is (window-local logical rect) for mouse-passthrough hit
/// testing. `origin`: this display's global logical top-left; `ppp`: scale.
pub fn pill_hit_rect(model: &crate::buddy::BuddyModel, origin: crate::buddy::Pt, ppp: f32) -> Option<egui::Rect> {
    let ppp = ppp.max(0.01);
    let tip = model.tip;
    let center = egui::Pos2::new(
        tip.x / ppp - origin.x + crate::theme::buddy::TIP_TO_CENTER.0,
        tip.y / ppp - origin.y + crate::theme::buddy::TIP_TO_CENTER.1,
    );
    let y_top = center.y + crate::theme::buddy::PILL_GAP + 15.0;
    let h = if model.confirm.is_some() { 34.0 } else { 26.0 };
    // Generous horizontal extent (a 600-pt test frame, centred).
    Some(egui::Rect::from_min_size(
        egui::Pos2::new(center.x - 300.0, y_top),
        Vec2::new(600.0, h),
    ))
}

// Re-export for the native app.
pub use crate::overlay::OverlayActions as ClickActions;

// Keep imports used even when features change.
#[allow(dead_code)]
fn _type_checks(_: &TaskRecord, _: &Step, _: Color32, _: CornerRadius) {
    let _ = t(12.0, false);
}

/// The drawings layer of one display overlay (the `draw` capability): paint
/// the board and handle a click on a drawing. Returns the click, if any.
#[allow(clippy::too_many_arguments)]
pub fn draw_drawing_layer(
    ctx: &egui::Context,
    overlay_rect: [f32; 4],
    ppp: f32,
    dark: bool,
    now: f64,
    drawings: &freefall_client_core::draw::DrawBoard,
    hover: Option<&str>,
    pointer: Option<(f64, f64)>,
    interactive: bool,
) -> DrawClick {
    let origin = egui::Pos2::new(overlay_rect[0], overlay_rect[1]);
    crate::draw_layer::paint(
        ctx,
        drawings,
        origin,
        ppp,
        now,
        dark,
        hover,
        pointer,
        &format!("freefall_draw_layer_{}", overlay_rect[2]),
    );
    let mut click = DrawClick::default();
    if interactive && let Some(h) = hover {
        let primary = ctx.input(|i| i.pointer.primary_clicked());
        let secondary = ctx.input(|i| i.pointer.secondary_clicked());
        if secondary {
            click.clear = true;
        } else if primary {
            let pos = ctx
                .input(|i| i.pointer.interact_pos())
                .map(|p| {
                    (
                        (p.x + overlay_rect[0]) as f64 * ppp as f64,
                        (p.y + overlay_rect[1]) as f64 * ppp as f64,
                    )
                })
                .or(pointer);
            if let Some(pos) = pos {
                if let Some(text) = crate::draw_layer::is_copy_click(drawings, pos, now) {
                    click.copy = Some(text);
                } else {
                    click.dismiss = Some(h.to_string());
                }
            }
        }
    }
    click
}

/// What a click on the drawing layer asked for.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DrawClick {
    pub dismiss: Option<String>,
    pub copy: Option<String>,
    pub clear: bool,
}

/// The first-run setup (a small modal window): welcome, model, voice, safety.
/// It never sends anything; the consent screen still asks before the first
/// frame. Settings > General can open it again from the start.
pub fn draw_onboarding(ctx: &egui::Context, state: &mut AppState, actions: &mut PopoverActions) {
    let dark = ctx.style().visuals.dark_mode;
    if !state.onboarding_open {
        return;
    }
    let ink = palette::INK.get(dark);
    let ink2 = palette::INK2.get(dark);
    let mut open = true;
    egui::Window::new("Welcome to Freefall")
        .collapsible(false)
        .resizable(false)
        .default_width(332.0)
        .max_width(352.0)
        .default_pos([4.0, 60.0])
        .open(&mut open)
        .show(ctx, |ui| {
            let step = state.onboarding_step.min(3);
            let mut s = state.settings.clone();
            let before = s.clone();
            match step {
                0 => {
                    ui.label(
                        RichText::new("Freefall")
                            .font(FontId::proportional(18.0))
                            .strong()
                            .color(ink),
                    );
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("An open-source computer-use companion. It shows what it would do first (dry-run), asks before risky steps, and never sends a frame before you accept who receives it.")
                            .font(FontId::proportional(13.0))
                            .color(ink),
                    );
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new("Esc twice stops everything. The popover lives in the tray; Ctrl+Shift+Space shows it, hold Ctrl+Shift+M to talk.")
                            .font(FontId::proportional(12.0))
                            .color(ink2),
                    );
                }
                1 => {
                    section_header(ui, "MODEL", dark);
                    ui.add(
                        egui::TextEdit::singleline(&mut s.provider)
                            .hint_text("fake:demo (offline), ollama:qwen2.5vl:7b, or vendor:model")
                            .desired_width(f32::INFINITY),
                    );
                    ui.label(
                        RichText::new("The Demo model (fake:demo) runs offline in dry-run only, so you can try the app without a key. A hosted model needs its API key in Settings > Model; the key stays in memory for this run.")
                            .font(FontId::proportional(11.5))
                            .color(ink2),
                    );
                }
                2 => {
                    section_header(ui, "VOICE", dark);
                    ui.label(
                        RichText::new("Speak by holding Ctrl+Shift+M, or turn on Live in the popover to stream the screen and microphone to a live model. Speech-to-text is chosen in Settings > Voice & safety check.")
                            .font(FontId::proportional(12.0))
                            .color(ink2),
                    );
                    ui.checkbox(&mut s.spoken_replies, "Speak answers and Live replies aloud");
                    ui.label(
                        RichText::new("Off by default. Answers are always written on screen; this reads them out loud too.")
                            .font(FontId::proportional(11.5))
                            .color(ink2),
                    );
                }
                _ => {
                    section_header(ui, "SAFETY", dark);
                    ui.checkbox(&mut s.confirmations, "Ask before sending, deleting, paying or entering a password");
                    ui.checkbox(&mut s.drive_consent, "Allow Drive mode (uses your real mouse and keyboard)");
                    ui.checkbox(&mut s.memory_enabled, "Remember my recent tasks and stated preferences");
                    ui.label(
                        RichText::new("You can change all of this later in Settings. The first screen of a session still asks who receives your screen, voice and text before anything is sent.")
                            .font(FontId::proportional(11.5))
                            .color(ink2),
                    );
                }
            }
            if s != before {
                state.settings = s;
                actions.settings_changed = true;
            }
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("{}/4", step + 1))
                        .font(FontId::proportional(11.0))
                        .color(ink2),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if step < 3 {
                        if pill_button(ui, "Next", true, true, dark).clicked() {
                            actions.onboarding_next = true;
                        }
                    } else if pill_button(ui, "Finish", true, true, dark).clicked() {
                        actions.close_onboarding = true;
                    }
                    if step > 0 && pill_button(ui, "Back", false, false, dark).clicked() {
                        actions.onboarding_back = true;
                    }
                });
            });
        });
    if !open || actions.close_onboarding {
        state.onboarding_open = false;
        state.settings.onboarded = true;
        actions.settings_changed = true;
        actions.close_onboarding = false;
    }
    if actions.onboarding_next {
        state.onboarding_step = (state.onboarding_step + 1).min(3);
        actions.onboarding_next = false;
    }
    if actions.onboarding_back {
        state.onboarding_step = state.onboarding_step.saturating_sub(1);
        actions.onboarding_back = false;
    }
}
