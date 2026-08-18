//! macOS Accessibility (AX) + Core Foundation FFI for the detector.
//!
//! All raw accessibility-sys / core-foundation calls live in this file:
//! the frontmost-window frame+title query (`ax_window`), attribute
//! copying (`copy_attr`), the trust check/prompt, and the CF ownership
//! discipline — Create/Copy results are wrapped in core-foundation RAII
//! so Drop CFReleases exactly once. New unsafe AX/CF code belongs here
//! too, not in the other detect submodules.
//!
//! Exposed to the rest of the module as safe entry points: `ax_window`,
//! `is_trusted`, and `show_trust_prompt` (still `unsafe` — it shows a
//! system dialog, a deliberate user-visible side effect).

use std::ffi::c_void;

use accessibility_sys::{
    kAXErrorAPIDisabled, kAXErrorCannotComplete, kAXErrorNoValue, kAXErrorSuccess,
    kAXFocusedWindowAttribute, kAXMainWindowAttribute, kAXTitleAttribute,
    kAXTrustedCheckOptionPrompt, kAXValueTypeCGRect, kAXWindowsAttribute, AXError,
    AXIsProcessTrusted, AXIsProcessTrustedWithOptions, AXUIElementCopyAttributeValue,
    AXUIElementCreateApplication, AXUIElementGetTypeID, AXUIElementRef,
    AXUIElementSetMessagingTimeout, AXValueGetTypeID, AXValueGetValue, AXValueRef,
};
use core_foundation::array::CFArray;
use core_foundation::base::{CFGetTypeID, CFType, CFTypeRef, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::CFDictionary;
use core_foundation::string::CFString;
use core_graphics::geometry::{CGPoint, CGRect, CGSize};

use super::Frame;

// kAXFrameAttribute is missing from the published accessibility-sys 0.2.0
// (added upstream after release); its value is the plain attribute name.
const K_AX_FRAME_ATTRIBUTE: &str = "AXFrame";

// Same story: standard AppKit window attribute absent from the published
// crate. Boolean on the window element.
const K_AX_MINIMIZED_ATTRIBUTE: &str = "AXMinimized";

/// Map an AXError to a short reason; only the two interesting codes get
/// names, everything else keeps its raw code for greppability.
fn ax_error(err: AXError) -> String {
    if err == kAXErrorAPIDisabled {
        "accessibility permission missing".into()
    } else if err == kAXErrorCannotComplete {
        "app not responding".into()
    } else {
        format!("ax error {err}")
    }
}

/// AX failure carrying its raw code so callers can branch on specifics
/// (e.g. kAXErrorAPIDisabled → permission demotion).
pub(super) struct AxErr {
    pub(super) code: AXError,
    pub(super) msg: String,
}

/// Copy one attribute as an owned CFType.
unsafe fn copy_attr(element: AXUIElementRef, name: &str) -> Result<CFType, AxErr> {
    let attr = CFString::new(name);
    let mut value: CFTypeRef = std::ptr::null();
    let err = AXUIElementCopyAttributeValue(element, attr.as_concrete_TypeRef(), &mut value);
    if err != kAXErrorSuccess {
        return Err(AxErr {
            code: err,
            msg: ax_error(err),
        });
    }
    if value.is_null() {
        return Err(AxErr {
            code: kAXErrorNoValue,
            msg: format!("attribute {name} is null"),
        });
    }
    Ok(CFType::wrap_under_create_rule(value))
}

/// Query the pid's frontmost window for (frame, title, minimized). Frame
/// is in points with a top-left origin — identical to Tauri logical
/// coordinates. `minimized` matters because macOS happily focuses an app
/// whose every window is minimized (cmd-tab does it; minimize itself never
/// deactivates the app): AX still returns the minimized window, so callers
/// must treat `minimized=true` as "nothing visible" rather than detected.
///
/// CF ownership discipline: every Create/Copy below returns a +1 reference
/// that is immediately wrapped in a core-foundation RAII wrapper (create
/// rule, or get rule when borrowing an array element) so Drop CFReleases
/// exactly once — no manual CFRelease, no leaks, no double-frees; raw
/// pointers are used only while their wrapper is in scope.
pub(super) unsafe fn ax_window(pid: i32) -> Result<(Frame, String, bool), AxErr> {
    let app_raw = AXUIElementCreateApplication(pid);
    if app_raw.is_null() {
        return Err(AxErr {
            code: kAXErrorCannotComplete,
            msg: "AXUIElementCreateApplication returned null".into(),
        });
    }
    let _app = CFType::wrap_under_create_rule(app_raw as CFTypeRef);
    // Bound AX Mach-IPC waits so a hung target app cannot stall the worker.
    let _ = AXUIElementSetMessagingTimeout(app_raw, 1.0);

    // Window pick: focused window, else main window, else first of AXWindows.
    // `win_raw` borrows from the holders below, so they must outlive every
    // later use — the AXWindows path especially: AX arrays don't retain
    // their elements, so retaining a borrowed element ourselves (the get
    // rule) would CFRetain a pointer the AX server may have already torn
    // down with a quitting app — a live crash (SIGTRAP in CFRetain).
    // Borrowing under a live array never touches the element's refcount.
    let mut last_err = AxErr {
        code: kAXErrorCannotComplete,
        msg: "no window found".into(),
    };
    // Keep-alive holders for the borrowed `win_raw`: their initial Nones
    // are overwritten before any read on every path that consults them,
    // which the dead-store lint can't see — the pattern is the point.
    #[allow(unused_assignments)]
    let mut owned_window: Option<CFType> = None;
    #[allow(unused_assignments)]
    let mut windows_array: Option<CFArray<*const c_void>> = None;
    let win_opt: Option<CFTypeRef> =
        match copy_attr(app_raw, kAXFocusedWindowAttribute) {
            Ok(w) => {
                owned_window = Some(w);
                owned_window.as_ref().map(|w| w.as_CFTypeRef())
            }
            Err(e) => {
                // No per-attempt logging here: the watchdog re-queries the
                // frontmost candidate a few times a second, and a
                // minimized-window app persistently fails these lookups —
                // logging each attempt floods the log. The failure detail
                // rides the returned AxErr; callers log change-only.
                last_err = e;
                match copy_attr(app_raw, kAXMainWindowAttribute) {
                    Ok(w) => {
                        owned_window = Some(w);
                        owned_window.as_ref().map(|w| w.as_CFTypeRef())
                    }
                    Err(e) => {
                        last_err = e;
                        match copy_attr(app_raw, kAXWindowsAttribute) {
                            Ok(v) => match v.downcast_into::<CFArray<*const c_void>>() {
                                Some(arr) => {
                                    windows_array = Some(arr);
                                    // Borrowed element, null-guarded (a null
                                    // element stays a plain miss, not UB).
                                    windows_array
                                        .as_ref()
                                        .and_then(|arr| arr.get(0))
                                        .filter(|p| !p.is_null())
                                        .map(|p| *p)
                                }
                                None => {
                                    last_err = AxErr {
                                        code: kAXErrorCannotComplete,
                                        msg: "windows attribute is not an array".into(),
                                    };
                                    None
                                }
                            },
                            Err(e) => {
                                last_err = e;
                                None
                            }
                        }
                    }
                }
            }
        };
    let Some(win_raw_cf) = win_opt else {
        return Err(last_err);
    };
    // Validate the runtime type before the raw-pointer cast: a lying AX
    // server returning e.g. a CFString here would be type confusion in the
    // C framework (UB risk), not a clean error.
    if CFGetTypeID(win_raw_cf) != AXUIElementGetTypeID() {
        return Err(AxErr {
            code: kAXErrorCannotComplete,
            msg: "window attribute is not an AXUIElement".into(),
        });
    }
    let win_raw = win_raw_cf as AXUIElementRef;
    // The messaging timeout is per-element: bound the window element's
    // queries too, or a hung app stalls each at the system default (~6s).
    let _ = AXUIElementSetMessagingTimeout(win_raw, 1.0);

    let frame_value = copy_attr(win_raw, K_AX_FRAME_ATTRIBUTE).map_err(|e| AxErr {
        code: e.code,
        msg: format!("frame: {}", e.msg),
    })?;
    if CFGetTypeID(frame_value.as_CFTypeRef()) != AXValueGetTypeID() {
        return Err(AxErr {
            code: kAXErrorCannotComplete,
            msg: "frame attribute is not an AXValue".into(),
        });
    }
    let mut rect = CGRect {
        origin: CGPoint { x: 0.0, y: 0.0 },
        size: CGSize {
            width: 0.0,
            height: 0.0,
        },
    };
    if !AXValueGetValue(
        frame_value.as_CFTypeRef() as AXValueRef,
        kAXValueTypeCGRect,
        &mut rect as *mut CGRect as *mut c_void,
    ) {
        return Err(AxErr {
            code: kAXErrorCannotComplete,
            msg: "AXValueGetValue failed for frame".into(),
        });
    }

    let title = copy_attr(win_raw, kAXTitleAttribute)
        .ok()
        .and_then(|v| v.downcast_into::<CFString>())
        .map(|s| s.to_string())
        .unwrap_or_default();

    // Pointer equality with the singleton is exact here: CF booleans are
    // the two constants kCFBooleanTrue/kCFBooleanFalse, never fresh
    // allocations. An app that doesn't expose the attribute (or returns
    // something odd) reads as not minimized — the safe default keeps
    // detection working exactly as before for those apps.
    let minimized = copy_attr(win_raw, K_AX_MINIMIZED_ATTRIBUTE)
        .ok()
        .and_then(|v| v.downcast_into::<CFBoolean>())
        .map(|b| b.as_concrete_TypeRef() == CFBoolean::true_value().as_concrete_TypeRef())
        .unwrap_or(false);

    Ok((
        Frame {
            x: rect.origin.x,
            y: rect.origin.y,
            width: rect.size.width,
            height: rect.size.height,
        },
        title,
        minimized,
    ))
}

/// Current Accessibility trust state — the module's only AXIsProcessTrusted
/// call site.
pub(super) fn is_trusted() -> bool {
    unsafe { AXIsProcessTrusted() }
}

/// One-shot: let macOS show the Accessibility trust prompt for this app.
pub(super) unsafe fn show_trust_prompt() {
    // Get-rule wrapper retains the extern CFStringRef for the dict's lifetime.
    let key = unsafe { CFString::wrap_under_get_rule(kAXTrustedCheckOptionPrompt) };
    let options = CFDictionary::from_CFType_pairs(&[(key, CFBoolean::true_value())]);
    // Return value is current trust state (false here); the prompt is the side effect.
    let _ = unsafe { AXIsProcessTrustedWithOptions(options.as_concrete_TypeRef()) };
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- ax_error ----

    #[test]
    fn ax_error_names_the_two_interesting_codes() {
        assert_eq!(
            ax_error(kAXErrorAPIDisabled),
            "accessibility permission missing"
        );
        assert_eq!(ax_error(kAXErrorCannotComplete), "app not responding");
    }

    #[test]
    fn ax_error_keeps_raw_code_for_other_errors() {
        let msg = ax_error(-25212);
        assert!(msg.contains("-25212"), "{msg}");
    }
}
