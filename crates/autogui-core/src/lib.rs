//! Platform-independent AutoGUI core: session state machine, safety gate orchestration,
//! approvals, ROI verification, workflows, overlays, hybrid point localization, six-clocks
//! profiling and the deterministic FakeBackend.

pub mod approval;
pub mod backend;
pub mod clocks;
pub mod fake;
pub mod overlay;
pub mod point;
pub mod roi;
pub mod session;
pub mod workflow;

pub use approval::{ApprovalHub, PendingConfirm};
pub use backend::{
    Alert, AxNode, BackendError, BoundTarget, CaptureTarget, CapturedFrame, DriveAction, OcrLine, OsBackend, RoiImage,
    WindowInfo, WindowPlacement,
};
pub use clocks::{load_clock_reports, resolve_clock_file, summarize_clocks, ClockRecorder, ClockSummary, StageStats};
pub use fake::{FakeBackend, FakeElement, FakeState};
pub use overlay::{AnnotateOutcome, NumberBadge, OverlayItem};
pub use point::{base64_encode, PointCandidate, PointResult, PointStrategy, VlmConfig};
pub use session::{
    ActLine, ActOutcome, ActivityEntry, ObserveFrame, ObserveResult, Session, SessionConfig, StopOutcome,
};
pub use workflow::{
    StepKind, Workflow, WorkflowRunOutcome, WorkflowStep, WorkflowStepResult, MAX_WORKFLOW_STEPS,
};
