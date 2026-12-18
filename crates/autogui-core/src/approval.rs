//! Human approval broker.
//!
//! Rule (No Timeout Consent): an unanswered request expires as `Expired` (never approved).
//! Any connected approval channel (CLI loopback console in M1, Tauri window in M2) replies
//! with an explicit `AllowOnce` for the specific `confirm_id`.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use autogui_protocol::{AppRule, ConfirmRequest, Decision};

struct Entry {
    request: ConfirmRequest,
    deadline: Instant,
    preview_jpeg: Option<Vec<u8>>,
    suggested_rule: Option<AppRule>,
}

/// A pending confirmation as seen by approval UIs (includes preview crop, remaining time,
/// and an optional safe one-click "remember for this app" rule suggestion).
#[derive(Debug, Clone)]
pub struct PendingConfirm {
    pub request: ConfirmRequest,
    pub preview_jpeg: Option<Vec<u8>>,
    pub remaining_ms: u64,
    pub suggested_rule: Option<AppRule>,
}

struct HubState {
    pending: HashMap<String, Entry>,
    replies: HashMap<String, Decision>,
}

pub struct ApprovalHub {
    state: Mutex<HubState>,
    cv: Condvar,
}

impl ApprovalHub {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(HubState { pending: HashMap::new(), replies: HashMap::new() }),
            cv: Condvar::new(),
        })
    }

    /// Block until a human replies or the request expires. Expiry always yields `Expired`.
    pub fn request(&self, request: ConfirmRequest) -> Decision {
        self.request_with_preview(request, None)
    }

    /// Like [`request`], optionally carrying a JPEG preview crop for the human approval window.
    pub fn request_with_preview(&self, request: ConfirmRequest, preview_jpeg: Option<Vec<u8>>) -> Decision {
        self.request_with_context(request, preview_jpeg, None)
    }

    /// Like [`request_with_preview`], also carrying an optional safe `suggested_rule` for the
    /// approval popup's "Always allow in this app" button (only populated for safe categories).
    pub fn request_with_context(
        &self,
        request: ConfirmRequest,
        preview_jpeg: Option<Vec<u8>>,
        suggested_rule: Option<AppRule>,
    ) -> Decision {
        let confirm_id = request.confirm_id.clone();
        let timeout = Duration::from_millis(request.expires_ms as u64);
        let deadline = Instant::now() + timeout;
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(d) = st.replies.remove(&confirm_id) {
                return d;
            }
            st.pending.insert(
                confirm_id.clone(),
                Entry { request, deadline, preview_jpeg, suggested_rule },
            );
            self.cv.notify_all();
            loop {
                if let Some(d) = st.replies.remove(&confirm_id) {
                    st.pending.remove(&confirm_id);
                    return d;
                }
                let now = Instant::now();
                if now >= deadline {
                    st.pending.remove(&confirm_id);
                    return Decision::Expired;
                }
                let (guard, _) = self
                    .cv
                    .wait_timeout(st, deadline.saturating_duration_since(now))
                    .unwrap_or_else(|e| e.into_inner());
                st = guard;
            }
        }
    }

    /// Reply to a pending request. Returns `false` if the id is unknown or already expired.
    pub fn reply(&self, confirm_id: &str, decision: Decision) -> bool {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match st.pending.get(confirm_id) {
            Some(entry) if Instant::now() < entry.deadline => {
                st.pending.remove(confirm_id);
                st.replies.insert(confirm_id.to_string(), decision);
                self.cv.notify_all();
                true
            }
            _ => false,
        }
    }

    /// Cancel every pending request (used by stop / disconnect). Returns how many were cancelled.
    pub fn cancel_all(&self, decision: Decision) -> usize {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let ids: Vec<String> = st.pending.keys().cloned().collect();
        for id in &ids {
            st.pending.remove(id);
            st.replies.insert(id.clone(), decision);
        }
        self.cv.notify_all();
        ids.len()
    }

    /// Pending requests with preview crops and remaining time, soonest deadline first.
    pub fn pending_full(&self) -> Vec<PendingConfirm> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let expired: Vec<String> = st
            .pending
            .iter()
            .filter(|(_, e)| now >= e.deadline)
            .map(|(id, _)| id.clone())
            .collect();
        for id in expired {
            st.pending.remove(&id);
        }
        let mut list: Vec<&Entry> = st.pending.values().collect();
        list.sort_by_key(|e| e.deadline);
        list.into_iter()
            .map(|e| PendingConfirm {
                request: e.request.clone(),
                preview_jpeg: e.preview_jpeg.clone(),
                remaining_ms: e.deadline.saturating_duration_since(now).as_millis() as u64,
                suggested_rule: e.suggested_rule.clone(),
            })
            .collect()
    }

    /// Requests that are still pending (not yet expired).
    pub fn pending(&self) -> Vec<ConfirmRequest> {
        self.pending_full().into_iter().map(|p| p.request).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use autogui_protocol::RiskCategory;
    use std::thread;

    fn req(id: &str, expires_ms: u32) -> ConfirmRequest {
        ConfirmRequest {
            confirm_id: id.into(),
            cmd_id: "c1".into(),
            summary: "press #1".into(),
            risk_category: RiskCategory::NumberedClick,
            target_app: None,
            target_rect: None,
            preview_media_seq: None,
            expires_ms,
        }
    }

    #[test]
    fn explicit_allow_once_is_returned() {
        let hub = ApprovalHub::new();
        let h2 = hub.clone();
        let handle = thread::spawn(move || h2.request(req("c-allow", 5000)));
        // Wait until the request is visible as pending.
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let pending = hub.pending();
            if pending.len() == 1 {
                assert_eq!(pending[0].confirm_id, "c-allow");
                assert!(hub.reply("c-allow", Decision::AllowOnce));
                break;
            }
            assert!(Instant::now() < deadline, "request never became pending");
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(handle.join().unwrap(), Decision::AllowOnce);
    }

    #[test]
    fn timeout_never_approves() {
        let hub = ApprovalHub::new();
        let start = Instant::now();
        let decision = hub.request(req("c-timeout", 60));
        assert_eq!(decision, Decision::Expired);
        assert!(start.elapsed() >= Duration::from_millis(50));
        assert!(hub.pending().is_empty());
    }

    #[test]
    fn cancel_all_cancels_pending() {
        let hub = ApprovalHub::new();
        let h2 = hub.clone();
        let handle = thread::spawn(move || h2.request(req("c-cancel", 5000)));
        let deadline = Instant::now() + Duration::from_secs(2);
        while hub.pending().is_empty() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(hub.cancel_all(Decision::Cancel), 1);
        assert_eq!(handle.join().unwrap(), Decision::Cancel);
        // Replying after completion fails.
        assert!(!hub.reply("c-cancel", Decision::AllowOnce));
    }
}
