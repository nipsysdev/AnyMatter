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
//! Interaction (story #10): the rail window is a NONACTIVATING NSPanel
//! — clicks are delivered and handled while AnyMatter never ACTIVATES
//! (menu bar and cmd-tab order stay with the mail client). A click on
//! the rail DOES take window key status from the mail client (product
//! decision 2026-08-20: accepted trade — it lets the webview host
//! complex UI with normal focus/key semantics, no forwarding hacks).
//! Because the rail lives OUTSIDE the mail window (#34 geometry), the
//! whole rail window is the interactive region; text input stays out
//! of it entirely (high window levels layer the system IME behind us)
//! and belongs to normal-level panel windows in later stories.
//!
//! Positioning anchors the rail OUTSIDE the detected mail client's
//! window frame (story #34, replacing story #8's in-window card): a
//! slim vertical bar beside the window, vertically centered on it —
//! RIGHT when the containing display has room, else LEFT, else hidden
//! ("no space beside, no rail": maximized and fullscreen windows read
//! as expected absence, not breakage). The display layout is read on
//! the main thread (multi-display correct: the display CONTAINING the
//! window, not just the primary). The same detect events that drive
//! visibility carry the frame; interactive moves/resizes go through
//! the motion protocol instead — hidden while dragged (story #29's
//! AXObserver + follow fast path), re-anchored and re-shown at rest
//! with the drag button released (the 750ms watchdog is only the
//! safety net). One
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

/// Rail window size in logical points (story #34) — must mirror the
/// `overlay` window entry in tauri.conf.json (width 48, height 240).
/// ~48pt is the spike-agreed rail width; the height fits a handful of
/// 32pt icon slots with gaps, centered by the frontend.
const RAIL_WIDTH: f64 = 48.0;
const RAIL_HEIGHT: f64 = 240.0;

/// Default gap between the mail window's edge and the rail, in points.
const DEFAULT_MARGIN: f64 = 12.0;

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
/// treated as garbage too — inf would wedge the side-selection test
/// (never satisfiable) and hide the rail. Negatives clamp to 0 — the
/// rail gap has no meaning below zero.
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

// ---- pure rail geometry (story #34) ----

/// Logical bounds of one display: top-left origin, points — the same
/// coordinate space as `detect::Frame` (AX top-left points == Tauri
/// logical), so window-in-display math needs no flipping or scaling.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DisplayBounds {
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) width: f64,
    pub(crate) height: f64,
}

impl DisplayBounds {
    fn right(&self) -> f64 {
        self.x + self.width
    }

    fn bottom(&self) -> f64 {
        self.y + self.height
    }

    /// Intersection area with a window frame (0.0 when disjoint).
    fn intersection_area(&self, f: &detect::Frame) -> f64 {
        let w = (self.right().min(f.x + f.width) - self.x.max(f.x)).max(0.0);
        let h = (self.bottom().min(f.y + f.height) - self.y.max(f.y)).max(0.0);
        w * h
    }
}

/// The display containing `frame`: the one with the largest intersection
/// area (windows legitimately span displays; the dominant one owns the
/// rail — never "just the primary"). `None` when `displays` is empty or
/// the frame is disjoint from all of them (fail closed: no display
/// knowledge → no anchor → no rail). Pure — fed from
/// `available_monitors` at call time on the main thread.
pub(crate) fn containing_display(
    frame: &detect::Frame,
    displays: &[DisplayBounds],
) -> Option<DisplayBounds> {
    displays
        .iter()
        .copied()
        .max_by(|a, b| {
            a.intersection_area(frame)
                .total_cmp(&b.intersection_area(frame))
        })
        .filter(|d| d.intersection_area(frame) > 0.0)
}

/// Rail anchor (story #34): the rail window's top-left position, or
/// `None` when NEITHER side of the window has `rail_width + margin` of
/// room inside `display` — maximized/fullscreen windows (PO-approved
/// semantics: "no space beside, no rail"; the fullscreen case is the
/// same rule, not a special case). On a fit the rail sits fully OUTSIDE
/// the window: its near edge `margin` from the window's edge, RIGHT
/// preferred, LEFT fallback. Vertically centered on the window's
/// center, clamped within the display. Pure: no window/monitor IO.
pub(crate) fn rail_anchor(
    frame: &detect::Frame,
    display: &DisplayBounds,
    rail_width: f64,
    rail_height: f64,
    margin: f64,
) -> Option<(f64, f64)> {
    let room_right = display.right() - (frame.x + frame.width);
    let room_left = frame.x - display.x;
    let x = if room_right >= rail_width + margin {
        frame.x + frame.width + margin
    } else if room_left >= rail_width + margin {
        frame.x - margin - rail_width
    } else {
        return None;
    };
    // Centered on the window's center, clamped to the display. A
    // display shorter than the rail pins to its top edge — the
    // `max(0.0)` keeps the clamp range valid (never inverted, never a
    // panic).
    let y_max = display.y + (display.height - rail_height).max(0.0);
    let y = (frame.y + frame.height / 2.0 - rail_height / 2.0).clamp(display.y, y_max);
    Some((x, y))
}

pub(crate) struct OverlayState {
    pub(crate) inner: Mutex<OverlayInner>,
    pub(crate) data_dir: PathBuf,
    /// Gap between the mail window's edge and the rail, in points,
    /// loaded once at setup from `overlay.margin` (hand-edited; disk IO
    /// stays out of the event path).
    pub(crate) margin: f64,
}

// ---- tauri-facing drivers ----

pub(crate) fn apply_overlay_treatment(window: &tauri::WebviewWindow) {
    // Rail shape (story #34): assert the exact logical size at creation.
    // tauri.conf.json carries the same logical 48×240, but an explicit
    // set_size pins it even if a config-derived size could ever land
    // physical on a scaled display.
    if let Err(e) = window.set_size(tauri::LogicalSize::new(RAIL_WIDTH, RAIL_HEIGHT)) {
        eprintln!("[anymatter:overlay] set_size failed: {e:?}");
    }
    #[cfg(target_os = "macos")]
    {
        // Native frosted material (story #11 slice): same Popover
        // material + Active state as the tray popover (ui/popover.rs)
        // so both AnyMatter surfaces read as one family. Active (not
        // FollowWindow) because the rail is usually NOT key —
        // FollowWindow would flatten the blur whenever the mail client
        // holds focus. CSS can't reproduce this: backdrop-filter inside
        // WKWebView cannot see other apps' windows behind it. Applied
        // BEFORE the panel swizzle, mirroring the popover's
        // vibrancy-then-window-config order; the corner radius comes
        // from the effect view (12pt, popover-identical). Pairs with
        // the overlay window's `shadow: true` (tauri.conf.json) for
        // the native floating-panel shadow — the opaque content the
        // shadow composites from IS the effect view, so the CSS must
        // stay transparent outside its 12pt radius.
        use window_vibrancy::{apply_vibrancy, NSVisualEffectMaterial, NSVisualEffectState};
        if let Err(e) = apply_vibrancy(
            window,
            NSVisualEffectMaterial::Popover,
            Some(NSVisualEffectState::Active),
            Some(12.0),
        ) {
            eprintln!("[anymatter:overlay] apply_vibrancy failed: {e:?}");
        }

        use objc2::ClassType;
        if let Ok(ptr) = window.ns_window() {
            // Clicks without activating (story #10): the rail window
            // becomes an NSPanel wearing the NonactivatingPanel style
            // mask — mouse events are delivered and handled while the
            // owning app never activates (menu bar and cmd-tab stay
            // with the mail client). The isa-swizzle (object_setClass)
            // is the same technique tauri-nspanel's to_panel() ships
            // (EcoPaste, lume): NSPanel is a style-mask-driven NSWindow
            // subclass with the same instance layout. FOCUS NOTE
            // (product decision 2026-08-20): a click on the rail DOES
            // take window key status from the mail client — accepted
            // trade so the webview can host arbitrarily complex UI
            // with normal focus/key semantics and no forwarding hacks
            // (an earlier sendEvent + CGEventPostToPid keystroke
            // forwarding experiment worked but kept the panel key
            // while mail typed — inconsistent state, residual-key
            // side effects; rejected). Runs ONCE here, at creation,
            // before any orderFront — the set-before-orderFront rule.
            // SAFETY: ptr is the app-owned NSWindow raw handle from
            // ns_window(); the deref borrows it for this main-thread
            // setup block only.
            let obj: &objc2::runtime::AnyObject =
                unsafe { &*(ptr as *const objc2::runtime::AnyObject) };
            // SAFETY: object_setClass to NSPanel — a style-mask-driven
            // NSWindow subclass that adds no ivars (same instance
            // layout; the tauri-nspanel/EcoPaste precedent; the
            // objc2 debug assert on instance size would fire
            // otherwise). Runs once at creation, main thread.
            unsafe { objc2::runtime::AnyObject::set_class(obj, objc2_app_kit::NSPanel::class()) };
            // SAFETY: the isa now IS NSPanel (swizzle above), so the
            // reference cast is sound; same main-thread scope.
            let panel: &objc2_app_kit::NSPanel =
                unsafe { &*(ptr as *const objc2_app_kit::NSPanel) };
            panel.setStyleMask(
                panel.styleMask() | objc2_app_kit::NSWindowStyleMask::NonactivatingPanel,
            );
            // Key status only when a clicked control needs it — keeps
            // gratuitous key-taking low without fighting the window
            // server (which reroutes keyboard to the clicked panel
            // regardless; see the FOCUS NOTE above).
            panel.setBecomesKeyOnlyIfNeeded(true);
            // NSPanel auto-hide semantics would vanish the rail on app
            // DEACTIVATION (i.e. whenever the mail app is frontmost,
            // which is the only time the rail shows) — assert OFF via
            // the typed binding (generated/NSWindow.rs under the
            // NSWindow feature; an earlier claim here that it was
            // absent was wrong — it lives on NSWindow, not NSPanel).
            panel.setHidesOnDeactivate(false);
            // Pin NSWindow hide semantics EXPLICITLY: the popover's
            // blur path dismisses via app.hide(), which hides exactly
            // the windows whose canHide is set — NSPanel defaults
            // differ, so keep the existing (accepted-edge) behavior of
            // the rail hiding along with the app.
            panel.setCanHide(true);
            panel.setLevel(objc2_app_kit::NSFloatingWindowLevel);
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
            let behavior = panel.collectionBehavior()
                | objc2_app_kit::NSWindowCollectionBehavior::FullScreenAuxiliary;
            panel.setCollectionBehavior(behavior);
        }

        // Story #10: whole-window click-through is GONE. The rail is
        // anchored OUTSIDE the mail window (#34), so the entire rail
        // window is the interactive region — no per-region
        // hit-testing for this cut (that machinery becomes relevant
        // only if a future overlay ever overlaps mail content).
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
/// cmd-tab flip (~7 display frames at 60Hz).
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
/// the sane default for a window nobody faded yet). Main thread only
/// (NSWindow property read — same discipline as `set_overlay_alpha`;
/// every current caller runs inside a run_on_main_thread closure).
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
                    let rc_app = app.clone();
                    let _ = app.run_on_main_thread(move || {
                        if FADE_EPOCH.load(Ordering::Acquire) != my_epoch {
                            return;
                        }
                        done();
                        if FADE_EPOCH.load(Ordering::Acquire) == my_epoch {
                            FADE_ACTIVE.store(false, Ordering::Release);
                            // Self-heal (2026-08-22): reconciles fire
                            // only on change-only emits, so any
                            // reconcile lost to a silent path strands
                            // the overlay until the next emit. One
                            // level-triggered re-reconcile after every
                            // completing fade bounds that class of bug
                            // at one fade duration instead of forever.
                            // (Terminates: in a stable state the
                            // reconcile is a no-op and starts no fade.)
                            reconcile_visibility(&rc_app);
                        }
                    });
                }
                None => {
                    // Same epoch ownership as the Some branch — the
                    // stepper thread's tail previously cleared ACTIVE
                    // UNCONDITIONALLY: a superseded fade-in could
                    // clear the flag out from under the live fade-out
                    // (bookkeeping-only race, but wrong). The check AND
                    // the clear run on the main thread (2026-08-22
                    // review): a stepper-thread check-then-act could
                    // interleave with a new fade's epoch bump +
                    // ACTIVE=true between the two, leaving ACTIVE
                    // falsely false mid-fade; main-thread serialization
                    // closes the window (all other writers are main).
                    let rh_app = app.clone();
                    let _ = app.run_on_main_thread(move || {
                        if FADE_EPOCH.load(Ordering::Acquire) != my_epoch {
                            return;
                        }
                        FADE_ACTIVE.store(false, Ordering::Release);
                        reconcile_visibility(&rh_app);
                    });
                }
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

// Pure reconcile decision (unit-tested): given the gate wants show,
// the window's current visibility, and whether a fade-out is
// mid-flight, decide the action. The (true, true) case is NOT always
// a no-op — a window mid-fade-OUT is still is_visible, and leaving it
// alone strands the overlay hidden when the fade completes (the
// menu-dismiss strand, 2026-08-22).
#[derive(PartialEq, Eq, Debug)]
enum VisAction {
    Show,
    Hide,
    None,
}

fn vis_action(show_wanted: bool, visible: bool, fade_out_in_flight: bool) -> VisAction {
    match (show_wanted, visible) {
        (true, false) => VisAction::Show,
        (true, true) => {
            if fade_out_in_flight {
                VisAction::Show
            } else {
                VisAction::None
            }
        }
        (false, true) => VisAction::Hide,
        (false, false) => VisAction::None,
    }
}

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
        // Rail anchoring (story #34): re-anchor on EVERY frame-bearing
        // event, in the same main-thread closure as the show below —
        // strictly ordered, so a shown window can never flash at a
        // stale spot (launch autostart, detect flip, and the follow
        // path all land here). A window with no side room anchors
        // nowhere; `anchored` therefore doubles as a visibility gate
        // (maximized/fullscreen → "no space beside, no rail").
        let anchored = status
            .as_ref()
            .and_then(|s| s.frame.as_ref())
            .map(|frame| position_overlay(&cb_app, frame, margin))
            .unwrap_or(false);
        // Visibility gate (pure — see `gate`): motion = window being
        // manipulated (hidden-while-moving tracking UX); space_hidden =
        // target fullscreen on a non-active space (canJoinAllSpaces must
        // not pin the overlay over unrelated desktops). `anchored` adds
        // the story #34 side-space rule.
        let detected = status
            .as_ref()
            .map(|s| gate(s.detected, s.motion_active, s.space_hidden) && anchored)
            .unwrap_or(false);
        // Mid-hide reversal (live-found 2026-08-22): a press/release
        // FASTER than the 120ms fade-out (a context-menu dismiss click)
        // released the gate while the window was still is_visible
        // mid-fade — (true, true) read as "already shown" and the
        // reconcile no-op'd; the fade then finished with win.hide() and
        // nothing ever re-shows (reconciles fire only on change-only
        // emits). Visible + fade-out-in-flight therefore means "dying,
        // reverse it", not "shown".
        let fade_out_in_flight = {
            use std::sync::atomic::Ordering;
            FADE_ACTIVE.load(Ordering::Acquire) && !FADE_TOWARD_SHOW.load(Ordering::Acquire)
        };
        match vis_action(
            shown(enabled, detected),
            overlay_visible(&cb_app),
            fade_out_in_flight,
        ) {
            VisAction::Show => show_overlay(&cb_app, "mail frontmost, rail anchored"),
            VisAction::Hide => hide_overlay(
                &cb_app,
                "disabled, no mail frontmost, moving, or no side room",
            ),
            VisAction::None => {}
        }
    });
}

/// Display layout, live from `available_monitors` (physical px per
/// monitor), converted into the shared logical point space by each
/// monitor's own scale factor — the same space the AX frame arrives in.
/// MAIN THREAD ONLY: this is an event-loop query, and blocking on it
/// from the detect worker (inside the detect-server lock) could
/// deadlock against a reconcile already holding that lock.
fn display_bounds(app: &tauri::AppHandle) -> Vec<DisplayBounds> {
    app.available_monitors()
        .map(|monitors| {
            monitors
                .iter()
                .map(|m| {
                    let sf = m.scale_factor();
                    DisplayBounds {
                        x: m.position().x as f64 / sf,
                        y: m.position().y as f64 / sf,
                        width: m.size().width as f64 / sf,
                        height: m.size().height as f64 / sf,
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Move the overlay window to its rail anchor beside `frame` (story
/// #34). Returns whether a side fit: `false` means there is no
/// out-of-bounds room beside the window and the caller must hide the
/// rail. MAIN THREAD ONLY (monitor query; see `display_bounds`).
/// Logical points, top-left origin — the same space the AX frame
/// arrives in (verified in story #6), so no Y flip, no physical
/// conversion. Deliberately does NOT show the window: positioning a
/// hidden window is harmless, and re-showing is visibility's job (the
/// accepted popover-`app.hide()` edge must keep its current behavior).
fn position_overlay(app: &tauri::AppHandle, frame: &detect::Frame, margin: f64) -> bool {
    let Some(win) = app.get_webview_window("overlay") else {
        return false;
    };
    let display = containing_display(frame, &display_bounds(app));
    match display.and_then(|d| rail_anchor(frame, &d, RAIL_WIDTH, RAIL_HEIGHT, margin)) {
        Some((x, y)) => {
            if let Err(e) = win.set_position(tauri::LogicalPosition::new(x, y)) {
                eprintln!("[anymatter:overlay] set_position failed: {e:?}");
            }
            true
        }
        None => false,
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
    // event only needs to carry the space-membership toggle forward.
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
    // Repositioning and visibility land together in the ONE main-thread
    // reconcile closure (story #34): the rail geometry needs the monitor
    // layout, and `available_monitors` is an event-loop query — blocking
    // on it from this worker thread, under the detect-server lock the
    // emit chain holds, could deadlock against a reconcile already
    // waiting for that lock. The closure re-reads frame + detection
    // LIVE from the detect server (level-triggered), so nothing needs
    // forwarding from the emitted payload.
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
/// the fields it needs; unknown fields are ignored. Story #34 slimmed
/// this to the space-membership driver only — everything else (frame,
/// motion, detection) is re-read LIVE from the detect server inside the
/// main-thread reconcile, so forwarding it through the payload would
/// only invite staleness.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DetectFeed {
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

    // ---- vis_action (reconcile decision incl. mid-hide reversal) ----

    #[test]
    fn vis_action_shows_hidden_window_when_gate_open() {
        assert_eq!(vis_action(true, false, false), VisAction::Show);
        // Fade state irrelevant when the window is outright hidden.
        assert_eq!(vis_action(true, false, true), VisAction::Show);
    }

    #[test]
    fn vis_action_hides_visible_window_when_gate_closed() {
        assert_eq!(vis_action(false, true, false), VisAction::Hide);
    }

    #[test]
    fn vis_action_noops_on_stable_states() {
        // Stably shown: gate open, visible, nothing fading out.
        assert_eq!(vis_action(true, true, false), VisAction::None);
        // Stably hidden: gate closed, window hidden.
        assert_eq!(vis_action(false, false, true), VisAction::None);
    }

    #[test]
    fn vis_action_reverses_a_mid_hide_fade() {
        // THE MENU-DISMISS STRAND (live 2026-08-22): gate re-opened by
        // a fast release while the 120ms fade-out still had the window
        // is_visible — (true, true) must SHOW (reverse), not no-op.
        assert_eq!(vis_action(true, true, true), VisAction::Show);
    }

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

    // ---- rail geometry (story #34) ----

    fn frame(x: f64, y: f64, width: f64, height: f64) -> detect::Frame {
        detect::Frame {
            x,
            y,
            width,
            height,
        }
    }

    fn display(x: f64, y: f64, width: f64, height: f64) -> DisplayBounds {
        DisplayBounds {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn rail_anchors_right_when_room_fits() {
        // Mail window at (100,50) 1200×800 on a 1920×1080 display,
        // margin 12: right room 620 ≥ 60 → RIGHT; near edge 12 from the
        // window's right edge; centered on the window's center (450) →
        // y = 450 − 120. Literals pin the formula against constant and
        // mutation swaps.
        let (x, y) = rail_anchor(
            &frame(100.0, 50.0, 1200.0, 800.0),
            &display(0.0, 0.0, 1920.0, 1080.0),
            48.0,
            240.0,
            12.0,
        )
        .expect("right room fits");
        assert_eq!((x, y), (1312.0, 330.0));
    }

    #[test]
    fn rail_prefers_right_when_both_sides_fit() {
        let (x, _) = rail_anchor(
            &frame(560.0, 50.0, 800.0, 800.0),
            &display(0.0, 0.0, 1920.0, 1080.0),
            48.0,
            240.0,
            12.0,
        )
        .expect("both sides fit");
        assert_eq!(x, 560.0 + 800.0 + 12.0);
    }

    #[test]
    fn rail_flips_left_when_right_is_blocked() {
        // Window pinned to the display's right edge (20pt room < 60):
        // the rail mirrors to the left side, its near edge 12 from the
        // window's left edge.
        let (x, y) = rail_anchor(
            &frame(1860.0, 50.0, 40.0, 800.0),
            &display(0.0, 0.0, 1920.0, 1080.0),
            48.0,
            240.0,
            12.0,
        )
        .expect("left room fits");
        assert_eq!(x, 1860.0 - 12.0 - 48.0);
        assert_eq!(y, 330.0);
    }

    #[test]
    fn rail_hidden_when_neither_side_fits() {
        // Maximized window: fills the display → no room anywhere.
        // Fullscreen is the same rule, not a special case.
        assert!(rail_anchor(
            &frame(0.0, 0.0, 1920.0, 1080.0),
            &display(0.0, 0.0, 1920.0, 1080.0),
            48.0,
            240.0,
            12.0,
        )
        .is_none());
        // Near-maximized: slivers on both sides, each < rail+margin.
        assert!(rail_anchor(
            &frame(30.0, 0.0, 1860.0, 1080.0),
            &display(0.0, 0.0, 1920.0, 1080.0),
            48.0,
            240.0,
            12.0,
        )
        .is_none());
    }

    #[test]
    fn rail_boundary_room_is_inclusive() {
        // Exactly rail_width + margin on the right: fits, flush to the
        // display edge (window right edge 1860, +margin 12, +width 48
        // = 1920).
        let (x, _) = rail_anchor(
            &frame(0.0, 50.0, 1860.0, 800.0),
            &display(0.0, 0.0, 1920.0, 1080.0),
            48.0,
            240.0,
            12.0,
        )
        .expect("exact fit must fit");
        assert_eq!(x, 1872.0);
        // One point short on BOTH sides (59/59): hidden.
        assert!(rail_anchor(
            &frame(59.0, 50.0, 1802.0, 800.0),
            &display(0.0, 0.0, 1920.0, 1080.0),
            48.0,
            240.0,
            12.0,
        )
        .is_none());
        // Exactly 60 on the left (right has 58): LEFT, flush to the
        // display's left edge.
        let (x, _) = rail_anchor(
            &frame(60.0, 50.0, 1802.0, 800.0),
            &display(0.0, 0.0, 1920.0, 1080.0),
            48.0,
            240.0,
            12.0,
        )
        .expect("exact left fit must fit");
        assert_eq!(x, 0.0);
    }

    #[test]
    fn rail_vertical_clamp_at_display_top() {
        // Window mostly above a display offset down the screen: the
        // centered position would start above the display → clamped.
        let (_, y) = rail_anchor(
            &frame(100.0, 0.0, 800.0, 100.0),
            &display(0.0, 200.0, 1920.0, 1080.0),
            48.0,
            240.0,
            12.0,
        )
        .expect("room fits");
        assert_eq!(y, 200.0);
    }

    #[test]
    fn rail_vertical_clamp_at_display_bottom() {
        // Window centered near the display's bottom: y would overflow
        // (1040 − 120 = 920 > 1080 − 240) → clamped to 840.
        let (_, y) = rail_anchor(
            &frame(100.0, 640.0, 800.0, 800.0),
            &display(0.0, 0.0, 1920.0, 1080.0),
            48.0,
            240.0,
            12.0,
        )
        .expect("room fits");
        assert_eq!(y, 840.0);
    }

    #[test]
    fn rail_display_shorter_than_rail_pins_to_top() {
        // Degenerate display (100pt tall < 240pt rail): the clamp range
        // stays valid — pin to the display top, never a panic.
        let (_, y) = rail_anchor(
            &frame(50.0, 0.0, 400.0, 100.0),
            &display(0.0, 0.0, 800.0, 100.0),
            48.0,
            240.0,
            12.0,
        )
        .expect("room fits");
        assert_eq!(y, 0.0);
    }

    #[test]
    fn rail_zero_margin_sits_flush_against_window() {
        let (x, _) = rail_anchor(
            &frame(100.0, 50.0, 1200.0, 800.0),
            &display(0.0, 0.0, 1920.0, 1080.0),
            48.0,
            240.0,
            0.0,
        )
        .expect("room fits");
        assert_eq!(x, 1300.0);
        // Mirrored: pinned to the display's right edge with 0 room
        // there → LEFT flush against the window's left edge.
        let (x, _) = rail_anchor(
            &frame(1872.0, 50.0, 48.0, 800.0),
            &display(0.0, 0.0, 1920.0, 1080.0),
            48.0,
            240.0,
            0.0,
        )
        .expect("left room fits");
        assert_eq!(x, 1872.0 - 48.0);
    }

    #[test]
    fn rail_zero_size_frame_anchors_on_center_point() {
        // Degenerate zero-area frame: center is the point itself; the
        // side test reads it as a zero-width window edge. No panic.
        let (x, y) = rail_anchor(
            &frame(500.0, 300.0, 0.0, 0.0),
            &display(0.0, 0.0, 1920.0, 1080.0),
            48.0,
            240.0,
            12.0,
        )
        .expect("room fits");
        assert_eq!(x, 512.0);
        assert_eq!(y, 300.0 - 120.0);
    }

    #[test]
    fn rail_never_overlaps_window_and_stays_within_display() {
        // Invariant form of the acceptance criteria: whenever a rail is
        // placed, it sits fully beside the window (≥ margin gap on one
        // side) AND fully inside the containing display — across both
        // displays of a two-screen layout, including negative origins.
        let displays = [
            display(0.0, 0.0, 1920.0, 1080.0),
            display(-1000.0, 0.0, 1000.0, 1080.0),
        ];
        let frames = [
            (100.0, 50.0, 1200.0, 800.0),
            (1860.0, 50.0, 40.0, 800.0),   // right-blocked → left
            (-950.0, 100.0, 600.0, 600.0), // second display
            (0.0, 25.0, 1400.0, 1000.0),
            (500.0, 300.0, 1.0, 1.0), // tiny but non-degenerate
        ];
        for (fx, fy, fw, fh) in frames {
            let f = frame(fx, fy, fw, fh);
            let d = containing_display(&f, &displays).expect("one display intersects");
            let (x, y) = rail_anchor(&f, &d, 48.0, 240.0, 12.0).expect("room on some side");
            let gap_right = x - (fx + fw);
            let gap_left = fx - (x + 48.0);
            assert!(
                gap_right >= 12.0 || gap_left >= 12.0,
                "rail overlaps window: x={x} frame=({fx},{fw})"
            );
            assert!(x >= d.x && x + 48.0 <= d.x + d.width, "x outside display");
            assert!(y >= d.y && y + 240.0 <= d.y + d.height, "y outside display");
        }
    }

    #[test]
    fn rail_uses_containing_display_not_primary() {
        // Window wholly on the left display, hugging its right edge (the
        // primary display is immediately right of it): the side test
        // must use the CONTAINING display's bounds — right room 20 and
        // left room 40 both < 60 → hidden, even though the union of
        // screens has plenty of space next to the window.
        let displays = [
            display(0.0, 0.0, 1920.0, 1080.0),
            display(-1000.0, 0.0, 1000.0, 1080.0),
        ];
        let f = frame(-960.0, 100.0, 940.0, 800.0); // spans -960..-20
        let d = containing_display(&f, &displays).expect("display 2 dominates");
        assert_eq!(d, displays[1]);
        assert!(rail_anchor(&f, &d, 48.0, 240.0, 12.0).is_none());
    }

    #[test]
    fn containing_display_picks_largest_intersection() {
        let displays = [
            display(0.0, 0.0, 1920.0, 1080.0),
            display(1920.0, 0.0, 1920.0, 1080.0),
        ];
        // Straddling the boundary: 700 on display 1, 300 on display 2.
        assert_eq!(
            containing_display(&frame(1220.0, 100.0, 1000.0, 800.0), &displays),
            Some(displays[0])
        );
        // Slid right: 300 vs 700 → display 2 owns it.
        assert_eq!(
            containing_display(&frame(1620.0, 100.0, 1000.0, 800.0), &displays),
            Some(displays[1])
        );
    }

    #[test]
    fn containing_display_fails_closed() {
        // Frame disjoint from every display (dragged off-screen edge
        // case) or no displays at all: no anchor → no rail.
        let displays = [display(0.0, 0.0, 1920.0, 1080.0)];
        assert_eq!(
            containing_display(&frame(5000.0, 5000.0, 100.0, 100.0), &displays),
            None
        );
        assert_eq!(
            containing_display(&frame(100.0, 100.0, 100.0, 100.0), &[]),
            None
        );
    }

    // ---- DetectFeed DTO (slimmed in story #34) ----

    #[test]
    fn feed_parses_target_fullscreen_and_ignores_the_rest() {
        // The payload is the full DetectStatus; the listener needs only
        // the space-membership driver, and every other field must be
        // ignored (frame included — anchoring re-reads it live on the
        // main thread).
        let feed: DetectFeed = serde_json::from_str(
            r#"{"phase":"watching","detected":true,"motionActive":false,"targetFullscreen":true,"frame":{"x":10,"y":20,"width":30,"height":40}}"#,
        )
        .expect("full payload must parse");
        assert!(feed.target_fullscreen);
    }

    #[test]
    fn feed_defaults_target_fullscreen_false_when_absent() {
        let feed: DetectFeed = serde_json::from_str(r#"{"detected":false,"phase":"watching"}"#)
            .expect("payload without targetFullscreen must parse");
        assert!(!feed.target_fullscreen);
    }
}
