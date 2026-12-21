//! The bundled brain for the Linux desktop UI (`freefall-linux-ui`): in an
//! AppImage or another install, start the brain next to the binary when
//! nothing listens on `--brain`, with the model, voice and key chosen in
//! Settings, and restart it when those change. The owner token handshake is
//! the same as the Windows client's (core `owner`).

use std::io::{BufRead, BufReader, Read};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use freefall_client_core::owner::{self, Place};

/// How long a brain may take to listen.
pub const START_WAIT: Duration = Duration::from_secs(60);
const KEEP_LINES: usize = 200;

/// The bundled brain's Python for the binary at `exe`:
/// AppImage: `<AppDir>/usr/bin/freefall-linux-ui` -> `<AppDir>/python/bin/python3`.
/// Installed copy: `<prefix>/bin/freefall-linux-ui` -> `<prefix>/brain/bin/python3`
/// or `<prefix>/brain/python/bin/python3`.
pub fn bundled_python(exe: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    let candidates = [
        dir.join("..").join("..").join("python").join("bin").join("python3"),
        dir.join("..").join("brain").join("bin").join("python3"),
        dir.join("..").join("brain").join("python").join("bin").join("python3"),
    ];
    candidates
        .into_iter()
        .find(|p| p.is_file())
        .map(|p| std::fs::canonicalize(&p).unwrap_or(p))
}

/// What the UI picked in Settings for the brain this launch starts.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BrainOptions {
    pub provider: Option<String>,
    pub stt: Option<String>,
    pub stt_language: Option<String>,
    pub decider: Option<String>,
    /// (variable name, value) pairs for the brain process only.
    pub env: Vec<(String, String)>,
}

impl BrainOptions {
    fn apply(&self, cmd: &mut Command) {
        if let Some(p) = self.provider.as_deref().filter(|v| !v.trim().is_empty()) {
            cmd.arg("--app-provider").arg(p);
        }
        if let Some(d) = self.decider.as_deref().filter(|v| !v.trim().is_empty()) {
            cmd.arg("--decider").arg(d);
        }
        if let Some(stt) = self.stt.as_deref().filter(|v| !v.trim().is_empty()) {
            cmd.arg("--stt").arg(stt);
        }
        if let Some(lang) = self.stt_language.as_deref().filter(|v| !v.trim().is_empty()) {
            cmd.arg("--stt-language").arg(lang);
        }
        for (name, value) in &self.env {
            cmd.env(name, value);
        }
        // The app-supplied keys (names only; the values are the env vars
        // above). The brain names the missing key as "Paste it in Settings >
        // Models" and trusts those names as the app's key list.
        if !self.env.is_empty() {
            let mut names: Vec<&str> = self.env.iter().map(|(n, _)| n.as_str()).collect();
            names.sort_unstable();
            names.dedup();
            cmd.env("FREEFALL_APP_KEYS", names.join(","));
        }
    }
}

/// The brain command on `addr`. `token`: the owner token the brain proves.
pub fn command(python: &Path, addr: SocketAddr, token: &str) -> Command {
    command_with(python, addr, token, &BrainOptions::default())
}

/// [`command`] with the UI's Settings.
pub fn command_with(python: &Path, addr: SocketAddr, token: &str, options: &BrainOptions) -> Command {
    let mut cmd = Command::new(python);
    cmd.args(["-I", "-B", "-m", "freefall.cli", "serve", "--host"])
        .arg(addr.ip().to_string())
        .arg("--port")
        .arg(addr.port().to_string())
        .arg("--only-named-hosted")
        .env("FREEFALL_EXIT_WITH_APP", "1")
        .env(owner::TOKEN_ENV, token);
    options.apply(&mut cmd);
    cmd
}

/// Whether something accepts connections at `addr`.
pub fn listening(addr: SocketAddr) -> bool {
    TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok()
}

/// A brain this UI started. Dropping it stops the brain.
pub struct StartedBrain {
    child: Child,
    output: Arc<Mutex<Vec<String>>>,
    readers: Vec<JoinHandle<()>>,
}

impl StartedBrain {
    pub fn start(mut cmd: Command, addr: SocketAddr, wait: Duration) -> Result<Self, String> {
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                format!(
                    "cannot start the bundled brain ({}): {e}",
                    cmd.get_program().to_string_lossy()
                )
            })?;
        let output = Arc::new(Mutex::new(Vec::new()));
        let mut readers = Vec::new();
        if let Some(out) = child.stdout.take() {
            readers.push(read_lines(out, output.clone()));
        }
        if let Some(err) = child.stderr.take() {
            readers.push(read_lines(err, output.clone()));
        }
        let mut brain = StartedBrain { child, output, readers };
        let start = Instant::now();
        loop {
            if let Ok(Some(status)) = brain.child.try_wait() {
                brain.stop();
                return Err(format!(
                    "the brain exited ({}) before it listened on {addr}.{}",
                    describe(status),
                    brain.printed()
                ));
            }
            if listening(addr) {
                return Ok(brain);
            }
            if start.elapsed() >= wait {
                brain.stop();
                return Err(format!(
                    "the brain did not listen on {addr} within {} s, so it was stopped.{}",
                    wait.as_secs(),
                    brain.printed()
                ));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// The brain's notes so far (missing keys, the checker it fell back to).
    pub fn notes(&self) -> Vec<String> {
        let lines = self.output.lock().unwrap_or_else(|e| e.into_inner());
        lines.iter().filter(|l| l.starts_with("note:")).cloned().collect()
    }

    pub fn exited(&mut self) -> Option<String> {
        let status = self.child.try_wait().ok().flatten()?;
        self.stop();
        Some(format!(
            "the brain exited ({}) during the run.{}",
            describe(status),
            self.printed()
        ))
    }

    fn stop(&mut self) {
        drop(self.child.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
        for reader in self.readers.drain(..) {
            let _ = reader.join();
        }
    }

    fn printed(&self) -> String {
        let lines = self.output.lock().unwrap_or_else(|e| e.into_inner());
        if lines.is_empty() {
            return " It printed nothing.".into();
        }
        let mut text = String::from(" Its output:");
        for line in lines.iter() {
            text.push_str("\nbrain: ");
            text.push_str(line);
        }
        text
    }
}

impl Drop for StartedBrain {
    fn drop(&mut self) {
        self.stop();
    }
}

fn read_lines(stream: impl Read + Send + 'static, output: Arc<Mutex<Vec<String>>>) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stream);
        let mut buf = Vec::new();
        while matches!(reader.read_until(b'\n', &mut buf), Ok(n) if n > 0) {
            let line = String::from_utf8_lossy(&buf).trim_end().to_string();
            buf.clear();
            freefall_client_core::logs::append_line(&line);
            let mut lines = output.lock().unwrap_or_else(|e| e.into_inner());
            lines.push(line);
            if lines.len() > KEEP_LINES {
                lines.remove(0);
            }
        }
    })
}

fn describe(status: ExitStatus) -> String {
    match status.code() {
        Some(code) => format!("exit code {code}"),
        None => "stopped by a signal".into(),
    }
}

/// The brain a UI session talks to.
pub struct Ensured {
    pub started: Option<StartedBrain>,
    pub url: String,
    pub owner_token: Option<String>,
}

const PROBE_WAIT: Duration = Duration::from_secs(1);

pub fn ensure(url: &str, exe: &Path, wait: Duration) -> Result<Ensured, String> {
    ensure_with_options(url, exe, wait, owner::from_env(url), &BrainOptions::default())
}

pub fn ensure_with_options(
    url: &str,
    exe: &Path,
    wait: Duration,
    launcher: Option<String>,
    options: &BrainOptions,
) -> Result<Ensured, String> {
    let unverified = || Ensured {
        started: None,
        url: url.to_string(),
        owner_token: None,
    };
    let addr = freefall_client_core::transport::loopback_addr(url)?;
    if let Some(token) = launcher
        && listening(addr)
    {
        return Ok(Ensured {
            owner_token: Some(token),
            ..unverified()
        });
    }
    let Some(python) = bundled_python(exe) else {
        return Ok(unverified());
    };
    match owner::place(addr, &|a| owner::listener(a, PROBE_WAIT))? {
        Place::Use(_) => Ok(unverified()),
        Place::Start { addr, moved } => {
            if let Some(note) = moved {
                eprintln!("{note}");
            }
            eprintln!("Starting the bundled brain on {addr}. It stops when this run ends.");
            let token = owner::random_hex()?;
            let started = StartedBrain::start(command_with(&python, addr, &token, options), addr, wait)?;
            Ok(Ensured {
                started: Some(started),
                url: owner::url(addr),
                owner_token: Some(token),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[cfg(unix)]
    fn free_addr() -> SocketAddr {
        TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap()
    }

    #[test]
    fn the_bundled_python_is_found_in_the_appimage_and_an_install() {
        let root = std::env::temp_dir().join(format!("freefall-linux-brain-layout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let appimage = root.join("AppDir");
        std::fs::create_dir_all(appimage.join("usr/bin")).unwrap();
        std::fs::create_dir_all(appimage.join("python/bin")).unwrap();
        std::fs::write(appimage.join("python/bin/python3"), b"").unwrap();
        let exe = appimage.join("usr/bin/freefall-linux-ui");
        assert_eq!(bundled_python(&exe), Some(appimage.join("python/bin/python3")));
        let install = root.join("install");
        std::fs::create_dir_all(install.join("bin")).unwrap();
        std::fs::create_dir_all(install.join("brain/bin")).unwrap();
        std::fs::write(install.join("brain/bin/python3"), b"").unwrap();
        assert_eq!(
            bundled_python(&install.join("bin/freefall-linux-ui")),
            Some(install.join("brain/bin/python3"))
        );
        assert_eq!(bundled_python(Path::new("freefall-linux-ui")), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_command_carries_the_owner_token_and_settings() {
        let addr: SocketAddr = "127.0.0.1:8799".parse().unwrap();
        let opts = BrainOptions {
            provider: Some("openrouter:anthropic/claude-haiku-5.5".into()),
            stt: Some("whisper-local".into()),
            stt_language: Some("en".into()),
            decider: Some("local".into()),
            env: vec![("OPENROUTER_API_KEY".into(), "secret-value".into())],
        };
        let cmd = command_with(Path::new("python3"), addr, &"a".repeat(64), &opts);
        let args: Vec<_> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(
            args,
            [
                "-I",
                "-B",
                "-m",
                "freefall.cli",
                "serve",
                "--host",
                "127.0.0.1",
                "--port",
                "8799",
                "--only-named-hosted",
                "--app-provider",
                "openrouter:anthropic/claude-haiku-5.5",
                "--decider",
                "local",
                "--stt",
                "whisper-local",
                "--stt-language",
                "en"
            ]
        );
        assert!(
            !args.iter().any(|a| a.contains("secret")),
            "the key is never an argument"
        );
        let envs: Vec<_> = cmd.get_envs().collect();
        assert!(envs.contains(&("OPENROUTER_API_KEY".as_ref(), Some("secret-value".as_ref()))));
        assert!(envs.contains(&("FREEFALL_OWNER_TOKEN".as_ref(), Some("a".repeat(64).as_ref()))));
    }

    #[test]
    fn nothing_starts_outside_an_install_or_when_a_brain_listens() {
        let exe = Path::new("freefall-linux-ui");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}/v1/session", listener.local_addr().unwrap());
        let ensured = ensure(&url, exe, START_WAIT).unwrap();
        assert!(ensured.started.is_none() && ensured.owner_token.is_none());
        assert!(ensure("ws://example.com:8765/v1/session", exe, START_WAIT).is_err());
    }

    #[cfg(unix)]
    fn sh(script: &str) -> Command {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", script]);
        cmd
    }

    #[cfg(unix)]
    #[test]
    fn a_listening_brain_is_used_and_stopped_on_drop() {
        let addr = free_addr();
        let script = format!(
            "echo 'note: model x needs KEY, which is not set'; \
             exec python3 -c 'import socket, time; s = socket.socket(); \
             s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1); s.bind((\"127.0.0.1\", {})); s.listen(); time.sleep(60)'",
            addr.port()
        );
        let mut brain = StartedBrain::start(sh(&script), addr, Duration::from_secs(20)).unwrap();
        assert_eq!(brain.notes(), ["note: model x needs KEY, which is not set"]);
        assert!(brain.exited().is_none(), "still running");
        drop(brain);
        assert!(!listening(addr), "the brain stopped with the run");
    }

    #[cfg(unix)]
    #[test]
    fn a_brain_that_exits_at_once_reports_its_own_output() {
        let cmd = sh("echo 'brain python: test'; echo 'ModuleNotFoundError: No module named freefall' >&2; exit 3");
        let addr = free_addr();
        let err = StartedBrain::start(cmd, addr, START_WAIT).err().unwrap();
        assert!(
            err.contains("the brain exited (exit code 3) before it listened"),
            "{err}"
        );
        assert!(
            err.contains("\nbrain: ModuleNotFoundError: No module named freefall"),
            "{err}"
        );
    }
}
