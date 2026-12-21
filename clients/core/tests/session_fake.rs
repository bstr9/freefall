//! A whole client session against a scripted brain in memory, with the fake
//! OS backends. Nothing on this machine is captured or touched.

use std::time::{Duration, Instant};

use freefall_client_core::backend::{AxAction, Input};
use freefall_client_core::fakes::{self, FakeHandles};
use freefall_client_core::media;
use freefall_client_core::plan::PlannedEvent;
use freefall_client_core::privacy::{AxNode, CaptureScope, TargetBinding};
use freefall_client_core::protocol::*;
use freefall_client_core::safety::{ConfirmPolicy, Decision, UserEvent, UserEventKind};
use freefall_client_core::transport::{Incoming, MemTransport, Transport, mem_pair};
use freefall_client_core::{Client, ClientConfig};
use serde_json::{Value, json};

const APP: TargetBinding = TargetBinding {
    pid: 4242,
    start_time: 1,
};
const T: Duration = Duration::from_millis(200);

struct Brain(MemTransport);

impl Brain {
    fn say(&mut self, kind: &str, data: Value) {
        let env = json!({"type": kind, "id": "evt_b", "session": "s_1", "ts": 1.0, "data": data});
        self.0.send_text(env.to_string()).unwrap();
    }
    /// The next text event from the client (binary frames are returned as `media`).
    fn next(&mut self) -> (String, Value) {
        match self.0.recv(T).unwrap().expect("client sent nothing") {
            Incoming::Text(t) => {
                let v: Value = serde_json::from_str(&t).unwrap();
                (v["type"].as_str().unwrap().to_string(), v["data"].clone())
            }
            Incoming::Binary(b) => {
                let (kind, ts, seq, _) = media::decode(&b).unwrap();
                ("media".into(), json!({"kind": kind as u8, "ts": ts, "seq": seq}))
            }
            Incoming::Closed => panic!("closed"),
        }
    }
    fn expect(&mut self, kind: &str) -> Value {
        let (k, d) = self.next();
        assert_eq!(k, kind, "{d}");
        d
    }
    fn idle(&mut self) -> bool {
        self.0.recv(Duration::from_millis(20)).unwrap().is_none()
    }
}

fn session(mode: Mode, private: bool) -> (Client<MemTransport>, Brain, FakeHandles) {
    let (client_end, brain_end) = mem_pair();
    let (backends, handles) = fakes::backends(private.then_some(APP));
    let mut cfg = ClientConfig::new("freefall-test/0.1");
    cfg.mode = mode;
    if private {
        cfg.scope = CaptureScope::Private {
            display: 1,
            binding: APP,
            name: "FixtureApp".into(),
        };
    }
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "freefall/0.2"}));
    let mut c = Client::new(cfg, client_end, backends);
    c.start(Duration::from_secs(1)).unwrap();
    let create = brain.expect("session.create");
    assert_eq!(create["mode"], json!(mode.as_str()));
    (c, brain, handles)
}

fn command(brain: &mut Brain, c: &mut Client<MemTransport>, cmds: Value) -> Vec<Value> {
    brain.say("computer.commands", json!({ "cmds": cmds }));
    c.pump(T).unwrap();
    brain.expect("computer.command.results")["results"]
        .as_array()
        .unwrap()
        .clone()
}

fn button(title: &str, rect: [i64; 4], enabled: bool) -> AxNode {
    AxNode {
        role: "button".into(),
        title: Some(title.into()),
        enabled,
        owner: Some(APP),
        rect,
        ..Default::default()
    }
}

#[test]
fn frames_say_they_were_captured_after_the_inputs_before_them() {
    // The brain's settle counts a frame captured after a command's `at` as
    // showing that command, even when the frame beats the acknowledgement.
    let (mut c, mut brain, _h) = session(Mode::DryRun, false);
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    let first = brain.expect("media.frame.meta")["captured"].as_f64().unwrap();
    let r = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id": "c1", "line": "click 640 360", "frame_seq": 1, "mode": "dry-run"}]),
    );
    let at = r[0]["at"].as_f64().unwrap();
    assert!(first <= at);
    std::thread::sleep(Duration::from_millis(2));
    assert!(c.capture_once().unwrap());
    let ts = brain.expect("media")["ts"].as_f64().unwrap();
    let captured = brain.expect("media.frame.meta")["captured"].as_f64().unwrap();
    assert!(at < captured && captured <= ts, "{at} < {captured} <= {ts}");
}

#[test]
fn commands_inherit_the_batch_frame_unless_they_name_their_own() {
    let (mut c, mut brain, h) = session(Mode::DryRun, false);
    assert!(c.capture_once().unwrap());
    assert_eq!(brain.expect("media")["seq"], 1);
    brain.expect(ev::FRAME_META);
    let mut send = |batch| {
        brain.say(ev::COMMANDS, batch);
        c.pump(T).unwrap();
        brain.expect(ev::COMMAND_RESULTS)["results"].take()
    };

    let results = send(json!({"frame_seq": 1, "cmds": [
        {"cmd_id": "batch", "line": "click 10 20"},
        {"cmd_id": "legacy", "line": "click 10 20", "seq": 99},
        {"cmd_id": "own", "line": "click 10 20", "frame_seq": 0, "seq": 1}
    ]}));
    assert_eq!(results[0]["ok"], true, "{results}");
    assert_eq!(results[0]["observed"]["planned"][0], "mouse_move 10.5 20.5");
    assert_eq!(results[1]["ok"], true);
    assert_eq!(results[2]["error"], "no_frame_mapping");

    let results = send(json!({"frame_seq": 99, "cmds": [
        {"cmd_id": "override", "line": "click 10 20", "frame_seq": 1},
        {"cmd_id": "unavailable", "line": "click 10 20", "seq": 1}
    ]}));
    assert_eq!(results[0]["ok"], true);
    assert_eq!(results[1]["error"], "no_frame_mapping");

    let results = send(json!({"cmds": [
        {"cmd_id": "legacy", "line": "click 10 20", "seq": 1},
        {"cmd_id": "missing", "line": "click 10 20"}
    ]}));
    assert_eq!(results[0]["ok"], true);
    assert_eq!(results[1]["error"], "no_frame_mapping");
    assert!(h.posted.borrow().is_empty());
}

#[test]
fn full_screen_dry_run_plans_and_posts_nothing() {
    let (mut c, mut brain, h) = session(Mode::DryRun, false);
    assert!(c.capture_once().unwrap());
    assert_eq!(brain.expect("media")["seq"], json!(1));
    let meta = brain.expect("media.frame.meta");
    assert_eq!((meta["width"].clone(), meta.get("region")), (json!(1280), None));
    assert!(brain.idle(), "no element table without a bound target");
    let r = command(
        &mut brain,
        &mut c,
        json!([
            {"cmd_id": "c1", "line": "click 640 360", "frame_seq": 1, "mode": "dry-run"},
            {"cmd_id": "c2", "line": "type \"hello\"", "frame_seq": 1, "mode": "dry-run"},
            {"cmd_id": "c3", "line": "say \"hi\"", "frame_seq": 1, "mode": "dry-run"},
            {"cmd_id": "c4", "line": "click 640 360", "frame_seq": 99, "mode": "dry-run"},
            {"cmd_id": "c5", "line": "click 640 360", "frame_seq": 1, "mode": "drive"},
            {"cmd_id": "c6", "line": "press #1", "frame_seq": 1, "mode": "dry-run", "element": {"table": "t1", "n": 1}},
        ]),
    );
    assert_eq!(r[0]["observed"]["via"], json!("dry-run"));
    assert_eq!(
        r[0]["observed"]["planned"],
        json!(["mouse_move 640.5 360.5", "mouse_down left", "mouse_up left"])
    );
    assert_eq!(r[1]["observed"]["planned"], json!(["unicode 5 chars"]));
    assert_eq!(r[2]["observed"]["via"], json!("noop"));
    assert_eq!(r[3]["error"], json!("no_frame_mapping"));
    assert!(r[4]["error"].as_str().unwrap().starts_with("bad_command: mode drive"));
    assert_eq!(r[5]["error"], json!("no_target_app"));
    assert!(h.posted.borrow().is_empty(), "dry-run never posts");
    assert!(h.ax_reads.borrow().is_empty(), "no app is read without a target");
}

#[test]
fn confirmations_are_denied_and_queries_never_read_other_apps() {
    let (mut c, mut brain, h) = session(Mode::DryRun, false);
    assert_eq!(c.cfg.confirm, ConfirmPolicy::Deny);
    brain.say(
        "confirm.request",
        json!({"confirm_id": "k1", "cmd_id": "c1", "summary": "press return (send)", "countdown_s": 60}),
    );
    c.pump(T).unwrap();
    assert_eq!(
        brain.expect("confirm.reply"),
        json!({"confirm_id": "k1", "approved": false})
    );
    brain.say("ax.query", json!({"query_id": "q1"}));
    c.pump(T).unwrap();
    assert_eq!(
        brain.expect("ax.result"),
        json!({"query_id": "q1", "app": null, "elements": []})
    );
    assert!(h.ax_reads.borrow().is_empty());
}

#[test]
fn private_background_session_acts_on_the_target_without_the_pointer() {
    let (mut c, mut brain, h) = session(Mode::Background, true);
    h.tree.borrow_mut().extend([
        button("Search", [600, 300, 80, 30], true),
        button("Later", [100, 100, 80, 30], false),
    ]);
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    let meta = brain.expect("media.frame.meta");
    assert_eq!(meta["region"], json!([92.0, 92.0, 816.0, 516.0]));
    assert_eq!(meta["windows"], json!(1));
    let table = brain.expect("ax.elements");
    assert_eq!(table["table"], json!("t1"));
    assert_eq!(table["elements"][0]["title"], json!("Search"));
    assert_eq!(table["elements"][1]["enabled"], json!(false));
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    brain.expect("media.frame.meta");
    assert_eq!(brain.expect("ax.elements")["unchanged"], json!(true));

    let el = |n| json!({"table": "t1", "n": n});
    let r = command(
        &mut brain,
        &mut c,
        json!([
            {"cmd_id": "c1", "line": "press #1", "frame_seq": 2, "mode": "background", "element": el(1)},
            {"cmd_id": "c2", "line": "type #1 \"Jev\"", "frame_seq": 2, "mode": "background", "element": el(1)},
            {"cmd_id": "c3", "line": "press #2", "frame_seq": 2, "mode": "background", "element": el(2)},
            {"cmd_id": "c4", "line": "press #1", "frame_seq": 2, "mode": "background", "element": {"table": "t9", "n": 1}},
            {"cmd_id": "c5", "line": "click 10 10", "frame_seq": 2, "mode": "background"},
        ]),
    );
    assert_eq!(r[0]["observed"]["via"], json!("ax-press"));
    assert_eq!(r[1]["observed"]["via"], json!("ax-insert"));
    assert_eq!(r[2]["error"], json!("element_disabled"));
    assert_eq!(r[3]["error"], json!("stale_target"));
    assert_eq!(r[4]["observed"]["via"], json!("pid-events"));
    assert_eq!(h.acted.borrow().len(), 2);
    assert!(h.posted.borrow().iter().all(|(m, _)| *m == Mode::Background));

    // The element moved: the old table no longer holds.
    h.tree.borrow_mut()[0].rect = [10, 10, 80, 30];
    let r = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id": "c6", "line": "press #1", "frame_seq": 2, "mode": "background", "element": el(1)}]),
    );
    assert_eq!(r[0]["error"], json!("stale_target"));
    // Queries answer with the target's elements only.
    brain.say("ax.query", json!({"query_id": "q1"}));
    c.pump(T).unwrap();
    let res = brain.expect("ax.result");
    assert_eq!(res["app"], json!("FixtureApp"));
    assert_eq!(res["elements"].as_array().unwrap().len(), 2);
    assert!(h.ax_reads.borrow().iter().all(|b| *b == APP));
}

#[test]
fn background_refuses_focus_stealing_element_lines_and_says_why() {
    // #747: in Background mode a focus line, or a press on a text field (which
    // focuses it), would pull the target to the front. The client refuses it
    // before the backend is called, and the refusal goes back to the brain as
    // a failed result with a reason, never dropped.
    let (mut c, mut brain, h) = session(Mode::Background, true);
    let field = AxNode {
        role: "field".into(),
        title: Some("Name".into()),
        enabled: true,
        owner: Some(APP),
        rect: [300, 400, 200, 30],
        ..Default::default()
    };
    h.tree
        .borrow_mut()
        .extend([button("Search", [600, 300, 80, 30], true), field]);
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    brain.expect("media.frame.meta");
    let table = brain.expect("ax.elements");
    assert_eq!(table["elements"][0]["title"], json!("Search"));
    assert_eq!(table["elements"][1]["role"], json!("field"));

    let el = |n| json!({"table": "t1", "n": n});
    let r = command(
        &mut brain,
        &mut c,
        json!([
            {"cmd_id": "c1", "line": "focus #1", "frame_seq": 1, "mode": "background", "element": el(1)},
            {"cmd_id": "c2", "line": "press #2", "frame_seq": 1, "mode": "background", "element": el(2)},
            {"cmd_id": "c3", "line": "focus #2", "frame_seq": 1, "mode": "background", "element": el(2)},
            {"cmd_id": "c4", "line": "press #1", "frame_seq": 1, "mode": "background", "element": el(1)},
            {"cmd_id": "c5", "line": "type #2 \"Ada\"", "frame_seq": 1, "mode": "background", "element": el(2)},
        ]),
    );
    assert_eq!(r.len(), 5, "every line gets a result: {r:?}");
    for (i, id) in ["c1", "c2", "c3"].iter().enumerate() {
        assert_eq!(r[i]["cmd_id"], json!(id));
        assert_eq!(r[i]["ok"], json!(false), "{id} is refused: {}", r[i]);
        let why = r[i]["error"].as_str().expect("a refusal carries its reason");
        assert!(why.starts_with("background_focus: "), "{why}");
        assert!(why.contains("Drive mode"), "the reason says what to do instead: {why}");
    }
    // Pressing a button and typing into a field still run in Background.
    assert_eq!(r[3]["observed"]["via"], json!("ax-press"));
    assert_eq!(r[4]["observed"]["via"], json!("ax-insert"));
    let acted = h.acted.borrow();
    assert_eq!(acted.len(), 2, "the refused lines never reached the backend: {acted:?}");
    assert!(acted.iter().all(|(_, a)| *a != AxAction::Focus));
}

#[test]
fn private_capture_stops_for_good_when_the_pid_is_reused() {
    let (mut c, mut brain, h) = session(Mode::DryRun, true);
    assert!(c.capture_once().unwrap());
    while !brain.idle() {}
    h.alive.borrow_mut().insert(APP.pid, 999); // same pid, another process
    assert!(!c.capture_once().unwrap());
    h.alive.borrow_mut().insert(APP.pid, APP.start_time);
    assert!(!c.capture_once().unwrap(), "latched");
    assert!(brain.idle(), "nothing sent after the guard tripped");
    assert_eq!(*h.grabs.borrow(), 2);
    assert!(c.log.iter().any(|l| l.contains("pid was reused")));
}

#[test]
fn escape_twice_nacks_and_stops_every_later_command() {
    let (mut c, mut brain, h) = session(Mode::Background, true);
    c.capture_once().unwrap();
    while !brain.idle() {}
    let esc = |t| UserEvent::at(UserEventKind::KeyDown { escape: true }, 0, t);
    assert_eq!(c.on_user_event(esc(1.0)).unwrap(), Decision::Ignore);
    assert_eq!(c.on_user_event(esc(1.4)).unwrap(), Decision::KillAll);
    assert_eq!(
        brain.expect("computer.input.nack"),
        json!({"scope": "escape", "cmd_ids": [], "released": []})
    );
    assert!(c.stopped());
    let r = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id": "c1", "line": "click 10 10", "frame_seq": 1, "mode": "background"}]),
    );
    assert_eq!(r[0]["ok"], json!(false));
    assert!(h.posted.borrow().is_empty());
    assert!(!c.capture_once().unwrap());
}

#[test]
fn guide_mode_refuses_every_acting_command_and_posts_nothing() {
    let (mut c, mut brain, h) = session(Mode::Guide, true);
    h.tree.borrow_mut().push(button("Search", [600, 300, 80, 30], true));
    assert!(c.capture_once().unwrap());
    while !brain.idle() {}
    let el = json!({"table": "t1", "n": 1});
    // A brain (buggy or compromised) sending acting lines in guide: every one refused here.
    let r = command(
        &mut brain,
        &mut c,
        json!([
            {"cmd_id": "c1", "line": "click 10 10", "frame_seq": 1, "mode": "guide"},
            {"cmd_id": "c2", "line": "press return", "frame_seq": 1},
            {"cmd_id": "c3", "line": "type \"hi\"", "frame_seq": 1, "mode": "guide"},
            {"cmd_id": "c4", "line": "press #1", "frame_seq": 1, "mode": "guide", "element": el},
            {"cmd_id": "c5", "line": "focus #1", "frame_seq": 1, "mode": "guide", "element": el},
            {"cmd_id": "c6", "line": "scroll 10 10 0 3", "frame_seq": 1, "mode": "guide"},
            {"cmd_id": "c7", "line": "say \"It is the blue button\"", "frame_seq": 1, "mode": "guide"},
        ]),
    );
    for res in &r[..6] {
        assert_eq!(res["ok"], json!(false), "{res}");
        assert_eq!(res["error"], json!("bad_command: guide mode never acts"), "{res}");
    }
    assert_eq!(r[6]["observed"]["via"], json!("noop"), "say is not input");
    assert!(h.posted.borrow().is_empty(), "nothing posted in guide");
    assert!(h.acted.borrow().is_empty(), "no accessibility action in guide");
}

#[test]
fn windows_private_session_announces_the_selected_display_before_the_first_frame() {
    use freefall_client_core::backend::{Capture, Frame};
    use freefall_client_core::privacy::{CapturePlan, WindowInfo};

    struct Screens(fakes::FakeCapture);

    impl Capture for Screens {
        fn displays(&self) -> Vec<DisplayInfo> {
            let screen = |id, origin| DisplayInfo {
                id,
                origin,
                ..self.0.display.clone()
            };
            vec![
                screen(1, [0.0, 0.0]),
                screen(3, [1280.0, 0.0]),
                screen(7, [-1280.0, -200.0]),
            ]
        }
        fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
            let d = self.displays().into_iter().find(|d| d.id == display)?;
            Some([d.origin[0], d.origin[1], d.width_pt, d.height_pt])
        }
        fn windows(&self) -> Vec<WindowInfo> {
            vec![WindowInfo {
                owner: APP,
                rect: [-1280.0, -200.0, 1280.0, 800.0],
                on_screen: true,
            }]
        }
        fn grab(&mut self, display: u32, plan: &CapturePlan) -> Result<Frame, String> {
            self.0.grab(display, plan)
        }
    }

    let (client_end, brain_end) = mem_pair();
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "test"}));
    let (mut backends, h) = fakes::backends(Some(APP));
    backends.capture = Box::new(Screens(fakes::FakeCapture {
        owner: Some(APP),
        ..Default::default()
    }));
    let mut cfg = ClientConfig::new("freefall-windows/0.1");
    cfg.scope = CaptureScope::Private {
        display: 7,
        binding: APP,
        name: "FixtureApp".into(),
    };
    let mut c = Client::new(cfg, client_end, backends);
    c.start(T).unwrap();
    let create: SessionCreate = serde_json::from_value(brain.expect("session.create")).unwrap();
    assert_eq!(create.displays.iter().map(|d| d.id).collect::<Vec<_>>(), [7, 1, 3]);
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    let meta = brain.expect("media.frame.meta");
    assert_eq!(meta["display"], 7);
    assert_eq!(meta["region"], json!([-1280.0, -200.0, 1280.0, 800.0]));
    brain.expect("ax.elements");
    let r = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id": "p", "line": "click 10 10", "frame_seq": 1, "mode": "dry-run"}]),
    );
    assert_eq!(r[0]["observed"]["planned"][0], "mouse_move -1269.5 -189.5");
    assert!(h.posted.borrow().is_empty());
}

#[test]
fn each_capture_cycle_reads_the_live_display_layout() {
    // Public #748: a monitor moved after startup. The session refreshes the
    // layout before it reads bounds, so the frame's region follows the
    // monitor instead of the startup coordinates (Private mode found no
    // target window there before).
    use freefall_client_core::backend::{Capture, Frame};
    use freefall_client_core::privacy::{CapturePlan, WindowInfo};
    use std::cell::Cell;
    use std::rc::Rc;

    struct Moving {
        inner: fakes::FakeCapture,
        /// Where the OS has the monitor now; `live` catches up on refresh.
        os: Rc<Cell<[f64; 2]>>,
        live: [f64; 2],
    }

    impl Capture for Moving {
        fn refresh(&mut self) {
            self.live = self.os.get();
        }
        fn displays(&self) -> Vec<DisplayInfo> {
            vec![DisplayInfo {
                origin: self.live,
                ..self.inner.display.clone()
            }]
        }
        fn display_bounds(&self, _display: u32) -> Option<[f64; 4]> {
            let d = &self.inner.display;
            Some([self.live[0], self.live[1], d.width_pt, d.height_pt])
        }
        fn windows(&self) -> Vec<WindowInfo> {
            // Windows are always read live, as on Windows.
            let o = self.os.get();
            vec![WindowInfo {
                owner: APP,
                rect: [o[0] + 10.0, o[1] + 10.0, 400.0, 300.0],
                on_screen: true,
            }]
        }
        fn grab(&mut self, display: u32, plan: &CapturePlan) -> Result<Frame, String> {
            self.inner.grab(display, plan)
        }
    }

    let os = Rc::new(Cell::new([0.0, 0.0]));
    let (client_end, brain_end) = mem_pair();
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "test"}));
    let (mut backends, _h) = fakes::backends(Some(APP));
    backends.capture = Box::new(Moving {
        inner: fakes::FakeCapture {
            owner: Some(APP),
            ..Default::default()
        },
        os: os.clone(),
        live: [0.0, 0.0],
    });
    let mut cfg = ClientConfig::new("freefall-windows/0.1");
    cfg.scope = CaptureScope::Private {
        display: 1,
        binding: APP,
        name: "FixtureApp".into(),
    };
    let mut c = Client::new(cfg, client_end, backends);
    c.start(T).unwrap();
    brain.expect("session.create");
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    assert_eq!(
        brain.expect("media.frame.meta")["region"],
        json!([2.0, 2.0, 416.0, 316.0])
    );
    brain.expect("ax.elements");

    // The user moves the monitor 1280 points right and 200 down. The
    // window keeps its place on it; the region (8 points of padding)
    // follows.
    os.set([1280.0, 200.0]);
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    assert_eq!(
        brain.expect("media.frame.meta")["region"],
        json!([1282.0, 202.0, 416.0, 316.0])
    );
}

#[test]
fn session_create_carries_the_platform() {
    let (client_end, brain_end) = mem_pair();
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "freefall/0.2"}));
    let mut c = Client::new(
        ClientConfig::new("freefall-windows/0.1"),
        client_end,
        fakes::backends(None).0,
    );
    c.start(Duration::from_secs(1)).unwrap();
    assert_eq!(brain.expect("session.create")["platform"], json!("windows"));
    let (_, mut brain2) = {
        let (client_end, brain_end) = mem_pair();
        let mut b = Brain(brain_end);
        b.say("session.created", json!({"session": "s_2", "brain": "freefall/0.2"}));
        let mut c = Client::new(
            ClientConfig::new("freefall-test/0.1"),
            client_end,
            fakes::backends(None).0,
        );
        c.start(Duration::from_secs(1)).unwrap();
        (c, b)
    };
    assert_eq!(
        brain2.expect("session.create").get("platform"),
        None,
        "absent means macos"
    );
}

fn drive_session() -> (Client<MemTransport>, Brain, FakeHandles) {
    let (client_end, brain_end) = mem_pair();
    let (backends, handles) = fakes::backends(None);
    let mut cfg = ClientConfig::new("freefall-test/0.1");
    cfg.mode = Mode::Drive;
    cfg.drive_consent = true;
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "freefall/0.2"}));
    let mut c = Client::new(cfg, client_end, backends);
    c.start(Duration::from_secs(1)).unwrap();
    brain.expect("session.create");
    assert!(c.capture_once().unwrap());
    while !brain.idle() {}
    (c, brain, handles)
}

fn cmd(id: &str, line: &str) -> Value {
    json!({"cmd_id": id, "line": line, "frame_seq": 1, "mode": "drive"})
}

/// A monitor that hands out one batch of user events per poll, in order.
fn monitor(polls: Vec<Vec<UserEvent>>) -> Box<dyn FnMut() -> Vec<UserEvent>> {
    let mut polls = polls.into_iter();
    Box::new(move || polls.next().unwrap_or_default())
}

const CLICK: UserEvent = UserEvent {
    kind: UserEventKind::MouseDown,
    tag: 0,
    t: 1.0,
    x: None,
    y: None,
};

fn esc(t: f64) -> UserEvent {
    UserEvent::at(UserEventKind::KeyDown { escape: true }, 0, t)
}

#[test]
fn escape_twice_releases_what_the_agent_holds() {
    let (mut c, mut brain, h) = drive_session();
    let r = command(
        &mut brain,
        &mut c,
        json!([cmd("c1", "hold control"), cmd("c2", "hold mouse")]),
    );
    assert!(r.iter().all(|r| r["ok"] == json!(true)), "{r:?}");
    assert_eq!(h.held.borrow().names(), ["control", "mouse_left"]);
    c.on_user_event(esc(1.0)).unwrap();
    // The first Esc while the agent holds keys is already a takeover: it lets go.
    let first = brain.expect("computer.input.nack");
    assert_eq!(first["scope"], json!("user-input"));
    assert_eq!(first["released"], json!(["control", "mouse_left"]));
    assert_eq!(c.on_user_event(esc(1.3)).unwrap(), Decision::KillAll);
    assert_eq!(brain.expect("computer.input.nack")["scope"], json!("escape"));
    assert!(h.held.borrow().is_empty());
    let posted = h.posted.borrow();
    let tail: Vec<String> = posted.iter().rev().take(2).map(|(_, e)| e.to_string()).collect();
    assert_eq!(
        tail,
        ["key_up control", "mouse_up left"],
        "button up, then the key, actually posted"
    );
}

#[test]
fn a_stop_mid_drag_lets_go_where_the_button_went_down() {
    // Esc twice, a takeover or exit while the agent drags: letting go over
    // whatever the pointer was dragged onto would fire it.
    let lines = ["move 10 72", "hold mouse", "move 640 360"];
    for stop in ["esc", "exit"] {
        let (mut c, mut brain, h) = drive_session();
        let batch: Vec<Value> = lines
            .iter()
            .enumerate()
            .map(|(i, l)| cmd(&format!("c{i}"), l))
            .collect();
        let r = command(&mut brain, &mut c, json!(batch));
        assert!(r.iter().all(|r| r["ok"] == json!(true)), "{r:?}");
        let down = h.posted.borrow()[0].1.to_string(); // the move before the button went down
        if stop == "esc" {
            c.on_user_event(esc(1.0)).unwrap();
        } else {
            drop(c);
        }
        let posted = h.posted.borrow();
        let tail: Vec<String> = posted.iter().rev().take(2).rev().map(|(_, e)| e.to_string()).collect();
        assert_eq!(tail, [down.as_str(), "mouse_up left"], "{stop}");
        assert!(h.held.borrow().is_empty());
    }
    // The brain's own `release all` ends the drag where the pointer is.
    let (mut c, mut brain, h) = drive_session();
    let mut batch: Vec<Value> = lines
        .iter()
        .enumerate()
        .map(|(i, l)| cmd(&format!("c{i}"), l))
        .collect();
    batch.push(cmd("c9", "release all"));
    command(&mut brain, &mut c, json!(batch));
    let posted: Vec<String> = h.posted.borrow().iter().map(|(_, e)| e.to_string()).collect();
    assert_eq!(posted.len(), 4, "{posted:?}"); // no move back
    assert_eq!(posted[3], "mouse_up left");
}

#[test]
fn takeover_fires_while_a_batch_runs_and_the_rest_never_runs() {
    let (mut c, mut brain, h) = drive_session();
    // Nothing before c1; the user clicks before c2.
    c.set_user_monitor(monitor(vec![vec![], vec![CLICK]]));
    brain.say(
        "computer.commands",
        json!({"cmds": [cmd("c1", "hold shift"), cmd("c2", "press a"), cmd("c3", "press b")]}),
    );
    c.pump(T).unwrap();
    let nack = brain.expect("computer.input.nack");
    assert_eq!(
        nack,
        json!({"scope": "user-input", "cmd_ids": ["c2", "c3"], "released": ["shift"]})
    );
    let results = brain.expect("computer.command.results")["results"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(results[0]["ok"], json!(true));
    for r in &results[1..] {
        assert_eq!(r["error"], json!("bad_command: interrupted by the user"));
    }
    let keys: Vec<String> = h.posted.borrow().iter().map(|(_, e)| e.to_string()).collect();
    assert_eq!(
        keys,
        ["key_down shift", "key_up shift"],
        "c2 and c3 never posted, shift let go"
    );
}

#[test]
fn escape_twice_mid_batch_stops_before_the_next_command_in_any_mode() {
    // Background: takeover is off, Esc twice still stops the batch at once.
    let (mut c, mut brain, h) = session(Mode::Background, true);
    c.capture_once().unwrap();
    while !brain.idle() {}
    c.set_user_monitor(monitor(vec![vec![], vec![esc(1.0), esc(1.2)]]));
    let bg = |id: &str, n: u32| json!({"cmd_id": id, "line": format!("click {n} {n}"), "frame_seq": 1, "mode": "background"});
    brain.say(
        "computer.commands",
        json!({"cmds": [bg("c1", 10), bg("c2", 20), bg("c3", 30)]}),
    );
    c.pump(T).unwrap();
    assert_eq!(
        brain.expect("computer.input.nack"),
        json!({"scope": "escape", "cmd_ids": ["c2", "c3"], "released": []})
    );
    let results = brain.expect("computer.command.results")["results"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(
        results.iter().map(|r| r["ok"].as_bool().unwrap()).collect::<Vec<_>>(),
        [true, false, false]
    );
    assert!(c.stopped());
    assert_eq!(h.posted.borrow().len(), 3, "only c1's move, down and up");
    // Every later batch is refused.
    let r = command(&mut brain, &mut c, json!([bg("c4", 40)]));
    assert_eq!(r[0]["error"], json!("bad_command: stopped by the user"));
    assert_eq!(h.posted.borrow().len(), 3);
}

#[test]
fn the_runner_loop_sees_takeover_while_the_agent_holds_a_key() {
    // Between brain messages nothing is in flight; a held key still makes the agent busy.
    let (mut c, mut brain, h) = drive_session();
    command(&mut brain, &mut c, json!([cmd("c1", "hold control")]));
    c.set_user_monitor(monitor(vec![vec![CLICK]]));
    assert_eq!(c.poll_user().unwrap(), Decision::Interrupt);
    assert_eq!(brain.expect("computer.input.nack")["released"], json!(["control"]));
    assert!(h.held.borrow().is_empty());
    // Nothing held, nothing in flight: a click is the user's own business.
    c.set_user_monitor(monitor(vec![vec![CLICK]]));
    assert_eq!(c.poll_user().unwrap(), Decision::Ignore);
}

#[test]
fn background_mode_never_takes_over_but_esc_twice_still_stops() {
    let (mut c, mut brain, h) = session(Mode::Background, true);
    c.capture_once().unwrap();
    while !brain.idle() {}
    c.set_user_monitor(monitor(vec![vec![], vec![CLICK], vec![CLICK]]));
    let bg = |id: &str, line: &str| json!({"cmd_id": id, "line": line, "frame_seq": 1, "mode": "background"});
    let r = command(
        &mut brain,
        &mut c,
        json!([bg("c1", "click 10 10"), bg("c2", "click 20 20")]),
    );
    assert!(
        r.iter().all(|r| r["ok"] == json!(true)),
        "the user keeps working elsewhere: {r:?}"
    );
    assert_eq!(h.posted.borrow().len(), 6);
    c.set_user_monitor(monitor(vec![vec![esc(2.0), esc(2.2)]]));
    assert_eq!(c.poll_user().unwrap(), Decision::KillAll);
    assert!(c.stopped());
}

#[test]
fn a_failed_post_releases_and_so_do_release_all_and_exit() {
    let (mut c, mut brain, h) = drive_session();
    // Windows cuts the post short after the first event of `press control+c`.
    *h.fail_after.borrow_mut() = Some(1);
    let r = command(&mut brain, &mut c, json!([cmd("c1", "press control+c")]));
    assert_eq!(r[0]["ok"], json!(false));
    assert!(h.held.borrow().is_empty(), "control was let go");
    assert!(
        h.released.borrow().contains(&vec!["control".to_string()]),
        "{:?}",
        h.released.borrow()
    );
    assert_eq!(h.posted.borrow().last().unwrap().1.to_string(), "key_up control");
    // `release all` lets go of everything.
    command(&mut brain, &mut c, json!([cmd("c2", "hold shift")]));
    let r = command(&mut brain, &mut c, json!([cmd("c3", "release all")]));
    assert_eq!(r[0]["observed"]["released"], json!(["shift"]));
    // Exit (or an error unwinding the client) lets go too.
    command(&mut brain, &mut c, json!([cmd("c4", "hold option")]));
    drop(c);
    assert_eq!(h.released.borrow().last().unwrap(), &vec!["option".to_string()]);
    assert!(h.held.borrow().is_empty());
}

#[test]
fn open_is_planned_in_dry_run_and_never_leaves_the_target() {
    let open = |name: &str, mode: &str| json!([{"cmd_id": "c1", "line": format!("open \"{name}\""), "frame_seq": 1, "mode": mode}]);
    let (mut c, mut brain, _) = session(Mode::DryRun, false);
    let r = command(&mut brain, &mut c, open("Notepad", "dry-run"));
    assert_eq!(r[0]["observed"], json!({"via": "dry-run", "planned": ["open"]}));
    let (mut c, mut brain, h) = session(Mode::Background, true);
    let r = command(&mut brain, &mut c, open("Notepad", "background"));
    assert_eq!(r[0]["error"], json!("off_target_app"));
    let r = command(&mut brain, &mut c, open("fixtureapp.exe", "background"));
    assert_eq!(
        r[0]["error"],
        json!("bad_command: this client cannot open apps or folders yet")
    );
    assert!(h.posted.borrow().is_empty());
}

#[test]
fn client_state_never_names_another_app() {
    let (mut c, mut brain, _) = session(Mode::DryRun, true);
    let other = TargetBinding { pid: 7, start_time: 7 };
    c.send_state(vec![], Point { x: 1.0, y: 2.0 }, Some(other)).unwrap();
    assert_eq!(brain.expect("client.state")["frontmost_app"], Value::Null);
    c.send_state(vec![], Point { x: 1.0, y: 2.0 }, Some(APP)).unwrap();
    assert_eq!(brain.expect("client.state")["frontmost_app"], json!("FixtureApp"));
}

#[test]
fn a_wait_holds_back_later_commands_and_the_session_stays_responsive() {
    let (mut c, mut brain, _) = session(Mode::DryRun, false);
    let ids = |v: Value| -> Vec<Value> {
        let results = v["results"].as_array().unwrap();
        results.iter().map(|r| r["cmd_id"].clone()).collect()
    };
    let start = Instant::now();
    let line = |id: &str, line: &str| json!({"cmd_id": id, "line": line});
    brain.say(
        "computer.commands",
        json!({"cmds": [line("c1", "say \"a\""), line("c2", "wait 150"), line("c3", "say \"b\"")]}),
    );
    c.pump(T).unwrap();
    assert_eq!(ids(brain.expect("computer.command.results")), ["c1"]);
    // Frames, queries and more commands are handled while it waits.
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    brain.expect("media.frame.meta");
    brain.say("ax.query", json!({"query_id": "q1"}));
    c.pump(T).unwrap();
    brain.expect("ax.result");
    brain.say("computer.commands", json!({"cmds": [line("c4", "say \"c\"")]}));
    c.pump(T).unwrap();
    assert!(brain.idle(), "c4 keeps its place in the queue");
    while c.results.len() < 4 {
        c.pump(Duration::from_secs(5)).unwrap(); // returns when the wait is over, not after 5 s
    }
    let took = start.elapsed();
    assert!(
        took >= Duration::from_millis(150) && took < Duration::from_secs(3),
        "{took:?}"
    );
    assert_eq!(ids(brain.expect("computer.command.results")), ["c2", "c3", "c4"]);
}

#[test]
fn stop_cuts_a_wait_short_and_drops_what_follows() {
    let batch = json!({"cmds": [cmd("c1", "hold shift"), cmd("c2", "wait 60"), cmd("c3", "press a")]});
    let (mut c, mut brain, h) = drive_session();
    brain.say("computer.commands", batch.clone());
    c.pump(T).unwrap();
    brain.expect("computer.command.results");
    assert_eq!(c.on_user_event(CLICK).unwrap(), Decision::Interrupt);
    assert_eq!(
        brain.expect("computer.input.nack"),
        json!({"scope": "user-input", "cmd_ids": ["c2", "c3"], "released": ["shift"]})
    );
    let refused = brain.expect("computer.command.results")["results"].clone();
    assert_eq!(refused[1]["error"], json!("bad_command: interrupted by the user"));

    // The brain ends the task: nothing is sent back, and Shift comes up.
    brain.say("computer.commands", batch);
    c.pump(T).unwrap();
    brain.expect("computer.command.results");
    brain.say("computer.label.updated", json!({"label": "Paused"}));
    std::thread::sleep(Duration::from_millis(80)); // the wait is over too, but the task ended first
    c.pump(T).unwrap();
    c.pump(Duration::ZERO).unwrap();
    assert!(brain.idle());
    let posted: Vec<String> = h.posted.borrow().iter().map(|(_, e)| e.to_string()).collect();
    let once = ["key_down shift", "key_up shift"];
    assert_eq!(posted, [once, once].concat(), "never `press a`");
}

/// Accept a move between refusals. Leave input classification to the session.
struct OffTargetInput {
    inner: Box<dyn Input>,
    error: &'static str,
}

impl Input for OffTargetInput {
    fn name(&self) -> &'static str {
        self.inner.name()
    }

    fn post(
        &mut self,
        events: &[PlannedEvent],
        mode: Mode,
        target: Option<TargetBinding>,
    ) -> Result<&'static str, String> {
        if matches!(events, [PlannedEvent::MouseMove { .. }]) {
            self.inner.post(events, mode, target)
        } else {
            Err(self.error.into())
        }
    }

    fn release_all(&mut self) -> Result<Vec<String>, String> {
        self.inner.release_all()
    }
}

fn off_target_session(client: &str, mode: Mode, error: &'static str) -> (Client<MemTransport>, Brain, FakeHandles) {
    let (client_end, brain_end) = mem_pair();
    let (mut backends, h) = fakes::backends(Some(APP));
    backends.input = Box::new(OffTargetInput {
        inner: backends.input,
        error,
    });
    let mut cfg = ClientConfig::new(client);
    cfg.mode = mode;
    cfg.drive_consent = mode == Mode::Drive;
    cfg.scope = CaptureScope::Private {
        display: 1,
        binding: APP,
        name: "FixtureApp".into(),
    };
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "freefall/0.2"}));
    let mut c = Client::new(cfg, client_end, backends);
    c.start(T).unwrap();
    brain.expect("session.create");
    assert!(c.capture_once().unwrap());
    while !brain.idle() {}
    (c, brain, h)
}

#[test]
fn background_off_target_window_refusals_get_distinct_local_hints() {
    let (mut c, mut brain, h) = off_target_session("freefall-windows/0.1", Mode::Background, "off_target_window");
    let bg = |id: &str, line: &str| json!({"cmd_id": id, "line": line, "frame_seq": 1, "mode": "background"});
    let r = command(
        &mut brain,
        &mut c,
        json!([
            bg("p1", "click 10 20"),
            bg("ok", "move 30 40"),
            bg("k1", r#"type "search words""#),
            bg("k2", "press return"),
            bg("p2", "scroll 20 30 0 1"),
        ]),
    );
    assert_eq!(r.len(), 5);
    for (res, id) in r.iter().zip(["p1", "ok", "k1", "k2", "p2"]) {
        assert_eq!(res["cmd_id"], id);
        assert_eq!(res["ok"], id == "ok");
        if id == "ok" {
            assert_eq!(res["observed"]["via"], "pid-events");
        } else {
            assert_eq!(res["error"], "off_target_window");
            assert!(res.get("observed").is_none());
        }
    }
    let pointer = "Background pointer input refused. Check that the requested point is inside the target window and unobstructed.";
    let keyboard = "Background keyboard/text input refused. Check that the target window is still open and the intended field is selected.";
    assert_eq!(
        c.refusal_hints().collect::<Vec<_>>(),
        [
            format!("p1: {pointer}"),
            format!("k1: {keyboard}"),
            format!("k2: {keyboard}"),
            format!("p2: {pointer}")
        ]
    );
    assert!(c.log.is_empty() && c.said.is_empty());
    assert_eq!(h.posted.borrow().len(), 1);
    assert_eq!(h.released.borrow().len(), 4);
}

#[test]
fn off_target_window_hints_stay_gated_to_exact_windows_background_post_failures() {
    let windows = "freefall-windows/0.1";
    for (client, mode, error) in [
        ("freefall-linux/0.1", Mode::Background, "off_target_window"),
        (windows, Mode::Drive, "off_target_window"),
        (
            windows,
            Mode::Background,
            "off_target_window: the target app is not in front",
        ),
        (windows, Mode::Background, "input: blocked part way (fake)"),
    ] {
        let (mut c, mut brain, _) = off_target_session(client, mode, error);
        let r = command(
            &mut brain,
            &mut c,
            json!([{"cmd_id": "c1", "line": "click 10 10", "frame_seq": 1}]),
        );
        assert_eq!(r[0]["error"], error);
        assert!(c.refusal_hints().next().is_none());
    }

    let (mut c, mut brain, _) = off_target_session(windows, Mode::Background, "off_target_window");
    let r = command(
        &mut brain,
        &mut c,
        json!([
            {"cmd_id": "c1", "line": "click 10 10", "frame_seq": 99},
            {"cmd_id": "c2", "line": "press #1", "frame_seq": 1, "element": {"table": "t9", "n": 1}},
        ]),
    );
    assert_eq!(r[0]["error"], "no_frame_mapping");
    assert_eq!(r[1]["error"], "stale_target");
    assert!(c.refusal_hints().next().is_none());

    c.cfg.scope = CaptureScope::FullScreen { display: 1 };
    let r = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id": "c3", "line": "press return", "frame_seq": 1}]),
    );
    assert_eq!(r[0]["error"], "no_target_app");
    assert!(c.refusal_hints().next().is_none());
}

/// A draw-capable client (the UI): `session.create` carries `draw`, and a
/// drawing line is placed, shown on the overlay and acknowledged with
/// `via: overlay`; it never posts input.
fn draw_session() -> (Client<MemTransport>, Brain, FakeHandles) {
    let (client_end, brain_end) = mem_pair();
    let (backends, handles) = fakes::backends(None);
    let mut cfg = ClientConfig::new("freefall-test/0.1");
    cfg.draw = true;
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "freefall/0.2"}));
    let mut c = Client::new(cfg, client_end, backends);
    c.start(Duration::from_secs(1)).unwrap();
    let create = brain.expect("session.create");
    assert_eq!(create["confirmations"], json!(null), "confirmations default on");
    (c, brain, handles)
}

#[test]
fn the_draw_capability_advertises_draw_and_never_posts_input() {
    let (mut c, mut brain, h) = draw_session();
    // A capability without a UI does not advertise draw.
    let (client_end, brain_end) = mem_pair();
    let (backends, _) = fakes::backends(None);
    let mut plain = Client::new(ClientConfig::new("freefall-test/0.1"), client_end, backends);
    let mut plain_brain = Brain(brain_end);
    plain_brain.say("session.created", json!({"session": "s_1", "brain": "freefall/0.2"}));
    plain.start(Duration::from_secs(1)).unwrap();
    let create = plain_brain.expect("session.create");
    assert!(!create["capabilities"].as_array().unwrap().contains(&json!("draw")));

    assert!(c.capture_once().unwrap());
    brain.expect("media");
    brain.expect("media.frame.meta");
    let results = command(
        &mut brain,
        &mut c,
        json!([
            {"cmd_id": "d1", "line": "box 100 100 200 100 \"Save\" @b keep", "frame_seq": 1},
            {"cmd_id": "d2", "line": "answer \"## Steps\\n1. Open\"", "frame_seq": 1},
            {"cmd_id": "d3", "line": "erase @b", "frame_seq": 1},
            {"cmd_id": "d4", "line": "clear", "frame_seq": 1},
            {"cmd_id": "d5", "line": "box 1270 790 50 50", "frame_seq": 1},
        ]),
    );
    assert_eq!(results[0]["observed"]["via"], json!("overlay"), "{results:?}");
    assert_eq!(results[1]["observed"]["via"], json!("overlay"));
    assert_eq!(results[2]["observed"]["via"], json!("overlay"));
    assert_eq!(results[3]["observed"]["via"], json!("overlay"));
    assert_eq!(results[4]["ok"], json!(false));
    assert!(h.posted.borrow().is_empty(), "drawings never post input");
    let marks: Vec<_> = c.overlay.iter().map(|e| e.mark.clone()).collect();
    assert!(
        matches!(&marks[0], freefall_client_core::session::OverlayMark::Draw { spec, .. } if spec.id.as_deref() == Some("b"))
    );
    assert!(
        matches!(&marks[1], freefall_client_core::session::OverlayMark::Draw { spec, .. } if spec.shape == freefall_client_core::draw::DrawShape::Answer)
    );
    assert!(matches!(&marks[2], freefall_client_core::session::OverlayMark::Erase { id } if id == "b"));
    assert!(matches!(&marks[3], freefall_client_core::session::OverlayMark::Clear));
    assert_eq!(c.done_lines.iter().filter(|l| l.ok).count(), 4);
    // The board's limits and pause reach the brain as ordinary errors.
    c.cfg.draw_paused = true;
    let r = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id": "p1", "line": "box 10 10 50 50", "frame_seq": 1}]),
    );
    assert_eq!(r[0]["error"], json!("draw_paused: the user turned drawing off"));
    // `draw.event` names the drawings the user dismissed.
    c.send_draw_event(
        freefall_client_core::protocol::brain::DrawKind::Dismissed,
        vec!["b".into()],
        true,
    )
    .unwrap();
    assert_eq!(
        brain.expect("draw.event"),
        json!({"kind": "dismissed", "ids": ["b"], "by": "user"})
    );
}

#[test]
fn a_client_without_draw_refuses_shape_lines_and_still_shows_the_v1_ones() {
    let (mut c, mut brain, h) = session(Mode::Guide, false);
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    brain.expect("media.frame.meta");
    let r = command(
        &mut brain,
        &mut c,
        json!([
            {"cmd_id": "g1", "line": "box 10 10 50 50", "frame_seq": 1},
            {"cmd_id": "g2", "line": "circle 40 40 10", "frame_seq": 1},
            {"cmd_id": "g3", "line": "circle 40 40 10 \"look\"", "frame_seq": 1},
            {"cmd_id": "g4", "line": "arrow 1 1 30 30", "frame_seq": 1},
            {"cmd_id": "g5", "line": "clear", "frame_seq": 1},
        ]),
    );
    assert!(r[0]["error"].as_str().unwrap().contains("cannot draw"), "{r:?}");
    assert_eq!(r[1]["observed"]["via"], json!("overlay"));
    assert!(r[2]["error"].as_str().unwrap().contains("cannot draw"), "{r:?}");
    assert_eq!(r[3]["observed"]["via"], json!("overlay"));
    assert_eq!(r[4]["observed"]["via"], json!("overlay"));
    assert!(h.posted.borrow().is_empty());
}

#[test]
fn drawings_never_cover_a_password_field() {
    let (client_end, brain_end) = mem_pair();
    let (mut backends, handles) = fakes::backends(Some(APP));
    // A password field in the target's frame (the fixture is 1280x800).
    handles.tree.borrow_mut().push(AxNode {
        role: "field".into(),
        title: Some("Password".into()),
        enabled: true,
        owner: Some(APP),
        rect: [600, 300, 200, 40],
        secure: true,
        ..Default::default()
    });
    let mut cfg = ClientConfig::new("freefall-test/0.1");
    cfg.draw = true;
    cfg.mode = Mode::Guide;
    cfg.scope = CaptureScope::Private {
        display: 1,
        binding: APP,
        name: "FixtureApp".into(),
    };
    let _ = &mut backends;
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "freefall/0.2"}));
    let mut c = Client::new(cfg, client_end, backends);
    c.start(Duration::from_secs(1)).unwrap();
    brain.expect("session.create");
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    brain.expect("media.frame.meta");
    brain.expect("ax.elements");
    let r = command(
        &mut brain,
        &mut c,
        json!([
            {"cmd_id": "s1", "line": "box 610 310 100 20", "frame_seq": 1},
            {"cmd_id": "s2", "line": "box 10 10 50 50", "frame_seq": 1},
        ]),
    );
    assert_eq!(
        r[0]["error"],
        json!("draw_secure_field: never drawn over a password field"),
        "{r:?}"
    );
    assert_eq!(r[1]["observed"]["via"], json!("overlay"));
}

#[test]
fn one_escape_clears_the_drawings_and_tells_the_brain() {
    let (mut c, mut brain, _h) = draw_session();
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    brain.expect("media.frame.meta");
    let r = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id": "d1", "line": "box 100 100 200 100 @go keep", "frame_seq": 1}]),
    );
    assert_eq!(r[0]["ok"], json!(true));
    c.overlay.clear();
    let esc = |t| UserEvent::at(UserEventKind::KeyDown { escape: true }, 0, t);
    // One Esc: the drawings go and the brain hears `cleared`; not a stop.
    assert_eq!(c.on_user_event(esc(1.0)).unwrap(), Decision::Ignore);
    assert!(c.draw.items.is_empty());
    assert!(
        c.overlay
            .iter()
            .any(|e| e.mark == freefall_client_core::session::OverlayMark::Clear)
    );
    assert_eq!(
        brain.expect("draw.event"),
        json!({"kind": "cleared", "ids": ["go"], "by": "user"})
    );
    // A second Esc within the window still stops everything.
    assert_eq!(c.on_user_event(esc(1.3)).unwrap(), Decision::KillAll);
    brain.expect("computer.input.nack");

    // Dismissing a drawing by click tells the brain and the overlay.
    let (mut c, mut brain, _h) = draw_session();
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    brain.expect("media.frame.meta");
    let r = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id": "d1", "line": "box 100 100 200 100 @go", "frame_seq": 1}]),
    );
    assert_eq!(r[0]["ok"], json!(true));
    let id = c.draw.items[0].id.clone();
    assert!(c.dismiss_drawing(&id, true).is_some());
    assert_eq!(
        brain.expect("draw.event"),
        json!({"kind": "dismissed", "ids": ["go"], "by": "user"})
    );
    assert!(matches!(
        c.overlay.last().map(|e| &e.mark),
        Some(freefall_client_core::session::OverlayMark::Erase { id: got }) if got == &id
    ));
    // Turning drawing off clears it and tells the brain paused; on -> resumed.
    c.set_drawing_paused(true).unwrap();
    assert_eq!(brain.expect("draw.event"), json!({"kind": "paused", "by": "user"}));
    c.set_drawing_paused(false).unwrap();
    assert_eq!(brain.expect("draw.event"), json!({"kind": "resumed", "by": "user"}));
}

#[test]
fn push_to_talk_sends_audio_in_frames_and_ends_with_the_pointer() {
    let (mut c, mut brain, h) = session(Mode::DryRun, false);
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    brain.expect("media.frame.meta");
    // 40 ms of 24 kHz mono PCM16: 960 samples, 1920 bytes.
    let pcm = vec![0x10u8; 960 * 2];
    c.send_audio(&pcm).unwrap();
    let (kind, data) = brain.next();
    assert_eq!(kind, "media");
    assert_eq!(data["kind"], json!(2), "audio_in media frame");
    // Empty chunks send nothing; the end event carries the pointer.
    c.send_audio(&[]).unwrap();
    assert!(brain.idle());
    c.send_audio_end(Some(Point { x: 12.0, y: 34.0 })).unwrap();
    assert_eq!(
        brain.expect("input.audio.end"),
        json!({"pointer": {"x": 12.0, "y": 34.0}})
    );
    // No pointer: the event is an empty object.
    c.send_audio_end(None).unwrap();
    assert_eq!(brain.expect("input.audio.end"), json!({}));
    // A stopped session sends no audio.
    c.user_stop().unwrap();
    brain.expect("computer.input.nack");
    c.send_audio(&pcm).unwrap();
    assert!(brain.idle());
    assert!(h.posted.borrow().is_empty());
}

#[test]
fn typing_the_answer_and_replaying_a_task_are_client_events() {
    let (mut c, mut brain, _h) = session(Mode::DryRun, false);
    c.insert_answer("The meeting is at 3 pm.").unwrap();
    assert_eq!(
        brain.expect("answer.insert"),
        json!({"text": "The meeting is at 3 pm."})
    );
    c.activate_task("s_1/7").unwrap();
    assert_eq!(brain.expect("task.activate"), json!({"task_id": 7}));
    c.activate_task("s_1/abc").unwrap();
    assert_eq!(brain.expect("task.activate"), json!({"task_id": "abc"}));
}

#[test]
fn live_mode_advertises_live_and_voice_out_and_plays_voice_frames() {
    let (client_end, brain_end) = mem_pair();
    let (backends, _h) = fakes::backends(None);
    let mut cfg = ClientConfig::new("freefall-test/0.1");
    cfg.live = true;
    cfg.voice_out = true;
    cfg.draw = true;
    cfg.draw_visible = true;
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "freefall/0.2"}));
    let mut c = Client::new(cfg, client_end, backends);
    c.start(Duration::from_secs(1)).unwrap();
    let create = brain.expect("session.create");
    let caps: Vec<&str> = create["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    for want in ["draw", "draw.visible", "live", "voice.out"] {
        assert!(caps.contains(&want), "capability {want} in {caps:?}");
    }
    // live.start with the provider and speak flag.
    c.start_live(Some("fake-live:demo".into()), true).unwrap();
    assert_eq!(
        brain.expect("live.start"),
        json!({"provider": "fake-live:demo", "speak": true})
    );
    // A voice_out media frame arrives (PCM16 24 kHz mono) and is queued for playback.
    brain
        .0
        .send_binary(freefall_client_core::media::encode(
            freefall_client_core::media::MediaKind::VoiceOut,
            1.0,
            1,
            &[1u8, 2, 3, 4],
        ))
        .unwrap();
    assert!(c.pump(T).unwrap().is_none());
    let voice = c.take_voice();
    assert_eq!(voice, vec![vec![1u8, 2, 3, 4]]);
    assert!(c.take_voice().is_empty(), "drained");
    // Screen frames (kind 1) are not voice.
    brain
        .0
        .send_binary(freefall_client_core::media::encode(
            freefall_client_core::media::MediaKind::ScreenFrame,
            1.0,
            2,
            b"jpeg",
        ))
        .unwrap();
    assert!(c.pump(T).unwrap().is_none());
    assert!(c.take_voice().is_empty());
    // live.stop and memory.set.
    c.stop_live().unwrap();
    assert_eq!(brain.expect("live.stop"), json!({}));
    c.set_memory("Recent tasks (newest first): open mail").unwrap();
    assert_eq!(
        brain.expect("memory.set"),
        json!({"text": "Recent tasks (newest first): open mail"})
    );
    // live.state / live.transcript / live.activity parse as typed events.
    brain.say(
        "live.state",
        json!({"on": true, "provider": "fake-live:demo", "fps": 2.0}),
    );
    let ev = c.pump(T).unwrap().unwrap();
    assert!(
        matches!(ev, freefall_client_core::protocol::BrainEvent::LiveState(ref l) if l.on && l.fps == Some(2.0)),
        "{ev:?}"
    );
    brain.say(
        "live.transcript",
        json!({"role": "user", "text": "hello", "final": true}),
    );
    let ev = c.pump(T).unwrap().unwrap();
    assert!(
        matches!(ev, freefall_client_core::protocol::BrainEvent::LiveTranscript(ref t) if t.text == "hello" && t.is_final == Some(true)),
        "{ev:?}"
    );
    brain.say(
        "live.activity",
        json!({"who": "agent", "active": false, "interrupted": true}),
    );
    let ev = c.pump(T).unwrap().unwrap();
    assert!(
        matches!(ev, freefall_client_core::protocol::BrainEvent::LiveActivity(ref a) if !a.active && a.interrupted == Some(true)),
        "{ev:?}"
    );
}

fn routine_plan() -> Value {
    json!({
        "request": "search for Jev",
        "target": "FixtureApp",
        "steps": [
            {"action": "type", "role": "AXSearchField", "label": "Search", "word": 2},
            {"action": "press", "role": "AXButton", "label": "Go"}
        ]
    })
}

fn routine_session(advertised: bool, private: bool, mode: Mode) -> (Client<MemTransport>, Brain, FakeHandles) {
    let (client_end, brain_end) = mem_pair();
    let (backends, handles) = fakes::backends(private.then_some(APP));
    let mut cfg = ClientConfig::new("freefall-test/0.1");
    cfg.mode = mode;
    if private {
        cfg.scope = CaptureScope::Private {
            display: 1,
            binding: APP,
            name: "FixtureApp".into(),
        };
    }
    cfg.routines = true;
    cfg.routines_catalog = vec![
        freefall_client_core::routines::validate("weekly report", &serde_json::from_value(routine_plan()).unwrap())
            .unwrap(),
    ];
    let mut brain = Brain(brain_end);
    let created = if advertised {
        json!({"session": "s_1", "brain": "freefall/0.2", "routines": true})
    } else {
        json!({"session": "s_1", "brain": "freefall/0.2"})
    };
    brain.say("session.created", created);
    let mut c = Client::new(cfg, client_end, backends);
    c.start(Duration::from_secs(1)).unwrap();
    (c, brain, handles)
}

#[test]
fn saved_routines_are_advertised_and_sent_only_after_session_created_says_yes() {
    // Advertised: `session.create` names the capability, then `routines.set`
    // carries the catalog right after `session.created`.
    let (mut c, mut brain, _h) = routine_session(true, true, Mode::DryRun);
    assert_eq!(brain.expect("session.create")["capabilities"][2], json!("routines"));
    let sent = brain.expect("routines.set");
    assert_eq!(sent["routines"][0]["name"], json!("weekly report"));
    assert_eq!(sent["routines"][0]["plan"]["steps"][0]["word"], json!(2));
    assert!(c.routines_advertised());
    // Replacing the catalog sends the new list; empty clears it.
    c.set_routines(Vec::new()).unwrap();
    assert_eq!(brain.expect("routines.set"), json!({"routines": []}));
    // The explicit Run button sets routine_only and never becomes a prompt.
    c.send_routine_text("weekly report").unwrap();
    assert_eq!(
        brain.expect("input.text.append"),
        json!({"text": "run weekly report", "routine_only": true})
    );
    // Pressing Esc twice is the stop path, not a routine.
    c.user_stop().unwrap();
    assert!(brain.expect("computer.input.nack").is_object());
    // A replay (task.activate) clears nothing wrongly and sends no routine.
    c.activate_task("s_1/3").unwrap();
    assert_eq!(brain.expect("task.activate"), json!({"task_id": 3}));

    // Not advertised: no `routines.set`, and an update is refused locally.
    let (mut c2, mut brain2, _h) = routine_session(false, true, Mode::DryRun);
    let create2 = brain2.expect("session.create");
    assert!(create2["capabilities"].as_array().unwrap().contains(&json!("routines")));
    assert!(!c2.routines_advertised());
    assert!(brain2.idle(), "no routines.set without session.created.routines");
    assert!(!c2.set_routines(Vec::new()).unwrap());
    assert!(brain2.idle());
    assert_eq!(c2.routine_candidate(), None);
}

#[test]
fn a_routine_candidate_is_only_offered_for_a_done_user_task_in_private_mode() {
    // Private mode + routines advertised: a done user task with a candidate
    // surfaces it; the first `active` marks the user's own request.
    let (mut c, mut brain, _h) = routine_session(true, true, Mode::DryRun);
    brain.expect("session.create");
    brain.expect("routines.set");
    c.send_text("search for Jev").unwrap();
    assert_eq!(brain.expect("input.text.append"), json!({"text": "search for Jev"}));
    brain.say(
        "task.updated",
        json!({"task_id": 1, "state": "active", "title": "search for Jev", "origin": "user"}),
    );
    c.pump(T).unwrap();
    assert_eq!(c.routine_candidate(), None);
    brain.say(
        "task.updated",
        json!({"task_id": 1, "state": "done", "title": "search for Jev", "origin": "user", "routine": routine_plan()}),
    );
    c.pump(T).unwrap();
    assert!(c.routine_candidate().is_some(), "a done user task offers its candidate");
    // Any later update clears it; a replay request is not a user task.
    brain.say(
        "task.updated",
        json!({"task_id": 2, "state": "active", "title": "replayed"}),
    );
    c.pump(T).unwrap();
    assert_eq!(c.routine_candidate(), None);
    brain.say(
        "task.updated",
        json!({"task_id": 2, "state": "done", "title": "replayed", "routine": routine_plan()}),
    );
    c.pump(T).unwrap();
    assert_eq!(
        c.routine_candidate(),
        None,
        "a task the user did not start never offers a routine"
    );
    // A model-added task (no matching user request) never offers one either.
    c.activate_task("s_1/9").unwrap();
    brain.expect("task.activate");
    brain.say(
        "task.updated",
        json!({"task_id": 9, "state": "done", "title": "model task", "origin": "model", "routine": routine_plan()}),
    );
    c.pump(T).unwrap();
    assert_eq!(c.routine_candidate(), None);

    // Full-screen: no candidate even for a user task.
    let (mut c3, mut brain3, _h) = routine_session(true, false, Mode::DryRun);
    brain3.expect("session.create");
    brain3.expect("routines.set");
    c3.send_text("search for Jev").unwrap();
    brain3.expect("input.text.append");
    brain3.say(
        "task.updated",
        json!({"task_id": 1, "state": "active", "title": "search for Jev"}),
    );
    c3.pump(T).unwrap();
    brain3.say(
        "task.updated",
        json!({"task_id": 1, "state": "done", "title": "search for Jev", "routine": routine_plan()}),
    );
    c3.pump(T).unwrap();
    assert_eq!(c3.routine_candidate(), None, "full-screen sessions never save routines");

    // Guide never offers a routine.
    let (mut c4, mut brain4, _h) = routine_session(true, true, Mode::Guide);
    brain4.expect("session.create");
    brain4.expect("routines.set");
    c4.send_text("explain this").unwrap();
    brain4.expect("input.text.append");
    brain4.say(
        "task.updated",
        json!({"task_id": 1, "state": "active", "title": "explain this"}),
    );
    c4.pump(T).unwrap();
    brain4.say(
        "task.updated",
        json!({"task_id": 1, "state": "done", "title": "explain this", "routine": routine_plan()}),
    );
    c4.pump(T).unwrap();
    assert_eq!(c4.routine_candidate(), None);
}

#[test]
fn app_notes_off_and_the_confirmation_countdown_cap_reach_the_wire() {
    let (client_end, brain_end) = mem_pair();
    let (backends, _h) = fakes::backends(None);
    let mut cfg = ClientConfig::new("freefall-test/0.1");
    cfg.app_notes = false;
    cfg.confirm_countdown_s = Some(3.0);
    cfg.confirm = ConfirmPolicy::Ask;
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "freefall/0.2"}));
    let mut c = Client::new(cfg, client_end, backends);
    c.start(Duration::from_secs(1)).unwrap();
    let create = brain.expect("session.create");
    assert_eq!(create["app_notes"], json!(false));
    // Default (on): the field is absent.
    let (client_end, brain_end) = mem_pair();
    let (backends, _h) = fakes::backends(None);
    let mut cfg = ClientConfig::new("freefall-test/0.1");
    cfg.app_notes = true;
    let mut brain2 = Brain(brain_end);
    brain2.say("session.created", json!({"session": "s_1", "brain": "freefall/0.2"}));
    let mut c2 = Client::new(cfg, client_end, backends);
    c2.start(Duration::from_secs(1)).unwrap();
    let create2 = brain2.expect("session.create");
    assert!(create2.get("app_notes").is_none());

    // A 60 s brain countdown is capped to the Settings 3 s and times out as no.
    brain.say(
        "confirm.request",
        json!({"confirm_id": "k1", "summary": "press return (send)", "countdown_s": 60}),
    );
    c.pump(T).unwrap();
    let pending = c.pending_confirm().unwrap().clone();
    assert_eq!(pending.countdown_s, 3.0, "the Settings cap wins over the brain's 60 s");
    assert!((pending.remaining - 3.0).abs() < 0.2, "{}", pending.remaining);
    c.send_state(vec![], Point { x: 0.0, y: 0.0 }, None).unwrap();
    brain.expect("client.state");
    std::thread::sleep(Duration::from_millis(3200));
    assert!(c.pending_confirm().is_none(), "expired after the capped wait");
    assert_eq!(
        brain.expect("confirm.reply"),
        json!({"confirm_id": "k1", "approved": false})
    );
}

#[test]
fn the_pointer_tolerance_changes_takeover_on_the_running_session_and_spoken_requests_set_spoken() {
    // Assistive tolerance: 3 moves in 0.5 s covering 48 points. Drift under
    // 48 points is ignored; a deliberate move interrupts and NACKs the queue.
    let (mut c, mut brain, _h) = drive_session();
    c.set_pointer_tolerance(freefall_client_core::safety::PointerTolerance::Assistive);
    // A command in flight (a wait) so the pointer motion counts as takeover.
    brain.say("computer.commands", json!({"cmds": [cmd("c1", "wait 5000")]}));
    c.pump(T).unwrap();
    assert!(brain.idle(), "the wait holds the queue");
    let mv = |t: f64, x: f64, y: f64| UserEvent {
        kind: UserEventKind::MouseMove,
        tag: 0,
        t,
        x: Some(x),
        y: Some(y),
    };
    // Drift: three moves within 20 points: no interrupt, nothing NACKed.
    assert_eq!(c.on_user_event(mv(1.0, 100.0, 100.0)).unwrap(), Decision::Ignore);
    assert_eq!(c.on_user_event(mv(1.05, 110.0, 100.0)).unwrap(), Decision::Ignore);
    assert_eq!(c.on_user_event(mv(1.1, 120.0, 100.0)).unwrap(), Decision::Ignore);
    assert!(brain.idle());
    // A deliberate move (60 points from the oldest in the window): interrupt.
    assert_eq!(c.on_user_event(mv(1.2, 160.0, 100.0)).unwrap(), Decision::Interrupt);
    assert_eq!(brain.expect("computer.input.nack")["scope"], json!("user-input"));
    // The interrupted wait's result follows the NACK.
    assert_eq!(
        brain.expect("computer.command.results")["results"][0]["error"],
        json!("bad_command: interrupted by the user")
    );
    // A brain request with spoken:true is never combined with replay/routine_only;
    // the client sends exactly {"text", "spoken": true}.
    c.send_spoken("open the browser").unwrap();
    assert_eq!(
        brain.expect("input.text.append"),
        json!({"text": "open the browser", "spoken": true})
    );
}

fn private_routine_session() -> (Client<MemTransport>, Brain, FakeHandles) {
    let (client_end, brain_end) = mem_pair();
    let (backends, handles) = fakes::backends(Some(APP));
    let mut cfg = ClientConfig::new("freefall-test/0.1");
    cfg.mode = Mode::DryRun;
    cfg.scope = CaptureScope::Private {
        display: 1,
        binding: APP,
        name: "FixtureApp".into(),
    };
    cfg.routines = true;
    cfg.routines_catalog = vec![
        freefall_client_core::routines::validate("weekly report", &serde_json::from_value(routine_plan()).unwrap())
            .unwrap(),
    ];
    let mut brain = Brain(brain_end);
    brain.say(
        "session.created",
        json!({"session": "s_1", "brain": "freefall/0.2", "routines": true}),
    );
    let mut c = Client::new(cfg, client_end, backends);
    c.start(Duration::from_secs(1)).unwrap();
    (c, brain, handles)
}

#[test]
fn a_routine_candidate_survives_its_task_until_a_later_task_clears_it() {
    let (mut c, mut brain, _h) = private_routine_session();
    assert_eq!(brain.expect("session.create")["capabilities"][2], json!("routines"));
    brain.expect("routines.set");
    c.send_text("search for Jev").unwrap();
    brain.expect("input.text.append");
    brain.say(
        "task.updated",
        json!({"task_id": 1, "state": "active", "title": "search for Jev", "origin": "user"}),
    );
    c.pump(T).unwrap();
    brain.say(
        "task.updated",
        json!({"task_id": 1, "state": "done", "title": "search for Jev", "origin": "user", "routine": routine_plan()}),
    );
    c.pump(T).unwrap();
    assert!(c.routine_candidate().is_some());
    // A plain queued task update (another task active) clears the finished one's candidate.
    brain.say(
        "task.updated",
        json!({"task_id": 2, "state": "active", "title": "next switch"}),
    );
    c.pump(T).unwrap();
    assert_eq!(c.routine_candidate(), None);
    // A routine replay (`run weekly report`, routine_only) is still a user request.
    c.send_routine_text("weekly report").unwrap();
    assert_eq!(
        brain.expect("input.text.append"),
        json!({"text": "run weekly report", "routine_only": true})
    );
}
