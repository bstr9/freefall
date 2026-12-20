//! Per-app notes: short instructions the user wants followed in one app
//! only, ported from the brain's `app_notes.py` (public issue #143). The
//! file is the same one the brain reads (`~/.freefall/app-notes.json`, or
//! `$FREEFALL_DATA_DIR/app-notes.json`), so notes edited in Settings and
//! notes edited with `freefall notes` are the same list.
//!
//! Notes are the user's own words, kept in one owner-only JSON file, capped
//! so they cannot crowd the prompt (10 apps, 5 notes each, 200 characters a
//! note). They never change the safety rules.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const FILE_NAME: &str = "app-notes.json";
pub const MAX_APPS: usize = 10;
pub const MAX_LINES: usize = 5;
pub const MAX_CHARS: usize = 200;
pub const MAX_APP_NAME: usize = 256;

/// How app names are compared: case, spaces and a trailing `.app` or `.exe`
/// do not matter ("Mail", "mail.app"). Matching is exact otherwise, so notes
/// for "Mail" never reach "Mailspring".
pub fn app_key(name: &str) -> String {
    let mut key = name.trim().to_lowercase();
    for suffix in [".app", ".exe"] {
        if let Some(stripped) = key.strip_suffix(suffix) {
            key = stripped.to_string();
        }
    }
    key.trim().to_string()
}

fn check_app(name: &str) -> Result<String, String> {
    if app_key(name).is_empty() {
        return Err("app name is empty".into());
    }
    let name = name.trim();
    if name.chars().count() > MAX_APP_NAME || name.chars().any(|c| c.is_control()) {
        return Err(format!(
            "app name must be printable and at most {MAX_APP_NAME} characters"
        ));
    }
    Ok(name.to_string())
}

fn check_line(line: &str) -> Result<String, String> {
    if line.trim().is_empty() {
        return Err("note is empty".into());
    }
    let line = line.trim();
    if line.chars().any(|c| c.is_control()) {
        return Err("a note is one line of plain text".into());
    }
    if line.chars().count() > MAX_CHARS {
        return Err(format!("a note is at most {MAX_CHARS} characters"));
    }
    Ok(line.to_string())
}

/// The store at `<data dir>/app-notes.json`.
#[derive(Debug, Clone, PartialEq)]
pub struct AppNotes {
    pub path: PathBuf,
}

impl AppNotes {
    pub fn new(path: PathBuf) -> AppNotes {
        AppNotes { path }
    }

    /// The notes next to the consent file (`~/.freefall`), or `$FREEFALL_DATA_DIR`
    /// when the brain is configured to keep its data elsewhere.
    pub fn default_store() -> AppNotes {
        if let Some(dir) = std::env::var_os("FREEFALL_DATA_DIR").filter(|v| !v.is_empty()) {
            return AppNotes::new(PathBuf::from(dir).join(FILE_NAME));
        }
        let dir = crate::consent::default_path()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| PathBuf::from(".freefall"));
        AppNotes::new(dir.join(FILE_NAME))
    }

    /// The stored notes, trimmed to the caps (a hand-edited file cannot break
    /// them). A missing file is empty; an unreadable one is an error.
    pub fn all(&self) -> Result<BTreeMap<String, Vec<String>>, String> {
        let text = match std::fs::read_to_string(&self.path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
            Err(e) => return Err(format!("cannot read {}: {e}", self.path.display())),
        };
        let raw: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| format!("cannot read {}: {e}", self.path.display()))?;
        let apps = raw
            .get("apps")
            .and_then(|v| v.as_object())
            .ok_or_else(|| format!("cannot read {}: no apps table", self.path.display()))?;
        let version = raw.get("version").and_then(|v| v.as_u64()).unwrap_or(1);
        if version != 1 {
            return Err(format!(
                "cannot read {}: unsupported app-notes version",
                self.path.display()
            ));
        }
        let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (name, lines) in apps {
            if out.len() >= MAX_APPS {
                break;
            }
            let Ok(name) = check_app(name) else { continue };
            let Some(lines) = lines.as_array() else { continue };
            let mut kept = Vec::new();
            for line in lines {
                let Some(line) = line.as_str() else { continue };
                if let Ok(line) = check_line(line) {
                    kept.push(line);
                }
            }
            if !kept.is_empty() {
                kept.truncate(MAX_LINES);
                out.insert(name, kept);
            }
        }
        Ok(out)
    }

    /// `(stored app name, its notes)` for `name`, or None. Never raises: a
    /// broken file means no notes, not a failed task.
    pub fn for_app(&self, name: &str) -> Option<(String, Vec<String>)> {
        let key = app_key(name);
        if key.is_empty() {
            return None;
        }
        let notes = self.all().ok()?;
        notes
            .into_iter()
            .find(|(app, _)| app_key(app) == key)
            .map(|(app, lines)| (app.to_string(), lines))
    }

    /// Append one note for `app`; returns the app's stored name (as first
    /// added, so "mail.app" adds to "Mail") and its notes.
    pub fn add(&mut self, app: &str, line: &str) -> Result<(String, Vec<String>), String> {
        let app = check_app(app)?;
        let line = check_line(line)?;
        let mut notes = self.all()?;
        let stored = notes.keys().find(|a| app_key(a) == app_key(&app)).cloned();
        let stored = match stored {
            Some(s) => s,
            None => {
                if notes.len() >= MAX_APPS {
                    return Err(format!("notes are kept for at most {MAX_APPS} apps; remove one first"));
                }
                notes.insert(app.clone(), Vec::new());
                app
            }
        };
        let entry = notes.get_mut(&stored).expect("inserted above");
        if entry.contains(&line) {
            return Err(format!("{stored} already has that note"));
        }
        if entry.len() >= MAX_LINES {
            return Err(format!("{stored} already has {MAX_LINES} notes; remove some first"));
        }
        entry.push(line);
        let lines = entry.clone();
        self.write(&notes)?;
        Ok((stored, lines))
    }

    /// Forget every note for `app`; returns its stored name, or None when it
    /// had none.
    pub fn remove(&mut self, app: &str) -> Result<Option<String>, String> {
        if app_key(app).is_empty() {
            return Ok(None);
        }
        let mut notes = self.all()?;
        let stored = notes.keys().find(|a| app_key(a) == app_key(app)).cloned();
        let Some(stored) = stored else {
            return Ok(None);
        };
        notes.remove(&stored);
        self.write(&notes)?;
        Ok(Some(stored))
    }

    /// Delete every note for every app.
    pub fn clear(&mut self) -> Result<(), String> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("cannot clear {}: {e}", self.path.display())),
        }
    }

    /// Replace the file atomically (a unique temp file and a rename, so a
    /// reader never sees half a file). No notes: the file is removed. Private
    /// like the rest of the data folder (0700, file 0600).
    fn write(&self, notes: &BTreeMap<String, Vec<String>>) -> Result<(), String> {
        if notes.is_empty() {
            return match std::fs::remove_file(&self.path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(format!("cannot save {}: {e}", self.path.display())),
            };
        }
        let dir = self
            .path
            .parent()
            .ok_or_else(|| format!("cannot save {}", self.path.display()))?;
        if !dir.is_dir() {
            create_private_dir(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        }
        let text = serde_json::to_string_pretty(&serde_json::json!({
            "version": 1,
            "apps": notes,
        }))
        .map_err(|e| e.to_string())?;
        let tmp = self.path.with_extension(format!("{}.tmp", std::process::id()));
        std::fs::write(&tmp, text).map_err(|e| format!("cannot save {}: {e}", self.path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp, &self.path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!("cannot save {}: {e}", self.path.display())
        })
    }
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(name: &str) -> AppNotes {
        let dir = std::env::temp_dir().join(format!("freefall-notes-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        AppNotes::new(dir.join(FILE_NAME))
    }

    #[test]
    fn notes_are_saved_per_app_and_found_by_name() {
        let mut s = store("basic");
        assert_eq!(
            s.add("Mail", "Sign emails with 'Best, Sam'").unwrap(),
            ("Mail".to_string(), vec!["Sign emails with 'Best, Sam'".to_string()])
        );
        assert_eq!(
            s.add("mail.app", "Never send without asking").unwrap().0,
            "Mail",
            "same app, stored name"
        );
        s.add("Slack", "Reply in the thread").unwrap();
        assert_eq!(
            s.for_app("MAIL"),
            Some((
                "Mail".to_string(),
                vec![
                    "Sign emails with 'Best, Sam'".to_string(),
                    "Never send without asking".to_string()
                ]
            ))
        );
        assert_eq!(s.for_app("Mail.exe").unwrap().0, "Mail");
        assert_eq!(s.all().unwrap()["Slack"], vec!["Reply in the thread".to_string()]);
        // Never reaches a different app with a similar name.
        for other in ["Mailspring", "Gmail", "Mai", "", "  "] {
            assert!(s.for_app(other).is_none(), "{other}");
        }
        assert_eq!(app_key(" Notes.app "), "notes");
    }

    #[test]
    fn remove_and_clear_delete_the_file_with_the_last_app() {
        let mut s = store("remove");
        s.add("Mail", "a note").unwrap();
        s.add("Slack", "another").unwrap();
        assert_eq!(s.remove("mail").unwrap().as_deref(), Some("Mail"));
        assert_eq!(s.remove("Mail").unwrap(), None);
        assert!(s.for_app("Mail").is_none() && s.for_app("Slack").is_some());
        assert_eq!(s.remove("slack").unwrap().as_deref(), Some("Slack"));
        assert!(!s.path.exists(), "removing the last app deletes the file");
        s.clear().unwrap();
        assert!(s.all().unwrap().is_empty());
    }

    #[test]
    fn caps_on_apps_lines_and_length_and_bad_input() {
        let mut s = store("caps");
        for i in 0..MAX_APPS {
            s.add(&format!("App {i}"), "note").unwrap();
        }
        assert!(s.add("One too many", "note").unwrap_err().contains("at most"));
        for i in 0..MAX_LINES - 1 {
            s.add("App 0", &format!("another {i}")).unwrap();
        }
        assert!(
            s.add("App 0", "one more")
                .unwrap_err()
                .contains(&format!("already has {MAX_LINES} notes"))
        );
        s.add("App 1", &"x".repeat(MAX_CHARS)).unwrap();
        assert!(
            s.add("App 1", &"x".repeat(MAX_CHARS + 1))
                .unwrap_err()
                .contains("characters")
        );
        for (app, text) in [
            ("Mail", ""),
            ("Mail", "   "),
            ("Mail", "line one\nline two"),
            ("", "note"),
            ("   ", "note"),
            (".app", "note"),
            ("Ma\0il", "note"),
        ] {
            assert!(s.add(app, text).is_err(), "{app:?} {text:?}");
        }
    }

    #[test]
    fn a_hand_edited_file_is_trimmed_and_a_broken_one_is_never_overwritten() {
        let mut s = store("broken");
        std::fs::create_dir_all(s.path.parent().unwrap()).unwrap();
        let mut apps = serde_json::Map::new();
        for i in 0..MAX_APPS + 3 {
            apps.insert(format!("App {i}"), serde_json::json!(["ok"]));
        }
        apps.insert(
            "App 0".into(),
            serde_json::json!(["a", "b\nc", "x".repeat(MAX_CHARS + 1), 7, "d", "e", "f", "g", "h"]),
        );
        std::fs::write(&s.path, serde_json::json!({"version": 1, "apps": apps}).to_string()).unwrap();
        let notes = s.all().unwrap();
        assert_eq!(notes.len(), MAX_APPS);
        assert_eq!(
            notes["App 0"],
            vec!["a".to_string(), "d".into(), "e".into(), "f".into(), "g".into()]
        );

        std::fs::write(&s.path, "{not json").unwrap();
        assert!(s.for_app("Mail").is_none());
        assert!(s.add("Mail", "a note").unwrap_err().contains("cannot read"));
        assert_eq!(std::fs::read_to_string(&s.path).unwrap(), "{not json");
        let _ = std::fs::remove_dir_all(s.path.parent().unwrap());
    }
}
