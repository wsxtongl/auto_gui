//! AutoGUI Brain (M3 Part 1):
//! - Zero-SDK thin HTTP/SSE/NDJSON model adapters (`openai`, `anthropic`, `gemini`, `openrouter`,
//!   `deepseek`, `ollama`, `lmstudio`, `openai-compatible`, `fake`)
//! - Streaming line-by-line Planner (`BrainRunner`) that executes each command line as soon as it
//!   finishes streaming through `Session` + Safety Gate and aborts HTTP streams early on stop/drift
//! - Fast independent Decider (`LocalDecider` + `StructuredDecider` with local fail-closed floor)

pub mod decider;
pub mod planner;
pub mod provider;
pub mod spec;
pub mod sse;

pub use decider::{create_decider, DecideAnswer, DecideQuestion, Decider, LocalDecider, StructuredDecider};
pub use planner::{BrainRunner, ExecutedStep, RunConfig, RunOutcome};
pub use provider::{
    config_from_spec, create_provider, probe_fast_brain, BrainError, FakeProvider, FastBrainProbe, PlanRequest,
    Provider, StreamStats,
};
pub use spec::{
    is_loopback_url, provider_env_status, scrub_secrets, validate_base_url, DeciderSpec, ProviderConfig, ProviderSpec,
    Vendor,
};
pub use sse::{LineAssembler, NdjsonReader, PlanEvent, SseEvent, SseReader};
