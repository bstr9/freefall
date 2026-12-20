//! The brain's log on disk (`~/.freefall/brain.log`, rotated to
//! `brain.1.log`..`brain.3.log`), written by the bundled brain starter so
//! "Copy a report" can include the allowlisted error lines without ever
//! keeping the full screens, requests or keys. The report's own allowlist
//! and redaction (`freefall-ui`'s `report`) decide what leaves the machine.

use std::io::Write;
use std::path::{Path, PathBuf};

pub const FILE_NAME: &str = "brain.log";
pub const KEEP_PREVIOUS: usize = 3;
/// Rotate once the log reaches this size (one file is one day's noise).
pub const MAX_BYTES: u64 = 512 * 1024;

/// The folder the logs live in: next to the consent file (`~/.freefall`), or
/// `$FREEFALL_DATA_DIR` when the brain keeps its data elsewhere.
pub fn dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("FREEFALL_DATA_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    crate::consent::default_path()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from(".freefall"))
}

pub fn path() -> PathBuf {
    dir().join(FILE_NAME)
}

fn rotate(file: &Path) {
    let prev = |n: usize| -> PathBuf {
        let name = format!("{}.{n}.log", FILE_NAME.trim_end_matches(".log"));
        file.with_file_name(name)
    };
    let _ = std::fs::remove_file(prev(KEEP_PREVIOUS));
    for n in (1..KEEP_PREVIOUS).rev() {
        let _ = std::fs::rename(prev(n), prev(n + 1));
    }
    let _ = std::fs::rename(file, prev(1));
}

/// Append one brain output line to `brain.log`, rotating first when the file
/// is full. Never fails the brain: a log that cannot be written is skipped.
pub fn append_line(line: &str) {
    append_line_at(&path(), line);
}

fn append_line_at(file: &Path, line: &str) {
    if let Some(parent) = file.parent()
        && !parent.is_dir()
    {
        let _ = std::fs::create_dir_all(parent);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }
    if std::fs::metadata(file).is_ok_and(|m| m.len() >= MAX_BYTES) {
        rotate(file);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(file) {
        let _ = writeln!(f, "{line}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
        }
    }
}

fn tail(path: &Path, max_bytes: usize) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let start = bytes.len().saturating_sub(max_bytes);
    Some(String::from_utf8_lossy(&bytes[start..]).into_owned())
}

/// The last `max_bytes` of each brain log, current first. Missing files are
/// skipped.
pub fn recent(max_bytes: usize) -> Vec<(String, String)> {
    recent_at(&path(), max_bytes)
}

fn recent_at(file: &Path, max_bytes: usize) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if let Some(text) = tail(file, max_bytes) {
        out.push((FILE_NAME.to_string(), text));
    }
    let folder = file.parent().unwrap_or(Path::new("."));
    for n in 1..=KEEP_PREVIOUS {
        let name = format!("brain.{n}.log");
        if let Some(text) = tail(&folder.join(&name), max_bytes) {
            out.push((name, text));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_appended_and_rotation_keeps_three_previous_logs() {
        let dir = std::env::temp_dir().join(format!("freefall-logs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join(FILE_NAME);
        append_line_at(&file, "brain listening on 127.0.0.1:8765");
        append_line_at(&file, "task 1 done: hi");
        assert!(std::fs::read_to_string(&file).unwrap().contains("task 1 done: hi"));
        // Fill and rotate: current is small again, previous kept newest first.
        std::fs::write(&file, vec![b'x'; MAX_BYTES as usize]).unwrap();
        append_line_at(&file, "after rotate");
        assert!(std::fs::read_to_string(&file).unwrap().starts_with("after rotate"));
        let names: Vec<String> = recent_at(&file, 64).into_iter().map(|(n, _)| n).collect();
        assert!(names.contains(&"brain.log".to_string()));
        assert!(names.contains(&"brain.1.log".to_string()), "{names:?}");
        assert!(recent_at(&file, 64)[0].1.contains("after rotate"));
        // A second rotation keeps the newer previous log as brain.1.log.
        let mut filled = vec![b'y'; MAX_BYTES as usize - 8];
        filled.extend_from_slice(b"\nafter rotate\n");
        std::fs::write(&file, filled).unwrap();
        append_line_at(&file, "after second rotate");
        let names: Vec<String> = recent_at(&file, 64).into_iter().map(|(n, _)| n).collect();
        assert!(
            names.contains(&"brain.1.log".to_string()) && names.contains(&"brain.2.log".to_string()),
            "{names:?}"
        );
        let prev1 = std::fs::read_to_string(dir.join("brain.1.log")).unwrap();
        assert!(prev1.ends_with("after rotate\n"), "{prev1:?}");
        // `recent` keeps only the tail.
        let big = tail(&file, 4).unwrap();
        assert_eq!(big.len(), 4);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
