//! The tray menu's state-aware entry: its title reads "Hide Window"
//! while the main window is shown and "Show Window" while it is not.
//! The decision is made at menu-open time (NSMenuDelegate
//! menuWillOpen), so it stays correct for state changes macOS
//! reports no event for — ⌘M minimize and ⌘H app-hide included.

use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{define_class, msg_send, DefinedClass, MainThreadOnly};
use objc2_app_kit::{NSMenu, NSMenuDelegate};
use objc2_foundation::NSString;

struct TrayMenuIvars {
    app: tauri::AppHandle,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = TrayMenuIvars]
    struct TrayMenuDelegate;

    unsafe impl NSObjectProtocol for TrayMenuDelegate {}

    unsafe impl NSMenuDelegate for TrayMenuDelegate {
        // ObjC selector names are camelCase by nature.
        #[allow(non_snake_case)]
        #[unsafe(method(menuWillOpen:))]
        fn menuWillOpen(&self, menu: &NSMenu) {
            let title = if super::main_window::main_is_shown(&self.ivars().app) {
                "Hide Window"
            } else {
                "Show Window"
            };
            // Item 0 is the state-aware entry by menu construction
            // order; the current-title guard keeps a future menu
            // reorder from silently retitling the wrong item.
            if let Some(item) = menu.itemAtIndex(0) {
                let current = item.title().to_string();
                if current == "Hide Window" || current == "Show Window" {
                    item.setTitle(&NSString::from_str(title));
                }
            }
        }
    }
);

/// Attach the open-time refresh to the tray's native menu. NSMenu
/// keeps its delegate weakly, so the delegate is retained for the
/// process lifetime on purpose — dropping it would silently disable
/// the refresh. Setting our delegate replaces the one muda installs
/// (empty on muda 0.19 — clicks route by item id, not through it);
/// re-check that on any muda upgrade.
#[cfg(target_os = "macos")]
pub(crate) fn install_state_aware_entry(
    tray: &tauri::tray::TrayIcon<tauri::Wry>,
    app: tauri::AppHandle,
) {
    let outcome = tray.with_inner_tray_icon(|inner| {
        let Some(status_item) = inner.ns_status_item() else {
            return "no status item";
        };
        let Some(mtm) = objc2::MainThreadMarker::new() else {
            return "not on the main thread";
        };
        let Some(menu) = status_item.menu(mtm) else {
            return "status item has no menu";
        };
        let this = TrayMenuDelegate::alloc(mtm).set_ivars(TrayMenuIvars { app });
        let delegate: objc2::rc::Retained<TrayMenuDelegate> =
            unsafe { msg_send![super(this), init] };
        menu.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        std::mem::forget(delegate);
        ""
    });
    let miss = match outcome {
        Ok("") => return,
        Ok(reason) => reason,
        Err(e) => return eprintln!("[anymatter:tray] state-aware entry not installed ({e:?})"),
    };
    eprintln!("[anymatter:tray] state-aware entry not installed ({miss})");
}
