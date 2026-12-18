//! Parameterized local workflows: save/list/run/delete with `wait_for` / `expect` accessibility assertions.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use autogui_protocol::{CommandResult, ErrorCode, SessionState};
use serde::{Deserialize, Serialize};

use crate::backend::BackendError;

pub const MAX_WORKFLOW_STEPS: usize = 16;
pub const MAX_STEP_EXPR_CHARS: usize = 512;
pub const WORKFLOW_WAIT_DEFAULT_MS: u64 = 5_000;
pub const WORKFLOW_WAIT_MAX_MS: u64 = 30_000;
pub const WORKFLOW_SLEEP_MAX_MS: u64 = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepKind {
    Dsl,
    WaitFor,
    Expect,
    SleepMs,
}

impl StepKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            StepKind::Dsl => "dsl",
            StepKind::WaitFor => "wait_for",
            StepKind::Expect => "expect",
            StepKind::SleepMs => "sleep_ms",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowStep {
    pub kind: StepKind,
    pub expr: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Workflow {
    pub name: String,
    pub steps: Vec<WorkflowStep>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowStepResult {
    pub index: usize,
    pub kind: StepKind,
    /// Step expression after parameter substitution.
    pub rendered: String,
    pub ok: bool,
    #[serde(default)]
    pub command: Option<CommandResult>,
    #[serde(default)]
    pub error_code: Option<ErrorCode>,
    #[serde(default)]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowRunOutcome {
    pub name: String,
    pub ok: bool,
    pub steps: Vec<WorkflowStepResult>,
    #[serde(default)]
    pub failed_step: Option<usize>,
    /// Set when the workflow could not even be prepared (unknown name, bad params, invalid step).
    #[serde(default)]
    pub error: Option<String>,
    pub state: SessionState,
}

/// Parsed `wait_for` / `expect` assertion: `role=Button name~="Save" [timeout_ms=5000]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assertion {
    pub role: Option<String>,
    pub name_contains: Option<String>,
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct WorkflowFile {
    #[serde(default)]
    workflows: Vec<Workflow>,
}

pub struct WorkflowStore {
    path: Option<PathBuf>,
    workflows: BTreeMap<String, Workflow>,
}

fn bad(message: impl Into<String>) -> BackendError {
    BackendError::new(ErrorCode::BadCommand, message)
}

pub fn validate_name(name: &str) -> Result<(), BackendError> {
    let bytes = name.as_bytes();
    let ok = (1..=48).contains(&bytes.len())
        && bytes[0].is_ascii_alphabetic()
        && bytes[1..].iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-');
    if ok {
        Ok(())
    } else {
        Err(bad("workflow name must match ^[a-zA-Z][a-zA-Z0-9-]{0,47}$"))
    }
}

pub fn validate_steps(steps: &[WorkflowStep]) -> Result<(), BackendError> {
    if steps.is_empty() || steps.len() > MAX_WORKFLOW_STEPS {
        return Err(bad(format!("workflow requires 1..={MAX_WORKFLOW_STEPS} steps")));
    }
    for (i, s) in steps.iter().enumerate() {
        if s.expr.trim().is_empty() || s.expr.chars().count() > MAX_STEP_EXPR_CHARS {
            return Err(bad(format!("steps[{i}].expr must be 1..={MAX_STEP_EXPR_CHARS} characters")));
        }
        if s.kind == StepKind::SleepMs {
            let _ = parse_sleep_ms(&s.expr)?;
        }
    }
    Ok(())
}

pub fn parse_sleep_ms(expr: &str) -> Result<u64, BackendError> {
    let t = expr.trim();
    if t.is_empty() || !t.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad("sleep_ms expr must be an integer number of milliseconds"));
    }
    let ms: u64 = t.parse().map_err(|_| bad("invalid sleep_ms"))?;
    if ms > WORKFLOW_SLEEP_MAX_MS {
        return Err(bad(format!("sleep_ms exceeds {WORKFLOW_SLEEP_MAX_MS}")));
    }
    Ok(ms)
}

fn valid_param_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && (bytes[0].is_ascii_alphabetic() || bytes[0] == b'_')
        && bytes.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_')
}

/// Replace `{{param}}` placeholders.
///
/// Injection safety: placeholders are only allowed **inside double-quoted strings**, and the
/// substituted value is plain text that gets escaped (`\\` and `\"`) for the quoted context and
/// rejects control characters. A value like `" ; press #1` can therefore never become a new
/// command or a new assertion token.
pub fn substitute_params(expr: &str, params: &BTreeMap<String, String>) -> Result<String, BackendError> {
    let chars: Vec<char> = expr.chars().collect();
    let mut out = String::new();
    let mut i = 0usize;
    let mut in_quote = false;
    while i < chars.len() {
        let c = chars[i];
        if in_quote && c == '\\' {
            if i + 1 >= chars.len() {
                return Err(bad("dangling escape in workflow step"));
            }
            out.push(c);
            out.push(chars[i + 1]);
            i += 2;
            continue;
        }
        if c == '"' {
            in_quote = !in_quote;
            out.push(c);
            i += 1;
            continue;
        }
        if c == '{' && i + 1 < chars.len() && chars[i + 1] == '{' {
            let close = (i + 2..chars.len()).find(|&k| chars[k] == '}' && k + 1 < chars.len() && chars[k + 1] == '}');
            let Some(close) = close else {
                return Err(bad("unterminated placeholder '{{...}}'"));
            };
            let name: String = chars[i + 2..close].iter().collect();
            if !valid_param_name(&name) {
                return Err(bad(format!("invalid placeholder '{{{{{name}}}}}'")));
            }
            if !in_quote {
                return Err(bad(format!(
                    "placeholder '{{{{{name}}}}}' must be inside a double-quoted string"
                )));
            }
            let Some(value) = params.get(&name) else {
                return Err(bad(format!("missing workflow param '{name}'")));
            };
            if value.chars().count() > 512 {
                return Err(bad(format!("param '{name}' exceeds 512 characters")));
            }
            if value.chars().any(|ch| ch.is_control()) {
                return Err(bad(format!("param '{name}' contains control characters")));
            }
            for vc in value.chars() {
                match vc {
                    '\\' => out.push_str("\\\\"),
                    '"' => out.push_str("\\\""),
                    other => out.push(other),
                }
            }
            i = close + 2;
            continue;
        }
        out.push(c);
        i += 1;
    }
    if in_quote {
        return Err(bad("unterminated quoted string in workflow step"));
    }
    if out.chars().count() > 1200 {
        return Err(bad("rendered workflow step exceeds 1200 characters"));
    }
    Ok(out)
}

fn split_token(s: &str) -> Result<(String, &str), BackendError> {
    let mut in_quote = false;
    let mut escaped = false;
    for (idx, ch) in s.char_indices() {
        if in_quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_quote = false;
            }
        } else if ch == '"' {
            in_quote = true;
        } else if ch.is_whitespace() {
            return Ok((s[..idx].to_string(), &s[idx..]));
        }
    }
    if in_quote {
        return Err(bad("unterminated quoted string in assertion"));
    }
    Ok((s.to_string(), ""))
}

fn unquote_value(raw: &str) -> Result<String, BackendError> {
    if raw.starts_with('"') {
        if raw.len() < 2 || !raw.ends_with('"') {
            return Err(bad("unterminated quoted value"));
        }
        let inner = &raw[1..raw.len() - 1];
        let mut out = String::new();
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some(o) => return Err(bad(format!("unsupported escape '\\{o}'"))),
                    None => return Err(bad("dangling escape in assertion")),
                }
            } else if c == '"' {
                return Err(bad("unexpected quote inside assertion value"));
            } else {
                out.push(c);
            }
        }
        Ok(out)
    } else {
        Ok(raw.to_string())
    }
}

pub fn parse_assertion(expr: &str) -> Result<Assertion, BackendError> {
    let mut role: Option<String> = None;
    let mut name_contains: Option<String> = None;
    let mut timeout_ms: Option<u64> = None;
    let mut rest = expr.trim();
    while !rest.is_empty() {
        let (token, after) = split_token(rest)?;
        let Some((key, raw_value)) = token.split_once('=') else {
            return Err(bad(format!("assertion token '{token}' must be key=value")));
        };
        match key {
            "role" => {
                let v = unquote_value(raw_value)?;
                if v.is_empty() || v.len() > 64 || !v.chars().all(|c| c.is_ascii_alphanumeric()) {
                    return Err(bad("invalid role in assertion"));
                }
                if role.is_some() {
                    return Err(bad("duplicate role in assertion"));
                }
                role = Some(v);
            }
            "name~" => {
                let v = unquote_value(raw_value)?;
                if v.is_empty() || v.chars().count() > 200 {
                    return Err(bad("name~ value must be 1..=200 characters"));
                }
                if name_contains.is_some() {
                    return Err(bad("duplicate name~ in assertion"));
                }
                name_contains = Some(v);
            }
            "timeout_ms" => {
                let v = unquote_value(raw_value)?;
                let ms: u64 = v.parse().map_err(|_| bad("invalid timeout_ms"))?;
                if !(1..=WORKFLOW_WAIT_MAX_MS).contains(&ms) {
                    return Err(bad(format!("timeout_ms must be 1..={WORKFLOW_WAIT_MAX_MS}")));
                }
                timeout_ms = Some(ms);
            }
            other => {
                return Err(bad(format!(
                    "unknown assertion key '{other}' (supported: role, name~, timeout_ms)"
                )))
            }
        }
        rest = after.trim_start();
    }
    if role.is_none() && name_contains.is_none() {
        return Err(bad("assertion requires role= or name~=\"...\""));
    }
    Ok(Assertion { role, name_contains, timeout_ms })
}

impl WorkflowStore {
    /// Load workflows from `path` (best effort: missing or corrupt files start empty).
    pub fn load(path: Option<PathBuf>) -> Self {
        let mut store = Self { path: path.clone(), workflows: BTreeMap::new() };
        if let Some(p) = path {
            if let Ok(text) = fs::read_to_string(&p) {
                if let Ok(file) = serde_json::from_str::<WorkflowFile>(&text) {
                    for w in file.workflows {
                        if validate_name(&w.name).is_ok() && validate_steps(&w.steps).is_ok() {
                            store.workflows.insert(w.name.clone(), w);
                        }
                    }
                }
            }
        }
        store
    }

    fn persist(&self) -> Result<(), BackendError> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|e| bad(format!("create {}: {e}", parent.display())))?;
            }
        }
        let file = WorkflowFile { workflows: self.workflows.values().cloned().collect() };
        let text = serde_json::to_string_pretty(&file).map_err(|e| bad(format!("serialize workflows: {e}")))?;
        fs::write(path, text).map_err(|e| bad(format!("write {}: {e}", path.display())))
    }

    pub fn list(&self) -> Vec<Workflow> {
        self.workflows.values().cloned().collect()
    }

    pub fn get(&self, name: &str) -> Option<Workflow> {
        self.workflows.get(name).cloned()
    }

    pub fn save(&mut self, name: &str, steps: Vec<WorkflowStep>) -> Result<Workflow, BackendError> {
        validate_name(name)?;
        validate_steps(&steps)?;
        let wf = Workflow { name: name.to_string(), steps };
        let prev = self.workflows.insert(name.to_string(), wf.clone());
        if let Err(e) = self.persist() {
            match prev {
                Some(p) => {
                    self.workflows.insert(name.to_string(), p);
                }
                None => {
                    self.workflows.remove(name);
                }
            }
            return Err(e);
        }
        Ok(wf)
    }

    pub fn delete(&mut self, name: &str) -> Result<bool, BackendError> {
        validate_name(name)?;
        let Some(prev) = self.workflows.remove(name) else {
            return Ok(false);
        };
        if let Err(e) = self.persist() {
            self.workflows.insert(name.to_string(), prev);
            return Err(e);
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn substitution_escapes_and_requires_quotes() {
        let out = substitute_params(r#"type #4 "Hello {{name}}!""#, &params(&[("name", "Ada \"The\" \\ Lovelace")])).unwrap();
        assert_eq!(out, r#"type #4 "Hello Ada \"The\" \\ Lovelace!""#);
        // Placeholder outside quotes is rejected.
        assert!(substitute_params("type #4 {{name}}", &params(&[("name", "x")])).is_err());
        // Missing param is rejected.
        assert!(substitute_params("type #4 \"{{missing}}\"", &params(&[])).is_err());
        // Control characters (line breaks etc.) are rejected.
        assert!(substitute_params("type #4 \"{{v}}\"", &params(&[("v", "a\nb")])).is_err());
        // Invalid placeholder names are rejected.
        assert!(substitute_params("type #4 \"{{bad name}}\"", &params(&[])).is_err());
        // Unterminated placeholder is rejected.
        assert!(substitute_params("type #4 \"{{name\"", &params(&[("name", "x")])).is_err());
    }

    #[test]
    fn assertion_parsing() {
        let a = parse_assertion(r#"role=Button name~="Save" timeout_ms=1500"#).unwrap();
        assert_eq!(a.role.as_deref(), Some("Button"));
        assert_eq!(a.name_contains.as_deref(), Some("Save"));
        assert_eq!(a.timeout_ms, Some(1500));

        let b = parse_assertion(r##"name~="Status: Saved 'Ada'""##).unwrap();
        assert_eq!(b.role, None);
        assert_eq!(b.name_contains.as_deref(), Some("Status: Saved 'Ada'"));

        // Role-only assertions are allowed (match any visible element of that role).
        let c = parse_assertion("role=Button").unwrap();
        assert_eq!(c.role.as_deref(), Some("Button"));
        assert_eq!(c.name_contains, None);

        assert!(parse_assertion("").is_err());
        assert!(parse_assertion("timeout_ms=100").is_err());
        assert!(parse_assertion(r#"name~="unterminated"#).is_err());
        assert!(parse_assertion("role=Bad!Role").is_err());
        assert!(parse_assertion(r#"role=Button timeout_ms=0"#).is_err());
        assert!(parse_assertion(r#"role=Button timeout_ms=99999"#).is_err());
        assert!(parse_assertion(r#"role=Button unknown=1"#).is_err());
    }

    #[test]
    fn validation_rejects_bad_names_and_steps() {
        for bad_name in ["", "1abc", "bad name", "bad_name", "a/b", &"a".repeat(49)] {
            assert!(validate_name(bad_name).is_err(), "{bad_name:?}");
        }
        assert!(validate_name("export-report").is_ok());
        assert!(validate_steps(&[]).is_err());
        assert!(validate_steps(&vec![WorkflowStep { kind: StepKind::Dsl, expr: "wait 1".into() }; 17]).is_err());
        assert!(validate_steps(&[WorkflowStep { kind: StepKind::SleepMs, expr: "20000".into() }]).is_err());
        assert!(validate_steps(&[WorkflowStep { kind: StepKind::Dsl, expr: " ".into() }]).is_err());
        assert!(validate_steps(&[WorkflowStep { kind: StepKind::SleepMs, expr: "10".into() }]).is_ok());
    }

    #[test]
    fn store_save_list_delete_and_persist() {
        let dir = std::env::temp_dir().join(format!("autogui-workflows-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("workflows.json");
        let mut store = WorkflowStore::load(Some(path.clone()));
        let steps = vec![
            WorkflowStep { kind: StepKind::WaitFor, expr: r#"role=Button name~="Save""#.into() },
            WorkflowStep { kind: StepKind::SleepMs, expr: "5".into() },
        ];
        store.save("save-doc", steps.clone()).unwrap();
        assert_eq!(store.list().len(), 1);
        assert_eq!(store.get("save-doc").unwrap().steps, steps);

        // Reload from disk.
        let mut reloaded = WorkflowStore::load(Some(path.clone()));
        assert_eq!(reloaded.get("save-doc").unwrap().name, "save-doc");
        assert!(reloaded.delete("save-doc").unwrap());
        assert!(!reloaded.delete("save-doc").unwrap());
        assert!(WorkflowStore::load(Some(path)).list().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }
}
