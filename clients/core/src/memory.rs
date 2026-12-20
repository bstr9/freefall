//! A small local memory of the user's recent tasks and stated preferences,
//! ported from the macOS app's `Memory.swift`. Stored only in
//! `~/.freefall/memory.json` (folder 0700, file 0600). It leaves this
//! computer only inside the planner context sent to the brain via
//! `memory.set` while memory is on.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const MAX_TASKS: usize = 12;
pub const MAX_PREFERENCES: usize = 12;
pub const MAX_ENTRY_CHARS: usize = 200;
pub const MAX_CONTEXT_CHARS: usize = 1500;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub text: String,
    /// Unix seconds, like the macOS app's ISO-8601 date.
    pub at: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Contents {
    #[serde(default = "one")]
    pub version: u32,
    #[serde(default)]
    pub tasks: Vec<Entry>,
    #[serde(default)]
    pub preferences: Vec<Entry>,
}

fn one() -> u32 {
    1
}

impl Contents {
    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty() && self.preferences.is_empty()
    }
}

/// A preference stated in a request: "Remember that I use Arc", "I prefer
/// dark mode", "always reply in French".
pub fn stated_preference(text: &str) -> Option<String> {
    let t = text.trim();
    let lower = t.to_lowercase();
    for p in ["remember that ", "remember: ", "remember "] {
        if lower.starts_with(p) {
            return Some(t[p.len()..].to_string());
        }
    }
    for p in [
        "i prefer ",
        "i always ",
        "i never ",
        "i like ",
        "i use ",
        "call me ",
        "always ",
        "never ",
        "my name is ",
    ] {
        if lower.starts_with(p) {
            return Some(t.to_string());
        }
    }
    None
}

fn looks_secret(word: &str) -> bool {
    let core: &str = word.trim_matches(|c: char| !c.is_alphanumeric());
    if core.chars().count() < 20 {
        return false;
    }
    let allowed = |c: char| c.is_alphanumeric() || "-_./+=".contains(c);
    if !core.chars().all(allowed) {
        return false;
    }
    core.chars().any(|c| c.is_ascii_digit()) && core.chars().any(|c| c.is_alphabetic())
}

/// One line, capped, with anything that looks like a key or password
/// dropped: a memory never keeps a secret.
pub fn clean(text: &str) -> Option<String> {
    let lower = text.to_lowercase();
    if ["password", "passcode", "api key", "secret", "token"]
        .iter()
        .any(|w| lower.contains(w))
    {
        return None;
    }
    let words: Vec<&str> = text.split_whitespace().collect();
    // A line with a key-like token is dropped whole (not kept minus the token,
    // which would remember the rest of a pasted secret's sentence).
    if words.iter().any(|w| looks_secret(w)) {
        return None;
    }
    let t = words.join(" ");
    if t.is_empty() {
        return None;
    }
    Some(t.chars().take(MAX_ENTRY_CHARS).collect())
}

/// The short planner context ("" when empty).
pub fn context(c: &Contents) -> String {
    if c.is_empty() {
        return String::new();
    }
    let mut lines: Vec<String> = Vec::new();
    if !c.preferences.is_empty() {
        let p: Vec<&str> = c.preferences.iter().map(|e| e.text.as_str()).collect();
        lines.push(format!("Stated preferences: {}", p.join(" | ")));
    }
    if !c.tasks.is_empty() {
        let t: Vec<&str> = c.tasks.iter().map(|e| e.text.as_str()).collect();
        lines.push(format!("Recent tasks (newest first): {}", t.join(" | ")));
    }
    lines.join("\n").chars().take(MAX_CONTEXT_CHARS).collect()
}

/// The store at `~/.freefall/memory.json`.
#[derive(Debug, Clone)]
pub struct MemoryStore {
    pub directory: PathBuf,
    pub contents: Contents,
}

impl MemoryStore {
    pub fn at(directory: PathBuf) -> MemoryStore {
        let contents = Self::load_from(&directory);
        MemoryStore { directory, contents }
    }

    /// The store next to the consent file, if there is a home folder.
    pub fn default_store() -> MemoryStore {
        let dir = freefall_protocol_dir().unwrap_or_else(|| PathBuf::from(".freefall"));
        Self::at(dir)
    }

    pub fn url(&self) -> PathBuf {
        self.directory.join("memory.json")
    }

    fn load_from(dir: &Path) -> Contents {
        std::fs::read_to_string(dir.join("memory.json"))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn reload(&mut self) {
        self.contents = Self::load_from(&self.directory);
    }

    /// Record a task the user asked for, plus the preference it states.
    pub fn record(&mut self, task: &str, now: f64) {
        let Some(t) = clean(task) else { return };
        self.contents.tasks.retain(|e| !e.text.eq_ignore_ascii_case(&t));
        self.contents.tasks.insert(0, Entry { text: t, at: now });
        self.contents.tasks.truncate(MAX_TASKS);
        if let Some(p) = stated_preference(task).as_deref().and_then(clean) {
            self.contents.preferences.retain(|e| !e.text.eq_ignore_ascii_case(&p));
            self.contents.preferences.insert(0, Entry { text: p, at: now });
            self.contents.preferences.truncate(MAX_PREFERENCES);
        }
        let _ = self.save();
    }

    pub fn clear(&mut self) -> Result<(), String> {
        self.contents = Contents {
            version: 1,
            tasks: Vec::new(),
            preferences: Vec::new(),
        };
        let url = self.url();
        if url.exists() {
            std::fs::remove_file(&url).map_err(|e| format!("cannot clear memory: {e}"))?;
        }
        Ok(())
    }

    /// Write with 0600 in a 0700 folder, like the consent file.
    pub fn save(&self) -> Result<(), String> {
        if !self.directory.is_dir() {
            create_private_dir(&self.directory)
                .map_err(|e| format!("cannot create {}: {e}", self.directory.display()))?;
        }
        let url = self.url();
        let text = serde_json::to_string_pretty(&self.contents).map_err(|e| e.to_string())?;
        std::fs::write(&url, text).map_err(|e| format!("cannot save memory: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&url, std::fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    pub fn context(&self) -> String {
        context(&self.contents)
    }
}

fn freefall_protocol_dir() -> Option<PathBuf> {
    crate::consent::default_path().and_then(|p| p.parent().map(Path::to_path_buf))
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

    #[test]
    fn a_task_and_its_preference_are_recorded_newest_first_without_secrets() {
        let dir = std::env::temp_dir().join(format!("freefall-memory-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut m = MemoryStore::at(dir.clone());
        m.record("Remember that I use Arc", 10.0);
        m.record("open the Downloads folder", 20.0);
        assert_eq!(m.contents.tasks.len(), 2);
        assert_eq!(m.contents.tasks[0].text, "open the Downloads folder");
        assert_eq!(m.contents.preferences.len(), 1);
        assert_eq!(m.contents.preferences[0].text, "I use Arc");
        // A secret or a password question is dropped.
        m.record("my password is hunter2", 30.0);
        m.record("sk-1234567890abcdef1234567890 abc", 31.0);
        assert_eq!(m.contents.tasks.len(), 2, "nothing with secrets is kept");
        // The same task twice is one entry.
        m.record("open the Downloads folder", 40.0);
        assert_eq!(m.contents.tasks.len(), 2);
        assert_eq!(m.contents.tasks[0].at, 40.0);
        // The five caps: at most 12 tasks and 12 preferences.
        for i in 0..20 {
            m.record(&format!("task number {i}"), 50.0 + i as f64);
        }
        assert_eq!(m.contents.tasks.len(), MAX_TASKS);
        // Context text.
        let ctx = m.context();
        assert!(ctx.contains("Stated preferences: I use Arc"), "{ctx}");
        assert!(ctx.contains("Recent tasks (newest first):"), "{ctx}");
        // Saved next to its folder, privately, and reloaded.
        let again = MemoryStore::at(dir.clone());
        assert_eq!(again.contents, m.contents);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(m.url()).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "memory.json stays private");
        }
        // Clear removes the file and the contents.
        m.clear().unwrap();
        assert!(m.contents.is_empty());
        assert!(!m.url().exists());
        assert_eq!(m.context(), "");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preference_phrases_and_secret_detection() {
        assert_eq!(stated_preference("Remember: I use vim").as_deref(), Some("I use vim"));
        assert_eq!(
            stated_preference("I prefer dark mode").as_deref(),
            Some("I prefer dark mode")
        );
        assert_eq!(stated_preference("open the app"), None);
        assert_eq!(
            clean("short key-like text 1234567890"),
            Some("short key-like text 1234567890".into())
        );
        assert_eq!(clean("sk-1234567890abcdef1234567890"), None);
        assert_eq!(clean("a password here"), None);
        assert_eq!(clean("   "), None);
    }
}
