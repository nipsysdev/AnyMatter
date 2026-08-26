use crate::detect::Frame;

/// kCGEventSourceStateCombinedSessionState (CGEventTypes.h:
/// CF_ENUM(int32_t); value 0, per
/// CGEventSourceStateID.combinedSessionState).
const KCG_STATE_COMBINED_SESSION: i32 = 0;
/// kCGMouseButtonLeft (CGEventTypes.h: CF_ENUM(uint32_t)).
const KCG_MOUSE_BUTTON_LEFT: u32 = 0;

/// True while the physical left mouse button is held, via the combined
/// session+HID event-source state (public CoreGraphics; no TCC
/// permission, thread-safe per its header).
pub(super) fn left_mouse_down() -> bool {
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGEventSourceButtonState(state_id: i32, button: u32) -> bool;
    }
    // SAFETY: plain CoreGraphics query with header-verified constants.
    unsafe { CGEventSourceButtonState(KCG_STATE_COMBINED_SESSION, KCG_MOUSE_BUTTON_LEFT) }
}

/// kHICoordSpace72DPIGlobal: the global points space — same as AX
/// frames and Tauri logical points, even on scaled displays.
const KHI_COORD_SPACE_72DPI_GLOBAL: u32 = 1;

/// CGPoint for FFI (avoids a core-graphics-types dependency).
#[repr(C)]
#[derive(Clone, Copy)]
struct CGPointFfi {
    x: f64,
    y: f64,
}

/// Current mouse position in the global points space (top-left
/// origin) — the same space as AX frames. The header marks
/// HIGetMousePosition "not thread safe", but a global-space query with
/// NULL object reads only session mouse state; worst case off-main is
/// a torn x/y read, corrected by the next poll.
pub(crate) fn mouse_position() -> (f64, f64) {
    #[link(name = "Carbon", kind = "framework")]
    extern "C" {
        fn HIGetMousePosition(
            space: u32,
            obj: *mut std::ffi::c_void,
            out: *mut CGPointFfi,
        ) -> *mut CGPointFfi;
    }
    // SAFETY: NULL object is required for global spaces; out is our
    // stack slot.
    let mut p = CGPointFfi { x: 0.0, y: 0.0 };
    unsafe {
        HIGetMousePosition(KHI_COORD_SPACE_72DPI_GLOBAL, std::ptr::null_mut(), &mut p);
    }
    (p.x, p.y)
}

/// Pure hit test: a press counts when the cursor is inside the
/// window's top band (`band` points — see geometry::TITLE_BAND).
/// Half-open ranges so adjacent pixels never double-hit.
pub(super) fn title_bar_pressed(
    frame: &Frame,
    cursor: (f64, f64),
    button_down: bool,
    band: f64,
) -> bool {
    button_down
        && cursor.0 >= frame.x
        && cursor.0 < frame.x + frame.width
        && cursor.1 >= frame.y
        && cursor.1 < frame.y + band
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- title_bar_pressed (press watcher hit test) ----

    fn win_frame() -> Frame {
        frame_at(100.0, 200.0, 800.0, 600.0)
    }

    fn frame_at(x: f64, y: f64, w: f64, h: f64) -> Frame {
        Frame {
            x,
            y,
            width: w,
            height: h,
        }
    }

    #[test]
    fn title_bar_press_inside_band_hits() {
        let f = win_frame();
        // Top-left corner of the window and mid-title-bar both count.
        assert!(title_bar_pressed(&f, (100.0, 200.0), true, 28.0));
        assert!(title_bar_pressed(&f, (500.0, 214.0), true, 28.0));
        // The last pixel of the band is in; the first pixel below it is
        // page content (half-open range).
        assert!(title_bar_pressed(&f, (500.0, 227.99), true, 28.0));
        assert!(!title_bar_pressed(&f, (500.0, 228.0), true, 28.0));
    }

    #[test]
    fn title_bar_press_outside_window_misses() {
        let f = win_frame();
        // Page body well below the band, above/left/right of the frame.
        assert!(!title_bar_pressed(&f, (500.0, 400.0), true, 28.0));
        assert!(!title_bar_pressed(&f, (500.0, 150.0), true, 28.0));
        assert!(!title_bar_pressed(&f, (50.0, 210.0), true, 28.0));
        assert!(!title_bar_pressed(&f, (950.0, 210.0), true, 28.0));
    }

    #[test]
    fn title_bar_press_requires_button_down() {
        let f = win_frame();
        // Cursor hovering the title bar with no button: no hide.
        assert!(!title_bar_pressed(&f, (500.0, 210.0), false, 28.0));
    }

    #[test]
    fn title_bar_band_is_parameterized() {
        // The band is a code constant: a taller value (e.g. covering
        // Safari's tab strip) moves the half-open boundary with it; 0
        // disables the press hide entirely.
        let f = win_frame();
        assert!(!title_bar_pressed(&f, (500.0, 228.0), true, 28.0));
        assert!(title_bar_pressed(&f, (500.0, 228.0), true, 44.0));
        assert!(title_bar_pressed(&f, (500.0, 243.99), true, 44.0));
        assert!(!title_bar_pressed(&f, (500.0, 244.0), true, 44.0));
        assert!(!title_bar_pressed(&f, (500.0, 200.0), true, 0.0));
    }
}
