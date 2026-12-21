//! The session thread: owns the client session (`Client<WsTransport>`,
//! backends, user monitor) on its own thread so the UI never blocks on the
//! network, capture or input. The UI sends [`UiCmd`]s and receives
//! [`UiMsg`]s and repaints when one arrives.

use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use freefall_client_core::consent;
use freefall_client_core::disclosure;
use freefall_client_core::protocol::{BrainEvent, DisplayInfo, Mode, SessionCreated};
use freefall_client_core::safety::{ConfirmPolicy, Decision};
use freefall_client_core::session::{Client, ClientConfig, DoneLine, OverlayEvent, PendingConfirm, UserMonitor};
use freefall_client_core::transport::WsTransport;

/// How a session should start: the mode and capture scope chosen in the UI.
/// Platform opener: build backends, connect, start (runs on the session thread).
pub type OpenFn = Box<dyn FnOnce(&SessionSpec, &mut dyn FnMut(String)) -> Result<Opened, String> + Send>;

#[derive(Debug, Clone, PartialEq)]
pub struct SessionSpec {
    pub brain_url: String,
    pub mode: Mode,
    pub drive_consent: bool,
    /// Private mode: the app to share (already resolved by the platform).
    pub private_app: Option<String>,
    /// Ask first before sending, deleting, paying or entering credentials.
    pub confirmations: bool,
    /// Whether the client has a UI to answer confirmations (yes).
    pub interactive: bool,
    /// Where the recipient consent is kept. None: `~/.freefall/client-consent.json`
    /// (tests point it at a temporary file so they never touch the user's).
    pub consent_path: Option<std::path::PathBuf>,
    /// The planner model (`--app-provider` for the brain this UI starts), if
    /// the user picked one in Settings.
    pub provider: Option<String>,
    /// Speech-to-text spec (`--stt`).
    pub stt: Option<String>,
    /// Speech-to-text language (`--stt-language`).
    pub stt_language: Option<String>,
    /// The safety checker (`--decider`).
    pub decider: Option<String>,
    /// The API key typed in Settings for the brain this UI starts only:
    /// environment variables for that child process, never arguments or files.
    pub env: Vec<(String, String)>,
    /// Drawing turned off by the user (Settings).
    pub draw_paused: bool,
    /// The local memory context to send with `memory.set` ("" = memory off or
    /// empty): the planner sees the user's recent tasks and preferences.
    pub memory: String,
    /// Let the model see its drawings in the frames (`draw.visible`).
    pub draw_visible: bool,
    /// The client plays the Live agent's voice (`voice.out`).
    pub voice_out: bool,
    /// Keep Freefall's own overlay windows out of the captured frames where
    /// the platform can.
    pub hide_own_overlay: bool,
    /// The saved routines sent after `session.created.routines` is true.
    pub routines: Vec<freefall_client_core::protocol::brain::Routine>,
    /// Send the user's per-app notes to the model (`app_notes`).
    pub app_notes: bool,
    /// The Settings cap on the confirmation pill (1..=10 s), if any.
    pub confirm_countdown: Option<f64>,
    /// How easily a pointer move counts as the user taking over.
    pub pointer_tolerance: freefall_client_core::safety::PointerTolerance,
}

/// Messages from the session thread to the UI.
#[derive(Debug, Clone)]
pub enum UiMsg {
    Connecting,
    Connected(SessionCreated, Vec<DisplayInfo>),
    /// The user has not accepted these recipients yet: no frame is sent
    /// until the UI's Accept (`UiCmd::AcceptConsent`) arrives.
    NeedsConsent(Vec<String>),
    /// Consent accepted (now or earlier): capture started.
    Started,
    /// A note for the log / disclosure line.
    Note(String),
    Event(BrainEvent),
    Overlay(Vec<OverlayEvent>),
    /// The pending confirmation (Some) or that there is none (None).
    Confirm(Option<PendingConfirm>),
    Clock(freefall_client_core::protocol::brain::ClockReport),
    Done(Vec<DoneLine>),
    /// `voice_out` PCM16 24 kHz mono frames for playback (Live agent voice).
    Voice(Vec<Vec<u8>>),
    /// A routine candidate the brain offered for the user's finished task
    /// (Private mode): the popover offers to save it. None: no candidate.
    RoutineCandidate(Option<String>),
    Unreachable(String),
    Disconnected(String),
}

/// Commands from the UI to the session thread.
#[derive(Debug, Clone)]
pub enum UiCmd {
    /// Accept the recipients the last `NeedsConsent` named: remember them and
    /// start capturing.
    AcceptConsent,
    Text(String),
    Stop,
    Confirm {
        approved: bool,
    },
    Pointer {
        x: f64,
        y: f64,
    },
    /// The user clicked a drawing: remove it and tell the brain
    /// (`draw.event dismissed`).
    DismissDrawing(String),
    /// The user cleared every drawing (one Esc, the menu): tell the brain
    /// (`draw.event cleared`).
    ClearDrawings,
    /// The user turned drawing off or back on (Settings): `draw_paused` /
    /// `draw.event paused`/`resumed`.
    SetDrawPaused(bool),
    /// Push to talk: one PCM16 24 kHz mono chunk from the microphone.
    Audio(Vec<u8>),
    /// Push to talk released, with the pointer at that moment (global points).
    AudioEnd {
        x: f64,
        y: f64,
    },
    /// Type the latest answer into the focused field (`answer.insert`).
    InsertAnswer(String),
    /// Replay a finished task in dry-run (`task.activate`).
    ActivateTask(String),
    /// Live mode on (`live.start`): stream the mic and screen to a live model.
    StartLive {
        provider: Option<String>,
        speak: bool,
    },
    /// Live mode off (`live.stop`).
    StopLive,
    /// Update the planner memory context (`memory.set`).
    SetMemory(String),
    /// Replace the session's saved routines (`routines.set`).
    SetRoutines(Vec<freefall_client_core::protocol::brain::Routine>),
    /// The explicit Run button: `run <name>` with `routine_only` set.
    RunRoutine(String),
    /// The Settings cap on the confirmation pill changed (1..=10 s).
    SetConfirmCountdown(f64),
    /// The Settings pointer tolerance changed.
    SetPointerTolerance(freefall_client_core::safety::PointerTolerance),
    Shutdown,
}

/// What the platform's session opener returns: the started client and its
/// optional user monitor, plus a kept brain process (if this launch started
/// one) that must outlive the session.
pub struct Opened {
    pub client: Client<WsTransport>,
    pub monitor: Option<UserMonitor>,
    pub keep: Option<Box<dyn std::any::Any>>,
    pub notes: Vec<String>,
}

/// Build the `ClientConfig` for a spec, before the platform opener adds its
/// scope (Private mode) and owner token.
pub fn client_config(client_name: &str, spec: &SessionSpec) -> ClientConfig {
    let mut cfg = ClientConfig::new(client_name);
    cfg.mode = spec.mode;
    cfg.confirm = if spec.interactive {
        ConfirmPolicy::Ask
    } else {
        ConfirmPolicy::Deny
    };
    cfg.drive_consent = spec.mode == Mode::Drive && spec.drive_consent;
    // The full drawing set: a UI session paints the overlay drawings. The
    // headless CLI keeps the v1 overlay lines and does not advertise `draw`.
    cfg.draw = spec.interactive;
    cfg.draw_paused = spec.draw_paused;
    cfg.draw_visible = spec.draw_visible;
    cfg.confirmations = spec.confirmations;
    cfg.live = spec.interactive;
    cfg.voice_out = spec.voice_out;
    // Saved routines and per-app notes: only the UI owns the user's catalog.
    cfg.routines = spec.interactive;
    cfg.routines_catalog = spec.routines.clone();
    cfg.app_notes = spec.app_notes;
    cfg.confirm_countdown_s = spec.confirm_countdown;
    cfg.pointer_tolerance = spec.pointer_tolerance;
    cfg
}

/// Run one session until the UI shuts it down or the brain closes the socket.
/// `repaint` wakes the UI whenever a message is sent.
pub fn run_session(
    spec: SessionSpec,
    open: OpenFn,
    ui_tx: Sender<UiMsg>,
    cmd_rx: Receiver<UiCmd>,
    repaint: impl Fn() + Send + 'static,
) {
    let send = |msg: UiMsg| {
        let _ = ui_tx.send(msg);
        repaint();
    };
    send(UiMsg::Connecting);
    let mut notes = Vec::new();
    let opened = match open(&spec, &mut |line| notes.push(line)) {
        Ok(o) => o,
        Err(e) => {
            send(UiMsg::Unreachable(e));
            return;
        }
    };
    let Opened {
        mut client,
        monitor,
        keep: _keep,
        notes: more,
    } = opened;
    notes.extend(more);
    for n in notes {
        send(UiMsg::Note(n));
    }
    client.set_user_monitor(monitor.unwrap_or_else(|| Box::new(Vec::new)));
    let created = match client.start(Duration::from_secs(15)) {
        Ok(c) => c,
        Err(e) => {
            send(UiMsg::Unreachable(e));
            return;
        }
    };
    let displays = client.displays();
    send(UiMsg::Connected(created.clone(), displays));
    send(UiMsg::Note(disclosure::line(&created, &disclosure::env_base_url)));

    // Recipients: who receives the screen, text and audio. Nothing is
    // captured or sent before the user accepts them (now or on an earlier run).
    let mut recipients = disclosure::recipients(&created, &disclosure::env_base_url);
    recipients.extend(disclosure::brain_recipient(&spec.brain_url));
    let gate = consent::Gate::new(
        spec.consent_path.clone().or_else(consent::default_path),
        false,
        Box::new(|_| None),
    );
    let mut started = gate.is_accepted(&recipients);
    let mut pointer = (0.0_f64, 0.0_f64);
    let mut last_frame = Instant::now();
    let mut last_state_report = Instant::now();
    let mut confirm_seen: Option<String> = None;
    let mut done_seen = 0usize;
    let mut overlay_seen = 0usize;
    let mut candidate_sent: Option<String> = None;
    let mut first_frame_sent = false;
    // The push-to-talk recording since it began: kept so the app can
    // transcribe its own copy when the brain answers `speech_fallback`
    // (the brain's cap: 120 s at 24 kHz PCM16).
    const MAX_FALLBACK_BYTES: usize = 120 * 24_000 * 2;
    let mut talk_pcm: Vec<u8> = Vec::new();
    let mut talk_sampled = false;
    let mut talk_active = false;
    // On-device speech fallback worker (Windows speech recognition): the
    // brain's `error` with `speech_fallback` hands the app's own copy of the
    // recording here; the transcript goes back as a spoken request.
    let (fallback_tx, fallback_rx) = std::sync::mpsc::channel::<Result<String, String>>();
    let mut fallback_running = false;
    let mut fallback_noticed = false;
    // The saved routines go to the brain only after consent (the catalog
    // holds the user's own requests), and only when the brain advertised
    // `routines` in `session.created`.
    let send_routines = |client: &mut Client<WsTransport>, spec: &SessionSpec| -> Option<UiMsg> {
        if !spec.routines.is_empty()
            && let Err(e) = client.set_routines(spec.routines.clone())
        {
            return Some(UiMsg::Note(format!("routines: {e}")));
        }
        None
    };
    if started {
        send(UiMsg::Started);
        if !spec.memory.is_empty()
            && let Err(e) = client.set_memory(&spec.memory)
        {
            send(UiMsg::Note(format!("memory: {e}")));
        }
        if let Some(m) = send_routines(&mut client, &spec) {
            send(m);
        }
    } else {
        send(UiMsg::NeedsConsent(recipients.clone()));
    }

    loop {
        // Commands from the UI.
        loop {
            match cmd_rx.try_recv() {
                Ok(UiCmd::Shutdown) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    let _ = client.release_input();
                    send(UiMsg::Disconnected("closed".into()));
                    return;
                }
                Ok(UiCmd::AcceptConsent) => {
                    if !started {
                        if let Err(e) = gate.remember_recipients(&recipients) {
                            send(UiMsg::Note(format!("consent: {e}")));
                        }
                        started = true;
                        send(UiMsg::Started);
                        // The user's memory context goes to the planner only
                        // now (consent accepted) and only while memory is on.
                        if !spec.memory.is_empty()
                            && let Err(e) = client.set_memory(&spec.memory)
                        {
                            send(UiMsg::Note(format!("memory: {e}")));
                        }
                        if let Some(m) = send_routines(&mut client, &spec) {
                            send(m);
                        }
                    }
                }
                Ok(UiCmd::Text(t)) => {
                    if !started {
                        // Never send a request before consent: say so and drop
                        // it (the UI shows the consent screen in this state).
                        send(UiMsg::NeedsConsent(recipients.clone()));
                        continue;
                    }
                    client.resume_input();
                    if let Err(e) = client.send_text(&t) {
                        send(UiMsg::Unreachable(e));
                        return;
                    }
                }
                Ok(UiCmd::Stop) => {
                    if let Err(e) = client.user_stop() {
                        send(UiMsg::Note(format!("stop: {e}")));
                    }
                    send(UiMsg::Confirm(None));
                    confirm_seen = None;
                }
                Ok(UiCmd::Confirm { approved }) => {
                    if let Err(e) = client.answer_confirm(approved) {
                        send(UiMsg::Note(format!("confirm: {e}")));
                    }
                    send(UiMsg::Confirm(None));
                    confirm_seen = None;
                }
                Ok(UiCmd::Pointer { x, y }) => {
                    pointer = (x, y);
                }
                Ok(UiCmd::DismissDrawing(id)) => {
                    client.dismiss_drawing(&id, true);
                }
                Ok(UiCmd::ClearDrawings) => {
                    client.clear_drawings(true);
                    send(UiMsg::Overlay(vec![OverlayEvent {
                        mark: freefall_client_core::session::OverlayMark::Clear,
                        ttl_ms: None,
                    }]));
                }
                Ok(UiCmd::Audio(pcm)) => {
                    if started {
                        // A new push to talk starts a fresh recording for
                        // the on-device fallback (the previous one is done).
                        if !talk_active {
                            talk_active = true;
                            talk_pcm.clear();
                            talk_sampled = false;
                        }
                        if talk_pcm.len() + pcm.len() <= MAX_FALLBACK_BYTES {
                            talk_pcm.extend_from_slice(&pcm);
                        }
                        if let Err(e) = client.send_audio(&pcm) {
                            send(UiMsg::Note(format!("audio: {e}")));
                        }
                    }
                }
                Ok(UiCmd::AudioEnd { x, y }) => {
                    talk_active = false;
                    talk_sampled = !talk_pcm.is_empty();
                    if started
                        && let Err(e) = client.send_audio_end(Some(freefall_client_core::protocol::Point { x, y }))
                    {
                        send(UiMsg::Note(format!("audio end: {e}")));
                    }
                }
                Ok(UiCmd::InsertAnswer(text)) => {
                    if started && let Err(e) = client.insert_answer(&text) {
                        send(UiMsg::Note(format!("insert: {e}")));
                    }
                }
                Ok(UiCmd::ActivateTask(id)) => {
                    if started && let Err(e) = client.activate_task(&id) {
                        send(UiMsg::Note(format!("task: {e}")));
                    }
                }
                Ok(UiCmd::StartLive { provider, speak }) => {
                    if started && let Err(e) = client.start_live(provider, speak) {
                        send(UiMsg::Note(format!("live: {e}")));
                    }
                }
                Ok(UiCmd::StopLive) => {
                    if started && let Err(e) = client.stop_live() {
                        send(UiMsg::Note(format!("live: {e}")));
                    }
                }
                Ok(UiCmd::SetMemory(text)) => {
                    if started && let Err(e) = client.set_memory(&text) {
                        send(UiMsg::Note(format!("memory: {e}")));
                    }
                }
                Ok(UiCmd::SetRoutines(routines)) => {
                    if started {
                        match client.set_routines(routines) {
                            Ok(true) => {}
                            Ok(false) => send(UiMsg::Note(
                                "routines: the brain did not advertise saved routines".into(),
                            )),
                            Err(e) => send(UiMsg::Note(format!("routines: {e}"))),
                        }
                    }
                }
                Ok(UiCmd::SetConfirmCountdown(secs)) => {
                    client.cfg.confirm_countdown_s = Some(secs);
                }
                Ok(UiCmd::SetPointerTolerance(tol)) => {
                    client.set_pointer_tolerance(tol);
                }
                Ok(UiCmd::RunRoutine(name)) => {
                    if !started {
                        send(UiMsg::NeedsConsent(recipients.clone()));
                        continue;
                    }
                    client.resume_input();
                    if let Err(e) = client.send_routine_text(&name) {
                        send(UiMsg::Note(format!("routine: {e}")));
                    }
                }
                Ok(UiCmd::SetDrawPaused(paused)) => {
                    if let Err(e) = client.set_drawing_paused(paused) {
                        send(UiMsg::Note(format!("draw paused: {e}")));
                    }
                    if paused {
                        send(UiMsg::Overlay(vec![OverlayEvent {
                            mark: freefall_client_core::session::OverlayMark::Clear,
                            ttl_ms: None,
                        }]));
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
            }
        }
        if started && !first_frame_sent {
            first_frame_sent = true;
            if let Err(e) = client.capture_once() {
                send(UiMsg::Note(format!("capture: {e}")));
            }
            last_frame = Instant::now();
        }
        // User input: Esc twice stops everything; other input takes over.
        if let Ok(Decision::KillAll) = client.poll_user() {
            send(UiMsg::Note("stopped: Esc pressed twice".into()));
            let _ = client.release_input();
            send(UiMsg::Disconnected("stopped".into()));
            return;
        }
        // A finished on-device transcript goes to the brain as a spoken
        // request (`input.text.append` with spoken: true).
        if let Ok(result) = fallback_rx.try_recv() {
            fallback_running = false;
            match result {
                Ok(text) => {
                    client.resume_input();
                    if let Err(e) = client.send_spoken(&text) {
                        send(UiMsg::Note(format!("speech: {e}")));
                    }
                    send(UiMsg::Note(format!("heard: {text}")));
                }
                Err(why) => send(UiMsg::Note(format!("speech: {why}"))),
            }
            talk_pcm.clear();
            talk_sampled = false;
            talk_active = false;
        }
        // Brain messages.
        match client.pump(Duration::from_millis(30)) {
            Ok(Some(ev)) => {
                if let BrainEvent::Error(e) = &ev
                    && e.speech_fallback == Some(true)
                    && talk_sampled
                    && !fallback_running
                {
                    fallback_running = true;
                    if !fallback_noticed {
                        fallback_noticed = true;
                        send(UiMsg::Note(crate::fallback::NOTICE.into()));
                    }
                    let pcm = std::mem::take(&mut talk_pcm);
                    let lang = spec.stt_language.clone().unwrap_or_default();
                    let tx = fallback_tx.clone();
                    std::thread::spawn(move || {
                        let _ = tx.send(crate::fallback::transcribe(&pcm, &lang));
                    });
                }
                if let BrainEvent::ClockReport(c) = &ev {
                    send(UiMsg::Clock(c.clone()));
                } else if let BrainEvent::TaskUpdated(t) = &ev {
                    let cand = client
                        .routine_candidate()
                        .filter(|_| t.state == "done")
                        .map(|p| serde_json::to_string(p).unwrap_or_default());
                    if cand != candidate_sent {
                        candidate_sent = cand.clone();
                        send(UiMsg::RoutineCandidate(cand));
                    }
                    send(UiMsg::Event(ev));
                } else {
                    send(UiMsg::Event(ev));
                }
            }
            Ok(None) => {}
            Err(e) => {
                send(UiMsg::Disconnected(e));
                return;
            }
        }
        if !started {
            continue;
        }
        // A confirmation countdown that ran out is answered no (the UI pill
        // may also time out first; both paths send at most one reply).
        let pending = client.pending_confirm().cloned();
        let after = pending.as_ref().map(|c| c.confirm_id.clone());
        if confirm_seen != after {
            confirm_seen = after;
            send(UiMsg::Confirm(pending));
        }
        // Overlay events (ink, Guide marks, safety previews).
        if client.overlay.len() > overlay_seen {
            let events: Vec<OverlayEvent> = client.overlay[overlay_seen..].to_vec();
            overlay_seen = client.overlay.len();
            send(UiMsg::Overlay(events));
        }
        client.expire_drawings();
        // The Live agent's voice frames (`voice_out`): hand them to the UI.
        let voice = client.take_voice();
        if !voice.is_empty() {
            send(UiMsg::Voice(voice));
        }
        // Finished command lines (for the step list).
        if client.done_lines.len() > done_seen {
            let lines = client.done_lines[done_seen..].to_vec();
            done_seen = client.done_lines.len();
            send(UiMsg::Done(lines));
        }
        // Refresh the frame and client state about once a second.
        if last_frame.elapsed() >= Duration::from_secs(1) {
            last_frame = Instant::now();
            if let Err(e) = client.capture_once() {
                send(UiMsg::Note(format!("capture: {e}")));
            }
        }
        if last_state_report.elapsed() >= Duration::from_millis(500) {
            last_state_report = Instant::now();
            let _ = client.send_state(
                vec![],
                freefall_client_core::protocol::Point {
                    x: pointer.0,
                    y: pointer.1,
                },
                None,
            );
        }
        // Keep the UI repainting for animations.
        std::thread::sleep(Duration::from_millis(5));
    }
}
