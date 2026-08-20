//! The overlay is the transparent, always-on-top pane that floats above
//! other apps: it presents inbox intelligence without replacing or
//! modifying the app underneath, so it never takes focus and stays
//! visually passive.
//!
//! Visibility is detection-driven, not a manual toggle: the tray
//! checkbox is an enable gate persisted to `overlay.enabled`, and the
//! window shows exactly while the detect feed reports a mail client
//! frontmost (so a launch with the flag enabled surfaces the overlay on
//! its own — the detect module emits an initial status on watch
//! registration). Show and hide run a quick ~120ms alpha fade (NSWindow
//! setAlphaValue, epoch-canceled): state transitions stay edge-exact
//! while the presentation softens — a rapid cmd-tab through a mail
//! client fades through instead of hard-blinking.
//!
//! It sits one window level below the tray popover (floating vs status
//! level) so an open popover always layers above the overlay.
//! Click-through is static and whole-window for now; making only chosen
//! regions of the overlay interactive is future work.
//!
//! Positioning anchors the overlay bottom-right inside the detected
//! mail client's window frame, with a configurable margin (story #8).
//! The same detect events that drive visibility carry the frame, so the
//! overlay follows window moves/resizes at push-event cadence — story
//! #29's AXObserver notifications, 16ms-coalesced (the 750ms watchdog
//! is only the safety net). One
//! accepted edge: dismissing the popover calls `app.hide()`, which
//! hides the overlay too while detected — repositioning deliberately
//! does NOT re-show the window; any subsequent detect event does (the
//! reconcile is level-triggered, so every emit re-converges).

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::Deserialize;
use tauri::{Listener, Manager};

use crate::detect;

/// The detect module's status event name (its const is private).
const DETECT_STATUS_EVENT: &str = "detect://status";

/// Enable-gate flag file inside the app data dir.
const ENABLED_FLAG: &str = "overlay.enabled";

/// Hand-edited margin config file (points) inside the app data dir.
/// No UI writes it yet; missing/unparseable means the default.
const MARGIN_FILE: &str = "overlay.margin";

/// Overlay window size in logical points — must mirror the `overlay`
/// window entry in tauri.conf.json (width 320, height 160).
const OVERLAY_WIDTH: f64 = 320.0;
const OVERLAY_HEIGHT: f64 = 160.0;

/// Default bottom-right margin in points.
const DEFAULT_MARGIN: f64 = 20.0;

// ---- enable flag file (mirrors detect's consent flag) ----

pub(crate) fn load_enabled(dir: &Path) -> bool {
    std::fs::read_to_string(dir.join(ENABLED_FLAG))
        .map(|raw| raw.trim() == "1")
        .unwrap_or(false)
}

pub(crate) fn save_enabled(dir: &Path, enabled: bool) {
    // Parent first: a cleaned data dir must not silently swallow a user
    // toggle. 0600 — user-private, same as detect's flag.
    let _ = std::fs::create_dir_all(dir);
    let _ = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(dir.join(ENABLED_FLAG))
        .and_then(|mut f| f.write_all(if enabled { b"1" } else { b"0" }));
}

/// Load the margin config. Hand-edited file, so every failure mode
/// (missing, unparseable) falls back to the default rather than erroring.
/// `f64::from_str` happily parses "inf"/"NaN", so non-finite values are
/// treated as garbage too — inf would pin the overlay to the mail
/// window's top-left through the clamp. Negatives clamp to 0 — the
/// overlay is always clamped inside the mail window anyway, so a
/// negative margin has no meaning.
pub(crate) fn load_margin(dir: &Path) -> f64 {
    std::fs::read_to_string(dir.join(MARGIN_FILE))
        .ok()
        .and_then(|raw| raw.trim().parse::<f64>().ok())
        .filter(|m| m.is_finite())
        .unwrap_or(DEFAULT_MARGIN)
        .max(0.0)
}

// ---- visibility state ----

/// The overlay's ONLY stored state: the enable gate. Detection is never
/// stored — `reconcile_visibility` reads it live from the detect
/// server on every input (level-triggered), so a stale snapshot can
/// never decide visibility. (The pre-#29 edge-triggered fold machine —
/// `apply_detect`/`apply_enable`/`OverlayAction` — was removed in story
/// #33 after the review showed the reconcile made it vestigial.)
pub(crate) struct OverlayInner {
    /// Enable gate from the flag file; changed only by the menu toggle.
    pub(crate) enabled: bool,
    /// Last applied canJoinAllSpaces state (story #31): change-only —
    /// the NSWindow toggle is dispatched only on target-fullscreen
    /// transitions, not per feed event.
    pub(crate) all_spaces: bool,
}

/// Visibility intent, derived from the two live inputs.
fn shown(enabled: bool, detected: bool) -> bool {
    enabled && detected
}

/// Pure visibility gate from live detect status (story #29 motion,
/// story #31 space_hidden): the overlay shows only while a mail client
/// is detected, its window is at rest, and its space is the active one.
fn gate(detected: bool, motion_active: bool, space_hidden: bool) -> bool {
    detected && !motion_active && !space_hidden
}

// ---- pure positioning ----

/// Clamp one axis of the overlay's top-left position into the mail
/// window's bounds along that axis. Real frames go negative (windows
/// partly off-screen) and windows can be smaller than the overlay, so
/// the range is `[origin, origin + max(0, size - overlay)]` — never an
/// inverted range, never a panic.
fn clamp_axis(origin: f64, size: f64, overlay: f64, margin: f64) -> f64 {
    let min = origin;
    let max = origin + (size - overlay).max(0.0);
    (origin + size - overlay - margin).clamp(min, max)
}

/// Top-left position anchoring the overlay bottom-right inside `frame`
/// with `margin` points of breathing room, clamped to the window's
/// bounds. Pure: no window I/O, unit-testable.
pub(crate) fn bottom_right(frame: &detect::Frame, margin: f64) -> (f64, f64) {
    (
        clamp_axis(frame.x, frame.width, OVERLAY_WIDTH, margin),
        clamp_axis(frame.y, frame.height, OVERLAY_HEIGHT, margin),
    )
}

pub(crate) struct OverlayState {
    pub(crate) inner: Mutex<OverlayInner>,
    pub(crate) data_dir: PathBuf,
    /// Bottom-right margin in points, loaded once at setup from
    /// `overlay.margin` (hand-edited; disk IO stays out of the event path).
    pub(crate) margin: f64,
}

// ---- tauri-facing drivers ----

pub(crate) fn apply_overlay_treatment(window: &tauri::WebviewWindow) {
    #[cfg(target_os = "macos")]
    {
        if let Ok(ptr) = window.ns_window() {
            let nswin: &objc2_app_kit::NSWindow =
                unsafe { &*(ptr as *const objc2_app_kit::NSWindow) };
            nswin.setLevel(objc2_app_kit::NSFloatingWindowLevel);
            // Fullscreen support (story #31): FullScreenAuxiliary is set
            // PERMANENTLY at creation — it is inert on normal spaces and
            // required (with CanJoinAllSpaces) for the overlay to draw
            // above another app's fullscreen space. CanJoinAllSpaces is
            // NOT set here: it would pin the overlay over every space;
            // it's toggled dynamically from the detect feed instead (see
            // set_all_spaces). Set-before-orderFront timing rule (winit
            // PR#4614): behaviors are configured while the window is
            // still hidden so showing can never yank macOS out of a
            // fullscreen space or tile Split View.
            let behavior = nswin.collectionBehavior()
                | objc2_app_kit::NSWindowCollectionBehavior::FullScreenAuxiliary;
            nswin.setCollectionBehavior(behavior);
        }

        if let Err(e) = window.set_ignore_cursor_events(true) {
            eprintln!("[anymatter] set_ignore_cursor_events failed: {e:?}");
        }
    }
}

/// Dynamically toggle the overlay's every-space membership (story #31).
/// Called from the detect feed listener with `on = target fullscreen`:
/// joining all spaces is what lets the overlay follow the mail window
/// INTO its fullscreen space, and it is also what would pin it over
/// every unrelated desktop — so it stays on exactly while the target is
/// fullscreen and is cleared the moment that ends (the space-hidden
/// guard covers the swipe-away case in between). FullScreenAuxiliary
/// stays regardless (set at creation, inert on normal spaces). Main
/// thread only (NSWindow).
#[cfg(target_os = "macos")]
fn set_all_spaces(app: &tauri::AppHandle, on: bool) {
    use objc2_app_kit::NSWindowCollectionBehavior;
    let join = NSWindowCollectionBehavior::CanJoinAllSpaces
        | NSWindowCollectionBehavior::FullScreenAuxiliary;
    // The popover needs the same space-membership treatment as the
    // overlay (story #31): without it, clicking the tray icon while a
    // mail window is fullscreen shows a window that still lives on its
    // original space — the panel simply never appears. Its own level
    // (status) and show/hide lifecycle are untouched; the behavior only
    // makes it EXIST on the active space when opened.
    for label in ["overlay", "popover"] {
        let Some(win) = app.get_webview_window(label) else {
            continue;
        };
        let Ok(ptr) = win.ns_window() else {
            continue;
        };
        let nswin: &objc2_app_kit::NSWindow = unsafe { &*(ptr as *const objc2_app_kit::NSWindow) };
        let behavior = if on {
            nswin.collectionBehavior() | join
        } else {
            objc2_app_kit::NSWindowCollectionBehavior::from_bits_truncate(
                nswin.collectionBehavior().bits() & !join.bits(),
            )
        };
        nswin.setCollectionBehavior(behavior);
        if label == "overlay" {
            // Level ride-along (story #31): floating(3) proved
            // insufficient to stack above the fullscreen space's content
            // (live-failed 2026-08-20) — mainMenu+1 is the canonical
            // "above fullscreen incl. its auto-hiding menu bar" level.
            // Restore floating when leaving so the normal-space overlay
            // stays below the popover.
            let level = if on {
                objc2_app_kit::NSMainMenuWindowLevel + 1
            } else {
                objc2_app_kit::NSFloatingWindowLevel
            };
            nswin.setLevel(level);
            if on {
                // Space membership updates LAZILY: a window already
                // ordered-in keeps its original space assignment until
                // the next ordering (live-verified 2026-08-20: behaviors
                // 0x101 set, yet the overlay never appeared in the
                // fullscreen space's on-screen list). The canonical
                // pattern (SO 36205834) forces the re-order. Non-
                // activating: no focus steal from the mail app.
                nswin.orderFrontRegardless();
            }
        }
        eprintln!(
            "[anymatter:overlay] all_spaces={on} window={label} behavior_bits={:#x}",
            behavior.bits()
        );
    }
}

// ---- faded show/hide (story #29 polish) ----

/// Fade duration target. "Quick": long enough to read as intentional
/// softness, short enough to never lag a re-show after a fast
/// cmd-tab flip (~2 display frames at 60Hz).
const FADE_DURATION_MS: u64 = 120;

/// Step cadence — one alpha write per display frame's worth of time.
const FADE_STEP_MS: u64 = 15;

/// Fade bookkeeping. `epoch` is STRICTLY MONOTONIC — issued by
/// `fade_overlay`, never reset — so a preempted stepper can never see
/// its own value recur (no ABA) and aborts unconditionally once
/// superseded. `active` marks a fade in flight (cleared ONLY by the
/// completing owner; aborting steppers leave it — their superseder
/// owns it), gating duplicate same-direction requests from
/// level-triggered reconciles. `toward_show` is the in-flight fade's
/// direction: same-direction requests no-op; opposite-direction
/// requests supersede (epoch bump) and the old stepper aborts on its
/// next check.
static FADE_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static FADE_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static FADE_TOWARD_SHOW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Linear interpolation for one fade step — pure for testability.
fn fade_step(from: f64, to: f64, i: u32, n: u32) -> f64 {
    if n == 0 {
        return to;
    }
    from + (to - from) * f64::from(i) / f64::from(n)
}

/// Read the overlay window's current alpha (1.0 when unreachable —
/// the sane default for a window nobody faded yet).
#[cfg(target_os = "macos")]
fn overlay_alpha(win: &tauri::WebviewWindow) -> f64 {
    win.ns_window()
        .map(|ptr| {
            let nswin: &objc2_app_kit::NSWindow =
                unsafe { &*(ptr as *const objc2_app_kit::NSWindow) };
            nswin.alphaValue()
        })
        .unwrap_or(1.0)
}

/// One alpha write on the main thread (NSWindow is main-thread-only).
#[cfg(target_os = "macos")]
fn set_overlay_alpha(app: &tauri::AppHandle, alpha: f64) {
    if let Some(win) = app.get_webview_window("overlay") {
        if let Ok(ptr) = win.ns_window() {
            let nswin: &objc2_app_kit::NSWindow =
                unsafe { &*(ptr as *const objc2_app_kit::NSWindow) };
            nswin.setAlphaValue(alpha);
        }
    }
}

/// Animate the overlay window's alpha from its current value toward
/// `to`, then run `done` on the main thread. A stepper thread (one per
/// fade; fades are rare visibility transitions) ticks at FADE_STEP_MS
/// and aborts as soon as its epoch is superseded by an opposite
/// direction request, which simply starts its own fade from wherever
/// the alpha currently sits — so rapid show/hide flapping converges
/// visually instead of fighting.
fn fade_overlay(app: &tauri::AppHandle, to: f64, done: Option<Box<dyn FnOnce() + Send>>) {
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (app, to, done);
    }
    #[cfg(target_os = "macos")]
    {
        use std::sync::atomic::Ordering;
        let my_epoch = FADE_EPOCH.fetch_add(1, Ordering::AcqRel) + 1;
        FADE_ACTIVE.store(true, Ordering::Release);
        let from = app
            .get_webview_window("overlay")
            .map(|w| overlay_alpha(&w))
            .unwrap_or(1.0);
        let steps = (FADE_DURATION_MS / FADE_STEP_MS).max(1) as u32;
        let app = app.clone();
        std::thread::spawn(move || {
            for i in 1..=steps {
                if FADE_EPOCH.load(Ordering::Acquire) != my_epoch {
                    // Superseded — the newer fade owns the window AND
                    // the active flag; abort without touching either.
                    return;
                }
                let alpha = fade_step(from, to, i, steps);
                let step_app = app.clone();
                let _ = app.run_on_main_thread(move || set_overlay_alpha(&step_app, alpha));
                std::thread::sleep(std::time::Duration::from_millis(FADE_STEP_MS));
            }
            match done {
                Some(done) => {
                    // Ownership re-check AT EXECUTION time on the main
                    // thread: without it, a re-show racing the final
                    // ~15ms of a fade-out lets this zombie `done` run
                    // win.hide() + alpha reset AFTER the new fade-in
                    // seeded alpha 0 — stranding the overlay hidden
                    // under stable detection (change-only emits mean
                    // nothing would reconcile it). Skip if superseded.
                    let _ = app.run_on_main_thread(move || {
                        if FADE_EPOCH.load(Ordering::Acquire) != my_epoch {
                            return;
                        }
                        done();
                        if FADE_EPOCH.load(Ordering::Acquire) == my_epoch {
                            FADE_ACTIVE.store(false, Ordering::Release);
                        }
                    });
                }
                None => FADE_ACTIVE.store(false, Ordering::Release),
            }
        });
    }
}

fn show_overlay(app: &tauri::AppHandle, why: &str) {
    use std::sync::atomic::Ordering;
    if let Some(win) = app.get_webview_window("overlay") {
        // No set_focus: the overlay must never steal focus from the
        // app it floats over.
        let fading_out =
            FADE_ACTIVE.load(Ordering::Acquire) && !FADE_TOWARD_SHOW.load(Ordering::Acquire);
        let _ = win.show();
        if FADE_ACTIVE.load(Ordering::Acquire) && FADE_TOWARD_SHOW.load(Ordering::Acquire) {
            return; // an in-flight fade-in owns the animation
        }
        FADE_TOWARD_SHOW.store(true, Ordering::Release);
        eprintln!("[anymatter:overlay] shown ({why})");
        // Start from fully transparent ONLY for a fresh show: show()
        // itself is instantaneous, so seeding alpha 0 before the first
        // step avoids a one-frame flash at full opacity. When reversing
        // an in-flight fade-out, keep the current alpha — the fade-in
        // continues from wherever the fade-out got to (symmetric with
        // the hide path's reverse-from-current).
        if !fading_out {
            #[cfg(target_os = "macos")]
            set_overlay_alpha(app, 0.0);
        }
        fade_overlay(app, 1.0, None);
    }
}

fn hide_overlay(app: &tauri::AppHandle, why: &str) {
    use std::sync::atomic::Ordering;
    if app
        .get_webview_window("overlay")
        .and_then(|w| w.is_visible().ok())
        .unwrap_or(false)
    {
        let already_fading_out =
            FADE_ACTIVE.load(Ordering::Acquire) && !FADE_TOWARD_SHOW.load(Ordering::Acquire);
        if already_fading_out {
            return;
        }
        FADE_TOWARD_SHOW.store(false, Ordering::Release);
        eprintln!("[anymatter:overlay] hidden ({why})");
        let hide_app = app.clone();
        fade_overlay(
            app,
            0.0,
            Some(Box::new(move || {
                if let Some(win) = hide_app.get_webview_window("overlay") {
                    let _ = win.hide();
                }
                // Reset so the window is never rediscovered at alpha 0
                // by a plain show() that bypasses this module.
                #[cfg(target_os = "macos")]
                set_overlay_alpha(&hide_app, 1.0);
            })),
        );
    }
}

fn overlay_visible(app: &tauri::AppHandle) -> bool {
    app.get_webview_window("overlay")
        .and_then(|w| w.is_visible().ok())
        .unwrap_or(false)
}

/// Level-triggered visibility reconciliation, always executed on the
/// main thread. Reads BOTH inputs live — enabled under `OverlayState`,
/// detected under `DetectServer`, never nested (the detect worker holds
/// `DetectServer` across its emit → this listener → `OverlayState`
/// chain, so nesting the other way round could deadlock) — and
/// converges the window onto `enabled && detected`.
///
/// Why level-triggered rather than acting on the fold's edge actions:
/// window ops dispatched off-main are queued, while menu-driven ones
/// run inline — a queued `show()` can drain after a later inline
/// `hide()`, leaving the overlay stuck visible while disabled. Reading
/// the state at drain time instead of carrying a captured action makes
/// the LATEST fold always win; a stale queued reconciliation simply
/// re-asserts the current truth.
fn reconcile_visibility(app: &tauri::AppHandle) {
    let cb_app = app.clone();
    // Non-blocking enqueue: safe from the detect worker (inside the
    // emit chain) and from the main thread (menu handler).
    let _ = app.run_on_main_thread(move || {
        let enabled_and_margin = cb_app
            .try_state::<OverlayState>()
            .and_then(|s| s.inner.lock().ok().map(|i| (i.enabled, s.margin)));
        let Some((enabled, margin)) = enabled_and_margin else {
            return;
        };
        let status = cb_app
            .try_state::<detect::DetectServer>()
            .map(|s| detect::detect_status(s));
        // Visibility gate (pure — see `gate`): motion = window being
        // manipulated (hidden-while-moving tracking UX); space_hidden =
        // target fullscreen on a non-active space (canJoinAllSpaces must
        // not pin the overlay over unrelated desktops).
        let detected = status
            .as_ref()
            .map(|s| gate(s.detected, s.motion_active, s.space_hidden))
            .unwrap_or(false);
        match (shown(enabled, detected), overlay_visible(&cb_app)) {
            (true, false) => {
                // Anchor before show so a newly shown window never
                // flashes at a stale spot (launch autostart, detect
                // flip, or enable-while-detected all land here).
                if let Some(frame) = status.as_ref().and_then(|s| s.frame.as_ref()) {
                    position_overlay(&cb_app, frame, margin);
                }
                show_overlay(&cb_app, "mail frontmost");
            }
            (false, true) => hide_overlay(&cb_app, "disabled or no mail frontmost"),
            _ => {}
        }
    });
}

/// Move the overlay window to its bottom-right anchor inside `frame`.
/// Logical points, top-left origin — the same space the AX frame
/// arrives in (verified in story #6), so no Y flip, no physical
/// conversion. Deliberately does NOT show the window: positioning a
/// hidden window is harmless, and re-showing is visibility's job (the
/// accepted popover-`app.hide()` edge must keep its current behavior).
fn position_overlay(app: &tauri::AppHandle, frame: &detect::Frame, margin: f64) {
    if let Some(win) = app.get_webview_window("overlay") {
        let (x, y) = bottom_right(frame, margin);
        if let Err(e) = win.set_position(tauri::LogicalPosition::new(x, y)) {
            eprintln!("[anymatter:overlay] set_position failed: {e:?}");
        }
    }
}

/// Detect-feed input: the status listener calls this for every event.
/// Folds visibility AND follows the mail window: detect emits on every
/// ≥0.5pt frame change, so this is the reposition path for moves and
/// resizes alike (push-event cadence, 16ms-coalesced — story #29's
/// AXObserver; the 750ms watchdog is the safety net). Runs inline on the
/// detect worker thread (Tauri delivers listeners synchronously on the
/// emitting thread), which holds `DetectServer` throughout — hence no
/// nested lock acquisition here and only non-blocking dispatches.
pub(crate) fn on_detect_event(app: &tauri::AppHandle, feed: &DetectFeed) {
    let Some(state) = app.try_state::<OverlayState>() else {
        return;
    };
    // No state fold here (story #33): visibility is derived live in
    // reconcile_visibility from the detect server + enable gate, so the
    // event only needs to carry the repositioning forward.
    //
    // Space-membership toggle (story #31), change-only: joining all
    // spaces while the target is fullscreen is what keeps the overlay
    // visible above it; leaving it on anywhere else would pin the
    // overlay over every desktop. Dispatched BEFORE the reconcile's
    // main-thread block — the main queue is FIFO, so the behavior is
    // always configured before any show drains (the set-before-
    // orderFront discipline, enforced by ordering).
    {
        let Ok(mut inner) = state.inner.lock() else {
            return;
        };
        if inner.all_spaces != feed.target_fullscreen {
            inner.all_spaces = feed.target_fullscreen;
            #[cfg(target_os = "macos")]
            {
                let on = inner.all_spaces;
                let sp_app = app.clone();
                let _ = app.run_on_main_thread(move || set_all_spaces(&sp_app, on));
            }
        }
    }
    // Reposition on every frame-bearing event while detected — including
    // (especially) ones with no visibility transition — before any show
    // drains, so a newly shown window never flashes at its old spot.
    // Dispatch is a non-blocking event-loop send, safe under the detect
    // server lock this listener runs inside.
    if feed.detected {
        if let Some(frame) = feed.frame.as_ref() {
            position_overlay(app, frame, state.margin);
        }
    }
    reconcile_visibility(app);
}

/// Tray checkbox input: flips the persisted enable gate; visibility
/// itself is reconciled from live state (enable while a mail client is
/// frontmost shows immediately; disable always hides immediately —
/// user intent).
pub(crate) fn toggle_enabled(app: &tauri::AppHandle) {
    let Some(state) = app.try_state::<OverlayState>() else {
        return;
    };
    // Flip ONLY the enable gate — detection is never stored (a snapshot
    // taken here can be stale by the time the reconcile runs; detect
    // transitions land on the worker thread mid-menu-handler).
    // reconcile_visibility reads detection live instead.
    let enabled = match state.inner.lock() {
        Ok(mut inner) => {
            inner.enabled = !inner.enabled;
            inner.enabled
        }
        Err(_) => return,
    };

    // Persist outside the state lock (disk IO must not block folds).
    save_enabled(&state.data_dir, enabled);

    reconcile_visibility(app);

    // Keep the tray check item in sync with the enable gate; the item
    // is managed during setup so it stays reachable here.
    match app.try_state::<tauri::menu::CheckMenuItem<tauri::Wry>>() {
        Some(item) => {
            if let Err(e) = item.set_checked(enabled) {
                eprintln!("[anymatter] set_checked failed: {e:?}");
            }
        }
        None => eprintln!("[anymatter] overlay check menu item unavailable"),
    }
}

/// Minimal slice of the detect status payload: `DetectStatus` itself is
/// Serialize-only (frontend-facing), so the listener deserializes just
/// the fields it needs; unknown fields are ignored. `frame` rides the
/// same feed (present exactly while a mail client is detected).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DetectFeed {
    detected: bool,
    frame: Option<detect::Frame>,
    /// Target is in native fullscreen (story #31) — drives the dynamic
    /// canJoinAllSpaces toggle before any show reconciles. Defaulted:
    /// an older/odd payload without it reads as "not fullscreen" (the
    /// safe no-toggle state), and the guard + next emit self-heal.
    #[serde(default)]
    target_fullscreen: bool,
}

/// Register the `detect://status` listener at setup. Detect emits an
/// initial status on watch registration, so a launch with the flag
/// enabled shows the overlay with no user interaction.
pub(crate) fn spawn_detect_listener(app: &tauri::AppHandle) {
    let app = app.clone();
    let handler_app = app.clone();
    // The id is deliberately dropped without unlistening: tauri's ids
    // are not RAII guards and the listener must live for the app's
    // lifetime (same intent as detect's deliberately leaked observer
    // token).
    let _ = app.listen(
        DETECT_STATUS_EVENT,
        move |event| match serde_json::from_str::<DetectFeed>(event.payload()) {
            Ok(feed) => on_detect_event(&handler_app, &feed),
            Err(e) => eprintln!("[anymatter:overlay] unparseable detect payload: {e}"),
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    static DIR_SEQ: AtomicU32 = AtomicU32::new(0);

    // ---- fade_step (alpha lerp) ----

    #[test]
    fn fade_step_endpoints_and_midpoints() {
        // Fade in 0→1 over 4 steps: endpoints exact, interior linear.
        assert_eq!(fade_step(0.0, 1.0, 0, 4), 0.0);
        assert!((fade_step(0.0, 1.0, 1, 4) - 0.25).abs() < 1e-9);
        assert!((fade_step(0.0, 1.0, 2, 4) - 0.5).abs() < 1e-9);
        assert_eq!(fade_step(0.0, 1.0, 4, 4), 1.0);
        // Fade out 1→0 mirrors it.
        assert_eq!(fade_step(1.0, 0.0, 4, 4), 0.0);
        assert!((fade_step(1.0, 0.0, 1, 4) - 0.75).abs() < 1e-9);
    }

    #[test]
    fn fade_step_zero_steps_lands_on_target() {
        // Degenerate n=0 must not divide by zero and must land at the
        // target — a caller asking for an instant transition gets one.
        assert_eq!(fade_step(0.3, 0.9, 0, 0), 0.9);
        assert_eq!(fade_step(0.9, 0.3, 7, 0), 0.3);
    }

    // ---- visibility gate (story #29 motion, story #31 space_hidden) ----

    #[test]
    fn gate_requires_detected_at_rest_on_active_space() {
        assert!(gate(true, false, false));
    }

    #[test]
    fn gate_blocks_on_motion_or_space_hidden_or_undetected() {
        assert!(!gate(false, false, false));
        assert!(!gate(true, true, false));
        assert!(!gate(true, false, true));
        assert!(!gate(true, true, true));
    }

    // ---- enable flag file ----

    fn temp_data_dir() -> PathBuf {
        let n = DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("anymatter-overlay-test-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn enabled_flag_round_trips() {
        let dir = temp_data_dir();
        // The dir itself doesn't exist yet: save must create it.
        save_enabled(&dir, true);
        assert!(dir.join(ENABLED_FLAG).exists());
        assert!(load_enabled(&dir));
        save_enabled(&dir, false);
        assert!(!load_enabled(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn enabled_flag_missing_means_disabled() {
        let dir = temp_data_dir();
        assert!(!load_enabled(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- margin file ----

    #[test]
    fn margin_missing_or_garbage_falls_back_to_default() {
        let dir = temp_data_dir();
        assert_eq!(load_margin(&dir), DEFAULT_MARGIN);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(MARGIN_FILE), "not-a-number").unwrap();
        assert_eq!(load_margin(&dir), DEFAULT_MARGIN);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn margin_round_trips_through_file() {
        let dir = temp_data_dir();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(MARGIN_FILE), "35").unwrap();
        assert_eq!(load_margin(&dir), 35.0);
        std::fs::write(dir.join(MARGIN_FILE), "  12.5\n").unwrap();
        assert_eq!(load_margin(&dir), 12.5);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn margin_negative_clamps_to_zero() {
        let dir = temp_data_dir();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(MARGIN_FILE), "-5").unwrap();
        assert_eq!(load_margin(&dir), 0.0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn margin_nonfinite_falls_back_to_default() {
        // f64::from_str accepts these — they are parse "successes" that
        // must still be treated as garbage (inf would pin the overlay
        // top-left via the clamp).
        let dir = temp_data_dir();
        std::fs::create_dir_all(&dir).unwrap();
        for raw in ["inf", "-inf", "infinity", "NaN", "nan", "1e999"] {
            std::fs::write(dir.join(MARGIN_FILE), raw).unwrap();
            assert_eq!(load_margin(&dir), DEFAULT_MARGIN, "raw = {raw}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- bottom_right positioning ----

    fn frame(x: f64, y: f64, width: f64, height: f64) -> detect::Frame {
        detect::Frame {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn bottom_right_standard_window() {
        // Mail window at (100, 50), 1200×800, margin 20: literals pin
        // the formula against constant/mutation swaps.
        let (x, y) = bottom_right(&frame(100.0, 50.0, 1200.0, 800.0), 20.0);
        assert_eq!((x, y), (960.0, 670.0));
    }

    #[test]
    fn bottom_right_zero_margin_flush_corner() {
        let (x, y) = bottom_right(&frame(0.0, 0.0, 1000.0, 700.0), 0.0);
        assert_eq!(x, 1000.0 - OVERLAY_WIDTH);
        assert_eq!(y, 700.0 - OVERLAY_HEIGHT);
    }

    #[test]
    fn bottom_right_negative_origin_window() {
        // Partly off-screen top-left: frame coords go negative, the math
        // must not (same space, no flipping).
        let (x, y) = bottom_right(&frame(-200.0, -100.0, 1200.0, 800.0), 20.0);
        assert_eq!(x, -200.0 + 1200.0 - OVERLAY_WIDTH - 20.0);
        assert_eq!(y, -100.0 + 800.0 - OVERLAY_HEIGHT - 20.0);
        // Still inside the window.
        assert!(x >= -200.0 && x + OVERLAY_WIDTH <= -200.0 + 1200.0);
        assert!(y >= -100.0 && y + OVERLAY_HEIGHT <= -100.0 + 800.0);
    }

    #[test]
    fn bottom_right_clamps_when_margin_overflows_window() {
        // Window barely bigger than the overlay: the raw anchor lands
        // above/left of the window origin and clamps to it.
        let (x, y) = bottom_right(
            &frame(0.0, 0.0, OVERLAY_WIDTH + 10.0, OVERLAY_HEIGHT + 10.0),
            20.0,
        );
        assert_eq!((x, y), (0.0, 0.0));
    }

    #[test]
    fn bottom_right_clamps_window_smaller_than_overlay() {
        // Tiny window: overlay pins to the window origin (max == min,
        // never an inverted clamp range).
        let (x, y) = bottom_right(&frame(40.0, 60.0, 100.0, 80.0), 20.0);
        assert_eq!((x, y), (40.0, 60.0));
    }

    #[test]
    fn bottom_right_margin_is_honored_per_axis() {
        let base = bottom_right(&frame(0.0, 0.0, 2000.0, 2000.0), 0.0);
        let margined = bottom_right(&frame(0.0, 0.0, 2000.0, 2000.0), 64.0);
        assert_eq!(base.0 - margined.0, 64.0);
        assert_eq!(base.1 - margined.1, 64.0);
    }

    #[test]
    fn bottom_right_negative_margin_stays_inside_window() {
        // Only a negative margin can push the raw anchor past the UPPER
        // bound; the clamp must keep the overlay inside the window.
        let (x, y) = bottom_right(&frame(0.0, 0.0, 1000.0, 700.0), -50.0);
        assert_eq!((x, y), (1000.0 - OVERLAY_WIDTH, 700.0 - OVERLAY_HEIGHT));
    }

    #[test]
    fn bottom_right_exact_size_and_boundary_margins() {
        // Frame exactly overlay-sized: the only valid position is the
        // origin, with or without margin.
        let f = frame(5.0, 7.0, OVERLAY_WIDTH, OVERLAY_HEIGHT);
        assert_eq!(bottom_right(&f, 0.0), (5.0, 7.0));
        assert_eq!(bottom_right(&f, 1.0), (5.0, 7.0));
        // Margin exactly consumes the horizontal slack: raw == min, no
        // clamp needed.
        let (x, _) = bottom_right(&frame(0.0, 0.0, 1000.0, 2000.0), 1000.0 - OVERLAY_WIDTH);
        assert_eq!(x, 0.0);
        // Zero-area frame: degenerate, must not panic, pins to origin.
        assert_eq!(bottom_right(&frame(9.0, 11.0, 0.0, 0.0), 20.0), (9.0, 11.0));
    }

    #[test]
    fn bottom_right_always_inside_and_anchored() {
        // Invariant form of the acceptance criteria: for any frame and
        // margin, the result is inside the window AND as bottom-right
        // as the margin allows.
        let frames = [
            (100.0, 50.0, 1200.0, 800.0),
            (-200.0, -100.0, 1200.0, 800.0),
            (0.0, 0.0, OVERLAY_WIDTH, OVERLAY_HEIGHT),
            (40.0, 60.0, 100.0, 80.0),
            (0.0, 0.0, 0.0, 0.0),
            (12.5, -7.5, 333.0, 161.0),
        ];
        for (fx, fy, fw, fh) in frames {
            for m in [0.0, 1.0, 20.0, 680.0, 10_000.0] {
                let f = frame(fx, fy, fw, fh);
                let (x, y) = bottom_right(&f, m);
                assert!(
                    x >= fx && y >= fy,
                    "before origin: ({x},{y}) vs ({fx},{fy}) m={m}"
                );
                // Containment is only achievable when the window is at
                // least overlay-sized; smaller windows pin to origin
                // (pinned separately below).
                if fw >= OVERLAY_WIDTH && fh >= OVERLAY_HEIGHT {
                    assert!(
                        x + OVERLAY_WIDTH <= fx + fw && y + OVERLAY_HEIGHT <= fy + fh,
                        "overflow: ({x},{y}) m={m}"
                    );
                } else {
                    assert_eq!(
                        (x, y),
                        (fx, fy),
                        "smaller-than-overlay frame must pin to origin, m={m}"
                    );
                }
                assert!(
                    x >= fx + fw - OVERLAY_WIDTH - m && y >= fy + fh - OVERLAY_HEIGHT - m,
                    "not bottom-right-anchored: ({x},{y}) m={m}"
                );
            }
        }
    }

    // ---- DetectFeed DTO ----

    #[test]
    fn feed_parses_detected_with_frame() {
        let feed: DetectFeed = serde_json::from_str(
            r#"{"detected":true,"frame":{"x":10,"y":20,"width":30,"height":40}}"#,
        )
        .expect("payload with frame must parse");
        assert!(feed.detected);
        let f = feed.frame.expect("frame present");
        assert_eq!((f.x, f.y, f.width, f.height), (10.0, 20.0, 30.0, 40.0));
    }

    #[test]
    fn feed_parses_without_frame_and_ignores_unknown_fields() {
        let feed: DetectFeed =
            serde_json::from_str(r#"{"detected":false,"phase":"watching","appName":"Mail"}"#)
                .expect("payload without frame must parse");
        assert!(!feed.detected);
        assert!(feed.frame.is_none());
    }

    #[test]
    fn feed_rejects_missing_detected() {
        // `detected` is the load-bearing field; a payload without it
        // must fail loudly, not default.
        assert!(serde_json::from_str::<DetectFeed>(
            r#"{"frame":{"x":0,"y":0,"width":1,"height":1}}"#
        )
        .is_err());
    }

    #[test]
    fn feed_explicit_frame_null_is_none() {
        let feed: DetectFeed = serde_json::from_str(r#"{"detected":true,"frame":null}"#).unwrap();
        assert!(feed.detected);
        assert!(feed.frame.is_none());
    }
}
