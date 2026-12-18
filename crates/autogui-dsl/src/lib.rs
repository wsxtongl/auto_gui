//! Line-oriented AutoGUI command DSL.
//!
//! One command per line. Supported forms:
//! - `press #12` / `click #12` — act on accessibility element #12
//! - `press enter` / `press ctrl+shift+s` — key or shortcut
//! - `type #4 "hello"` — set text of accessibility element #4 (background)
//! - `type "hello"` / `type --replace "hello"` — type into focused element (drive)
//! - `click 640 400 [left|right|middle]` — pointer click at physical screen pixels
//! - `focus #4` — move keyboard focus to element #4
//! - `scroll 500 400 0 -300` — wheel at x,y (dx = horizontal, dy = vertical)
//! - `move 640 400` — move pointer (drive)
//! - `drag 100 200 400 200 [left|right|middle] [steps]` — press, drag smoothly, release (drive)
//! - `mousedown [x y] [left|right|middle]` / `mouseup [left|right|middle]` — hold/release mouse button (drive)
//! - `stroke x1 y1 x2 y2 [x3 y3 ...] [left|right|middle]` — freehand polyline stroke (drive, 2..=64 points)
//! - `wait 250` — sleep milliseconds
//! - `keydown ctrl` / `keyup ctrl` — hold/release (tracked in Held state)

use std::fmt;

pub const MAX_LINE_CHARS: usize = 1200;
pub const MAX_TYPE_CHARS: usize = 1000;
pub const MAX_COORD: i32 = 65535;
pub const MAX_SCROLL_DELTA: i32 = 10_000;
pub const MAX_WAIT_MS: u64 = 60_000;
pub const DEFAULT_DRAG_STEPS: u16 = 12;
pub const MAX_DRAG_STEPS: u16 = 64;
pub const MAX_STROKE_POINTS: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DslError(pub String);

impl fmt::Display for DslError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for DslError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

impl MouseButton {
    pub fn as_str(&self) -> &'static str {
        match self {
            MouseButton::Left => "left",
            MouseButton::Right => "right",
            MouseButton::Middle => "middle",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Modifier {
    Ctrl,
    Alt,
    Shift,
    Win,
}

impl Modifier {
    pub fn as_str(&self) -> &'static str {
        match self {
            Modifier::Ctrl => "ctrl",
            Modifier::Alt => "alt",
            Modifier::Shift => "shift",
            Modifier::Win => "win",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => Some(Modifier::Ctrl),
            "alt" => Some(Modifier::Alt),
            "shift" => Some(Modifier::Shift),
            "win" | "windows" | "meta" | "super" => Some(Modifier::Win),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NamedKey {
    Enter,
    Escape,
    Tab,
    Space,
    Backspace,
    Delete,
    Insert,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    F(u8),
}

impl NamedKey {
    pub fn as_str(&self) -> String {
        match self {
            NamedKey::Enter => "enter".into(),
            NamedKey::Escape => "esc".into(),
            NamedKey::Tab => "tab".into(),
            NamedKey::Space => "space".into(),
            NamedKey::Backspace => "backspace".into(),
            NamedKey::Delete => "delete".into(),
            NamedKey::Insert => "insert".into(),
            NamedKey::Up => "up".into(),
            NamedKey::Down => "down".into(),
            NamedKey::Left => "left".into(),
            NamedKey::Right => "right".into(),
            NamedKey::Home => "home".into(),
            NamedKey::End => "end".into(),
            NamedKey::PageUp => "pageup".into(),
            NamedKey::PageDown => "pagedown".into(),
            NamedKey::F(n) => format!("f{n}"),
        }
    }

    fn parse(s: &str) -> Option<Self> {
        let lower = s.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix('f') {
            if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
                let n: u8 = rest.parse().ok()?;
                if (1..=24).contains(&n) {
                    return Some(NamedKey::F(n));
                }
                return None;
            }
        }
        Some(match lower.as_str() {
            "enter" | "return" => NamedKey::Enter,
            "esc" | "escape" => NamedKey::Escape,
            "tab" => NamedKey::Tab,
            "space" | "spacebar" => NamedKey::Space,
            "backspace" | "back" => NamedKey::Backspace,
            "delete" | "del" => NamedKey::Delete,
            "insert" | "ins" => NamedKey::Insert,
            "up" | "arrowup" => NamedKey::Up,
            "down" | "arrowdown" => NamedKey::Down,
            "left" | "arrowleft" => NamedKey::Left,
            "right" | "arrowright" => NamedKey::Right,
            "home" => NamedKey::Home,
            "end" => NamedKey::End,
            "pageup" | "pgup" => NamedKey::PageUp,
            "pagedown" | "pgdn" => NamedKey::PageDown,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Key {
    Named(NamedKey),
    Char(char),
}

impl Key {
    pub fn as_str(&self) -> String {
        match self {
            Key::Named(n) => n.as_str(),
            Key::Char(c) => c.to_string(),
        }
    }

    fn parse(s: &str) -> Result<Self, DslError> {
        if s.chars().count() == 1 {
            let c = s.chars().next().unwrap();
            if c.is_control() {
                return Err(DslError("control character cannot be a key".into()));
            }
            return Ok(Key::Char(c));
        }
        NamedKey::parse(s)
            .map(Key::Named)
            .ok_or_else(|| DslError(format!("unknown key '{s}'")))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct KeyCombo {
    pub modifiers: Vec<Modifier>,
    pub key: Option<Key>,
}

impl KeyCombo {
    pub fn is_modified(&self) -> bool {
        !self.modifiers.is_empty()
    }

    pub fn label(&self) -> String {
        let mut parts: Vec<String> = self.modifiers.iter().map(|m| m.as_str().to_string()).collect();
        if let Some(k) = &self.key {
            parts.push(k.as_str());
        }
        parts.join("+")
    }

    pub fn has_modifier(&self, m: Modifier) -> bool {
        self.modifiers.contains(&m)
    }

    pub fn is_key(&self, named: NamedKey) -> bool {
        self.key == Some(Key::Named(named))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    PressElement { ref_id: u32 },
    PressKey { combo: KeyCombo },
    TypeElement { ref_id: u32, text: String },
    TypeText { text: String, replace: bool },
    Click { x: i32, y: i32, button: MouseButton },
    ClickElement { ref_id: u32 },
    FocusElement { ref_id: u32 },
    Scroll { x: i32, y: i32, dx: i32, dy: i32 },
    Move { x: i32, y: i32 },
    Drag { x1: i32, y1: i32, x2: i32, y2: i32, button: MouseButton, steps: u16 },
    MouseDown { x: Option<i32>, y: Option<i32>, button: MouseButton },
    MouseUp { button: MouseButton },
    Stroke { points: Vec<(i32, i32)>, button: MouseButton },
    Wait { ms: u64 },
    KeyDown { combo: KeyCombo },
    KeyUp { combo: KeyCombo },
}

impl Command {
    /// Short human-readable label used in approval summaries and logs.
    pub fn label(&self) -> String {
        match self {
            Command::PressElement { ref_id } => format!("press #{ref_id}"),
            Command::PressKey { combo } => format!("press {}", combo.label()),
            Command::TypeElement { ref_id, text } => format!("type #{} \"{}\"", ref_id, preview_text(text)),
            Command::TypeText { text, replace } => {
                format!("type{} \"{}\"", if *replace { " --replace" } else { "" }, preview_text(text))
            }
            Command::Click { x, y, button } => format!("click {x} {y} {}", button.as_str()),
            Command::ClickElement { ref_id } => format!("click #{ref_id}"),
            Command::FocusElement { ref_id } => format!("focus #{ref_id}"),
            Command::Scroll { x, y, dx, dy } => format!("scroll {x} {y} {dx} {dy}"),
            Command::Move { x, y } => format!("move {x} {y}"),
            Command::Drag { x1, y1, x2, y2, button, steps } => {
                format!("drag {x1} {y1} {x2} {y2} {} {steps}", button.as_str())
            }
            Command::MouseDown { x: Some(x), y: Some(y), button } => {
                format!("mousedown {x} {y} {}", button.as_str())
            }
            Command::MouseDown { button, .. } => format!("mousedown {}", button.as_str()),
            Command::MouseUp { button } => format!("mouseup {}", button.as_str()),
            Command::Stroke { points, button } => {
                format!("stroke ({} pts) {}", points.len(), button.as_str())
            }
            Command::Wait { ms } => format!("wait {ms}"),
            Command::KeyDown { combo } => format!("keydown {}", combo.label()),
            Command::KeyUp { combo } => format!("keyup {}", combo.label()),
        }
    }

    /// Element ref this command targets, if any.
    pub fn element_ref(&self) -> Option<u32> {
        match self {
            Command::PressElement { ref_id }
            | Command::TypeElement { ref_id, .. }
            | Command::ClickElement { ref_id }
            | Command::FocusElement { ref_id } => Some(*ref_id),
            _ => None,
        }
    }
}

fn preview_text(text: &str) -> String {
    let mut out: String = text.chars().take(40).collect();
    if text.chars().count() > 40 {
        out.push('…');
    }
    out.replace('\n', "\\n").replace('\t', "\\t")
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Word(String),
    Quoted(String),
}

fn tokenize(line: &str) -> Result<Vec<Token>, DslError> {
    let mut tokens = Vec::new();
    let mut chars = line.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
            continue;
        }
        if c == '"' {
            chars.next();
            let mut s = String::new();
            let mut closed = false;
            while let Some(ch) = chars.next() {
                match ch {
                    '"' => {
                        closed = true;
                        break;
                    }
                    '\\' => {
                        let esc = chars.next().ok_or_else(|| DslError("unterminated escape in string".into()))?;
                        match esc {
                            '"' => s.push('"'),
                            '\\' => s.push('\\'),
                            'n' => s.push('\n'),
                            't' => s.push('\t'),
                            other => return Err(DslError(format!("unsupported escape '\\{other}'"))),
                        }
                    }
                    other => s.push(other),
                }
            }
            if !closed {
                return Err(DslError("unterminated quoted string".into()));
            }
            if let Some(&next) = chars.peek() {
                if !next.is_whitespace() {
                    return Err(DslError("unexpected character after closing quote".into()));
                }
            }
            tokens.push(Token::Quoted(s));
        } else {
            let mut w = String::new();
            while let Some(&ch) = chars.peek() {
                if ch.is_whitespace() {
                    break;
                }
                if ch == '"' {
                    return Err(DslError("quote must start a token".into()));
                }
                w.push(ch);
                chars.next();
            }
            tokens.push(Token::Word(w));
        }
    }
    Ok(tokens)
}

fn word(t: &Token) -> Result<&str, DslError> {
    match t {
        Token::Word(w) => Ok(w),
        Token::Quoted(_) => Err(DslError("unexpected quoted string".into())),
    }
}

fn parse_ref(s: &str) -> Result<u32, DslError> {
    let digits = s.strip_prefix('#').ok_or_else(|| DslError(format!("expected element ref like #12, got '{s}'")))?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(DslError(format!("invalid element ref '{s}'")));
    }
    let n: u32 = digits.parse().map_err(|_| DslError(format!("invalid element ref '{s}'")))?;
    if n == 0 {
        return Err(DslError("element refs start at #1".into()));
    }
    Ok(n)
}

fn parse_coord(s: &str) -> Result<i32, DslError> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(DslError(format!("invalid coordinate '{s}'")));
    }
    let v: i32 = s.parse().map_err(|_| DslError(format!("invalid coordinate '{s}'")))?;
    if !(0..=MAX_COORD).contains(&v) {
        return Err(DslError(format!("coordinate {v} out of range 0..={MAX_COORD}")));
    }
    Ok(v)
}

fn parse_scroll_delta(s: &str) -> Result<i32, DslError> {
    let v: i32 = s.parse().map_err(|_| DslError(format!("invalid scroll delta '{s}'")))?;
    if v.abs() > MAX_SCROLL_DELTA {
        return Err(DslError(format!("scroll delta {v} out of range ±{MAX_SCROLL_DELTA}")));
    }
    Ok(v)
}

fn validate_text(text: &str) -> Result<(), DslError> {
    if text.chars().count() > MAX_TYPE_CHARS {
        return Err(DslError(format!("text exceeds {MAX_TYPE_CHARS} characters")));
    }
    if let Some(bad) = text.chars().find(|c| c.is_control() && *c != '\n' && *c != '\t') {
        return Err(DslError(format!("text contains disallowed control character U+{:04X}", bad as u32)));
    }
    Ok(())
}

fn parse_combo(s: &str) -> Result<KeyCombo, DslError> {
    if s.is_empty() {
        return Err(DslError("empty key combo".into()));
    }
    if s.chars().count() == 1 {
        let c = s.chars().next().unwrap();
        if c.is_control() {
            return Err(DslError("control character cannot be a key".into()));
        }
        return Ok(KeyCombo { modifiers: Vec::new(), key: Some(Key::Char(c)) });
    }
    let parts: Vec<&str> = s.split('+').collect();
    if parts.iter().any(|p| p.is_empty()) {
        return Err(DslError(format!("malformed key combo '{s}'")));
    }
    if parts.len() > 4 {
        return Err(DslError(format!("too many keys in combo '{s}'")));
    }
    let mut modifiers = Vec::new();
    let mut key: Option<Key> = None;
    for part in parts {
        if key.is_none() {
            if let Some(m) = Modifier::parse(part) {
                if !modifiers.contains(&m) {
                    modifiers.push(m);
                }
                continue;
            }
            key = Some(Key::parse(part)?);
        } else {
            // A modifier modifier after the main key (e.g. `keydown ctrl` alone handled below).
            return Err(DslError(format!("unexpected token '{part}' in combo '{s}'")));
        }
    }
    Ok(KeyCombo { modifiers, key })
}

/// Parse a modifier-or-combo used by `keydown`/`keyup` (e.g. `ctrl`, `shift`, `ctrl+a`, `enter`).
fn parse_hold_combo(s: &str) -> Result<KeyCombo, DslError> {
    if s.chars().count() == 1 {
        return parse_combo(s);
    }
    if let Some(m) = Modifier::parse(s) {
        return Ok(KeyCombo { modifiers: vec![m], key: None });
    }
    parse_combo(s)
}

/// Parse a single DSL line into a command.
pub fn parse_line(line: &str) -> Result<Command, DslError> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Err(DslError("empty command".into()));
    }
    if trimmed.chars().count() > MAX_LINE_CHARS {
        return Err(DslError(format!("command exceeds {MAX_LINE_CHARS} characters")));
    }
    let tokens = tokenize(trimmed)?;
    let cmd = word(&tokens[0])?.to_ascii_lowercase();
    let args = &tokens[1..];
    match cmd.as_str() {
        "press" => {
            expect_args(args, 1, "press <key|#N>")?;
            let a = word(&args[0])?;
            if a.starts_with('#') {
                Ok(Command::PressElement { ref_id: parse_ref(a)? })
            } else {
                let combo = parse_combo(a)?;
                if combo.key.is_none() {
                    return Err(DslError(format!("press requires a key, got '{a}'")));
                }
                Ok(Command::PressKey { combo })
            }
        }
        "click" => {
            let a0 = word(args.first().ok_or_else(|| DslError("click requires arguments".into()))?)?;
            if a0.starts_with('#') {
                expect_args(args, 1, "click #N")?;
                Ok(Command::ClickElement { ref_id: parse_ref(a0)? })
            } else {
                if args.len() != 2 && args.len() != 3 {
                    return Err(DslError("click <x> <y> [left|right|middle]".into()));
                }
                let x = parse_coord(word(&args[0])?)?;
                let y = parse_coord(word(&args[1])?)?;
                let button = if args.len() == 3 {
                    match word(&args[2])?.to_ascii_lowercase().as_str() {
                        "left" => MouseButton::Left,
                        "right" => MouseButton::Right,
                        "middle" => MouseButton::Middle,
                        other => return Err(DslError(format!("unknown mouse button '{other}'"))),
                    }
                } else {
                    MouseButton::Left
                };
                Ok(Command::Click { x, y, button })
            }
        }
        "type" => {
            if args.is_empty() {
                return Err(DslError("usage: type [#N] [--replace] \"text\"".into()));
            }
            let mut idx = 0;
            let mut ref_id = None;
            if let Token::Word(w) = &args[idx] {
                if w.starts_with('#') {
                    ref_id = Some(parse_ref(w)?);
                    idx += 1;
                }
            }
            let mut replace = false;
            if let Some(Token::Word(w)) = args.get(idx) {
                if w == "--replace" {
                    if ref_id.is_some() {
                        return Err(DslError("--replace is only valid for focused typing".into()));
                    }
                    replace = true;
                    idx += 1;
                }
            }
            if idx >= args.len() || idx + 1 != args.len() {
                return Err(DslError("type expects a single quoted string".into()));
            }
            let text = match &args[idx] {
                Token::Quoted(t) | Token::Word(t) => t.clone(),
            };
            validate_text(&text)?;
            match ref_id {
                Some(ref_id) => {
                    if replace {
                        return Err(DslError("--replace is only valid for focused typing".into()));
                    }
                    Ok(Command::TypeElement { ref_id, text })
                }
                None => Ok(Command::TypeText { text, replace }),
            }
        }
        "focus" => {
            expect_args(args, 1, "focus #N")?;
            Ok(Command::FocusElement { ref_id: parse_ref(word(&args[0])?)? })
        }
        "scroll" => {
            expect_args(args, 4, "scroll <x> <y> <dx> <dy>")?;
            Ok(Command::Scroll {
                x: parse_coord(word(&args[0])?)?,
                y: parse_coord(word(&args[1])?)?,
                dx: parse_scroll_delta(word(&args[2])?)?,
                dy: parse_scroll_delta(word(&args[3])?)?,
            })
        }
        "move" => {
            expect_args(args, 2, "move <x> <y>")?;
            Ok(Command::Move { x: parse_coord(word(&args[0])?)?, y: parse_coord(word(&args[1])?)? })
        }
        "drag" => {
            if !(4..=6).contains(&args.len()) {
                return Err(DslError("usage: drag <x1> <y1> <x2> <y2> [left|right|middle] [steps]".into()));
            }
            let x1 = parse_coord(word(&args[0])?)?;
            let y1 = parse_coord(word(&args[1])?)?;
            let x2 = parse_coord(word(&args[2])?)?;
            let y2 = parse_coord(word(&args[3])?)?;
            let mut button = MouseButton::Left;
            let mut steps = DEFAULT_DRAG_STEPS;
            let mut seen_button = false;
            let mut seen_steps = false;
            for tok in &args[4..] {
                let w = word(tok)?;
                if let Some(btn) = parse_mouse_button(w) {
                    if seen_button {
                        return Err(DslError("duplicate mouse button in drag".into()));
                    }
                    button = btn;
                    seen_button = true;
                } else if w.bytes().all(|b| b.is_ascii_digit()) && !w.is_empty() {
                    if seen_steps {
                        return Err(DslError("duplicate steps count in drag".into()));
                    }
                    let n: u16 = w.parse().map_err(|_| DslError(format!("invalid drag steps '{w}'")))?;
                    if !(1..=MAX_DRAG_STEPS).contains(&n) {
                        return Err(DslError(format!("drag steps {n} out of range 1..={MAX_DRAG_STEPS}")));
                    }
                    steps = n;
                    seen_steps = true;
                } else {
                    return Err(DslError(format!("unexpected drag argument '{w}'")));
                }
            }
            Ok(Command::Drag { x1, y1, x2, y2, button, steps })
        }
        "mousedown" => match args.len() {
            0 => Ok(Command::MouseDown { x: None, y: None, button: MouseButton::Left }),
            1 => {
                let b = parse_mouse_button(word(&args[0])?)
                    .ok_or_else(|| DslError("usage: mousedown [x y] [left|right|middle]".into()))?;
                Ok(Command::MouseDown { x: None, y: None, button: b })
            }
            2 => Ok(Command::MouseDown {
                x: Some(parse_coord(word(&args[0])?)?),
                y: Some(parse_coord(word(&args[1])?)?),
                button: MouseButton::Left,
            }),
            3 => {
                let x = parse_coord(word(&args[0])?)?;
                let y = parse_coord(word(&args[1])?)?;
                let b = parse_mouse_button(word(&args[2])?)
                    .ok_or_else(|| DslError("usage: mousedown [x y] [left|right|middle]".into()))?;
                Ok(Command::MouseDown { x: Some(x), y: Some(y), button: b })
            }
            _ => Err(DslError("usage: mousedown [x y] [left|right|middle]".into())),
        },
        "mouseup" => match args.len() {
            0 => Ok(Command::MouseUp { button: MouseButton::Left }),
            1 => {
                let b = parse_mouse_button(word(&args[0])?)
                    .ok_or_else(|| DslError("usage: mouseup [left|right|middle]".into()))?;
                Ok(Command::MouseUp { button: b })
            }
            _ => Err(DslError("usage: mouseup [left|right|middle]".into())),
        },
        "stroke" => {
            if args.len() < 4 {
                return Err(DslError("usage: stroke <x1> <y1> <x2> <y2> [x3 y3 ...] [left|right|middle]".into()));
            }
            let mut button = MouseButton::Left;
            let mut coord_args = args;
            if let Some(last) = args.last() {
                if let Ok(w) = word(last) {
                    if let Some(b) = parse_mouse_button(w) {
                        button = b;
                        coord_args = &args[..args.len() - 1];
                    }
                }
            }
            if coord_args.len() < 4 || !coord_args.len().is_multiple_of(2) {
                return Err(DslError("stroke requires at least 2 (x, y) pairs".into()));
            }
            let point_count = coord_args.len() / 2;
            if point_count > MAX_STROKE_POINTS {
                return Err(DslError(format!("stroke exceeds {MAX_STROKE_POINTS} points")));
            }
            let mut points = Vec::with_capacity(point_count);
            for [tx, ty] in coord_args.as_chunks::<2>().0 {
                points.push((parse_coord(word(tx)?)?, parse_coord(word(ty)?)?));
            }
            Ok(Command::Stroke { points, button })
        }
        "wait" => {
            expect_args(args, 1, "wait <ms>")?;
            let w = word(&args[0])?;
            if w.is_empty() || !w.bytes().all(|b| b.is_ascii_digit()) {
                return Err(DslError(format!("invalid wait duration '{w}'")));
            }
            let ms: u64 = w.parse().map_err(|_| DslError(format!("invalid wait duration '{w}'")))?;
            if ms > MAX_WAIT_MS {
                return Err(DslError(format!("wait {ms}ms exceeds {MAX_WAIT_MS}ms")));
            }
            Ok(Command::Wait { ms })
        }
        "keydown" => {
            expect_args(args, 1, "keydown <key|modifier|combo>")?;
            Ok(Command::KeyDown { combo: parse_hold_combo(word(&args[0])?)? })
        }
        "keyup" => {
            expect_args(args, 1, "keyup <key|modifier|combo>")?;
            Ok(Command::KeyUp { combo: parse_hold_combo(word(&args[0])?)? })
        }
        other => Err(DslError(format!("unknown command '{other}'"))),
    }
}

fn parse_mouse_button(s: &str) -> Option<MouseButton> {
    match s.to_ascii_lowercase().as_str() {
        "left" => Some(MouseButton::Left),
        "right" => Some(MouseButton::Right),
        "middle" => Some(MouseButton::Middle),
        _ => None,
    }
}

fn expect_args(args: &[Token], n: usize, usage: &str) -> Result<(), DslError> {
    if args.len() != n {
        return Err(DslError(format!("usage: {usage}")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_element_commands() {
        assert_eq!(parse_line("press #12").unwrap(), Command::PressElement { ref_id: 12 });
        assert_eq!(parse_line("click #3").unwrap(), Command::ClickElement { ref_id: 3 });
        assert_eq!(parse_line("focus #7").unwrap(), Command::FocusElement { ref_id: 7 });
        assert_eq!(
            parse_line("type #4 \"hello world\"").unwrap(),
            Command::TypeElement { ref_id: 4, text: "hello world".into() }
        );
        assert_eq!(
            parse_line("type #4 \"say \\\"hi\\\"\\n\"").unwrap(),
            Command::TypeElement { ref_id: 4, text: "say \"hi\"\n".into() }
        );
    }

    #[test]
    fn parses_keys_and_combos() {
        assert_eq!(
            parse_line("press enter").unwrap(),
            Command::PressKey { combo: KeyCombo { modifiers: vec![], key: Some(Key::Named(NamedKey::Enter)) } }
        );
        let cmd = parse_line("press ctrl+shift+s").unwrap();
        match cmd {
            Command::PressKey { combo } => {
                assert_eq!(combo.modifiers, vec![Modifier::Ctrl, Modifier::Shift]);
                assert_eq!(combo.key, Some(Key::Char('s')));
                assert_eq!(combo.label(), "ctrl+shift+s");
            }
            _ => panic!("expected key press"),
        }
        assert_eq!(
            parse_line("press f11").unwrap(),
            Command::PressKey { combo: KeyCombo { modifiers: vec![], key: Some(Key::Named(NamedKey::F(11))) } }
        );
        match parse_line("keydown ctrl").unwrap() {
            Command::KeyDown { combo } => {
                assert_eq!(combo.modifiers, vec![Modifier::Ctrl]);
                assert!(combo.key.is_none());
            }
            _ => panic!("expected keydown"),
        }
    }

    #[test]
    fn parses_pointer_and_misc_commands() {
        assert_eq!(
            parse_line("click 640 400").unwrap(),
            Command::Click { x: 640, y: 400, button: MouseButton::Left }
        );
        assert_eq!(
            parse_line("click 10 20 right").unwrap(),
            Command::Click { x: 10, y: 20, button: MouseButton::Right }
        );
        assert_eq!(parse_line("move 1 2").unwrap(), Command::Move { x: 1, y: 2 });
        assert_eq!(
            parse_line("scroll 500 400 0 -300").unwrap(),
            Command::Scroll { x: 500, y: 400, dx: 0, dy: -300 }
        );
        assert_eq!(parse_line("wait 250").unwrap(), Command::Wait { ms: 250 });
        assert_eq!(
            parse_line("type \"plain text\"").unwrap(),
            Command::TypeText { text: "plain text".into(), replace: false }
        );
        assert_eq!(
            parse_line("type --replace \"fixed\"").unwrap(),
            Command::TypeText { text: "fixed".into(), replace: true }
        );
    }

    #[test]
    fn rejects_bad_commands() {
        for bad in [
            "",
            "   ",
            "exec calc",
            "press #0",
            "press ctrl",
            "press ctrl+",
            "press ctrl+alt+shift+win+a",
            "press ctrl+a+b",
            "click -1 5",
            "click 70000 5",
            "click 10 20 sideways",
            "move 1",
            "scroll 1 2 3 99999",
            "wait 999999",
            "wait -5",
            "type \"unterminated",
            "type #1 --replace \"x\"",
            "type \"bad\u{0007}char\"",
            "type \"a\" extra",
            "focus 5",
        ] {
            assert!(parse_line(bad).is_err(), "expected error for: {bad:?}");
        }
        let long = format!("type \"{}\"", "a".repeat(MAX_TYPE_CHARS + 1));
        assert!(parse_line(&long).is_err());
    }

    #[test]
    fn parses_drag_stroke_and_mouse_hold() {
        assert_eq!(
            parse_line("drag 10 20 300 400").unwrap(),
            Command::Drag { x1: 10, y1: 20, x2: 300, y2: 400, button: MouseButton::Left, steps: DEFAULT_DRAG_STEPS }
        );
        assert_eq!(
            parse_line("drag 10 20 300 400 right 20").unwrap(),
            Command::Drag { x1: 10, y1: 20, x2: 300, y2: 400, button: MouseButton::Right, steps: 20 }
        );
        assert_eq!(
            parse_line("mousedown").unwrap(),
            Command::MouseDown { x: None, y: None, button: MouseButton::Left }
        );
        assert_eq!(
            parse_line("mousedown 100 200 middle").unwrap(),
            Command::MouseDown { x: Some(100), y: Some(200), button: MouseButton::Middle }
        );
        assert_eq!(parse_line("mouseup right").unwrap(), Command::MouseUp { button: MouseButton::Right });
        assert_eq!(
            parse_line("stroke 10 20 30 40 50 60").unwrap(),
            Command::Stroke { points: vec![(10, 20), (30, 40), (50, 60)], button: MouseButton::Left }
        );
        assert!(parse_line("drag 10 20 30 40 0").is_err());
        assert!(parse_line("drag 10 20 30 40 999").is_err());
        assert!(parse_line("stroke 10 20 30").is_err());
    }

    #[test]
    fn labels_are_readable() {
        assert_eq!(parse_line("press #12").unwrap().label(), "press #12");
        assert_eq!(parse_line("scroll 500 400 0 -300").unwrap().label(), "scroll 500 400 0 -300");
        assert_eq!(parse_line("drag 1 2 3 4").unwrap().label(), "drag 1 2 3 4 left 12");
    }
}
