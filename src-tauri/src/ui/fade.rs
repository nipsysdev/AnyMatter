use super::overlay::{overlay_visible, reconcile_visibility};
use tauri::Manager;

// ---- faded show/hide ----

/// Fade duration target. "Quick": long enough to read as intentional
/// softness, short enough to never lag a re-show after a fast
/// cmd-tab flip (~7 display frames at 60Hz).
const FADE_DURATION_MS: u64 = 120;

/// Step cadence — one alpha write per display frame's worth of time.
const FADE_STEP_MS: u64 = 15;

/// Fade bookkeeping. `epoch` is strictly monotonic: a superseded
/// stepper sees a mismatch and aborts. `active` marks a fade in flight
/// (cleared only by its completing owner) and dedupes same-direction
/// requests; `toward_show` is its direction — an opposite-direction
/// request supersedes and continues from the current alpha.
static FADE_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub(crate) static FADE_ACTIVE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
pub(crate) static FADE_TOWARD_SHOW: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(true);

/// True while a fade-out owns the window. A mid-fade-out window is
/// still is_visible but "dying", not "shown" — callers reverse it
/// rather than treat it as settled.
pub(crate) fn fading_out() -> bool {
    use std::sync::atomic::Ordering;
    FADE_ACTIVE.load(Ordering::Acquire) && !FADE_TOWARD_SHOW.load(Ordering::Acquire)
}

/// Linear interpolation for one fade step — pure for testability.
fn fade_step(from: f64, to: f64, i: u32, n: u32) -> f64 {
    if n == 0 {
        return to;
    }
    from + (to - from) * f64::from(i) / f64::from(n)
}

/// Current window alpha (1.0 when unreachable). Main thread only,
/// like `set_overlay_alpha`.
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

/// Animate alpha toward `to`, then run `done` on the main thread.
/// The stepper aborts once superseded; a superseding fade continues
/// from the current alpha, so rapid flapping converges.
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
                    // Re-check the epoch ON the main thread before
                    // running `done`: a re-show racing the final steps
                    // of this fade-out would otherwise hide() after the
                    // new fade-in seeded alpha 0.
                    let rc_app = app.clone();
                    let _ = app.run_on_main_thread(move || {
                        if FADE_EPOCH.load(Ordering::Acquire) != my_epoch {
                            return;
                        }
                        done();
                        if FADE_EPOCH.load(Ordering::Acquire) == my_epoch {
                            FADE_ACTIVE.store(false, Ordering::Release);
                            // Re-reconcile after completion: reconciles
                            // are edge-triggered, so a lost one must not
                            // strand the overlay (no-op in steady
                            // state).
                            reconcile_visibility(&rc_app);
                        }
                    });
                }
                None => {
                    // Same ownership rules, on the main thread (a
                    // stepper-thread clear could race a new fade's
                    // ACTIVE=true).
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

pub(crate) fn show_overlay(app: &tauri::AppHandle, why: &str) {
    use std::sync::atomic::Ordering;
    if let Some(win) = app.get_webview_window("overlay") {
        // No set_focus: the overlay must never steal focus from the
        // app it floats over.
        let was_fading_out = fading_out();
        let _ = win.show();
        if FADE_ACTIVE.load(Ordering::Acquire) && FADE_TOWARD_SHOW.load(Ordering::Acquire) {
            return; // an in-flight fade-in owns the animation
        }
        FADE_TOWARD_SHOW.store(true, Ordering::Release);
        eprintln!("[anymatter:overlay] shown ({why})");
        // Seed alpha 0 only for a fresh show (avoids a one-frame flash
        // at full opacity); reversing a fade-out continues from the
        // current alpha.
        if !was_fading_out {
            #[cfg(target_os = "macos")]
            set_overlay_alpha(app, 0.0);
        }
        fade_overlay(app, 1.0, None);
    }
}

pub(crate) fn hide_overlay(app: &tauri::AppHandle, why: &str) {
    use std::sync::atomic::Ordering;
    if overlay_visible(app) {
        let already_fading_out = fading_out();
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

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn fade_step_sweep_monotone_and_lands_exact() {
        // Deterministic sweep: every step stays monotone between the
        // endpoints, i=0 is exactly `from`, i=n lands on `to` (f64
        // lerp accumulates, so landing gets a tight tolerance), and
        // degenerate n=0 always yields the target.
        for from in [-0.2, 0.0, 0.3, 1.0, 1.7] {
            for to in [-0.2, 0.0, 0.3, 1.0, 1.7] {
                for n in [0u32, 1, 8] {
                    for i in 0..=n {
                        let v = fade_step(from, to, i, n);
                        if n == 0 {
                            assert_eq!(v, to);
                            continue;
                        }
                        if i == 0 {
                            assert_eq!(v, from);
                        }
                        if i == n {
                            assert!((v - to).abs() < 1e-12);
                        }
                        if i > 0 {
                            let prev = fade_step(from, to, i - 1, n);
                            if to > from {
                                assert!(v >= prev);
                            } else if to < from {
                                assert!(v <= prev);
                            } else {
                                assert_eq!(v, prev);
                            }
                        }
                    }
                }
            }
        }
    }
}
