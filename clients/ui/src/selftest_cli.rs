//! The command-line entry points for the UI's automated verification:
//! `--self-test DIR` (deterministic checks, exit code 0 when all pass) and
//! `--test-driver PORT --test-driver-dir DIR` (loopback control channel).
//! Kept in one module so both platform binaries parse the same flags.

use std::path::PathBuf;

/// What the `--test-driver` flags asked for.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DriverArgs {
    pub port: Option<u16>,
    pub dir: Option<PathBuf>,
}

/// Flags `--test-driver` owns; stripped before the shared CLI parser sees
/// the arguments.
const DRIVER_FLAGS: [&str; 2] = ["--test-driver", "--test-driver-dir"];

pub fn driver_args(raw: &[String]) -> DriverArgs {
    let mut out = DriverArgs::default();
    let mut it = raw.iter();
    while let Some(f) = it.next() {
        match f.as_str() {
            "--test-driver" => out.port = Some(it.next().and_then(|v| v.parse().ok()).unwrap_or(0)),
            "--test-driver-dir" => out.dir = it.next().map(PathBuf::from),
            _ => {}
        }
    }
    out
}

/// Remove `--test-driver PORT` and `--test-driver-dir DIR` from `cli`.
pub fn strip_driver_flags(cli: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut skip = false;
    for a in cli {
        if skip {
            skip = false;
            continue;
        }
        if DRIVER_FLAGS.contains(&a.as_str()) {
            skip = true;
            continue;
        }
        out.push(a.clone());
    }
    out
}

/// If the arguments ask for `--self-test DIR` (or `--live-ui DIR`), run it
/// and return the process exit code. None: the normal UI starts.
pub fn maybe_run(raw: &[String]) -> Option<i32> {
    if let Some(i) = raw.iter().position(|a| a == "--self-test") {
        let dir = raw
            .get(i + 1)
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join(format!("freefall-selftest-{}", std::process::id())));
        let mic_seconds = raw
            .iter()
            .position(|a| a == "--self-test-mic")
            .and_then(|j| raw.get(j + 1))
            .and_then(|v| v.parse::<f64>().ok())
            .unwrap_or(0.0)
            .clamp(0.0, 30.0);
        let opts = crate::selftest::Options {
            mic_seconds,
            no_ui: raw.iter().any(|a| a == "--self-test-no-ui"),
        };
        // The platform-specific providers (running apps, pointer, DPI) are
        // registered by the binary's own `register_platform` before this.
        let report = crate::selftest::run(&dir, &opts, &mut |line| eprintln!("{line}"));
        let out = report.to_json();
        println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
        return Some(if report.ok() { 0 } else { 1 });
    }
    if let Some(i) = raw.iter().position(|a| a == "--live-ui") {
        let dir = raw
            .get(i + 1)
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join(format!("freefall-live-ui-{}", std::process::id())));
        let code = crate::selftest_live::run(&dir);
        return Some(code);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn driver_flags_are_parsed_and_stripped_before_the_shared_parser() {
        let raw: Vec<String> = [
            "--brain",
            "ws://127.0.0.1:9/v1/session",
            "--test-driver",
            "0",
            "--test-driver-dir",
            "/tmp/x",
            "--mode",
            "guide",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let d = driver_args(&raw);
        assert_eq!(d.port, Some(0));
        assert_eq!(d.dir, Some(PathBuf::from("/tmp/x")));
        let stripped = strip_driver_flags(&raw);
        assert_eq!(
            stripped,
            vec!["--brain", "ws://127.0.0.1:9/v1/session", "--mode", "guide"]
        );
        // No driver flags: nothing changes.
        let plain: Vec<String> = vec!["--mode".into(), "dry-run".into()];
        assert_eq!(strip_driver_flags(&plain), plain);
        assert_eq!(driver_args(&plain), DriverArgs::default());
    }
}
