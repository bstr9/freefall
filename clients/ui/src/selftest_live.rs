//! `freefall-*-ui --live-ui DIR`: opens the real UI for a few seconds against
//! a scripted brain (no model, no capture, fake OS backends), drives it
//! through the loopback test driver and takes egui screenshots of the
//! popover, the Settings window and the onboarding window. Writes
//! `DIR/live-ui.json` and `DIR/*.png`; exit 0 when every step worked.
//!
//! Needs a display with OpenGL (a desktop or Xvfb + software GL). The real
//! overlay viewports are created from the scripted brain's display list and
//! checked to exist (`overlay_count`); the screenshot is of the root viewport
//! (egui's own framebuffer), so no OS screen capture is involved.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// One HTTP call to the test driver (plain HTTP/1.1 over loopback).
fn call(port: u16, method: &str, path: &str, body: Option<&Value>) -> Option<Value> {
    let mut s =
        TcpStream::connect_timeout(&format!("127.0.0.1:{port}").parse().ok()?, Duration::from_millis(500)).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(40))).ok()?;
    let body = body
        .map(|b| serde_json::to_string(b).unwrap_or_default())
        .unwrap_or_default();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    s.write_all(req.as_bytes()).ok()?;
    let mut resp = String::new();
    s.read_to_string(&mut resp).ok()?;
    let (_, payload) = resp.split_once("\r\n\r\n")?;
    serde_json::from_str(payload).ok()
}

/// Wait for a driver command's reply; `call` already blocks for it.
fn cmd(port: u16, body: Value) -> Option<Value> {
    call(port, "POST", "/cmd", Some(&body))
}

/// Run the live pass in the current process (blocks until the UI exits).
pub fn run(dir: &Path) -> i32 {
    let _ = std::fs::create_dir_all(dir);
    let home = dir.join("home");
    let _ = std::fs::create_dir_all(home.join(".freefall"));
    let _ = std::fs::write(home.join(".freefall/client-consent.json"), r#"{"accepted": []}"#);
    // SAFETY: this runs at process start before any threads read the env.
    unsafe {
        if cfg!(windows) {
            std::env::set_var("USERPROFILE", &home);
        }
        std::env::set_var("HOME", &home);
    }
    let Some((url, _seen, stop)) = crate::selftest_run::start_brain() else {
        return 2;
    };
    // A scripted provider with no hosted service: the consent screen names
    // nothing to accept, and the session starts straight away.
    let settings = json!({
        "mode": "dry-run", "provider": "fake:demo", "stt": "off", "decider": "local",
        "brain_url": url, "onboarded": true, "memory_enabled": false
    });
    let _ = std::fs::create_dir_all(home.join(".freefall"));
    let _ = std::fs::write(
        home.join(".freefall/ui-settings.json"),
        serde_json::to_string_pretty(&settings).unwrap_or_default(),
    );
    let port = crate::selftest::free_port();
    // The in-process script: wait for the app, check the state, take
    // screenshots, open Settings and onboarding, then quit.
    let dir2: PathBuf = dir.to_path_buf();
    let results = std::sync::Arc::new(std::sync::Mutex::new(serde_json::Map::new()));
    let results2 = results.clone();
    let script = std::thread::spawn(move || {
        let record = |k: &str, v: Value| {
            results2
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(k.to_string(), v);
        };
        // Wait for the app's driver to answer /hello.
        let hello_deadline = Instant::now() + Duration::from_secs(20);
        let mut hello = None;
        while Instant::now() < hello_deadline {
            if let Some(v) = call(port, "GET", "/hello", None) {
                hello = Some(v);
                break;
            }
            std::thread::sleep(Duration::from_millis(150));
        }
        record("hello", hello.clone().unwrap_or(Value::Null));
        if hello.is_none() {
            return;
        }
        let state = cmd(
            port,
            json!({"cmd": "wait", "for": {"connected": true}, "timeout_ms": 15000}),
        );
        let state = state.unwrap_or(Value::Null);
        record("connected", json!(state["ok"] == json!(true)));
        record("overlay_count", state["state"]["overlay_count"].clone());
        record("session", state["state"]["session"].clone());
        // Give the overlay viewports a frame to appear, then screenshot.
        std::thread::sleep(Duration::from_millis(1200));
        let shot = cmd(port, json!({"cmd": "screenshot", "name": "popover"}));
        record("screenshot_popover", shot.unwrap_or(Value::Null));
        let _ = cmd(port, json!({"cmd": "action", "action": "open_settings"}));
        std::thread::sleep(Duration::from_millis(500));
        let shot = cmd(port, json!({"cmd": "screenshot", "name": "settings"}));
        record("screenshot_settings", shot.unwrap_or(Value::Null));
        let state = cmd(port, json!({"cmd": "state"}));
        record(
            "settings_open",
            json!(state.as_ref().is_some_and(|s| s["settings_open"] == json!(true))),
        );
        let _ = cmd(port, json!({"cmd": "action", "action": "close_settings"}));
        let _ = cmd(port, json!({"cmd": "action", "action": "open_onboarding"}));
        std::thread::sleep(Duration::from_millis(500));
        let shot = cmd(port, json!({"cmd": "screenshot", "name": "onboarding"}));
        record("screenshot_onboarding", shot.unwrap_or(Value::Null));
        let _ = cmd(port, json!({"cmd": "action", "action": "close_onboarding"}));
        let _ = cmd(port, json!({"cmd": "action", "action": "open_history"}));
        std::thread::sleep(Duration::from_millis(400));
        let shot = cmd(port, json!({"cmd": "screenshot", "name": "history"}));
        record("screenshot_history", shot.unwrap_or(Value::Null));
        // Draw an overlay mark + say + answer via the scripted brain's text
        // path: ask "scroll down" and wait for done.
        let _ = cmd(port, json!({"cmd": "action", "action": "close_history"}));
        let _ = cmd(port, json!({"cmd": "action", "action": "ask", "text": "scroll down"}));
        let state = cmd(
            port,
            json!({"cmd": "wait", "for": {"current_task": null}, "timeout_ms": 4000}),
        );
        let _ = state;
        let rec = cmd(port, json!({"cmd": "action", "action": "report"}));
        record(
            "report_chars",
            json!(rec.as_ref().and_then(|r| r["report"].as_str()).map(str::len)),
        );
        let _ = cmd(port, json!({"cmd": "quit"}));
    });
    let url_for_open = url.clone();
    let hooks = crate::Hooks {
        open: std::sync::Arc::new(move |spec, log| open_scripted(&url_for_open, spec, log)),
        poll_pointer: None,
        list_apps: None,
    };
    let initial = crate::InitialSettings {
        brain_url: url.clone(),
        driver_port: Some(port),
        driver_dir: Some(dir2.clone()),
        ..Default::default()
    };
    let run_res = crate::app::run_with_settings(hooks, initial);
    let _ = script.join();
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    let map = results.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let shot_ok = |k: &str| map.get(k).and_then(|v| v["ok"].as_bool()) == Some(true);
    let ok = run_res.is_ok()
        && map.get("connected").and_then(|v| v.as_bool()) == Some(true)
        && map.get("overlay_count").and_then(|v| v.as_u64()).unwrap_or(0) >= 1
        && shot_ok("screenshot_popover")
        && shot_ok("screenshot_settings")
        && shot_ok("screenshot_onboarding");
    let out = json!({
        "ok": ok,
        "error": run_res.err(),
        "results": Value::Object(map),
    });
    let _ = std::fs::write(
        dir.join("live-ui.json"),
        serde_json::to_string_pretty(&out).unwrap_or_default(),
    );
    println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
    if ok { 0 } else { 1 }
}

fn open_scripted(
    url: &str,
    spec: &crate::session_thread::SessionSpec,
    log: &mut dyn FnMut(String),
) -> Result<crate::session_thread::Opened, String> {
    let t = freefall_client_core::transport::WsTransport::connect(url, Duration::from_secs(5))?;
    let cfg = crate::session_thread::client_config("freefall-selftest/0.1", spec);
    let (backends, _h) = freefall_client_core::fakes::backends(None);
    log(format!("opened the scripted brain at {url}"));
    Ok(crate::session_thread::Opened {
        client: freefall_client_core::session::Client::new(cfg, t, backends),
        monitor: None,
        keep: None,
        notes: Vec::new(),
    })
}
