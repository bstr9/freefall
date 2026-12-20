//! The command lines the brain sends in `computer.commands`, the same grammar
//! as the Python and Swift parsers:
//!
//! ```text
//! move X Y            click X Y [left|right|middle] [xN]    double X Y
//! drag X1 Y1 X2 Y2    scroll X Y DX DY                       type "text"
//! press KEY[+KEY]     hold KEY | release KEY                 wait MS
//! press #N            type #N "text"                         focus #N
//! open "App or folder"
//! inspect/say/done/note/task ...   (no input: acknowledged as noop)
//! point X Y ["label"] | point #N ["label"]     circle X Y R    arrow X1 Y1 X2 Y2
//! highlight X Y W H    clear                  (shown on the overlay, never input)
//! ```
//!
//! The brain strips bullets, backticks and `click(...)` brackets, then sends
//! most lines as the model wrote them: `hotkey ctrl+t`, `click 10, 20` and
//! `type hello` arrive like that and must mean here what the brain checked.
//! Element lines always arrive in the form above.
//!
//! The full drawing set (`x-draw`: box, ellipse, line, stroke, step, label,
//! card, text, pen, marker, erase, answer) is parsed by the Rust brain's own
//! line grammar (`freefall-lines`, the same parser the brain uses) and placed,
//! checked and drawn by the UI client's `draw` capability (`crate::draw` and
//! `clients/ui`). This module keeps the stable v1 overlay lines (`point`,
//! bare `circle`/`arrow`/`highlight`, `clear`) for headless clients, which do
//! not send the `draw` capability.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
    Middle,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Line {
    Move {
        x: i64,
        y: i64,
    },
    Click {
        x: i64,
        y: i64,
        button: Button,
        count: u32,
    },
    Double {
        x: i64,
        y: i64,
    },
    Drag {
        x1: i64,
        y1: i64,
        x2: i64,
        y2: i64,
    },
    Scroll {
        x: i64,
        y: i64,
        dx: i64,
        dy: i64,
    },
    Type {
        text: String,
    },
    Press {
        keys: Vec<String>,
    },
    Hold {
        key: String,
    },
    Release {
        key: String,
    },
    Wait {
        ms: u64,
    },
    PressElement {
        n: u32,
    },
    TypeElement {
        n: u32,
        text: String,
    },
    FocusElement {
        n: u32,
    },
    /// Open or bring forward an app, or open a folder, by name. Posts no input
    /// events, but it acts.
    Open {
        target: String,
    },
    /// say, done, note, task, inspect: nothing is posted.
    NoInput {
        verb: String,
    },
    /// Guide and overlay lines (protocol `x-draw` v1 ink lines): shown on the
    /// overlay, never posted as input. Coordinates are frame pixels.
    ShowPoint {
        x: i64,
        y: i64,
        label: Option<String>,
    },
    ShowPointElement {
        n: u32,
        label: Option<String>,
    },
    ShowCircle {
        x: i64,
        y: i64,
        r: i64,
        label: Option<String>,
    },
    ShowArrow {
        x1: i64,
        y1: i64,
        x2: i64,
        y2: i64,
        label: Option<String>,
    },
    ShowHighlight {
        x: i64,
        y: i64,
        w: i64,
        h: i64,
        label: Option<String>,
    },
    ShowClear,
}

pub const MAX_TYPE_CHARS: usize = 2_000;
pub const MAX_WAIT_MS: u64 = 10_000;
pub const MAX_OPEN_CHARS: usize = 200;

impl Line {
    pub fn is_element(&self) -> bool {
        matches!(
            self,
            Line::PressElement { .. } | Line::TypeElement { .. } | Line::FocusElement { .. }
        )
    }
    /// The frame-pixel point a pointer line acts on (first point for drag).
    pub fn point(&self) -> Option<(i64, i64)> {
        match *self {
            Line::Move { x, y } | Line::Click { x, y, .. } | Line::Double { x, y } | Line::Scroll { x, y, .. } => {
                Some((x, y))
            }
            Line::Drag { x1, y1, .. } => Some((x1, y1)),
            _ => None,
        }
    }
    pub fn posts_input(&self) -> bool {
        !matches!(
            self,
            Line::NoInput { .. }
                | Line::Wait { .. }
                | Line::ShowPoint { .. }
                | Line::ShowPointElement { .. }
                | Line::ShowCircle { .. }
                | Line::ShowArrow { .. }
                | Line::ShowHighlight { .. }
                | Line::ShowClear
        )
    }
    /// A point or ink line shown on the overlay (never posts input).
    pub fn is_show(&self) -> bool {
        matches!(
            self,
            Line::ShowPoint { .. }
                | Line::ShowPointElement { .. }
                | Line::ShowCircle { .. }
                | Line::ShowArrow { .. }
                | Line::ShowHighlight { .. }
                | Line::ShowClear
        )
    }
}

/// Arguments, separated by spaces or commas.
fn tokens(rest: &str) -> impl Iterator<Item = &str> {
    rest.split(|c: char| c.is_whitespace() || c == ',')
        .filter(|t| !t.is_empty())
}

/// A whole or decimal number in the i32 range, rounded half to even like the
/// Python and Swift parsers. No exponents.
fn int(tok: Option<&str>) -> Result<i64, String> {
    let t = tok.ok_or("missing number")?;
    let unsigned = t.strip_prefix('-').unwrap_or(t);
    let (whole, part) = unsigned.split_once('.').unwrap_or((unsigned, "0"));
    if [whole, part]
        .iter()
        .any(|s| s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err("not a number".into());
    }
    let v = t.parse::<f64>().map_err(|_| "not a number")?;
    if !(i32::MIN as f64..=i32::MAX as f64).contains(&v) {
        return Err("number out of range".into());
    }
    Ok(v.round_ties_even() as i64)
}

/// `#N` and what follows it.
fn element_id(rest: &str) -> Result<(u32, &str), String> {
    let digits = rest.strip_prefix('#').ok_or("missing #N")?;
    let end = digits.find(|c: char| !c.is_ascii_digit()).unwrap_or(digits.len());
    let (n, tail) = digits.split_at(end);
    match n.parse::<u32>() {
        Ok(n) if (1..=100_000).contains(&n) && !tail.starts_with(is_word) => Ok((n, tail.trim())),
        _ => Err("bad element id".into()),
    }
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn is_quoted(s: &str) -> bool {
    s.len() >= 2 && s.starts_with(['"', '\'']) && s.chars().next() == s.chars().last()
}

/// The text of a line: quoted (`"` or `'`, with `\\ \" \' \n \t` escapes) or as
/// written. An unknown escape stays as it is, so the client types exactly the
/// text the brain checked.
fn unquote(s: &str) -> Result<String, String> {
    let s = s.trim();
    let Some(quote) = s.chars().next().filter(|c| matches!(c, '"' | '\'')) else {
        return Ok(s.into());
    };
    let mut escaped = false;
    let closed = s[1..].chars().any(|c| {
        let end = !escaped && c == quote;
        escaped = !escaped && c == '\\';
        end
    });
    if !closed {
        return Err("unterminated string".into());
    }
    if !is_quoted(s) {
        return Ok(s.into());
    }
    let mut out = String::new();
    let mut chars = s[1..s.len() - 1].chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some(c @ ('"' | '\'' | '\\')) => out.push(c),
            Some(c) => out.extend(['\\', c]),
            None => out.push('\\'),
        }
    }
    Ok(out)
}

fn typed(text: String) -> Result<String, String> {
    match text.chars().count() {
        0 => Err("type needs text".into()),
        n if n > MAX_TYPE_CHARS => Err("text too long".into()),
        _ => Ok(text),
    }
}

/// `cmd+shift+t`, `ctrl + t`, `cmd++` (cmd and "+").
fn combo(rest: &str) -> Result<Vec<String>, String> {
    if !rest.contains('+') {
        return Ok(vec![tokens(rest).next().ok_or("missing key")?.to_ascii_lowercase()]);
    }
    let text = rest.split_whitespace().collect::<String>().to_ascii_lowercase();
    let mut keys: Vec<String> = text.split('+').map(String::from).collect();
    if text.ends_with("++") {
        keys.truncate(keys.len() - 2);
        keys.push("+".into());
    }
    if keys.iter().any(String::is_empty) {
        return Err("empty key in combo".into());
    }
    Ok(keys)
}

/// Other names the brain accepts for a verb and sends on unchanged.
fn canonical(verb: &str) -> &str {
    match verb {
        "doubleclick" | "double_click" | "dblclick" => "double",
        "rightclick" | "right_click" => "click",
        "mouse_move" | "hover" => "move",
        "key" | "hotkey" | "keypress" => "press",
        "sleep" => "wait",
        "finish" => "done",
        "write" => "type",
        v => v,
    }
}

pub fn parse(line: &str) -> Result<Line, String> {
    let line = line.trim();
    let end = line
        .find(|c: char| !(c.is_ascii_alphabetic() || c == '_'))
        .unwrap_or(line.len());
    let (word, rest) = line.split_at(end);
    if rest.starts_with(is_word) {
        return Err(format!(
            "unknown verb {}",
            line.split_whitespace().next().unwrap_or_default()
        ));
    }
    let word = word.to_ascii_lowercase();
    let right = matches!(word.as_str(), "rightclick" | "right_click");
    let verb = canonical(&word);
    let rest = rest.trim();
    if verb == "focus" || (matches!(verb, "press" | "click" | "type" | "point") && rest.starts_with('#')) {
        return element(verb, right, rest);
    }
    let quoted = rest.strip_prefix(':').unwrap_or(rest); // `type: "text"` is accepted too
    let mut toks = tokens(rest);
    Ok(match verb {
        "move" => Line::Move {
            x: int(toks.next())?,
            y: int(toks.next())?,
        },
        "click" => {
            let (x, y) = (int(toks.next())?, int(toks.next())?);
            let mut button = if right { Button::Right } else { Button::Left };
            let mut count = 1;
            for t in toks {
                match t.to_ascii_lowercase().as_str() {
                    "left" => button = Button::Left,
                    "right" => button = Button::Right,
                    "middle" => button = Button::Middle,
                    "x1" => count = 1,
                    "x2" => count = 2,
                    "x3" => count = 3,
                    _ => return Err(format!("unknown click option {t}")),
                }
            }
            Line::Click { x, y, button, count }
        }
        "double" => Line::Double {
            x: int(toks.next())?,
            y: int(toks.next())?,
        },
        "drag" => Line::Drag {
            x1: int(toks.next())?,
            y1: int(toks.next())?,
            x2: int(toks.next())?,
            y2: int(toks.next())?,
        },
        "scroll" => Line::Scroll {
            x: int(toks.next())?,
            y: int(toks.next())?,
            dx: int(toks.next())?,
            dy: int(toks.next())?,
        },
        "type" => Line::Type {
            text: typed(unquote(quoted)?)?,
        },
        "press" => Line::Press { keys: combo(rest)? },
        "hold" | "release" => {
            let mut key = toks.next().ok_or("missing key")?.to_ascii_lowercase();
            if key == "mouse" {
                // hold mouse [left|right|middle] / release mouse [...]: a button, left by default.
                let button = toks
                    .next()
                    .map(str::to_ascii_lowercase)
                    .unwrap_or_else(|| "left".into());
                if !matches!(button.as_str(), "left" | "right" | "middle") {
                    return Err(format!("unknown mouse button {button:?}"));
                }
                key = format!("mouse_{button}");
            }
            if verb == "hold" {
                Line::Hold { key }
            } else {
                Line::Release { key }
            }
        }
        "wait" => match int(toks.next())? {
            ms if (0..=MAX_WAIT_MS as i64).contains(&ms) => Line::Wait { ms: ms as u64 },
            _ => return Err("wait out of range".into()),
        },
        "open" => {
            let target = unquote(quoted)?;
            if target.trim().is_empty()
                || target.chars().count() > MAX_OPEN_CHARS
                || target.chars().any(char::is_control)
            {
                return Err("open needs an app or folder name".into());
            }
            Line::Open { target }
        }
        // Overlay lines: the brain's v1 ink lines and `point` (Guide and
        // marks). They never post input.
        "point" => {
            if int(toks.next()).is_err() {
                // `point "instruction"`: the brain's pointer lane, never acted on here.
                return Ok(Line::NoInput { verb: "point".into() });
            }
            let rest_nums = rest_after_nums(rest, 0);
            let mut t = tokens(rest);
            let x = int(t.next())?;
            let y = int(t.next())?;
            if x < 0 || y < 0 {
                return Err("point outside the screenshot".into());
            }
            Line::ShowPoint {
                x,
                y,
                label: optional_label(rest_after_nums(rest_nums, 2))?,
            }
        }
        "circle" => {
            let x = int(toks.next())?;
            let y = int(toks.next())?;
            let r = int(toks.next())?;
            if x < 0 || y < 0 || r <= 0 {
                return Err("circle needs X Y R".into());
            }
            Line::ShowCircle {
                x,
                y,
                r,
                label: optional_label(rest_after_nums(rest, 3))?,
            }
        }
        "arrow" => {
            let x1 = int(toks.next())?;
            let y1 = int(toks.next())?;
            let x2 = int(toks.next())?;
            let y2 = int(toks.next())?;
            if x1 < 0 || y1 < 0 || x2 < 0 || y2 < 0 {
                return Err("arrow outside the screenshot".into());
            }
            Line::ShowArrow {
                x1,
                y1,
                x2,
                y2,
                label: optional_label(rest_after_nums(rest, 4))?,
            }
        }
        "highlight" => {
            let x = int(toks.next())?;
            let y = int(toks.next())?;
            let w = int(toks.next())?;
            let h = int(toks.next())?;
            if x < 0 || y < 0 || w <= 0 || h <= 0 {
                return Err("highlight needs X Y W H".into());
            }
            Line::ShowHighlight {
                x,
                y,
                w,
                h,
                label: optional_label(rest_after_nums(rest, 4))?,
            }
        }
        "clear" => {
            if toks.next().is_some() {
                return Err("clear takes no arguments".into());
            }
            Line::ShowClear
        }
        "inspect" | "say" | "done" | "note" | "task" => Line::NoInput { verb: verb.into() },
        "" => return Err("empty line".into()),
        other => return Err(format!("unknown verb {other}")),
    })
}

/// The text after the first `n` whitespace/comma-separated tokens of `rest`.
fn rest_after_nums(rest: &str, n: usize) -> &str {
    let mut idx = 0;
    let bytes = rest.as_bytes();
    for _ in 0..n {
        while idx < bytes.len() && (bytes[idx].is_ascii_whitespace() || bytes[idx] == b',') {
            idx += 1;
        }
        while idx < bytes.len() && !bytes[idx].is_ascii_whitespace() && bytes[idx] != b',' {
            idx += 1;
        }
    }
    rest[idx..].trim()
}

/// An optional quoted or bare label after the coordinates.
fn optional_label(rest: &str) -> Result<Option<String>, String> {
    let rest = rest.trim();
    if rest.is_empty() {
        return Ok(None);
    }
    if is_quoted(rest) {
        let text = unquote(rest)?;
        if text.chars().count() > 200 {
            return Err("label too long".into());
        }
        return Ok(Some(text));
    }
    if rest.chars().count() > 200 {
        return Err("label too long".into());
    }
    Ok(Some(rest.to_string()))
}

/// `press #N`, `click #N`, `type #N "text"`, `focus #N`, `point #N "label"`.
fn element(verb: &str, right: bool, rest: &str) -> Result<Line, String> {
    let (n, tail) = element_id(rest)?;
    if verb == "point" {
        if right {
            return Err("point #N takes an optional quoted label".into());
        }
        return Ok(Line::ShowPointElement {
            n,
            label: optional_label(tail)?,
        });
    }
    if verb == "type" {
        if !is_quoted(tail) {
            return Err("type #N needs quoted text".into());
        }
        return Ok(Line::TypeElement {
            n,
            text: typed(unquote(tail)?)?,
        });
    }
    if right || !tail.is_empty() {
        return Err(format!("{verb} #N takes no options"));
    }
    Ok(if verb == "focus" {
        Line::FocusElement { n }
    } else {
        Line::PressElement { n }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_demo_script_and_elements() {
        assert_eq!(parse("move 640 360").unwrap(), Line::Move { x: 640, y: 360 });
        assert_eq!(
            parse("click 640 360 right x2").unwrap(),
            Line::Click {
                x: 640,
                y: 360,
                button: Button::Right,
                count: 2
            }
        );
        assert_eq!(
            parse(r#"type "hello \"you\"\n""#).unwrap(),
            Line::Type {
                text: "hello \"you\"\n".into()
            }
        );
        assert_eq!(
            parse("press cmd+Space").unwrap(),
            Line::Press {
                keys: vec!["cmd".into(), "space".into()]
            }
        );
        assert_eq!(parse("press #3").unwrap(), Line::PressElement { n: 3 });
        assert_eq!(parse("click #3").unwrap(), Line::PressElement { n: 3 });
        assert_eq!(
            parse(r#"type #2 "Jev""#).unwrap(),
            Line::TypeElement {
                n: 2,
                text: "Jev".into()
            }
        );
        assert_eq!(parse("focus #9").unwrap(), Line::FocusElement { n: 9 });
        assert_eq!(
            parse(r#"say "This is a dry run.""#).unwrap(),
            Line::NoInput { verb: "say".into() }
        );
        assert_eq!(parse("drag 1 2 3 4").unwrap().point(), Some((1, 2)));
        assert_eq!(parse("hold Control").unwrap(), Line::Hold { key: "control".into() });
        assert_eq!(
            parse("hold mouse").unwrap(),
            Line::Hold {
                key: "mouse_left".into()
            }
        );
        assert_eq!(
            parse("hold mouse right").unwrap(),
            Line::Hold {
                key: "mouse_right".into()
            }
        );
        assert_eq!(
            parse("release mouse").unwrap(),
            Line::Release {
                key: "mouse_left".into()
            }
        );
        assert_eq!(parse("release all").unwrap(), Line::Release { key: "all".into() });
        assert!(parse("hold mouse sideways").is_err());
    }

    /// Lines the Python parser accepts and sends on unchanged.
    #[test]
    fn reads_lines_as_models_write_them() {
        let click = |x, y, button| Line::Click { x, y, button, count: 1 };
        assert_eq!(parse("CLICK 10, 20").unwrap(), click(10, 20, Button::Left));
        assert_eq!(parse("click 10.6 20.5").unwrap(), click(11, 20, Button::Left)); // half to even
        assert_eq!(parse("right_click 3 4").unwrap(), click(3, 4, Button::Right));
        assert_eq!(parse("double_click 3 4").unwrap(), Line::Double { x: 3, y: 4 });
        assert_eq!(parse("hover 3 4").unwrap(), Line::Move { x: 3, y: 4 });
        assert_eq!(parse("sleep 250 ms").unwrap(), Line::Wait { ms: 250 });
        for (line, keys) in [
            ("hotkey ctrl + t", ["ctrl", "t"]),
            ("press cmd++", ["cmd", "+"]),
            ("press cmd+,", ["cmd", ","]),
        ] {
            assert_eq!(
                parse(line).unwrap(),
                Line::Press {
                    keys: keys.map(String::from).into()
                },
                "{line}"
            );
        }
        for (line, text) in [
            ("type hello", "hello"),
            ("write 'hi'", "hi"),
            (r#"type: "a""#, "a"),
            (r#"type "it\'s""#, "it's"),
            (r#"type "C:\dir""#, r"C:\dir"),
            (r#"type "a" b"#, r#""a" b"#),
        ] {
            assert_eq!(parse(line).unwrap(), Line::Type { text: text.into() }, "{line}");
        }
    }

    #[test]
    fn parses_show_lines_and_never_posts_input() {
        assert_eq!(
            parse("point 640 360").unwrap(),
            Line::ShowPoint {
                x: 640,
                y: 360,
                label: None
            }
        );
        assert_eq!(
            parse(r#"point 640 360 "Search field""#).unwrap(),
            Line::ShowPoint {
                x: 640,
                y: 360,
                label: Some("Search field".into())
            }
        );
        assert_eq!(
            parse(r#"point #3 "Save""#).unwrap(),
            Line::ShowPointElement {
                n: 3,
                label: Some("Save".into())
            }
        );
        assert_eq!(
            parse(r#"circle 100 200 30 "Look here""#).unwrap(),
            Line::ShowCircle {
                x: 100,
                y: 200,
                r: 30,
                label: Some("Look here".into())
            }
        );
        assert_eq!(
            parse("arrow 1 2 30 40").unwrap(),
            Line::ShowArrow {
                x1: 1,
                y1: 2,
                x2: 30,
                y2: 40,
                label: None
            }
        );
        assert_eq!(
            parse(r#"highlight 10 20 100 50 "Area""#).unwrap(),
            Line::ShowHighlight {
                x: 10,
                y: 20,
                w: 100,
                h: 50,
                label: Some("Area".into())
            }
        );
        assert_eq!(parse("clear").unwrap(), Line::ShowClear);
        for line in [
            "point 1 2",
            "point #3",
            "circle 1 2 3",
            "arrow 1 2 3 4",
            "highlight 1 2 3 4",
            "clear",
        ] {
            let parsed = parse(line).unwrap();
            assert!(parsed.is_show(), "{line}");
            assert!(!parsed.posts_input(), "{line}");
        }
        // Pointer-lane instructions stay no-ops here, never errors.
        assert_eq!(
            parse(r#"point "Click the Apply button""#).unwrap(),
            Line::NoInput { verb: "point".into() }
        );
        for bad in [
            "circle 1 2 0",
            "circle 1 2",
            "arrow 1 2 3",
            "highlight 1 2 0 4",
            "clear now",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn parses_open() {
        let open = parse(r#"open "Notepad""#).unwrap();
        assert_eq!(
            open,
            Line::Open {
                target: "Notepad".into()
            }
        );
        assert!(open.posts_input(), "open acts, so the mode gate applies");
    }

    #[test]
    fn rejects_malformed_lines() {
        for bad in [
            "",
            "click",
            "click 1",
            "click 1 2 sideways",
            "click 1 2 x9",
            "click 1e3 2",
            "click1 2",
            r#"type "cut off"#,
            r#"type """#,
            "press",
            "press a++b",
            "press +",
            "focus 3",
            "press #0",
            "press #3 x2",
            "right_click #3",
            "type #2 hello",
            "hold mouse sideways",
            "wait 99999",
            "scroll 0 0 0 2147483648",
            r#"open """#,
            "open \"a\nb\"",
            "rm -rf /",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        let long = format!("type \"{}\"", "a".repeat(MAX_TYPE_CHARS + 1));
        assert!(parse(&long).is_err());
    }
}
