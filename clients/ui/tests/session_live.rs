//! The UI's session thread against a stub WebSocket brain (loopback only, no
//! model, no key, fake OS backends): connect, consent before any frame, a
//! task with a step, an overlay point, a confirmation answered from the UI,
//! and the stop command.

use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use freefall_client_core::fakes;
use freefall_client_core::protocol::{encode, ev};
use freefall_client_core::session::Client;
use freefall_client_core::transport::WsTransport;
use freefall_ui::session_thread::{self, OpenFn, Opened, SessionSpec, UiCmd, UiMsg};
use serde_json::{Value, json};
use tungstenite::Message;

fn stub_brain(script: Vec<(String, Value)>) -> (String, std::thread::JoinHandle<Vec<(String, Value)>>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}/v1/session", listener.local_addr().unwrap());
    let handle = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
        let mut ws = tungstenite::accept(stream).unwrap();
        let mut seen = Vec::new();
        let mut sent_created = false;
        let mut answers = script.into_iter();
        while let Ok(msg) = ws.read() {
            match msg {
                Message::Binary(_) => {
                    seen.push(("media".into(), json!(null)));
                }
                Message::Text(text) => {
                    let v: Value = serde_json::from_str(&text).unwrap();
                    let kind = v["type"].as_str().unwrap_or_default().to_string();
                    let data = v["data"].clone();
                    seen.push((kind.clone(), data.clone()));
                    if kind == ev::SESSION_CREATE && !sent_created {
                        sent_created = true;
                        ws.send(Message::text(encode(
                            ev::SESSION_CREATED,
                            Some("s_1"),
                            0.0,
                            1,
                            &json!({"session":"s_1","brain":"freefall/0.3","provider":"fake:demo","decider":"local","stt":"off","routines":true}),
                        )))
                        .unwrap();
                        continue;
                    }
                    if kind == ev::INPUT_TEXT_APPEND {
                        // The scripted brain events after a task request.
                        for (ev_name, payload) in answers.by_ref() {
                            ws.send(Message::text(encode(&ev_name, Some("s_1"), 1.0, 2, &payload)))
                                .unwrap();
                            // Give the client a moment to answer an Ask confirm.
                            if ev_name == ev::CONFIRM_REQUEST {
                                let deadline = Instant::now() + Duration::from_secs(5);
                                while Instant::now() < deadline {
                                    match ws.read() {
                                        Ok(Message::Text(t)) => {
                                            let r: Value = serde_json::from_str(&t).unwrap();
                                            seen.push((r["type"].as_str().unwrap().into(), r["data"].clone()));
                                            if r["type"] == ev::CONFIRM_REPLY {
                                                break;
                                            }
                                        }
                                        Ok(Message::Binary(_)) => seen.push(("media".into(), json!(null))),
                                        _ => break,
                                    }
                                }
                            }
                        }
                        // End the task after the script ran.
                        ws.send(Message::text(encode(
                            ev::TASK_UPDATED,
                            Some("s_1"),
                            2.0,
                            50,
                            &json!({"task_id": 1, "state": "done", "title": "hello"}),
                        )))
                        .unwrap();
                        continue;
                    }
                    if kind == ev::INPUT_NACK {
                        break;
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
        seen
    });
    (url, handle)
}

fn spec(url: &str, name: &str) -> SessionSpec {
    let dir = std::env::temp_dir().join(format!("freefall-ui-consent-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    SessionSpec {
        brain_url: url.into(),
        mode: freefall_client_core::protocol::Mode::DryRun,
        drive_consent: false,
        private_app: None,
        confirmations: true,
        interactive: true,
        consent_path: Some(dir.join("client-consent.json")),
        provider: None,
        stt: None,
        stt_language: None,
        decider: None,
        env: Vec::new(),
        draw_paused: false,
        memory: String::new(),
        draw_visible: false,
        voice_out: false,
        hide_own_overlay: true,
        routines: Vec::new(),
        app_notes: true,
        confirm_countdown: None,
        pointer_tolerance: freefall_client_core::safety::PointerTolerance::Standard,
    }
}

fn opener(url: String) -> OpenFn {
    Box::new(
        move |spec: &SessionSpec, log: &mut dyn FnMut(String)| -> Result<Opened, String> {
            let t = WsTransport::connect(&url, Duration::from_secs(5))?;
            let cfg = session_thread::client_config("freefall-test/0.1", spec);
            let (backends, _h) = fakes::backends(None);
            log("opened".into());
            Ok(Opened {
                client: Client::new(cfg, t, backends),
                monitor: None,
                keep: None,
                notes: Vec::new(),
            })
        },
    )
}

#[test]
fn consent_then_task_steps_overlay_and_confirm_flow_through_the_session() {
    let script: Vec<(String, Value)> = vec![
        (
            ev::TASK_UPDATED.to_string(),
            json!({"task_id": 1, "state": "active", "title": "hello"}),
        ),
        (
            ev::LABEL_UPDATED.to_string(),
            json!({"label": "Working", "detail": "Click the field"}),
        ),
        (
            ev::COMMANDS.to_string(),
            json!({"cmds": [
                {"cmd_id": "c1", "line": "click 100 100", "frame_seq": 1, "mode": "dry-run"},
                {"cmd_id": "c2", "line": "point 200 300 \"Search\"", "frame_seq": 1, "mode": "dry-run"},
                {"cmd_id": "c3", "line": "say \"hi\"", "frame_seq": 1, "mode": "dry-run"},
                {"cmd_id": "c4", "line": "box 20 30 100 40 \"Save\" @b keep", "frame_seq": 1, "mode": "dry-run"},
                {"cmd_id": "c5", "line": "erase @b", "frame_seq": 1, "mode": "dry-run"}
            ]}),
        ),
        (
            ev::CONFIRM_REQUEST.to_string(),
            json!({"confirm_id": "k1", "cmd_id": "c1", "summary": "press return (send)", "countdown_s": 30}),
        ),
        (
            ev::SAFETY_STARTED.to_string(),
            json!({"cmd_id": "c1", "target": {"x": 100, "y": 100, "display": 1}, "frame_seq": 1}),
        ),
    ];
    let (url, brain) = stub_brain(script);
    let s = spec(&url, "flow");
    let (ui_tx, ui_rx) = channel();
    let (cmd_tx, cmd_rx) = channel();
    let thread = std::thread::spawn(move || {
        session_thread::run_session(s, opener(url), ui_tx, cmd_rx, || {});
    });

    let mut got: Vec<UiMsg> = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut asked = false;
    while Instant::now() < deadline && !asked {
        if let Ok(m) = ui_rx.recv_timeout(Duration::from_millis(200)) {
            if let UiMsg::NeedsConsent(who) = &m {
                // A scripted (offline) provider names no hosted service.
                assert!(who.is_empty() || who.iter().any(|w| w.contains("the brain")), "{who:?}");
                asked = true;
            }
            got.push(m);
        }
    }
    assert!(asked, "consent was asked: {got:?}");
    cmd_tx.send(UiCmd::AcceptConsent).unwrap();
    cmd_tx.send(UiCmd::Text("hello".into())).unwrap();

    let mut saw_active = false;
    let mut saw_working = false;
    let mut saw_overlay_point = false;
    let mut saw_confirm = None;
    let mut saw_done_steps = 0usize;
    let mut saw_draw = false;
    let mut saw_erase = false;
    let mut drawn_spec = None;
    while Instant::now() < deadline {
        let Ok(m) = ui_rx.recv_timeout(Duration::from_millis(300)) else {
            if saw_confirm.is_some() && saw_done_steps >= 2 && saw_overlay_point {
                break;
            }
            continue;
        };
        match &m {
            UiMsg::Event(freefall_client_core::protocol::BrainEvent::TaskUpdated(t)) if t.state == "active" => {
                saw_active = true;
            }
            UiMsg::Event(freefall_client_core::protocol::BrainEvent::Label(l)) if l.label == "Working" => {
                saw_working = true;
            }
            UiMsg::Overlay(evs) => {
                if evs.iter().any(|e| {
                    matches!(
                        &e.mark,
                        freefall_client_core::session::OverlayMark::Point { label: Some(l), .. } if l == "Search"
                    )
                }) {
                    saw_overlay_point = true;
                }
                for e in evs {
                    match &e.mark {
                        freefall_client_core::session::OverlayMark::Draw { spec, place, .. } => {
                            saw_draw = true;
                            drawn_spec = Some(((**spec).clone(), (**place).clone()));
                        }
                        freefall_client_core::session::OverlayMark::Erase { id } if id == "b" => saw_erase = true,
                        _ => {}
                    }
                }
            }
            UiMsg::Confirm(Some(c)) => {
                saw_confirm = Some(c.clone());
                std::thread::sleep(Duration::from_millis(600));
                cmd_tx.send(UiCmd::Confirm { approved: true }).unwrap();
            }
            UiMsg::Done(lines) => saw_done_steps += lines.len(),
            _ => {}
        }
        got.push(m);
    }
    assert!(saw_active, "task started: {got:?}");
    assert!(saw_working, "working label: {got:?}");
    assert!(saw_overlay_point, "point mark became an OverlayEvent: {got:?}");
    assert!(saw_done_steps >= 5, "steps recorded: {got:?}");
    assert!(saw_draw, "a draw line became a Draw overlay mark: {got:?}");
    let (spec, place) = drawn_spec.expect("the box's spec");
    assert_eq!(spec.shape, freefall_client_core::draw::DrawShape::Box);
    assert_eq!(spec.text.as_deref(), Some("Save"));
    // The fake display is 1280x800 and the frame maps 1:1: the box keeps its pixels.
    assert_eq!(place.rect, [20.0, 30.0, 100.0, 40.0]);
    assert!(saw_erase, "erase @b became an Erase mark: {got:?}");
    assert!(
        saw_confirm.as_ref().is_some_and(|c| c.summary == "press return (send)"),
        "the ask policy surfaced the confirmation: {got:?}"
    );
    let _ = cmd_tx.send(UiCmd::Shutdown);
    thread.join().unwrap();
    let seen = brain.join().unwrap();
    let has_media = seen.iter().any(|(k, _)| k == "media");
    assert!(has_media, "a frame was sent after consent");
    let reply = seen
        .iter()
        .find(|(k, _)| k == ev::CONFIRM_REPLY)
        .expect("the approval was sent");
    assert_eq!(reply.1["approved"], json!(true));
    assert_eq!(reply.1["confirm_id"], json!("k1"));
    // The UI session advertises the full draw set.
    let create = seen
        .iter()
        .find(|(k, _)| k == ev::SESSION_CREATE)
        .expect("session.create");
    assert!(
        create.1["capabilities"].as_array().unwrap().contains(&json!("draw")),
        "{create:?}"
    );
}

#[test]
fn no_frame_or_text_goes_to_the_brain_before_consent() {
    let (url, brain) = stub_brain(vec![]);
    let s = spec(&url, "pre");
    let (ui_tx, ui_rx) = channel();
    let (cmd_tx, cmd_rx) = channel();
    let thread = std::thread::spawn(move || {
        session_thread::run_session(s, opener(url), ui_tx, cmd_rx, || {});
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut asked = false;
    while Instant::now() < deadline && !asked {
        if let Ok(UiMsg::NeedsConsent(_)) = ui_rx.recv_timeout(Duration::from_millis(200)) {
            asked = true;
        }
    }
    assert!(asked);
    cmd_tx.send(UiCmd::Text("hello".into())).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    cmd_tx.send(UiCmd::Shutdown).unwrap();
    thread.join().unwrap();
    let seen = brain.join().unwrap();
    assert!(
        !seen.iter().any(|(k, _)| k == "media" || k == ev::INPUT_TEXT_APPEND),
        "no capture or request before consent: {:?}",
        seen.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>()
    );
}

#[test]
fn settings_for_the_brain_are_arguments_and_env_only_and_a_restart_uses_them() {
    // The opener receives the spec: model and voice as flags, the key as an
    // environment pair (never an argument), and the session create carries
    // `--app-provider`'s model name only as the session setup; the key is
    // never on the wire.
    let (url, brain) = stub_brain(vec![]);
    let mut s = spec(&url, "opts");
    s.provider = Some("openrouter:anthropic/claude-haiku-5.5".into());
    s.stt = Some("whisper-local".into());
    s.stt_language = Some("en".into());
    s.decider = Some("local".into());
    s.env = vec![("OPENROUTER_API_KEY".into(), "sk-secret-value".into())];
    let env_seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<(String, String)>::new()));
    let seen2 = env_seen.clone();
    let open: OpenFn = Box::new(
        move |spec: &SessionSpec, _log: &mut dyn FnMut(String)| -> Result<Opened, String> {
            let mut out = seen2.lock().unwrap();
            for (k, v) in &spec.env {
                out.push((k.clone(), v.clone()));
            }
            assert_eq!(spec.provider.as_deref(), Some("openrouter:anthropic/claude-haiku-5.5"));
            assert_eq!(spec.stt.as_deref(), Some("whisper-local"));
            let t = WsTransport::connect(&url, Duration::from_secs(5))?;
            let cfg = session_thread::client_config("freefall-test/0.1", spec);
            let (backends, _h) = fakes::backends(None);
            Ok(Opened {
                client: Client::new(cfg, t, backends),
                monitor: None,
                keep: None,
                notes: Vec::new(),
            })
        },
    );
    let (ui_tx, ui_rx) = channel();
    let (cmd_tx, cmd_rx) = channel();
    let thread = std::thread::spawn(move || {
        session_thread::run_session(s, open, ui_tx, cmd_rx, || {});
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut consent = false;
    while Instant::now() < deadline && !consent {
        if let Ok(UiMsg::NeedsConsent(_)) = ui_rx.recv_timeout(Duration::from_millis(200)) {
            consent = true;
        }
    }
    assert!(consent);
    let _ = cmd_tx.send(UiCmd::Shutdown);
    thread.join().unwrap();
    let wire = brain.join().unwrap();
    assert_eq!(
        *env_seen.lock().unwrap(),
        vec![("OPENROUTER_API_KEY".to_string(), "sk-secret-value".to_string())]
    );
    // The key never went on the wire: no event carries it.
    for (kind, data) in &wire {
        assert!(!data.to_string().contains("sk-secret-value"), "{kind}: {data}");
    }
}

#[test]
fn push_to_talk_chunks_reach_the_brain_as_audio_in_media_and_an_end_event() {
    // A scripted brain that records media kinds and audio end events.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}/v1/session", listener.local_addr().unwrap());
    let brain = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
        let mut ws = tungstenite::accept(stream).unwrap();
        let mut audio_frames = 0usize;
        let mut audio_bytes = 0usize;
        let mut end = None;
        let mut saw_backend = None;
        while let Ok(msg) = ws.read() {
            match msg {
                Message::Binary(b) => {
                    if b.first() == Some(&2) {
                        audio_frames += 1;
                        audio_bytes += b.len() - 13;
                    }
                }
                Message::Text(t) => {
                    let v: Value = serde_json::from_str(&t).unwrap();
                    let kind = v["type"].as_str().unwrap_or_default().to_string();
                    if kind == ev::SESSION_CREATE {
                        ws.send(Message::text(encode(
                            ev::SESSION_CREATED,
                            Some("s_1"),
                            0.0,
                            1,
                            &json!({"session":"s_1","brain":"freefall/0.3","provider":"fake:demo","decider":"local","stt":"fake:search"}),
                        )))
                        .unwrap();
                    } else if kind == ev::INPUT_TEXT_APPEND {
                        saw_backend = Some(v["data"].clone());
                    } else if kind == ev::INPUT_AUDIO_END {
                        end = Some(v["data"].clone());
                        break;
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
        (audio_frames, audio_bytes, end, saw_backend)
    });
    let s = spec(&url, "audio");
    let (ui_tx, ui_rx) = channel();
    let (cmd_tx, cmd_rx) = channel();
    let thread = std::thread::spawn(move || {
        session_thread::run_session(s, opener(url), ui_tx, cmd_rx, || {});
    });
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut connected = false;
    while Instant::now() < deadline && !connected {
        if let Ok(UiMsg::NeedsConsent(_)) = ui_rx.recv_timeout(Duration::from_millis(200)) {
            connected = true;
        }
    }
    assert!(connected);
    cmd_tx.send(UiCmd::AcceptConsent).unwrap();
    // Two 40 ms chunks (960 samples each) and the end with the pointer.
    cmd_tx.send(UiCmd::Audio(vec![7u8; 960 * 2])).unwrap();
    cmd_tx.send(UiCmd::Audio(vec![7u8; 960 * 2])).unwrap();
    cmd_tx.send(UiCmd::AudioEnd { x: 10.0, y: 20.0 }).unwrap();
    let (audio_frames, audio_bytes, end, _) = brain.join().unwrap();
    assert_eq!(audio_frames, 2, "two audio_in media frames");
    assert_eq!(audio_bytes, 2 * 960 * 2);
    assert_eq!(end, Some(json!({"pointer": {"x": 10.0, "y": 20.0}})));
    let _ = cmd_tx.send(UiCmd::Shutdown);
    thread.join().unwrap();
}

#[test]
fn audio_is_not_sent_before_consent() {
    let (url, brain) = stub_brain(vec![]);
    let s = spec(&url, "audio-pre");
    let (ui_tx, ui_rx) = channel();
    let (cmd_tx, cmd_rx) = channel();
    let thread = std::thread::spawn(move || {
        session_thread::run_session(s, opener(url), ui_tx, cmd_rx, || {});
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut asked = false;
    while Instant::now() < deadline && !asked {
        if let Ok(UiMsg::NeedsConsent(_)) = ui_rx.recv_timeout(Duration::from_millis(200)) {
            asked = true;
        }
    }
    assert!(asked);
    cmd_tx.send(UiCmd::Audio(vec![1u8; 1920])).unwrap();
    cmd_tx.send(UiCmd::AudioEnd { x: 1.0, y: 2.0 }).unwrap();
    std::thread::sleep(Duration::from_millis(400));
    cmd_tx.send(UiCmd::Shutdown).unwrap();
    thread.join().unwrap();
    let seen = brain.join().unwrap();
    assert!(seen.iter().any(|(k, _)| k == ev::SESSION_CREATE), "connected: {seen:?}");
    for (k, _) in &seen {
        assert_ne!(k, ev::INPUT_AUDIO_END, "no audio end before consent");
        assert_ne!(k, "media", "no media (frames or audio) before consent");
    }
}

#[test]
fn memory_context_goes_to_the_brain_only_after_consent_and_live_voice_frames_reach_the_ui() {
    // A stub brain that records memory.set and sends a voice_out frame once
    // live.start arrives.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}/v1/session", listener.local_addr().unwrap());
    let brain = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
        let mut ws = tungstenite::accept(stream).unwrap();
        let mut memory = Vec::new();
        let mut live_start = None;
        let mut saw_memory_after_consent = false;
        loop {
            match ws.read() {
                Ok(Message::Text(t)) => {
                    let v: Value = serde_json::from_str(&t).unwrap();
                    let kind = v["type"].as_str().unwrap_or_default().to_string();
                    match kind.as_str() {
                        ev::SESSION_CREATE => {
                            ws.send(Message::text(encode(
                                ev::SESSION_CREATED,
                                Some("s_1"),
                                0.0,
                                1,
                                &json!({"session":"s_1","brain":"freefall/0.3","provider":"fake:demo","decider":"local","stt":"off","routines":true}),
                            )))
                            .unwrap();
                        }
                        ev::MEMORY_SET => {
                            memory.push(v["data"]["text"].as_str().unwrap_or_default().to_string());
                        }
                        ev::INPUT_TEXT_APPEND => {
                            // After a typed request, consent must have been accepted.
                            saw_memory_after_consent = true;
                        }
                        ev::LIVE_START => {
                            live_start = Some(v["data"].clone());
                            ws.send(Message::text(encode(
                                ev::LIVE_STATE,
                                Some("s_1"),
                                1.0,
                                2,
                                &json!({"on": true, "provider": "fake-live:demo", "fps": 2.0}),
                            )))
                            .unwrap();
                            // A voice_out media frame: PCM16 24 kHz mono.
                            ws.send(Message::Binary(
                                freefall_client_core::media::encode(
                                    freefall_client_core::media::MediaKind::VoiceOut,
                                    1.0,
                                    1,
                                    &[9u8, 8, 7, 6],
                                )
                                .into(),
                            ))
                            .unwrap();
                        }
                        ev::LIVE_STOP => break,
                        _ => {}
                    }
                }
                Ok(Message::Binary(_)) => {}
                Ok(Message::Close(_)) | Err(_) => break,
                _ => {}
            }
        }
        (memory, live_start, saw_memory_after_consent)
    });
    let mut s = spec(&url, "live-mem");
    s.memory = "Recent tasks (newest first): open mail".into();
    s.voice_out = true;
    let (ui_tx, ui_rx) = channel();
    let (cmd_tx, cmd_rx) = channel();
    let thread = std::thread::spawn(move || {
        session_thread::run_session(s, opener(url), ui_tx, cmd_rx, || {});
    });
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut asked = false;
    while Instant::now() < deadline && !asked {
        if let Ok(UiMsg::NeedsConsent(_)) = ui_rx.recv_timeout(Duration::from_millis(200)) {
            asked = true;
        }
    }
    assert!(asked, "consent was asked");
    // Nothing is sent before the user accepts: memory waits too.
    std::thread::sleep(Duration::from_millis(300));
    cmd_tx.send(UiCmd::AcceptConsent).unwrap();
    cmd_tx.send(UiCmd::Text("hello".into())).unwrap();
    cmd_tx
        .send(UiCmd::StartLive {
            provider: Some("fake-live:demo".into()),
            speak: true,
        })
        .unwrap();
    let mut saw_live = false;
    let mut saw_voice = Vec::new();
    while Instant::now() < deadline && !(saw_live && !saw_voice.is_empty()) {
        match ui_rx.recv_timeout(Duration::from_millis(200)) {
            Ok(UiMsg::Event(freefall_client_core::protocol::BrainEvent::LiveState(l))) if l.on => saw_live = true,
            Ok(UiMsg::Voice(frames)) => saw_voice.extend(frames),
            Ok(_) => {}
            Err(_) => {}
        }
    }
    assert!(saw_live, "live.state reached the UI");
    assert_eq!(saw_voice, vec![vec![9u8, 8, 7, 6]], "voice_out reached the UI");
    cmd_tx.send(UiCmd::StopLive).unwrap();
    let (memory, live_start, saw_memory_after_consent) = brain.join().unwrap();
    assert!(saw_memory_after_consent, "the request and memory came after consent");
    assert!(
        memory.iter().any(|m| m.contains("open mail")),
        "memory context was sent: {memory:?}"
    );
    assert_eq!(
        live_start,
        Some(json!({"provider": "fake-live:demo", "speak": true})),
        "live.start carries the provider and speak flag"
    );
    let _ = cmd_tx.send(UiCmd::Shutdown);
    thread.join().unwrap();
}

#[test]
fn the_saved_routines_catalog_goes_out_only_after_consent_and_the_run_button_sets_routine_only() {
    // A stub brain that advertises routines and records routines.set and
    // input.text.append.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}/v1/session", listener.local_addr().unwrap());
    let brain = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
        let mut ws = tungstenite::accept(stream).unwrap();
        let mut sets = Vec::new();
        let mut texts = Vec::new();
        let mut create = None;
        loop {
            match ws.read() {
                Ok(Message::Text(t)) => {
                    let v: Value = serde_json::from_str(&t).unwrap();
                    let kind = v["type"].as_str().unwrap_or_default().to_string();
                    match kind.as_str() {
                        ev::SESSION_CREATE => {
                            create = Some(v["data"].clone());
                            ws.send(Message::text(encode(
                                ev::SESSION_CREATED,
                                Some("s_1"),
                                0.0,
                                1,
                                &json!({"session":"s_1","brain":"freefall/0.3","provider":"fake:demo","decider":"local","stt":"off","routines":true}),
                            )))
                            .unwrap();
                        }
                        ev::ROUTINES_SET => sets.push(v["data"].clone()),
                        ev::INPUT_TEXT_APPEND => {
                            texts.push(v["data"].clone());
                            if texts.len() >= 2 {
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                Ok(Message::Binary(_)) => {}
                Ok(Message::Close(_)) | Err(_) => break,
                _ => {}
            }
        }
        (create, sets, texts)
    });
    let mut s = spec(&url, "routines");
    s.routines = vec![
        freefall_client_core::routines::validate(
            "weekly report",
            &serde_json::from_value(json!({
                "request": "search for Jev",
                "target": "FixtureApp",
                "steps": [{"action": "press", "role": "AXButton", "label": "Go"}]
            }))
            .unwrap(),
        )
        .unwrap(),
    ];
    s.app_notes = false;
    s.confirm_countdown = Some(5.0);
    let (ui_tx, ui_rx) = channel();
    let (cmd_tx, cmd_rx) = channel();
    let thread = std::thread::spawn(move || {
        session_thread::run_session(s, opener(url), ui_tx, cmd_rx, || {});
    });
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut asked = false;
    while Instant::now() < deadline && !asked {
        if let Ok(UiMsg::NeedsConsent(_)) = ui_rx.recv_timeout(Duration::from_millis(200)) {
            asked = true;
        }
    }
    assert!(asked);
    // Before consent the catalog is not sent either (it holds the user's own requests).
    std::thread::sleep(Duration::from_millis(300));
    cmd_tx.send(UiCmd::AcceptConsent).unwrap();
    cmd_tx.send(UiCmd::RunRoutine("weekly report".into())).unwrap();
    cmd_tx.send(UiCmd::SetRoutines(Vec::new())).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    cmd_tx.send(UiCmd::Text("hello".into())).unwrap();
    let (create, sets, texts) = brain.join().unwrap();
    let create = create.expect("session.create");
    let caps: Vec<&str> = create["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(caps.contains(&"routines"), "{caps:?}");
    assert_eq!(create["app_notes"], json!(false));
    assert_eq!(
        sets.first().and_then(|s| s["routines"][0]["name"].as_str()),
        Some("weekly report"),
        "the catalog arrives after consent: {sets:?}"
    );
    assert!(
        sets.iter()
            .any(|s| s["routines"].as_array().is_some_and(|a| a.is_empty())),
        "the replaced catalog (empty) is sent: {sets:?}"
    );
    assert_eq!(
        texts[0],
        json!({"text": "run weekly report", "routine_only": true}),
        "the Run button sets routine_only"
    );
    let _ = cmd_tx.send(UiCmd::Shutdown);
    thread.join().unwrap();
}

#[test]
fn pointer_tolerance_and_the_speech_fallback_command_reach_the_session() {
    // A stub brain that records the audio end, sends an `audio` error with
    // `speech_fallback` (the brain could not transcribe), and records any
    // spoken request the app makes on its own. It stops on shutdown.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}/v1/session", listener.local_addr().unwrap());
    let brain = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
        let mut ws = tungstenite::accept(stream).unwrap();
        let mut spoken = None;
        let mut audio_frames = 0usize;
        let mut created = None;
        while let Ok(msg) = ws.read() {
            match msg {
                Message::Binary(b) => {
                    if b.first() == Some(&2) {
                        audio_frames += 1;
                    }
                }
                Message::Text(t) => {
                    let v: Value = serde_json::from_str(&t).unwrap();
                    let kind = v["type"].as_str().unwrap_or_default().to_string();
                    match kind.as_str() {
                        ev::SESSION_CREATE => {
                            created = Some(v["data"].clone());
                            ws.send(Message::text(encode(
                                ev::SESSION_CREATED,
                                Some("s_1"),
                                0.0,
                                1,
                                &json!({"session":"s_1","brain":"freefall/0.3","provider":"fake:demo","decider":"local","stt":"off"}),
                            )))
                            .unwrap();
                        }
                        ev::INPUT_AUDIO_END => {
                            // The brain could not transcribe: ask for the
                            // app's own copy (speech_fallback).
                            ws.send(Message::text(encode(
                                ev::ERROR,
                                Some("s_1"),
                                1.0,
                                2,
                                &json!({"code":"audio","message":"No key for speech","speech_fallback":true}),
                            )))
                            .unwrap();
                        }
                        ev::INPUT_TEXT_APPEND if v["data"].get("spoken") == Some(&json!(true)) => {
                            spoken = Some(v["data"].clone());
                        }
                        ev::INPUT_NACK => break,
                        _ => {}
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
        (created, audio_frames, spoken)
    });
    let s = spec(&url, "fallback");
    let (ui_tx, ui_rx) = channel();
    let (cmd_tx, cmd_rx) = channel();
    let thread = std::thread::spawn(move || {
        session_thread::run_session(s, opener(url), ui_tx, cmd_rx, || {});
    });
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut asked = false;
    while Instant::now() < deadline && !asked {
        if let Ok(UiMsg::NeedsConsent(_)) = ui_rx.recv_timeout(Duration::from_millis(200)) {
            asked = true;
        }
    }
    assert!(asked);
    cmd_tx.send(UiCmd::AcceptConsent).unwrap();
    // Push to talk: two chunks, then the end; the brain asks for the fallback.
    cmd_tx.send(UiCmd::Audio(vec![5u8; 960 * 2])).unwrap();
    cmd_tx.send(UiCmd::Audio(vec![5u8; 960 * 2])).unwrap();
    cmd_tx.send(UiCmd::AudioEnd { x: 1.0, y: 2.0 }).unwrap();
    // Let the error and any fallback run, then stop the session.
    let until = Instant::now() + Duration::from_millis(800);
    let mut notes = Vec::new();
    while Instant::now() < until {
        if let Ok(UiMsg::Note(n)) = ui_rx.recv_timeout(Duration::from_millis(50)) {
            notes.push(n);
        }
    }
    cmd_tx
        .send(UiCmd::SetPointerTolerance(
            freefall_client_core::safety::PointerTolerance::Assistive,
        ))
        .unwrap();
    cmd_tx.send(UiCmd::Stop).unwrap();
    cmd_tx.send(UiCmd::Shutdown).unwrap();
    thread.join().unwrap();
    let (created, audio_frames, spoken) = brain.join().unwrap();
    assert_eq!(audio_frames, 2);
    // No fabricated transcript: on Linux there is no on-device recognizer (a
    // plain note says to pick a model), and Windows' recognizer hears nothing
    // in silence. Either way no spoken request goes out.
    assert_eq!(spoken, None, "no fabricated transcript: {spoken:?}");
    #[cfg(not(windows))]
    assert!(
        notes
            .iter()
            .any(|n| n.contains("no built-in speech recognition") || n.contains("speech:")),
        "{notes:?}"
    );
    let create = created.expect("session.create");
    assert!(
        create.get("pointer_tolerance").is_none(),
        "the tolerance is client-side only, not on the wire"
    );
}
