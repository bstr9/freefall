//! Per-app notes through the brain's `notes --json` command, the same path
//! the macOS app uses (Settings > Privacy lists, adds and removes them with
//! `freefall notes --json`): the brain parses the config (so its `app_notes
//! = false` switch is honored in `enabled`) and owns the caps and checks.
//! The file it edits is the same `~/.freefall/app-notes.json` the core
//! `notes` store reads.

use std::process::Command;

/// What `notes --json` prints: the outcome, the app name the notes are
/// stored under, every app's notes, and whether notes are sent at all.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Answer {
    pub ok: bool,
    pub error: Option<String>,
    pub app: Option<String>,
    pub apps: std::collections::BTreeMap<String, Vec<String>>,
    pub enabled: bool,
}

impl Answer {
    /// The last JSON line of the tool's output (anything printed before it,
    /// such as a warning, is skipped), or None.
    pub fn parse(output: &str) -> Option<Answer> {
        let line = output.lines().rev().find(|l| l.trim_start().starts_with('{'))?;
        let v: serde_json::Value = serde_json::from_str(line).ok()?;
        let mut apps = std::collections::BTreeMap::new();
        if let Some(map) = v.get("apps").and_then(|a| a.as_object()) {
            for (name, lines) in map {
                let lines: Vec<String> = lines
                    .as_array()
                    .map(|a| a.iter().filter_map(|l| l.as_str().map(str::to_string)).collect())
                    .unwrap_or_default();
                apps.insert(name.clone(), lines);
            }
        }
        Some(Answer {
            ok: v.get("ok").and_then(|x| x.as_bool()).unwrap_or(false),
            error: v.get("error").and_then(|x| x.as_str()).map(str::to_string),
            app: v.get("app").and_then(|x| x.as_str()).map(str::to_string),
            apps,
            enabled: v.get("enabled").and_then(|x| x.as_bool()).unwrap_or(true),
        })
    }

    /// App names in the order Settings shows them.
    pub fn app_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.apps.keys().cloned().collect();
        names.sort_by_key(|a| a.to_lowercase());
        names
    }
}

/// The arguments for `freefall.cli notes --json ...` (the argv after the
/// module flags). `--` ends the options so an app or note that starts with
/// `-` is still read as the app or the note, never as an option.
pub fn args(action: &str, app: Option<&str>, note: Option<&str>) -> Vec<String> {
    let mut out = vec!["-m".into(), "freefall.cli".into(), "notes".into(), "--json".into()];
    match action {
        "add" => {
            out.extend(["add".into(), "--".into()]);
            out.push(app.unwrap_or("").into());
            out.push(note.unwrap_or("").into());
        }
        "remove" => {
            out.extend(["remove".into(), "--".into()]);
            out.push(app.unwrap_or("").into());
        }
        "clear" => out.push("clear".into()),
        _ => out.extend(["list".into()]),
    }
    out
}

/// Run the notes command with the Python the UI starts the brain with (the
/// bundled one first) and parse the answer. `python`: the interpreter path.
pub fn run(python: &std::path::Path, action: &str, app: Option<&str>, note: Option<&str>) -> Result<Answer, String> {
    let mut cmd = Command::new(python);
    cmd.args(["-I", "-B"]);
    cmd.args(args(action, app, note));
    let out = cmd
        .output()
        .map_err(|e| format!("the notes command did not start: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    Answer::parse(&stdout).ok_or_else(|| "The brain did not answer. Try again in a moment.".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_answer_parses_and_the_arguments_keep_dashed_names_as_values() {
        let out = "warning: something\n{\"ok\": true, \"error\": null, \"app\": \"Mail\", \"apps\": {\"Mail\": [\"Sign with Best\"], \"Slack\": [\"Reply in thread\"]}, \"enabled\": true}\n";
        let a = Answer::parse(out).unwrap();
        assert!(a.ok);
        assert_eq!(a.app.as_deref(), Some("Mail"));
        assert_eq!(a.app_names(), vec!["Mail", "Slack"]);
        assert_eq!(a.apps["Mail"], vec!["Sign with Best"]);
        assert!(a.enabled);
        let err = Answer::parse(
            "{\"ok\": false, \"error\": \"no notes for X\", \"app\": null, \"apps\": {}, \"enabled\": false}",
        )
        .unwrap();
        assert!(!err.ok && !err.enabled);
        assert_eq!(err.error.as_deref(), Some("no notes for X"));
        assert!(Answer::parse("not json").is_none());
        // The arguments: `--` separates the app and the note from options.
        assert_eq!(
            args("add", Some("-Mail"), Some("-Hello")),
            vec!["-m", "freefall.cli", "notes", "--json", "add", "--", "-Mail", "-Hello"]
        );
        assert_eq!(
            args("remove", Some("Mail"), None),
            vec!["-m", "freefall.cli", "notes", "--json", "remove", "--", "Mail"]
        );
        assert_eq!(
            args("list", None, None),
            vec!["-m", "freefall.cli", "notes", "--json", "list"]
        );
        assert_eq!(
            args("clear", None, None),
            vec!["-m", "freefall.cli", "notes", "--json", "clear"]
        );
    }
}
