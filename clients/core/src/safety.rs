//! Client-side safety: Esc twice stops everything, user input interrupts the
//! agent, the session mode gates every command, and confirmations default to
//! deny. Mirrors `KillSwitch` and `InputArbiter` in the Swift client.

use crate::protocol::Mode;

/// Tag put on every input event the agent posts, so the monitor can tell agent
/// input from the user's. Same value as the Python core and the Swift client.
pub const EVENT_TAG: i64 = 0x05C7_D1FE;

#[derive(Debug, Clone, Default)]
pub struct KillSwitch {
    window_s: f64,
    last_escape: Option<f64>,
    reason: Option<String>,
}

impl KillSwitch {
    pub fn new() -> Self {
        KillSwitch {
            window_s: 1.0,
            last_escape: None,
            reason: None,
        }
    }
    pub fn stopped(&self) -> bool {
        self.reason.is_some()
    }
    pub fn reason(&self) -> Option<&str> {
        self.reason.as_deref()
    }
    /// Returns true when this Esc is the second within the window.
    pub fn on_escape(&mut self, t: f64) -> bool {
        if let Some(last) = self.last_escape
            && t - last >= 0.0
            && t - last <= self.window_s
        {
            self.trigger("Esc pressed twice");
            self.last_escape = None;
            return true;
        }
        self.last_escape = Some(t);
        false
    }
    pub fn trigger(&mut self, why: &str) {
        if self.reason.is_none() {
            self.reason = Some(why.to_string());
        }
    }
    pub fn reset(&mut self) {
        self.reason = None;
        self.last_escape = None;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserEventKind {
    KeyDown { escape: bool },
    KeyUp,
    MouseDown,
    MouseUp,
    MouseMove,
    Scroll,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UserEvent {
    pub kind: UserEventKind,
    /// The tag the OS reports for the event (`EVENT_TAG` for agent input).
    pub tag: i64,
    pub t: f64,
    /// Pointer location (global points) for mouse events, when known.
    pub x: Option<f64>,
    pub y: Option<f64>,
}

impl UserEvent {
    /// A key or button event without a pointer location.
    pub fn at(kind: UserEventKind, tag: i64, t: f64) -> UserEvent {
        UserEvent {
            kind,
            tag,
            t,
            x: None,
            y: None,
        }
    }
}

/// How easily a pointer move counts as the user taking over, ported from the
/// macOS app's `PointerTolerance`: Sensitive (2 moves), Standard (3 moves in
/// 0.25 s) and Assistive (3 moves in 0.5 s covering 48 points, for gamepad,
/// head and other pointers that drift). Applies in Drive and Dry-run;
/// Background always keeps Standard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PointerTolerance {
    Sensitive,
    #[default]
    Standard,
    Assistive,
}

impl PointerTolerance {
    pub fn parse(s: &str) -> Option<PointerTolerance> {
        match s.trim().to_ascii_lowercase().as_str() {
            "sensitive" => Some(PointerTolerance::Sensitive),
            "standard" => Some(PointerTolerance::Standard),
            "assistive" => Some(PointerTolerance::Assistive),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            PointerTolerance::Sensitive => "sensitive",
            PointerTolerance::Standard => "standard",
            PointerTolerance::Assistive => "assistive",
        }
    }
    pub fn title(self) -> &'static str {
        match self {
            PointerTolerance::Sensitive => "Sensitive",
            PointerTolerance::Standard => "Standard",
            PointerTolerance::Assistive => "Assistive",
        }
    }
    pub fn note(self) -> &'static str {
        match self {
            PointerTolerance::Sensitive => "The smallest pointer move stops a task.",
            PointerTolerance::Standard => "A short pointer move stops a task.",
            PointerTolerance::Assistive => {
                "For gamepad, head and other assistive pointers: drift is ignored, a deliberate move still stops a task."
            }
        }
    }
    /// The tolerance takeover detection uses in `mode`: the chosen one in
    /// Drive and Dry-run, Standard in Background (as the macOS app's
    /// `effective(for:)`).
    pub fn effective(self, mode: DetectMode) -> PointerTolerance {
        if mode == DetectMode::Background {
            PointerTolerance::Standard
        } else {
            self
        }
    }
    pub fn move_threshold(self) -> usize {
        if self == PointerTolerance::Sensitive { 2 } else { 3 }
    }
    pub fn move_window(self) -> f64 {
        if self == PointerTolerance::Assistive { 0.5 } else { 0.25 }
    }
    pub fn min_travel(self) -> f64 {
        if self == PointerTolerance::Assistive { 48.0 } else { 0.0 }
    }
}

/// The mode the arbitration rule sees (kept separate from the wire `Mode` so
/// `safety` stays independent of the protocol module).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetectMode {
    Background,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Ignore,
    /// The user took over: NACK pending commands, release held input.
    Interrupt,
    /// Esc twice: stop everything, end Live, release everything.
    KillAll,
}

#[derive(Debug, Clone, Default)]
pub struct InputArbiter {
    pub kill: KillSwitch,
    /// Motion events inside the window: when, and where (when known).
    moves: Vec<(f64, Option<f64>, Option<f64>)>,
    /// Takeover pointer tolerance (Sensitive / Standard / Assistive).
    pub tolerance: PointerTolerance,
}

impl InputArbiter {
    pub fn new() -> Self {
        InputArbiter {
            kill: KillSwitch::new(),
            moves: Vec::new(),
            tolerance: PointerTolerance::Standard,
        }
    }
    pub fn observe(&mut self, e: UserEvent, agent_busy: bool) -> Decision {
        if e.tag == EVENT_TAG {
            return Decision::Ignore;
        }
        if let UserEventKind::KeyDown { escape: true } = e.kind {
            if self.kill.on_escape(e.t) {
                return Decision::KillAll;
            }
            return if agent_busy {
                Decision::Interrupt
            } else {
                Decision::Ignore
            };
        }
        if !agent_busy {
            return Decision::Ignore;
        }
        match e.kind {
            UserEventKind::KeyDown { .. } | UserEventKind::MouseDown | UserEventKind::Scroll => Decision::Interrupt,
            UserEventKind::MouseMove => {
                let window = self.tolerance.move_window();
                self.moves.retain(|(t, _, _)| e.t - *t <= window);
                self.moves.push((e.t, e.x, e.y));
                if self.moves.len() < self.tolerance.move_threshold() {
                    return Decision::Ignore;
                }
                // Assistive: require a straight-line travel of `min_travel`
                // (48 points) from the oldest motion inside the window to the
                // newest, when both carry a location; without locations the
                // count alone decides.
                let min_travel = self.tolerance.min_travel();
                if min_travel > 0.0
                    && let (Some((_, Some(x0), Some(y0))), Some((_, Some(x1), Some(y1)))) =
                        (self.moves.first(), self.moves.last())
                    && ((x1 - x0).powi(2) + (y1 - y0).powi(2)).sqrt() < min_travel
                {
                    return Decision::Ignore;
                }
                Decision::Interrupt
            }
            UserEventKind::KeyUp | UserEventKind::MouseUp => Decision::Ignore,
        }
    }
}

/// What a client without UI answers to `confirm.request`. `Ask`: a client
/// with a UI decides (the session holds the request until `answer_confirm`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConfirmPolicy {
    #[default]
    Deny,
    Approve,
    Ask,
}

/// May a command with `cmd_mode` run in a session in `session_mode`?
/// Err is the `bad_command` reason sent back.
pub fn check_mode(session_mode: Mode, cmd_mode: Option<Mode>, drive_consent: bool, bound: bool) -> Result<(), String> {
    if let Some(m) = cmd_mode
        && m != session_mode
    {
        return Err(format!(
            "bad_command: mode {} in a {} session",
            m.as_str(),
            session_mode.as_str()
        ));
    }
    match session_mode {
        Mode::DryRun => Ok(()),
        // Defense in depth: the brain never sends acting lines in guide, and
        // the client refuses them anyway (like the Swift Executor).
        Mode::Guide => Err("bad_command: guide mode never acts".into()),
        Mode::Background if !bound => Err("no_target_app".into()),
        Mode::Background => Ok(()),
        Mode::Drive if !drive_consent => Err("bad_command: drive needs consent".into()),
        Mode::Drive => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(escape: bool, t: f64) -> UserEvent {
        UserEvent::at(UserEventKind::KeyDown { escape }, 0, t)
    }

    #[test]
    fn escape_twice_within_a_second_kills() {
        let mut a = InputArbiter::new();
        assert_eq!(a.observe(key(true, 0.0), false), Decision::Ignore);
        assert_eq!(a.observe(key(true, 1.5), false), Decision::Ignore); // too slow: starts again
        assert_eq!(a.observe(key(true, 2.2), true), Decision::KillAll);
        assert!(a.kill.stopped());
    }

    #[test]
    fn agent_input_is_ignored_and_user_input_interrupts() {
        let mut a = InputArbiter::new();
        let ours = UserEvent::at(UserEventKind::MouseDown, EVENT_TAG, 0.0);
        assert_eq!(a.observe(ours, true), Decision::Ignore);
        assert_eq!(
            a.observe(UserEvent::at(UserEventKind::MouseDown, 0, 0.1), true),
            Decision::Interrupt
        );
        assert_eq!(a.observe(key(false, 0.2), false), Decision::Ignore);
        let mv = |t| UserEvent::at(UserEventKind::MouseMove, 0, t);
        assert_eq!(a.observe(mv(1.0), true), Decision::Ignore);
        assert_eq!(a.observe(mv(1.1), true), Decision::Ignore);
        assert_eq!(a.observe(mv(1.2), true), Decision::Interrupt);
    }

    #[test]
    fn pointer_tolerance_changes_what_counts_as_takeover() {
        let mv = |t: f64, x: f64, y: f64| UserEvent {
            kind: UserEventKind::MouseMove,
            tag: 0,
            t,
            x: Some(x),
            y: Some(y),
        };
        // Sensitive: two moves stop it.
        let mut a = InputArbiter::new();
        a.tolerance = PointerTolerance::Sensitive;
        assert_eq!(a.observe(mv(0.0, 0.0, 0.0), true), Decision::Ignore);
        assert_eq!(a.observe(mv(0.1, 1.0, 0.0), true), Decision::Interrupt);
        // Standard: three moves in 0.25 s, any distance.
        let mut a = InputArbiter::new();
        assert_eq!(a.tolerance, PointerTolerance::Standard);
        assert_eq!(a.observe(mv(0.0, 0.0, 0.0), true), Decision::Ignore);
        assert_eq!(a.observe(mv(0.1, 0.0, 0.0), true), Decision::Ignore);
        assert_eq!(
            a.observe(mv(0.4, 0.0, 0.0), true),
            Decision::Ignore,
            "outside the 0.25 s window"
        );
        // Assistive: three moves inside 0.5 s and 48 points of travel.
        let mut a = InputArbiter::new();
        a.tolerance = PointerTolerance::Assistive;
        assert_eq!(a.observe(mv(0.0, 100.0, 100.0), true), Decision::Ignore);
        assert_eq!(a.observe(mv(0.1, 110.0, 100.0), true), Decision::Ignore);
        assert_eq!(
            a.observe(mv(0.2, 120.0, 100.0), true),
            Decision::Ignore,
            "drift under 48 points"
        );
        assert_eq!(a.observe(mv(0.3, 160.0, 100.0), true), Decision::Interrupt);
        // Without locations the count alone decides.
        let mut a = InputArbiter::new();
        a.tolerance = PointerTolerance::Assistive;
        let mv0 = |t| UserEvent::at(UserEventKind::MouseMove, 0, t);
        assert_eq!(a.observe(mv0(0.0), true), Decision::Ignore);
        assert_eq!(a.observe(mv0(0.1), true), Decision::Ignore);
        assert_eq!(a.observe(mv0(0.2), true), Decision::Interrupt);
        // Background always keeps Standard.
        assert_eq!(
            PointerTolerance::Sensitive.effective(DetectMode::Background),
            PointerTolerance::Standard
        );
        assert_eq!(
            PointerTolerance::Sensitive.effective(DetectMode::Other),
            PointerTolerance::Sensitive
        );
        assert_eq!(PointerTolerance::parse("Assistive"), Some(PointerTolerance::Assistive));
        assert_eq!(PointerTolerance::parse("nope"), None);
        assert_eq!(PointerTolerance::Assistive.as_str(), "assistive");
    }

    #[test]
    fn modes_gate_commands() {
        assert!(check_mode(Mode::DryRun, Some(Mode::DryRun), false, false).is_ok());
        assert!(check_mode(Mode::DryRun, Some(Mode::Drive), true, true).is_err());
        assert_eq!(
            check_mode(Mode::Background, None, false, false),
            Err("no_target_app".into())
        );
        assert!(check_mode(Mode::Drive, None, false, true).is_err());
        assert!(check_mode(Mode::Drive, None, true, false).is_ok());
        assert!(
            check_mode(Mode::Guide, None, true, true).is_err(),
            "guide never acts, even bound and consented"
        );
        assert!(check_mode(Mode::Guide, Some(Mode::Guide), true, true).is_err());
        assert_eq!(ConfirmPolicy::default(), ConfirmPolicy::Deny);
    }
}
