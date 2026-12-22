//! Built-in updates, the app's half (design: `src/freefall/update.py` and the
//! macOS app's `UpdateCheck.swift` / `UpdateController.swift`): check for a
//! newer signed release, download the installer through the brain (which
//! verifies the signed manifest and the installer's SHA-256), then install
//! it: a Windows MSI runs with `msiexec /i` (the per-user install, same as
//! the release workflow); a Linux AppImage replaces the running file and
//! restarts. A macOS DMG is not installed here.
//!
//! The brain owns the network, the signed manifest and the SHA-256
//! (`freefall update check|download --json`); this module parses the one JSON
//! object and drives the install.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The platform id the update feed uses for this build.
pub fn platform_id() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Some("windows-x64"),
        ("linux", "x86_64") => Some("linux-x86_64"),
        ("macos", "aarch64") => Some("macos-arm64"),
        _ => None,
    }
}

/// MAJOR.MINOR.PATCH, nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl Version {
    pub fn parse(text: &str) -> Option<Version> {
        let parts: Vec<&str> = text.trim().split('.').collect();
        if parts.len() != 3 {
            return None;
        }
        let mut nums = [0u64; 3];
        for (i, p) in parts.iter().enumerate() {
            if p.is_empty()
                || p.len() > 6
                || !p.bytes().all(|b| b.is_ascii_digit())
                || (*p != "0" && p.starts_with('0'))
            {
                return None;
            }
            nums[i] = p.parse().ok()?;
        }
        Some(Version {
            major: nums[0],
            minor: nums[1],
            patch: nums[2],
        })
    }
    pub fn text(self) -> String {
        format!("{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// True only for a strictly newer, well-formed version.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    match (Version::parse(candidate), Version::parse(current)) {
        (Some(c), Some(cur)) => c > cur,
        _ => false,
    }
}

/// A verified newer release (from `check`), or a verified file on disk (from
/// `download`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Offer {
    pub current: String,
    pub version: String,
    pub tag: String,
    pub notes_url: Option<String>,
    pub releases_url: Option<String>,
    pub asset_name: String,
    pub asset_size: u64,
    pub asset_sha256: String,
    pub path: Option<PathBuf>,
}

impl Offer {
    /// The installer's file name: no path separators, a bare file name.
    pub fn safe_asset_name(&self) -> bool {
        let n = &self.asset_name;
        !n.is_empty()
            && n.len() <= 128
            && n.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
            && !n.contains("..")
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Available(Offer),
    Downloaded(Offer),
    UpToDate(String),
    NoKey(String),
    NoBuild(String),
    Failed(String),
}

pub const UNREADABLE: &str = "Freefall could not read the update check's answer. Try again later.";

/// Parse the one JSON object `update check|download --json` prints. Any
/// surprise is a plain failure, and an offer that is not strictly newer than
/// `current` is refused here too.
pub fn parse_answer(text: &str, current: &str) -> Outcome {
    let Some(line) = text.lines().rev().find(|l| l.trim_start().starts_with('{')) else {
        return Outcome::Failed(UNREADABLE.into());
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
        return Outcome::Failed(UNREADABLE.into());
    };
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_string);
    let releases_url = s("releases_url");
    let fail = |m: String| Outcome::Failed(m);
    match s("status").as_deref() {
        Some("up_to_date") => Outcome::UpToDate(s("message").unwrap_or_else(|| "Freefall is up to date.".into())),
        Some("no_key") => Outcome::NoKey(s("message").unwrap_or_else(|| "This build cannot verify updates.".into())),
        Some("no_build") => {
            Outcome::NoBuild(s("message").unwrap_or_else(|| "There is no build for this system.".into()))
        }
        Some("error") => fail(s("error").unwrap_or_else(|| UNREADABLE.into())),
        Some(status @ ("available" | "downloaded")) => {
            let Some(version) = s("version") else {
                return fail(UNREADABLE.into());
            };
            let Some(tag) = s("tag") else {
                return fail(UNREADABLE.into());
            };
            let asset = v.get("asset").cloned().unwrap_or_default();
            let asset_name = asset.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string();
            let size = asset.get("size").and_then(|x| x.as_u64()).unwrap_or(0);
            let sha = asset.get("sha256").and_then(|x| x.as_str()).unwrap_or("").to_string();
            let safe_name = !asset_name.is_empty()
                && asset_name.len() <= 128
                && asset_name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
                && !asset_name.contains("..");
            if tag != format!("v{version}")
                || size == 0
                || sha.len() != 64
                || !sha.bytes().all(|b| b.is_ascii_hexdigit())
                || !safe_name
            {
                return fail(UNREADABLE.into());
            }
            if !is_newer(&version, current) {
                return fail(format!(
                    "The update would not be newer than {current}, so it was refused."
                ));
            }
            let offer = Offer {
                current: current.to_string(),
                version,
                tag,
                notes_url: s("notes_url"),
                releases_url,
                asset_name,
                asset_size: size,
                asset_sha256: sha,
                path: s("path").map(PathBuf::from),
            };
            if status == "available" {
                Outcome::Available(offer)
            } else {
                // The download must be inside the folder we chose: an
                // absolute path ending in the manifest's asset name.
                let ok = offer.safe_asset_name()
                    && offer.path.as_ref().is_some_and(|p| {
                        p.is_absolute() && p.file_name().is_some_and(|n| n == offer.asset_name.as_str())
                    });
                if !ok {
                    return fail(UNREADABLE.into());
                }
                Outcome::Downloaded(offer)
            }
        }
        _ => fail(UNREADABLE.into()),
    }
}

/// Download progress lines on stderr: `{"progress": N, "total": M}`.
pub fn progress(line: &str) -> Option<(u64, u64)> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    let done = v.get("progress")?.as_u64()?;
    let total = v.get("total")?.as_u64()?;
    (total > 0).then_some((done, total))
}

/// Where a downloaded installer is kept (`~/.freefall/updates`, private).
pub fn updates_dir() -> PathBuf {
    freefall_client_core::logs::dir().join("updates")
}

/// The brain command for `update check|download`, using the Python the
/// platform starter uses (bundled brain first, then a project venv).
pub fn python_command(args: &[&str]) -> Result<Command, String> {
    let exe = std::env::current_exe().unwrap_or_default();
    let python = bundled_python(&exe).ok_or_else(|| "The bundled brain was not found next to the app.".to_string())?;
    let mut cmd = Command::new(python);
    cmd.args(["-I", "-B", "-m", "freefall.cli", "update"]);
    cmd.args(args);
    Ok(cmd)
}

/// The bundled brain's Python (or a project venv for a development run).
pub fn bundled_python(exe: &Path) -> Option<PathBuf> {
    if let Some(dir) = exe.parent() {
        let candidates: Vec<PathBuf> = if cfg!(windows) {
            vec![dir.join("..").join("brain").join("python").join("python.exe")]
        } else {
            vec![
                dir.join("..").join("..").join("python").join("bin").join("python3"),
                dir.join("..").join("brain").join("bin").join("python3"),
                dir.join("..").join("brain").join("python").join("bin").join("python3"),
            ]
        };
        if let Some(p) = candidates.into_iter().find(|p| p.is_file()) {
            return Some(p);
        }
    }
    // A development run from the repository: the venv next to pyproject.toml
    // (Windows keeps its interpreters in Scripts\, virtualenv in bin\).
    let mut dir = std::env::current_dir().ok()?;
    loop {
        let venv = dir.join(".venv");
        for rel in ["Scripts/python.exe", "bin/python"] {
            let python = venv.join(rel);
            if python.is_file() {
                return Some(python);
            }
        }
        if !dir.pop() {
            return None;
        }
    }
}

/// Whether installing is safe right now: a task must not be running during
/// an install (macOS's `installGate`).
pub fn install_gate(task_running: bool) -> Result<(), String> {
    if task_running {
        Err("A task is running. Stop it, then install the update.".into())
    } else {
        Ok(())
    }
}

/// The installer file of a downloaded offer, checked by name.
pub fn verified_installer(offer: &Offer) -> Result<PathBuf, String> {
    if !offer.safe_asset_name() {
        return Err("The update's file name is not safe, so it was not installed.".into());
    }
    let Some(path) = &offer.path else {
        return Err("The update was not downloaded to a file.".into());
    };
    if !path.is_file() {
        return Err("The downloaded update file is gone. Check for updates again.".into());
    }
    Ok(path.clone())
}

/// Install a downloaded installer and relaunch. Windows: `msiexec /i` (the
/// per-user MSI, as the release ships it); Linux: the AppImage replaces the
/// running file atomically and the new file is started.
pub fn install_and_restart(offer: &Offer) -> Result<(), String> {
    let path = verified_installer(offer)?;
    #[cfg(windows)]
    {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        if ext != "msi" {
            return Err("This update file is not a Windows installer (MSI), so it was not installed.".into());
        }
        let exe = std::env::current_exe().map_err(|e| format!("cannot tell where Freefall is installed: {e}"))?;
        let helper = restart_script(&path, &exe)?;
        Command::new("cmd")
            .args(["/C", "start", "", "/MIN"])
            .arg(&helper)
            .spawn()
            .map_err(|e| format!("cannot start the installer: {e}"))?;
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        if std::env::var_os("APPIMAGE").is_none() && std::env::var_os("FREEFALL_APPIMAGE").is_none() {
            return Err(
                "This build is not running from an AppImage, so it cannot replace itself. Download the new AppImage from the releases page."
                    .into(),
            );
        }
        let exe = std::env::current_exe().map_err(|e| format!("cannot tell where Freefall is installed: {e}"))?;
        let target = std::env::var_os("APPIMAGE")
            .map(PathBuf::from)
            .unwrap_or_else(|| exe.clone());
        // Replace next to the running AppImage (same filesystem, atomic rename),
        // keeping the old file until the copy is in place; the helper waits for
        // this process to exit, swaps and starts the new AppImage.
        let staged = target.with_extension(format!("update-{}", std::process::id()));
        std::fs::copy(&path, &staged).map_err(|e| format!("cannot stage the new AppImage: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755));
        }
        let pid = std::process::id();
        let script = format!(
            "while kill -0 {pid} 2>/dev/null; do sleep 0.2; done; mv -f '{}' '{}' && ( '{}' >/dev/null 2>&1 & )",
            shell_quote(&staged.display().to_string()),
            shell_quote(&target.display().to_string()),
            shell_quote(&target.display().to_string()),
        );
        Command::new("sh")
            .args(["-c", &script])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("cannot start the update helper: {e}"))?;
        Ok(())
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = path;
        Err("Installing an update from inside the app is not supported on this system.".into())
    }
}

#[cfg(windows)]
fn restart_script(msi: &Path, exe: &Path) -> Result<PathBuf, String> {
    let dir = updates_dir();
    let _ = std::fs::create_dir_all(&dir);
    let helper = dir.join("install-update.cmd");
    let pid = std::process::id();
    // Wait for this process to exit, run msiexec silently, then start Freefall again.
    let text = format!(
        "@echo off\r\n\
         :wait\r\n\
         tasklist /FI \"PID eq {pid}\" | find \"{pid}\" >nul\r\n\
         if not errorlevel 1 (ping -n 1 127.0.0.1 >nul & goto wait)\r\n\
         msiexec /i \"{}\" /qn /norestart\r\n\
         if errorlevel 0 start \"\" \"{}\"\r\n",
        msi.display(),
        exe.display()
    );
    std::fs::write(&helper, text).map_err(|e| format!("cannot write the update helper: {e}"))?;
    Ok(helper)
}

#[cfg(target_os = "linux")]
fn shell_quote(s: &str) -> String {
    s.replace('\'', "'\\''")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn absolute_path(file: &str) -> String {
        if cfg!(windows) {
            format!("C:\\tmp\\updates\\{file}")
        } else {
            format!("/tmp/updates/{file}")
        }
    }

    fn answer(status: &str, version: &str) -> String {
        serde_json::json!({
            "status": status,
            "current": "0.3.0",
            "version": version,
            "tag": format!("v{version}"),
            "published": "2026-12-01",
            "notes_url": "https://github.com/x/y/releases/tag/v0.4.0",
            "releases_url": "https://github.com/x/y/releases",
            "platform": "linux-x86_64",
            "asset": {"name": "Freefall-linux-x86_64.AppImage", "size": 100, "sha256": "a".repeat(64)},
            "path": absolute_path("Freefall-linux-x86_64.AppImage")
        })
        .to_string()
    }

    #[test]
    fn versions_compare_strictly_and_garbage_is_not_newer() {
        assert!(is_newer("0.4.0", "0.3.0"));
        assert!(is_newer("0.10.0", "0.9.9"));
        assert!(!is_newer("0.3.0", "0.3.0"));
        assert!(!is_newer("0.2.9", "0.3.0"));
        assert!(!is_newer("v0.4.0", "0.3.0"));
        assert!(!is_newer("0.4", "0.3.0"));
        assert!(!is_newer("0.04.0", "0.3.0"));
        assert_eq!(Version::parse("1.2.3").unwrap().text(), "1.2.3");
        assert_eq!(Version::parse("1.2.3-beta"), None);
    }

    #[test]
    fn the_brains_answer_parses_and_refuses_unsafe_or_old_offers() {
        let out = parse_answer(&answer("available", "0.4.0"), "0.3.0");
        let Outcome::Available(o) = out else { panic!("{out:?}") };
        assert_eq!(o.version, "0.4.0");
        assert_eq!(o.asset_name, "Freefall-linux-x86_64.AppImage");
        assert!(o.safe_asset_name());
        // "downloaded" needs an absolute path ending in the safe asset name.
        let Outcome::Downloaded(d) = parse_answer(&answer("downloaded", "0.4.0"), "0.3.0") else {
            panic!("downloaded")
        };
        assert_eq!(
            d.path,
            Some(PathBuf::from(absolute_path("Freefall-linux-x86_64.AppImage")))
        );
        // An offer that is not newer than the running version is refused.
        assert!(matches!(
            parse_answer(&answer("available", "0.3.0"), "0.3.0"),
            Outcome::Failed(ref m) if m.contains("would not be newer")
        ));
        // A traversal in the asset name is refused.
        let mut bad: serde_json::Value = serde_json::from_str(&answer("available", "0.4.0")).unwrap();
        bad["asset"]["name"] = serde_json::json!("../evil");
        assert!(!matches!(
            parse_answer(&bad.to_string(), "0.3.0"),
            Outcome::Available(_)
        ));
        // A path outside the folder (not ending in the asset name) is refused.
        let mut bad: serde_json::Value = serde_json::from_str(&answer("downloaded", "0.4.0")).unwrap();
        bad["path"] = serde_json::json!("/etc/passwd");
        assert!(matches!(parse_answer(&bad.to_string(), "0.3.0"), Outcome::Failed(_)));
        // Other statuses.
        let up = parse_answer(
            r#"{"status":"up_to_date","message":"Freefall is up to date."}"#,
            "0.3.0",
        );
        assert_eq!(up, Outcome::UpToDate("Freefall is up to date.".into()));
        assert!(matches!(
            parse_answer(r#"{"status":"no_key","message":"no key"}"#, "0.3.0"),
            Outcome::NoKey(_)
        ));
        assert!(matches!(
            parse_answer(r#"{"status":"no_build","message":"none"}"#, "0.3.0"),
            Outcome::NoBuild(_)
        ));
        assert!(matches!(parse_answer("not json", "0.3.0"), Outcome::Failed(_)));
        assert!(
            matches!(parse_answer("{}\n{\"status\":\"error\",\"error\":\"boom\"}", "0.3.0"), Outcome::Failed(m) if m == "boom")
        );
        // Progress lines.
        assert_eq!(progress(r#"{"progress": 5, "total": 10}"#), Some((5, 10)));
        assert_eq!(progress("hello"), None);
        assert_eq!(install_gate(false), Ok(()));
        assert!(install_gate(true).is_err());
        // An installer that is gone is refused.
        let gone = Offer {
            path: Some(PathBuf::from("/nonexistent/Freefall.AppImage")),
            asset_name: "Freefall.AppImage".into(),
            ..Offer::default()
        };
        assert!(verified_installer(&gone).is_err());
        let bad = Offer {
            path: Some(PathBuf::from("/tmp/x")),
            asset_name: "../x".into(),
            ..Offer::default()
        };
        assert!(verified_installer(&bad).is_err());
    }
}

/// `freefall serve` as the platform starter builds it, for the self-test's
/// command-line check: the same flags and environment, OS-neutral.
pub fn brain_command_with(
    python: &Path,
    addr: std::net::SocketAddr,
    token: &str,
    options: &BrainRunOptions,
) -> Command {
    let mut cmd = Command::new(python);
    cmd.args(["-I", "-B", "-m", "freefall.cli", "serve", "--host"])
        .arg(addr.ip().to_string())
        .arg("--port")
        .arg(addr.port().to_string())
        .arg("--only-named-hosted")
        .env("FREEFALL_EXIT_WITH_APP", "1")
        .env(freefall_client_core::owner::TOKEN_ENV, token);
    if let Some(p) = options.provider.as_deref().filter(|v| !v.trim().is_empty()) {
        cmd.arg("--app-provider").arg(p);
    }
    if let Some(d) = options.decider.as_deref().filter(|v| !v.trim().is_empty()) {
        cmd.arg("--decider").arg(d);
    }
    if let Some(s) = options.stt.as_deref().filter(|v| !v.trim().is_empty()) {
        cmd.arg("--stt").arg(s);
    }
    if let Some(l) = options.stt_language.as_deref().filter(|v| !v.trim().is_empty()) {
        cmd.arg("--stt-language").arg(l);
    }
    let mut names: Vec<&str> = Vec::new();
    for (name, value) in &options.env {
        cmd.env(name, value);
        names.push(name.as_str());
    }
    if !names.is_empty() {
        names.sort_unstable();
        names.dedup();
        cmd.env("FREEFALL_APP_KEYS", names.join(","));
    }
    cmd
}

/// Settings for a brain started by the UI (the same fields the platform
/// starters pass).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BrainRunOptions {
    pub provider: Option<String>,
    pub stt: Option<String>,
    pub stt_language: Option<String>,
    pub decider: Option<String>,
    pub env: Vec<(String, String)>,
}

/// The self-test's update step: run the brain's `update check` and
/// `update download` against a local signed feed (the env names the test
/// feed and its keys), parse both answers through [`parse_answer`] and
/// confirm the downloaded file's SHA-256 matches the manifest. The bytes
/// come from the signed manifest the brain verified.
pub fn self_test_update(python: &Path, env: &[(String, String)], to_dir: &Path) -> serde_json::Value {
    let current = env!("CARGO_PKG_VERSION");
    let Some(platform) = platform_id() else {
        return serde_json::json!({"ok": false, "why": "no update platform for this system"});
    };
    let _ = std::fs::create_dir_all(to_dir);
    // A dev build has no `freefall` in the bundled venv: PYTHONPATH (from
    // the repo's src) is honoured only when given; an install ignores it.
    let dev_path = env.iter().find(|(k, _)| k == "PYTHONPATH").map(|(_, v)| v.clone());
    let run = |args: &[&str]| -> Result<String, String> {
        let mut cmd = Command::new(python);
        if dev_path.is_some() {
            cmd.args(["-B", "-m", "freefall.cli", "update"]);
        } else {
            cmd.args(["-I", "-B", "-m", "freefall.cli", "update"]);
        }
        cmd.args(args);
        for (k, v) in env {
            cmd.env(k, v);
        }
        let out = cmd.output().map_err(|e| e.to_string())?;
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        if text.lines().any(|l| l.trim_start().starts_with('{')) {
            Ok(text)
        } else {
            Err(err)
        }
    };
    let check_text = match run(&["check", "--json", "--current", current, "--platform", platform]) {
        Ok(t) => t,
        Err(e) => return serde_json::json!({"ok": false, "stage": "check", "why": e}),
    };
    let check = parse_answer(&check_text, current);
    let Offer {
        asset_name,
        asset_sha256,
        asset_size,
        ..
    } = match &check {
        Outcome::Available(o) => o.clone(),
        other => return serde_json::json!({"ok": false, "stage": "check", "outcome": format!("{other:?}")}),
    };
    let dl_text = match run(&[
        "download",
        "--json",
        "--current",
        current,
        "--platform",
        platform,
        "--to",
        &to_dir.display().to_string(),
    ]) {
        Ok(t) => t,
        Err(e) => return serde_json::json!({"ok": false, "stage": "download", "why": e}),
    };
    let Outcome::Downloaded(offer) = parse_answer(&dl_text, current) else {
        return serde_json::json!({"ok": false, "stage": "download", "why": "not a downloaded answer"});
    };
    let Some(path) = &offer.path else {
        return serde_json::json!({"ok": false, "stage": "download", "why": "no path"});
    };
    let bytes = std::fs::read(path).unwrap_or_default();
    let digest = sha256_hex(&bytes);
    let ok = offer.asset_name == asset_name
        && offer.asset_sha256 == asset_sha256
        && bytes.len() as u64 == asset_size
        && digest == asset_sha256
        && verified_installer(&offer).is_ok();
    serde_json::json!({
        "ok": ok,
        "version": offer.version,
        "asset": offer.asset_name,
        "size": bytes.len(),
        "sha256": digest,
        "installer_ok": verified_installer(&offer).is_ok(),
    })
}

/// SHA-256 as lowercase hex (pure Rust, for the self-test's integrity check).
fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98,
        0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786,
        0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8,
        0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
        0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819,
        0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a,
        0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let ml = (data.len() as u64) * 8;
    let mut m = data.to_vec();
    m.push(0x80);
    while m.len() % 64 != 56 {
        m.push(0);
    }
    m.extend_from_slice(&ml.to_be_bytes());
    for chunk in m.chunks(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([chunk[4 * i], chunk[4 * i + 1], chunk[4 * i + 2], chunk[4 * i + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut s = String::new();
    for v in h {
        s.push_str(&format!("{v:08x}"));
    }
    s
}
