//! Incremental Server-Sent Events (SSE), NDJSON and line-by-line DSL stream parsers.

use std::io::BufRead;

/// One parsed `data:` payload from an SSE stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SseEvent {
    Data(String),
    Done,
}

/// Streaming SSE reader: reads incrementally from any `BufRead` without buffering the whole HTTP body.
pub struct SseReader<R> {
    reader: R,
    buf: String,
    data_lines: Vec<String>,
}

impl<R: BufRead> SseReader<R> {
    pub fn new(reader: R) -> Self {
        Self { reader, buf: String::new(), data_lines: Vec::new() }
    }

    /// Read the next SSE event (returns `Ok(None)` at EOF).
    pub fn next_event(&mut self) -> Result<Option<SseEvent>, std::io::Error> {
        loop {
            self.buf.clear();
            let n = self.reader.read_line(&mut self.buf)?;
            if n == 0 {
                if !self.data_lines.is_empty() {
                    let payload = std::mem::take(&mut self.data_lines).join("\n");
                    return Ok(Some(classify_sse_payload(payload)));
                }
                return Ok(None);
            }
            let line = self.buf.trim_end_matches(['\r', '\n']);
            if line.is_empty() {
                if !self.data_lines.is_empty() {
                    let payload = std::mem::take(&mut self.data_lines).join("\n");
                    return Ok(Some(classify_sse_payload(payload)));
                }
                continue;
            }
            if line.starts_with(':') {
                // SSE comment / keep-alive heartbeat.
                continue;
            }
            if let Some(rest) = line.strip_prefix("data:") {
                let value = rest.strip_prefix(' ').unwrap_or(rest);
                self.data_lines.push(value.to_string());
            }
            // Other fields (`event:`, `id:`, `retry:`) are ignored because all supported
            // providers include the event type / delta inside the JSON payload itself.
        }
    }
}

fn classify_sse_payload(payload: String) -> SseEvent {
    if payload.trim() == "[DONE]" {
        SseEvent::Done
    } else {
        SseEvent::Data(payload)
    }
}

/// Streaming NDJSON reader (used by Ollama `/api/chat`).
pub struct NdjsonReader<R> {
    reader: R,
    buf: String,
}

impl<R: BufRead> NdjsonReader<R> {
    pub fn new(reader: R) -> Self {
        Self { reader, buf: String::new() }
    }

    pub fn next_line(&mut self) -> Result<Option<String>, std::io::Error> {
        loop {
            self.buf.clear();
            let n = self.reader.read_line(&mut self.buf)?;
            if n == 0 {
                return Ok(None);
            }
            let trimmed = self.buf.trim();
            if !trimmed.is_empty() {
                return Ok(Some(trimmed.to_string()));
            }
        }
    }
}

/// Structured planner directive parsed from one streamed output line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanEvent {
    /// Executable `autogui-dsl` command line (`press #5`, `type #2 "hi"`, `scroll ...`, etc.).
    DslLine(String),
    /// Delegate visual target localization to `Session::point` (AX -> OCR -> VLM). Never clicks.
    Point { target: String },
    /// Short user-facing status/reply line.
    Say(String),
    /// Planner declares the task finished.
    Done(String),
    /// Diagnostic reasoning note (ignored for execution).
    Note(String),
}

/// Incrementally assembles streamed text chunks into complete `PlanEvent` lines the instant `\n` arrives.
#[derive(Debug, Default)]
pub struct LineAssembler {
    pending: String,
}

impl LineAssembler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Push a text delta and collect every complete line that became ready.
    pub fn push(&mut self, delta: &str) -> Vec<PlanEvent> {
        self.pending.push_str(delta);
        let mut out = Vec::new();
        while let Some(idx) = self.pending.find('\n') {
            let line = self.pending[..idx].to_string();
            self.pending.drain(..=idx);
            if let Some(ev) = parse_plan_line(&line) {
                out.push(ev);
            }
        }
        out
    }

    /// Flush any remaining partial line at end-of-stream.
    pub fn finish(&mut self) -> Option<PlanEvent> {
        if self.pending.is_empty() {
            return None;
        }
        let rest = std::mem::take(&mut self.pending);
        parse_plan_line(&rest)
    }
}

/// Parse one completed planner line into a `PlanEvent` (returns `None` for blanks, fences and comments).
pub fn parse_plan_line(raw: &str) -> Option<PlanEvent> {
    let line = raw.trim();
    if line.is_empty() || line.starts_with("```") || line.starts_with("//") || line.starts_with('#') {
        return None;
    }
    let lower = line.to_ascii_lowercase();
    if let Some(rest) = strip_keyword_ci(line, &lower, "done") {
        return Some(PlanEvent::Done(unquote_or_trim(rest)));
    }
    if let Some(rest) = strip_keyword_ci(line, &lower, "say") {
        return Some(PlanEvent::Say(unquote_or_trim(rest)));
    }
    if let Some(rest) = strip_keyword_ci(line, &lower, "point") {
        let target = unquote_or_trim(rest);
        if target.is_empty() {
            return None;
        }
        return Some(PlanEvent::Point { target });
    }
    if let Some(rest) = strip_keyword_ci(line, &lower, "note") {
        return Some(PlanEvent::Note(unquote_or_trim(rest)));
    }
    Some(PlanEvent::DslLine(line.to_string()))
}

fn strip_keyword_ci<'a>(orig: &'a str, lower: &str, kw: &str) -> Option<&'a str> {
    if lower == kw {
        return Some("");
    }
    if lower.starts_with(kw) && orig.as_bytes().get(kw.len()).is_some_and(|b| b.is_ascii_whitespace()) {
        return Some(orig[kw.len()..].trim());
    }
    None
}

fn unquote_or_trim(s: &str) -> String {
    let t = s.trim();
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
        let inner = &t[1..t.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                }
            } else {
                out.push(c);
            }
        }
        return out;
    }
    t.to_string()
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn sse_reader_streams_events_and_done() {
        let raw = ": keepalive\n\nevent: delta\ndata: {\"a\":1}\n\ndata: {\"b\":2}\ndata: {\"c\":3}\n\ndata: [DONE]\n\n";
        let mut r = SseReader::new(Cursor::new(raw.as_bytes()));
        assert_eq!(r.next_event().unwrap(), Some(SseEvent::Data("{\"a\":1}".into())));
        assert_eq!(r.next_event().unwrap(), Some(SseEvent::Data("{\"b\":2}\n{\"c\":3}".into())));
        assert_eq!(r.next_event().unwrap(), Some(SseEvent::Done));
        assert_eq!(r.next_event().unwrap(), None);
    }

    #[test]
    fn line_assembler_emits_lines_incrementally() {
        let mut asm = LineAssembler::new();
        assert!(asm.push("```dsl\n").is_empty());
        assert!(asm.push("type #2 \"Ada").is_empty());
        assert_eq!(
            asm.push(" Lovelace\"\npress ").as_slice(),
            &[PlanEvent::DslLine("type #2 \"Ada Lovelace\"".into())]
        );
        assert_eq!(
            asm.push("#5\npoint \"Apply button\"\ndone \"All set\"").as_slice(),
            &[
                PlanEvent::DslLine("press #5".into()),
                PlanEvent::Point { target: "Apply button".into() },
            ]
        );
        assert_eq!(asm.finish(), Some(PlanEvent::Done("All set".into())));
    }
}
