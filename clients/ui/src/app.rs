//! The eframe application shell: the popover window (root viewport), one
//! transparent overlay viewport per display, the tray icon and the global
//! shortcut. Runs on Windows and Linux (and compiles elsewhere). The session
//! runs on its own thread (`session_thread`); this file only paints and
//! forwards UI intents.

use std::sync::mpsc::{Sender, channel};
use std::time::Instant;

use eframe::App;
use egui::{Color32, CornerRadius, Margin, Pos2, RichText, Stroke, Vec2, ViewportBuilder, ViewportCommand, ViewportId};

use crate::buddy::{BuddyModel, Ink, InkShape, Pt};
use crate::draw_layer;
use crate::overlay::OverlayActions;
use crate::popover::{
    POPOVER_WIDTH, PopoverActions, draw_history, draw_onboarding, draw_overlay, draw_popover, draw_settings,
};
use crate::session_thread::{self, Opened, SessionSpec, UiCmd, UiMsg};
use crate::theme::{corner, palette, radius};
use crate::ui_state::{AppState, ConnectionStatus};

use freefall_client_core::draw::{DrawBoard, DrawItem};
use freefall_client_core::protocol::{BrainEvent, Mode};
use freefall_client_core::safety::ConfirmPolicy;
use freefall_client_core::session::OverlayMark;

/// The platform's session opener (may be called again on reconnect).
pub type OpenHook =
    std::sync::Arc<dyn Fn(&SessionSpec, &mut dyn FnMut(String)) -> Result<Opened, String> + Send + Sync>;
/// Pointer poller: client coordinates (physical pixels on Windows).
pub type PointerPoll = Box<dyn FnMut() -> Option<(f64, f64)>>;

/// What the platform provides to the UI shell.
pub struct Hooks {
    /// Open a session (build backends, connect to the brain, start it). Runs
    /// on the session thread; may be called again on reconnect.
    pub open: OpenHook,
    /// The pointer in client coordinates (physical pixels on Windows), if readable.
    pub poll_pointer: Option<PointerPoll>,
    /// Running apps for the Private-mode and notes pickers (process names).
    pub list_apps: Option<Box<dyn FnMut() -> Vec<String> + Send>>,
}

/// The settings the UI starts with (from the command line or stored state).
#[derive(Debug, Clone)]
pub struct InitialSettings {
    pub mode: Mode,
    /// True when `--mode` was given on the command line (it wins over the
    /// saved setting for this run).
    pub mode_explicit: bool,
    pub drive_consent: bool,
    pub private_mode: bool,
    pub target_app: String,
    pub brain_url: String,
    /// Started at login (`--hidden`): the companion and tray start, the
    /// popover stays hidden until asked for.
    pub hidden: bool,
    /// `--test-driver PORT`: a loopback control channel for automated tests
    /// (0 picks a free port). None: off.
    pub driver_port: Option<u16>,
    /// Where the test driver writes its trace and screenshots.
    pub driver_dir: Option<std::path::PathBuf>,
}

impl Default for InitialSettings {
    fn default() -> Self {
        InitialSettings {
            mode: Mode::DryRun,
            mode_explicit: false,
            drive_consent: false,
            private_mode: false,
            target_app: String::new(),
            brain_url: freefall_client_core::protocol::DEFAULT_BRAIN_URL.to_string(),
            hidden: false,
            driver_port: None,
            driver_dir: None,
        }
    }
}

/// Start the UI event loop with the given initial settings. Blocks until the
/// user quits.
pub fn run_with_settings(hooks: Hooks, initial: InitialSettings) -> Result<(), String> {
    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title("Freefall")
            .with_app_id("ai.freefall.app")
            .with_inner_size([POPOVER_WIDTH, 640.0])
            .with_min_inner_size([POPOVER_WIDTH, 240.0])
            .with_max_inner_size([POPOVER_WIDTH, 1100.0])
            .with_resizable(true)
            .with_decorations(false)
            // Ask for an alpha-capable GL config: the transparent overlay
            // viewports reuse the root viewport's config on some backends.
            // Where the driver has no alpha (virtual displays, some Intel
            // drivers), `probe_overlay_transparency` falls back to the Windows
            // layered-window colour key instead.
            .with_transparent(true)
            .with_visible(true),
        centered: false,
        persist_window: false,
        ..Default::default()
    };
    eframe::run_native(
        "Freefall",
        options,
        Box::new(
            move |cc| -> Result<Box<dyn App>, Box<dyn std::error::Error + Send + Sync>> {
                install_fonts(&cc.egui_ctx);
                Ok(Box::new(FreefallApp::new(cc, hooks, initial)))
            },
        ),
    )
    .map_err(|e| format!("ui: {e}"))
}

/// Fallback UI fonts: the default egui fonts have no CJK glyphs, so a system
/// font with Chinese/Japanese/Korean coverage is added if one exists.
fn install_fonts(ctx: &egui::Context) {
    use egui::{FontData, FontFamily};
    let mut candidates: Vec<(String, u32)> = Vec::new();
    #[cfg(target_os = "windows")]
    {
        candidates.extend([
            (r"C:\Windows\Fonts\msyh.ttc".to_string(), 0),
            (r"C:\Windows\Fonts\msyh.ttf".to_string(), 0),
            (r"C:\Windows\Fonts\simsun.ttc".to_string(), 0),
            (r"C:\Windows\Fonts\msjh.ttc".to_string(), 0),
        ]);
    }
    #[cfg(target_os = "linux")]
    {
        candidates.extend([
            ("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc".to_string(), 2),
            ("/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc".to_string(), 2),
            ("/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc".to_string(), 0),
            ("/usr/share/fonts/truetype/wqy/wqy-microhei.ttc".to_string(), 0),
        ]);
    }
    #[cfg(target_os = "macos")]
    {
        candidates.extend([
            ("/System/Library/Fonts/PingFang.ttc".to_string(), 0),
            ("/System/Library/Fonts/STHeiti Light.ttc".to_string(), 0),
        ]);
    }
    for (path, index) in candidates {
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let mut data = FontData::from_owned(bytes);
        data.index = index;
        // Only one is needed; insert it as a fallback for both families.
        ctx.add_font(egui::epaint::text::FontInsert::new(
            "system-cjk",
            data,
            vec![
                egui::epaint::text::InsertFontFamily {
                    family: FontFamily::Proportional,
                    priority: egui::epaint::text::FontPriority::Lowest,
                },
                egui::epaint::text::InsertFontFamily {
                    family: FontFamily::Monospace,
                    priority: egui::epaint::text::FontPriority::Lowest,
                },
            ],
        ));
        break;
    }
}

#[derive(Clone)]
struct OverlayView {
    display_id: u32,
    /// The display in client points (origin + size), as the client reports it.
    rect: [f64; 4],
    passthrough: Option<bool>,
    viewport_id: ViewportId,
}

#[derive(Clone)]
struct ConsentView {
    recipients: Vec<String>,
}

pub struct FreefallApp {
    state: AppState,
    model: BuddyModel,
    hooks: HooksState,
    session: Option<SessionHandle>,
    overlays: Vec<OverlayView>,
    consent: Option<ConsentView>,
    tray: Option<tray_icon::TrayIcon>,
    /// Tray menu items whose text/checked state follow the app (status line,
    /// pause drawings, show companion).
    tray_status: Option<tray_icon::menu::MenuItem>,
    tray_pause: Option<tray_icon::menu::CheckMenuItem>,
    tray_buddy: Option<tray_icon::menu::CheckMenuItem>,
    tray_update: Option<tray_icon::menu::MenuItem>,
    _hotkey: Option<global_hotkey::GlobalHotKeyManager>,
    hotkey_id: u32,
    window_rect: Option<[f32; 4]>,
    started: Instant,
    last_settings_mode: Mode,
    ppp: f32,
    ui_rx: Option<std::sync::mpsc::Receiver<UiMsg>>,
    tray_rx: Option<std::sync::mpsc::Receiver<String>>,
    /// The drawings on screen (`draw` capability), painted by each display's
    /// overlay viewport; the session owns the authoritative board.
    drawings: DrawBoard,
    /// The drawing under the pointer (shows its close button; clicks dismiss it).
    hover_drawing: Option<String>,
    /// Menu/tray: drawing turned off (Settings) — mirrored to the session.
    draw_paused_sent: bool,
    /// Settings persistence (None: tests / no home).
    settings_path: Option<std::path::PathBuf>,
    /// The popover's restored position (`[x, y]` monitor points) and height:
    /// saved to the Settings when the user moves or resizes it.
    popover_pos: Option<[f32; 2]>,
    popover_pos_applied: bool,
    popover_height_saved: Option<f32>,
    last_saved_rect: Option<[f32; 4]>,
    /// The popover was hidden (tray Quit or close): the app is leaving.
    quitting: bool,
    /// When the popover's rect last changed (debounces the saved position).
    last_rect_change: Option<f64>,
    /// Automatic reconnect after the brain closed the session: when to try
    /// next and how many tries in a row (2 s, 4 s, 8 s, then every 30 s).
    reconnect_at: Option<Instant>,
    reconnect_tries: u32,
    /// The push-to-talk hotkey (Ctrl+Shift+M, held) and its id.
    talk_hotkey_id: u32,
    /// The stop hotkey (also stops everything besides Esc twice) and its id.
    stop_hotkey_id: u32,
    /// The shortcuts currently registered, so Settings changes re-register
    /// only when they really changed.
    registered_shortcuts: (String, String, String),
    /// The update check's running thread answer (`check`, note).
    /// Last daily update check (Unix seconds): at most one a day when enabled.
    last_update_check: Option<f64>,
    /// Background key check: (vendor, key, save?) -> verdict.
    key_check_rx: Option<std::sync::mpsc::Receiver<(String, String, bool, crate::keys::KeyVerdict)>>,
    /// Background update work: check or download (progress through the state).
    update_work: Option<std::sync::mpsc::Receiver<UpdateDone>>,
    /// The download progress channel (updated by the worker).
    update_progress: std::sync::Arc<std::sync::Mutex<Option<(u64, u64)>>>,
    /// Background local speech model install/remove/status.
    speech_rx: Option<SpeechRx>,
    speech_child: Option<std::process::Child>,
    /// The last apps list refresh (Unix seconds).
    last_apps_refresh: Option<f64>,
    /// The loopback test driver (`--test-driver PORT`), when enabled.
    driver: Option<crate::driver::Driver>,
    /// Pending screenshot: (name, reply sender, when requested).
    shot_reply: Option<(String, Sender<serde_json::Value>, Instant)>,
    /// A driver `quit` asked this frame's close: exit normally once closed.
    driver_quit: bool,
    /// The notes config check (`notes --json list`): the brain's `enabled`.
    notes_cli_rx: Option<std::sync::mpsc::Receiver<Option<bool>>>,
    /// A first-look dry run is running: when it started and whether the
    /// request went out after consent.
    first_look_start: Option<Instant>,
    first_look_session: bool,
    first_look_sent: bool,
    reconnect_after_first_look: bool,
    /// Started at login: hide the root viewport after the first frame.
    start_hidden: bool,
    /// The confirmation countdown last sent to the running session.
    countdown_sent: i32,
    /// The running microphone capture while the user talks.
    mic: Option<crate::mic::Mic>,
    /// The microphone level shared with the mic thread (f64 bits).
    mic_level: std::sync::Arc<std::sync::atomic::AtomicU32>,
    /// The pointer when push to talk started (for a spoken "click").
    talk_pointer: (f64, f64),
    /// Spoken replies for `say` lines (Windows: SAPI or OpenAI; Linux: spd-say or OpenAI).
    speech: crate::speech::Speech,
    /// Plays the Live agent's `voice_out` PCM16 frames and the cloud voice.
    player: std::sync::Arc<crate::speech::PcmPlayer>,
    /// The memory context last sent to the current session (`memory.set`).
    memory_sent: String,
    /// The memory context the UI wants sent (Settings memory on/off).
    memory_want: String,
    /// The last overlay-exclusion state applied to this process's windows.
    overlays_excluded: Option<bool>,
    /// How the transparent overlay is made see-through on this machine,
    /// decided once at startup by probing the GL context (see
    /// `probe_overlay_transparency`).
    overlay_transparency: OverlayTransparency,
}

/// How the overlay viewports' background becomes see-through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OverlayTransparency {
    /// The GL config has an alpha channel: clear/bg alpha 0 shows the desktop.
    Alpha,
    /// Windows without GL alpha (virtual displays, some Intel drivers): a
    /// layered window colour key (WS_EX_LAYERED + LWA_COLORKEY) makes the
    /// painted key colour see-through.
    ColorKey,
    /// Neither is available: the overlay is not created at all (a full-screen
    /// non-transparent overlay would cover the whole display in black).
    Disabled,
}

/// Probe whether the GL context has an alpha channel and pick the overlay
/// transparency mode. Also prints the probe result so a log says which path
/// this machine took.
fn probe_overlay_transparency(gl: Option<&eframe::glow::Context>) -> OverlayTransparency {
    use eframe::glow::HasContext;
    // SAFETY: plain GL state queries on the context eframe has just created
    // and made current on this thread before calling the app creator.
    let (alpha, renderer) = match gl {
        Some(gl) => unsafe {
            gl.bind_framebuffer(eframe::glow::FRAMEBUFFER, None);
            (
                gl.get_parameter_i32(eframe::glow::ALPHA_BITS),
                gl.get_parameter_string(eframe::glow::RENDERER),
            )
        },
        None => (0, "no glow context".to_string()),
    };
    let mode = if alpha >= 8 {
        OverlayTransparency::Alpha
    } else if cfg!(windows) {
        OverlayTransparency::ColorKey
    } else {
        OverlayTransparency::Disabled
    };
    eprintln!(
        "overlay transparency: GL renderer {renderer:?}, GL_ALPHA_BITS={alpha} -> {}",
        match mode {
            OverlayTransparency::Alpha => "alpha blending",
            OverlayTransparency::ColorKey => "Windows layered-window colour key",
            OverlayTransparency::Disabled => "overlay disabled (no alpha and no colour key)",
        }
    );
    mode
}

struct HooksState {
    open: OpenHook,
    poll_pointer: Option<PointerPoll>,
    list_apps: Option<Box<dyn FnMut() -> Vec<String> + Send>>,
}

struct SessionHandle {
    cmd_tx: Sender<UiCmd>,
    thread: Option<std::thread::JoinHandle<()>>,
    repaint: std::sync::Arc<dyn Fn() + Send + Sync>,
}

impl Drop for SessionHandle {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(UiCmd::Shutdown);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl FreefallApp {
    fn new(cc: &eframe::CreationContext<'_>, hooks: Hooks, initial: InitialSettings) -> Self {
        // Theme: follow the system; light/dark both supported.
        cc.egui_ctx.set_theme(egui::ThemePreference::System);
        let mut state = AppState::new();
        // Saved UI settings (mode, brain URL, model, voice, safety); the
        // command line flags win for this run. The API key is never on disk.
        let settings_path = crate::ui_state::settings_path();
        let mut loaded = false;
        if let Some(path) = &settings_path
            && path.is_file()
        {
            state.settings = crate::ui_state::load_settings(path);
            loaded = true;
        }
        if initial.mode_explicit || !loaded {
            state.settings.mode = initial.mode;
        }
        state.settings.drive_consent |= initial.drive_consent;
        state.settings.private_mode = initial.private_mode || !initial.target_app.trim().is_empty();
        if !initial.target_app.trim().is_empty() {
            state.settings.target_app = initial.target_app.clone();
        }
        if initial.brain_url != freefall_client_core::protocol::DEFAULT_BRAIN_URL {
            state.settings.brain_url = initial.brain_url.clone();
        }
        let draw_paused_sent = state.settings.drawings_paused;
        let last_settings_mode = state.settings.mode;
        let mut state_settings_pos = state.settings.popover_pos;
        let mut state_settings_height = state.settings.popover_height;
        let hotkey = global_hotkey::GlobalHotKeyManager::new().ok();
        let shortcuts = (
            state.settings.open_shortcut.clone(),
            state.settings.talk_shortcut.clone(),
            state.settings.stop_shortcut.clone(),
        );
        let (hotkey_id, talk_hotkey_id, stop_hotkey_id) = register_shortcuts(hotkey.as_ref(), &shortcuts);
        state.refresh_notes();
        state.mic_devices = crate::mic::devices();
        let start_hidden = initial.hidden;
        let countdown_sent = crate::ui_state::clamp_countdown(state.settings.confirm_countdown);
        if !state.settings.onboarded && !loaded {
            state.onboarding_open = true;
        }
        let keys = state.keys.clone();
        let mut driver = None;
        if let Some(port) = initial.driver_port {
            let dir = initial
                .driver_dir
                .clone()
                .unwrap_or_else(|| std::env::temp_dir().join(format!("freefall-driver-{}", std::process::id())));
            match crate::driver::Driver::start(port, dir, &mut |line| eprintln!("{line}")) {
                Ok((d, _bound)) => driver = Some(d),
                Err(e) => eprintln!("{e}"),
            }
        }
        let initial_speech = speech_settings_of(&state.settings, &keys);
        let initial_voice_key = speech_key_of(&state.settings, &keys);
        let player = std::sync::Arc::new(crate::speech::PcmPlayer::new());
        let speech = crate::speech::Speech::with(initial_speech, initial_voice_key, player.clone());
        let overlay_transparency = probe_overlay_transparency(cc.gl.as_deref());
        state.note(format!(
            "overlay transparency: {}",
            match overlay_transparency {
                OverlayTransparency::Alpha => "alpha blending (GL has an alpha channel)",
                OverlayTransparency::ColorKey => "Windows layered-window colour key (GL has no alpha channel)",
                OverlayTransparency::Disabled => "disabled: no GL alpha and no colour key",
            }
        ));
        if overlay_transparency == OverlayTransparency::Disabled {
            eprintln!(
                "the GL context has no alpha channel and this system has no colour-key fallback: \
                 the companion overlay is disabled (the popover still works)"
            );
        }

        FreefallApp {
            state,
            model: BuddyModel::new(),
            hooks: HooksState {
                open: hooks.open,
                poll_pointer: hooks.poll_pointer,
                list_apps: hooks.list_apps,
            },
            session: None,
            overlays: Vec::new(),
            consent: None,
            tray: None,
            tray_status: None,
            tray_pause: None,
            tray_buddy: None,
            tray_update: None,
            _hotkey: hotkey,
            hotkey_id,
            window_rect: None,
            started: Instant::now(),
            last_settings_mode,
            ppp: 1.0,
            ui_rx: None,
            tray_rx: None,
            drawings: DrawBoard::new(),
            hover_drawing: None,
            draw_paused_sent,
            settings_path,
            popover_pos: state_settings_pos.take(),
            popover_pos_applied: false,
            popover_height_saved: state_settings_height.take(),
            last_saved_rect: None,
            quitting: false,
            last_rect_change: None,
            reconnect_at: None,
            reconnect_tries: 0,
            talk_hotkey_id,
            stop_hotkey_id,
            registered_shortcuts: shortcuts,
            last_update_check: None,
            key_check_rx: None,
            update_work: None,
            update_progress: std::sync::Arc::new(std::sync::Mutex::new(None)),
            speech_rx: None,
            speech_child: None,
            last_apps_refresh: None,
            driver,
            shot_reply: None,
            driver_quit: false,
            notes_cli_rx: None,
            first_look_start: None,
            first_look_session: false,
            first_look_sent: false,
            reconnect_after_first_look: false,
            start_hidden,
            countdown_sent,
            mic: None,
            mic_level: std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0)),
            talk_pointer: (0.0, 0.0),
            speech,
            player,
            memory_sent: String::new(),
            memory_want: String::new(),
            overlays_excluded: None,
            overlay_transparency,
        }
    }

    fn connect(&mut self, ctx: &egui::Context) {
        // Drop any existing session first.
        self.session = None;
        self.reconnect_at = None;
        self.state.begin_connect();
        let settings = self.state.settings.clone();
        let s = &settings;
        let non_empty = |v: &str| {
            let t = v.trim();
            (!t.is_empty()).then(|| t.to_string())
        };
        let spec = SessionSpec {
            brain_url: s.brain_url.clone(),
            mode: s.effective_mode(),
            drive_consent: s.drive_consent,
            private_app: if s.private_mode {
                Some(s.target_app.clone())
            } else {
                None
            },
            confirmations: s.confirmations,
            interactive: true,
            consent_path: None,
            provider: s.provider_spec().map(str::to_string),
            stt: non_empty(&s.stt),
            stt_language: non_empty(&s.stt_language),
            decider: non_empty(&s.decider),
            env: self.state.brain_env(),
            draw_paused: s.drawings_paused,
            memory: self.state.memory_context(),
            draw_visible: s.drawings_visible,
            voice_out: s.spoken_replies,
            hide_own_overlay: s.hide_own_overlay && !s.drawings_visible,
            routines: self.state.routines.catalog(),
            app_notes: s.app_notes,
            confirm_countdown: Some(crate::ui_state::clamp_countdown(s.confirm_countdown) as f64),
            pointer_tolerance: s.pointer_tolerance,
        };
        self.memory_sent.clear();
        self.memory_want = self.state.memory_context();
        self.overlays_excluded = None;
        self.drawings.clear();
        self.hover_drawing = None;
        self.draw_paused_sent = s.drawings_paused;
        let open = self.hooks.open.clone();
        let (ui_tx, ui_rx) = channel::<UiMsg>();
        let (cmd_tx, cmd_rx) = channel::<UiCmd>();
        let ctx2 = ctx.clone();
        let repaint: std::sync::Arc<dyn Fn() + Send + Sync> = std::sync::Arc::new(move || {
            ctx2.request_repaint();
        });
        let repaint2 = repaint.clone();
        let thread = std::thread::Builder::new()
            .name("freefall-session".into())
            .spawn(move || {
                session_thread::run_session(spec, Box::new(move |s, log| open(s, log)), ui_tx, cmd_rx, move || {
                    repaint2()
                });
            })
            .ok();
        self.session = Some(SessionHandle {
            cmd_tx,
            thread,
            repaint,
        });
        self.ui_rx = Some(ui_rx);
    }

    fn drain_messages(&mut self, ctx: &egui::Context) {
        let Some(rx) = self.ui_rx.take() else { return };
        let mut batch = Vec::new();
        while let Ok(m) = rx.try_recv() {
            batch.push(m);
        }
        self.ui_rx = Some(rx);
        let now = self.state.now();
        let now = if now == 0.0 {
            self.started.elapsed().as_secs_f64()
        } else {
            now
        };
        let ppp = self.ppp.max(0.01) as f64;
        for msg in batch {
            match msg {
                UiMsg::Connecting => {
                    self.state.status = ConnectionStatus::Connecting;
                    self.state.status_note.clear();
                }
                UiMsg::Connected(created, displays) => {
                    self.reconnect_tries = 0;
                    self.reconnect_at = None;
                    self.state.connected(&created);
                    self.set_overlays(&displays);
                    if self.first_look_session && !self.first_look_sent && self.consent.is_none() {
                        self.send_first_look(ctx);
                    }
                    self.state
                        .note(format!("session {} with {}", created.session, created.brain));
                    self.model.set_state(crate::buddy::BuddyState::Idle, None, now);
                }
                UiMsg::NeedsConsent(recipients) => {
                    self.consent = Some(ConsentView { recipients });
                }
                UiMsg::Started => {
                    self.consent = None;
                    self.state.note("consent: accepted");
                    if self.first_look_session && !self.first_look_sent {
                        self.send_first_look(ctx);
                    }
                }
                UiMsg::Note(line) => {
                    self.state.note(line);
                }
                UiMsg::Event(ev) => {
                    self.on_brain_event(ctx, &ev, now, ppp);
                }
                UiMsg::Overlay(events) => {
                    self.on_overlay(events, now);
                }
                UiMsg::Confirm(pending) => match pending {
                    Some(c) => {
                        self.state.mark_waiting(c.cmd_id.as_deref(), &c.summary);
                        self.model
                            .request_confirm(&c.confirm_id, &c.summary, c.countdown_s, now);
                    }
                    None => {
                        if self.model.confirm.is_some() {
                            self.model.confirm = None;
                            if self.model.state == crate::buddy::BuddyState::Waiting {
                                self.model.set_state(crate::buddy::BuddyState::Idle, None, now);
                            }
                        }
                    }
                },
                UiMsg::Clock(c) => self.state.on_clock(&c),
                UiMsg::Done(lines) => {
                    for l in lines {
                        self.state
                            .record_step(&l.cmd_id, &l.line, l.ok, l.error.as_deref(), l.via.as_deref());
                    }
                }
                UiMsg::RoutineCandidate(cand) => {
                    self.state.routine_candidate =
                        cand.as_deref().and_then(|t| serde_json::from_str(t).ok()).map(|plan| {
                            let title = self.state.tasks.first().map(|t| t.title.clone()).unwrap_or_default();
                            (title, plan)
                        });
                    self.state.notes_error = None;
                }
                UiMsg::Voice(frames) => {
                    if self.state.settings.spoken_replies {
                        for pcm in frames {
                            self.player.play(pcm);
                        }
                    }
                }
                UiMsg::Unreachable(e) => {
                    self.state.unreachable(e.clone());
                    self.model.show_error(&e, now);
                    self.state.note(format!("unreachable: {e}"));
                }
                UiMsg::Disconnected(why) => {
                    if let Some(mic) = self.mic.take() {
                        mic.stop();
                    }
                    self.player.stop();
                    self.state.listening = false;
                    self.state.live = false;
                    self.state.live_detail = None;
                    self.state.live_who = None;
                    self.state.live_transcript = None;
                    self.state.mic_level = 0.0;
                    self.state.note(format!("disconnected: {why}"));
                    if why != "closed" && why != "stopped" {
                        // The brain closed the session or died: try again
                        // shortly (with backoff), as the macOS app reconnects.
                        self.model.show_error(&why, now);
                        let wait = match self.reconnect_tries {
                            0 => 2.0,
                            1 => 4.0,
                            2 => 8.0,
                            _ => 30.0,
                        };
                        self.reconnect_tries = self.reconnect_tries.saturating_add(1);
                        self.reconnect_at = Some(Instant::now() + std::time::Duration::from_secs_f64(wait));
                    }
                    self.state.disconnected();
                    self.session = None;
                    self.overlays.clear();
                }
            }
        }
    }

    fn set_overlays(&mut self, displays: &[freefall_client_core::protocol::DisplayInfo]) {
        if self.overlay_transparency == OverlayTransparency::Disabled {
            self.overlays.clear();
            return;
        }
        self.overlays = displays
            .iter()
            .map(|d| OverlayView {
                display_id: d.id,
                rect: [d.origin[0], d.origin[1], d.width_pt, d.height_pt],
                passthrough: None,
                viewport_id: ViewportId::from_hash_of(("freefall_overlay", d.id)),
            })
            .collect();
    }

    fn on_brain_event(&mut self, _ctx: &egui::Context, ev: &BrainEvent, now: f64, ppp: f64) {
        // AppState handles labels/tasks/say/errors; the overlay mirrors them.
        self.state.on_event(ev);
        match ev {
            BrainEvent::Label(l) => {
                self.model.set_label(&l.label, l.detail.as_deref(), now);
            }
            BrainEvent::Say(s) => {
                self.state.show_answer(&s.text);
                self.model.say(&s.text, now);
                // Spoken replies, unless Live is already talking itself.
                if self.state.settings.spoken_replies && !self.state.live {
                    self.speech.speak(&s.text);
                }
            }
            BrainEvent::LiveState(l) => {
                if l.on {
                    self.model.set_state(crate::buddy::BuddyState::Listening, None, now);
                } else {
                    self.model.set_state(crate::buddy::BuddyState::Idle, None, now);
                    self.player.stop();
                    if let Some(err) = &l.error {
                        self.state.note(format!("live: {err}"));
                    }
                }
            }
            BrainEvent::Error(e) => {
                let notice = freefall_client_core::disclosure::recipient(&e.message, &|_| None);
                let _ = notice;
                self.model.show_error(&e.message, now);
                self.model.say(&e.message, now);
            }
            BrainEvent::TaskUpdated(t) => {
                if self.first_look_session && t.state == "done" {
                    self.first_look_sent = false;
                    self.first_look_session = false;
                    let ms = self.first_look_start.map(|s| s.elapsed().as_millis()).unwrap_or(0);
                    self.state.first_look_done = Some(format!(
                        "Done in {ms} ms: \u{201c}scroll down\u{201d} became a scroll, with no model. Dry run, nothing moved."
                    ));
                    // Back to the user's own choices for the next connect.
                    self.reconnect_after_first_look = true;
                    return;
                }
                // A task finished: the companion lands ("Done").
                if let Some(t) = self.state.tasks.first() {
                    if t.state == "done" {
                        self.model.set_state(crate::buddy::BuddyState::Done, None, now);
                    }
                }
            }
            _ => {}
        }
        let _ = ppp;
    }

    fn on_overlay(&mut self, events: Vec<freefall_client_core::session::OverlayEvent>, now: f64) {
        for ev in events {
            let ttl = ev.ttl_ms.map(|ms| ms as f64 / 1000.0);
            match ev.mark {
                OverlayMark::Point { x, y, label, area } => {
                    let p = Pt::new(x as f32, y as f32);
                    self.model.point_to(p, now);
                    if let Some(a) = area {
                        self.model.add_ink(Ink {
                            shape: InkShape::Highlight,
                            rect: [a[0] as f32, a[1] as f32, a[2] as f32, a[3] as f32],
                            end: None,
                            text: None,
                            until: now + 6.0,
                            fade: 0.8,
                        });
                    }
                    if let Some(l) = label {
                        self.model.add_ink(Ink {
                            shape: InkShape::Label,
                            rect: [x as f32, y as f32, 0.0, 0.0],
                            end: None,
                            text: Some(l),
                            until: now + 6.0,
                            fade: 0.8,
                        });
                    }
                }
                OverlayMark::Box { rect, label } => {
                    let shape = if ttl.is_some() {
                        InkShape::Rect
                    } else {
                        InkShape::Highlight
                    };
                    self.model.add_ink(Ink {
                        shape,
                        rect: [rect[0] as f32, rect[1] as f32, rect[2] as f32, rect[3] as f32],
                        end: None,
                        text: label.clone(),
                        until: now + ttl.unwrap_or(6.0) + 0.8,
                        fade: 0.8,
                    });
                }
                OverlayMark::Circle { x, y, r, label } => {
                    self.model.add_ink(Ink {
                        shape: InkShape::Circle,
                        rect: [
                            x as f32 - r as f32,
                            y as f32 - r as f32,
                            (2.0 * r) as f32,
                            (2.0 * r) as f32,
                        ],
                        end: None,
                        text: label,
                        until: now + ttl.unwrap_or(6.0) + 0.8,
                        fade: 0.8,
                    });
                }
                OverlayMark::Arrow { x1, y1, x2, y2, label } => {
                    let minx = x1.min(x2) as f32;
                    let miny = y1.min(y2) as f32;
                    self.model.add_ink(Ink {
                        shape: InkShape::Arrow,
                        rect: [minx, miny, (x1 - x2).abs() as f32, (y1 - y2).abs() as f32],
                        end: Some((x2 as f32, y2 as f32)),
                        text: label,
                        until: now + ttl.unwrap_or(6.0) + 0.8,
                        fade: 0.8,
                    });
                }
                OverlayMark::Text { x, y, text } => {
                    self.model.add_ink(Ink {
                        shape: InkShape::Text,
                        rect: [x as f32, y as f32, 0.0, 0.0],
                        end: None,
                        text: Some(text),
                        until: now + ttl.unwrap_or(6.0) + 0.8,
                        fade: 0.8,
                    });
                }
                OverlayMark::Preview { x, y } => {
                    self.model.preview_to(Pt::new(x as f32, y as f32), now);
                }
                OverlayMark::PreviewCancel => {
                    if let Some(p) = self.current_pointer() {
                        self.model.cancel_preview(Pt::new(p.0 as f32, p.1 as f32), now);
                    }
                }
                OverlayMark::Draw {
                    id,
                    spec,
                    place,
                    draw_time,
                } => {
                    let item = DrawItem::new(
                        id.clone(),
                        (*spec).clone(),
                        (*place).clone(),
                        now,
                        freefall_client_core::draw::LIFE_SECONDS,
                        draw_time,
                    );
                    let _ = self.drawings.add(item);
                }
                OverlayMark::Erase { id } => {
                    self.drawings.erase(&id);
                }
                OverlayMark::EraseTouching { rect } => {
                    self.drawings.erase_touching(rect);
                }
                OverlayMark::Clear => {
                    self.model.clear_ink();
                    self.drawings.clear();
                    self.hover_drawing = None;
                }
            }
        }
    }

    fn current_pointer(&mut self) -> Option<(f64, f64)> {
        let poll = self.hooks.poll_pointer.as_mut()?;
        poll()
    }

    fn send(&self, cmd: UiCmd) {
        if let Some(s) = &self.session {
            let _ = s.cmd_tx.send(cmd);
            (s.repaint)();
        }
    }

    /// The test driver (`--test-driver PORT`): answer commands from the HTTP
    /// side on the UI thread, check the pending `wait`, and finish any
    /// screenshot that arrived.
    fn poll_driver(&mut self, ctx: &egui::Context) {
        // A screenshot reply from egui arrives as an input event. One frame
        // after the request the command was sent, so the event shows up the
        // next time this runs.
        if let Some((name, reply, requested)) = self.shot_reply.take() {
            let shot = ctx.input(|i| {
                i.events.iter().find_map(|e| match e {
                    egui::Event::Screenshot { image, .. } => Some(image.clone()),
                    _ => None,
                })
            });
            if let Some(img) = shot {
                let [w, h] = img.size;
                let mut rgba = Vec::with_capacity(w * h * 4);
                for px in &img.pixels {
                    let [r, g, b, a] = px.to_array();
                    rgba.extend_from_slice(&[r, g, b, a]);
                }
                let png = crate::driver::png_rgba(w, h, &rgba);
                let path = self
                    .driver
                    .as_ref()
                    .map(|d| d.dir.join(format!("{name}.png")))
                    .unwrap_or_else(|| std::env::temp_dir().join(format!("{name}.png")));
                let written = std::fs::write(&path, &png).is_ok();
                let value = serde_json::json!({
                    "ok": written,
                    "path": path.display().to_string(),
                    "width": w,
                    "height": h,
                    "bytes": png.len(),
                });
                if let Some(d) = self.driver.as_mut() {
                    d.log(serde_json::json!({"cmd": "screenshot", "name": name, "written": written}));
                }
                let _ = reply.send(value);
            } else if requested.elapsed() < std::time::Duration::from_secs(10) {
                self.shot_reply = Some((name, reply, requested));
            } else {
                let _ = reply.send(serde_json::json!({"ok": false, "error": "no screenshot arrived"}));
            }
        }
        let Some(mut driver) = self.driver.take() else { return };
        let state = self.driver_state();
        if let Some((reply, value)) = driver.poll_wait(&state) {
            let _ = reply.send(value);
        }
        while let Some(pending) = driver.poll() {
            let body = pending.body.clone();
            let cmd = body["cmd"].as_str().unwrap_or("").to_string();
            driver.log(serde_json::json!({"in": body}));
            let value = match cmd.as_str() {
                "state" => {
                    let mut s = state.clone();
                    s["ok"] = serde_json::json!(true);
                    s
                }
                "wait" => {
                    driver.set_wait(
                        body["for"].clone(),
                        body["timeout_ms"].as_u64().unwrap_or(10_000),
                        pending.reply,
                    );
                    self.driver = Some(driver);
                    return;
                }
                "screenshot" => {
                    let name = body["name"].as_str().unwrap_or("screenshot").to_string();
                    ctx.send_viewport_cmd_to(
                        ViewportId::ROOT,
                        ViewportCommand::Screenshot(egui::UserData::new(name.clone())),
                    );
                    self.shot_reply = Some((name, pending.reply, std::time::Instant::now()));
                    self.driver = Some(driver);
                    return;
                }
                "trace" => serde_json::json!({"ok": true, "trace": driver.trace()}),
                "quit" => {
                    self.driver_quit = true;
                    self.quitting = true;
                    let _ = pending.reply.send(serde_json::json!({"ok": true, "quitting": true}));
                    self.driver = Some(driver);
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                    return;
                }
                "action" => self.driver_action(ctx, &body),
                other => serde_json::json!({"ok": false, "error": format!("unknown cmd {other}")}),
            };
            let _ = pending.reply.send(value);
        }
        self.driver = Some(driver);
    }

    /// The JSON snapshot `GET /state` and `wait` see. No secrets (the API
    /// key value is never included; only whether one is set).
    fn driver_state(&self) -> serde_json::Value {
        use serde_json::json;
        let st = &self.state;
        let tasks: Vec<serde_json::Value> = st
            .tasks
            .iter()
            .take(20)
            .map(|t| {
                json!({
                    "run": t.run, "task_id": t.task_id, "title": t.title, "state": t.state,
                    "mode": t.mode, "seconds": t.duration(st.now()),
                    "steps": t.steps.iter().map(|s| json!({
                        "id": s.id, "line": s.line, "text": s.text, "status": format!("{:?}", s.status).to_lowercase(),
                        "ok": s.ok, "total_ms": s.total_ms(),
                    })).collect::<Vec<_>>(),
                })
            })
            .collect();
        let routine_names = st.routine_names();
        let mut m = serde_json::Map::new();
        let mut put = |k: &str, v: serde_json::Value| {
            m.insert(k.to_string(), v);
        };
        put("connected", json!(st.status == ConnectionStatus::Connected));
        put(
            "status",
            json!(match st.status {
                ConnectionStatus::Off => "off",
                ConnectionStatus::Connecting => "connecting",
                ConnectionStatus::Connected => "connected",
                ConnectionStatus::Unreachable => "unreachable",
            }),
        );
        put("status_note", json!(st.status_note));
        put("session", json!(st.session));
        put("brain", json!(st.brain));
        put("label", json!(format!("{:?}", st.label)));
        put("answer", json!(st.answer.as_ref().map(|a| a.text.clone())));
        put(
            "answer_kind",
            json!(st.answer.as_ref().map(|a| match a.kind {
                crate::ui_state::AnswerKind::Say => "say",
                crate::ui_state::AnswerKind::Problem => "problem",
            })),
        );
        put("tasks", json!(tasks));
        put(
            "recent",
            json!(
                st.recent(8)
                    .iter()
                    .map(|r| json!({"title": r.title, "landed": r.landed, "run": r.run}))
                    .collect::<Vec<_>>()
            ),
        );
        put("current_task", json!(st.current().map(|t| t.title.clone())));
        put("listening", json!(st.listening));
        put("mic_level", json!(st.mic_level));
        put("live", json!(st.live));
        put("live_detail", json!(st.live_detail));
        put("live_who", json!(st.live_who));
        put("live_transcript", json!(st.live_transcript));
        put(
            "memory_count",
            json!(st.memory.contents.tasks.len() + st.memory.contents.preferences.len()),
        );
        put(
            "routine_candidate",
            json!(st.routine_candidate.as_ref().map(|(t, _)| t.clone())),
        );
        put("routine_names", json!(routine_names));
        put("notes", json!(st.notes_list));
        put("notes_enabled", json!(st.notes_enabled));
        put("notes_error", json!(st.notes_error));
        put("pending_remove_note", json!(st.pending_remove_note));
        put("running_apps", json!(st.running_apps));
        put(
            "key_source",
            json!(match st.key_source() {
                crate::ui_state::KeySource::None => "none",
                crate::ui_state::KeySource::Typed => "typed",
                crate::ui_state::KeySource::Saved => "saved",
                crate::ui_state::KeySource::Env(_) => "env",
            }),
        );
        put("key_missing", json!(st.key_missing()));
        put("key_check", json!(st.key_check));
        put("key_checking", json!(st.key_checking));
        put("saved_keys", json!(st.keys.keys.keys().cloned().collect::<Vec<_>>()));
        put("voices", json!(st.voices.len()));
        put(
            "speech_states",
            json!(
                st.speech_states
                    .iter()
                    .map(|(k, v)| (k.clone(), format!("{v:?}")))
                    .collect::<std::collections::BTreeMap<_, _>>()
            ),
        );
        put("speech_working", json!(st.speech_working));
        put("speech_runtime", json!(st.speech_runtime));
        put("speech_removal_error", json!(st.speech_removal_error));
        put("update_phase", json!(st.update_phase.menu_title()));
        put(
            "update_phase_kind",
            json!(match st.update_phase {
                crate::ui_state::UpdatePhase::Idle => "idle",
                crate::ui_state::UpdatePhase::Checking => "checking",
                crate::ui_state::UpdatePhase::Available(_) => "available",
                crate::ui_state::UpdatePhase::Downloading(..) => "downloading",
                crate::ui_state::UpdatePhase::Ready(_) => "ready",
                crate::ui_state::UpdatePhase::Installing => "installing",
            }),
        );
        put("update_note", json!(st.update_note));
        put("onboarding_open", json!(st.onboarding_open));
        put("onboarding_step", json!(st.onboarding_step));
        put("first_look_done", json!(st.first_look_done));
        put("first_look_err", json!(st.first_look_err));
        put("settings_open", json!(st.settings_open));
        put("history_open", json!(st.history_open));
        put("consent", json!(self.consent.as_ref().map(|c| c.recipients.clone())));
        put("overlay_count", json!(self.overlays.len()));
        put("overlays_excluded", json!(self.overlays_excluded));
        put(
            "overlay_transparency",
            json!(match self.overlay_transparency {
                OverlayTransparency::Alpha => "alpha",
                OverlayTransparency::ColorKey => "color-key",
                OverlayTransparency::Disabled => "disabled",
            }),
        );
        put("drawings", json!(self.drawings.items.len()));
        put(
            "confirm",
            json!(
                self.model
                    .confirm
                    .as_ref()
                    .map(|c| json!({"id": c.id, "summary": c.summary}))
            ),
        );
        let s = &st.settings;
        put(
            "settings",
            json!({
                "mode": s.mode.as_str(),
                "effective_mode": s.effective_mode().as_str(),
                "provider": s.provider,
                "stt": s.stt,
                "stt_language": s.stt_language,
                "decider": s.decider,
                "live_provider": s.live_provider,
                "spoken_replies": s.spoken_replies,
                "voice_engine_speech": s.voice_engine_speech,
                "voice_name": s.voice_name,
                "voice_rate": s.voice_rate,
                "speech_model": s.speech_model,
                "confirmations": s.confirmations,
                "confirm_countdown": s.confirm_countdown,
                "pointer_tolerance": s.pointer_tolerance.as_str(),
                "companion_speed": s.companion_speed,
                "show_buddy": s.show_buddy,
                "follow_pointer": s.follow_pointer,
                "drawings_paused": s.drawings_paused,
                "drawings_visible": s.drawings_visible,
                "hide_own_overlay": s.hide_own_overlay,
                "memory_enabled": s.memory_enabled,
                "app_notes": s.app_notes,
                "private_mode": s.private_mode,
                "target_app": s.target_app,
                "drive_consent": s.drive_consent,
                "launch_at_login": s.launch_at_login,
                "open_shortcut": s.open_shortcut,
                "talk_shortcut": s.talk_shortcut,
                "stop_shortcut": s.stop_shortcut,
                "microphone": s.microphone,
                "update_daily": s.update_daily,
                "brain_url": s.brain_url,
                "onboarded": s.onboarded,
            }),
        );
        put(
            "log_tail",
            json!(st.log.iter().rev().take(30).cloned().collect::<Vec<_>>()),
        );
        serde_json::Value::Object(m)
    }

    /// One `action` command from the test driver: the same code paths the
    /// widgets use (through `handle_popover_actions` or the matching method).
    fn driver_action(&mut self, ctx: &egui::Context, body: &serde_json::Value) -> serde_json::Value {
        use serde_json::json;
        let name = body["action"].as_str().unwrap_or("");
        let mut acts = PopoverActions::default();
        match name {
            "ask" => acts.ask = body["text"].as_str().map(str::to_string),
            "run_routine" => acts.run_routine = body["name"].as_str().map(str::to_string),
            "stop" => acts.stop = true,
            "confirm" => {
                let approved = body["approved"].as_bool().unwrap_or(true);
                self.send(UiCmd::Confirm { approved });
                self.state.note(format!("driver: confirm {approved}"));
            }
            "mode" => {
                if let Some(m) = body["mode"].as_str().and_then(Mode::parse) {
                    self.state.settings.mode = m;
                    acts.mode_changed = Some(m);
                }
            }
            "provider" => {
                acts.pick_provider = body["provider"].as_str().map(str::to_string);
            }
            "key_save" => {
                let vendor = body["vendor"].as_str().unwrap_or("openai").to_string();
                let key = body["key"].as_str().unwrap_or("").to_string();
                acts.key_save = Some((vendor, key));
            }
            "key_check" => {
                let vendor = body["vendor"].as_str().unwrap_or("openai").to_string();
                let key = body["key"].as_str().unwrap_or("").to_string();
                acts.key_check = Some((vendor, key));
            }
            "key_remove" => acts.key_remove = body["vendor"].as_str().map(str::to_string),
            "add_note" => {
                if let (Some(app), Some(note)) = (body["app"].as_str(), body["note"].as_str()) {
                    acts.add_note = Some((app.to_string(), note.to_string()));
                }
            }
            "remove_note" => acts.remove_note = body["app"].as_str().map(str::to_string),
            "ask_remove_note" => acts.ask_remove_note = body["app"].as_str().map(str::to_string),
            "confirm_remove_note" => acts.confirm_remove_note = true,
            "cancel_remove_note" => acts.cancel_remove_note = true,
            "save_routine" => acts.save_routine = body["name"].as_str().map(str::to_string),
            "remove_routine" => acts.remove_routine = body["name"].as_str().map(str::to_string),
            "dismiss_routine" => acts.dismiss_routine = true,
            "test_voice" => acts.test_voice = true,
            "speech_install" => acts.speech_install = body["id"].as_str().map(str::to_string),
            "speech_remove" => acts.speech_remove = body["id"].as_str().map(str::to_string),
            "speech_cancel" => acts.speech_cancel = true,
            "speech_refresh" => acts.speech_refresh = true,
            "update_action" => acts.update_action = true,
            "install_update" => {
                if let crate::ui_state::UpdatePhase::Ready(offer) = self.state.update_phase.clone() {
                    self.install_update(ctx, offer);
                }
            }
            "talk_start" => self.start_talk(ctx),
            "talk_stop" => self.stop_talk(),
            "live_start" => self.start_live(ctx),
            "live_stop" => self.stop_live(),
            "dismiss_answer" => acts.dismiss_answer = true,
            "insert_answer" => acts.insert_answer = true,
            "replay" => acts.replay_task = body["run"].as_str().map(str::to_string),
            "clear_memory" => acts.clear_memory = true,
            "open_settings" => acts.open_settings = true,
            "close_settings" => acts.close_settings = true,
            "open_history" => acts.open_history = true,
            "close_history" => acts.close_history = true,
            "open_onboarding" => acts.run_onboarding = true,
            "close_onboarding" => acts.close_onboarding = true,
            "onboarding_next" => acts.onboarding_next = true,
            "onboarding_back" => acts.onboarding_back = true,
            "first_look" => acts.first_look = true,
            "refresh_apps" => acts.refresh_apps = true,
            "reconnect" => acts.reconnect = true,
            "copy_report" => {
                let report = self.build_report();
                ctx.copy_text(report.clone());
                return json!({"ok": true, "report_chars": report.len(), "has_key_value": report.contains(&self.state.api_key.value) && !self.state.api_key.value.is_empty()});
            }
            "report" => {
                return json!({"ok": true, "report": self.build_report()});
            }
            "launch_at_login" => {
                let on = body["on"].as_bool().unwrap_or(false);
                self.state.settings.launch_at_login = on;
                acts.launch_at_login_changed = true;
            }
            "shortcuts" => {
                if let Some(v) = body["open"].as_str() {
                    self.state.settings.open_shortcut = v.to_string();
                }
                if let Some(v) = body["talk"].as_str() {
                    self.state.settings.talk_shortcut = v.to_string();
                }
                if let Some(v) = body["stop"].as_str() {
                    self.state.settings.stop_shortcut = v.to_string();
                }
                acts.shortcuts_changed = true;
            }
            "pointer_tolerance" => {
                if let Some(t) = body["tolerance"]
                    .as_str()
                    .and_then(freefall_client_core::safety::PointerTolerance::parse)
                {
                    self.state.settings.pointer_tolerance = t;
                    acts.pointer_tolerance_changed = true;
                }
            }
            "set_settings" => {
                let patch = &body["settings"];
                if let Some(s) = patch.as_object() {
                    let mut st = self.state.settings.clone();
                    let mut v = serde_json::to_value(&st).unwrap_or(json!({}));
                    for (k, val) in s {
                        v[k] = val.clone();
                    }
                    if let Ok(new) = serde_json::from_value::<crate::ui_state::Settings>(v) {
                        let key_changed = st.provider != new.provider
                            || st.live_provider != new.live_provider
                            || st.stt != new.stt
                            || st.stt_language != new.stt_language
                            || st.decider != new.decider
                            || st.brain_url != new.brain_url
                            || st.voice_engine_speech != new.voice_engine_speech
                            || st.voice_name != new.voice_name
                            || (st.voice_rate - new.voice_rate).abs() > f64::EPSILON
                            || st.speech_model != new.speech_model;
                        st = new;
                        self.state.settings = st;
                        acts.settings_changed = true;
                        if key_changed {
                            // A model/voice change applies on a fresh session.
                            acts.settings_changed = true;
                            self.state.settings = self.state.settings.clone();
                            if self.state.status == ConnectionStatus::Connected {
                                self.connect(ctx);
                            }
                        }
                    }
                }
            }
            other => return json!({"ok": false, "error": format!("unknown action {other}")}),
        }
        self.handle_popover_actions(ctx, acts);
        json!({"ok": true, "action": name, "state": self.driver_state()})
    }

    fn handle_popover_actions(&mut self, ctx: &egui::Context, actions: PopoverActions) {
        if let Some(text) = actions.ask {
            self.state.draft.clear();
            if let Some(s) = &self.session {
                let _ = s.cmd_tx.send(UiCmd::Text(text.clone()));
                (s.repaint)();
            }
            self.state.note(format!("ask: {text}"));
        }
        if actions.stop {
            self.send(UiCmd::Stop);
            self.speech.stop();
            self.player.stop();
        }
        if let Some(on) = actions.live {
            if on {
                self.start_live(ctx);
            } else {
                self.stop_live();
            }
        }
        if actions.clear_memory {
            if let Err(e) = self.state.memory.clear() {
                self.state.note(e);
            }
            self.memory_want.clear();
        }
        if actions.reconnect {
            self.connect(ctx);
        }
        if actions.drive_consent_changed {
            self.last_settings_mode = self.state.settings.mode;
        }
        if let Some(mode) = actions.mode_changed {
            let _ = mode;
            self.last_settings_mode = self.state.settings.mode;
            // Mode changes reconnect, as the macOS app does.
            if self.state.status == ConnectionStatus::Connected {
                self.connect(ctx);
            }
        }
        if actions.dismiss_answer {
            self.state.answer = None;
        }
        if actions.copy_answer {
            if let Some(a) = &self.state.answer {
                ctx.copy_text(a.text.clone());
                self.state.note("copied the answer");
            }
        }
        if actions.open_history {
            self.state.history_open = true;
        }
        if actions.close_history {
            self.state.history_open = false;
        }
        if actions.open_settings {
            self.state.settings_open = true;
        }
        if actions.close_settings {
            self.state.settings_open = false;
        }
        if actions.target_app_changed || actions.brain_url_changed {
            // Applied on the next reconnect (or the mode change above).
        }
        if actions.settings_changed
            && let Some(path) = &self.settings_path
            && let Err(e) = crate::ui_state::save_settings(path, &self.state.settings)
        {
            self.state.note(e);
        }
        if actions.restart_brain && self.state.status == ConnectionStatus::Connected {
            // The brain reads the model, key and voice at start: reconnect so
            // the platform opener can restart the bundled brain with them.
            self.state.note("restarting with the new settings");
            self.connect(ctx);
        }
        if actions.settings_changed {
            // Drawings visible / hide overlay and memory/toggles that do not
            // restart the brain: apply them to the running session.
            self.memory_want = self.state.memory_context();
            let sp = speech_settings_of(&self.state.settings, &self.state.keys);
            let key = speech_key_of(&self.state.settings, &self.state.keys);
            self.speech.configure(sp, key);
            if !self.state.settings.spoken_replies {
                self.speech.stop();
                self.player.stop();
            }
            if self.state.status == ConnectionStatus::Connected {
                self.send(UiCmd::SetMemory(self.memory_want.clone()));
                self.memory_sent = self.memory_want.clone();
            }
        }
        if let Some(on) = actions.talk {
            if on {
                self.start_talk(ctx);
            } else {
                self.stop_talk();
            }
        }
        if actions.insert_answer {
            if let Some(a) = &self.state.answer {
                self.send(UiCmd::InsertAnswer(a.text.clone()));
                self.state.note("typing the answer into the focused field");
            }
        }
        if let Some(run) = actions.replay_task {
            self.send(UiCmd::ActivateTask(run));
        }
        if let Some(name) = actions.run_routine {
            self.send(UiCmd::RunRoutine(name));
        }
        if let Some(name) = actions.save_routine {
            if self.state.save_candidate_routine(&name) {
                self.send(UiCmd::SetRoutines(self.state.routines.catalog()));
                self.state.note(format!("routine saved: {name}"));
            }
        }
        if actions.dismiss_routine {
            self.state.routine_candidate = None;
            self.state.notes_error = None;
        }
        if let Some(name) = actions.remove_routine {
            match self.state.routines.remove(&name) {
                Ok(_) => {
                    self.send(UiCmd::SetRoutines(self.state.routines.catalog()));
                }
                Err(e) => self.state.notes_error = Some(e),
            }
        }
        if let Some((app, line)) = actions.add_note {
            self.state.add_note(&app, &line);
        }
        if let Some(app) = actions.remove_note {
            self.state.remove_notes(&app);
        }
        if actions.run_onboarding {
            self.state.onboarding_open = true;
            self.state.onboarding_step = 0;
        }
        if actions.copy_report {
            let report = self.build_report();
            ctx.copy_text(report);
            self.state.about_note = Some("Copied".into());
        }
        if actions.check_updates {
            self.check_updates(ctx);
        }
        if actions.update_action {
            self.update_action(ctx);
        }
        if let Some(name) = actions.pick_provider {
            let p = crate::keys::provider_by_name(&name);
            let model = self.state.preselected_model(p.name);
            self.state.settings.provider = crate::keys::provider_spec(p.name, &model);
            self.state.api_key.value.clear();
            self.state.api_key.vendor = p.vendor.to_string();
            self.state.key_check = None;
            self.last_settings_mode = self.state.settings.mode;
            self.save_settings_now();
            if self.state.status == ConnectionStatus::Connected {
                self.state.note("restarting with the new settings");
                self.connect(ctx);
            }
        }
        if let Some((vendor, key)) = actions.key_save {
            self.start_key_check(ctx, vendor, key, true);
        }
        if let Some((vendor, key)) = actions.key_check {
            self.start_key_check(ctx, vendor, key, false);
        }
        if let Some(vendor) = actions.key_remove {
            if let Err(e) = self.state.keys.remove(&vendor) {
                self.state.note(e.clone());
                self.state.key_check = Some(e);
            } else {
                self.state.key_check = Some("Saved key removed.".into());
                self.state.note("saved key removed");
            }
        }
        if actions.test_voice {
            self.play_test_reply();
        }
        if let Some(id) = actions.speech_install {
            self.start_speech_install(ctx, &id);
        }
        if let Some(id) = actions.speech_remove {
            self.start_speech_remove(ctx, &id);
        }
        if actions.speech_cancel {
            if let Some(mut child) = self.speech_child.take() {
                let _ = child.kill();
                let _ = child.wait();
                self.speech_rx = None;
                if let Some(id) = self.state.speech_working.take() {
                    self.state
                        .speech_states
                        .insert(id, crate::ui_state::SpeechModelState::Missing);
                }
                self.state.note("speech model download cancelled");
            }
        }
        if actions.speech_refresh {
            self.refresh_speech_status(ctx);
        }
        if let Some(app) = actions.ask_remove_note {
            self.state.pending_remove_note = Some(app);
        }
        if actions.confirm_remove_note {
            if let Some(app) = self.state.pending_remove_note.take() {
                self.state.remove_notes(&app);
            }
        }
        if actions.cancel_remove_note {
            self.state.pending_remove_note = None;
        }
        if actions.close_onboarding {
            self.state.onboarding_open = false;
            self.state.settings.onboarded = true;
            self.state.onboarding_step = 0;
            self.save_settings_now();
        }
        if actions.onboarding_next {
            let steps = crate::popover::ONBOARDING_STEPS;
            self.state.onboarding_step = (self.state.onboarding_step + 1).min(steps.saturating_sub(1));
        }
        if actions.onboarding_back {
            self.state.onboarding_step = self.state.onboarding_step.saturating_sub(1);
        }
        if actions.pointer_tolerance_changed {
            self.send(UiCmd::SetPointerTolerance(self.state.settings.pointer_tolerance));
        }
        if actions.speed_changed {
            self.model.set_speed(self.state.settings.companion_speed);
        }
        if actions.refresh_apps {
            self.refresh_apps();
        }
        if actions.first_look {
            self.start_first_look(ctx);
        }
        if actions.launch_at_login_changed {
            match crate::autostart::set(self.state.settings.launch_at_login) {
                Ok(note) => {
                    self.state.launch_note = Some(note);
                }
                Err(e) => {
                    self.state.launch_note = Some(e.clone());
                    self.state.settings.launch_at_login = crate::autostart::is_on();
                    self.state.note(e);
                }
            }
        }
        if actions.shortcuts_changed {
            let want = (
                self.state.settings.open_shortcut.clone(),
                self.state.settings.talk_shortcut.clone(),
                self.state.settings.stop_shortcut.clone(),
            );
            if want != self.registered_shortcuts {
                let (o, t, st) = register_shortcuts(self._hotkey.as_ref(), &want);
                self.hotkey_id = o;
                self.talk_hotkey_id = t;
                self.stop_hotkey_id = st;
                self.registered_shortcuts = want;
                self.state.note("shortcuts registered again");
            }
        }
        if actions.quit {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
    }

    /// Build "Copy a report" from what the app shows and the allowlisted brain
    /// log lines. Never includes the API key, the request text or the screen.
    fn build_report(&self) -> String {
        let s = &self.state.settings;
        let mode = crate::ui_state::mode_title(s.effective_mode()).to_lowercase();
        let capture = if s.private_mode && !s.target_app.trim().is_empty() {
            "app".to_string()
        } else {
            "screen".to_string()
        };
        let key = match self.state.key_source() {
            crate::ui_state::KeySource::None => "not-needed",
            crate::ui_state::KeySource::Typed => "typed",
            crate::ui_state::KeySource::Saved => "saved",
            crate::ui_state::KeySource::Env(_) => "env",
        };
        let last = self.state.tasks.first().map(|t| crate::report::LastTask {
            state: t.state.clone(),
            mode: t.mode.clone(),
            steps: t.steps.len(),
            seconds: t.duration(self.state.now()),
        });
        let facts = crate::report::Facts {
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            os: format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
            mode,
            capture_mode: capture,
            provider: s.provider.clone(),
            model_key: key.to_string(),
            brain: format!(
                "{} at {}",
                match self.state.status {
                    ConnectionStatus::Off => "off",
                    ConnectionStatus::Connecting => "connecting",
                    ConnectionStatus::Connected => "connected",
                    ConnectionStatus::Unreachable => "unreachable",
                },
                s.brain_url
            ),
            last_task: last,
            last_problem: self.state.last_error.clone(),
        };
        let logs = freefall_client_core::logs::recent(64 * 1024);
        let secrets: Vec<String> = if self.state.api_key.value.is_empty() {
            Vec::new()
        } else {
            vec![self.state.api_key.value.clone()]
        };
        let home = std::env::var("HOME")
            .or_else(|_| std::env::var("USERPROFILE"))
            .unwrap_or_default();
        crate::report::text(&facts, &logs, &secrets, &home)
    }

    /// Start the key check (and save on success): one free request to the
    /// company via `http::get`; the key never logs or is written anywhere
    /// unless the check passes and saving was asked.
    fn start_key_check(&mut self, ctx: &egui::Context, vendor: String, key: String, save: bool) {
        if self.key_check_rx.is_some() {
            return;
        }
        let (tx, rx) = channel::<(String, String, bool, crate::keys::KeyVerdict)>();
        self.key_check_rx = Some(rx);
        self.state.key_checking = true;
        self.state.key_check = Some("Checking the key…".into());
        let ctx2 = ctx.clone();
        let allow_cleartext = std::env::var("FREEFALL_ALLOW_CLEARTEXT_BASE_URL").as_deref() == Ok("1");
        std::thread::spawn(move || {
            let custom = std::env::var(format!(
                "FREEFALL_{}_BASE_URL",
                vendor.to_ascii_uppercase().replace('-', "_")
            ))
            .ok();
            let verdict = match crate::keys::check_plan(&vendor, &key, custom.as_deref(), allow_cleartext) {
                Some(plan) => crate::keys::run_check(&plan),
                // A custom base URL the brain would refuse: not sent the key.
                None if custom.is_some() => crate::keys::KeyVerdict::NotVerified,
                None => crate::keys::KeyVerdict::Unreachable,
            };
            let _ = tx.send((vendor, key, save, verdict));
            ctx2.request_repaint();
        });
    }

    fn poll_key_check(&mut self, ctx: &egui::Context) {
        let Some(rx) = self.key_check_rx.take() else { return };
        match rx.try_recv() {
            Ok((vendor, key, save, verdict)) => {
                self.state.key_checking = false;
                if save && verdict.saves() {
                    match self.state.keys.set(&vendor, &key) {
                        Ok(()) => {
                            // Saved: the key field clears; the brain restarts
                            // with the new key on the next connect.
                            self.state.api_key.value.clear();
                            self.state.api_key.vendor = vendor.clone();
                            self.state.key_check = Some(verdict.message().to_string());
                            self.state.note("key checked and saved");
                            self.save_settings_now();
                            if self.state.status == ConnectionStatus::Connected {
                                self.state.note("restarting with the new settings");
                                self.connect(ctx);
                            }
                        }
                        Err(e) => self.state.key_check = Some(e),
                    }
                } else {
                    self.state.key_check = Some(verdict.message().to_string());
                    if save {
                        self.state.note(format!("key not saved: {}", verdict.message()));
                    }
                }
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => self.key_check_rx = Some(rx),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => self.state.key_checking = false,
        }
    }

    /// "Play a test reply": one fixed line in the picked voice, no microphone
    /// and no brain (the macOS app's `playTestReply`).
    fn play_test_reply(&mut self) {
        const TEST: &str = "Hi, I'm Freefall. Hold the talk keys and tell me what to do.";
        let mut sp = speech_settings_of(&self.state.settings, &self.state.keys);
        sp.enabled = true;
        let key = speech_key_of(&self.state.settings, &self.state.keys);
        self.speech.configure(sp, key);
        self.speech.speak(TEST);
        self.state.note("voice: test reply");
    }

    /// Ask the brain's `notes --json list` whether its config sends notes
    /// (`enabled`), off a background thread.
    fn notes_cli_check(&mut self, ctx: &egui::Context) {
        if self.notes_cli_rx.is_some() {
            return;
        }
        let exe = std::env::current_exe().unwrap_or_default();
        let Some(python) = crate::update::bundled_python(&exe) else {
            self.state.notes_enabled = Some(true);
            return;
        };
        let (tx, rx) = channel::<Option<bool>>();
        self.notes_cli_rx = Some(rx);
        let ctx2 = ctx.clone();
        std::thread::spawn(move || {
            let enabled = crate::notes_cli::run(&python, "list", None, None)
                .ok()
                .map(|a| a.enabled);
            let _ = tx.send(enabled);
            ctx2.request_repaint();
        });
    }

    /// Ask the brain for the local speech models' status (`speech-model
    /// status`): one line per model. Runs in a background thread.
    fn refresh_speech_status(&mut self, ctx: &egui::Context) {
        if self.speech_rx.is_some() || self.state.speech_working.is_some() {
            return;
        }
        let Ok(mut cmd) = crate::update::python_command(&["speech-model", "status"]) else {
            self.state.speech_runtime = Some("unavailable".into());
            for m in crate::ui_state::SPEECH_MODELS.iter() {
                self.state
                    .speech_states
                    .insert(m.id.to_string(), crate::ui_state::SpeechModelState::Unavailable);
            }
            return;
        };
        let (tx, rx) = channel::<SpeechDone>();
        self.speech_rx = Some(SpeechRx::One(rx));
        let ctx2 = ctx.clone();
        std::thread::spawn(move || {
            let out = cmd.output();
            let _ = tx.send(SpeechDone::Status(
                out.ok().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()),
            ));
            ctx2.request_repaint();
        });
    }

    /// Download one local speech model (`speech-model install <id>`): the
    /// progress lines update the row; the brain checks every file's SHA-256.
    fn start_speech_install(&mut self, ctx: &egui::Context, id: &str) {
        if self.speech_rx.is_some() {
            return;
        }
        if crate::ui_state::speech_model_named(id).is_none() {
            return;
        }
        let Ok(mut cmd) = crate::update::python_command(&["speech-model", "install", id]) else {
            self.state.speech_removal_error = Some("The bundled brain was not found next to the app.".into());
            return;
        };
        cmd.stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        let Ok(mut child) = cmd.spawn() else {
            self.state.speech_removal_error = Some("The speech model download did not start.".into());
            return;
        };
        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill();
            return;
        };
        self.speech_child = Some(child);
        let (tx, rx) = channel::<SpeechDone>();
        self.speech_rx = Some(SpeechRx::One(rx));
        let ctx2 = ctx.clone();
        let id = id.to_string();
        let worker_id = id.clone();
        std::thread::spawn(move || {
            use std::io::{BufRead, BufReader};
            let id = worker_id;
            let mut last = -1i32;
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let line = line.trim().to_string();
                if let Some(rest) = line.strip_prefix("progress ") {
                    if let Ok(p) = rest.trim().parse::<f64>() {
                        let pct = (p * 100.0) as i32;
                        if pct != last {
                            last = pct;
                            let _ = tx.send(SpeechDone::Progress(id.clone(), p.clamp(0.0, 1.0)));
                            ctx2.request_repaint();
                        }
                    }
                } else if let Some(rest) = line.strip_prefix("error ") {
                    let _ = tx.send(SpeechDone::Failed(id.clone(), rest.to_string()));
                    ctx2.request_repaint();
                } else if line == "ready" {
                    let _ = tx.send(SpeechDone::Ready(id.clone()));
                }
            }
            let _ = tx.send(SpeechDone::Exited(id));
            ctx2.request_repaint();
        });
        self.state.speech_working = Some(id.to_string());
        self.state
            .speech_states
            .insert(id.to_string(), crate::ui_state::SpeechModelState::Downloading(0.0));
        self.state.speech_removal_error = None;
    }

    /// Remove a local speech model (`speech-model remove <id>`).
    fn start_speech_remove(&mut self, ctx: &egui::Context, id: &str) {
        if self.speech_rx.is_some() {
            return;
        }
        let Ok(mut cmd) = crate::update::python_command(&["speech-model", "remove", id]) else {
            self.state.speech_removal_error = Some("The bundled brain was not found next to the app.".into());
            return;
        };
        let (tx, rx) = channel::<SpeechDone>();
        self.speech_rx = Some(SpeechRx::One(rx));
        let id = id.to_string();
        let id2 = id.clone();
        let ctx2 = ctx.clone();
        std::thread::spawn(move || {
            let out = cmd.output();
            let ok = out.as_ref().is_ok_and(|o| o.status.success());
            let text = out
                .as_ref()
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .unwrap_or_default();
            let _ = tx.send(SpeechDone::Removed(id2, ok, text));
            ctx2.request_repaint();
        });
    }

    fn poll_speech(&mut self, ctx: &egui::Context) {
        let Some(rx) = self.speech_rx.take() else { return };
        let SpeechRx::One(rx) = rx;
        let mut done = false;
        loop {
            match rx.try_recv() {
                Ok(SpeechDone::Progress(id, p)) => {
                    self.state
                        .speech_states
                        .insert(id, crate::ui_state::SpeechModelState::Downloading(p));
                }
                Ok(SpeechDone::Ready(id)) => {
                    self.state
                        .speech_states
                        .insert(id, crate::ui_state::SpeechModelState::Ready);
                }
                Ok(SpeechDone::Failed(id, why)) => {
                    self.state
                        .speech_states
                        .insert(id, crate::ui_state::SpeechModelState::Failed(why));
                }
                Ok(SpeechDone::Exited(id)) => {
                    done = true;
                    self.speech_child = None;
                    if self.state.speech_working.as_deref() == Some(id.as_str()) {
                        self.state.speech_working = None;
                        let st = self.state.speech_states.get(&id).cloned();
                        if st != Some(crate::ui_state::SpeechModelState::Ready)
                            && !matches!(st, Some(crate::ui_state::SpeechModelState::Failed(_)))
                        {
                            self.state.speech_states.insert(
                                id.clone(),
                                crate::ui_state::SpeechModelState::Failed("The download stopped. Try again.".into()),
                            );
                        }
                    }
                    if self.state.speech_states.get(&id) == Some(&crate::ui_state::SpeechModelState::Ready) {
                        self.state.settings.speech_model = id.clone();
                        self.state.settings.stt = id;
                        self.state.note("speech model ready");
                        self.save_settings_now();
                        if self.state.status == ConnectionStatus::Connected && self.consent.is_none() {
                            self.connect(ctx);
                        }
                    }
                }
                Ok(SpeechDone::Status(out)) => {
                    done = true;
                    if out.is_none() {
                        self.state.speech_runtime = Some("unavailable".into());
                        for m in crate::ui_state::SPEECH_MODELS.iter() {
                            self.state
                                .speech_states
                                .insert(m.id.to_string(), crate::ui_state::SpeechModelState::Unavailable);
                        }
                    }
                    if let Some(text) = out {
                        let mut available = true;
                        for line in text.lines() {
                            match line.trim() {
                                "unavailable" => available = false,
                                "needs-runtime" => {
                                    self.state.speech_runtime = Some("needs-runtime".into());
                                }
                                other => {
                                    if let Some((id, state_str)) = other.split_once(' ')
                                        && crate::ui_state::speech_model_named(id).is_some()
                                        && self.state.speech_working.as_deref() != Some(id)
                                        && let Some(parsed) = crate::ui_state::SpeechModelState::parse(state_str)
                                    {
                                        self.state.speech_states.insert(id.to_string(), parsed);
                                    }
                                }
                            }
                        }
                        if !available {
                            self.state.speech_runtime = Some("unavailable".into());
                            for m in crate::ui_state::SPEECH_MODELS.iter() {
                                self.state
                                    .speech_states
                                    .insert(m.id.to_string(), crate::ui_state::SpeechModelState::Unavailable);
                            }
                        } else if self.state.speech_runtime.as_deref() == Some("unavailable") {
                            self.state.speech_runtime = None;
                        }
                    }
                }
                Ok(SpeechDone::Removed(id, ok, text)) => {
                    done = true;
                    if ok {
                        self.state
                            .speech_states
                            .insert(id.clone(), crate::ui_state::SpeechModelState::Missing);
                        self.state.speech_removal_error = None;
                        if self.state.settings.speech_model == id {
                            self.state.settings.speech_model.clear();
                            if self.state.settings.stt == id {
                                self.state.settings.stt.clear();
                            }
                            self.save_settings_now();
                        }
                        self.state.note("speech model removed");
                    } else {
                        let why = text
                            .lines()
                            .rev()
                            .find_map(|l| l.strip_prefix("error "))
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or("The speech model could not be removed.")
                            .trim()
                            .to_string();
                        self.state.speech_removal_error = Some(why.clone());
                        self.state
                            .speech_states
                            .insert(id.clone(), crate::ui_state::SpeechModelState::Failed(why));
                        self.refresh_speech_status(ctx);
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    done = true;
                    break;
                }
            }
        }
        if !done {
            self.speech_rx = Some(SpeechRx::One(rx));
        }
    }

    /// Running apps for the Private-mode and notes pickers (top-level window
    /// process names on Windows, X11 window classes on Linux), refreshed at
    /// most every few seconds.
    fn refresh_apps(&mut self) {
        let now = self.started.elapsed().as_secs_f64();
        if self.last_apps_refresh.is_some_and(|t| now - t < 2.0) {
            return;
        }
        self.last_apps_refresh = Some(now);
        if let Some(list) = self.hooks.list_apps.as_mut() {
            self.state.running_apps = list();
        }
    }

    fn update_action(&mut self, ctx: &egui::Context) {
        match self.state.update_phase.clone() {
            crate::ui_state::UpdatePhase::Idle => self.check_updates(ctx),
            crate::ui_state::UpdatePhase::Available(offer) => self.download_update(ctx, offer),
            crate::ui_state::UpdatePhase::Ready(offer) => self.install_update(ctx, offer),
            _ => {}
        }
    }

    /// "Check for updates": ask the brain (`freefall update check --json`).
    /// Only tells the user; nothing downloads until they click again.
    fn check_updates(&mut self, ctx: &egui::Context) {
        if self.update_work.is_some() {
            return;
        }
        let Some(platform) = crate::update::platform_id() else {
            self.state.update_note = Some("No update builds exist for this system.".into());
            return;
        };
        let Ok(mut cmd) = crate::update::python_command(&[
            "check",
            "--json",
            "--current",
            env!("CARGO_PKG_VERSION"),
            "--platform",
            platform,
        ]) else {
            self.state.update_note =
                Some("The bundled brain was not found next to the app, so updates cannot be checked.".into());
            return;
        };
        let (tx, rx) = channel::<UpdateDone>();
        self.update_work = Some(rx);
        self.state.update_phase = crate::ui_state::UpdatePhase::Checking;
        self.state.update_note = Some("Checking…".into());
        let ctx2 = ctx.clone();
        std::thread::spawn(move || {
            let out = cmd.output().map_err(|e| format!("the update check did not start: {e}"));
            let answer = match out {
                Ok(o) => crate::update::parse_answer(&String::from_utf8_lossy(&o.stdout), env!("CARGO_PKG_VERSION")),
                Err(e) => crate::update::Outcome::Failed(e),
            };
            let _ = tx.send(UpdateDone::Checked(answer));
            ctx2.request_repaint();
        });
    }

    /// Download the verified installer through the brain into
    /// `~/.freefall/updates` (progress on the button), then offer to restart.
    fn download_update(&mut self, ctx: &egui::Context, offer: crate::update::Offer) {
        if self.update_work.is_some() {
            return;
        }
        let Some(platform) = crate::update::platform_id() else {
            return;
        };
        let dir = crate::update::updates_dir();
        let _ = std::fs::create_dir_all(&dir);
        let Ok(mut cmd) = crate::update::python_command(&[
            "download",
            "--json",
            "--progress",
            "--current",
            env!("CARGO_PKG_VERSION"),
            "--platform",
            platform,
            "--to",
            &dir.display().to_string(),
        ]) else {
            self.state.update_note = Some("The bundled brain was not found next to the app.".into());
            return;
        };
        cmd.stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        self.state.update_phase = crate::ui_state::UpdatePhase::Downloading(offer.clone(), 0);
        let (tx, rx) = channel::<UpdateDone>();
        self.update_work = Some(rx);
        let ctx2 = ctx.clone();
        let progress = self.update_progress.clone();
        *progress.lock().unwrap_or_else(|e| e.into_inner()) = None;
        std::thread::spawn(move || {
            use std::io::BufRead;
            let spawn = cmd.spawn();
            let answer = match spawn {
                Ok(mut child) => {
                    // Progress lines arrive on stderr; stdout is one JSON line.
                    let stderr = child.stderr.take();
                    let stdout = child.stdout.take();
                    let progress2 = progress.clone();
                    let progress_thread = std::thread::spawn(move || {
                        let mut last = -1i32;
                        if let Some(err) = stderr {
                            for line in std::io::BufReader::new(err).lines().map_while(Result::ok) {
                                if let Some((done, total)) = crate::update::progress(&line) {
                                    let pct = (done * 100 / total.max(1)) as i32;
                                    if pct != last {
                                        last = pct;
                                        *progress2.lock().unwrap_or_else(|e| e.into_inner()) = Some((done, total));
                                    }
                                }
                            }
                        }
                    });
                    let mut text = String::new();
                    if let Some(mut out) = stdout {
                        use std::io::Read;
                        let _ = out.read_to_string(&mut text);
                    }
                    let _ = child.wait();
                    let _ = progress_thread.join();
                    crate::update::parse_answer(&text, env!("CARGO_PKG_VERSION"))
                }
                Err(e) => crate::update::Outcome::Failed(format!("the download did not start: {e}")),
            };
            let _ = tx.send(UpdateDone::Downloaded(answer));
            ctx2.request_repaint();
        });
    }

    fn install_update(&mut self, ctx: &egui::Context, offer: crate::update::Offer) {
        let task_running = self.state.current().is_some();
        if let Err(why) = crate::update::install_gate(task_running) {
            self.state.update_note = Some(why);
            return;
        }
        self.state.update_phase = crate::ui_state::UpdatePhase::Installing;
        match crate::update::install_and_restart(&offer) {
            Ok(()) => {
                self.quitting = true;
                if let Some(s) = self.session.take() {
                    let _ = s.cmd_tx.send(UiCmd::Shutdown);
                }
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
            Err(e) => {
                self.state.update_phase = crate::ui_state::UpdatePhase::Available(offer);
                self.state.update_note = Some(e);
            }
        }
    }

    fn poll_updates(&mut self, ctx: &egui::Context) {
        let Some(rx) = self.update_work.take() else { return };
        match rx.try_recv() {
            Ok(done) => match done {
                UpdateDone::Checked(outcome) => {
                    self.last_update_check = Some(now_unix());
                    match outcome {
                        crate::update::Outcome::Available(offer) => {
                            self.state.update_note = Some(format!(
                                "Freefall {} is available (you have {}).",
                                offer.version, offer.current
                            ));
                            self.state.update_phase = crate::ui_state::UpdatePhase::Available(offer);
                        }
                        crate::update::Outcome::UpToDate(m) => {
                            self.state.update_note = Some(m);
                            self.state.update_phase = crate::ui_state::UpdatePhase::Idle;
                        }
                        crate::update::Outcome::NoKey(m) | crate::update::Outcome::NoBuild(m) => {
                            self.state.update_note = Some(m);
                            self.state.update_phase = crate::ui_state::UpdatePhase::Idle;
                        }
                        crate::update::Outcome::Failed(e) => {
                            self.state.note(format!("update check: {e}"));
                            self.state.update_note = Some(e);
                            self.state.update_phase = crate::ui_state::UpdatePhase::Idle;
                        }
                        crate::update::Outcome::Downloaded(_) => {
                            self.state.update_phase = crate::ui_state::UpdatePhase::Idle;
                        }
                    }
                }
                UpdateDone::Downloaded(outcome) => match outcome {
                    crate::update::Outcome::Downloaded(offer) => {
                        self.state.update_note = Some(format!(
                            "Freefall {} is downloaded and verified. Restart and install?",
                            offer.version
                        ));
                        self.state.update_phase = crate::ui_state::UpdatePhase::Ready(offer);
                    }
                    crate::update::Outcome::Failed(e) => {
                        self.state.note(format!("update download: {e}"));
                        self.state.update_note = Some(e);
                        self.state.update_phase = crate::ui_state::UpdatePhase::Idle;
                    }
                    other => {
                        let msg = match other {
                            crate::update::Outcome::UpToDate(m)
                            | crate::update::Outcome::NoKey(m)
                            | crate::update::Outcome::NoBuild(m) => m,
                            _ => crate::update::UNREADABLE.into(),
                        };
                        self.state.update_note = Some(msg);
                        self.state.update_phase = crate::ui_state::UpdatePhase::Idle;
                    }
                },
            },
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                // Poll download progress for the button text.
                if let crate::ui_state::UpdatePhase::Downloading(offer, pct) = self.state.update_phase.clone() {
                    let next = self
                        .update_progress
                        .lock()
                        .ok()
                        .and_then(|g| *g)
                        .map(|(done, total)| (done * 100 / total.max(1)) as u8);
                    if let Some(p) = next.filter(|p| *p != pct) {
                        self.state.update_phase = crate::ui_state::UpdatePhase::Downloading(offer, p);
                    }
                }
                self.update_work = Some(rx);
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                if matches!(self.state.update_phase, crate::ui_state::UpdatePhase::Checking) {
                    self.state.update_phase = crate::ui_state::UpdatePhase::Idle;
                }
            }
        }
        let _ = ctx;
    }

    /// "See it work first / Try a dry run": an instant command on the brain
    /// with the Demo model in dry-run (no key, no action, nothing moves).
    /// The tray/popover stay as they are; the done event marks it complete.
    fn start_first_look(&mut self, ctx: &egui::Context) {
        self.state.first_look_err = None;
        self.state.first_look_done = None;
        self.first_look_start = Some(Instant::now());
        // The first-look request is the Demo model, dry-run, no capture: the
        // session's consent still comes first when recipients exist (the Demo
        // model names none, so it starts directly).
        let prev_provider = self.state.settings.provider.clone();
        let prev_mode = self.state.settings.mode;
        let prev_private = self.state.settings.private_mode;
        let prev_confirm = self.state.settings.confirmations;
        self.state.settings.provider = "fake:demo".into();
        self.state.settings.mode = Mode::DryRun;
        self.state.settings.private_mode = false;
        self.state.settings.confirmations = true;
        self.connect_with_first_look(ctx);
        // Restore the user's choices for the next session right away (the
        // running session keeps the snapshot the session thread got).
        self.state.settings.provider = prev_provider;
        self.state.settings.mode = prev_mode;
        self.state.settings.private_mode = prev_private;
        self.state.settings.confirmations = prev_confirm;
    }

    fn connect_with_first_look(&mut self, ctx: &egui::Context) {
        self.connect(ctx);
        self.first_look_session = true;
    }

    /// After consent: send the instant demo request and report the outcome.
    fn send_first_look(&mut self, ctx: &egui::Context) {
        if self.consent.is_some() || self.state.status != ConnectionStatus::Connected {
            return;
        }
        if let Some(session) = &self.session {
            let _ = session.cmd_tx.send(UiCmd::Text("scroll down".into()));
            (session.repaint)();
            self.state.note("first look: scroll down");
        }
        self.first_look_sent = true;
        let _ = ctx;
    }

    /// Start push to talk: open the microphone and stream 40 ms chunks to the
    /// session thread (they go to the brain only after consent; the session
    /// drops audio before it accepts). A missing microphone says so plainly.
    fn start_talk(&mut self, ctx: &egui::Context) {
        if self.mic.is_some() {
            return;
        }
        if self.state.live {
            return; // the mic is already open for Live
        }
        self.speech.stop();
        self.player.stop();
        if self.consent.is_some() {
            self.state.note("voice: accept the consent screen first");
            return;
        }
        // Not connected yet: start the session now; the mic opens on the
        // next press once the session is up.
        if self.session.is_none() || self.state.status != ConnectionStatus::Connected {
            self.state
                .note("voice: connecting; hold Ctrl+Shift+M again in a moment");
            self.connect(ctx);
            return;
        }
        let Some(session) = &self.session else {
            return;
        };
        let cmd_tx = session.cmd_tx.clone();
        let repaint = session.repaint.clone();
        let level = self.mic_level.clone();
        let now = self.started.elapsed().as_secs_f64();
        let device = self.state.settings.microphone.clone();
        let start = crate::mic::start_device(device, move |pcm| {
            let l = freefall_client_core::audio::level_pcm16_le(&pcm) as f32;
            level.store(l.to_bits(), std::sync::atomic::Ordering::Relaxed);
            let _ = cmd_tx.send(UiCmd::Audio(pcm));
            repaint();
        });
        match start {
            Ok(mic) => {
                self.mic = Some(mic);
                self.state.listening = true;
                self.state.mic_level = 0.0;
                let pointer = self.current_pointer().unwrap_or((0.0, 0.0));
                self.talk_pointer = pointer;
                self.model.set_state(crate::buddy::BuddyState::Listening, None, now);
                self.state
                    .note("listening (click the mic or release Ctrl+Shift+M to send)");
            }
            Err(e) => {
                self.state.note(format!("voice: {e}"));
                self.model.show_error(&e, now);
            }
        }
    }

    /// Stop push to talk: close the mic (its last partial chunk goes out
    /// first), then tell the brain the recording ended, with where the
    /// pointer was.
    fn stop_talk(&mut self) {
        if self.state.live {
            return; // the mic belongs to Live until it is stopped
        }
        let Some(mic) = self.mic.take() else {
            return;
        };
        mic.stop();
        self.state.listening = false;
        self.state.mic_level = 0.0;
        let pointer = self.current_pointer().unwrap_or(self.talk_pointer);
        self.send(UiCmd::AudioEnd {
            x: pointer.0,
            y: pointer.1,
        });
        let now = self.started.elapsed().as_secs_f64();
        self.model.set_state(crate::buddy::BuddyState::Thinking, None, now);
    }

    /// Live mode on: the microphone streams continuously (no push-to-talk
    /// end) to the brain, which forwards it to the live model; the model sees
    /// the screen and acts through the same safety gate.
    fn start_live(&mut self, ctx: &egui::Context) {
        if self.state.live || self.mic.is_some() {
            return;
        }
        if self.consent.is_some() {
            self.state.note("live: accept the consent screen first");
            return;
        }
        if let Some(why) = self.state.live_refused() {
            self.state.note(format!("live: {why}"));
            self.model.show_error(&why, self.started.elapsed().as_secs_f64());
            return;
        }
        if self.session.is_none() || self.state.status != ConnectionStatus::Connected {
            self.state.note("live: connecting; press Start again in a moment");
            self.connect(ctx);
            return;
        }
        let Some(session) = &self.session else { return };
        let cmd_tx = session.cmd_tx.clone();
        let repaint = session.repaint.clone();
        let level = self.mic_level.clone();
        let device = self.state.settings.microphone.clone();
        let start = crate::mic::start_device(device, move |pcm| {
            let l = freefall_client_core::audio::level_pcm16_le(&pcm) as f32;
            level.store(l.to_bits(), std::sync::atomic::Ordering::Relaxed);
            let _ = cmd_tx.send(UiCmd::Audio(pcm));
            repaint();
        });
        match start {
            Ok(mic) => {
                self.mic = Some(mic);
                let provider = {
                    let p = self.state.settings.live_provider.trim();
                    (!p.is_empty()).then(|| p.to_string())
                };
                let speak = self.state.settings.spoken_replies;
                self.send(UiCmd::StartLive { provider, speak });
                self.state.live = true;
                self.state.live_detail = Some("Starting".into());
                self.state.live_who = None;
                self.state.live_transcript = None;
                let now = self.started.elapsed().as_secs_f64();
                self.model.set_state(crate::buddy::BuddyState::Listening, None, now);
                self.state.note("live: starting");
            }
            Err(e) => {
                self.state.note(format!("voice: {e}"));
                self.model.show_error(&e, self.started.elapsed().as_secs_f64());
            }
        }
    }

    /// Live mode off: stop the microphone, the voice player, and tell the
    /// brain (`live.stop`).
    fn stop_live(&mut self) {
        if let Some(mic) = self.mic.take() {
            mic.stop();
        }
        self.player.stop();
        self.state.live = false;
        self.state.live_detail = None;
        self.state.live_who = None;
        self.state.live_transcript = None;
        self.state.mic_level = 0.0;
        self.send(UiCmd::StopLive);
        let now = self.started.elapsed().as_secs_f64();
        self.model.set_state(crate::buddy::BuddyState::Idle, None, now);
    }

    fn handle_overlay_actions(&mut self, acts: OverlayActions, now: f64) {
        if acts.stop {
            self.send(UiCmd::Stop);
        }
        if let Some(approved) = acts.confirm {
            if approved && !self.model.can_approve(now) {
                // Too soon after the pill appeared: ignore, like the macOS rule.
                self.state.note("confirmation approval ignored (too soon)");
            } else {
                self.send(UiCmd::Confirm { approved });
            }
        }
    }

    fn setup_tray(&mut self, ctx: &egui::Context) {
        if self.tray.is_some() {
            return;
        }
        use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
        use tray_icon::{Icon, TrayIconBuilder};
        let icon = tray_icon_image();
        let Ok(icon) = Icon::from_rgba(icon.0, icon.1, icon.2) else {
            return;
        };
        use tray_icon::menu::CheckMenuItem;
        let (text, _) = self.state.status_text();
        let status = MenuItem::with_id("status", format!("Freefall · {text}"), false, None);
        let show = MenuItem::with_id("show", "Show Freefall (Ctrl+Shift+Space)", true, None);
        let stop = MenuItem::with_id("stop", "Stop task", true, None);
        let pause = CheckMenuItem::with_id(
            "pause",
            "Pause drawing",
            true,
            self.state.settings.drawings_paused,
            None,
        );
        let buddy = CheckMenuItem::with_id(
            "buddy",
            "Show the companion",
            true,
            self.state.settings.show_buddy,
            None,
        );
        let history = MenuItem::with_id("history", "History…", true, None);
        let settings = MenuItem::with_id("settings", "Settings…", true, None);
        let update = MenuItem::with_id("update", self.state.update_phase.menu_title(), true, None);
        let quit = MenuItem::with_id("quit", "Quit Freefall", true, None);
        let sep1 = PredefinedMenuItem::separator();
        let sep2 = PredefinedMenuItem::separator();
        let sep3 = PredefinedMenuItem::separator();
        let sep4 = PredefinedMenuItem::separator();
        let Ok(menu) = Menu::with_items(&[
            &status, &sep1, &show, &stop, &pause, &buddy, &sep2, &history, &settings, &sep3, &update, &sep4, &quit,
        ]) else {
            return;
        };
        let tray = TrayIconBuilder::new()
            .with_tooltip("Freefall")
            .with_menu(Box::new(menu))
            .with_icon(icon)
            .with_menu_on_left_click(false)
            .build();
        match tray {
            Ok(t) => {
                self.tray = Some(t);
                self.tray_status = Some(status);
                self.tray_pause = Some(pause);
                self.tray_buddy = Some(buddy);
                self.tray_update = Some(update);
                // Poll menu events in update via a channel fed by an event handler.
                let ctx2 = ctx.clone();
                let (tx, rx) = channel::<String>();
                MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |e: MenuEvent| {
                    let _ = tx.send(e.id.0.clone());
                    ctx2.request_repaint();
                })));
                self.tray_rx = Some(rx);
                let ctx3 = ctx.clone();
                tray_icon::TrayIconEvent::set_event_handler(Some(move |e: tray_icon::TrayIconEvent| {
                    if let tray_icon::TrayIconEvent::Click {
                        button: tray_icon::MouseButton::Left,
                        button_state: tray_icon::MouseButtonState::Up,
                        ..
                    } = e
                    {
                        toggle_popover(&ctx3);
                    }
                }));
            }
            Err(e) => {
                self.state.note(format!("tray: {e}"));
            }
        }
    }

    fn poll_tray(&mut self, ctx: &egui::Context) {
        let Some(rx) = self.tray_rx.take() else { return };
        while let Ok(id) = rx.try_recv() {
            match id.as_str() {
                "show" => show_popover(ctx),
                "stop" => self.send(UiCmd::Stop),
                "pause" => {
                    // The check item already toggled its own state.
                    let on = self
                        .tray_pause
                        .as_ref()
                        .map(|i| i.is_checked())
                        .unwrap_or(!self.state.settings.drawings_paused);
                    self.state.settings.drawings_paused = on;
                    self.save_settings_now();
                }
                "buddy" => {
                    let on = self
                        .tray_buddy
                        .as_ref()
                        .map(|i| i.is_checked())
                        .unwrap_or(!self.state.settings.show_buddy);
                    self.state.settings.show_buddy = on;
                    self.save_settings_now();
                }
                "update" => {
                    show_popover(ctx);
                    self.update_action(ctx);
                }
                "history" => {
                    show_popover(ctx);
                    self.state.history_open = true;
                }
                "settings" => {
                    show_popover(ctx);
                    self.state.settings_open = true;
                }
                "quit" => {
                    self.quitting = true;
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
                _ => {}
            }
        }
        self.tray_rx = Some(rx);
    }

    /// Keep the tray menu's status line and check marks in step with the
    /// app (the settings may also change from the Settings window).
    /// Closing the popover to the tray (or quitting): keep a routine
    /// candidate out of the next session, it was for the finished task only.
    fn sync_tray(&mut self) {
        if let Some(status) = &self.tray_status {
            let (text, _) = self.state.status_text();
            let now = self.state.now();
            let label = match self.state.current() {
                Some(t) => format!("Freefall · {text} · {}", crate::ui_state::elapsed_text(t.duration(now))),
                None => format!("Freefall · {text}"),
            };
            if status.text() != label {
                status.set_text(label);
            }
        }
        if let Some(p) = &self.tray_pause
            && p.is_checked() != self.state.settings.drawings_paused
        {
            p.set_checked(self.state.settings.drawings_paused);
        }
        if let Some(b) = &self.tray_buddy
            && b.is_checked() != self.state.settings.show_buddy
        {
            b.set_checked(self.state.settings.show_buddy);
        }
        if let Some(u) = &self.tray_update {
            let want = self.state.update_phase.menu_title();
            if u.text() != want {
                u.set_text(want);
            }
            let enabled = self.state.update_phase.enabled();
            if u.is_enabled() != enabled {
                u.set_enabled(enabled);
            }
        }
    }

    fn save_settings_now(&mut self) {
        if let Some(path) = &self.settings_path
            && let Err(e) = crate::ui_state::save_settings(path, &self.state.settings)
        {
            self.state.note(e);
        }
    }

    fn poll_hotkey(&mut self, ctx: &egui::Context) {
        while let Ok(e) = global_hotkey::GlobalHotKeyEvent::receiver().try_recv() {
            if e.id() == self.hotkey_id && e.state() == global_hotkey::HotKeyState::Pressed {
                toggle_popover(ctx);
            } else if e.id() == self.talk_hotkey_id {
                // Hold to talk: press starts the microphone, release sends.
                match e.state() {
                    global_hotkey::HotKeyState::Pressed => self.start_talk(ctx),
                    global_hotkey::HotKeyState::Released => self.stop_talk(),
                }
            } else if e.id() == self.stop_hotkey_id
                && e.state() == global_hotkey::HotKeyState::Pressed
                && !self.state.settings.stop_shortcut.trim().is_empty()
            {
                self.send(UiCmd::Stop);
                self.speech.stop();
                self.player.stop();
            }
        }
    }
}

fn show_popover(ctx: &egui::Context) {
    ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Visible(true));
    ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Focus);
}

/// Toggle the popover from the tray or the global shortcut: hide it when it
/// is focused (visible on top), show and focus it otherwise. A hidden
/// viewport is not focused, so the focused flag (rather than a tracked
/// visible flag) decides, and the first open always focuses.
fn toggle_popover(ctx: &egui::Context) {
    let (focused, minimized) = ctx.input(|i| {
        let vp = i.viewport();
        (vp.focused.unwrap_or(false), vp.minimized.unwrap_or(false))
    });
    if focused && !minimized {
        ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Visible(false));
    } else {
        show_popover(ctx);
    }
}

/// The tray icon: the orange Drop on a transparent 32x32 canvas.
fn tray_icon_image() -> (Vec<u8>, u32, u32) {
    let (w, h) = (32u32, 32u32);
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    let p = crate::overlay::drop_points(egui::Pos2::new(16.0, 16.0), 28.0, 0.0);
    for y in 0..h {
        for x in 0..w {
            let pt = egui::Pos2::new(x as f32 + 0.5, y as f32 + 0.5);
            if point_in_poly(pt, &p) {
                let i = ((y * w + x) * 4) as usize;
                rgba[i] = 0xFF;
                rgba[i + 1] = 0x62;
                rgba[i + 2] = 0x33;
                rgba[i + 3] = 0xFF;
            }
        }
    }
    (rgba, w, h)
}

fn point_in_poly(p: egui::Pos2, poly: &[egui::Pos2]) -> bool {
    let mut inside = false;
    let n = poly.len();
    let mut j = n - 1;
    for i in 0..n {
        let a = poly[i];
        let b = poly[j];
        if ((a.y > p.y) != (b.y > p.y)) && (p.x < (b.x - a.x) * (p.y - a.y) / (b.y - a.y) + a.x) {
            inside = !inside;
        }
        j = i;
    }
    inside
}

impl App for FreefallApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        // The popover window is opaque (surface colour); overlay viewports
        // are transparent and have their own clear colour.
        [0.0, 0.0, 0.0, 0.0]
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.ppp = ctx.pixels_per_point();
        let now = self.started.elapsed().as_secs_f64();
        self.state.set_now(now);
        if self.session.is_none() && self.state.status == ConnectionStatus::Off {
            let due = self
                .reconnect_at
                .map(|t| Instant::now() >= t || self.reconnect_tries == 0)
                .unwrap_or(true);
            if due {
                self.reconnect_at = None;
                self.connect(ctx);
            } else if let Some(t) = self.reconnect_at {
                ctx.request_repaint_after(t.saturating_duration_since(Instant::now()));
            }
        }
        self.setup_tray(ctx);
        self.poll_tray(ctx);
        self.poll_hotkey(ctx);
        self.drain_messages(ctx);
        self.poll_driver(ctx);
        self.poll_updates(ctx);
        self.poll_key_check(ctx);
        self.poll_speech(ctx);
        if let Some(rx) = self.notes_cli_rx.take() {
            match rx.try_recv() {
                Ok(enabled) => self.state.notes_enabled = enabled,
                Err(std::sync::mpsc::TryRecvError::Empty) => self.notes_cli_rx = Some(rx),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {}
            }
        }
        if self.reconnect_after_first_look && self.consent.is_none() {
            self.reconnect_after_first_look = false;
            self.state.note("first look finished; reconnecting with your model");
            self.connect(ctx);
        }
        // Refresh voices, speech model status and running apps for Settings
        // when it opens (cheap; the models status is cached while installing).
        if self.state.settings_open && self.state.voices.is_empty() {
            self.state.voices = crate::speech::Speech::voices();
            self.refresh_speech_status(ctx);
        }
        if self.state.settings_open && self.state.notes_enabled.is_none() {
            self.notes_cli_check(ctx);
        }
        self.refresh_apps();
        // Check for updates once a day when the user opted in (never downloads).
        if self.state.settings.update_daily && self.update_work.is_none() {
            let now_unix = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0);
            let due = self
                .last_update_check
                .map(|t| now_unix - t >= 24.0 * 3600.0)
                .unwrap_or(true);
            // The first check waits until the session has been up a moment,
            // so it never races the start.
            if due
                && self.started.elapsed().as_secs_f64() > 8.0
                && matches!(self.state.update_phase, crate::ui_state::UpdatePhase::Idle)
            {
                self.check_updates(ctx);
            }
        }
        // Push-to-talk level (the mic thread writes it, the UI reads it).
        if self.state.listening {
            let bits = self.mic_level.load(std::sync::atomic::Ordering::Relaxed);
            self.state.mic_level = f32::from_bits(bits) as f64;
        }
        // Closing the popover hides it to the tray; only Quit ends the app.
        if ctx.input(|i| i.viewport().close_requested()) && !self.quitting {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        }
        if self.start_hidden {
            self.start_hidden = false;
            ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Visible(false));
        }
        // Restore the popover's last place and height once.
        if !self.popover_pos_applied {
            self.popover_pos_applied = true;
            if let Some([x, y]) = self.popover_pos {
                ctx.send_viewport_cmd(ViewportCommand::OuterPosition(Pos2::new(x, y)));
            }
            if let Some(h) = self.popover_height_saved {
                ctx.send_viewport_cmd(ViewportCommand::InnerSize(Vec2::new(
                    POPOVER_WIDTH,
                    h.clamp(240.0, 1100.0),
                )));
            }
        }
        // Remember where the user moved or resized the popover (a few frames
        // after the change settles), so the next start opens it there.
        if let Some(outer) = ctx.input(|i| i.viewport().outer_rect) {
            let rect = [outer.min.x, outer.min.y, outer.width(), outer.height()];
            if self.last_saved_rect != Some(rect) {
                let settled = self.last_rect_change.map(|t| now - t > 0.6).unwrap_or(false);
                if self.last_saved_rect.is_none() || settled {
                    self.last_saved_rect = Some(rect);
                    let pos = [rect[0], rect[1]];
                    let h = rect[3];
                    if self.state.settings.popover_pos != Some(pos) || self.state.settings.popover_height != Some(h) {
                        self.state.settings.popover_pos = Some(pos);
                        self.state.settings.popover_height = Some(h);
                        self.save_settings_now();
                    }
                    self.last_rect_change = None;
                } else if self.last_rect_change.is_none() {
                    self.last_rect_change = Some(now);
                }
            }
        }
        self.sync_tray();
        let dark = ctx.style().visuals.dark_mode;

        // Advance the companion toward the pointer (global, in client points).
        let pointer = self.current_pointer();
        let pointer_pt = pointer
            .map(|(x, y)| Pt::new(x as f32, y as f32))
            .unwrap_or(Pt::new(0.0, 0.0));
        // The drawings fade with the UI's clock and take clicks on their
        // outlines, labels and cards.
        self.drawings.expire(now);
        let draw_hit = pointer.and_then(|p| draw_layer::hit(&self.drawings, p, now, self.hover_drawing.as_deref()));
        self.hover_drawing = draw_hit.clone();
        // The Settings cap on the confirmation pill applies to the running
        // session without a reconnect.
        let countdown_now = crate::ui_state::clamp_countdown(self.state.settings.confirm_countdown);
        if countdown_now != self.countdown_sent {
            self.countdown_sent = countdown_now;
            self.send(UiCmd::SetConfirmCountdown(countdown_now as f64));
        }
        // Drawings the model may see: off while the user turned drawing off.
        if self.draw_paused_sent != self.state.settings.drawings_paused {
            self.draw_paused_sent = self.state.settings.drawings_paused;
            self.send(UiCmd::SetDrawPaused(self.state.settings.drawings_paused));
        }
        // The companion follows the pointer only when the user allows it.
        self.model.follow_pointer = self.state.settings.follow_pointer;
        // Memory context: send a changed context to the running session
        // (memory.set); "" tells the brain to forget its copy.
        if self.state.status == ConnectionStatus::Connected && self.memory_want != self.memory_sent {
            self.send(UiCmd::SetMemory(self.memory_want.clone()));
            self.memory_sent = self.memory_want.clone();
        }
        // Keep Freefall's own overlay out of the captured frames unless the
        // model should see the drawings (draw.visible).
        let exclude = self.state.settings.hide_own_overlay && !self.state.settings.drawings_visible;
        if self.overlays_excluded != Some(exclude) {
            self.overlays_excluded = Some(exclude);
            crate::exclude::set_overlays_excluded(exclude);
        }
        // Windows colour-key fallback: re-apply the layered style and key every
        // frame while overlays exist (winit rewrites the extended style when a
        // viewport's passthrough flag changes, and the window is created after
        // the first `set_overlays` call).
        if !self.overlays.is_empty() && self.overlay_transparency == OverlayTransparency::ColorKey {
            crate::exclude::ensure_overlay_chroma_key();
        }
        if self.state.live && self.model.state == crate::buddy::BuddyState::Idle {
            self.model.set_state(crate::buddy::BuddyState::Listening, None, now);
        }
        self.model.advance(pointer_pt, now);
        // Expired confirmation means no.
        if let Some(id) = self.model.take_expired_confirm(pointer_pt, now) {
            let _ = id;
            self.send(UiCmd::Confirm { approved: false });
        }

        // The root viewport: the popover panel.
        let root_frame = egui::Frame::NONE
            .fill(palette::SURFACE.get(dark))
            .stroke(Stroke::new(0.8_f32, palette::HAIRLINE_STRONG.get(dark)))
            .corner_radius(corner(radius::POPOVER))
            .inner_margin(Margin::symmetric(14, 12));
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(palette::SURFACE.get(dark)))
            .show(ctx, |ui| {
                let outer = ui.max_rect();
                self.window_rect = Some([outer.min.x, outer.min.y, outer.width(), outer.height()]);
                // Drag the window by the header bar.
                let header_rect = egui::Rect::from_min_size(outer.min, Vec2::new(outer.width(), 34.0));
                let drag = ui.interact(header_rect, egui::Id::new("freefall_header_drag"), egui::Sense::drag());
                if drag.drag_started() {
                    ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
                }
                root_frame.show(ui, |ui| {
                    if let Some(c) = self.consent.clone() {
                        draw_consent(ui, &c, self, dark);
                        return;
                    }
                    let mut actions = PopoverActions::default();
                    draw_popover(ui, &mut self.state, &mut actions);
                    self.handle_popover_actions(ui.ctx(), actions);
                });
            });

        // Settings and history windows (deferred viewports would be nicer;
        // simple egui windows on the root here so they stay simple).
        let mut actions = PopoverActions::default();
        draw_settings(ctx, &mut self.state, &mut actions);
        draw_history(ctx, &mut self.state, &mut actions);
        draw_onboarding(ctx, &mut self.state, &mut actions);
        self.handle_popover_actions(ctx, actions.clone());

        // Overlay viewports: one transparent, click-through panel per display.
        let overlay_rects = self.overlays.clone();
        let ppp = self.ppp.max(0.01);
        let dark_mode = dark;
        for (idx, ov) in overlay_rects.iter().enumerate() {
            if !self.state.settings.show_buddy {
                continue;
            }
            let x = ov.rect[0] as f32 / ppp;
            let y = ov.rect[1] as f32 / ppp;
            let w = ov.rect[2] as f32 / ppp;
            let h = ov.rect[3] as f32 / ppp;
            let origin = crate::buddy::Pt::new(x, y);
            let pointer_logical = pointer.map(|(px, py)| (px / ppp as f64, py / ppp as f64));
            let over_pill = match (crate::popover::pill_hit_rect(&self.model, origin, ppp), pointer_logical) {
                (Some(r), Some((px, py))) => {
                    let global = egui::Rect::from_min_max(
                        egui::Pos2::new(r.min.x + x, r.min.y + y),
                        egui::Pos2::new(r.max.x + x, r.max.y + y),
                    );
                    global.contains(egui::Pos2::new(px as f32, py as f32))
                }
                _ => false,
            };
            let over_drawing = draw_hit.is_some()
                && pointer.is_some_and(|(px, py)| {
                    px >= ov.rect[0] && px < ov.rect[0] + ov.rect[2] && py >= ov.rect[1] && py < ov.rect[1] + ov.rect[3]
                });
            let want_passthrough = !over_pill && !over_drawing;
            if ov.passthrough != Some(want_passthrough) {
                ctx.send_viewport_cmd_to(ov.viewport_id, ViewportCommand::MousePassthrough(want_passthrough));
                if let Some(entry) = self.overlays.get_mut(idx) {
                    entry.passthrough = Some(want_passthrough);
                }
            }
            let builder = ViewportBuilder::default()
                .with_title(format!("Freefall Overlay {}", ov.display_id))
                .with_position([x, y])
                .with_inner_size([w, h])
                .with_decorations(false)
                // Only ask for a transparent (alpha) window when the GL config
                // really has an alpha channel; otherwise the window would get
                // an opaque framebuffer and paint black over the display.
                .with_transparent(self.overlay_transparency == OverlayTransparency::Alpha)
                .with_always_on_top()
                .with_taskbar(false)
                .with_active(false)
                .with_resizable(false)
                .with_mouse_passthrough(want_passthrough);
            let pointer_local = pointer_pt;
            let mut acts = OverlayActions::default();
            let mut draw_click = crate::popover::DrawClick::default();
            let model_ref = &mut self.model;
            let drawings_ref = &self.drawings;
            let hover_ref = self.hover_drawing.as_deref();
            // Alpha mode: the GL framebuffer has an alpha channel, so alpha 0
            // shows the desktop. Windows colour-key mode (no GL alpha): the
            // background is painted in the exact key colour the layered window
            // makes see-through.
            let bg = match self.overlay_transparency {
                OverlayTransparency::ColorKey => Color32::from_rgb(
                    crate::exclude::OVERLAY_KEY_RGB.0,
                    crate::exclude::OVERLAY_KEY_RGB.1,
                    crate::exclude::OVERLAY_KEY_RGB.2,
                ),
                _ => Color32::TRANSPARENT,
            };
            ctx.show_viewport_immediate(ov.viewport_id, builder, |ctx, _class| {
                // Before the first paint of the overlay window (created by
                // eframe just before this closure): make the key colour see-
                // through, so not even one frame is opaque black.
                if self.overlay_transparency == OverlayTransparency::ColorKey {
                    crate::exclude::ensure_overlay_chroma_key();
                }
                let layer = ctx.layer_painter(egui::LayerId::new(
                    egui::Order::Background,
                    egui::Id::new("freefall_overlay_bg"),
                ));
                let view = egui::Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(w, h));
                layer.rect_filled(view, 0, bg);
                acts = draw_overlay(
                    ctx,
                    model_ref,
                    [x, y, w, h],
                    pointer_local,
                    Vec2::new(w, h),
                    ppp,
                    dark_mode,
                    over_pill,
                    now,
                );
                draw_click = crate::popover::draw_drawing_layer(
                    ctx,
                    [x, y, w, h],
                    ppp,
                    dark_mode,
                    now,
                    drawings_ref,
                    hover_ref,
                    pointer,
                    over_drawing,
                );
            });
            self.handle_overlay_actions(acts, now);
            if draw_click.clear {
                self.send(UiCmd::ClearDrawings);
                self.drawings.clear();
                self.hover_drawing = None;
            }
            if let Some(text) = draw_click.copy {
                ctx.copy_text(crate::draw_layer::plain_answer(&text));
                ctx.data_mut(|d| d.insert_temp(egui::Id::new("freefall_answer_copied_at"), now));
                self.state.note("copied the answer");
            }
            if let Some(id) = draw_click.dismiss {
                if draw_layer::is_copy_click(&self.drawings, pointer.unwrap_or((0.0, 0.0)), now).is_none() {
                    self.send(UiCmd::DismissDrawing(id.clone()));
                    self.drawings.dismiss(&id);
                    self.hover_drawing = None;
                }
            }
        }

        // Repaint for animations while anything is visible.
        ctx.request_repaint_after(std::time::Duration::from_millis(16));
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let Some(mic) = self.mic.take() {
            mic.stop();
        }
        self.speech.stop();
        self.player.stop();
        self.save_settings_now();
        if let Some(s) = self.session.take() {
            let _ = s.cmd_tx.send(UiCmd::Shutdown);
        }
    }
}

/// The first-run consent panel: names the recipients and asks for the
/// user's yes before any frame is sent (the same disclosure as the terminal).
fn draw_consent(ui: &mut egui::Ui, c: &ConsentView, app: &mut FreefallApp, dark: bool) {
    let ink = palette::INK.get(dark);
    let ink2 = palette::INK2.get(dark);
    ui.label(
        RichText::new("Freefall")
            .font(egui::FontId::proportional(15.0))
            .strong()
            .color(ink),
    );
    ui.add_space(8.0);
    let whom = if c.recipients.is_empty() {
        "the brain on this computer; it names no hosted service".to_string()
    } else {
        c.recipients.join(", ")
    };
    ui.label(
        RichText::new(format!(
            "Freefall sends your screen, your voice when you hold the talk key, the text you type and the text of the app you use to {whom}, while this run lasts. No screen is sent before you accept."
        ))
        .font(egui::FontId::proportional(13.0))
        .color(ink),
    );
    ui.add_space(8.0);
    ui.label(
        RichText::new(format!(
            "Sharing only in {} mode. Press Esc twice to stop everything.",
            crate::ui_state::mode_title(app.state.settings.effective_mode())
        ))
        .font(egui::FontId::proportional(12.0))
        .color(ink2),
    );
    ui.add_space(12.0);
    ui.horizontal(|ui| {
        let accept = egui::Button::new(RichText::new("Accept").color(Color32::WHITE))
            .fill(palette::CANOPY.get(dark))
            .corner_radius(corner(7));
        if ui.add(accept).clicked() {
            app.send(UiCmd::AcceptConsent);
        }
        if ui.button("Stop").clicked() {
            app.consent = None;
            if let Some(s) = app.session.take() {
                let _ = s.cmd_tx.send(UiCmd::Shutdown);
            }
            app.state.disconnected();
        }
    });
}

#[allow(dead_code)]
fn _unused(_: CornerRadius, _: ConfirmPolicy, _: fn(&str, &Hooks)) {
    let _ = session_thread::client_config;
    let _ = Mode::DryRun;
}

/// Register the three global shortcuts from their Settings text. An empty or
/// invalid shortcut is left unregistered (the note tells the user); Esc twice
/// always stops everything and is not a registerable shortcut.
fn register_shortcuts(
    manager: Option<&global_hotkey::GlobalHotKeyManager>,
    shortcuts: &(String, String, String),
) -> (u32, u32, u32) {
    use global_hotkey::hotkey::HotKey;
    use std::str::FromStr;
    let mut ids = (0u32, 0u32, 0u32);
    let Some(m) = manager else {
        return ids;
    };
    let reg = |text: &str| -> u32 {
        let t = text.trim();
        if t.is_empty() {
            return 0;
        }
        let Ok(hk) = HotKey::from_str(t) else {
            return 0;
        };
        if m.register(hk).is_ok() { hk.id() } else { 0 }
    };
    ids.0 = reg(&shortcuts.0);
    ids.1 = reg(&shortcuts.1);
    ids.2 = reg(&shortcuts.2);
    ids
}

/// The spoken-replies settings from `Settings` and the saved keys (the
/// macOS app's `SpeechSettings`).
fn speech_settings_of(s: &crate::ui_state::Settings, _keys: &crate::keys::KeyStore) -> crate::speech::SpeechSettings {
    crate::speech::SpeechSettings {
        enabled: s.spoken_replies,
        engine: if s.voice_engine_speech == "openai" {
            crate::speech::SpeechEngine::OpenAi
        } else {
            crate::speech::SpeechEngine::System
        },
        voice: (!s.voice_name.trim().is_empty()).then(|| s.voice_name.trim().to_string()),
        rate: s.voice_rate.clamp(0.0, 1.0),
    }
}

/// The OpenAI key the cloud voice uses: the saved OpenAI key, or one in the
/// environment (never logged).
fn speech_key_of(s: &crate::ui_state::Settings, keys: &crate::keys::KeyStore) -> Option<String> {
    if s.voice_engine_speech != "openai" {
        return None;
    }
    keys.get("openai")
        .map(str::to_string)
        .or_else(|| std::env::var("OPENAI_API_KEY").ok().filter(|k| !k.is_empty()))
}

/// Update worker results: a check's answer or a download's answer (the
/// progress goes through `update_progress`).
#[derive(Debug, Clone)]
enum UpdateDone {
    Checked(crate::update::Outcome),
    Downloaded(crate::update::Outcome),
}

/// Local speech model worker results.
#[derive(Debug, Clone)]
enum SpeechDone {
    Progress(String, f64),
    Ready(String),
    Failed(String, String),
    Exited(String),
    Status(Option<String>),
    Removed(String, bool, String),
}

enum SpeechRx {
    One(std::sync::mpsc::Receiver<SpeechDone>),
}

fn now_unix() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}
