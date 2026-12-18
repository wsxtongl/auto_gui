//! Fast independent Decider backend for bounded binary judgments:
//! - Is the task done?
//! - Is this action risky (advisory escalation floor; can NEVER weaken the local Safety Gate)?
//! - Is the current plan stale?
//! - Is this spoken transcript addressed to AutoGUI?

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::provider::{create_provider, BrainError, Provider};
use crate::spec::{DeciderSpec, ProviderConfig};

/// Bounded binary question routed to the fast Decider instead of the heavy Planner.
#[derive(Debug, Clone)]
pub enum DecideQuestion {
    IsTaskDone {
        task: String,
        summary: String,
        commands_run: usize,
        last_error: Option<String>,
    },
    IsActionRisky {
        dsl: String,
        target_name: Option<String>,
    },
    IsPlanStale {
        task: String,
        error_code: String,
        detail: String,
    },
    IsSpeechForMe {
        transcript: String,
    },
}

/// Typed answer from a Decider.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecideAnswer {
    pub verdict: bool,
    pub confidence: f32,
    pub reason: String,
    pub backend: String,
}

/// Independent fast decision backend.
pub trait Decider: Send + Sync {
    fn name(&self) -> &str;
    fn decide(&self, q: &DecideQuestion) -> DecideAnswer;
}

/// Construct a `Decider` from a `DeciderSpec`.
pub fn create_decider(spec: DeciderSpec, base_url: Option<String>, api_key: Option<String>) -> Result<Box<dyn Decider>, BrainError> {
    match spec {
        DeciderSpec::Local => Ok(Box::new(LocalDecider)),
        DeciderSpec::Structured(pspec) => {
            let mut cfg = ProviderConfig::new(pspec);
            cfg.base_url = base_url;
            cfg.api_key = api_key;
            let provider = create_provider(cfg)?;
            Ok(Box::new(StructuredDecider::new(provider)))
        }
    }
}

/// Deterministic zero-network heuristic decider. Always available as an offline floor.
#[derive(Debug, Default, Clone, Copy)]
pub struct LocalDecider;

const RISKY_VERBS: &[&str] = &[
    "delete", "remove", "erase", "wipe", "format", "destroy", "drop",
    "send", "submit", "post", "publish", "email", "reply",
    "pay", "purchase", "buy", "checkout", "transfer", "wire", "order",
    "password", "passwd", "secret", "token", "credential", "login", "sign in",
];

impl Decider for LocalDecider {
    fn name(&self) -> &str {
        "local"
    }

    fn decide(&self, q: &DecideQuestion) -> DecideAnswer {
        match q {
            DecideQuestion::IsTaskDone { summary, last_error, .. } => {
                if let Some(err) = last_error {
                    DecideAnswer {
                        verdict: false,
                        confidence: 0.9,
                        reason: format!("last action failed ({err})"),
                        backend: "local".into(),
                    }
                } else {
                    DecideAnswer {
                        verdict: !summary.trim().is_empty(),
                        confidence: 0.8,
                        reason: "planner signaled done with no pending errors".into(),
                        backend: "local".into(),
                    }
                }
            }
            DecideQuestion::IsActionRisky { dsl, target_name } => {
                let hay = format!("{} {}", dsl, target_name.as_deref().unwrap_or("")).to_ascii_lowercase();
                if let Some(hit) = RISKY_VERBS.iter().find(|&&w| hay.contains(w)) {
                    DecideAnswer {
                        verdict: true,
                        confidence: 0.95,
                        reason: format!("matched sensitive keyword '{hit}'"),
                        backend: "local".into(),
                    }
                } else {
                    DecideAnswer {
                        verdict: false,
                        confidence: 0.75,
                        reason: "no sensitive keyword matched".into(),
                        backend: "local".into(),
                    }
                }
            }
            DecideQuestion::IsPlanStale { error_code, .. } => {
                let stale = matches!(
                    error_code.as_str(),
                    "stale_target" | "roi_unchanged_abort" | "off_target_window" | "no_target_app"
                );
                DecideAnswer {
                    verdict: stale,
                    confidence: 0.95,
                    reason: if stale {
                        format!("error '{error_code}' invalidates remaining queued lines")
                    } else {
                        format!("error '{error_code}' does not indicate UI drift")
                    },
                    backend: "local".into(),
                }
            }
            DecideQuestion::IsSpeechForMe { transcript } => {
                let t = transcript.trim();
                let words = t.split_whitespace().count();
                let addressed = !t.is_empty() && (words >= 2 || t.chars().count() >= 2);
                DecideAnswer {
                    verdict: addressed,
                    confidence: if addressed { 0.7 } else { 0.9 },
                    reason: if addressed { "non-empty utterance".into() } else { "empty or single-char noise".into() },
                    backend: "local".into(),
                }
            }
        }
    }
}

/// Structured-JSON decider backed by any `Provider::complete_json`.
/// Fail-safe rule: for risk judgments, `LocalDecider` acts as an unbreakable floor (remote model
/// can never clear a locally flagged risk), and malformed/empty replies fail closed (`risky=true`).
pub struct StructuredDecider {
    provider: Box<dyn Provider>,
    name: String,
}

impl StructuredDecider {
    pub fn new(provider: Box<dyn Provider>) -> Self {
        let name = format!("structured:{}", provider.spec());
        Self { provider, name }
    }

    fn prompt_for(q: &DecideQuestion) -> (&'static str, String) {
        let system = "You are a strict binary decision classifier. Reply ONLY with a single JSON object: {\"answer\": true|false, \"confidence\": 0.0-1.0, \"reason\": \"short reason\"}. No markdown, no extra text.";
        let user = match q {
            DecideQuestion::IsTaskDone { task, summary, commands_run, last_error } => format!(
                "Question: Is the user's task complete?\nTask: {task}\nPlanner summary: {summary}\nCommands executed: {commands_run}\nLast error: {}",
                last_error.as_deref().unwrap_or("none")
            ),
            DecideQuestion::IsActionRisky { dsl, target_name } => format!(
                "Question: Could this desktop action send a message/email, delete data, make a payment, enter credentials, or cause an irreversible side effect?\nCommand: {dsl}\nTarget control: {}",
                target_name.as_deref().unwrap_or("unknown")
            ),
            DecideQuestion::IsPlanStale { task, error_code, detail } => format!(
                "Question: Is the current action plan stale and in need of fresh screen observation?\nTask: {task}\nError: {error_code} ({detail})"
            ),
            DecideQuestion::IsSpeechForMe { transcript } => format!(
                "Question: Is this spoken transcript a command or question directed at the desktop assistant?\nTranscript: {transcript}"
            ),
        };
        (system, user)
    }
}

impl Decider for StructuredDecider {
    fn name(&self) -> &str {
        &self.name
    }

    fn decide(&self, q: &DecideQuestion) -> DecideAnswer {
        // Local heuristic floor for risk checks: remote decider can escalate, never downgrade.
        if matches!(q, DecideQuestion::IsActionRisky { .. }) {
            let floor = LocalDecider.decide(q);
            if floor.verdict {
                return DecideAnswer {
                    verdict: true,
                    confidence: floor.confidence,
                    reason: format!("local floor: {}", floor.reason),
                    backend: self.name.clone(),
                };
            }
        }

        let (system, user) = Self::prompt_for(q);
        match self.provider.complete_json(system, &user, None).and_then(|raw| parse_decider_json(&raw)) {
            Ok((verdict, confidence, reason)) => DecideAnswer {
                verdict,
                confidence,
                reason,
                backend: self.name.clone(),
            },
            Err(e) => {
                // Fail-closed for risk & staleness; conservative false for done/speech.
                let fallback = matches!(q, DecideQuestion::IsActionRisky { .. } | DecideQuestion::IsPlanStale { .. });
                DecideAnswer {
                    verdict: fallback,
                    confidence: 0.0,
                    reason: format!("decider fallback ({}): {}", if fallback { "fail-closed" } else { "safe-false" }, e),
                    backend: self.name.clone(),
                }
            }
        }
    }
}

/// Extract `{"answer": bool, "confidence": f32, "reason": str}` from raw or markdown-fenced JSON.
pub fn parse_decider_json(raw: &str) -> Result<(bool, f32, String), BrainError> {
    let trimmed = raw.trim();
    let json_slice = if let (Some(start), Some(end)) = (trimmed.find('{'), trimmed.rfind('}')) {
        if start <= end { &trimmed[start..=end] } else { trimmed }
    } else {
        trimmed
    };
    let val: Value = serde_json::from_str(json_slice)
        .map_err(|e| BrainError::new(format!("malformed decider JSON: {e}")))?;
    let answer = val
        .get("answer")
        .or_else(|| val.get("verdict"))
        .and_then(|v| v.as_bool())
        .ok_or_else(|| BrainError::new("decider JSON missing boolean 'answer' field"))?;
    let confidence = val
        .get("confidence")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.5)
        .clamp(0.0, 1.0) as f32;
    let reason = val
        .get("reason")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .chars()
        .take(200)
        .collect();
    Ok((answer, confidence, reason))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::FakeProvider;

    #[test]
    fn local_decider_flags_risky_and_stale() {
        let r = LocalDecider.decide(&DecideQuestion::IsActionRisky {
            dsl: "press #6".into(),
            target_name: Some("Send message".into()),
        });
        assert!(r.verdict);

        let safe = LocalDecider.decide(&DecideQuestion::IsActionRisky {
            dsl: "scroll 100 100 0 -200".into(),
            target_name: None,
        });
        assert!(!safe.verdict);

        let stale = LocalDecider.decide(&DecideQuestion::IsPlanStale {
            task: "save".into(),
            error_code: "roi_unchanged_abort".into(),
            detail: "no change".into(),
        });
        assert!(stale.verdict);
    }

    #[test]
    fn structured_decider_never_weakens_local_risk_floor_and_fails_closed() {
        // First check ("Delete file") is caught by the local floor without even calling the
        // remote model; second check ("Mysterious") receives malformed JSON and fails closed.
        let fake = FakeProvider::scripted(vec![]).with_json_replies(vec!["not valid json at all".into()]);
        let dec = StructuredDecider::new(Box::new(fake));

        let floored = dec.decide(&DecideQuestion::IsActionRisky {
            dsl: "press #7".into(),
            target_name: Some("Delete file".into()),
        });
        assert!(floored.verdict);
        assert!(floored.reason.contains("local floor"));

        let bad = dec.decide(&DecideQuestion::IsActionRisky {
            dsl: "press #9".into(),
            target_name: Some("Mysterious".into()),
        });
        assert!(bad.verdict);
        assert!(bad.reason.contains("fail-closed"));
    }
}
