//! The Windows desktop UI binary (`freefall-windows-ui`): opens the popover,
//! the companion overlay and a tray icon, and runs the same session as
//! `freefall-windows` with the real Windows backends.
//!
//! Flags: `--brain URL` (default ws://127.0.0.1:8765/v1/session),
//! `--mode dry-run|background|drive|guide`, `--private APP`, `--text TASK`.
//! The bundled brain is started with the model, voice and key chosen in
//! Settings (restarted when they change); the key is an environment variable
//! of that one child process, never an argument, file or log.

use std::sync::Arc;
#[cfg(windows)]
use std::sync::Mutex;

use freefall_client_core::runner::Args;
use freefall_ui::Hooks;
use freefall_ui::session_thread::{Opened, SessionSpec};

#[cfg(windows)]
use freefall_client_core::protocol::Mode;
#[cfg(windows)]
use freefall_client_core::session::Client;
#[cfg(windows)]
use freefall_client_core::transport::WsTransport;
#[cfg(windows)]
use freefall_ui::session_thread;
#[cfg(windows)]
use freefall_windows::brain::{self, BrainOptions, StartedBrain};

/// Parse the UI flag set with the shared CLI parser.
fn parse(args: &[String]) -> Result<Args, String> {
    let mut a = freefall_client_core::runner::parse_args(args)?;
    a.fake = false;
    Ok(a)
}

fn main() {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    // Automated verification modes (parsed before the shared CLI parser,
    // which does not know them): `--self-test DIR` (the deterministic
    // self-test) and `--test-driver PORT` (the loopback control channel).
    freefall_ui::selftest::register_platform(running_apps, windows_pointer, system_dpi);
    if let Some(code) = freefall_ui::selftest_cli::maybe_run(&raw) {
        std::process::exit(code);
    }
    // `--hidden` (started at login): only the companion and tray start; the
    // shared CLI parser does not know it, so it is taken out before parsing.
    let hidden = raw.iter().any(|f| f == "--hidden");
    let driver = freefall_ui::selftest_cli::driver_args(&raw);
    let cli: Vec<String> = raw.iter().filter(|f| *f != "--hidden").cloned().collect::<Vec<_>>();
    let cli = freefall_ui::selftest_cli::strip_driver_flags(&cli);
    let a = match parse(&cli) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    std::process::exit(run_ui(a, raw, hidden, driver));
}

/// The brain this UI started and the Settings it was started with. A change
/// of URL, model, voice, safety checker or key stops it and starts another.
#[cfg(windows)]
#[derive(Default)]
struct BrainSlot {
    started: Option<StartedBrain>,
    key: Option<(String, BrainOptions)>,
}

#[cfg(windows)]
fn options_for(spec: &SessionSpec) -> BrainOptions {
    BrainOptions {
        provider: spec.provider.clone(),
        stt: spec.stt.clone(),
        stt_language: spec.stt_language.clone(),
        decider: spec.decider.clone(),
        env: spec.env.clone(),
    }
}

/// The bundled brain for this session: restarted when the Settings changed,
/// started when nothing listens, or the launcher's / someone else's brain.
#[cfg(windows)]
fn ensure_brain(
    slot: &Arc<Mutex<BrainSlot>>,
    spec: &SessionSpec,
    exe: &std::path::Path,
) -> Result<(String, Option<String>), String> {
    let options = options_for(spec);
    let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
    let want = (spec.brain_url.clone(), options.clone());
    if slot.key.as_ref() != Some(&want) {
        // Drop the old brain first: a change of model or key starts a fresh
        // brain on the same port (its owner token is new).
        slot.started = None;
        slot.key = None;
    }
    let ensured = brain::ensure_with_options(
        &spec.brain_url,
        exe,
        brain::START_WAIT,
        freefall_client_core::owner::from_env(&spec.brain_url),
        &options,
    )?;
    if let Some(started) = &ensured.started {
        for note in started.notes() {
            eprintln!("brain: {note}");
        }
        slot.started = Some(ensured.started.unwrap_or_else(|| unreachable!()));
        slot.key = Some((ensured.url.clone(), options));
        return Ok((ensured.url, ensured.owner_token));
    }
    // A brain this UI did not start (the launcher's, or someone else's).
    slot.key = Some((ensured.url.clone(), options));
    Ok((ensured.url, ensured.owner_token))
}

fn run_ui(a: Args, raw: Vec<String>, hidden: bool, driver: freefall_ui::selftest_cli::DriverArgs) -> i32 {
    #[cfg(windows)]
    let exe = Arc::new(std::env::current_exe().unwrap_or_default());
    #[cfg(windows)]
    let slot: Arc<Mutex<BrainSlot>> = Arc::new(Mutex::new(BrainSlot::default()));
    #[cfg(windows)]
    let exe2 = exe.clone();
    let initial_url = if raw.iter().any(|f| f == "--brain") {
        a.brain.clone()
    } else {
        freefall_client_core::protocol::DEFAULT_BRAIN_URL.to_string()
    };
    let hooks = Hooks {
        open: Arc::new(
            move |spec: &SessionSpec, log: &mut dyn FnMut(String)| -> Result<Opened, String> {
                #[cfg(windows)]
                let (url, owner_token) = ensure_brain(&slot, spec, &exe2)?;
                #[cfg(not(windows))]
                let (url, owner_token) = (spec.brain_url.clone(), None);
                open_session(spec, &url, owner_token, log)
            },
        ),
        poll_pointer: Some(Box::new(windows_pointer)),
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

/// Open one session with the real Windows backends (Windows only).
#[cfg(windows)]
pub fn open_session(
    spec: &SessionSpec,
    url: &str,
    owner_token: Option<String>,
    log: &mut dyn FnMut(String),
) -> Result<Opened, String> {
    freefall_windows::win::init()?;
    let target = spec
        .private_app
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(freefall_windows::win::find_target)
        .transpose()?;
    let backends = freefall_windows::win::backends(target, spec.mode == Mode::Background)?;
    let monitor = freefall_windows::win::monitor::Monitor::start()?;
    let t = WsTransport::connect(url, std::time::Duration::from_secs(10))?;
    let mut cfg = session_thread::client_config(freefall_windows::CLIENT_NAME, spec);
    cfg.owner_token = owner_token;
    if let Some(tg) = target {
        let displays = backends.capture.displays();
        let display = if displays.len() <= 1 {
            displays.first().map(|d| d.id).unwrap_or(1)
        } else {
            freefall_client_core::privacy::private_display(tg, &displays, &backends.capture.windows())
                .ok_or_else(|| format!("no visible window of {:?} on any display", spec.private_app))?
        };
        cfg.scope = freefall_client_core::privacy::CaptureScope::Private {
            display,
            binding: tg,
            name: spec.private_app.clone().unwrap_or_default(),
        };
    }
    let client = Client::new(cfg, t, backends);
    log(format!("connected to {url} (mode {})", spec.mode.as_str()));
    Ok(Opened {
        client,
        monitor: Some(Box::new(move || monitor.drain())),
        keep: None,
        notes: Vec::new(),
    })
}

/// Open one session: on Windows the real backends; elsewhere say where they
/// run (the UI still compiles and can be checked from macOS/Linux).
#[cfg(not(windows))]
pub fn open_session(
    _spec: &SessionSpec,
    _url: &str,
    _owner_token: Option<String>,
    _log: &mut dyn FnMut(String),
) -> Result<Opened, String> {
    Err("the real Windows backends run on Windows only".into())
}

/// The pointer in physical pixels (per-monitor DPI aware), or None.
#[cfg(windows)]
fn windows_pointer() -> Option<(f64, f64)> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
    // SAFETY: a plain read of the cursor position.
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p) }.ok()?;
    Some((p.x as f64, p.y as f64))
}

#[cfg(not(windows))]
fn windows_pointer() -> Option<(f64, f64)> {
    None
}

/// Running apps for the pickers: the process image names of the visible
/// top-level windows (explorer and Freefall left out), sorted.
#[cfg(windows)]
fn running_apps() -> Vec<String> {
    let raws = freefall_windows::win::probe::raw_windows();
    freefall_windows::winlist::running_apps(
        &raws,
        &freefall_windows::win::probe::image_path,
        &freefall_windows::win::probe::title,
    )
}

#[cfg(not(windows))]
fn running_apps() -> Vec<String> {
    Vec::new()
}

/// The system DPI for the self-test (96 = 100% scaling).
#[cfg(windows)]
fn system_dpi() -> Option<u32> {
    // SAFETY: a plain read of the system DPI; the process is per-monitor DPI
    // aware (win::init set it before the UI starts).
    let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForSystem() };
    (dpi > 0).then_some(dpi)
}

#[cfg(not(windows))]
fn system_dpi() -> Option<u32> {
    None
}
