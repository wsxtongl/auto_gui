//! Six-clocks JSONL profiler.
//!
//! Each executed command appends one JSON line to `<dir>/<YYYY-MM-DD>.jsonl`.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use autogui_protocol::ClockReport;
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StageStats {
    pub count: usize,
    pub min_ms: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub max_ms: f64,
}

impl StageStats {
    pub fn from_samples(samples: &[f64]) -> Option<Self> {
        if samples.is_empty() {
            return None;
        }
        let mut sorted: Vec<f64> = samples.iter().copied().filter(|v| v.is_finite()).collect();
        if sorted.is_empty() {
            return None;
        }
        sorted.sort_by(|a, b| a.total_cmp(b));
        let pct = |p: f64| -> f64 {
            let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
            sorted[idx.min(sorted.len() - 1)]
        };
        Some(Self {
            count: sorted.len(),
            min_ms: sorted[0],
            p50_ms: pct(0.50),
            p95_ms: pct(0.95),
            max_ms: *sorted.last().unwrap(),
        })
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ClockSummary {
    pub source: String,
    pub total_records: usize,
    pub observe: Option<StageStats>,
    pub transport: Option<StageStats>,
    pub infer: Option<StageStats>,
    pub gate: Option<StageStats>,
    pub approval_wait: Option<StageStats>,
    pub dispatch: Option<StageStats>,
    pub feedback: Option<StageStats>,
    pub total_excl_approval: Option<StageStats>,
}

/// Resolve a JSONL file from either a direct file path or the newest `*.jsonl` inside a directory.
pub fn resolve_clock_file(path: &Path) -> Result<PathBuf, String> {
    if path.is_file() {
        return Ok(path.to_path_buf());
    }
    if !path.is_dir() {
        return Err(format!("clock log path does not exist: {}", path.display()));
    }
    let mut files: Vec<PathBuf> = fs::read_dir(path)
        .map_err(|e| format!("read {}: {e}", path.display()))?
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("jsonl"))
        .collect();
    files.sort();
    files
        .pop()
        .ok_or_else(|| format!("no .jsonl clock files found in {}", path.display()))
}

/// Load `ClockReport` lines from a JSONL file (skipping blank lines).
pub fn load_clock_reports(path: &Path) -> Result<(PathBuf, Vec<ClockReport>), String> {
    let file = resolve_clock_file(path)?;
    let text = fs::read_to_string(&file).map_err(|e| format!("read {}: {e}", file.display()))?;
    let mut out = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        let report: ClockReport = serde_json::from_str(t)
            .map_err(|e| format!("{}:{}: invalid clock JSON: {e}", file.display(), idx + 1))?;
        out.push(report);
    }
    Ok((file, out))
}

/// Aggregate P50/P95/min/max across all six clocks.
pub fn summarize_clocks(source: impl Into<String>, reports: &[ClockReport]) -> ClockSummary {
    let observe: Vec<f64> = reports.iter().map(|r| r.observe_ms).collect();
    let transport: Vec<f64> = reports.iter().map(|r| r.transport_ms).collect();
    let infer: Vec<f64> = reports.iter().map(|r| r.infer_ms).collect();
    let gate: Vec<f64> = reports.iter().map(|r| r.gate_ms).collect();
    let approval_wait: Vec<f64> = reports.iter().filter_map(|r| r.approval_wait_ms).collect();
    let dispatch: Vec<f64> = reports.iter().map(|r| r.dispatch_ms).collect();
    let feedback: Vec<f64> = reports.iter().map(|r| r.feedback_ms).collect();
    let total: Vec<f64> = reports
        .iter()
        .map(|r| r.observe_ms + r.transport_ms + r.infer_ms + r.gate_ms + r.dispatch_ms + r.feedback_ms)
        .collect();
    ClockSummary {
        source: source.into(),
        total_records: reports.len(),
        observe: StageStats::from_samples(&observe),
        transport: StageStats::from_samples(&transport),
        infer: StageStats::from_samples(&infer),
        gate: StageStats::from_samples(&gate),
        approval_wait: StageStats::from_samples(&approval_wait),
        dispatch: StageStats::from_samples(&dispatch),
        feedback: StageStats::from_samples(&feedback),
        total_excl_approval: StageStats::from_samples(&total),
    }
}

#[derive(Debug, Clone)]
pub struct ClockRecorder {
    dir: Option<PathBuf>,
}

impl ClockRecorder {
    pub fn disabled() -> Self {
        Self { dir: None }
    }

    /// Record to `dir` (created on first write). `None` disables recording.
    pub fn new(dir: Option<PathBuf>) -> Self {
        Self { dir }
    }

    pub fn dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    /// Append a report. Errors are returned for callers that care (e.g. tests); the session ignores them.
    pub fn record(&self, report: &ClockReport) -> std::io::Result<()> {
        let Some(dir) = &self.dir else {
            return Ok(());
        };
        fs::create_dir_all(dir)?;
        let date = date_string(SystemTime::now());
        let path = dir.join(format!("{date}.jsonl"));
        let line = serde_json::to_string(report).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let mut file = OpenOptions::new().create(true).append(true).open(path)?;
        file.write_all(line.as_bytes())?;
        file.write_all(b"\n")?;
        Ok(())
    }
}

pub fn date_string(t: SystemTime) -> String {
    let secs = t.duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Howard Hinnant's `civil_from_days`: days since 1970-01-01 -> (year, month, day).
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn civil_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_723), (2024, 1, 1));
        assert_eq!(civil_from_days(20_454), (2026, 1, 1));
        assert_eq!(date_string(UNIX_EPOCH + Duration::from_secs(86_400)), "1970-01-02");
    }

    #[test]
    fn records_jsonl_lines() {
        let dir = std::env::temp_dir().join(format!("autogui-clocks-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let rec = ClockRecorder::new(Some(dir.clone()));
        let report = ClockReport {
            cmd_id: "c1".into(),
            observe_ms: 0.0,
            transport_ms: 0.0,
            infer_ms: 0.0,
            gate_ms: 1.0,
            approval_wait_ms: None,
            dispatch_ms: 2.0,
            feedback_ms: 3.0,
        };
        rec.record(&report).unwrap();
        rec.record(&report).unwrap();
        let files: Vec<PathBuf> = fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).collect();
        assert_eq!(files.len(), 1);
        let content = fs::read_to_string(&files[0]).unwrap();
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 2);
        let parsed: ClockReport = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(parsed.cmd_id, "c1");

        let (file, loaded) = load_clock_reports(&dir).unwrap();
        assert_eq!(file, files[0]);
        assert_eq!(loaded.len(), 2);
        let summary = summarize_clocks(file.display().to_string(), &loaded);
        assert_eq!(summary.total_records, 2);
        assert_eq!(summary.dispatch.unwrap().p50_ms, 2.0);
        assert_eq!(summary.total_excl_approval.unwrap().p50_ms, 6.0);
        assert!(summary.approval_wait.is_none());
        let _ = fs::remove_dir_all(&dir);
    }
}
