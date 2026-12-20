//! "Copy a report": what goes in, and what never does, ported from the macOS
//! app's `DiagnosticReport.swift`. A "does not work" report arrives with
//! evidence, never with a key, the text of a request, or anything seen on
//! screen:
//!
//! - facts are settings and states the app already shows (versions, mode,
//!   provider and model name, whether a key is provided, the last task's
//!   state, mode, step count and duration — never its title);
//! - from the brain logs only an allowlist of line shapes is kept (startup,
//!   task status, provider and push-to-talk errors, tracebacks), each with
//!   keys redacted, quoted text blanked and the home folder shortened
//!   (`~`). Every other line is counted, not copied.

/// Facts the report includes. `last_task_title` is deliberately absent.
#[derive(Debug, Clone, Default)]
pub struct Facts {
    pub app_version: String,
    pub os: String,
    pub mode: String,
    pub capture_mode: String,
    pub provider: String,
    pub model_key: String,
    pub brain: String,
    pub last_task: Option<LastTask>,
    pub last_problem: Option<String>,
}

#[derive(Debug, Clone)]
pub struct LastTask {
    pub state: String,
    pub mode: String,
    pub steps: usize,
    pub seconds: f64,
}

/// What the user is told before copying.
pub const CONTENTS: &str = "Copies the app and system versions, mode, model name, whether a key is provided, \
the last task's state, and error lines from the brain logs, for a GitHub issue. \
No keys, no request text and nothing seen on screen.";

/// Lines kept from each log, newest last.
pub const LOG_LINES: usize = 200;
const LINE_LIMIT: usize = 300;

/// The report as plain text. `logs` are (file name, contents), current first.
/// `secrets` are key values removed wherever they appear.
pub fn text(f: &Facts, logs: &[(String, String)], secrets: &[String], home: &str) -> String {
    let mut out = vec![
        "Freefall report (no keys, no request text, no screen content)".to_string(),
        String::new(),
        format!("App: {}", f.app_version),
        format!("System: {}", f.os),
        format!("Mode: {}, capture: {}", f.mode, f.capture_mode),
        format!("Model: {} (key: {})", scrub(&f.provider, secrets, home), f.model_key),
        format!("Brain: {}", scrub(&f.brain, secrets, home)),
    ];
    if let Some(t) = &f.last_task {
        out.push(format!(
            "Last task: {}, {} mode, {} steps, {:.1} s",
            t.state, t.mode, t.steps, t.seconds
        ));
    }
    if let Some(problem) = &f.last_problem {
        out.push(format!("Last problem: {}", scrub(problem, secrets, home)));
    }
    for (name, body) in logs {
        let (lines, left) = safe_lines(body, secrets, home, LOG_LINES);
        out.push(String::new());
        out.push(format!("--- {name}: {} lines kept, {left} left out ---", lines.len()));
        out.extend(lines);
    }
    out.join("\n") + "\n"
}

/// The allowlisted lines of one log (the last `limit`), and how many others
/// were left out.
pub fn safe_lines(text: &str, secrets: &[String], home: &str, limit: usize) -> (Vec<String>, usize) {
    let mut kept: Vec<String> = Vec::new();
    let mut left = 0usize;
    let mut in_traceback = false;
    for raw in text.lines() {
        let line = raw.trim_end_matches('\r');
        if line.starts_with("Traceback (most recent call last)") {
            in_traceback = true;
            kept.push(line.to_string());
            continue;
        }
        if in_traceback {
            if line.starts_with(' ') || line.starts_with('\t') {
                kept.push(scrub(line, secrets, home));
                continue;
            }
            in_traceback = false;
            kept.push(scrub(line, secrets, home));
            continue;
        }
        match allowed(line) {
            Some(safe) => kept.push(scrub(&safe, secrets, home)),
            None => left += 1,
        }
    }
    if kept.len() > limit {
        left += kept.len() - limit;
        kept = kept.split_off(kept.len() - limit);
    }
    (kept, left)
}

/// The line to keep (maybe shortened), or None to leave it out.
pub fn allowed(line: &str) -> Option<String> {
    // "task 3 done: <summary>": the summary is the model's words about the
    // screen. Keep the status only. Other statuses keep their message up to
    // its first ": ".
    if let Some(rest) = line.strip_prefix("task ") {
        let (id, after) = rest.split_once(' ').unwrap_or((rest, ""));
        let what_len = after.chars().take_while(|c| c.is_ascii_alphanumeric()).count();
        let what = &after[..what_len];
        if !id.is_empty() && what_len > 0 {
            let head = format!("task {id} {what}");
            let tail = &after[what_len..];
            let message = tail.strip_prefix(": ").unwrap_or(tail);
            if what == "done" || tail.is_empty() {
                return Some(head);
            }
            let first = message.split(": ").next().unwrap_or(message).trim();
            return Some(if first.is_empty() {
                head
            } else {
                format!("{head}: {first}")
            });
        }
    }
    let prefixes = [
        "brain listening",
        "freefall ",
        "provider ",
        "push to talk:",
        "refused ",
        "Could not ",
        "WARNING",
        "ERROR",
        "error:",
        "warning:",
    ];
    if prefixes.iter().any(|p| line.starts_with(p)) {
        return Some(line.to_string());
    }
    // A Python exception class at the start of the line: "ValueError: ...",
    // "freefall.x.ConfigError: ...".
    if let Some((head, _)) = line.split_once(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '.')) {
        let last = head.rsplit('.').next().unwrap_or(head);
        if last.ends_with("Error")
            || last.ends_with("Exception")
            || last.ends_with("Warning")
            || last.ends_with("Exit")
            || last.ends_with("Interrupt")
        {
            return Some(line.to_string());
        }
    } else if line.ends_with("Error") || line.ends_with("Exception") {
        return Some(line.to_string());
    }
    None
}

/// Keys out, quoted text blanked (a typed line or a title in quotes), the
/// home folder shortened, one line at most `LINE_LIMIT` characters.
/// Traceback `File "..."` paths keep their path.
pub fn scrub(line: &str, secrets: &[String], home: &str) -> String {
    let mut t = line.to_string();
    // Longest first: a short prefix value would leave the tail of a longer
    // secret it prefixes visible.
    let mut values: Vec<&String> = secrets.iter().filter(|s| !s.is_empty()).collect();
    values.sort_by_key(|s| std::cmp::Reverse(s.len()));
    for s in values {
        if t.contains(s.as_str()) {
            t = t.replace(s.as_str(), "[redacted]");
        }
    }
    if !home.is_empty() && home != "/" {
        t = t.replace(home, "~");
    }
    let is_frame = t.trim_start().starts_with("File \"");
    if !is_frame {
        t = blank_quotes(&t);
    }
    let n = t.chars().count();
    if n > LINE_LIMIT {
        let mut cut: String = t.chars().take(LINE_LIMIT - 1).collect();
        cut.push('…');
        cut
    } else {
        t
    }
}

/// Quoted text blanked, escaped quotes included, and an unclosed quote
/// blanks to the end of the line, so a cut-off typed line never leaks its
/// tail.
pub fn blank_quotes(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    let mut prev: Option<char> = None;
    while i < chars.len() {
        let c = chars[i];
        let starts_single = c == '\''
            && match prev {
                None => true,
                Some(p) => p.is_whitespace() || "([=:".contains(p),
            };
        if c == '"' || starts_single {
            let quote = c;
            out.push(quote);
            out.push('…');
            out.push(quote);
            i += 1;
            while i < chars.len() {
                if chars[i] == '\\' {
                    i += 2;
                    continue;
                }
                if chars[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            prev = Some(quote);
            continue;
        }
        out.push(c);
        prev = Some(c);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> Facts {
        Facts {
            app_version: "0.3.0".into(),
            os: "Linux test".into(),
            mode: "dry-run".into(),
            capture_mode: "screen".into(),
            provider: "openai:gpt-6-luna".into(),
            model_key: "typed".into(),
            brain: "connected at ws://127.0.0.1:8765/v1/session".into(),
            last_task: Some(LastTask {
                state: "done".into(),
                mode: "dry-run".into(),
                steps: 2,
                seconds: 1.5,
            }),
            last_problem: Some("Could not reach the brain".into()),
        }
    }

    #[test]
    fn the_report_keeps_allowlisted_lines_and_drops_the_rest() {
        let log = "brain listening on 127.0.0.1:8765\n\
                   task 3 done: the user's secret title in the summary\n\
                   task 4 stopped: stop: the model echoed text\n\
                   error: provider openai failed with key sk-secret-key-value\n\
                   the user's private request text\n\
                   Traceback (most recent call last):\n\
                   \x20 File \"/home/sam/app/x.py\", line 1, in <module>\n\
                   ValueError: type \"hunter2\" bad\n\
                   WARNING: /home/sam/.freefall something\n";
        let out = text(
            &facts(),
            &[("brain.log".into(), log.into())],
            &["sk-secret-key-value".to_string()],
            "/home/sam",
        );
        assert!(out.contains("App: 0.3.0"));
        assert!(out.contains("Last task: done, dry-run mode, 2 steps, 1.5 s"));
        assert!(out.contains("task 3 done\n"), "the done summary is dropped: {out}");
        assert!(!out.contains("secret title"));
        assert!(out.contains("task 4 stopped: stop"));
        assert!(out.contains("error: provider openai failed with key [redacted]"));
        assert!(!out.contains("sk-secret-key-value"));
        assert!(!out.contains("private request"));
        assert!(
            out.contains("File \"~/app/x.py\""),
            "traceback paths keep their path: {out}"
        );
        assert!(out.contains("ValueError: type \"…\" bad"), "{out}");
        assert!(out.contains("WARNING: ~/.freefall something"));
        assert!(out.contains("lines kept"), "{out}");
    }

    #[test]
    fn quoted_text_is_blanked_and_lines_are_capped() {
        assert_eq!(blank_quotes("say \"hello \\\"world\\\"\" done"), "say \"…\" done");
        assert_eq!(blank_quotes("type \"unclosed tail"), "type \"…\"");
        assert_eq!(blank_quotes("don't"), "don't", "an apostrophe in a word stays");
        let long = format!("error: {}", "x".repeat(500));
        let s = scrub(&long, &[], "");
        assert_eq!(s.chars().count(), LINE_LIMIT);
        assert!(s.ends_with('…'));
        // The last N kept lines only.
        let body = (0..5)
            .map(|i| format!("brain listening {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let (kept, left) = safe_lines(&body, &[], "", 2);
        assert_eq!(kept, vec!["brain listening 3", "brain listening 4"]);
        assert_eq!(left, 3);
        assert_eq!(allowed("random chatter"), None);
        assert_eq!(
            allowed("ModuleNotFoundError: No module named freefall"),
            Some("ModuleNotFoundError: No module named freefall".into())
        );
    }
}
