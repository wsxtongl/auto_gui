//! Overlay annotations (guide boxes, arrows, labels, cards) and numbered badge state.
//! Nothing here injects OS input; the companion shell renders it on a click-through window.

use autogui_protocol::{ErrorCode, Rect};
use serde::{Deserialize, Serialize};

use crate::backend::BackendError;

pub const MAX_OVERLAY_ITEMS: usize = 64;
pub const MAX_NUMBERED_BADGES: usize = 48;
pub const DEFAULT_NUMBERED_TTL_MS: u64 = 20_000;

/// A numbered badge rendered on the overlay for an interactive accessibility control.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NumberBadge {
    pub number: u32,
    pub ref_id: u32,
    pub rect: Rect,
    pub role: String,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayItem {
    pub draw_id: String,
    pub op: String,
    pub rect: Option<Rect>,
    pub text: Option<String>,
    pub color: Option<String>,
    pub keep: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AnnotateOutcome {
    /// The created/updated item for drawing ops; `None` for erase/clear.
    pub item: Option<OverlayItem>,
    /// Number of items added/replaced/removed/cleared.
    pub affected: usize,
    pub active_count: usize,
}

#[derive(Debug, Default)]
pub struct OverlayState {
    items: Vec<OverlayItem>,
    seq: u64,
}

fn bad(message: impl Into<String>) -> BackendError {
    BackendError::new(ErrorCode::BadCommand, message)
}

pub fn valid_draw_id(s: &str) -> bool {
    (1..=24).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Colors are restricted to hex literals so they can never carry CSS/script payloads.
pub fn valid_color(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.first() == Some(&b'#')
        && matches!(bytes.len(), 4 | 5 | 7 | 9)
        && bytes[1..].iter().all(|b| b.is_ascii_hexdigit())
}

impl OverlayState {
    #[allow(clippy::too_many_arguments)]
    pub fn apply(
        &mut self,
        op: &str,
        draw_id: Option<&str>,
        rect: Option<Rect>,
        text: Option<&str>,
        color: Option<&str>,
        keep: bool,
    ) -> Result<AnnotateOutcome, BackendError> {
        let op = op.trim().to_ascii_lowercase();
        match op.as_str() {
            "erase" => {
                let Some(id) = draw_id else {
                    return Err(bad("erase requires draw_id"));
                };
                if !valid_draw_id(id) {
                    return Err(bad("draw_id must match [A-Za-z0-9_-]{1,24}"));
                }
                let before = self.items.len();
                self.items.retain(|i| i.draw_id != id);
                let removed = before - self.items.len();
                Ok(AnnotateOutcome { item: None, affected: removed, active_count: self.items.len() })
            }
            "clear" => {
                let before = self.items.len();
                self.items.retain(|i| i.keep);
                Ok(AnnotateOutcome { item: None, affected: before - self.items.len(), active_count: self.items.len() })
            }
            "box" | "circle" | "arrow" | "step" | "label" | "card" => {
                let Some(rect) = rect else {
                    return Err(bad(format!("{op} requires rect [x, y, width, height]")));
                };
                if rect.x < 0
                    || rect.y < 0
                    || rect.width <= 0
                    || rect.height <= 0
                    || rect.x > 65_535
                    || rect.y > 65_535
                    || rect.width > 65_535
                    || rect.height > 65_535
                {
                    return Err(bad("rect out of range: require x,y >= 0 and width,height > 0"));
                }
                if let Some(t) = text {
                    if t.chars().count() > 1000 {
                        return Err(bad("text exceeds 1000 characters"));
                    }
                    if t.chars().any(|c| c.is_control() && c != '\n') {
                        return Err(bad("text contains a disallowed control character"));
                    }
                }
                if let Some(c) = color {
                    if !c.is_empty() && !valid_color(c) {
                        return Err(bad("color must be a hex literal (#rgb, #rgba, #rrggbb or #rrggbbaa)"));
                    }
                }
                let id = match draw_id {
                    Some(id) => {
                        if !valid_draw_id(id) {
                            return Err(bad("draw_id must match [A-Za-z0-9_-]{1,24}"));
                        }
                        id.to_string()
                    }
                    None => {
                        self.seq += 1;
                        format!("d{}", self.seq)
                    }
                };
                let item = OverlayItem {
                    draw_id: id.clone(),
                    op,
                    rect: Some(rect),
                    text: text.map(str::to_string),
                    color: color.map(str::to_string),
                    keep,
                };
                if let Some(existing) = self.items.iter_mut().find(|i| i.draw_id == id) {
                    *existing = item.clone();
                } else {
                    if self.items.len() >= MAX_OVERLAY_ITEMS {
                        return Err(bad(format!("too many overlay drawings (max {MAX_OVERLAY_ITEMS})")));
                    }
                    self.items.push(item.clone());
                }
                Ok(AnnotateOutcome { item: Some(item), affected: 1, active_count: self.items.len() })
            }
            other => Err(bad(format!("unknown overlay op '{other}'"))),
        }
    }

    pub fn items(&self) -> Vec<OverlayItem> {
        self.items.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn box_create_replace_erase_clear_keep() {
        let mut st = OverlayState::default();
        let out = st.apply("box", Some("b1"), Some(Rect::new(10, 20, 100, 40)), Some("target"), Some("#ff0000"), false).unwrap();
        assert_eq!(out.item.as_ref().unwrap().draw_id, "b1");
        assert_eq!(out.active_count, 1);
        // Same draw_id replaces instead of duplicating.
        let out = st.apply("arrow", Some("b1"), Some(Rect::new(0, 0, 50, 50)), None, None, false).unwrap();
        assert_eq!(out.active_count, 1);
        assert_eq!(out.item.unwrap().op, "arrow");
        // Auto ids + keep semantics.
        let out = st.apply("label", None, Some(Rect::new(0, 0, 10, 10)), Some("hello"), None, true).unwrap();
        let auto_id = out.item.unwrap().draw_id;
        assert!(valid_draw_id(&auto_id));
        st.apply("step", Some("s2"), Some(Rect::new(5, 5, 20, 20)), Some("1"), None, false).unwrap();
        let clear = st.apply("clear", None, None, None, None, false).unwrap();
        assert_eq!(clear.affected, 2, "non-keep items are cleared, keep item stays");
        let ids: Vec<String> = st.items().into_iter().map(|i| i.draw_id).collect();
        assert!(ids.contains(&auto_id));
        assert!(!ids.contains(&"b1".to_string()));
        let erased = st.apply("erase", Some(&auto_id), None, None, None, false).unwrap();
        assert_eq!(erased.affected, 1);
        assert_eq!(erased.item, None);
        assert_eq!(st.items().len(), 0);
    }

    #[test]
    fn invalid_inputs_are_rejected() {
        let mut st = OverlayState::default();
        assert!(st.apply("box", None, None, None, None, false).is_err());
        assert!(st.apply("box", None, Some(Rect::new(-1, 0, 10, 10)), None, None, false).is_err());
        assert!(st.apply("box", None, Some(Rect::new(0, 0, 0, 10)), None, None, false).is_err());
        assert!(st.apply("box", None, Some(Rect::new(0, 0, 10, 10)), None, Some("red; background:url(x)"), false).is_err());
        assert!(st.apply("box", Some("bad id!"), Some(Rect::new(0, 0, 10, 10)), None, None, false).is_err());
        assert!(st.apply("box", None, Some(Rect::new(0, 0, 10, 10)), Some("a\u{0007}b"), None, false).is_err());
        assert!(st.apply("erase", None, None, None, None, false).is_err());
        assert!(st.apply("explode", None, Some(Rect::new(0, 0, 10, 10)), None, None, false).is_err());
        assert!(st.apply("circle", None, Some(Rect::new(0, 0, 10, 10)), None, Some("#00ff88cc"), false).is_ok());
    }

    #[test]
    fn color_validation() {
        for good in ["#fff", "#ffff", "#a1b2c3", "#a1b2c3d4"] {
            assert!(valid_color(good), "{good}");
        }
        for badc in ["", "fff", "#ggg", "#12345", "rgb(1,2,3)", "#fff;}", "url(#x)"] {
            assert!(!valid_color(badc), "{badc}");
        }
    }
}
