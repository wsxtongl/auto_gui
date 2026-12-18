//! Native COM `IUIAutomation` accessibility engine.
//!
//! Privacy rule: the cache request only pulls structural properties (control type, name, rect,
//! enabled, password flag, offscreen, focusable). Value properties/patterns are NEVER cached or read;
//! password fields are detected via `IsPassword` and refuse every action.

use std::collections::HashMap;

use autogui_core::{AxNode, BackendError};
use autogui_protocol::{AxElement, ErrorCode, Pattern, Rect, Via};
use windows::core::{BSTR, Interface};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationCacheRequest, IUIAutomationElement, IUIAutomationExpandCollapsePattern,
    IUIAutomationInvokePattern, IUIAutomationSelectionItemPattern, IUIAutomationTogglePattern, IUIAutomationValuePattern,
    TreeScope_Descendants, UIA_BoundingRectanglePropertyId, UIA_ControlTypePropertyId, UIA_InvokePatternId,
    UIA_IsEnabledPropertyId, UIA_IsKeyboardFocusablePropertyId, UIA_IsOffscreenPropertyId, UIA_IsPasswordPropertyId,
    UIA_NamePropertyId, UIA_PATTERN_ID, UIA_SelectionItemPatternId, UIA_TogglePatternId, UIA_ValuePatternId,
    UIA_ExpandCollapsePatternId,
};

struct NodeEntry {
    element: IUIAutomationElement,
    rect: Rect,
    enabled: bool,
    is_password: bool,
}

pub struct UiaEngine {
    automation: IUIAutomation,
    nodes: HashMap<u32, NodeEntry>,
}

fn backend_err(context: &str, e: windows::core::Error) -> BackendError {
    BackendError::new(ErrorCode::BackendError, format!("{context}: {e}"))
}

fn password_blocked(ref_id: u32) -> BackendError {
    BackendError::new(ErrorCode::PasswordFieldBlocked, format!("element #{ref_id} is a password field"))
}

fn has_pattern<T: Interface>(el: &IUIAutomationElement, id: UIA_PATTERN_ID) -> bool {
    unsafe { el.GetCurrentPatternAs::<T>(id).is_ok() }
}

fn role_name(control_type: i32) -> &'static str {
    match control_type {
        50000 => "Button",
        50002 => "CheckBox",
        50003 => "ComboBox",
        50004 => "Edit",
        50005 => "Hyperlink",
        50006 => "Image",
        50007 => "ListItem",
        50008 => "List",
        50009 => "Menu",
        50010 => "MenuBar",
        50011 => "MenuItem",
        50012 => "ProgressBar",
        50013 => "RadioButton",
        50014 => "ScrollBar",
        50015 => "Slider",
        50016 => "Spinner",
        50017 => "StatusBar",
        50019 => "TabItem",
        50020 => "Text",
        50021 => "ToolBar",
        50022 => "ToolTip",
        50024 => "TreeItem",
        50025 => "Custom",
        50026 => "Group",
        50027 => "Thumb",
        50028 => "DataGrid",
        50029 => "DataItem",
        50030 => "Document",
        50031 => "SplitButton",
        50032 => "Window",
        50033 => "Pane",
        50034 => "Header",
        50036 => "Table",
        50037 => "TitleBar",
        _ => "Unknown",
    }
}

impl UiaEngine {
    pub fn new() -> Result<Self, BackendError> {
        unsafe {
            // RPC_E_CHANGED_MODE is acceptable: the apartment was already initialized differently.
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let automation: IUIAutomation = unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
            .map_err(|e| backend_err("CoCreateInstance(CUIAutomation)", e))?;
        Ok(Self { automation, nodes: HashMap::new() })
    }

    pub fn clear(&mut self) {
        self.nodes.clear();
    }

    pub fn enumerate(&mut self, hwnd_raw: u64, limit: usize) -> Result<Vec<AxNode>, BackendError> {
        let hwnd = crate::winlist::hwnd_of(hwnd_raw);
        let cache: IUIAutomationCacheRequest = unsafe { self.automation.CreateCacheRequest() }
            .map_err(|e| backend_err("CreateCacheRequest", e))?;
        for prop in [
            UIA_ControlTypePropertyId,
            UIA_NamePropertyId,
            UIA_BoundingRectanglePropertyId,
            UIA_IsEnabledPropertyId,
            UIA_IsPasswordPropertyId,
            UIA_IsOffscreenPropertyId,
            UIA_IsKeyboardFocusablePropertyId,
        ] {
            let _ = unsafe { cache.AddProperty(prop) };
        }
        let root = unsafe { self.automation.ElementFromHandleBuildCache(hwnd, &cache) }
            .map_err(|e| backend_err("ElementFromHandleBuildCache", e))?;
        let condition = unsafe { self.automation.ControlViewCondition() }
            .or_else(|_| unsafe { self.automation.CreateTrueCondition() })
            .map_err(|e| backend_err("ControlViewCondition", e))?;
        let found = unsafe { root.FindAllBuildCache(TreeScope_Descendants, &condition, &cache) }
            .map_err(|e| backend_err("FindAllBuildCache", e))?;
        let len = unsafe { found.Length() }.unwrap_or(0);

        self.nodes.clear();
        let mut out = Vec::new();
        let mut ref_id = 0u32;
        for i in 0..len {
            let Ok(el) = (unsafe { found.GetElement(i) }) else { continue };
            let offscreen = unsafe { el.CachedIsOffscreen() }.map(|b| b.as_bool()).unwrap_or(false);
            if offscreen {
                continue;
            }
            let Ok(r) = (unsafe { el.CachedBoundingRectangle() }) else { continue };
            let rect = Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top);
            if rect.is_empty() {
                continue;
            }
            let role_id = unsafe { el.CachedControlType() }.map(|c| c.0).unwrap_or(50025);
            let role = role_name(role_id).to_string();
            let name = unsafe { el.CachedName() }
                .map(|b| b.to_string())
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let enabled = unsafe { el.CachedIsEnabled() }.map(|b| b.as_bool()).unwrap_or(false);
            let is_password = unsafe { el.CachedIsPassword() }.map(|b| b.as_bool()).unwrap_or(false);
            let focusable = unsafe { el.CachedIsKeyboardFocusable() }.map(|b| b.as_bool()).unwrap_or(false);

            let mut patterns = Vec::new();
            if has_pattern::<IUIAutomationInvokePattern>(&el, UIA_InvokePatternId) {
                patterns.push(Pattern::Invoke);
            }
            if has_pattern::<IUIAutomationTogglePattern>(&el, UIA_TogglePatternId) {
                patterns.push(Pattern::Toggle);
            }
            if has_pattern::<IUIAutomationSelectionItemPattern>(&el, UIA_SelectionItemPatternId) {
                patterns.push(Pattern::Select);
            }
            if has_pattern::<IUIAutomationExpandCollapsePattern>(&el, UIA_ExpandCollapsePatternId) {
                patterns.push(Pattern::Expand);
            }
            if has_pattern::<IUIAutomationValuePattern>(&el, UIA_ValuePatternId) {
                patterns.push(Pattern::Value);
            }
            if focusable {
                patterns.push(Pattern::Focus);
            }

            ref_id += 1;
            let element = AxElement { ref_id, role, name, rect, enabled, patterns };
            self.nodes.insert(ref_id, NodeEntry { element: el, rect, enabled, is_password });
            out.push(AxNode { element, is_password });
            if out.len() >= limit {
                break;
            }
        }
        Ok(out)
    }

    /// Scan the window for `IsPassword == true` controls and return their screen rects.
    /// Used to black out password regions in captured frames; does not read any values.
    pub fn scan_password_rects(&self, hwnd_raw: u64) -> Result<Vec<Rect>, BackendError> {
        let hwnd = crate::winlist::hwnd_of(hwnd_raw);
        let cache: IUIAutomationCacheRequest = unsafe { self.automation.CreateCacheRequest() }
            .map_err(|e| backend_err("CreateCacheRequest(password scan)", e))?;
        for prop in [UIA_IsPasswordPropertyId, UIA_BoundingRectanglePropertyId, UIA_IsOffscreenPropertyId] {
            let _ = unsafe { cache.AddProperty(prop) };
        }
        let root = unsafe { self.automation.ElementFromHandleBuildCache(hwnd, &cache) }
            .map_err(|e| backend_err("ElementFromHandleBuildCache(password scan)", e))?;
        let condition = unsafe { self.automation.ControlViewCondition() }
            .or_else(|_| unsafe { self.automation.CreateTrueCondition() })
            .map_err(|e| backend_err("ControlViewCondition(password scan)", e))?;
        let found = unsafe { root.FindAllBuildCache(TreeScope_Descendants, &condition, &cache) }
            .map_err(|e| backend_err("FindAllBuildCache(password scan)", e))?;
        let len = unsafe { found.Length() }.unwrap_or(0);
        let mut rects = Vec::new();
        for i in 0..len {
            let Ok(el) = (unsafe { found.GetElement(i) }) else { continue };
            let is_password = unsafe { el.CachedIsPassword() }.map(|b| b.as_bool()).unwrap_or(false);
            if !is_password {
                continue;
            }
            let offscreen = unsafe { el.CachedIsOffscreen() }.map(|b| b.as_bool()).unwrap_or(false);
            if offscreen {
                continue;
            }
            if let Ok(r) = unsafe { el.CachedBoundingRectangle() } {
                let rect = Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top);
                if !rect.is_empty() {
                    rects.push(rect);
                }
            }
        }
        Ok(rects)
    }

    /// Check for an element matching `role` and `name_contains` WITHOUT touching `self.nodes`
    /// (so existing ref ids stay valid). Used by workflow `wait_for` / `expect` assertions.
    pub fn probe_element(&self, hwnd_raw: u64, role: Option<&str>, name_contains: &str) -> Result<bool, BackendError> {
        let role_filter = role.map(|r| r.trim().to_lowercase()).filter(|r| !r.is_empty());
        let needle = name_contains.trim().to_lowercase();
        if role_filter.is_none() && needle.is_empty() {
            return Ok(false);
        }
        let hwnd = crate::winlist::hwnd_of(hwnd_raw);
        let cache: IUIAutomationCacheRequest = unsafe { self.automation.CreateCacheRequest() }
            .map_err(|e| backend_err("CreateCacheRequest(probe)", e))?;
        for prop in [UIA_ControlTypePropertyId, UIA_NamePropertyId, UIA_IsOffscreenPropertyId] {
            let _ = unsafe { cache.AddProperty(prop) };
        }
        let root = unsafe { self.automation.ElementFromHandleBuildCache(hwnd, &cache) }
            .map_err(|e| backend_err("ElementFromHandleBuildCache(probe)", e))?;
        let condition = unsafe { self.automation.ControlViewCondition() }
            .or_else(|_| unsafe { self.automation.CreateTrueCondition() })
            .map_err(|e| backend_err("ControlViewCondition(probe)", e))?;
        let found = unsafe { root.FindAllBuildCache(TreeScope_Descendants, &condition, &cache) }
            .map_err(|e| backend_err("FindAllBuildCache(probe)", e))?;
        let len = unsafe { found.Length() }.unwrap_or(0);
        for i in 0..len {
            let Ok(el) = (unsafe { found.GetElement(i) }) else { continue };
            let offscreen = unsafe { el.CachedIsOffscreen() }.map(|b| b.as_bool()).unwrap_or(false);
            if offscreen {
                continue;
            }
            if let Some(rf) = &role_filter {
                let role_id = unsafe { el.CachedControlType() }.map(|c| c.0).unwrap_or(0);
                if role_name(role_id).to_lowercase() != *rf {
                    continue;
                }
            }
            if needle.is_empty() {
                return Ok(true);
            }
            let name = unsafe { el.CachedName() }.map(|b| b.to_string()).unwrap_or_default();
            if name.to_lowercase().contains(&needle) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Fresh re-check before acting: still enabled, not a password field, same position, not stale.
    fn recheck(&self, ref_id: u32) -> Result<&NodeEntry, BackendError> {
        let entry = self.nodes.get(&ref_id).ok_or_else(|| {
            BackendError::new(ErrorCode::StaleTarget, format!("element #{ref_id} is not in the current AX generation"))
        })?;
        if entry.is_password {
            return Err(password_blocked(ref_id));
        }
        let enabled_now = unsafe { entry.element.CurrentIsEnabled() }
            .map(|b| b.as_bool())
            .map_err(|_| BackendError::new(ErrorCode::StaleTarget, format!("element #{ref_id} no longer exists")))?;
        if !enabled_now {
            return Err(BackendError::new(ErrorCode::ElementDisabled, format!("element #{ref_id} is disabled")));
        }
        let password_now = unsafe { entry.element.CurrentIsPassword() }.map(|b| b.as_bool()).unwrap_or(false);
        if password_now {
            return Err(password_blocked(ref_id));
        }
        let r = unsafe { entry.element.CurrentBoundingRectangle() }
            .map_err(|_| BackendError::new(ErrorCode::StaleTarget, format!("element #{ref_id} no longer exists")))?;
        let moved = (r.left - entry.rect.x).abs() > 8
            || (r.top - entry.rect.y).abs() > 8
            || ((r.right - r.left) - entry.rect.width).abs() > 8
            || ((r.bottom - r.top) - entry.rect.height).abs() > 8;
        if moved {
            return Err(BackendError::new(
                ErrorCode::StaleTarget,
                format!("element #{ref_id} moved since enumeration; re-run observe/gui_ax_query"),
            ));
        }
        let _ = entry.enabled;
        Ok(entry)
    }

    pub fn invoke(&self, ref_id: u32) -> Result<Via, BackendError> {
        let entry = self.recheck(ref_id)?;
        let el = &entry.element;
        unsafe {
            if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) {
                p.Invoke().map_err(|e| backend_err("InvokePattern.Invoke", e))?;
                return Ok(Via::AxInvoke);
            }
            if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId) {
                p.Toggle().map_err(|e| backend_err("TogglePattern.Toggle", e))?;
                return Ok(Via::AxToggle);
            }
            if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId) {
                p.Select().map_err(|e| backend_err("SelectionItemPattern.Select", e))?;
                return Ok(Via::AxInvoke);
            }
            if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId) {
                p.Expand().map_err(|e| backend_err("ExpandCollapsePattern.Expand", e))?;
                return Ok(Via::AxInvoke);
            }
            el.SetFocus().map_err(|e| backend_err("IUIAutomationElement.SetFocus", e))?;
        }
        Ok(Via::AxFocus)
    }

    pub fn set_value(&self, ref_id: u32, text: &str) -> Result<Via, BackendError> {
        let entry = self.recheck(ref_id)?;
        let pattern = unsafe { entry.element.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) }
            .map_err(|_| BackendError::new(ErrorCode::BadCommand, format!("element #{ref_id} has no ValuePattern")))?;
        let value = BSTR::from(text);
        unsafe { pattern.SetValue(&value) }.map_err(|e| backend_err("ValuePattern.SetValue", e))?;
        Ok(Via::AxValue)
    }

    pub fn focus(&self, ref_id: u32) -> Result<Via, BackendError> {
        let entry = self.recheck(ref_id)?;
        unsafe { entry.element.SetFocus() }.map_err(|e| backend_err("IUIAutomationElement.SetFocus", e))?;
        Ok(Via::AxFocus)
    }
}
