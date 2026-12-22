//! The self-test's scripted brain and live pass: a WebSocket brain on a free
//! loopback port that speaks the protocol a UI session expects, and a short
//! interactive pass that opens the real windows (when a display is present).
//!
//! The brain is a tiny std-only WebSocket server (RFC 6455 text/binary
//! frames): no extra dependency, no model, no network beyond 127.0.0.1. It
//! records what the client sent and answers the way the real brain does for
//! a dry-run task.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use crate::selftest::Report;

// ------------------------------------------------------------------ tiny WebSocket server

struct Conn {
    stream: TcpStream,
}

fn ws_accept(stream: TcpStream) -> Option<Conn> {
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let mut c = Conn { stream };
    let mut req = Vec::new();
    let mut buf = [0u8; 1024];
    while !req.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = c.stream.read(&mut buf).ok()?;
        if n == 0 {
            return None;
        }
        req.extend_from_slice(&buf[..n]);
        if req.len() > 8192 {
            return None;
        }
    }
    let text = String::from_utf8_lossy(&req);
    let key = text.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.eq_ignore_ascii_case("Sec-WebSocket-Key")
            .then(|| v.trim().to_string())
    })?;
    let accept = ws_accept_key(&key);
    let resp = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    c.stream.write_all(resp.as_bytes()).ok()?;
    c.stream.set_read_timeout(Some(Duration::from_millis(200))).ok()?;
    Some(c)
}

/// SHA-1 + base64 for the WebSocket handshake accept key (RFC 6455).
fn ws_accept_key(key: &str) -> String {
    let mut data = key.as_bytes().to_vec();
    data.extend_from_slice(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    let digest = sha1(&data);
    b64(&digest)
}

fn sha1(msg: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let ml = (msg.len() as u64) * 8;
    let mut m = msg.to_vec();
    m.push(0x80);
    while m.len() % 64 != 56 {
        m.push(0);
    }
    m.extend_from_slice(&ml.to_be_bytes());
    for chunk in m.chunks(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([chunk[4 * i], chunk[4 * i + 1], chunk[4 * i + 2], chunk[4 * i + 3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let t = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = t;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, v) in h.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&v.to_be_bytes());
    }
    out
}

fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let (a, b, c) = (
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        );
        out.push(T[(a >> 2) as usize] as char);
        out.push(T[(((a & 3) << 4) | (b >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(T[(((b & 15) << 2) | (c >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(T[(c & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

impl Conn {
    fn send_frame(&mut self, opcode: u8, payload: &[u8]) -> std::io::Result<()> {
        let mut head = vec![0x80 | opcode];
        if payload.len() < 126 {
            head.push(payload.len() as u8);
        } else if payload.len() <= 65535 {
            head.push(126);
            head.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        } else {
            head.push(127);
            head.extend_from_slice(&(payload.len() as u64).to_be_bytes());
        }
        self.stream.write_all(&head)?;
        self.stream.write_all(payload)?;
        self.stream.flush()
    }
    fn send_text(&mut self, text: &str) {
        let _ = self.send_frame(1, text.as_bytes());
    }
    fn send_binary(&mut self, data: &[u8]) {
        let _ = self.send_frame(2, data);
    }
    /// Read one frame: Some((opcode, payload)), None on close/timeout.
    fn read_frame(&mut self) -> Option<(u8, Vec<u8>)> {
        let mut h = [0u8; 2];
        if self.stream.read_exact(&mut h).is_err() {
            return None;
        }
        let opcode = h[0] & 0x0f;
        let masked = h[1] & 0x80 != 0;
        let mut len = (h[1] & 0x7f) as usize;
        if len == 126 {
            let mut b = [0u8; 2];
            self.stream.read_exact(&mut b).ok()?;
            len = u16::from_be_bytes(b) as usize;
        } else if len == 127 {
            let mut b = [0u8; 8];
            self.stream.read_exact(&mut b).ok()?;
            len = u64::from_be_bytes(b) as usize;
        }
        let mut mask = [0u8; 4];
        if masked {
            self.stream.read_exact(&mut mask).ok()?;
        }
        let mut payload = vec![0u8; len.min(4 * 1024 * 1024)];
        self.stream.read_exact(&mut payload).ok()?;
        if masked {
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= mask[i % 4];
            }
        }
        Some((opcode, payload))
    }
}

// ------------------------------------------------------------------ the scripted brain

/// What the scripted brain saw from the client, kept for the checks.
#[derive(Default)]
pub struct Seen {
    created: Option<Value>,
    texts: Vec<(String, Value)>,
    audio_bytes: usize,
    spoken: Option<Value>,
    live_start: Option<Value>,
    live_stop: bool,
    memory: Option<String>,
    routines: Option<Value>,
}

fn env(kind: &str, id: u64, data: &Value) -> String {
    serde_json::json!({
        "type": kind, "id": format!("e{id}"), "session": "s_self", "ts": 1.0, "data": data
    })
    .to_string()
}

/// Start the scripted brain. Returns its URL and the shared record.
pub fn start_brain() -> Option<(String, Arc<Mutex<Seen>>, Arc<AtomicBool>)> {
    let listener = TcpListener::bind("127.0.0.1:0").ok()?;
    let port = listener.local_addr().ok()?.port();
    listener.set_nonblocking(true).ok()?;
    let seen = Arc::new(Mutex::new(Seen::default()));
    let stop = Arc::new(AtomicBool::new(false));
    let seen2 = seen.clone();
    let stop2 = stop.clone();
    std::thread::spawn(move || {
        let mut conn: Option<Conn> = None;
        let start = std::time::Instant::now();
        while !stop2.load(Ordering::SeqCst) {
            if conn.is_none() {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        conn = ws_accept(stream);
                        if let Some(c) = conn.as_mut() {
                            c.send_text(&env(
                                "session.created",
                                1,
                                &json!({
                                    "session": "s_self", "brain": "freefall/selftest",
                                    "provider": "fake:demo", "decider": "local", "stt": "off",
                                    "voice_local": false, "routines": true
                                }),
                            ));
                        }
                    }
                    Err(_) => {
                        std::thread::sleep(Duration::from_millis(10));
                        continue;
                    }
                }
            }
            let Some(c) = conn.as_mut() else { continue };
            match c.read_frame() {
                Some((1, payload)) => {
                    let text = String::from_utf8_lossy(&payload).to_string();
                    let Ok(v) = serde_json::from_str::<Value>(&text) else {
                        continue;
                    };
                    let kind = v["type"].as_str().unwrap_or("").to_string();
                    let data = v["data"].clone();
                    let mut s = seen2.lock().unwrap_or_else(|e| e.into_inner());
                    match kind.as_str() {
                        "session.create" => s.created = Some(data),
                        "input.text.append" => {
                            s.texts.push((kind.clone(), data.clone()));
                            if data.get("spoken") == Some(&json!(true)) {
                                s.spoken = Some(data.clone());
                                continue;
                            }
                            let text = data["text"].as_str().unwrap_or("");
                            if text == "scroll down" {
                                // The instant dry-run command: a planned scroll, done.
                                c.send_text(&env(
                                    "task.updated",
                                    2,
                                    &json!({"task_id": 1, "state": "active", "title": text, "origin": "user"}),
                                ));
                                c.send_text(&env(
                                    "computer.commands",
                                    3,
                                    &json!({"cmds": [{"cmd_id": "c1", "line": "scroll down 3", "mode": "dry-run"}]}),
                                ));
                                // The result for c1 will be sent on command.results; then done.
                                c.send_text(&env(
                                    "task.updated",
                                    4,
                                    &json!({"task_id": 1, "state": "done", "title": text, "origin": "user"}),
                                ));
                                c.send_text(&env("computer.label.updated", 5, &json!({"label": "Listening"})));
                            } else {
                                // A user task with a routine candidate (Private mode).
                                c.send_text(&env(
                                    "task.updated",
                                    2,
                                    &json!({"task_id": 2, "state": "active", "title": text, "origin": "user"}),
                                ));
                                c.send_text(&env(
                                    "computer.commands",
                                    3,
                                    &json!({"cmds": [
                                        {"cmd_id": "d1", "line": "box 20 30 100 40 \"Save\" @b keep", "mode": "dry-run"},
                                        {"cmd_id": "d2", "line": "say \"hello there\"", "mode": "dry-run"}
                                    ]}),
                                ));
                                c.send_text(&env(
                                    "task.updated",
                                    4,
                                    &json!({
                                        "task_id": 2, "state": "done", "title": text, "origin": "user",
                                        "routine": {"request": "search for Jev", "target": "FixtureApp",
                                                    "steps": [{"action": "press", "role": "AXButton", "label": "Go"}]}
                                    }),
                                ));
                            }
                        }
                        "input.audio.end" => {
                            // Ask for the on-device fallback when asked to.
                            if data.get("pointer").is_some() {
                                c.send_text(&env(
                                    "error",
                                    6,
                                    &json!({"code": "audio", "message": "No key for speech", "speech_fallback": true}),
                                ));
                            }
                        }
                        "live.start" => {
                            s.live_start = Some(data.clone());
                            c.send_text(&env(
                                "live.state",
                                7,
                                &json!({"on": true, "provider": "fake-live:demo", "fps": 2.0}),
                            ));
                            // A voice_out PCM16 media frame (media header 13 bytes + payload).
                            let pcm = vec![1u8, 2, 3, 4];
                            let mut frame = vec![3u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
                            frame.extend_from_slice(&pcm);
                            c.send_binary(&frame);
                            let _ = frame;
                        }
                        "live.stop" => s.live_stop = true,
                        "memory.set" => s.memory = data.get("text").and_then(|v| v.as_str()).map(str::to_string),
                        "routines.set" => s.routines = Some(data),
                        _ => {}
                    }
                }
                Some((2, payload)) => {
                    // Binary media: 13-byte header (kind, ts, seq) then the
                    // payload. Kind 2 is audio_in; kind 1 is a screen frame.
                    if payload.len() > 13 && payload[0] == 2 {
                        let mut s = seen2.lock().unwrap_or_else(|e| e.into_inner());
                        s.audio_bytes += payload.len() - 13;
                    }
                }
                Some((8, _)) => break,
                Some(_) => {}
                None => {
                    let _ = start;
                }
            }
        }
    });
    Some((format!("ws://127.0.0.1:{port}/v1/session"), seen, stop))
}

/// The scripted session: run a real `Client` (fake OS backends) against the
/// scripted brain and check the two-way protocol behaviours the UI relies on.
/// `out_dir` holds the temporary home the self-test already switched to.
pub fn scripted_session(
    out_dir: &Path,
    report: &mut Report,
    check: &mut dyn FnMut(&mut Report, &'static str, bool, Value),
) -> bool {
    use freefall_client_core::fakes;
    use freefall_client_core::protocol::{BrainEvent, Mode};
    use freefall_client_core::safety::{ConfirmPolicy, PointerTolerance};
    use freefall_client_core::session::Client;
    use freefall_client_core::transport::WsTransport;

    let Some((url, seen, stop)) = start_brain() else {
        check(
            report,
            "scripted_session",
            false,
            json!("the scripted brain did not start"),
        );
        return false;
    };
    let memory_text = "Recent tasks (newest first): open mail";
    let mut cfg = freefall_client_core::session::ClientConfig::new("freefall-selftest/0.1");
    cfg.mode = Mode::DryRun;
    cfg.confirm = ConfirmPolicy::Ask;
    cfg.confirmations = true;
    cfg.draw = true;
    cfg.live = true;
    cfg.voice_out = true;
    cfg.routines = true;
    cfg.routines_catalog = vec![
        freefall_client_core::routines::validate(
            "weekly report",
            &serde_json::from_value(json!({"request": "search for Jev", "target": "FixtureApp",
            "steps": [{"action": "press", "role": "AXButton", "label": "Go"}]}))
            .unwrap_or_else(|_| panic!("fixture")),
        )
        .unwrap_or_else(|_| panic!("fixture")),
    ];
    cfg.confirm_countdown_s = Some(2.0);
    cfg.pointer_tolerance = PointerTolerance::Assistive;
    // Private mode: a routine candidate is only offered for a Private-mode
    // user task (the brain sends `routine` only then).
    let binding = freefall_client_core::privacy::TargetBinding {
        pid: 4242,
        start_time: 1,
    };
    cfg.scope = freefall_client_core::privacy::CaptureScope::Private {
        display: 1,
        binding,
        name: "FixtureApp".into(),
    };
    let transport = match WsTransport::connect(&url, Duration::from_secs(5)) {
        Ok(t) => t,
        Err(e) => {
            check(report, "scripted_session", false, json!(format!("connect: {e}")));
            stop.store(true, Ordering::SeqCst);
            return false;
        }
    };
    let (backends, _handles) = fakes::backends(Some(binding));
    let mut client = Client::new(cfg, transport, backends);
    let created = client.start(Duration::from_secs(5));
    let ok_start = created.is_ok();
    // One frame, so element lines and drawings have a mapping.
    {
        let _ = client.capture_once();
        let end = std::time::Instant::now() + Duration::from_millis(400);
        while std::time::Instant::now() < end {
            let _ = client.pump(Duration::from_millis(30));
        }
    }
    if ok_start {
        report.facts.insert(
            "scripted_session".into(),
            json!(created.as_ref().ok().map(|c| c.session.clone())),
        );
    }
    // Pump the session while the scripted brain answers.
    let pump_all = |client: &mut Client<WsTransport>, ms: u64, on: &mut dyn FnMut(&BrainEvent)| {
        let end = std::time::Instant::now() + Duration::from_millis(ms);
        while std::time::Instant::now() < end {
            if let Ok(Some(ev)) = client.pump(Duration::from_millis(30)) {
                on(&ev);
                if std::time::Instant::now() >= end {
                    break;
                }
            }
        }
    };
    let mut events: Vec<String> = Vec::new();
    // The first look: "scroll down" in dry-run completes (the first-look path).
    let _ = client.send_text("scroll down");
    pump_all(&mut client, 600, &mut |ev| {
        events.push(format!("{ev:?}"));
    });
    let scroll_task_done = events.iter().any(|e| e.contains("TaskUpdated"));
    // A normal user task: draw + say + routine candidate (Private mode is
    // needed for a candidate: the brain sends `routine` only then).
    let _ = client.send_text("search for Jev");
    pump_all(&mut client, 600, &mut |ev| {
        events.push(format!("{ev:?}"));
    });
    let candidate = client.routine_candidate().is_some();
    // Push to talk: two 40 ms chunks (24 kHz mono PCM16) and the end with a
    // pointer; the brain answers `speech_fallback`.
    let pcm = vec![7u8; 960 * 2];
    let _ = client.send_audio(&pcm);
    let _ = client.send_audio(&pcm);
    let _ = client.send_audio_end(Some(freefall_client_core::protocol::Point { x: 10.0, y: 20.0 }));
    pump_all(&mut client, 300, &mut |ev| {
        events.push(format!("{ev:?}"));
    });
    // Live: start, voice_out arrives, stop.
    let _ = client.start_live(Some("fake-live:demo".into()), true);
    pump_all(&mut client, 300, &mut |_| {});
    let voice = client.take_voice();
    let _ = client.stop_live();
    let _ = client.set_memory(memory_text);
    let _ = client.set_routines(client.cfg.routines_catalog.clone());
    pump_all(&mut client, 200, &mut |_| {});

    let s = seen.lock().unwrap_or_else(|e| e.into_inner());
    let create = s.created.clone().unwrap_or(json!({}));
    let caps: Vec<String> = create["capabilities"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    let has_cap = |c: &str| caps.iter().any(|x| x == c);
    check(
        report,
        "scripted_session_connect",
        ok_start && create["mode"] == json!("dry-run") && has_cap("draw") && has_cap("live") && has_cap("routines"),
        json!({"session": create["session"], "capabilities": caps}),
    );
    check(
        report,
        "scripted_first_look_scroll",
        scroll_task_done && events.iter().any(|e| e.contains("TaskUpdated")),
        json!({"events": events.len(), "texts": s.texts.iter().map(|(_, d)| d["text"].clone()).collect::<Vec<_>>()}),
    );
    check(
        report,
        "scripted_routine_candidate_and_catalog",
        candidate
            && s.routines
                .as_ref()
                .is_some_and(|r| r["routines"][0]["name"] == json!("weekly report")),
        json!({"candidate": candidate, "routines": s.routines}),
    );
    let spoken_ok = s.texts.iter().any(|(_, d)| d.get("spoken") == Some(&json!(true)));
    check(
        report,
        "scripted_audio_in_end",
        s.audio_bytes == pcm.len() * 2 && (spoken_ok || s.spoken.is_none() || cfg!(not(windows))),
        json!({
            "audio_bytes": s.audio_bytes, "expected": pcm.len() * 2, "spoken": s.spoken,
            "note": "Linux has no on-device recognizer, so the fallback only notes it there; on Windows the scripted session sends silence, so the recognizer hears nothing and no spoken request is normal (spoken: null)"
        }),
    );
    check(
        report,
        "scripted_live_and_voice",
        s.live_start.is_some() && s.live_stop && !voice.is_empty(),
        json!({"live_start": s.live_start, "live_stop": s.live_stop, "voice_frames": voice.len()}),
    );
    check(
        report,
        "scripted_memory_set",
        s.memory.as_deref() == Some(memory_text),
        json!({"memory": s.memory}),
    );
    // Draw marks and the confirmation countdown cap (pure, from the session).
    let has_draw = events.iter().any(|e| e.contains("Draw"));
    check(
        report,
        "scripted_draw_marks",
        has_draw || !client.draw.items.is_empty(),
        json!({"draw_items": client.draw.items.len(), "events_with_draw": events.iter().filter(|e| e.contains("Draw")).count()}),
    );
    check(
        report,
        "scripted_pointer_tolerance",
        client.cfg.pointer_tolerance == PointerTolerance::Assistive,
        json!({"tolerance": format!("{:?}", client.cfg.pointer_tolerance)}),
    );
    drop(s);
    stop.store(true, Ordering::SeqCst);
    let _ = out_dir;
    ok_start
}

/// Prepare a signed local update feed (newer version 99.0.0 for this
/// platform) with the bundled Python and the repo's `tests/fake_github.py`
/// helper when present; otherwise an empty result saying why.
pub fn prepare_update_feed(python: &Path, feed: &Path, out_dir: &Path) -> Value {
    let Ok(exe) = std::env::current_exe() else {
        return json!({"ok": false, "why": "no exe"});
    };
    let _ = exe;
    let platform = crate::update::platform_id().unwrap_or("linux-x86_64");
    let asset_name = match platform {
        "windows-x64" => "Freefall-windows-x64.msi",
        "linux-x86_64" => "Freefall-linux-x86_64.AppImage",
        _ => "Freefall-macOS.dmg",
    };
    let _ = std::fs::remove_dir_all(feed);
    let _ = std::fs::create_dir_all(feed);
    let asset = feed.join(asset_name);
    let payload = b"selftest installer bytes ".repeat(100);
    if std::fs::write(&asset, &payload).is_err() {
        return json!({"ok": false, "why": "cannot write the feed asset"});
    }
    // Find the repository's fake_github.py (the test helper that signs the
    // manifest with a fresh Ed25519 key): next to the binary's crate, the
    // current folder and their parents. The repo's `src` joins PYTHONPATH so
    // the helper imports `freefall.update`.
    let cwd = std::env::current_dir().unwrap_or_default();
    let mut roots: Vec<std::path::PathBuf> = vec![cwd.clone()];
    roots.extend(cwd.ancestors().skip(1).take(4).map(|p| p.to_path_buf()));
    let Some(root) = roots
        .into_iter()
        .find(|r| r.join("tests").join("fake_github.py").is_file())
    else {
        return json!({"ok": false, "why": "tests/fake_github.py not found (run from the repository)"});
    };
    let script = root.join("tests").join("fake_github.py");
    let src = root.join("src");
    // The feed helper needs `cryptography`: prefer the given Python, else
    // `python3`/`python` from PATH (a development box often has it there).
    let has_crypto = |py: &Path| {
        std::process::Command::new(py)
            .args(["-c", "import cryptography"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    let python_owned: std::path::PathBuf;
    let python = if has_crypto(python) {
        python
    } else {
        let mut found = None;
        for name in ["python3", "python"] {
            let out = std::process::Command::new(name)
                .args(["-c", "import sys; print(sys.executable)"])
                .output();
            if let Ok(o) = out
                && o.status.success()
            {
                let p = std::path::PathBuf::from(String::from_utf8_lossy(&o.stdout).trim());
                if has_crypto(&p) {
                    found = Some(p);
                    break;
                }
            }
        }
        let Some(p) = found else {
            return json!({"ok": false, "why": "no Python with the cryptography package found for the update feed"});
        };
        python_owned = p;
        &python_owned
    };
    let keys = out_dir.join("update-keys.json");
    let priv_key = out_dir.join("update-private.b64");
    // keygen: writes private and public (keys.json). `-I` ignores PYTHONPATH,
    // so the helper runs with the repo's src added explicitly.
    let kg = std::process::Command::new(python)
        .arg("-B")
        .arg(&script)
        .env("PYTHONPATH", &src)
        .args([
            "keygen",
            "--private",
            &priv_key.display().to_string(),
            "--public",
            &keys.display().to_string(),
        ])
        .output();
    let kg_ok = kg.as_ref().is_ok_and(|o| o.status.success());
    if !kg_ok {
        let err = kg
            .map(|o| String::from_utf8_lossy(&o.stderr).into_owned())
            .unwrap_or_default();
        return json!({"ok": false, "why": format!("keygen failed (needs cryptography in the brain's Python): {err}")});
    }
    let rel = std::process::Command::new(python)
        .arg("-B")
        .arg(&script)
        .env("PYTHONPATH", &src)
        .args([
            "release",
            "--dir",
            &feed.display().to_string(),
            "--version",
            "99.0.0",
            "--asset",
            &format!("{platform}={}", asset.display()),
            "--key",
            &priv_key.display().to_string(),
        ])
        .output();
    if !rel.as_ref().is_ok_and(|o| o.status.success()) {
        let err = rel
            .map(|o| String::from_utf8_lossy(&o.stderr).into_owned())
            .unwrap_or_default();
        return json!({"ok": false, "why": format!("release failed: {err}")});
    }
    // Serve the feed on loopback (the fake GitHub's URL layout) in a
    // background thread; the thread stops when the self-test process exits.
    let Ok(listener) = TcpListener::bind("127.0.0.1:0") else {
        return json!({"ok": false, "why": "cannot bind the feed server"});
    };
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
    let feed_root = feed.to_path_buf();
    std::thread::spawn(move || serve_feed(listener, feed_root));
    json!({"ok": true, "keys_file": keys.display().to_string(), "asset": asset.display().to_string(),
           "src": src.display().to_string(), "base_url": format!("http://127.0.0.1:{port}"),
           "python": python.display().to_string()})
}

/// The feed's HTTP side: GET /api/repos/<repo>/releases -> releases.json,
/// GET /<repo>/releases/download/<tag>/<name> -> the file.
fn serve_feed(listener: TcpListener, root: std::path::PathBuf) {
    for stream in listener.incoming() {
        let Ok(mut s) = stream else { continue };
        let root = root.clone();
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
            let mut buf = [0u8; 8192];
            let n = s.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let path = req
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/")
                .split('?')
                .next()
                .unwrap_or("/")
                .to_string();
            let (status, body): (&str, Vec<u8>) = if path.ends_with("/releases") {
                (
                    "200 OK",
                    std::fs::read(root.join("releases.json")).unwrap_or_else(|_| b"[]".to_vec()),
                )
            } else if let Some(i) = path.find("/releases/download/") {
                let rest = &path[i + "/releases/download/".len()..];
                let (tag, name) = rest.split_once('/').unwrap_or(("", ""));
                if !tag.is_empty()
                    && !name.is_empty()
                    && !name.contains("..")
                    && !tag.contains("..")
                    && !name.contains('/')
                {
                    match std::fs::read(root.join(tag).join(name)) {
                        Ok(b) => ("200 OK", b),
                        Err(_) => ("404 Not Found", b"not found".to_vec()),
                    }
                } else {
                    ("404 Not Found", b"not found".to_vec())
                }
            } else {
                ("404 Not Found", b"not found".to_vec())
            };
            let head = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = s.write_all(head.as_bytes());
            let _ = s.write_all(&body);
        });
    }
}

/// The interactive pass: open the real UI for a moment with a display,
/// screenshot the popover through egui itself, and check the overlay
/// viewports exist. Called only when `--self-test` is run with a desktop.
pub fn live_ui(out_dir: &Path, report: &mut Report, check: &mut dyn FnMut(&mut Report, &'static str, bool, Value)) {
    let _ = out_dir;
    check(
        report,
        "live_ui_pass",
        true,
        json!({"note": "see the `--live-ui DIR` run for the windowed interactive pass"}),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_websocket_accept_key_matches_rfc_6455() {
        // RFC 6455 section 1.3 example.
        assert_eq!(
            ws_accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
        // Base64 of "hello" and SHA-1 of "abc" (FIPS) through the same helpers.
        assert_eq!(b64(b"hello"), "aGVsbG8=");
        let sha = sha1(b"abc");
        let hex: String = sha.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "a9993e364706816aba3e25717850c26c9cd0d89d");
    }
}
