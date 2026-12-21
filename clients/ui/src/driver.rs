//! `freefall-*-ui --test-driver PORT`: a loopback HTTP+JSON control channel
//! for automated (LLM-agent) desktop verification. The app runs normally
//! (real windows, real brain) and a background HTTP server on 127.0.0.1:PORT
//! accepts commands that are executed on the UI thread inside `update()`
//! through the same action handlers the widgets use:
//!
//! - `GET /state` — a JSON snapshot of the app state (connection, label,
//!   answer, tasks and steps, settings without secrets, key source, speech
//!   model states, update phase, routine candidate, notes, running apps, ...)
//! - `POST /cmd` with a JSON body — one command, answered when done:
//!   - `{"cmd":"action", ...}` one of: `ask`, `run_routine`, `stop`,
//!     `confirm` (approved), `mode`, `provider`, `key_save`, `key_remove`,
//!     `add_note`, `remove_note`, `remove_note_confirm`, `save_routine`,
//!     `remove_routine`, `dismiss_routine`, `test_voice`, `speech_install`,
//!     `speech_remove`, `speech_refresh`, `update_action`, `talk_start`,
//!     `talk_stop`, `live_start`, `live_stop`, `dismiss_answer`,
//!     `insert_answer`, `replay`, `clear_memory`, `open_settings`,
//!     `close_settings`, `open_history`, `close_history`, `open_onboarding`,
//!     `close_onboarding`, `onboarding_next`, `onboarding_back`,
//!     `first_look`, `set_settings` (JSON patch), `set_launch_at_login`,
//!     `shortcuts` ({open, talk, stop}), `launch_update_install`.
//!   - `{"cmd":"wait", "for": {...}, "timeout_ms": N}` — wait until the named
//!     state holds (connected, session, task_active, task_done,
//!     answer_contains, label, status, live, listening, key_check_contains,
//!     routine_candidate, update_phase, onboarding_open, settings_open) and
//!     answer with the state; timeout answers `{"ok":false,"timeout":true}`.
//!   - `{"cmd":"screenshot", "name": "popover"}` — an egui screenshot of the
//!     popover (PNG under the trace folder), answered with the path.
//!   - `{"cmd":"trace"}` — the recorded action/trace log.
//!   - `{"cmd":"quit"}` — save and exit the app (reply first, then close).
//! - `GET /hello` — `{"ok": true}` once the app is up.
//!
//! Every command is appended to `<dir>/trace.jsonl` (the folder is
//! `--test-driver-dir DIR` or `FREEFALL_DRIVER_DIR`, else a temporary folder
//! named in `/hello`), so a run leaves an inspectable record.
//!
//! Loopback only (127.0.0.1). No authentication: the port is bound for this
//! run only, like a debug port; docs say to use it on a test machine.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// A command from the HTTP side to the UI thread.
pub struct Pending {
    pub body: Value,
    pub reply: Sender<Value>,
}

/// The driver's HTTP side handle (kept by the app).
pub struct Driver {
    rx: Receiver<Pending>,
    pub dir: PathBuf,
    trace: Vec<Value>,
    /// The screenshot reply waiting for egui's `Event::Screenshot`.
    pub wait_shot: Option<(String, Sender<Value>, Instant)>,
    /// The `wait` command waiting for a state predicate.
    wait: Option<Wait>,
}

struct Wait {
    pred: Value,
    reply: Sender<Value>,
    deadline: Instant,
}

impl Driver {
    /// Start the loopback HTTP server on `port` (0 picks a free port) and
    /// return the driver plus the bound port. `report` prints one line.
    pub fn start(port: u16, dir: PathBuf, report: &mut dyn FnMut(String)) -> Result<(Driver, u16), String> {
        let _ = std::fs::create_dir_all(&dir);
        let listener = TcpListener::bind(("127.0.0.1", port)).map_err(|e| format!("test-driver: bind: {e}"))?;
        let bound = listener.local_addr().map_err(|e| e.to_string())?.port();
        let (tx, rx) = channel::<Pending>();
        let dir2 = dir.clone();
        std::thread::Builder::new()
            .name("freefall-test-driver".into())
            .spawn(move || serve(listener, tx, dir2))
            .map_err(|e| e.to_string())?;
        report(format!(
            "test-driver listening on http://127.0.0.1:{bound} (dir {})",
            dir.display()
        ));
        Ok((
            Driver {
                rx,
                dir,
                trace: Vec::new(),
                wait_shot: None,
                wait: None,
            },
            bound,
        ))
    }

    /// Record one trace line (also appended to trace.jsonl).
    pub fn log(&mut self, event: Value) {
        let line = json!({"t": std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0), "event": event});
        self.trace.push(line.clone());
        if self.trace.len() > 500 {
            self.trace.remove(0);
        }
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join("trace.jsonl"))
        {
            let _ = writeln!(f, "{line}");
        }
    }

    pub fn trace(&self) -> Value {
        Value::Array(self.trace.clone())
    }

    /// Take the next pending command, if any.
    pub fn poll(&mut self) -> Option<Pending> {
        self.rx.try_recv().ok()
    }

    /// The wait command's predicate, checked every frame; replies when it
    /// holds or times out. Returns the reply sender + value when done.
    pub fn poll_wait(&mut self, state: &Value) -> Option<(Sender<Value>, Value)> {
        let w = self.wait.as_ref()?;
        if predicate_holds(&w.pred, state) {
            let w = self.wait.take().unwrap();
            return Some((w.reply, json!({"ok": true, "state": state})));
        }
        if Instant::now() >= w.deadline {
            let w = self.wait.take().unwrap();
            return Some((w.reply, json!({"ok": false, "timeout": true, "state": state})));
        }
        None
    }

    pub fn set_wait(&mut self, pred: Value, timeout_ms: u64, reply: Sender<Value>) {
        self.wait = Some(Wait {
            pred,
            reply,
            deadline: Instant::now() + Duration::from_millis(timeout_ms.clamp(100, 120_000)),
        });
    }

    /// Check a state predicate (`{"connected": true}`, `{"answer_contains": "x"}`, ...).
    fn _unused(&self) {}
}

/// Whether `state` (the `/state` JSON) satisfies `pred`.
pub fn predicate_holds(pred: &Value, state: &Value) -> bool {
    let Some(map) = pred.as_object() else {
        return false;
    };
    for (k, want) in map {
        let needle = want.as_str().unwrap_or("").to_lowercase();
        let contains = |field: &Value| field.as_str().is_some_and(|a| a.to_lowercase().contains(&needle));
        let got: Value = match k.as_str() {
            "answer_contains" => {
                if !contains(&state["answer"]) {
                    return false;
                }
                continue;
            }
            "key_check_contains" => {
                if !contains(&state["key_check"]) {
                    return false;
                }
                continue;
            }
            "live_detail_contains" => {
                if !contains(&state["live_detail"]) {
                    return false;
                }
                continue;
            }
            other => state.get(other).cloned().unwrap_or(Value::Null),
        };
        if &got != want {
            return false;
        }
    }
    true
}

// ------------------------------------------------------------------ HTTP side

fn serve(listener: TcpListener, tx: Sender<Pending>, dir: PathBuf) {
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { continue };
        let tx = tx.clone();
        let dir = dir.clone();
        std::thread::spawn(move || {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(90)));
            let Some((method, path, body)) = read_request(&mut stream) else {
                return;
            };
            match (method.as_str(), path.as_str()) {
                ("GET", "/hello") => {
                    let _ = write_json(
                        &mut stream,
                        &json!({"ok": true, "dir": dir.display().to_string(), "version": env!("CARGO_PKG_VERSION")}),
                    );
                }
                ("GET", "/state") => match send(&tx, json!({"cmd": "state"}), Duration::from_secs(5)) {
                    Ok(v) => {
                        let _ = write_json(&mut stream, &v);
                    }
                    Err(e) => {
                        let _ = write_json(&mut stream, &json!({"ok": false, "error": e}));
                    }
                },
                ("POST", "/cmd") => {
                    let Ok(cmd) = serde_json::from_str::<Value>(&body) else {
                        let _ = write_json(&mut stream, &json!({"ok": false, "error": "body is not JSON"}));
                        return;
                    };
                    let timeout = match cmd["cmd"].as_str() {
                        Some("wait") => Duration::from_millis(cmd["timeout_ms"].as_u64().unwrap_or(10_000) + 5_000),
                        Some("screenshot") => Duration::from_secs(15),
                        Some("quit") => Duration::from_secs(10),
                        _ => Duration::from_secs(30),
                    };
                    match send(&tx, cmd, timeout) {
                        Ok(v) => {
                            let _ = write_json(&mut stream, &v);
                        }
                        Err(e) => {
                            let _ = write_json(&mut stream, &json!({"ok": false, "error": e}));
                        }
                    }
                }
                _ => {
                    let _ = write_json(
                        &mut stream,
                        &json!({"ok": false, "error": "use GET /hello|/state or POST /cmd"}),
                    );
                }
            }
        });
    }
}

fn send(tx: &Sender<Pending>, body: Value, timeout: Duration) -> Result<Value, String> {
    let (reply_tx, reply_rx) = channel::<Value>();
    tx.send(Pending { body, reply: reply_tx })
        .map_err(|_| "the app is not running".to_string())?;
    reply_rx
        .recv_timeout(timeout)
        .map_err(|_| "timed out waiting for the app to answer".to_string())
}

fn read_request(stream: &mut TcpStream) -> Option<(String, String, String)> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end;
    loop {
        let n = stream.read(&mut tmp).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = i + 4;
            break;
        }
        if buf.len() > 64 * 1024 {
            return None;
        }
    }
    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = head.lines();
    let first = lines.next()?;
    let mut parts = first.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.split('?').next()?.to_string();
    let content_length: usize = lines
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    let mut body = buf[header_end..].to_vec();
    while body.len() < content_length {
        let n = stream.read(&mut tmp).ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
        if body.len() > 4 * 1024 * 1024 {
            return None;
        }
    }
    body.truncate(content_length);
    Some((method, path, String::from_utf8_lossy(&body).to_string()))
}

fn write_json(stream: &mut TcpStream, value: &Value) -> std::io::Result<()> {
    let body = serde_json::to_string(value).unwrap_or_else(|_| "{}".into());
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(resp.as_bytes())?;
    stream.flush()
}

/// Encode RGBA8 pixels as a PNG (stored deflate blocks, valid for every
/// decoder; no extra dependency).
pub fn png_rgba(width: usize, height: usize, rgba: &[u8]) -> Vec<u8> {
    let stride = width * 4;
    // Each scanline: filter byte 0 + pixels.
    let mut raw = Vec::with_capacity((stride + 1) * height);
    for y in 0..height {
        raw.push(0);
        raw.extend_from_slice(&rgba[y * stride..(y + 1) * stride]);
    }
    // zlib stream: header 0x78 0x01, stored blocks (max 65535 each), Adler32.
    let mut z = vec![0x78u8, 0x01];
    let mut pos = 0usize;
    let mut adler_a: u32 = 1;
    let mut adler_b: u32 = 0;
    for &b in &raw {
        adler_a = (adler_a + b as u32) % 65521;
        adler_b = (adler_b + adler_a) % 65521;
    }
    while pos < raw.len() {
        let n = (raw.len() - pos).min(65535);
        let last = pos + n == raw.len();
        z.push(if last { 0x01 } else { 0x00 });
        z.extend_from_slice(&(n as u16).to_le_bytes());
        z.extend_from_slice(&(!(n as u16)).to_le_bytes());
        z.extend_from_slice(&raw[pos..pos + n]);
        pos += n;
    }
    z.extend_from_slice(&((adler_b << 16) | adler_a).to_be_bytes());
    let mut out = Vec::new();
    out.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
    let mut chunk = |kind: &[u8; 4], data: &[u8]| {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut crc_data = Vec::with_capacity(4 + data.len());
        crc_data.extend_from_slice(kind);
        crc_data.extend_from_slice(data);
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        out.extend_from_slice(&crc32(&crc_data).to_be_bytes());
    };
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&(width as u32).to_be_bytes());
    ihdr.extend_from_slice(&(height as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
    chunk(b"IHDR", &ihdr);
    chunk(b"IDAT", &z);
    chunk(b"IEND", &[]);
    out
}

fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (n, t) in table.iter_mut().enumerate() {
        let mut c = n as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB88320 ^ (c >> 1) } else { c >> 1 };
        }
        *t = c;
    }
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc = table[((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_predicates_match_the_named_fields() {
        let state = json!({
            "connected": true, "status": "connected", "label": "Idle",
            "answer": "Done! The meeting is at 3 pm.", "live": false,
            "key_check": "Key checked and saved.", "update_phase": "Idle",
            "live_detail": null
        });
        assert!(predicate_holds(&json!({"connected": true}), &state));
        assert!(!predicate_holds(&json!({"connected": false}), &state));
        assert!(predicate_holds(&json!({"answer_contains": "meeting"}), &state));
        assert!(predicate_holds(
            &json!({"key_check_contains": "saved", "status": "connected"}),
            &state
        ));
        assert!(!predicate_holds(&json!({"answer_contains": "nothing"}), &state));
        assert!(predicate_holds(&json!({"live": false}), &state));
        assert!(!predicate_holds(&json!("not an object"), &state));
    }

    #[test]
    fn the_png_encoder_writes_a_valid_signature_and_chunks() {
        let rgba = vec![255u8; 2 * 2 * 4];
        let png = png_rgba(2, 2, &rgba);
        assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
        assert!(png.windows(4).any(|w| w == b"IHDR"));
        assert!(png.windows(4).any(|w| w == b"IDAT"));
        assert!(png.windows(4).any(|w| w == b"IEND"));
        // CRC check on the IHDR chunk: length 13, type IHDR, data, crc.
        let ihdr_start = 8;
        let len = u32::from_be_bytes(png[ihdr_start..ihdr_start + 4].try_into().unwrap()) as usize;
        assert_eq!(len, 13);
        let crc_at = ihdr_start + 4 + 4 + len;
        let want = crc32(&png[ihdr_start + 4..crc_at]);
        let got = u32::from_be_bytes(png[crc_at..crc_at + 4].try_into().unwrap());
        assert_eq!(got, want);
        assert!(png.len() > 50);
    }
}
