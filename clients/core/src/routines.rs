//! Saved routines: named portable steps recorded from an acknowledged task
//! and replayed later without a planner turn, ported from the brain's
//! `tasks/routines.py` and `server/routines.py` (protocol "Saved routines").
//!
//! The client owns its local catalog: `~/.freefall/routines.json` (folder
//! 0700, file 0600). A UI session advertises the `routines` capability and
//! sends the catalog with `routines.set` once `session.created.routines` is
//! true. Registration never starts a task and reads no other client's files.

use std::path::{Path, PathBuf};

use crate::protocol::brain::{Routine, RoutineAction, RoutinePlan, RoutineStep};

pub const MAX_ROUTINES: usize = 32;
pub const MAX_STEPS: usize = 40;
pub const MAX_NAME: usize = 80;
pub const MAX_REQUEST: usize = 512;
pub const MAX_TARGET: usize = 256;
pub const MAX_LABEL: usize = 200;
pub const FILE_NAME: &str = "routines.json";

/// The roles a routine may replay (`ACTIONABLE` in the brain's elements.py).
const ACTIONABLE: &[&str] = &[
    "AXButton",
    "AXCheckBox",
    "AXRadioButton",
    "AXMenuItem",
    "AXMenuButton",
    "AXPopUpButton",
    "AXLink",
    "AXDisclosureTriangle",
    "AXTab",
    "AXTextField",
    "AXTextArea",
    "AXSearchField",
    "AXComboBox",
    "AXCell",
    "AXRow",
    "AXSlider",
    "AXIncrementor",
    "AXColorWell",
];

/// A routine name compared the way the brain does: spaces collapsed, case
/// folded.
pub fn name_key(name: &str) -> String {
    name.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// One line of printable text, 1..=limit characters, nothing secret-looking.
pub fn public_line(value: &str, limit: usize) -> bool {
    let n = value.chars().count();
    n > 0 && n <= limit && !value.trim().is_empty() && !value.chars().any(|c| c.is_control())
}

/// Whether a request or label reads like it asks for a credential. The brain
/// refuses to save such a routine (its `SENSITIVE_FIELD` reading of the
/// request); this is the conservative client-side check.
pub fn asks_for_secret(text: &str) -> bool {
    let lower = text.to_lowercase();
    // Whole words only ("pin" is not in "typing"; "key" is not in "keyboard").
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let has = |w: &str| words.contains(&w);
    const PHRASES: &[&str] = &[
        "password",
        "passcode",
        "pass phrase",
        "passphrase",
        "api key",
        "api-key",
        "secret",
        "token",
        "credit card",
        "card number",
        "cvv",
        "cvc",
        "otp",
        "one-time code",
        "verification code",
        "recovery phrase",
        "seed phrase",
        "private key",
        "security code",
    ];
    if PHRASES.iter().any(|p| lower.contains(p)) {
        return true;
    }
    ["pin", "key", "keys", "id", "ids", "ssn", "dob", "cvv", "cvc", "otp"]
        .iter()
        .any(|w| has(w))
        || crate::memory::clean(text).is_none()
}

fn is_search_field(role: &str, name: &str) -> bool {
    role == "AXSearchField" || name.to_lowercase().contains("search")
}

fn plain_word(request: &str, index: Option<u32>) -> bool {
    let words: Vec<&str> = request.split_whitespace().collect();
    let Some(index) = index.map(|i| i as usize).filter(|i| *i >= 1 && *i <= words.len()) else {
        return false;
    };
    let w = words[index - 1];
    let n = w.chars().count();
    n > 0 && n <= 40 && w.chars().all(|c| c.is_alphabetic()) && !asks_for_secret(w)
}

/// Check one plan against the brain's rules: a plan a valid `routines.set`
/// would accept. The message names the part that is wrong.
pub fn validate_plan(plan: &RoutinePlan) -> Result<(), String> {
    if !public_line(&plan.request, MAX_REQUEST) || asks_for_secret(&plan.request) {
        return Err("the request must be 1-512 printable characters with nothing secret in it".into());
    }
    if !public_line(&plan.target, MAX_TARGET) || asks_for_secret(&plan.target) {
        return Err("the target must be 1-256 printable characters with nothing secret in it".into());
    }
    if plan.steps.is_empty() || plan.steps.len() > MAX_STEPS {
        return Err(format!("a plan needs 1-{MAX_STEPS} steps"));
    }
    for (k, step) in plan.steps.iter().enumerate() {
        let where_ = format!("step {}", k + 1);
        let role = step.role.as_deref();
        let label = step.label.as_deref();
        match step.action {
            RoutineAction::Plan => {
                if role.is_some() || label.is_some() || step.word.is_some() {
                    return Err(format!(
                        "{where_}: a plan step returns control to the planner, nothing else"
                    ));
                }
            }
            RoutineAction::Press | RoutineAction::Focus => {
                let Some(role) = role else {
                    return Err(format!("{where_}: a step needs a role and a label"));
                };
                if !ACTIONABLE.contains(&role) {
                    return Err(format!("{where_}: role {role:?} is not one a routine can replay"));
                }
                let Some(label) = label else {
                    return Err(format!("{where_}: a step needs a role and a label"));
                };
                if !public_line(label, MAX_LABEL) || asks_for_secret(label) {
                    return Err(format!(
                        "{where_}: the label must be 1-200 printable characters with nothing secret in it"
                    ));
                }
                if step.word.is_some() {
                    return Err(format!("{where_}: only a type step carries a word"));
                }
            }
            RoutineAction::Type => {
                let Some(role) = role else {
                    return Err(format!("{where_}: a type step needs a search field and a word"));
                };
                let Some(label) = label else {
                    return Err(format!("{where_}: a type step needs a search field and a word"));
                };
                if !ACTIONABLE.contains(&role) {
                    return Err(format!("{where_}: role {role:?} is not one a routine can replay"));
                }
                if !public_line(label, MAX_LABEL) || asks_for_secret(label) {
                    return Err(format!(
                        "{where_}: the label must be 1-200 printable characters with nothing secret in it"
                    ));
                }
                if !is_search_field(role, label) {
                    return Err(format!(
                        "{where_}: {label:?} is not a search field, so a typed word cannot be replayed"
                    ));
                }
                if !plain_word(&plan.request, step.word) {
                    return Err(format!("{where_}: the word must name one plain word of the request"));
                }
            }
        }
    }
    Ok(())
}

/// A named routine ready to save: a valid name and a valid plan.
pub fn validate(name: &str, plan: &RoutinePlan) -> Result<Routine, String> {
    if !public_line(name, MAX_NAME) || name_key(name).is_empty() {
        return Err(format!(
            "the name must be printable text with at least one word, at most {MAX_NAME} characters"
        ));
    }
    validate_plan(plan)?;
    Ok(Routine {
        name: name.split_whitespace().collect::<Vec<_>>().join(" "),
        plan: plan.clone(),
    })
}

/// "run <name>" (exact, or with the trailing period speech adds) matched
/// against the catalog.
pub fn match_run<'a>(routines: &'a [Routine], text: &str) -> Option<&'a Routine> {
    let key = name_key(text);
    let (verb, rest) = key.split_once(' ').unwrap_or((key.as_str(), ""));
    if verb != "run" {
        return None;
    }
    let exact = routines.iter().find(|r| name_key(&r.name) == rest);
    if exact.is_some() {
        return exact;
    }
    let trimmed = rest.strip_suffix('.').unwrap_or(rest);
    routines.iter().find(|r| name_key(&r.name) == trimmed)
}

/// One line of a routine for the UI ("press AXButton \"Export\"").
pub fn step_words(step: &RoutineStep) -> String {
    match step.action {
        RoutineAction::Plan => "Continue with the planner".into(),
        RoutineAction::Press => format!(
            "Press {} \"{}\"",
            step.role.as_deref().unwrap_or("element"),
            step.label.as_deref().unwrap_or("")
        ),
        RoutineAction::Focus => format!(
            "Focus {} \"{}\"",
            step.role.as_deref().unwrap_or("element"),
            step.label.as_deref().unwrap_or("")
        ),
        RoutineAction::Type => format!(
            "Type word #{} into {} \"{}\"",
            step.word.unwrap_or(0),
            step.role.as_deref().unwrap_or("field"),
            step.label.as_deref().unwrap_or("")
        ),
    }
}

/// The local catalog at `~/.freefall/routines.json`.
#[derive(Debug, Clone, PartialEq)]
pub struct RoutineStore {
    pub path: PathBuf,
    pub routines: Vec<Routine>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct File {
    #[serde(default = "one")]
    version: u32,
    #[serde(default)]
    routines: Vec<Routine>,
}

fn one() -> u32 {
    1
}

impl RoutineStore {
    pub fn at(path: PathBuf) -> RoutineStore {
        let routines = Self::read(&path).unwrap_or_default();
        RoutineStore { path, routines }
    }

    /// The store next to the consent file (`~/.freefall`), or
    /// `$FREEFALL_DATA_DIR` when the brain keeps its data elsewhere.
    pub fn default_store() -> RoutineStore {
        if let Some(dir) = std::env::var_os("FREEFALL_DATA_DIR").filter(|v| !v.is_empty()) {
            return RoutineStore::at(PathBuf::from(dir).join(FILE_NAME));
        }
        let dir = crate::consent::default_path()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| PathBuf::from(".freefall"));
        RoutineStore::at(dir.join(FILE_NAME))
    }

    /// The saved routines, skipping any entry a hand edit made invalid.
    fn read(path: &Path) -> Result<Vec<Routine>, String> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
        };
        let file: File = serde_json::from_str(&text).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        if file.version != 1 {
            return Err(format!("cannot read {}: unsupported routines version", path.display()));
        }
        let mut out: Vec<Routine> = Vec::new();
        for r in file.routines {
            if out.len() >= MAX_ROUTINES {
                break;
            }
            let Ok(valid) = validate(&r.name, &r.plan) else {
                continue;
            };
            if out.iter().any(|o| name_key(&o.name) == name_key(&valid.name)) {
                continue;
            }
            out.push(valid);
        }
        Ok(out)
    }

    pub fn reload(&mut self) {
        self.routines = Self::read(&self.path).unwrap_or_default();
    }

    /// Add or replace (same name) one routine. Capped at 32.
    pub fn add(&mut self, name: &str, plan: &RoutinePlan) -> Result<Routine, String> {
        let routine = validate(name, plan)?;
        let key = name_key(&routine.name);
        let mut next = self.routines.clone();
        if let Some(i) = next.iter().position(|r| name_key(&r.name) == key) {
            next[i] = routine.clone();
        } else {
            if next.len() >= MAX_ROUTINES {
                return Err(format!(
                    "at most {MAX_ROUTINES} routines can be saved; remove one first"
                ));
            }
            next.push(routine.clone());
        }
        self.write(&next)?;
        self.routines = next;
        Ok(routine)
    }

    /// Remove the routine named `name` (case and spaces do not matter).
    pub fn remove(&mut self, name: &str) -> Result<Option<Routine>, String> {
        let key = name_key(name);
        let mut next = self.routines.clone();
        let Some(i) = next.iter().position(|r| name_key(&r.name) == key) else {
            return Ok(None);
        };
        let gone = next.remove(i);
        self.write(&next)?;
        self.routines = next;
        Ok(Some(gone))
    }

    pub fn clear(&mut self) -> Result<(), String> {
        self.write(&[])?;
        self.routines.clear();
        Ok(())
    }

    /// What the brain gets from `routines.set`.
    pub fn catalog(&self) -> Vec<Routine> {
        self.routines.clone()
    }

    fn write(&self, routines: &[Routine]) -> Result<(), String> {
        if routines.is_empty() {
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
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                std::fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(dir)
                    .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
            }
            #[cfg(not(unix))]
            {
                std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
            }
        }
        let text = serde_json::to_string_pretty(&serde_json::json!({
            "version": 1,
            "routines": routines,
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

#[cfg(test)]
mod tests {
    use super::*;

    fn plan() -> RoutinePlan {
        RoutinePlan {
            request: "search for Jev".into(),
            target: "FixtureApp".into(),
            steps: vec![
                RoutineStep {
                    action: RoutineAction::Type,
                    role: Some("AXSearchField".into()),
                    label: Some("Search".into()),
                    word: Some(2),
                },
                RoutineStep {
                    action: RoutineAction::Press,
                    role: Some("AXButton".into()),
                    label: Some("Go".into()),
                    word: None,
                },
            ],
        }
    }

    fn store(name: &str) -> RoutineStore {
        let dir = std::env::temp_dir().join(format!("freefall-routines-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        RoutineStore::at(dir.join(FILE_NAME))
    }

    #[test]
    fn valid_plans_pass_and_secret_or_malformed_ones_are_refused() {
        assert!(validate("weekly report", &plan()).is_ok());
        assert_eq!(name_key(" Weekly   Report "), "weekly report");
        // The request must be plain and hold nothing secret.
        for req in [
            "",
            "my password is hunter2",
            "send the api key",
            "sk-1234567890abcdef1234567890",
        ] {
            let mut p = plan();
            p.request = req.into();
            assert!(validate("x", &p).is_err(), "{req:?}");
        }
        // A type step needs a search field and a real word of the request.
        let mut p = plan();
        p.steps[0].role = Some("AXTextField".into());
        p.steps[0].label = Some("Name".into());
        assert!(validate("x", &p).is_err());
        let mut p = plan();
        p.steps[0].word = Some(9);
        assert!(validate("x", &p).is_err());
        // A plan step carries nothing else; press/focus carry no word.
        let mut p = plan();
        p.steps[0] = RoutineStep {
            action: RoutineAction::Plan,
            role: Some("AXButton".into()),
            label: Some("Go".into()),
            word: None,
        };
        assert!(validate("x", &p).is_err());
        let mut p = plan();
        p.steps[1].word = Some(1);
        assert!(validate("x", &p).is_err());
        // Unknown roles and empty steps are refused.
        let mut p = plan();
        p.steps[1].role = Some("AXUnknown".into());
        assert!(validate("x", &p).is_err());
        let mut p = plan();
        p.steps.clear();
        assert!(validate("x", &p).is_err());
    }

    #[test]
    fn run_matches_the_name_exactly_or_with_a_trailing_period() {
        let r = validate("weekly report", &plan()).unwrap();
        let all = vec![r];
        assert_eq!(match_run(&all, "run weekly report").unwrap().name, "weekly report");
        assert_eq!(match_run(&all, " RUN   Weekly Report.").unwrap().name, "weekly report");
        assert!(match_run(&all, "weekly report").is_none());
        assert!(match_run(&all, "run other").is_none());
    }

    #[test]
    fn the_store_adds_replaces_removes_and_persists_privately() {
        let mut s = store("store");
        let r = s.add("Weekly Report", &plan()).unwrap();
        assert_eq!(r.name, "Weekly Report");
        // Same name (case/spaces) replaces rather than duplicates.
        s.add(" weekly  report ", &plan()).unwrap();
        assert_eq!(s.routines.len(), 1);
        let again = RoutineStore::at(s.path.clone());
        assert_eq!(again.routines, s.routines);
        assert!(s.remove("WEEKLY REPORT").unwrap().is_some());
        assert!(s.remove("weekly report").unwrap().is_none());
        assert!(!s.path.exists(), "removing the last routine deletes the file");
        for i in 0..MAX_ROUTINES {
            let mut p = plan();
            p.request = format!("search for item{i}");
            s.add(&format!("routine {i}"), &p).unwrap();
        }
        assert!(s.add("one too many", &plan()).unwrap_err().contains("at most"));
        s.clear().unwrap();
        assert!(s.routines.is_empty() && !s.path.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut s2 = store("perms");
            s2.add("a", &plan()).unwrap();
            let mode = std::fs::metadata(&s2.path).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "routines.json stays private");
            let _ = std::fs::remove_dir_all(s2.path.parent().unwrap());
        }
        let _ = std::fs::remove_dir_all(s.path.parent().unwrap());
    }

    #[test]
    fn a_hand_edited_file_keeps_only_valid_entries() {
        let s = store("read");
        std::fs::create_dir_all(s.path.parent().unwrap()).unwrap();
        let good = serde_json::to_value(validate("good", &plan()).unwrap()).unwrap();
        let bad = serde_json::json!({"name": "bad", "plan": {"request": "x", "target": "y", "steps": []}});
        std::fs::write(
            &s.path,
            serde_json::json!({"version": 1, "routines": [good, good, bad]}).to_string(),
        )
        .unwrap();
        let got = RoutineStore::at(s.path.clone());
        assert_eq!(got.routines.len(), 1);
        assert_eq!(got.routines[0].name, "good");
        let _ = std::fs::remove_dir_all(s.path.parent().unwrap());
    }
}
