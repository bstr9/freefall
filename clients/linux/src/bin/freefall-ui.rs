//! The Linux desktop UI binary (`freefall-linux-ui`): opens the popover, the
//! companion overlay and a tray icon, and runs the same session as
//! `freefall-linux` with the real Linux backends (X11 or Wayland).
//!
//! Flags: `--brain URL` (default ws://127.0.0.1:8765/v1/session),
//! `--mode dry-run|background|drive|guide`, `--private APP`.
//! In an AppImage or another install (`python/bin/python3` or
//! `brain/bin/python3` next to the binary's folder), a brain that is not
//! listening yet is started with the Settings chosen in the UI (model, voice,
//! safety checker, typed key) and restarted when they change.

use std::sync::Arc;
#[cfg(target_os = "linux")]
use std::sync::Mutex;

use freefall_client_core::runner::Args;
use freefall_ui::Hooks;
use freefall_ui::session_thread::{Opened, SessionSpec};

#[cfg(target_os = "linux")]
use freefall_client_core::session::Client;
#[cfg(target_os = "linux")]
use freefall_client_core::transport::WsTransport;
#[cfg(target_os = "linux")]
use freefall_linux::brain::{BrainOptions, StartedBrain};
#[cfg(target_os = "linux")]
use freefall_ui::session_thread;

#[cfg(target_os = "linux")]
#[derive(Default)]
struct BrainSlot {
    started: Option<StartedBrain>,
    key: Option<(String, BrainOptions)>,
}

#[cfg(target_os = "linux")]
fn options_for(spec: &SessionSpec) -> BrainOptions {
    BrainOptions {
        provider: spec.provider.clone(),
        stt: spec.stt.clone(),
        stt_language: spec.stt_language.clone(),
        decider: spec.decider.clone(),
        env: spec.env.clone(),
    }
}

#[cfg(target_os = "linux")]
fn ensure_brain(
    slot: &Arc<Mutex<BrainSlot>>,
    spec: &SessionSpec,
    exe: &std::path::Path,
) -> Result<(String, Option<String>), String> {
    let options = options_for(spec);
    let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
    let want = (spec.brain_url.clone(), options.clone());
    if slot.key.as_ref() != Some(&want) {
        slot.started = None;
        slot.key = None;
    }
    let ensured = freefall_linux::brain::ensure_with_options(
        &spec.brain_url,
        exe,
        freefall_linux::brain::START_WAIT,
        freefall_client_core::owner::from_env(&spec.brain_url),
        &options,
    )?;
    if let Some(started) = ensured.started {
        for note in started.notes() {
            eprintln!("brain: {note}");
        }
        slot.started = Some(started);
        slot.key = Some((ensured.url.clone(), options));
        return Ok((ensured.url, ensured.owner_token));
    }
    slot.key = Some((ensured.url.clone(), options));
    Ok((ensured.url, ensured.owner_token))
}

fn main() {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    // Automated verification modes (parsed before the shared CLI parser,
    // which does not know them): `--self-test DIR` (the deterministic
    // self-test) and `--test-driver PORT` (the loopback control channel).
    freefall_ui::selftest::register_platform(running_apps, x11_pointer, system_dpi);
    if let Some(code) = freefall_ui::selftest_cli::maybe_run(&raw) {
        std::process::exit(code);
    }
    // `--hidden` (started at login): only the companion and tray start; the
    // shared CLI parser does not know it, so it is taken out before parsing.
    let hidden = raw.iter().any(|f| f == "--hidden");
    let driver = freefall_ui::selftest_cli::driver_args(&raw);
    let cli: Vec<String> = raw.iter().filter(|f| *f != "--hidden").cloned().collect::<Vec<_>>();
    let cli = freefall_ui::selftest_cli::strip_driver_flags(&cli);
    let mut a = match freefall_client_core::runner::parse_args(&cli) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    a.fake = false;
    std::process::exit(run_ui(a, raw, hidden, driver));
}

fn run_ui(a: Args, raw: Vec<String>, hidden: bool, driver: freefall_ui::selftest_cli::DriverArgs) -> i32 {
    #[cfg(target_os = "linux")]
    let exe = Arc::new(std::env::current_exe().unwrap_or_default());
    #[cfg(target_os = "linux")]
    let slot: Arc<Mutex<BrainSlot>> = Arc::new(Mutex::new(BrainSlot::default()));
    let initial_url = if raw.iter().any(|f| f == "--brain") {
        a.brain.clone()
    } else {
        freefall_client_core::protocol::DEFAULT_BRAIN_URL.to_string()
    };
    let hooks = Hooks {
        open: Arc::new(move |spec: &SessionSpec, log: &mut dyn FnMut(String)| {
            #[cfg(target_os = "linux")]
            let (url, owner_token) = ensure_brain(&slot, spec, &exe)?;
            #[cfg(not(target_os = "linux"))]
            let (url, owner_token) = (spec.brain_url.clone(), None);
            open_session(spec, &url, owner_token, log)
        }),
        poll_pointer: Some(Box::new(x11_pointer)),
        list_apps: Some(Box::new(running_apps)),
    };
    let initial = freefall_ui::InitialSettings {
        mode: a.mode,
        mode_explicit: raw.iter().any(|f| f == "--mode"),
        drive_consent: a.drive_consent,
        private_mode: a.private.is_some(),
        target_app: a.private.clone().unwrap_or_default(),
        brain_url: initial_url,
        hidden,
        driver_port: driver.port,
        driver_dir: driver.dir,
    };
    match freefall_ui::app::run_with_settings(hooks, initial) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

/// Open one session with the real Linux backends (Linux only).
#[cfg(target_os = "linux")]
pub fn open_session(
    spec: &SessionSpec,
    url: &str,
    owner_token: Option<String>,
    log: &mut dyn FnMut(String),
) -> Result<Opened, String> {
    let real = freefall_linux::real_backends(spec.mode, spec.private_app.as_deref())?;
    let monitor = freefall_linux::require_monitor(spec.mode, real.monitor)
        .map_err(|why| freefall_linux::with_cause(why, real.monitor_error))?;
    let t = WsTransport::connect(url, std::time::Duration::from_secs(10))?;
    let mut cfg = session_thread::client_config(freefall_linux::CLIENT_NAME, spec);
    cfg.owner_token = owner_token;
    if let Some(name) = spec.private_app.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let target = real.target.ok_or_else(|| format!("no visible window of {name:?}"))?;
        let displays = real.backends.capture.displays();
        let display = displays.first().map(|d| d.id).unwrap_or(1);
        cfg.scope = freefall_client_core::privacy::CaptureScope::Private {
            display,
            binding: target,
            name: name.to_string(),
        };
    }
    let client = Client::new(cfg, t, real.backends);
    log(format!("connected to {url} (mode {})", spec.mode.as_str()));
    Ok(Opened {
        client,
        monitor: Some(freefall_linux::user_monitor(monitor)),
        keep: None,
        notes: Vec::new(),
    })
}

#[cfg(not(target_os = "linux"))]
pub fn open_session(
    _spec: &SessionSpec,
    _url: &str,
    _owner_token: Option<String>,
    _log: &mut dyn FnMut(String),
) -> Result<Opened, String> {
    Err("the real Linux backends run on Linux only".into())
}

/// The pointer in X11 root coordinates (logical points match client points).
fn x11_pointer() -> Option<(f64, f64)> {
    if std::env::var_os("WAYLAND_DISPLAY").is_some() && std::env::var_os("DISPLAY").is_none() {
        return None;
    }
    let out = std::process::Command::new("xdotool")
        .args(["getmouselocation", "--shell"])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let get = |k: &str| -> Option<f64> {
        text.lines()
            .find_map(|l| l.strip_prefix(&format!("{k}=")))
            .and_then(|v| v.trim().parse::<f64>().ok())
    };
    Some((get("X")?, get("Y")?))
}

/// Running apps for the pickers: the WM_CLASS (or /proc comm) of every
/// visible top-level X11 window, Freefall and the desktop shell left out.
fn running_apps() -> Vec<String> {
    let Ok(x) = freefall_linux::x11::X11::connect() else {
        return Vec::new();
    };
    let me = std::process::id();
    let mut out: Vec<String> = Vec::new();
    for w in x.list() {
        let Some(pid) = w.pid else { continue };
        if pid == me || !w.viewable || w.hidden {
            continue;
        }
        let comm = std::fs::read_to_string(format!("/proc/{pid}/comm"))
            .ok()
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        if comm.is_empty() || comm.starts_with("freefall") {
            continue;
        }
        let name = x.window_class(w.id).unwrap_or(comm);
        let lower = name.to_lowercase();
        if lower.is_empty()
            || matches!(
                lower.as_str(),
                "xvfb" | "mutter" | "gnome-shell" | "kwin_x11" | "kwin_wayland" | "xfwm4" | "openbox"
            )
            || out.iter().any(|n| n.eq_ignore_ascii_case(&name))
        {
            continue;
        }
        out.push(name);
    }
    out.sort_by_key(|a| a.to_lowercase());
    out
}

/// The system DPI (100/125/150% scaling) for the self-test.
fn system_dpi() -> Option<u32> {
    // X11: the Xft.dpi resource on the root window, when set; else 96.
    let out = std::process::Command::new("xrdb").args(["-query"]).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines()
        .find_map(|l| l.strip_prefix("Xft.dpi:"))
        .and_then(|v| v.trim().parse::<f64>().ok())
        .map(|d| d.round() as u32)
        .or(Some(96))
}
