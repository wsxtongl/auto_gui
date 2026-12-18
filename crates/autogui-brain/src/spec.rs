//! Provider and decider `vendor:model` specification parsing, URL validation and secret scrubbing.

use std::collections::BTreeMap;
use std::fmt;

use autogui_protocol::{FastBrainConfig, FastBrainFormat, ThinkingEffort, ThinkingMode};
use url::Url;

/// Supported thin HTTP/SSE provider vendors (no heavy vendor SDKs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Vendor {
    OpenAi,
    Anthropic,
    Gemini,
    OpenRouter,
    DeepSeek,
    OpenCodeGo,
    Ollama,
    LmStudio,
    OpenAiCompatible,
    Fake,
}

impl Vendor {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "openai" => Some(Self::OpenAi),
            "anthropic" => Some(Self::Anthropic),
            "gemini" | "google" => Some(Self::Gemini),
            "openrouter" => Some(Self::OpenRouter),
            "deepseek" => Some(Self::DeepSeek),
            "opencode-go" | "opencode_go" | "opencode" => Some(Self::OpenCodeGo),
            "ollama" => Some(Self::Ollama),
            "lmstudio" => Some(Self::LmStudio),
            "openai-compatible" | "custom" => Some(Self::OpenAiCompatible),
            "fake" => Some(Self::Fake),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
            Self::OpenRouter => "openrouter",
            Self::DeepSeek => "deepseek",
            Self::OpenCodeGo => "opencode-go",
            Self::Ollama => "ollama",
            Self::LmStudio => "lmstudio",
            Self::OpenAiCompatible => "openai-compatible",
            Self::Fake => "fake",
        }
    }

    pub fn default_key_env(&self) -> Option<&'static str> {
        match self {
            Self::OpenAi => Some("OPENAI_API_KEY"),
            Self::Anthropic => Some("ANTHROPIC_API_KEY"),
            Self::Gemini => Some("GEMINI_API_KEY"),
            Self::OpenRouter => Some("OPENROUTER_API_KEY"),
            Self::DeepSeek => Some("DEEPSEEK_API_KEY"),
            Self::OpenCodeGo => Some("OPENCODE_API_KEY"),
            Self::OpenAiCompatible => Some("AUTOGUI_CUSTOM_API_KEY"),
            Self::Ollama | Self::LmStudio | Self::Fake => None,
        }
    }

    pub fn default_base_url(&self) -> Option<&'static str> {
        match self {
            Self::OpenAi => Some("https://api.openai.com/v1"),
            Self::Anthropic => Some("https://api.anthropic.com/v1"),
            Self::Gemini => Some("https://generativelanguage.googleapis.com/v1beta"),
            Self::OpenRouter => Some("https://openrouter.ai/api/v1"),
            Self::DeepSeek => Some("https://api.deepseek.com/v1"),
            Self::OpenCodeGo => Some("https://opencode.ai/zen/go/v1"),
            Self::Ollama => Some("http://127.0.0.1:11434"),
            Self::LmStudio => Some("http://127.0.0.1:1234/v1"),
            Self::OpenAiCompatible | Self::Fake => None,
        }
    }

    /// True for vendors expected to run on loopback by default.
    pub fn is_local_only_by_default(&self) -> bool {
        matches!(self, Self::Ollama | Self::LmStudio)
    }

    /// True when the vendor requires an API key unless running against a local test mock.
    pub fn requires_api_key(&self) -> bool {
        matches!(
            self,
            Self::OpenAi | Self::Anthropic | Self::Gemini | Self::OpenRouter | Self::DeepSeek | Self::OpenCodeGo
        )
    }
}

/// Parsed `vendor:model` specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderSpec {
    pub vendor: Vendor,
    pub model: String,
}

impl ProviderSpec {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        let Some((vendor_str, model_str)) = trimmed.split_once(':') else {
            return Err(format!(
                "invalid provider spec '{trimmed}': expected 'vendor:model' (e.g. fake:demo, openai:gpt-4.1-mini, ollama:qwen3-vl:2b-instruct)"
            ));
        };
        let vendor = Vendor::parse(vendor_str).ok_or_else(|| {
            format!(
                "unknown provider vendor '{vendor_str}' (expected openai|anthropic|gemini|openrouter|deepseek|opencode-go|ollama|lmstudio|openai-compatible|fake)"
            )
        })?;
        let model = model_str.trim().to_string();
        if model.is_empty() {
            return Err(format!("provider spec '{trimmed}' is missing a model name"));
        }
        if model.chars().any(|c| c.is_control()) {
            return Err("model name contains disallowed control characters".into());
        }
        Ok(Self { vendor, model })
    }
}

impl fmt::Display for ProviderSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.vendor.as_str(), self.model)
    }
}

/// Decider backend specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeciderSpec {
    /// Offline deterministic heuristic (no key, no network).
    Local,
    /// Query any configured provider for strict typed JSON answers.
    Structured(ProviderSpec),
}

impl DeciderSpec {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("local") || trimmed.is_empty() {
            return Ok(Self::Local);
        }
        if let Some(rest) = trimmed.strip_prefix("structured:") {
            return Ok(Self::Structured(ProviderSpec::parse(rest)?));
        }
        Ok(Self::Structured(ProviderSpec::parse(trimmed)?))
    }
}

impl fmt::Display for DeciderSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Local => write!(f, "local"),
            Self::Structured(p) => write!(f, "structured:{p}"),
        }
    }
}

/// Resolved runtime configuration for constructing a provider adapter.
#[derive(Debug, Clone)]
pub struct ProviderConfig {
    pub spec: ProviderSpec,
    /// Optional explicit base URL override (also used for `openai-compatible:`).
    pub base_url: Option<String>,
    /// Optional explicit API key override (read from env at call time when `None`).
    pub api_key: Option<String>,
    /// Optional custom env var name for the API key.
    pub key_env: Option<String>,
    /// Request timeout in milliseconds (applies to connect + full response).
    pub timeout_ms: u64,
    /// Allow non-loopback HTTP only when explicitly set (never enabled by default).
    pub allow_remote_local: bool,
    /// Thinking / reasoning toggle (`off`, `on`, or `auto`).
    pub thinking: ThinkingMode,
    /// Optional thinking / reasoning effort (`auto`, `low`, `medium`, `high`, `max`).
    pub thinking_effort: ThinkingEffort,
    /// Optional thinking token budget when `thinking == ThinkingMode::On`.
    pub thinking_budget: Option<u32>,
    /// Optional stable session ID (sent as `x-opencode-session` for OpenCode Go).
    pub session_id: Option<String>,
    /// Extra HTTP headers to attach to upstream requests (e.g. custom User-Agent or gateway headers).
    pub extra_headers: BTreeMap<String, String>,
}

impl ProviderConfig {
    pub fn new(spec: ProviderSpec) -> Self {
        Self {
            spec,
            base_url: None,
            api_key: None,
            key_env: None,
            timeout_ms: 45_000,
            allow_remote_local: false,
            thinking: ThinkingMode::Auto,
            thinking_effort: ThinkingEffort::Auto,
            thinking_budget: None,
            session_id: None,
            extra_headers: BTreeMap::new(),
        }
    }

    /// Build a `ProviderConfig` from a local `FastBrainConfig` (optionally overriding `thinking` / `thinking_effort`).
    pub fn from_fast_brain(
        cfg: &FastBrainConfig,
        thinking_override: Option<ThinkingMode>,
        effort_override: Option<ThinkingEffort>,
    ) -> Result<Self, String> {
        let clean = cfg.clone().normalized();
        if clean.model.is_empty() {
            return Err("fast brain model name is empty".into());
        }
        let vendor = match clean.format {
            FastBrainFormat::Openai => Vendor::OpenAi,
            FastBrainFormat::OpencodeGo => Vendor::OpenCodeGo,
            FastBrainFormat::Deepseek => Vendor::DeepSeek,
        };
        let mut out = Self::new(ProviderSpec { vendor, model: clean.model });
        if !clean.base_url.is_empty() {
            out.base_url = Some(clean.base_url);
        }
        if !clean.api_key.is_empty() {
            out.api_key = Some(clean.api_key);
        }
        if !clean.key_env.is_empty() {
            out.key_env = Some(clean.key_env);
        }
        out.thinking = thinking_override.unwrap_or(clean.thinking);
        out.thinking_effort = effort_override.unwrap_or(clean.thinking_effort);
        out.thinking_budget = clean.thinking_budget;
        out.extra_headers = clean.extra_headers;
        Ok(out)
    }

    pub fn resolve_base_url(&self) -> Result<String, String> {
        let env_override = match self.spec.vendor {
            Vendor::OpenAi => std::env::var("AUTOGUI_OPENAI_BASE_URL").ok(),
            Vendor::Anthropic => std::env::var("AUTOGUI_ANTHROPIC_BASE_URL").ok(),
            Vendor::Gemini => std::env::var("AUTOGUI_GEMINI_BASE_URL").ok(),
            Vendor::OpenRouter => std::env::var("AUTOGUI_OPENROUTER_BASE_URL").ok(),
            Vendor::DeepSeek => std::env::var("AUTOGUI_DEEPSEEK_BASE_URL").ok(),
            Vendor::OpenCodeGo => std::env::var("AUTOGUI_OPENCODE_GO_BASE_URL").ok(),
            Vendor::Ollama => std::env::var("AUTOGUI_OLLAMA_URL").ok(),
            Vendor::LmStudio => std::env::var("AUTOGUI_LMSTUDIO_URL").ok(),
            Vendor::OpenAiCompatible => std::env::var("AUTOGUI_CUSTOM_BASE_URL").ok(),
            Vendor::Fake => return Ok(String::new()),
        }
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

        let raw = self
            .base_url
            .clone()
            .or(env_override)
            .or_else(|| self.spec.vendor.default_base_url().map(String::from))
            .ok_or_else(|| {
                format!(
                    "provider '{}' requires a base URL (pass --base-url or set AUTOGUI_CUSTOM_BASE_URL)",
                    self.spec
                )
            })?;

        let require_loopback = self.spec.vendor.is_local_only_by_default() && !self.allow_remote_local;
        validate_base_url(&raw, require_loopback)
    }

    pub fn resolve_api_key(&self, base_url: &str) -> Result<Option<String>, String> {
        if self.spec.vendor == Vendor::Fake {
            return Ok(None);
        }
        if let Some(k) = &self.api_key {
            let trimmed = k.trim();
            if !trimmed.is_empty() {
                return Ok(Some(trimmed.to_string()));
            }
        }
        let env_name = self.key_env.as_deref().or_else(|| self.spec.vendor.default_key_env());
        if let Some(name) = env_name {
            if let Ok(val) = std::env::var(name) {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    return Ok(Some(trimmed.to_string()));
                }
            }
        }
        if self.spec.vendor == Vendor::OpenCodeGo && self.key_env.is_none() {
            if let Ok(val) = std::env::var("OPENCODE_ZEN_API_KEY") {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    return Ok(Some(trimmed.to_string()));
                }
            }
        }
        if self.spec.vendor.requires_api_key() && !is_loopback_url(base_url) {
            let name = env_name.unwrap_or("API_KEY");
            return Err(format!("missing API key for {} (set environment variable {name})", self.spec));
        }
        Ok(None)
    }
}

/// Returns true if `url` parses cleanly and targets a literal loopback host.
pub fn is_loopback_url(raw: &str) -> bool {
    let Ok(parsed) = Url::parse(raw) else { return false };
    matches!(parsed.host_str(), Some("127.0.0.1") | Some("localhost") | Some("::1") | Some("[::1]"))
}

/// Strict base URL validator matching AutoGUI/Opensky/Freefall security rules:
/// - only `http` or `https`;
/// - no embedded credentials (`user:pass@`), no query string, no fragment;
/// - remote hosts MUST use `https` (cleartext `http` is only allowed on loopback);
/// - local-only vendors (`ollama`, `lmstudio`) MUST target loopback unless opted out.
pub fn validate_base_url(raw: &str, require_loopback: bool) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let parsed = Url::parse(trimmed).map_err(|e| format!("invalid base URL '{trimmed}': {e}"))?;
    let scheme = parsed.scheme();
    if scheme != "http" && scheme != "https" {
        return Err(format!("base URL scheme '{scheme}' is not allowed (use https or loopback http)"));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("base URL must not contain embedded credentials".into());
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("base URL must not contain a query string or fragment".into());
    }
    let host = parsed.host_str().ok_or_else(|| "base URL is missing a host".to_string())?;
    let loopback = matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]");
    if require_loopback && !loopback {
        return Err(format!("local provider requires a loopback host (127.0.0.1, localhost or ::1), got '{host}'"));
    }
    if scheme == "http" && !loopback {
        return Err(format!("cleartext http:// is refused for non-loopback host '{host}'; use https://"));
    }
    Ok(trimmed.to_string())
}

/// Scrub secret tokens from any error text before surfacing or logging it.
pub fn scrub_secrets(text: &str, secrets: &[&str]) -> String {
    let mut out = text.to_string();
    for s in secrets {
        let trimmed = s.trim();
        if trimmed.len() >= 4 {
            out = out.replace(trimmed, "[REDACTED]");
        }
    }
    out
}

/// Report which provider env vars are configured (names & boolean only — NEVER values).
pub fn provider_env_status() -> Vec<(&'static str, &'static str, bool)> {
    const CHECKS: &[(&str, &str)] = &[
        ("openai", "OPENAI_API_KEY"),
        ("anthropic", "ANTHROPIC_API_KEY"),
        ("gemini", "GEMINI_API_KEY"),
        ("openrouter", "OPENROUTER_API_KEY"),
        ("deepseek", "DEEPSEEK_API_KEY"),
        ("opencode-go", "OPENCODE_API_KEY"),
        ("openai-compatible", "AUTOGUI_CUSTOM_API_KEY"),
    ];
    CHECKS
        .iter()
        .map(|&(vendor, var)| {
            let set = std::env::var(var).map(|v| !v.trim().is_empty()).unwrap_or(false);
            (vendor, var, set)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_provider_and_decider_specs() {
        let p = ProviderSpec::parse("ollama:qwen3-vl:2b-instruct").unwrap();
        assert_eq!(p.vendor, Vendor::Ollama);
        assert_eq!(p.model, "qwen3-vl:2b-instruct");
        assert_eq!(p.to_string(), "ollama:qwen3-vl:2b-instruct");

        let p2 = ProviderSpec::parse("openrouter:anthropic/claude-haiku-5.5").unwrap();
        assert_eq!(p2.vendor, Vendor::OpenRouter);
        assert_eq!(p2.model, "anthropic/claude-haiku-5.5");

        assert!(ProviderSpec::parse("openai:").is_err());
        assert!(ProviderSpec::parse("no-colon").is_err());
        assert!(ProviderSpec::parse("unknown:m").is_err());

        assert_eq!(DeciderSpec::parse("local").unwrap(), DeciderSpec::Local);
        assert_eq!(
            DeciderSpec::parse("structured:deepseek:deepseek-chat").unwrap(),
            DeciderSpec::Structured(ProviderSpec { vendor: Vendor::DeepSeek, model: "deepseek-chat".into() })
        );
    }

    #[test]
    fn base_url_validation_enforces_security_boundaries() {
        assert_eq!(validate_base_url("https://api.openai.com/v1/", false).unwrap(), "https://api.openai.com/v1");
        assert_eq!(validate_base_url("http://127.0.0.1:11434/", true).unwrap(), "http://127.0.0.1:11434");
        assert!(validate_base_url("http://api.openai.com/v1", false).is_err());
        assert!(validate_base_url("https://user:pass@api.openai.com/v1", false).is_err());
        assert!(validate_base_url("https://api.openai.com/v1?key=abc", false).is_err());
        assert!(validate_base_url("https://api.openai.com/v1#frag", false).is_err());
        assert!(validate_base_url("https://remote.example.com", true).is_err());
    }

    #[test]
    fn secret_scrubbing_redacts_keys() {
        let raw = "upstream error: invalid key sk-secret-123456 in header";
        assert_eq!(scrub_secrets(raw, &["sk-secret-123456"]), "upstream error: invalid key [REDACTED] in header");
    }
}
