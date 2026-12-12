//! UI Automation: the accessibility tree of a window in one cross-process call (a cache request
//! with every property the listing needs), element actions through patterns, and the focused
//! element. Lives on the desktop worker thread (COM, multithreaded apartment).

use super::super::backend::ElementInfo;
use super::super::geom::Rect;
use std::collections::HashMap;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::Win32::UI::Accessibility::*;
use windows::core::{BSTR, Interface, VARIANT};

pub struct Uia {
    auto: IUIAutomation,
    cache: IUIAutomationCacheRequest,
    condition: IUIAutomationCondition,
    elements: HashMap<u64, IUIAutomationElement>,
    next: u64,
}

const PROPS: &[UIA_PROPERTY_ID] = &[
    UIA_NamePropertyId,
    UIA_ControlTypePropertyId,
    UIA_BoundingRectanglePropertyId,
    UIA_IsEnabledPropertyId,
    UIA_HasKeyboardFocusPropertyId,
    UIA_IsKeyboardFocusablePropertyId,
    UIA_IsPasswordPropertyId,
    UIA_ProcessIdPropertyId,
    UIA_IsOffscreenPropertyId,
    UIA_ValueValuePropertyId,
    UIA_ValueIsReadOnlyPropertyId,
    UIA_ToggleToggleStatePropertyId,
    UIA_ExpandCollapseExpandCollapseStatePropertyId,
    UIA_SelectionItemIsSelectedPropertyId,
    UIA_IsInvokePatternAvailablePropertyId,
    UIA_IsValuePatternAvailablePropertyId,
    UIA_IsTogglePatternAvailablePropertyId,
    UIA_IsSelectionItemPatternAvailablePropertyId,
    UIA_IsExpandCollapsePatternAvailablePropertyId,
    UIA_IsLegacyIAccessiblePatternAvailablePropertyId,
];

/// Initializes COM for the calling thread (multithreaded apartment, as UI Automation clients
/// should use).
pub fn init_com() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

fn err(e: windows::core::Error) -> String {
    format!("UI Automation: {}", e.message())
}

/// The element vanished (UIA_E_ELEMENTNOTAVAILABLE) or the app stopped answering.
fn gone(e: &windows::core::Error) -> bool {
    matches!(e.code().0 as u32, 0x8004_0201 | 0x8004_0202 | 0x8001_010A | 0x8007_0005)
}

fn role(t: UIA_CONTROLTYPE_ID) -> &'static str {
    match t.0 {
        50000 => "button",
        50001 => "calendar",
        50002 => "check box",
        50003 => "combo box",
        50004 => "edit",
        50005 => "hyperlink",
        50006 => "image",
        50007 => "list item",
        50008 => "list",
        50009 => "menu",
        50010 => "menu bar",
        50011 => "menu item",
        50012 => "progress bar",
        50013 => "radio button",
        50014 => "scroll bar",
        50015 => "slider",
        50016 => "spinner",
        50017 => "status bar",
        50018 => "tab",
        50019 => "tab item",
        50020 => "text",
        50021 => "tool bar",
        50022 => "tool tip",
        50023 => "tree",
        50024 => "tree item",
        50025 => "custom",
        50026 => "group",
        50027 => "thumb",
        50028 => "data grid",
        50029 => "data item",
        50030 => "document",
        50031 => "split button",
        50032 => "window",
        50033 => "pane",
        50034 => "header",
        50035 => "header item",
        50036 => "table",
        50037 => "title bar",
        50038 => "separator",
        50039 => "semantic zoom",
        50040 => "app bar",
        _ => "element",
    }
}

fn cached(e: &IUIAutomationElement, id: UIA_PROPERTY_ID) -> Option<VARIANT> {
    unsafe { e.GetCachedPropertyValue(id).ok() }
}

fn cached_bool(e: &IUIAutomationElement, id: UIA_PROPERTY_ID) -> Option<bool> {
    cached(e, id).and_then(|v| bool::try_from(&v).ok())
}

fn cached_i32(e: &IUIAutomationElement, id: UIA_PROPERTY_ID) -> Option<i32> {
    cached(e, id).and_then(|v| i32::try_from(&v).ok())
}

fn cached_string(e: &IUIAutomationElement, id: UIA_PROPERTY_ID) -> Option<String> {
    cached(e, id).and_then(|v| BSTR::try_from(&v).ok()).map(|b| b.to_string())
}

fn info(e: &IUIAutomationElement, handle: u64) -> ElementInfo {
    let rect = unsafe { e.CachedBoundingRectangle() }.map(|r| Rect::from_corners(r.left, r.top, r.right, r.bottom)).unwrap_or_default();
    let offscreen = cached_bool(e, UIA_IsOffscreenPropertyId).unwrap_or(false);
    let password = cached_bool(e, UIA_IsPasswordPropertyId).unwrap_or(false);
    let has_value = cached_bool(e, UIA_IsValuePatternAvailablePropertyId).unwrap_or(false);
    let read_only = cached_bool(e, UIA_ValueIsReadOnlyPropertyId).unwrap_or(true);
    let toggles = cached_bool(e, UIA_IsTogglePatternAvailablePropertyId).unwrap_or(false);
    let expands = cached_bool(e, UIA_IsExpandCollapsePatternAvailablePropertyId).unwrap_or(false);
    let selects = cached_bool(e, UIA_IsSelectionItemPatternAvailablePropertyId).unwrap_or(false);
    ElementInfo {
        handle,
        role: unsafe { e.CachedControlType() }.map(role).unwrap_or("element").to_owned(),
        name: cached_string(e, UIA_NamePropertyId).unwrap_or_default(),
        rect: if offscreen { Rect::default() } else { rect },
        pid: cached_i32(e, UIA_ProcessIdPropertyId).unwrap_or(0) as u32,
        enabled: cached_bool(e, UIA_IsEnabledPropertyId).unwrap_or(true),
        focused: cached_bool(e, UIA_HasKeyboardFocusPropertyId).unwrap_or(false),
        password,
        value: if password || !has_value { None } else { cached_string(e, UIA_ValueValuePropertyId) },
        toggled: if toggles { cached_i32(e, UIA_ToggleToggleStatePropertyId).map(|s| s == 1) } else { None },
        expanded: if expands {
            // Leaf nodes (3) neither expand nor collapse.
            cached_i32(e, UIA_ExpandCollapseExpandCollapseStatePropertyId).and_then(|s| match s {
                0 => Some(false),
                1 | 2 => Some(true),
                _ => None,
            })
        } else {
            None
        },
        selected: if selects { cached_bool(e, UIA_SelectionItemIsSelectedPropertyId) } else { None },
        invokable: cached_bool(e, UIA_IsInvokePatternAvailablePropertyId).unwrap_or(false) || toggles || selects || expands,
        editable: has_value && !read_only,
        focusable: cached_bool(e, UIA_IsKeyboardFocusablePropertyId).unwrap_or(false),
    }
}

impl Uia {
    pub fn new() -> Result<Self, String> {
        unsafe {
            let auto: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
                .or_else(|_| CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER))
                .map_err(err)?;
            // A hung app must not hang the tool: calls give up after a few seconds.
            if let Ok(a2) = auto.cast::<IUIAutomation2>() {
                let _ = a2.SetConnectionTimeout(2_000);
                let _ = a2.SetTransactionTimeout(3_000);
            }
            let cache = auto.CreateCacheRequest().map_err(err)?;
            for p in PROPS {
                cache.AddProperty(*p).map_err(err)?;
            }
            let visible = auto.CreatePropertyCondition(UIA_IsOffscreenPropertyId, &VARIANT::from(false)).map_err(err)?;
            let condition = auto.CreateAndCondition(&auto.ControlViewCondition().map_err(err)?, &visible).map_err(err)?;
            Ok(Self { auto, cache, condition, elements: HashMap::new(), next: 1 })
        }
    }

    fn keep(&mut self, e: IUIAutomationElement) -> u64 {
        let h = self.next;
        self.next += 1;
        self.elements.insert(h, e);
        h
    }

    pub fn elements(&mut self, windows: &[u64], max: usize) -> Result<Vec<ElementInfo>, String> {
        let mut out = Vec::new();
        for w in windows {
            if out.len() >= max {
                break;
            }
            let found = unsafe {
                let root = match self.auto.ElementFromHandle(HWND(*w as usize as *mut core::ffi::c_void)) {
                    Ok(r) => r,
                    Err(e) if gone(&e) => continue,
                    Err(e) => return Err(err(e)),
                };
                match root.FindAllBuildCache(TreeScope_Subtree, &self.condition, &self.cache) {
                    Ok(a) => a,
                    Err(e) if gone(&e) => continue,
                    Err(e) => return Err(err(e)),
                }
            };
            let n = unsafe { found.Length() }.unwrap_or(0);
            for i in 0..n {
                if out.len() >= max {
                    break;
                }
                let Ok(e) = (unsafe { found.GetElement(i) }) else { continue };
                let mut item = info(&e, 0);
                item.handle = self.keep(e);
                out.push(item);
            }
        }
        Ok(out)
    }

    pub fn element(&mut self, handle: u64) -> Result<Option<ElementInfo>, String> {
        let Some(e) = self.elements.get(&handle) else { return Ok(None) };
        match unsafe { e.BuildUpdatedCache(&self.cache) } {
            Ok(fresh) => {
                let i = info(&fresh, handle);
                self.elements.insert(handle, fresh);
                Ok(Some(i))
            }
            Err(e) if gone(&e) => Ok(None),
            Err(e) => Err(err(e)),
        }
    }

    pub fn release(&mut self, handles: &[u64]) {
        for h in handles {
            self.elements.remove(h);
        }
    }

    pub fn invoke(&mut self, handle: u64) -> Result<String, String> {
        let Some(e) = self.elements.get(&handle).cloned() else { return Err("the element is gone; call elements again".to_owned()) };
        unsafe {
            if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) {
                return p.Invoke().map(|_| "invoked".to_owned()).or_else(|e| busy(e, "invoked"));
            }
            if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId) {
                p.Toggle().map_err(err)?;
                let state = p.CurrentToggleState().map(|s| s.0).unwrap_or(-1);
                return Ok(match state {
                    1 => "toggled on".to_owned(),
                    0 => "toggled off".to_owned(),
                    _ => "toggled".to_owned(),
                });
            }
            if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId) {
                return p.Select().map(|_| "selected".to_owned()).map_err(err);
            }
            if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId) {
                let state = p.CurrentExpandCollapseState().map(|s| s.0).unwrap_or(0);
                return if state == 0 { p.Expand().map(|_| "expanded".to_owned()).map_err(err) } else { p.Collapse().map(|_| "collapsed".to_owned()).map_err(err) };
            }
            if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(UIA_LegacyIAccessiblePatternId) {
                return p.DoDefaultAction().map(|_| "did its default action".to_owned()).or_else(|e| busy(e, "did its default action"));
            }
        }
        Err("the element has no action to invoke; click it instead".to_owned())
    }

    pub fn set_value(&mut self, handle: u64, value: &str) -> Result<(), String> {
        let Some(e) = self.elements.get(&handle).cloned() else { return Err("the element is gone; call elements again".to_owned()) };
        unsafe {
            let p = e
                .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                .map_err(|_| "the element has no settable value; click it and type instead".to_owned())?;
            if p.CurrentIsReadOnly().map(|b| b.as_bool()).unwrap_or(false) {
                return Err("the field is read-only".to_owned());
            }
            p.SetValue(&BSTR::from(value)).map_err(err)
        }
    }

    pub fn focused(&mut self) -> Option<ElementInfo> {
        let e = unsafe { self.auto.GetFocusedElementBuildCache(&self.cache) }.ok()?;
        Some(info(&e, 0))
    }
}

/// An action whose call timed out because the app is busy reacting (a modal dialog opened by
/// the action itself keeps some apps from answering): it did happen.
fn busy(e: windows::core::Error, did: &str) -> Result<String, String> {
    if matches!(e.code().0 as u32, 0x8013_1505 | 0x8001_010A | 0x8000_4005) {
        return Ok(format!("{did} (the app is still busy, maybe with a dialog it opened)"));
    }
    Err(err(e))
}
