//! One client session with the brain: send frames and element tables, run the
//! brain's commands through the mode gate, answer confirmations and queries.
//!
//! Defaults are the safe ones: dry-run mode (plan, post nothing), full-screen
//! capture unless the user picks Private mode, confirmations denied by a
//! client without UI, Esc twice stops everything.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Value, json};

use crate::backend::{AxAction, Backends};
use crate::lines::{self, Line};
use crate::media::{self, MediaKind};
use crate::owner;
use crate::plan::{self, Mapping};
use crate::privacy::{self, CaptureScope, FrameGuard, TargetBinding};
use crate::protocol::*;
use crate::safety::{self, ConfirmPolicy, Decision, InputArbiter, UserEvent, UserEventKind};
use crate::transport::{Incoming, Transport};

#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// `client` in session.create, e.g. "freefall-windows/0.2".
    pub client_name: String,
    pub mode: Mode,
    pub scope: CaptureScope,
    pub drive_consent: bool,
    pub confirm: ConfirmPolicy,
    /// `platform` in session.create (macos, windows, linux): the brain plans
    /// ctrl shortcuts on Windows and Linux. From the client name by default.
    pub platform: Option<String>,
    /// The token the launcher started the brain with. Set: `start` sends
    /// the owner proof and fails unless the brain proves the same token, so
    /// nothing is captured for a program that only holds the port.
    pub owner_token: Option<String>,
    /// The full `draw` capability: the client has an overlay and draws
    /// shapes, ink and the answer card (protocol `x-draw`). Off: only the
    /// v1 overlay lines (`point`, bare `circle`/`arrow`/`highlight`, `clear`).
    pub draw: bool,
    /// The user turned drawing off (Settings): draw lines are refused with
    /// `draw_paused` until it is turned back on.
    pub draw_paused: bool,
    /// The user's "ask before sending, deleting, paying or entering
    /// credentials" setting (`session.create.confirmations`). The brain keeps
    /// asking before quit and close regardless.
    pub confirmations: bool,
    /// Always-on Live mode (`live` capability).
    pub live: bool,
    /// The drawings are in the frames sent to the brain (`draw.visible`).
    pub draw_visible: bool,
    /// The client plays `voice_out` frames (`voice.out`).
    pub voice_out: bool,
    /// The client owns local saved routines: advertises `routines` and sends
    /// `routines.set` once `session.created.routines` is true. A UI session
    /// turns this on.
    pub routines: bool,
    /// The saved routines sent when the session starts (`routines.set`).
    pub routines_catalog: Vec<crate::protocol::brain::Routine>,
    /// The user's per-app notes are sent to the model (`app_notes`); false
    /// only when the user turned them off for this session.
    pub app_notes: bool,
    /// The confirmation pill waits at most this many seconds before answering
    /// no (Settings > Safety, 1..=10; None: the brain's countdown as it is).
    pub confirm_countdown_s: Option<f64>,
    /// How easily a pointer move counts as the user taking over (Settings >
    /// Safety: Sensitive / Standard / Assistive). Background keeps Standard.
    pub pointer_tolerance: crate::safety::PointerTolerance,
}

impl ClientConfig {
    pub fn new(client_name: &str) -> Self {
        ClientConfig {
            client_name: client_name.to_string(),
            mode: Mode::DryRun,
            scope: CaptureScope::FullScreen { display: 1 },
            drive_consent: false,
            confirm: ConfirmPolicy::Deny,
            platform: platform_of(client_name).map(str::to_string),
            owner_token: None,
            draw: false,
            draw_paused: false,
            confirmations: true,
            live: false,
            draw_visible: false,
            voice_out: false,
            routines: false,
            routines_catalog: Vec::new(),
            app_notes: true,
            confirm_countdown_s: None,
            pointer_tolerance: crate::safety::PointerTolerance::Standard,
        }
    }
}

/// `start` with an owner token, when the brain did not prove it holds it.
pub const NOT_OURS: &str = "brain not verified: the program at the brain's address did not prove it is the brain \
     this launch started, so nothing was sent. Another program may hold the port; close Freefall and start it again";

/// The brain's close reason when it serves only the app that started it
/// (in the brain's server/__init__.py).
const OWNER_ONLY_REASON: &str = "serves only the app that started it";

/// Said instead of a bare close when another Freefall's brain holds the port.
pub const ANOTHER_FREEFALL: &str = "another Freefall is running, and its brain serves only the Freefall that started it, \
     so this run sent nothing. Close that Freefall first (on Windows, the \"Freefall brain\" window on the taskbar), \
     then start Freefall again";

fn closed(reason: Option<String>) -> String {
    match reason {
        Some(r) => format!("brain closed the session: {r}"),
        None => "brain closed the session".into(),
    }
}

/// A session refused because another Freefall started the brain gets the
/// plain words; any other error stays as it is.
fn another_freefall(error: String) -> String {
    if error.contains(OWNER_ONLY_REASON) {
        ANOTHER_FREEFALL.into()
    } else {
        error
    }
}

/// Drains the user's input since the last call (the OS monitor).
pub type UserMonitor = Box<dyn FnMut() -> Vec<UserEvent>>;

/// What an overlay line shows on screen (never posts input).
#[derive(Debug, Clone, PartialEq)]
pub enum OverlayMark {
    Point {
        x: f64,
        y: f64,
        label: Option<String>,
        /// Element bounds (global points) when the line named `#N`.
        area: Option<[f64; 4]>,
    },
    Box {
        rect: [f64; 4],
        label: Option<String>,
    },
    Circle {
        x: f64,
        y: f64,
        r: f64,
        label: Option<String>,
    },
    Arrow {
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        label: Option<String>,
    },
    Text {
        x: f64,
        y: f64,
        text: String,
    },
    /// The safety gate said a line will act at this global point while it
    /// decides (feedback only; no ripple, no input).
    Preview {
        x: f64,
        y: f64,
    },
    /// The previewed line will not run after all: the companion goes back.
    PreviewCancel,
    /// A placed drawing (`draw` capability): its id, spec, placement (global
    /// points), draw-on time and how long the companion takes to reach ink.
    Draw {
        id: String,
        spec: Box<crate::draw::DrawSpec>,
        place: Box<crate::draw::DrawPlacement>,
        draw_time: f64,
    },
    /// `erase @id`: remove the drawing with this name.
    Erase {
        id: String,
    },
    /// `erase X Y W H`: remove every drawing touching this rect.
    EraseTouching {
        rect: [f64; 4],
    },
    Clear,
}

/// One overlay mark with how long it stays (`ttl_ms`: None means the UI's
/// default life).
#[derive(Debug, Clone, PartialEq)]
pub struct OverlayEvent {
    pub mark: OverlayMark,
    pub ttl_ms: Option<u64>,
}

/// One command the session ran, with its line and outcome (for a UI's steps).
#[derive(Debug, Clone, PartialEq)]
pub struct DoneLine {
    pub cmd_id: String,
    pub line: String,
    pub ok: bool,
    pub error: Option<String>,
    pub via: Option<String>,
}

/// A confirm request waiting for the UI (`ConfirmPolicy::Ask`).
#[derive(Debug, Clone, PartialEq)]
pub struct PendingConfirm {
    pub confirm_id: String,
    pub cmd_id: Option<String>,
    pub summary: String,
    pub countdown_s: f64,
    /// Session clock when it arrived.
    pub received_at: f64,
    /// Seconds left; only meaningful with the session clock.
    pub remaining: f64,
}

const KEEP_FRAMES: usize = 16;
const KEEP_TABLES: usize = 8;

const POINTER_REFUSAL_HINT: &str =
    "Background pointer input refused. Check that the requested point is inside the target window and unobstructed.";
const KEYBOARD_REFUSAL_HINT: &str = "Background keyboard/text input refused. Check that the target window is still open and the intended field is selected.";

struct InputRefusal {
    cmd_id: String,
    hint: &'static str,
}

/// Only attribute refusals when the plan identifies exactly one input family.
fn refusal_hint(events: &[plan::PlannedEvent]) -> Option<&'static str> {
    let (mut pointer, mut keys) = (false, false);
    for e in events {
        match e {
            plan::PlannedEvent::MouseMove { .. }
            | plan::PlannedEvent::MouseDown { .. }
            | plan::PlannedEvent::MouseUp { .. }
            | plan::PlannedEvent::Scroll { .. } => pointer = true,
            plan::PlannedEvent::KeyDown { .. }
            | plan::PlannedEvent::KeyUp { .. }
            | plan::PlannedEvent::Unicode { .. } => keys = true,
            plan::PlannedEvent::Sleep { .. } => {}
        }
    }
    match (pointer, keys) {
        (true, false) => Some(POINTER_REFUSAL_HINT),
        (false, true) => Some(KEYBOARD_REFUSAL_HINT),
        _ => None,
    }
}

pub struct Client<T: Transport> {
    pub cfg: ClientConfig,
    t: T,
    b: Backends,
    started: Instant,
    ids: u64,
    pub session: Option<String>,
    seq: u32,
    frames: VecDeque<(u32, Mapping)>,
    guard: FrameGuard,
    tables: VecDeque<(String, Vec<AxElement>)>,
    last_table: Option<(Vec<AxElement>, [u32; 2])>,
    table_serial: u32,
    arbiter: InputArbiter,
    /// Commands not finished yet, the running one first.
    queue: VecDeque<WireCommand>,
    /// When the `wait` at the front of the queue is over.
    wake: Option<Instant>,
    /// Results not sent yet.
    finished: Vec<CommandResult>,
    stopped: bool,
    /// The OS user-input monitor (low-level hooks on Windows), polled between
    /// brain messages and before every command, so takeover and Esc twice
    /// fire while a batch runs.
    monitor: Option<UserMonitor>,
    /// Local-only notes (never sent to the brain or a model).
    pub log: Vec<String>,
    pub said: Vec<String>,
    pub labels: Vec<String>,
    pub results: Vec<CommandResult>,
    /// Overlay lines not shown yet (a UI drains this and paints them).
    pub overlay: Vec<OverlayEvent>,
    /// A confirmation waiting for the UI when `confirm` is `Ask`.
    pub confirm: Option<PendingConfirm>,
    /// Commands this session ran (a UI converts new ones to steps).
    pub done_lines: Vec<DoneLine>,
    /// The drawings on screen (the `draw` capability): limits, `erase`, `clear`
    /// and the ids `draw.event` names. A UI paints a copy from `overlay`.
    pub draw: crate::draw::DrawBoard,
    /// The pointer last reported in `client.state` (global points): a free
    /// answer card (`answer "..."`) lands on the display holding it.
    last_pointer: (f64, f64),
    /// The input lines the user's own requests started (`ask`): a routine
    /// candidate is only ever offered for a task the user started, in Private
    /// mode, and never for a replay, a spoken name or a model-added task.
    user_task_ids: Vec<String>,
    /// The current task's id and whether the user started it: a `task.updated`
    /// carrying a routine candidate only counts for the user's own task.
    current_task: Option<(String, bool)>,
    /// The displays at session start (a free answer card's bounds).
    displays: Vec<DisplayInfo>,
    /// Local Windows diagnostics, kept separate from the session log and wire results.
    refusals: Vec<InputRefusal>,
    /// Sequence number of the last `audio_in` media frame sent.
    audio_seq: u32,
    /// `voice_out` PCM16 24 kHz mono frames received (Live agent voice), not
    /// played yet. A UI drains this and plays them.
    pub voice_in: Vec<Vec<u8>>,
    /// `session.created.routines == true`: the brain accepts `routines.set`.
    routines_advertised: bool,
    /// The next `input.text.append` is the user's own request (not a replay).
    next_request_is_user: bool,
    /// The last offered routine candidate (Some after a done user task).
    candidate: Option<crate::protocol::brain::RoutinePlan>,
}

impl<T: Transport> Client<T> {
    pub fn new(cfg: ClientConfig, t: T, b: Backends) -> Self {
        let guard = FrameGuard::new(&cfg.scope);
        let tolerate = cfg.pointer_tolerance.effective(if cfg.mode == Mode::Background {
            crate::safety::DetectMode::Background
        } else {
            crate::safety::DetectMode::Other
        });
        let mut arbiter = InputArbiter::new();
        arbiter.tolerance = tolerate;
        Client {
            cfg,
            t,
            b,
            started: Instant::now(),
            ids: 0,
            session: None,
            seq: 0,
            frames: VecDeque::new(),
            guard,
            tables: VecDeque::new(),
            last_table: None,
            table_serial: 0,
            arbiter,
            queue: VecDeque::new(),
            wake: None,
            finished: Vec::new(),
            stopped: false,
            monitor: None,
            log: Vec::new(),
            said: Vec::new(),
            labels: Vec::new(),
            results: Vec::new(),
            overlay: Vec::new(),
            confirm: None,
            done_lines: Vec::new(),
            draw: crate::draw::DrawBoard::new(),
            last_pointer: (0.0, 0.0),
            user_task_ids: Vec::new(),
            current_task: None,
            displays: Vec::new(),
            refusals: Vec::new(),
            audio_seq: 0,
            voice_in: Vec::new(),
            routines_advertised: false,
            next_request_is_user: false,
            candidate: None,
        }
    }

    pub fn now(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    pub fn stopped(&self) -> bool {
        self.stopped
    }

    /// The tolerance the arbiter uses: `cfg.pointer_tolerance` effective in
    /// the session's mode (Background keeps Standard).
    fn apply_tolerance(&mut self) {
        let detect = if self.cfg.mode == Mode::Background {
            crate::safety::DetectMode::Background
        } else {
            crate::safety::DetectMode::Other
        };
        self.arbiter.tolerance = self.cfg.pointer_tolerance.effective(detect);
    }

    /// Change the takeover pointer tolerance on the running session.
    pub fn set_pointer_tolerance(&mut self, tolerance: crate::safety::PointerTolerance) {
        self.cfg.pointer_tolerance = tolerance;
        self.apply_tolerance();
    }

    fn send(&mut self, kind: &str, data: &impl Serialize) -> Result<(), String> {
        self.ids += 1;
        let text = encode(kind, self.session.as_deref(), self.now(), self.ids, data);
        self.t.send_text(text)
    }

    fn binding(&self) -> Option<TargetBinding> {
        self.cfg.scope.binding()
    }

    /// Send `session.create` and wait for `session.created`.
    pub fn start(&mut self, timeout: Duration) -> Result<SessionCreated, String> {
        let mut modes = vec![Mode::DryRun];
        if self.cfg.mode != Mode::DryRun {
            modes.push(self.cfg.mode);
        }
        let target_app = match &self.cfg.scope {
            CaptureScope::Private { name, .. } => Some(name.clone()),
            CaptureScope::FullScreen { .. } => None,
        };
        let mut capabilities = vec![CAPABILITIES[0].to_string()];
        if target_app.is_some() {
            capabilities.push(CAPABILITIES[1].to_string()); // element tables need a bound target
        }
        if self.cfg.draw {
            capabilities.push(CAPABILITY_DRAW.to_string());
            if self.cfg.draw_visible {
                capabilities.push(CAPABILITY_DRAW_VISIBLE.to_string());
            }
        }
        if self.cfg.live {
            capabilities.push(CAPABILITY_LIVE.to_string());
        }
        if self.cfg.voice_out {
            capabilities.push(CAPABILITY_VOICE_OUT.to_string());
        }
        if self.cfg.routines {
            capabilities.push(CAPABILITY_ROUTINES.to_string());
        }
        // The brain uses the first display until the frame metadata arrives.
        let mut displays = self.b.capture.displays();
        if self.cfg.platform.as_deref() == Some("windows")
            && let CaptureScope::Private { display, .. } = self.cfg.scope
            && let Some(index) = displays.iter().position(|d| d.id == display)
        {
            displays[..=index].rotate_right(1);
        }
        self.displays = displays.clone();
        let mut create = SessionCreate {
            client: self.cfg.client_name.clone(),
            displays,
            modes,
            mode: self.cfg.mode,
            input_backend: if self.cfg.mode.posts_nothing() {
                "dry-run".into()
            } else {
                self.b.input.name().into()
            },
            target_app,
            capabilities,
            drive_consent: (self.cfg.mode == Mode::Drive).then_some(self.cfg.drive_consent),
            platform: self.cfg.platform.clone(),
            confirmations: (!self.cfg.confirmations).then_some(false),
            app_notes: (!self.cfg.app_notes).then_some(false),
            owner_nonce: None,
            owner_proof: None,
        };
        let mut expected = None;
        if let Some(token) = &self.cfg.owner_token {
            let nonce = owner::random_hex()?;
            create.owner_proof = Some(owner::proof(token, owner::Role::App, &nonce));
            expected = Some(owner::proof(token, owner::Role::Brain, &nonce));
            create.owner_nonce = Some(nonce);
        }
        self.send(ev::SESSION_CREATE, &create)?;
        let deadline = Instant::now() + timeout;
        let Some(expected) = expected else {
            while Instant::now() < deadline {
                let event = self.pump(deadline - Instant::now()).map_err(another_freefall)?;
                if let Some(BrainEvent::SessionCreated(c)) = event {
                    // `pump` already handled it (which sent the routine catalog).
                    return Ok(c);
                }
            }
            return Err("no session.created from the brain".into());
        };
        // Until the brain proves the token, nothing it sends is acted on:
        // only session.created is read and every other event is dropped (no
        // command runs, no element table or confirmation reply goes out), as
        // in the Mac app. A brain started with a token closes a session that
        // does not prove it; one that does not answer is no more ours.
        while Instant::now() < deadline {
            let text = match self.t.recv(deadline - Instant::now()) {
                Ok(None) | Ok(Some(Incoming::Binary(_))) => continue,
                Ok(Some(Incoming::Text(t))) => t,
                Ok(Some(Incoming::Closed)) => {
                    let why = closed(self.t.close_reason());
                    return Err(another_freefall(format!("{NOT_OURS} ({why})")));
                }
                Err(e) => return Err(format!("{NOT_OURS} ({e})")),
            };
            let Ok(BrainEvent::SessionCreated(c)) = BrainEvent::parse(&text) else {
                continue;
            };
            if !c.owner_proof.as_deref().is_some_and(|p| owner::matches(p, &expected)) {
                return Err(NOT_OURS.into());
            }
            self.on_session_created(&c)?;
            return Ok(c);
        }
        Err(format!("{NOT_OURS} (no session.created from the brain)"))
    }

    /// `session.created`: keep the session id and whether the brain accepts
    /// saved routines; send our catalog (`routines.set`) once it advertises
    /// them. Registration never starts a task.
    fn on_session_created(&mut self, c: &SessionCreated) -> Result<(), String> {
        self.session = Some(c.session.clone());
        self.routines_advertised = c.routines == Some(true);
        if self.cfg.routines && self.routines_advertised {
            let catalog = self.cfg.routines_catalog.clone();
            self.send_routines(&catalog)?;
        }
        Ok(())
    }

    pub fn send_text(&mut self, text: &str) -> Result<(), String> {
        // A typed or spoken request is the user's own: a routine candidate
        // offered later for it may be saved. Only in a UI session with the
        // routines capability; the brain decides whether to offer one.
        self.next_request_is_user = true;
        self.send(ev::INPUT_TEXT_APPEND, &json!({ "text": text }))
    }

    /// The current task's routine candidate, when the last `task.updated` was
    /// a successful (done) saved-eligible task that could be saved. The UI
    /// offers it for review and explicit saving. `None` after any later
    /// update or a new request, and never offered for a replay, a spoken
    /// name, a model-added task, Guide or a full-screen session.
    pub fn routine_candidate(&self) -> Option<&crate::protocol::brain::RoutinePlan> {
        self.candidate.as_ref()
    }

    /// A `task.activate` replay never offers a routine (a replayed title may
    /// be model text, and the brain never sends one for a replay anyway).
    fn clear_candidate(&mut self) {
        self.candidate = None;
    }

    /// Push to talk: one chunk of PCM16 24 kHz mono audio, as an `audio_in`
    /// media frame (40 ms from the UI's microphone pipeline).
    pub fn send_audio(&mut self, pcm: &[u8]) -> Result<(), String> {
        if pcm.is_empty() || self.stopped {
            return Ok(());
        }
        self.audio_seq = self.audio_seq.saturating_add(1);
        let seq = self.audio_seq;
        self.t
            .send_binary(media::encode(MediaKind::AudioIn, self.now(), seq, pcm))
    }

    /// Live mode on (`live.start`): stream the microphone and screen to a
    /// live model. `speak`: its voice comes back as `voice_out` frames.
    pub fn start_live(&mut self, provider: Option<String>, speak: bool) -> Result<(), String> {
        self.send(ev::LIVE_START, &json!({ "provider": provider, "speak": speak }))
    }

    /// Live mode off (`live.stop`).
    pub fn stop_live(&mut self) -> Result<(), String> {
        self.send(ev::LIVE_STOP, &json!({}))
    }

    /// A transcript the app made on device after `speech_fallback`
    /// (`input.text.append` with `spoken: true`): the brain handles it like
    /// its own transcript (noise tags dropped, a stop word stops, the pointer
    /// from `input.audio.end` kept). Never with replay or routine_only.
    pub fn send_spoken(&mut self, text: &str) -> Result<(), String> {
        self.send(ev::INPUT_TEXT_APPEND, &json!({ "text": text, "spoken": true }))
    }

    /// Tell the brain the user's local memory context (`memory.set`): "" turns
    /// memory off for the planner or clears it.
    pub fn set_memory(&mut self, text: &str) -> Result<(), String> {
        self.send(ev::MEMORY_SET, &json!({ "text": text }))
    }

    /// Replace this session's saved routines (`routines.set`, an empty list
    /// clears them). Only when the brain advertised `session.created.routines`.
    pub fn set_routines(&mut self, routines: Vec<crate::protocol::brain::Routine>) -> Result<bool, String> {
        if !self.cfg.routines || !self.routines_advertised {
            return Ok(false);
        }
        self.cfg.routines_catalog = routines.clone();
        self.send_routines(&routines)?;
        Ok(true)
    }

    /// Whether the brain accepts `routines.set` in this session.
    pub fn routines_advertised(&self) -> bool {
        self.routines_advertised
    }

    fn send_routines(&mut self, routines: &[crate::protocol::brain::Routine]) -> Result<(), String> {
        self.send(
            ev::ROUTINES_SET,
            &crate::protocol::brain::RoutinesSet {
                routines: routines.to_vec(),
            },
        )
    }

    /// The explicit Run button: send `run <name>` as a routine-only request
    /// (`routine_only`), so a missing or stale name is refused by the brain
    /// and never planned as a new prompt.
    pub fn send_routine_text(&mut self, name: &str) -> Result<(), String> {
        self.clear_candidate();
        self.next_request_is_user = true;
        let text = format!("run {}", name.trim());
        self.send(ev::INPUT_TEXT_APPEND, &json!({ "text": text, "routine_only": true }))
    }

    /// `voice_out` frames that arrived since the last call (PCM16 24 kHz
    /// mono), drained for playback.
    pub fn take_voice(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.voice_in)
    }

    /// Type an answer into the focused field of the target (`answer.insert`):
    /// the brain runs one type line through the safety gate in the session's
    /// mode (asks first in Background/Drive when it edits).
    pub fn insert_answer(&mut self, text: &str) -> Result<(), String> {
        self.send(
            ev::ANSWER_INSERT,
            &crate::protocol::brain::AnswerInsert { text: text.to_string() },
        )
    }

    /// Re-activate a finished task (History / Recent): the brain runs it
    /// again. The UI passes the task key "<session>/<task id>".
    pub fn activate_task(&mut self, key: &str) -> Result<(), String> {
        self.clear_candidate();
        self.next_request_is_user = false;
        let id = key.rsplit('/').next().unwrap_or(key);
        let task_id = match id.parse::<i64>() {
            Ok(n) => serde_json::Value::from(n),
            Err(_) => serde_json::Value::from(id),
        };
        self.send(ev::TASK_ACTIVATE, &json!({ "task_id": task_id }))
    }

    /// Push to talk released: the brain transcribes the audio it received.
    /// `pointer` is where the pointer was (global points), for spoken
    /// "click" and "scroll" instant commands.
    pub fn send_audio_end(&mut self, pointer: Option<Point>) -> Result<(), String> {
        self.send(ev::INPUT_AUDIO_END, &crate::protocol::brain::InputAudioEnd { pointer })
    }

    /// Capture and send one frame if the scope allows it, then the target's
    /// element table (Private mode). Returns whether a frame was sent.
    pub fn capture_once(&mut self) -> Result<bool, String> {
        if self.stopped || self.guard.tripped().is_some() {
            return Ok(false);
        }
        // Live layout first (#748): bounds, windows and input must agree
        // with the OS right now, not with startup coordinates.
        self.b.capture.refresh();
        let display = self.cfg.scope.display();
        let bounds = self.b.capture.display_bounds(display).ok_or("unknown display")?;
        let windows = self.b.capture.windows();
        let plan = match privacy::plan_capture(&self.cfg.scope, bounds, &windows) {
            Ok(p) => p,
            Err(why) => {
                self.log.push(format!("no frame: {why:?}"));
                return Ok(false);
            }
        };
        // Commands run in this same loop, so every input acknowledged so far
        // was posted before this instant and none during the grab.
        let captured = self.now();
        let frame = self.b.capture.grab(display, &plan)?;
        if !self.guard.allow(frame.owner, self.b.probe.as_ref()) {
            self.log
                .push(format!("capture stopped: {}", self.guard.tripped().unwrap_or("guard")));
            return Ok(false);
        }
        self.seq += 1;
        let seq = self.seq;
        let size = [frame.width, frame.height];
        self.t
            .send_binary(media::encode(MediaKind::ScreenFrame, self.now(), seq, &frame.jpeg))?;
        let private = plan.keep.is_some();
        let meta = FrameMeta {
            seq,
            width: frame.width,
            height: frame.height,
            display,
            scale: frame.width as f64 / plan.region[2],
            changed_rect: None,
            region: private.then_some(plan.region),
            windows: plan.windows,
            captured: Some(captured),
        };
        self.send(ev::FRAME_META, &meta)?;
        self.frames.push_back((
            seq,
            Mapping {
                region: plan.region,
                frame: size,
            },
        ));
        while self.frames.len() > KEEP_FRAMES {
            self.frames.pop_front();
        }
        if let Some(target) = self.binding() {
            self.send_table(target, seq, plan.region, size)?;
        }
        Ok(true)
    }

    fn send_table(&mut self, target: TargetBinding, seq: u32, region: [f64; 4], size: [u32; 2]) -> Result<(), String> {
        let tree = self.b.ax.tree(target, region, size)?;
        let (elements, truncated) = privacy::element_table(&tree, target, size);
        if self.last_table.as_ref() == Some(&(elements.clone(), size))
            && let Some((table, _)) = self.tables.back()
        {
            let table = table.clone();
            return self.send(
                ev::AX_ELEMENTS,
                &AxElements {
                    table,
                    frame_seq: seq,
                    frame: size,
                    elements: None,
                    truncated: None,
                    unchanged: Some(true),
                },
            );
        }
        self.table_serial += 1;
        let table = format!("t{}", self.table_serial);
        self.tables.push_back((table.clone(), elements.clone()));
        while self.tables.len() > KEEP_TABLES {
            self.tables.pop_front();
        }
        self.last_table = Some((elements.clone(), size));
        self.send(
            ev::AX_ELEMENTS,
            &AxElements {
                table,
                frame_seq: seq,
                frame: size,
                elements: Some(elements),
                truncated: truncated.then_some(true),
                unchanged: None,
            },
        )
    }

    /// Receive and handle at most one message, and carry on after a `wait`
    /// that is over. Returns early when a `wait` ends before `timeout`.
    pub fn pump(&mut self, timeout: Duration) -> Result<Option<BrainEvent>, String> {
        let left = |t: Instant| t.saturating_duration_since(Instant::now());
        let timeout = self.wake.map_or(timeout, |t| timeout.min(left(t)));
        let text = match self.t.recv(timeout)? {
            // Only when nothing has arrived: a stop already sent comes first.
            None => return self.run_queue().map(|_| None),
            Some(Incoming::Binary(b)) => {
                if let Ok((MediaKind::VoiceOut, _, _, pcm)) = media::decode(&b) {
                    self.voice_in.push(pcm.to_vec());
                    if self.voice_in.len() > 256 {
                        self.voice_in.remove(0);
                    }
                }
                return Ok(None);
            }
            Some(Incoming::Closed) => return Err(closed(self.t.close_reason())),
            Some(Incoming::Text(t)) => t,
        };
        let event = BrainEvent::parse(&text)?;
        self.handle(&event)?;
        Ok(Some(event))
    }

    /// A confirmation waiting for the user's answer, with its countdown
    /// ticked on the session clock. An expired one is answered no.
    pub fn pending_confirm(&mut self) -> Option<&PendingConfirm> {
        let now = self.now();
        let cap = self.cfg.confirm_countdown_s;
        if let Some(c) = &mut self.confirm {
            // The pill waits the shorter of the brain's countdown and the
            // Settings cap; an expired request is answered no below.
            c.countdown_s = c.countdown_s.min(cap.unwrap_or(f64::INFINITY));
            let left = c.received_at + c.countdown_s - now;
            if left <= 0.0 {
                let id = c.confirm_id.clone();
                self.confirm = None;
                let _ = self.reply_confirmed(&id, false);
                self.log.push(format!("confirm {id}: timed out (no answer means no)"));
                return None;
            }
            c.remaining = left;
        }
        self.confirm.as_ref()
    }

    fn reply_confirmed(&mut self, confirm_id: &str, approved: bool) -> Result<(), String> {
        self.send(
            ev::CONFIRM_REPLY,
            &ConfirmReply {
                confirm_id: confirm_id.to_string(),
                approved,
            },
        )
    }

    /// Answer the pending confirmation (`ConfirmPolicy::Ask`). The UI calls
    /// this from the Cancel or Now button. An approval in the first half
    /// second is refused when `approve_settle` is set, so an input already
    /// on its way cannot press the pill (the macOS rule).
    pub fn answer_confirm(&mut self, approved: bool) -> Result<(), String> {
        let Some(c) = self.confirm.clone() else {
            return Ok(());
        };
        if approved && self.cfg.confirm == ConfirmPolicy::Ask && self.now() - c.received_at < 0.5 {
            self.log.push(format!(
                "confirm {}: approval ignored (too soon after it appeared)",
                c.confirm_id
            ));
            return Ok(());
        }
        self.confirm = None;
        self.reply_confirmed(&c.confirm_id, approved)?;
        self.log.push(format!(
            "confirm {}: {}",
            c.confirm_id,
            if approved { "approved" } else { "declined" }
        ));
        Ok(())
    }

    /// The user pressed Stop (the companion pill): like Esc twice, cancel
    /// pending work, let go of held input and tell the brain.
    pub fn user_stop(&mut self) -> Result<(), String> {
        self.stopped = true;
        self.queue.clear();
        self.wake = None;
        if let Some(c) = self.confirm.take() {
            let _ = self.reply_confirmed(&c.confirm_id, false);
        }
        let released = self.release_input();
        self.send(
            ev::INPUT_NACK,
            &InputNack {
                scope: NackScope::Escape,
                cmd_ids: Vec::new(),
                released,
            },
        )
    }

    /// A new user request after a stop: clear the stop and the kill switch,
    /// as the macOS client's `resumeInput` does.
    pub fn resume_input(&mut self) {
        self.stopped = false;
        let tolerance = self.cfg.pointer_tolerance;
        self.arbiter = InputArbiter::new();
        self.arbiter.tolerance = tolerance;
        self.apply_tolerance();
    }

    /// The displays the client's capture backend knows about.
    pub fn displays(&self) -> Vec<crate::protocol::DisplayInfo> {
        self.b.capture.displays()
    }

    fn handle(&mut self, event: &BrainEvent) -> Result<(), String> {
        match event {
            BrainEvent::SessionCreated(c) => self.on_session_created(c)?,
            BrainEvent::Label(l) => {
                if matches!(l.label.as_str(), "Paused" | "Listening") {
                    // The task ended. As on macOS, what is left never runs and
                    // nothing stays held; the brain forgets its holds here too.
                    self.queue.clear();
                    self.wake = None;
                    self.release_input();
                }
                self.labels.push(l.label.clone());
            }
            BrainEvent::Say(s) => self.said.push(s.text.clone()),
            BrainEvent::Error(e) => self.log.push(format!("brain error {}: {}", e.code, e.message)),
            BrainEvent::Commands(c) => {
                self.queue.extend(c.cmds.iter().cloned());
                self.run_queue()?;
            }
            BrainEvent::ConfirmRequest(r) => {
                match self.cfg.confirm {
                    ConfirmPolicy::Ask => {
                        if let Some(old) = self.confirm.take() {
                            // Never leave a previous request unanswered.
                            let _ = self.reply_confirmed(&old.confirm_id, false);
                        }
                        if self.stopped {
                            let _ = self.reply_confirmed(&r.confirm_id, false);
                            self.log.push(format!("confirm {:?}: false (stopped)", r.summary));
                        } else {
                            let t = self.now();
                            self.confirm = Some(PendingConfirm {
                                confirm_id: r.confirm_id.clone(),
                                cmd_id: r.cmd_id.clone(),
                                summary: r.summary.clone(),
                                countdown_s: r.countdown_s,
                                received_at: t,
                                remaining: r.countdown_s,
                            });
                        }
                    }
                    policy => {
                        let approved = policy == ConfirmPolicy::Approve && !self.stopped;
                        self.log.push(format!("confirm {:?}: {}", r.summary, approved));
                        self.reply_confirmed(&r.confirm_id, approved)?;
                    }
                }
            }
            BrainEvent::AxQuery(q) => {
                // Only the bound target's elements; without one, nothing (no other app is read).
                let (elements, frame) = match (self.binding(), self.frames.back().map(|(_, m)| *m)) {
                    (Some(target), Some(m)) => {
                        let tree = self.b.ax.tree(target, m.region, m.frame)?;
                        (privacy::element_table(&tree, target, m.frame).0, Some(m.frame))
                    }
                    _ => (Vec::new(), None),
                };
                let app = match &self.cfg.scope {
                    CaptureScope::Private { name, .. } => Some(name.clone()),
                    CaptureScope::FullScreen { .. } => None,
                };
                self.send(
                    ev::AX_RESULT,
                    &AxResult {
                        query_id: q.query_id.clone(),
                        app,
                        elements,
                        frame,
                    },
                )?;
            }
            BrainEvent::InkDraw(i) => {
                self.ink_draw(i.clone());
            }
            BrainEvent::SafetyStarted(s) => {
                // A gate preview: the line will act at `target` (frame pixels).
                if let Some(t) = &s.target
                    && let Some((_, m)) = s
                        .frame_seq
                        .and_then(|seq| self.frames.iter().find(|(s, _)| *s == seq))
                        .or_else(|| self.frames.back())
                        .copied()
                    && let Ok((gx, gy)) = m.to_global(t.x as i64, t.y as i64)
                {
                    self.overlay.push(OverlayEvent {
                        mark: OverlayMark::Preview { x: gx, y: gy },
                        ttl_ms: None,
                    });
                }
            }
            BrainEvent::SafetyFinished(s) => {
                // Withdrawn (never sent after all) or decided: the preview ends.
                if s.withdrawn == Some(true) || s.outcome.is_some() {
                    self.overlay.push(OverlayEvent {
                        mark: OverlayMark::PreviewCancel,
                        ttl_ms: None,
                    });
                }
            }
            BrainEvent::TaskUpdated(t) => {
                let id = match &t.task_id {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                // A new task (active) records whether the user started it. A
                // replay (`task.activate`) and a model-added task never offer
                // a routine; the brain only sends a candidate for user tasks.
                if t.state == "active" {
                    let mine = self.next_request_is_user;
                    self.next_request_is_user = false;
                    if mine {
                        self.user_task_ids.push(id.clone());
                        if self.user_task_ids.len() > 64 {
                            self.user_task_ids.remove(0);
                        }
                    }
                    self.current_task = Some((id, mine));
                    self.candidate = None;
                } else if t.state == "done" {
                    let private = matches!(self.cfg.scope, CaptureScope::Private { .. });
                    let user_task = self
                        .current_task
                        .as_ref()
                        .is_some_and(|(cid, mine)| *cid == id && *mine)
                        || self.user_task_ids.contains(&id);
                    if self.cfg.routines
                        && self.routines_advertised
                        && private
                        && user_task
                        && self.cfg.mode != Mode::Guide
                        && let Some(plan) = &t.routine
                        && crate::routines::validate_plan(plan).is_ok()
                    {
                        self.candidate = Some(plan.clone());
                    } else {
                        self.candidate = None;
                    }
                } else {
                    self.candidate = None;
                }
            }
            BrainEvent::ClockReport(_)
            | BrainEvent::LiveState(_)
            | BrainEvent::LiveTranscript(_)
            | BrainEvent::LiveActivity(_)
            | BrainEvent::Other(_) => {}
        }
        Ok(())
    }

    /// `ink.draw` from the brain: an inspect frame or a Live marker, drawn
    /// on the overlay for `ttl_ms` (never posted as input).
    fn ink_draw(&mut self, i: crate::protocol::brain::InkDraw) {
        use crate::protocol::brain::InkShape;
        let Some((_, m)) = self.frames.back().copied() else {
            return;
        };
        let num = |k: &str| i.params.get(k).and_then(serde_json::Value::as_f64);
        let ttl = Some(i.ttl_ms.unwrap_or(1200));
        let mark = match i.shape {
            InkShape::Clear => Some(OverlayMark::Clear),
            InkShape::Circle => match (num("x"), num("y")) {
                (Some(x), Some(y)) => {
                    let r = num("r").unwrap_or(10.0);
                    let (gx, gy) = m.to_global(x as i64, y as i64).unwrap_or((0.0, 0.0));
                    let (sx, sy) = m.scale();
                    Some(OverlayMark::Circle {
                        x: gx,
                        y: gy,
                        r: r * (sx + sy) / 2.0,
                        label: None,
                    })
                }
                _ => None,
            },
            InkShape::Rect => match (num("x"), num("y")) {
                (Some(x), Some(y)) => {
                    let (w, h) = (num("w").unwrap_or(20.0), num("h").unwrap_or(20.0));
                    let (gx, gy) = m.edge_to_global(x, y);
                    let (sx, sy) = m.scale();
                    Some(OverlayMark::Box {
                        rect: [gx, gy, w * sx, h * sy],
                        label: None,
                    })
                }
                _ => None,
            },
            InkShape::Arrow | InkShape::Line => match (num("x1"), num("y1"), num("x2"), num("y2")) {
                (Some(x1), Some(y1), Some(x2), Some(y2)) => {
                    match (m.to_global(x1 as i64, y1 as i64), m.to_global(x2 as i64, y2 as i64)) {
                        (Ok((gx1, gy1)), Ok((gx2, gy2))) => Some(OverlayMark::Arrow {
                            x1: gx1,
                            y1: gy1,
                            x2: gx2,
                            y2: gy2,
                            label: None,
                        }),
                        _ => None,
                    }
                }
                _ => None,
            },
            InkShape::Text => match (num("x"), num("y")) {
                (Some(x), Some(y)) => {
                    let text = i
                        .params
                        .get("text")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let (gx, gy) = m.to_global(x as i64, y as i64).unwrap_or((0.0, 0.0));
                    Some(OverlayMark::Text { x: gx, y: gy, text })
                }
                _ => None,
            },
        };
        if let Some(mark) = mark {
            self.overlay.push(OverlayEvent { mark, ttl_ms: ttl });
        }
    }

    /// Run queued commands up to a `wait` that is not over, and send their
    /// results. It never sleeps: frames, queries and stop go on meanwhile.
    fn run_queue(&mut self) -> Result<(), String> {
        while let Some(c) = self.queue.front().cloned() {
            // The user moves first: a takeover or Esc twice since the last
            // command NACKs the rest, which then never run.
            if self.poll_user()? != Decision::Ignore {
                break;
            }
            if let Ok(Line::Wait { ms }) = lines::parse(&c.line)
                && !self.stopped
            {
                let now = Instant::now();
                if now < *self.wake.get_or_insert(now + Duration::from_millis(ms)) {
                    break;
                }
                self.wake = None;
            }
            let result = self.execute(&c);
            self.finished.push(result);
            self.queue.pop_front();
        }
        self.send_results()
    }

    fn send_results(&mut self) -> Result<(), String> {
        if self.finished.is_empty() {
            return Ok(());
        }
        let results = std::mem::take(&mut self.finished);
        self.results.extend(results.iter().cloned());
        self.send(ev::COMMAND_RESULTS, &CommandResults { results })
    }

    fn execute(&mut self, c: &WireCommand) -> CommandResult {
        let outcome = self.run(c);
        let at = self.now();
        let (result, via) = match outcome {
            Ok(observed) => {
                let via = observed.get("via").and_then(|v| v.as_str()).map(str::to_string);
                (
                    CommandResult {
                        cmd_id: c.cmd_id.clone(),
                        ok: true,
                        at,
                        error: None,
                        observed: Some(observed),
                    },
                    via,
                )
            }
            Err(error) => (
                CommandResult {
                    cmd_id: c.cmd_id.clone(),
                    ok: false,
                    at,
                    error: Some(error),
                    observed: None,
                },
                None,
            ),
        };
        self.done_lines.push(DoneLine {
            cmd_id: c.cmd_id.clone(),
            line: c.line.clone(),
            ok: result.ok,
            error: result.error.clone(),
            via,
        });
        result
    }

    fn run(&mut self, c: &WireCommand) -> Result<Value, String> {
        if self.stopped {
            return Err("bad_command: stopped by the user".into());
        }
        if let Some(verb) = crate::draw::draw_verb(&c.line) {
            if self.cfg.draw {
                return self.run_draw(c, &verb);
            }
            // No draw capability: only the v1 overlay lines go out
            // (`circle X Y R`, `arrow X1 Y1 X2 Y2`, `highlight X Y W H`,
            // `clear`), with no label, option or element.
            if verb != "clear" {
                let legacy = crate::draw::try_parse_draw(&c.line, None, None, None)
                    .map(|s| {
                        matches!(
                            s.shape,
                            crate::draw::DrawShape::Circle
                                | crate::draw::DrawShape::Arrow
                                | crate::draw::DrawShape::Highlight
                        ) && s.text.is_none()
                            && s.id.is_none()
                            && s.color.is_none()
                            && s.icon.is_none()
                            && s.width.is_none()
                            && s.speed.is_none()
                            && !s.straight
                            && !s.keep
                            && s.element.is_none()
                    })
                    .unwrap_or(false);
                if !legacy {
                    return Err(
                        "bad_command: this client cannot draw that; send point, circle, arrow or highlight".into(),
                    );
                }
            }
        }
        let line = lines::parse(&c.line).map_err(|e| format!("bad_command: {e}"))?;
        if line.is_show() {
            return self.run_show(c, &line);
        }
        if !line.posts_input() {
            return Ok(json!({ "via": "noop" }));
        }
        let target = self.binding();
        safety::check_mode(self.cfg.mode, c.mode, self.cfg.drive_consent, target.is_some())?;
        if line.is_element() {
            return self.run_element(c, &line);
        }
        if matches!(&line, Line::Release { key } if key == "all") {
            if self.cfg.mode == Mode::DryRun {
                return Ok(json!({ "via": "dry-run", "planned": ["release all"] }));
            }
            // The brain's own `release all` ends a drag where the pointer is.
            let released = self.release(false);
            return Ok(json!({ "via": "hid-events", "released": released }));
        }
        if let Line::Open { target } = &line {
            return self.open(target);
        }
        let seq = c.frame_seq.or(c.seq).ok_or("no_frame_mapping")?;
        let mapping = self
            .frames
            .iter()
            .find(|(s, _)| *s == seq)
            .map(|(_, m)| *m)
            .ok_or("no_frame_mapping")?;
        let events = plan::plan(&line, &mapping)?;
        if self.cfg.mode == Mode::DryRun {
            let planned: Vec<String> = events.iter().map(ToString::to_string).collect();
            return Ok(json!({ "via": "dry-run", "planned": planned }));
        }
        match self.b.input.post(&events, self.cfg.mode, target) {
            Ok(via) => Ok(json!({ "via": via })),
            Err(e) => {
                // Part of the events may have gone out: let go of anything
                // the agent still holds before reporting the failure.
                let released = self.release_input();
                if !released.is_empty() {
                    self.log.push(format!("released after a failed post: {released:?}"));
                }
                if self.cfg.platform.as_deref() == Some("windows")
                    && self.cfg.mode == Mode::Background
                    && e == "off_target_window"
                    && let Some(hint) = refusal_hint(&events)
                {
                    self.refusals.push(InputRefusal {
                        cmd_id: c.cmd_id.clone(),
                        hint,
                    });
                }
                Err(e)
            }
        }
    }

    /// Overlay lines: `point`, `circle`, `arrow`, `highlight`, `clear`.
    /// Never post input; they only become [`OverlayEvent`]s for a UI.
    fn run_show(&mut self, c: &WireCommand, line: &Line) -> Result<Value, String> {
        let mapping = |seq: Option<u32>, frames: &VecDeque<(u32, Mapping)>| -> Result<Mapping, String> {
            let seq = seq.ok_or("no_frame_mapping")?;
            frames
                .iter()
                .find(|(s, _)| *s == seq)
                .map(|(_, m)| *m)
                .ok_or_else(|| "no_frame_mapping".to_string())
        };
        let push = |overlay: &mut Vec<OverlayEvent>, mark| {
            overlay.push(OverlayEvent { mark, ttl_ms: None });
        };
        if matches!(line, Line::ShowClear) {
            push(&mut self.overlay, OverlayMark::Clear);
            return Ok(json!({ "via": "overlay" }));
        }
        if let Line::ShowPointElement { n, label } = line {
            let r = c.element.as_ref().ok_or("bad_command: element line without a table")?;
            if *n != r.n {
                return Err("bad_command: element id differs from the table reference".into());
            }
            let (_, table) = self.tables.iter().find(|(t, _)| *t == r.table).ok_or("stale_target")?;
            let el = table.iter().find(|e| e.n == Some(*n)).cloned().ok_or("stale_target")?;
            let m = mapping(c.frame_seq.or(c.seq), &self.frames)?;
            let (sx, sy) = m.scale();
            let (x1, y1) = m.edge_to_global(el.x as f64, el.y as f64);
            let area = [x1, y1, el.w as f64 * sx, el.h as f64 * sy];
            let cx = x1 + area[2] / 2.0;
            let cy = y1 + area[3] / 2.0;
            push(
                &mut self.overlay,
                OverlayMark::Point {
                    x: cx,
                    y: cy,
                    label: label.clone(),
                    area: Some(area),
                },
            );
            return Ok(json!({ "via": "overlay" }));
        }
        let m = mapping(c.frame_seq.or(c.seq), &self.frames)?;
        let mark = match line {
            Line::ShowPoint { x, y, label } => {
                let (gx, gy) = m.to_global(*x, *y)?;
                OverlayMark::Point {
                    x: gx,
                    y: gy,
                    label: label.clone(),
                    area: None,
                }
            }
            Line::ShowCircle { x, y, r, label } => {
                let (gx, gy) = m.to_global(*x, *y)?;
                let (sx, sy) = m.scale();
                OverlayMark::Circle {
                    x: gx,
                    y: gy,
                    r: (*r as f64) * (sx + sy) / 2.0,
                    label: label.clone(),
                }
            }
            Line::ShowArrow { x1, y1, x2, y2, label } => {
                let (gx1, gy1) = m.to_global(*x1, *y1)?;
                let (gx2, gy2) = m.to_global(*x2, *y2)?;
                OverlayMark::Arrow {
                    x1: gx1,
                    y1: gy1,
                    x2: gx2,
                    y2: gy2,
                    label: label.clone(),
                }
            }
            Line::ShowHighlight { x, y, w, h, label } => {
                let (gx, gy) = m.edge_to_global(*x as f64, *y as f64);
                let (sx, sy) = m.scale();
                OverlayMark::Box {
                    rect: [gx, gy, *w as f64 * sx, *h as f64 * sy],
                    label: label.clone(),
                }
            }
            _ => return Ok(json!({ "via": "noop" })),
        };
        push(&mut self.overlay, mark);
        Ok(json!({ "via": "overlay" }))
    }

    /// A drawing line (`draw` capability). Places it, checks the user's
    /// drawing pause and password fields, adds it to the board, then shows
    /// it on the overlay (`OverlayMark::Draw`). Never posts input; a refusal
    /// is an ordinary error (`draw_paused`, `draw_secure_field`,
    /// `draw_limit`, `no_frame_mapping`) and the run goes on.
    fn run_draw(&mut self, c: &WireCommand, verb: &str) -> Result<Value, String> {
        if verb == "clear" {
            self.draw.clear();
            self.overlay.push(OverlayEvent {
                mark: OverlayMark::Clear,
                ttl_ms: None,
            });
            return Ok(json!({ "via": "overlay" }));
        }
        let mapping = c
            .frame_seq
            .or(c.seq)
            .and_then(|seq| self.frames.iter().find(|(s, _)| *s == seq))
            .or_else(|| self.frames.back())
            .map(|(_, m)| *m);
        // Element lines: resolve #N in the table the brain named (the same
        // table the wire command references), as acting element lines do.
        let mut spec_table = None;
        if let Some(r) = &c.element {
            let (_, table) = self.tables.iter().find(|(t, _)| *t == r.table).ok_or("stale_target")?;
            let el = table.iter().find(|e| e.n == Some(r.n)).cloned().ok_or("stale_target")?;
            let items = std::collections::BTreeMap::from([(
                r.n as i64,
                json!({
                    "role": el.role,
                    "title": el.title,
                    "label": el.label,
                    "x": el.x,
                    "y": el.y,
                    "w": el.w,
                    "h": el.h,
                }),
            )]);
            spec_table = Some(freefall_lines::commands::Elements {
                table: json!(r.table),
                items,
            });
        }
        let bounds = mapping.map(|m| [m.frame[0] as i64, m.frame[1] as i64]);
        let spec =
            crate::draw::try_parse_draw(&c.line, bounds.map(|b| b[0]), bounds.map(|b| b[1]), spec_table.as_ref())
                .map_err(|e| format!("bad_command: {e}"))?;
        // `erase`: by name (`@id`) or every drawing touching a rect.
        if spec.shape == crate::draw::DrawShape::Erase {
            if let Some(name) = spec.id.clone() {
                self.draw.erase(&name);
                self.overlay.push(OverlayEvent {
                    mark: OverlayMark::Erase { id: name },
                    ttl_ms: None,
                });
            } else if let Some(m) = mapping
                && spec.nums.len() == 4
            {
                let (gx, gy) = m.edge_to_global(spec.nums[0] as f64, spec.nums[1] as f64);
                let (sx, sy) = m.scale();
                let rect = [gx, gy, spec.nums[2] as f64 * sx, spec.nums[3] as f64 * sy];
                self.draw.erase_touching(rect);
                self.overlay.push(OverlayEvent {
                    mark: OverlayMark::EraseTouching { rect },
                    ttl_ms: None,
                });
            } else {
                return Err("draw_bad_command: erase needs @id or X Y W H".into());
            }
            return Ok(json!({ "via": "overlay" }));
        }
        if self.cfg.draw_paused {
            return Err("draw_paused: the user turned drawing off".into());
        }
        // Where the drawing lands. A free answer card (`answer "..."`) lands
        // on the display holding the pointer, top-right.
        let free_answer =
            spec.shape == crate::draw::DrawShape::Answer && spec.nums.is_empty() && spec.element.is_none();
        let element_global = spec.element_rect.and_then(|r| {
            mapping.map(|m| {
                let (x, y) = m.edge_to_global(r[0], r[1]);
                let (sx, sy) = m.scale();
                [x, y, r[2] * sx, r[3] * sy]
            })
        });
        let mut placed = crate::draw::place_spec(&spec, mapping.as_ref());
        if free_answer {
            let p = self.last_pointer;
            placed = Some(crate::draw::DrawPlacement {
                rect: [p.0, p.1, 0.0, 0.0],
                points: Vec::new(),
                anchor: p,
            });
        }
        let Some(mut place) = placed else {
            return Err("no_frame_mapping".into());
        };
        let is_card = matches!(
            spec.shape,
            crate::draw::DrawShape::Card | crate::draw::DrawShape::Answer
        );
        if is_card {
            let guess = if free_answer {
                self.last_pointer
            } else if let Some(r) = element_global {
                (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
            } else {
                place.anchor
            };
            let ds: Vec<[f64; 4]> = self
                .displays
                .iter()
                .map(|d| [d.origin[0], d.origin[1], d.width_pt, d.height_pt])
                .collect();
            let bounds = crate::draw::display_bounds_for(guess, &ds, mapping.map(|m| m.region).unwrap_or([0.0; 4]));
            place = crate::draw::place_card_spec(place, &spec, bounds, free_answer);
        }
        // Never draw over a password field: only the bound target's secure
        // field frames are read (never their values), and only in Private
        // mode (full-screen sessions read no accessibility tree).
        if !free_answer
            && let Some(target) = self.binding()
            && let Some(m) = mapping
            && let Ok(tree) = self.b.ax.tree(target, m.region, m.frame)
        {
            let (sx, sy) = m.scale();
            let fields: Vec<[f64; 4]> = privacy::secure_field_rects(&tree, target)
                .into_iter()
                .map(|r| {
                    let (x, y) = m.edge_to_global(r[0], r[1]);
                    [x, y, r[2] * sx, r[3] * sy]
                })
                .collect();
            if crate::draw::covers_secure_field(&place, spec.shape, &fields) {
                return Err("draw_secure_field: never drawn over a password field".into());
            }
        }
        let now = self.now();
        let draw_time = if spec.shape.is_ink() || spec.shape == crate::draw::DrawShape::Stroke {
            crate::draw::polyline_duration(&place.points, crate::draw::ink_speed(&spec))
        } else {
            0.45
        };
        let item = crate::draw::DrawItem::new(
            spec.id.clone().unwrap_or_default(),
            spec.clone(),
            place.clone(),
            now,
            crate::draw::LIFE_SECONDS,
            draw_time,
        );
        let id = item.id.clone();
        self.draw.add(item)?;
        self.overlay.push(OverlayEvent {
            mark: OverlayMark::Draw {
                id,
                spec: Box::new(spec),
                place: Box::new(place),
                draw_time,
            },
            ttl_ms: None,
        });
        Ok(json!({ "via": "overlay" }))
    }

    /// A click on a drawing (its outline, label, badge or card) dismisses it
    /// and the brain hears `draw.event dismissed` (`by_user`), as on macOS.
    pub fn dismiss_drawing(&mut self, id: &str, by_user: bool) -> Option<crate::draw::DrawItem> {
        let gone = self.draw.dismiss(id)?;
        let names: Vec<String> = gone.name().map(|n| vec![n.to_string()]).unwrap_or_default();
        let _ = self.send_draw_event(crate::protocol::brain::DrawKind::Dismissed, names, by_user);
        self.overlay.push(OverlayEvent {
            mark: OverlayMark::Erase { id: gone.id.clone() },
            ttl_ms: None,
        });
        Some(gone)
    }

    /// Clear every drawing. `by_user` (one Esc, a menu): the brain hears
    /// `draw.event cleared`; the model's own `clear` line is quiet.
    pub fn clear_drawings(&mut self, by_user: bool) -> usize {
        let (n, names) = self.draw.clear();
        if by_user && n > 0 {
            let _ = self.send_draw_event(crate::protocol::brain::DrawKind::Cleared, names, true);
        }
        n
    }

    /// Turn drawing off (Settings) or back on: without it draw lines are
    /// refused with `draw_paused`; turning it off clears what is on screen
    /// and the brain hears `paused`/`resumed`.
    pub fn set_drawing_paused(&mut self, on: bool) -> Result<(), String> {
        if on == self.cfg.draw_paused {
            return Ok(());
        }
        self.cfg.draw_paused = on;
        if on {
            self.draw.clear();
        }
        self.send_draw_event(
            if on {
                crate::protocol::brain::DrawKind::Paused
            } else {
                crate::protocol::brain::DrawKind::Resumed
            },
            Vec::new(),
            true,
        )
    }

    /// Drop drawings that finished fading (called once a frame by a UI).
    pub fn expire_drawings(&mut self) {
        let t = self.now();
        self.draw.expire(t);
    }

    /// Tell the brain something happened to the drawings (`draw.event`):
    /// the user cleared or dismissed them, or turned drawing off/on.
    pub fn send_draw_event(
        &mut self,
        kind: crate::protocol::brain::DrawKind,
        ids: Vec<String>,
        by_user: bool,
    ) -> Result<(), String> {
        use crate::protocol::brain::{DrawBy, DrawEvent};
        self.send(
            ev::DRAW_EVENT,
            &DrawEvent {
                kind,
                ids: (!ids.is_empty()).then_some(ids),
                by: Some(if by_user { DrawBy::User } else { DrawBy::Client }),
            },
        )
    }

    /// Let go of every key and button the agent holds (drive mode), as a stop
    /// does: a held mouse button goes back to where it went down first.
    /// Returns the names released; a failure is logged, never fatal.
    pub fn release_input(&mut self) -> Vec<String> {
        self.release(true)
    }

    fn release(&mut self, back: bool) -> Vec<String> {
        if self.cfg.mode.posts_nothing() {
            return Vec::new();
        }
        let res = if back {
            self.b.input.let_go()
        } else {
            self.b.input.release_all()
        };
        match res {
            Ok(names) => names,
            Err(e) => {
                self.log.push(format!("release failed: {e}"));
                Vec::new()
            }
        }
    }

    /// The OS user-input monitor, polled between brain messages and before
    /// every command.
    pub fn set_user_monitor(&mut self, monitor: UserMonitor) {
        self.monitor = Some(monitor);
    }

    /// Feed everything the user did since the last poll to the session.
    /// Returns the strongest decision (KillAll over Interrupt over Ignore).
    pub fn poll_user(&mut self) -> Result<Decision, String> {
        let events = match self.monitor.as_mut() {
            Some(m) => m(),
            None => return Ok(Decision::Ignore),
        };
        let mut strongest = Decision::Ignore;
        for e in events {
            match self.on_user_event(e)? {
                Decision::KillAll => strongest = Decision::KillAll,
                Decision::Interrupt if strongest == Decision::Ignore => strongest = Decision::Interrupt,
                _ => {}
            }
        }
        Ok(strongest)
    }

    /// `open "name"`: no input events. A session with a target app opens only
    /// that app (`Notepad` is `notepad.exe`). Dry-run plans it; the clients
    /// have no launcher yet, so acting says so instead of acknowledging it.
    fn open(&self, name: &str) -> Result<Value, String> {
        let app = |s: &str| s.trim().to_lowercase().trim_end_matches(".exe").to_string();
        if let CaptureScope::Private { name: target, .. } = &self.cfg.scope
            && app(name) != app(target)
        {
            return Err("off_target_app".into());
        }
        if self.cfg.mode == Mode::DryRun {
            return Ok(json!({ "via": "dry-run", "planned": ["open"] }));
        }
        Err("bad_command: this client cannot open apps or folders yet".into())
    }

    fn run_element(&mut self, c: &WireCommand, line: &Line) -> Result<Value, String> {
        let target = self.binding().ok_or("no_target_app")?;
        let r = c.element.as_ref().ok_or("bad_command: element line without a table")?;
        let n = match line {
            Line::PressElement { n } | Line::TypeElement { n, .. } | Line::FocusElement { n } => *n,
            _ => unreachable!(),
        };
        if n != r.n {
            return Err("bad_command: element id differs from the table reference".into());
        }
        let (_, table) = self.tables.iter().find(|(t, _)| *t == r.table).ok_or("stale_target")?;
        let el = table.iter().find(|e| e.n == Some(n)).cloned().ok_or("stale_target")?;
        // Re-read: the element must still be there with the same role, name and frame.
        let m = self.frames.back().map(|(_, m)| *m).ok_or("no_frame_mapping")?;
        let tree = self.b.ax.tree(target, m.region, m.frame)?;
        let (now, _) = privacy::element_table(&tree, target, m.frame);
        let same = |e: &AxElement| {
            e.role == el.role
                && (
                    e.title.as_ref(),
                    e.label.as_ref(),
                    e.placeholder.as_ref(),
                    e.id.as_ref(),
                ) == (
                    el.title.as_ref(),
                    el.label.as_ref(),
                    el.placeholder.as_ref(),
                    el.id.as_ref(),
                )
                && (e.x - el.x).abs() <= 1
                && (e.y - el.y).abs() <= 1
                && (e.w - el.w).abs() <= 1
                && (e.h - el.h).abs() <= 1
        };
        let current = now.into_iter().find(same).ok_or("stale_target")?;
        let action = match line {
            Line::PressElement { .. } => AxAction::Press,
            Line::FocusElement { .. } => AxAction::Focus,
            Line::TypeElement { text, .. } => AxAction::Insert(text.clone()),
            _ => unreachable!(),
        };
        if current.enabled == Some(false) && action != AxAction::Focus {
            return Err("element_disabled".into());
        }
        // Background mode must not steal foreground focus (#747): a Focus
        // action (or Press on a text field, which focuses) is refused
        // recoverably so the planner can use coordinates or ask for Drive.
        // Dry-run above already planned it without posting anything.
        if self.cfg.mode == Mode::Background
            && (matches!(action, AxAction::Focus)
                || (matches!(action, AxAction::Press)
                    && matches!(current.role.as_str(), "field" | "combobox" | "document")))
        {
            return Err(
                "background_focus: focusing would steal the foreground in Background mode; use coordinates or Drive mode"
                    .into(),
            );
        }
        let read_back = json!({ "role": current.role, "title": current.title, "label": current.label });
        if self.cfg.mode == Mode::DryRun {
            let verb = match action {
                AxAction::Press => "press",
                AxAction::Focus => "focus",
                AxAction::Insert(_) => "insert",
            };
            return Ok(json!({ "via": "dry-run", "planned": [format!("ax {verb} #{n}")], "element": read_back }));
        }
        let via = self.b.ax.act(target, &current, &action)?;
        Ok(json!({ "via": via, "element": read_back }))
    }

    /// Feed one user input event from the OS monitor. Esc twice stops the
    /// session for good; other user input NACKs what is in flight.
    ///
    /// Takeover follows the macOS client: it applies while commands are in
    /// flight or the agent holds a key or button, and not in background or
    /// guide mode (the user keeps working elsewhere there). Esc twice applies
    /// in every mode. Both let go of whatever the agent holds.
    pub fn on_user_event(&mut self, e: UserEvent) -> Result<Decision, String> {
        // One Esc clears every drawing, and the brain hears `draw.event
        // cleared`; Esc twice still stops everything (the arbiter below).
        if self.cfg.draw
            && e.tag != safety::EVENT_TAG
            && matches!(e.kind, UserEventKind::KeyDown { escape: true })
            && !self.draw.items.is_empty()
        {
            self.clear_drawings(true);
            self.overlay.push(OverlayEvent {
                mark: OverlayMark::Clear,
                ttl_ms: None,
            });
        }
        let interrupts = !matches!(self.cfg.mode, Mode::Background | Mode::Guide);
        let busy = interrupts && (!self.queue.is_empty() || !self.b.input.held().is_empty());
        let d = self.arbiter.observe(e, busy);
        let scope = match d {
            Decision::Ignore => return Ok(d),
            Decision::Interrupt => NackScope::UserInput,
            Decision::KillAll => {
                self.stopped = true;
                NackScope::Escape
            }
        };
        let released = self.release_input();
        self.wake = None;
        let cmd_ids: Vec<String> = self.queue.drain(..).map(|c| c.cmd_id).collect();
        let at = self.now();
        self.finished.extend(cmd_ids.iter().map(|id| CommandResult {
            cmd_id: id.clone(),
            ok: false,
            at,
            error: Some("bad_command: interrupted by the user".into()),
            observed: None,
        }));
        let nack = InputNack {
            scope,
            cmd_ids,
            released,
        };
        self.send(ev::INPUT_NACK, &nack)?;
        self.send_results()?;
        Ok(d)
    }

    /// `client.state` with the pointer and held keys. `frontmost` is the
    /// frontmost app instance; only the target's name is ever sent.
    pub fn send_state(
        &mut self,
        held: Vec<String>,
        pointer: Point,
        frontmost: Option<TargetBinding>,
    ) -> Result<(), String> {
        self.last_pointer = (pointer.x, pointer.y);
        let state = ClientState {
            held,
            frontmost_app: privacy::frontmost_for_wire(frontmost, &self.cfg.scope),
            pointer,
            drive_consent: (self.cfg.mode == Mode::Drive).then_some(self.cfg.drive_consent),
        };
        self.send(ev::CLIENT_STATE, &state)
    }

    /// The CLI prints these once at exit, after releasing input.
    pub fn refusal_hints(&self) -> impl Iterator<Item = String> + '_ {
        self.refusals.iter().map(|r| format!("{}: {}", r.cmd_id, r.hint))
    }
}

/// Exit, an error or a panic: never leave a key or button down.
impl<T: Transport> Drop for Client<T> {
    fn drop(&mut self) {
        let _ = self.release_input();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_hint_needs_one_unambiguous_input_family() {
        use crate::lines::parse;
        use crate::plan::plan;
        let m = Mapping {
            region: [0.0, 0.0, 10.0, 10.0],
            frame: [10, 10],
        };
        let planned = |l: &str| plan(&parse(l).unwrap(), &m).unwrap();
        assert_eq!(refusal_hint(&planned("click 1 1")), Some(POINTER_REFUSAL_HINT));
        assert_eq!(refusal_hint(&planned(r#"type "x""#)), Some(KEYBOARD_REFUSAL_HINT));
        assert_eq!(refusal_hint(&planned("press a")), Some(KEYBOARD_REFUSAL_HINT));
        assert_eq!(refusal_hint(&planned("wait 10")), None, "sleeps only");
        assert_eq!(refusal_hint(&[]), None, "nothing to post");
        let mixed = [planned("click 1 1"), planned("press a")].concat();
        assert_eq!(refusal_hint(&mixed), None, "both families: no guess");
    }
}
