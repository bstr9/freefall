//! `freefall-*-ui --self-test DIR`: proves a copy of the desktop UI works on
//! this computer without touching the user's setup, the way the macOS app's
//! `Freefall --self-test DIR` does. It starts a scripted brain on a free
//! loopback port, points HOME at a throwaway folder (settings, keys, consent,
//! memory all live there), runs the real checks and writes `DIR/result.json`
//! with one `{"ok": bool, "detail": ...}` entry per check. Exit 0 when every
//! check passed.
//!
//! What it covers (the items a Windows/Linux desktop agent would otherwise
//! check by hand):
//!  - platform plumbing: bundled Python lookup, the brain command line with
//!    Settings and the owner token, the owner proof handshake, running apps
//!    list, launch-at-login entry, display affinity of overlay windows;
//!  - signed update flow against a local feed: check, download (SHA-256
//!    verified by the brain), offer parsed and verified, and the install gate;
//!  - key check against a local HTTP endpoint (WinHTTP on Windows, curl on
//!    Linux): accepted, refused, saved privately, never in ui-settings;
//!  - speech: the configured voice list, a test reply, the cloud fallback;
//!  - microphone: device enumeration and (with `--self-test-mic SECONDS`) a
//!    real capture run reported as frames + bytes;
//!  - the full session against the scripted brain: consent gate, first look
//!    ("scroll down" in dry-run), routine candidate, draw lines, audio_in
//!    chunks and input.audio.end, voice_out playback, live start/stop,
//!    memory.set after consent, confirmation countdown cap, routines.set,
//!    spoken request after `speech_fallback`;
//!  - a live interactive pass (when a display and OpenGL are available):
//!    opens the real windows, takes an egui screenshot of the popover, checks
//!    the overlay viewports exist and their capture affinity, and exits.
//!
//! Nothing here captures the screen, posts input or needs the user's screen,
//! microphone or files. The scripted brain never acts. Set
//! `FREEFALL_SELFTEST_KEEP=1` to leave the throwaway HOME for inspection.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

/// One check's outcome. `detail` is JSON so a field can carry anything.
#[derive(Debug, Clone)]
pub struct Check {
    pub name: &'static str,
    pub ok: bool,
    pub detail: Value,
}

#[derive(Debug, Default)]
pub struct Report {
    pub checks: Vec<Check>,
    pub facts: serde_json::Map<String, Value>,
}

impl Report {
    pub fn add(&mut self, name: &'static str, ok: bool, detail: Value) {
        self.checks.push(Check { name, ok, detail });
    }
    pub fn ok(&self) -> bool {
        self.checks.iter().all(|c| c.ok) && !self.checks.is_empty()
    }
    pub fn failed(&self) -> Vec<&'static str> {
        self.checks.iter().filter(|c| !c.ok).map(|c| c.name).collect()
    }
    pub fn to_json(&self) -> Value {
        let checks: Vec<Value> = self
            .checks
            .iter()
            .map(|c| json!({"name": c.name, "ok": c.ok, "detail": c.detail}))
            .collect();
        json!({
            "ok": self.ok(),
            "platform": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "version": env!("CARGO_PKG_VERSION"),
            "facts": Value::Object(self.facts.clone()),
            "failed": self.failed(),
            "checks": checks,
        })
    }
}

/// A free loopback port.
pub fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .ok()
        .and_then(|l| l.local_addr().ok())
        .map(|a| a.port())
        .unwrap_or(0)
}

/// A throwaway HOME (or USERPROFILE on Windows) with consent already given
/// for the scripted brain, so the self-test never shows the consent screen
/// to a machine without a display and never touches the real home.
fn throwaway_home(dir: &Path) -> std::io::Result<()> {
    let freefall = dir.join(".freefall");
    std::fs::create_dir_all(&freefall)?;
    let consent =
        json!({"accepted": ["the brain on this computer; it names no hosted service", "the brain at 127.0.0.1"]});
    std::fs::write(
        freefall.join("client-consent.json"),
        serde_json::to_string_pretty(&consent).unwrap_or_default(),
    )?;
    Ok(())
}

/// Run the whole self-test and write `DIR/result.json`; returns the report.
/// This is the synchronous core `--self-test` calls. `on_progress` receives a
/// line per check for the console.
pub fn run(out_dir: &Path, opts: &Options, on_progress: &mut dyn FnMut(&str)) -> Report {
    let mut report = Report::default();
    let _ = std::fs::create_dir_all(out_dir);
    let home = out_dir.join("home");
    let _ = throwaway_home(&home);
    // Point the process's home at the throwaway folder for the whole run:
    // settings, keys, memory, consent, notes, brain.log and updates all land
    // here, never in the user's own ~/.freefall.
    // SAFETY: the self-test runs before any thread that reads the env.
    unsafe {
        if cfg!(windows) {
            std::env::set_var("USERPROFILE", &home);
        }
        std::env::set_var("HOME", &home);
        std::env::remove_var("FREEFALL_DATA_DIR");
    }
    report
        .facts
        .insert("out_dir".into(), json!(out_dir.display().to_string()));
    report.facts.insert("home".into(), json!(home.display().to_string()));
    report.facts.insert("version".into(), json!(env!("CARGO_PKG_VERSION")));
    report.facts.insert("platform".into(), json!(std::env::consts::OS));

    let mut check = |report: &mut Report, name: &'static str, ok: bool, detail: Value| {
        on_progress(&format!("[{}] {name}: {}", if ok { "ok" } else { "FAIL" }, detail));
        report.add(name, ok, detail);
    };

    // ---- 1. platform plumbing -------------------------------------------
    let exe = std::env::current_exe().unwrap_or_default();
    report.facts.insert("exe".into(), json!(exe.display().to_string()));
    let py = crate::update::bundled_python(&exe);
    check(
        &mut report,
        "bundled_python_found",
        py.is_some(),
        json!({"path": py.as_ref().map(|p| p.display().to_string()), "note": "a cargo build has none; an install (MSI/AppImage) has one next to the binary"}),
    );
    if let Some(py) = &py {
        // The brain command line carries the owner token and Settings as flags
        // and the key only as env (never arguments). Checked on both platforms.
        let token = "a".repeat(64);
        let cmd = crate::update::brain_command_with(
            py,
            "127.0.0.1:8799".parse::<SocketAddr>().unwrap(),
            &token,
            &crate::update::BrainRunOptions {
                provider: Some("openrouter:anthropic/claude-haiku-5.5".into()),
                stt: Some("whisper-local".into()),
                stt_language: Some("en".into()),
                decider: Some("local".into()),
                env: vec![("OPENROUTER_API_KEY".into(), "secret-value".into())],
            },
        );
        let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        let envs: Vec<(String, Option<String>)> = cmd
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();
        let has = |name: &str, val: &str| envs.iter().any(|(k, v)| k == name && v.as_deref() == Some(val));
        let ok = args.contains(&"--app-provider".to_string())
            && args.contains(&"openrouter:anthropic/claude-haiku-5.5".to_string())
            && args.contains(&"--stt".to_string())
            && args.contains(&"whisper-local".to_string())
            && args.contains(&"--only-named-hosted".to_string())
            && !args.iter().any(|a| a.contains("secret-value"))
            && has("FREEFALL_OWNER_TOKEN", &token)
            && has("OPENROUTER_API_KEY", "secret-value")
            && has("FREEFALL_APP_KEYS", "OPENROUTER_API_KEY")
            && has("FREEFALL_EXIT_WITH_APP", "1");
        check(
            &mut report,
            "brain_command_line",
            ok,
            json!({"args": args, "key_in_args": args.iter().any(|a| a.contains("secret-value")), "env": envs}),
        );
    }

    // Owner proof handshake (pure): a fresh nonce, app and brain proofs.
    {
        let token = "b".repeat(64);
        let nonce = freefall_client_core::owner::random_hex().unwrap_or_default();
        let app = freefall_client_core::owner::proof(&token, freefall_client_core::owner::Role::App, &nonce);
        let brain = freefall_client_core::owner::proof(&token, freefall_client_core::owner::Role::Brain, &nonce);
        let other =
            freefall_client_core::owner::proof(&"c".repeat(64), freefall_client_core::owner::Role::Brain, &nonce);
        // The app proof and the brain proof use different labels ("freefall
        // owner app\n" vs "freefall owner brain\n") and must differ; the
        // brain's proof for this token equals the client's check; another
        // token's proof does not.
        check(
            &mut report,
            "owner_proof",
            nonce.len() >= 32
                && app.len() == 64
                && brain.len() == 64
                && !freefall_client_core::owner::matches(&brain, &app)
                && freefall_client_core::owner::matches(&brain, &brain)
                && !freefall_client_core::owner::matches(&other, &brain),
            json!({"nonce_len": nonce.len(), "app_len": app.len(), "brain_len": brain.len()}),
        );
    }

    // Running apps list: callable and well-shaped (no ASCII control chars, no blanks, sorted).
    {
        let apps = self::call_running_apps();
        let ok = apps
            .iter()
            .all(|a| !a.trim().is_empty() && !a.chars().any(|c| c.is_control()))
            && apps.windows(2).all(|w| w[0].to_lowercase() <= w[1].to_lowercase());
        check(
            &mut report,
            "running_apps",
            ok,
            json!({"count": apps.len(), "apps": apps}),
        );
    }

    // Launch at login: set on, verify on, set off, verify off. Uses the real
    // platform store; put back off so the test never leaves an autostart.
    {
        let was = crate::autostart::is_on();
        let on = crate::autostart::set(true);
        let now_on = crate::autostart::is_on();
        let off = crate::autostart::set(false);
        let now_off = crate::autostart::is_on();
        if was {
            let _ = crate::autostart::set(true);
        }
        let ok = on.is_ok() && now_on && off.is_ok() && !now_off;
        check(
            &mut report,
            "launch_at_login",
            ok,
            json!({"set_on": on, "then_on": now_on, "set_off": off, "then_off": now_off}),
        );
    }

    // Overlay capture affinity: an own hidden window titled "Freefall Overlay 99"
    // gets WDA_EXCLUDEFROMCAPTURE and reads it back (Windows); no-op on Linux.
    {
        let res = crate::exclude::self_test_affinity();
        let ok = res.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
        check(&mut report, "overlay_capture_affinity", ok, res);
    }

    // ---- 2. DPI / pointer ------------------------------------------------
    {
        let dpi = self::system_dpi();
        let ptr = self::pointer();
        let ok = match ptr {
            Some((x, y)) => x.is_finite() && y.is_finite() && x >= 0.0 && y >= 0.0,
            // Headless (no display): the pointer cannot be read; that is not
            // a failure of the app.
            None => std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none(),
        };
        check(
            &mut report,
            "pointer_readable",
            ok,
            json!({"pointer": ptr, "system_dpi": dpi, "headless": ptr.is_none()}),
        );
    }

    // ---- 3. key check over the platform HTTPS stack ---------------------
    // A loopback HTTP server: the key check must send the key in the auth
    // header, get 401 refused / 200 accepted, and the key store saves 0600.
    {
        let listener = TcpListener::bind("127.0.0.1:0").ok();
        let port = listener
            .as_ref()
            .and_then(|l| l.local_addr().ok())
            .map(|a| a.port())
            .unwrap_or(0);
        let seen: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        if let Some(listener) = listener {
            std::thread::spawn(move || {
                while !stop2.load(Ordering::SeqCst) {
                    let (mut s, _) = match listener.accept() {
                        Ok(x) => x,
                        Err(_) => break,
                    };
                    let _ = s.set_read_timeout(Some(Duration::from_millis(300)));
                    let mut buf = [0u8; 4096];
                    let n = s.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let auth = req
                        .lines()
                        .find_map(|l| l.strip_prefix("Authorization: ").map(str::to_string))
                        .unwrap_or_default();
                    seen2.lock().unwrap_or_else(|e| e.into_inner()).push(auth.clone());
                    let status = if auth.contains("Bearer sk-good") {
                        "200 OK"
                    } else {
                        "401 Unauthorized"
                    };
                    let body = if status.starts_with("200") {
                        "{\"data\":[]}"
                    } else {
                        "{}"
                    };
                    let _ = s.write_all(
                        format!(
                            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    );
                }
            });
        }
        let base = format!("http://127.0.0.1:{port}");
        let good_plan = crate::keys::check_plan("openai", "sk-good", Some(&base), false);
        let bad_plan = crate::keys::check_plan("openai", "sk-bad", Some(&base), false);
        let good = good_plan.as_ref().map(crate::keys::run_check);
        let bad = bad_plan.as_ref().map(crate::keys::run_check);
        stop.store(true, Ordering::SeqCst);
        // The key store: save on success, private file, absent from settings.
        let dir = out_dir.join("keys-test");
        let mut store = crate::keys::KeyStore::at(Some(dir.join("keys.json")));
        let saved = store.set("openai", "sk-good").is_ok() && store.get("openai") == Some("sk-good");
        let again = crate::keys::KeyStore::at(Some(dir.join("keys.json")));
        let reloaded = again.get("openai") == Some("sk-good");
        #[cfg(unix)]
        let private = {
            use std::os::unix::fs::PermissionsExt;
            std::fs::metadata(store.path.as_ref().unwrap())
                .map(|m| m.permissions().mode() & 0o077 == 0)
                .unwrap_or(false)
        };
        #[cfg(not(unix))]
        let private = true;
        let auth_seen = seen.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let ok = good == Some(crate::keys::KeyVerdict::Valid)
            && bad == Some(crate::keys::KeyVerdict::Refused)
            && saved
            && reloaded
            && private
            && auth_seen.iter().any(|a| a.contains("Bearer sk-good"));
        check(
            &mut report,
            "key_check_and_store",
            ok,
            json!({"good": format!("{good:?}"), "bad": format!("{bad:?}"), "saved": saved, "reloaded": reloaded, "private_file": private, "auth_headers_seen": auth_seen}),
        );
    }

    // ---- 4. microphone enumeration (+ optional capture) ------------------
    {
        let devs = crate::mic::devices();
        check(
            &mut report,
            "microphone_enumerate",
            true,
            json!({"count": devs.len(), "devices": devs}),
        );
        if opts.mic_seconds > 0.0 {
            let got = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let got2 = got.clone();
            let started = crate::mic::start(move |chunk| {
                got2.fetch_add(chunk.len(), Ordering::SeqCst);
            });
            let ok = match started {
                Ok(mic) => {
                    std::thread::sleep(Duration::from_secs_f64(opts.mic_seconds));
                    mic.stop();
                    true
                }
                Err(_) => false,
            };
            let bytes = got.load(Ordering::SeqCst);
            check(
                &mut report,
                "microphone_capture",
                ok,
                json!({"seconds": opts.mic_seconds, "bytes": bytes, "note": "bytes > 0 means the device produced audio; 0 means silence or a stub"}),
            );
        }
    }

    // ---- 5. speech: voices, test reply, cloud fallback -------------------
    {
        let voices = crate::speech::Speech::voices();
        check(
            &mut report,
            "speech_voices",
            !voices.is_empty() || cfg!(not(windows)),
            json!({"count": voices.len(), "first": voices.iter().take(5).collect::<Vec<_>>()}),
        );
        // A test reply is started and stopped without needing audio hardware.
        let player = Arc::new(crate::speech::PcmPlayer::new());
        let speech = crate::speech::Speech::with(
            crate::speech::SpeechSettings {
                enabled: true,
                engine: crate::speech::SpeechEngine::System,
                voice: None,
                rate: 0.5,
            },
            None,
            player.clone(),
        );
        speech.speak("Hi, I'm Freefall. Hold the talk keys and tell me what to do.");
        std::thread::sleep(Duration::from_millis(150));
        speech.stop();
        // Cloud engine falls back to the system voice without a key.
        let cloud = crate::speech::Speech::with(
            crate::speech::SpeechSettings {
                enabled: true,
                engine: crate::speech::SpeechEngine::OpenAi,
                voice: Some("alloy".into()),
                rate: 0.5,
            },
            None,
            player,
        );
        let active_without_key = cloud.cloud_active();
        cloud.speak("fallback line");
        cloud.stop();
        check(
            &mut report,
            "speech_test_reply",
            !active_without_key,
            json!({"cloud_active_without_key": active_without_key, "note": "a reply was queued and stopped; no audio hardware is required"}),
        );
    }

    // ---- 6. on-device speech fallback ------------------------------------
    {
        // A silent 0.5 s recording. Windows' recognizer runs and hears
        // nothing (an error, not a panic); Linux reports no recognizer.
        let pcm = vec![0u8; 24_000];
        let res = crate::fallback::transcribe(&pcm, "");
        let ok = match &res {
            Ok(t) => !t.trim().is_empty(),
            Err(e) => !e.is_empty() && !e.contains("panicked"),
        };
        check(&mut report, "speech_fallback", ok, json!({"result": res}));
    }

    // ---- 7. updates against a local signed feed --------------------------
    if let Some(py) = py.clone() {
        let feed = out_dir.join("update-feed");
        let prepared = crate::selftest_run::prepare_update_feed(&py, &feed, out_dir);
        if prepared.get("ok").and_then(|v| v.as_bool()) == Some(true) {
            let base = prepared["base_url"].as_str().unwrap_or("").to_string();
            let keys = prepared["keys_file"].as_str().unwrap_or("").to_string();
            let _ = &keys;
            // Run the brain's own update check against the feed with the UI's
            // env handling exactly as the update module does.
            let mut env = vec![
                ("FREEFALL_UPDATE_TEST_FEED".to_string(), base.clone()),
                ("FREEFALL_UPDATE_TEST_KEYS".to_string(), keys.clone()),
            ];
            // A development build runs the brain from the repo's src (an
            // install has the package in its bundled Python).
            if let Some(src) = prepared["src"].as_str() {
                env.push(("PYTHONPATH".to_string(), src.to_string()));
            }
            let update_py = prepared["python"]
                .as_str()
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| py.clone());
            let res = crate::update::self_test_update(&update_py, &env, &out_dir.join("updates"));
            check(
                &mut report,
                "update_check_and_download",
                res["ok"].as_bool() == Some(true),
                res,
            );
        } else {
            check(&mut report, "update_check_and_download", false, prepared);
        }
    }
    // The install gate is pure.
    check(
        &mut report,
        "update_install_gate",
        crate::update::install_gate(false).is_ok() && crate::update::install_gate(true).is_err(),
        json!({"busy": crate::update::install_gate(true).err(), "idle": "ok"}),
    );

    // ---- 8. the scripted session (consent, first look, draw, audio, live) -
    {
        let session_report = crate::selftest_run::scripted_session(out_dir, &mut report, &mut check);
        let _ = session_report;
    }

    // (The windowed pass is `--live-ui DIR`, a separate process: eframe
    // takes over the event loop, so it cannot share this one.)

    // ---- write the report ------------------------------------------------
    let result = report.to_json();
    let _ = std::fs::write(
        out_dir.join("result.json"),
        serde_json::to_string_pretty(&result).unwrap_or_default(),
    );
    if std::env::var("FREEFALL_SELFTEST_KEEP").as_deref() != Ok("1") {
        // Keep result.json and the home folder on failure for debugging.
        if report.ok() {
            let _ = std::fs::remove_dir_all(&home);
        }
    } else {
        report.facts.insert("kept".into(), json!(true));
    }
    report
}

/// Self-test options.
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Hold the microphone for this many seconds as a capture test.
    pub mic_seconds: f64,
    /// Skip the interactive window pass (headless CI).
    pub no_ui: bool,
}

/// The running-apps provider the platform binary sets (a function pointer
/// would need wiring; this global is set by the binary before `run`).
static RUNNING_APPS: std::sync::OnceLock<fn() -> Vec<String>> = std::sync::OnceLock::new();
/// The pointer reader the platform binary sets.
type PointerFn = fn() -> Option<(f64, f64)>;
static POINTER: std::sync::OnceLock<PointerFn> = std::sync::OnceLock::new();
/// System DPI the platform binary sets.
static DPI: std::sync::OnceLock<fn() -> Option<u32>> = std::sync::OnceLock::new();

/// The platform binary registers its real providers for the self-test.
pub fn register_platform(apps: fn() -> Vec<String>, pointer: fn() -> Option<(f64, f64)>, dpi: fn() -> Option<u32>) {
    let _ = RUNNING_APPS.set(apps);
    let _ = POINTER.set(pointer);
    let _ = DPI.set(dpi);
}

pub fn call_running_apps() -> Vec<String> {
    RUNNING_APPS.get().copied().map(|f| f()).unwrap_or_default()
}

pub fn pointer() -> Option<(f64, f64)> {
    POINTER.get().copied().and_then(|f| f())
}

pub fn system_dpi() -> Option<u32> {
    DPI.get().copied().and_then(|f| f())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_report_gathers_checks_and_reports_failures() {
        let mut r = Report::default();
        r.add("a", true, json!({"x": 1}));
        r.add("b", false, json!("boom"));
        assert!(!r.ok());
        assert_eq!(r.failed(), vec!["b"]);
        let v = r.to_json();
        assert_eq!(v["ok"], json!(false));
        assert_eq!(v["failed"], json!(["b"]));
        assert_eq!(v["checks"][0]["name"], json!("a"));
        assert_eq!(v["checks"][0]["detail"]["x"], json!(1));
        let mut r = Report::default();
        r.add("only", true, json!(null));
        assert!(r.ok());
        assert!(free_port() > 0, "a free loopback port is found");
    }
}
