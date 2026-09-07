//! Email-client detection.
//!
//! Detects when a mail client becomes frontmost and reads its window frame:
//! an NSWorkspace did-activate observer (registered on the main thread) feeds
//! a worker-thread pipeline — classify by bundle id, for browsers apply a
//! Gmail window-title heuristic, then an AX query for the frontmost window's
//! frame. App-level activation events miss in-app changes (e.g. switching
//! browser tabs away from Gmail), so window-level push events lead: an
//! AXObserver attached to the detected app's window re-runs the
//! pipeline instantly on moves/resizes/title/focus changes, with a 750ms
//! watchdog poller as a pure safety net (minimized windows, dead pids,
//! missed push events) — detection state is a self-updating source of
//! truth, never driven by UI events (the overlay must appear/hide without
//! any interaction). Permission-gated: the Accessibility prompt is only
//! shown when the user explicitly starts detection; later launches
//! auto-start quietly from the persisted flag.
//!
//! Submodules:
//! - `classify`: pure bundle-id classification + the Gmail title heuristic
//!   (no unsafe, no FFI).
//! - `ax`: the entire unsafe AX/core-foundation FFI surface — window frame
//!   queries and trust checks live only there.
//! - `observer`: the NSWorkspace did-activate observer, the evaluation
//!   pipeline, and the watchdog/trust pollers that drive this state machine.
//! - `window_observer`: the push-based AXObserver — per-app window
//!   notifications (move/resize/title/minimize/focus) feeding the same
//!   evaluation pipeline.
//!
//! This file holds the shared state (`DetectServer`/`DetectInner`), the
//! wire types, the pure `apply_evaluation` state machine, and the Tauri
//! commands/start wiring.

mod ax;
mod classify;
#[cfg(test)]
mod motion_sim;
mod observer;
mod window_observer;

/// Global cursor position (display points, top-left origin) — the
/// shared sensor. overlay's grip-drag arming samples it.
pub(crate) use window_observer::mouse_position;

/// Hook signatures the detector polls the UI layer through (see
/// `register_ui_hooks`): one tick of grip-drag servicing, the rail's
/// current on-screen rect, and a did-activate notice.
type DragTickFn = fn(&AppHandle, f64, f64, bool) -> bool;
type RailFrameFn = fn(&AppHandle) -> Option<(f64, f64, f64, f64)>;
type OnAppActivationFn = fn(&AppHandle, bool);

/// One-shot wiring from the composition root (lib.rs setup, before
/// detection starts): the UI callbacks the detector polls or fires.
/// Detect drives UI behavior only through these hooks — never a
/// direct ui import.
pub(crate) fn register_ui_hooks(
    drag_tick: DragTickFn,
    rail_frame: RailFrameFn,
    on_app_activation: OnAppActivationFn,
) {
    window_observer::register_ui_hooks(drag_tick, rail_frame);
    observer::register_ui_hooks(on_app_activation);
}

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};

const DETECT_EVENT: &str = "detect://status";
/// Consecutive AX failures before the watchdog gives up on the last app
/// (quit/crashed target → dead pid): stop polling it and clear the detection.
const AX_FAIL_LIMIT: u32 = 3;

/// Window frame in points with a top-left origin — the same coordinate space
/// as Tauri logical coordinates, so the overlay can use it without a Y flip.
/// Serialized to the frontend's detect store; the overlay's rail anchoring
/// re-reads it LIVE from the server snapshot on the main thread instead of
/// deserializing it out of the emitted payload.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Frame {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Detector phase — serialized snake_case on the wire, matching the frontend
/// `DetectPhase` union in src/modules/detect/store.ts.
#[derive(Clone, Serialize, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum DetectPhase {
    Off,
    NeedsPermission,
    Watching,
}

/// Detected mail client kind — serialized snake_case on the wire, matching
/// the frontend `kind` union in src/modules/detect/store.ts.
#[derive(Clone, Serialize, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum MailKind {
    AppleMail,
    Outlook,
    /// Third-party native client (Spark, Thunderbird, Mimestream, …).
    MailClient,
    GmailBrowser,
}

/// Flat, frontend-friendly snapshot of the detector state.
///
/// PRIVACY: must never carry window/tab titles — the browser title is
/// browsing history (often containing email addresses), and downstream
/// parse-error logs can echo serde value fragments.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DetectStatus {
    pub phase: DetectPhase,
    pub detected: bool,
    /// The mail window is being interactively manipulated (dragged,
    /// resized, or minimizing — see `DetectInner::motion`). The overlay
    /// hides for the duration and re-anchors when motion ends: end-to-end
    /// latency (AX read → emit → set_position → next compositor frame)
    /// is a few display frames, which reads as trailing lag when painted
    /// directly over a window the user is moving — hiding is the only
    /// UX that doesn't fight that floor.
    pub motion_active: bool,
    /// The detected mail window is in native macOS fullscreen. Drives
    /// the overlay's dynamic canJoinAllSpaces toggle: the overlay
    /// must join the fullscreen space to stay visible, but must NOT keep
    /// the all-spaces behavior on normal spaces (it would float over
    /// every desktop — the #1 complaint pattern for this technique).
    pub target_fullscreen: bool,
    /// The target's space is not the active space (target fullscreen and
    /// its CG window left the on-screen list — the user swiped to another
    /// space). While true the overlay hides: canJoinAllSpaces would
    /// otherwise pin it over unrelated spaces. Self-clears when the
    /// target's bounds return.
    pub space_hidden: bool,
    pub app_name: Option<String>,
    pub bundle_id: Option<String>,
    pub kind: Option<MailKind>,
    pub frame: Option<Frame>,
}

/// Owner of the current `motion` episode: three writers share the
/// flag with change-only emits, so owner-checked clears prevent one
/// writer from stranding another's hide (force is for failsafes
/// only).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum MotionOwner {
    None,
    Press,
    Follow,
    Guard,
}

struct DetectInner {
    started: bool,
    phase: DetectPhase,
    detected: bool,
    app_name: Option<String>,
    bundle_id: Option<String>,
    kind: Option<MailKind>,
    frame: Option<Frame>,
    /// Last non-self frontmost app — the watchdog poller re-evaluates it.
    last_pid: Option<i32>,
    /// The detected window is in interactive motion (drag/press/
    /// minimize). Written only via `set_motion_owned` by follow, the
    /// minimize guard, and the press watcher — never by
    /// `apply_evaluation`. First-writer-wins: a press-initiated drag
    /// stays Press-owned until release. While true: frame emits are
    /// suppressed, the overlay gate closes, the watchdog stands down.
    motion: bool,
    /// Owner of the current motion episode (see MotionOwner).
    motion_owner: MotionOwner,
    /// The detected window is in native fullscreen (from the AXFullScreen
    /// attribute, folded by `apply_evaluation` like other detection
    /// state — unlike `motion` it IS detection-derived).
    target_fullscreen: bool,
    /// The target's space is not active (guard-derived; see
    /// DetectStatus::space_hidden). Written ONLY through
    /// `set_space_hidden` by the minimize guard thread.
    space_hidden: bool,
    /// Monotonic activation generation. Bumped on every non-self
    /// activation (self activations never write state — see
    /// `activation_gen`); evaluations carry the generation they were
    /// spawned with and stale ones (older than the current state) are
    /// discarded — a slow AX query for a previously-frontmost app must
    /// never overwrite newer state.
    gen: u64,
    /// Consecutive AX failures for `last_pid` (see AX_FAIL_LIMIT).
    fail_streak: u32,
    /// Flag file recording the user's explicit one-time consent to detect.
    flag_path: std::path::PathBuf,
}

pub struct DetectServer(Mutex<DetectInner>);

impl DetectServer {
    pub fn new(flag_path: std::path::PathBuf) -> Self {
        Self(Mutex::new(DetectInner {
            started: false,
            phase: DetectPhase::Off,
            detected: false,
            motion: false,
            motion_owner: MotionOwner::None,
            target_fullscreen: false,
            space_hidden: false,
            app_name: None,
            bundle_id: None,
            kind: None,
            frame: None,
            last_pid: None,
            gen: 0,
            fail_streak: 0,
            flag_path,
        }))
    }

    fn snapshot(&self) -> DetectStatus {
        let g = self.0.lock().unwrap();
        status_of(&g)
    }
}

/// Build the frontend snapshot from a held lock, so emits serialize
/// with writes (racing evaluations can't emit out of order).
fn status_of(g: &DetectInner) -> DetectStatus {
    DetectStatus {
        phase: g.phase.clone(),
        detected: g.detected,
        motion_active: g.motion,
        target_fullscreen: g.target_fullscreen,
        space_hidden: g.space_hidden,
        app_name: g.app_name.clone(),
        bundle_id: g.bundle_id.clone(),
        kind: g.kind.clone(),
        frame: g.frame.clone(),
    }
}

/// Pure transition decision (unit-tested): a successful arm stamps the
/// caller as owner — arming while armed is declined (first owner
/// wins); clearing succeeds only when the caller owns the episode (or
/// forces — failsafes only). Returns the new (motion, owner), or
/// None when declined.
fn motion_transition(
    motion: bool,
    owner: MotionOwner,
    on: bool,
    caller: MotionOwner,
    force: bool,
) -> Option<(bool, MotionOwner)> {
    if on {
        if motion {
            return None; // already hidden; owner stays with the first armer
        }
        return Some((true, caller));
    }
    if motion && (force || owner == caller) {
        return Some((false, MotionOwner::None));
    }
    None
}

/// The only writer path for `motion`: applies `motion_transition`
/// and emits under the lock. `why` is a static string for the log —
/// no PII.
pub(super) fn set_motion_owned(
    app: &AppHandle,
    on: bool,
    caller: MotionOwner,
    force: bool,
    why: &str,
) {
    if let Some(s) = app.try_state::<DetectServer>() {
        let mut g = s.0.lock().unwrap();
        let Some(transition) = motion_transition(g.motion, g.motion_owner, on, caller, force)
        else {
            return;
        };
        (g.motion, g.motion_owner) = transition;
        eprintln!("[anymatter:detect] motion -> {} ({why})", g.motion);
        let _ = app.emit(DETECT_EVENT, status_of(&g));
    }
}

/// Current motion owner — lets the press watcher scavenge only
/// dead-follow orphans.
pub(super) fn motion_owner(app: &AppHandle) -> MotionOwner {
    app.try_state::<DetectServer>()
        .map(|s| s.0.lock().unwrap().motion_owner)
        .unwrap_or(MotionOwner::None)
}

/// Flip the target-space-not-active flag; owned by the minimize guard
/// (the CG-bounds poller is the only component that sees the target's
/// space come and go). Change-only, emits under the lock.
pub(super) fn set_space_hidden(app: &AppHandle, on: bool) {
    if let Some(s) = app.try_state::<DetectServer>() {
        let mut g = s.0.lock().unwrap();
        if g.space_hidden == on {
            return;
        }
        g.space_hidden = on;
        eprintln!("[anymatter:detect] target space hidden={on}");
        let _ = app.emit(DETECT_EVENT, status_of(&g));
    }
}

/// Frames compare equal within half a point — repeated AX queries of an
/// unmoved window should be identical, but float noise must not spam events.
fn frame_eq(a: Option<&Frame>, b: Option<&Frame>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            (a.x - b.x).abs() < 0.5
                && (a.y - b.y).abs() < 0.5
                && (a.width - b.width).abs() < 0.5
                && (a.height - b.height).abs() < 0.5
        }
        _ => false,
    }
}

/// Result of folding one evaluation into the detector state — drives the
/// caller's logging/emission so the state mutation itself stays pure and
/// unit-testable.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum ApplyOutcome {
    /// Older than the current generation: discarded without mutation.
    Stale,
    /// Accessibility trust revoked while watching: phase demoted to
    /// needs_permission.
    DemotedTrust,
    /// Repeated AX failures hit the limit: detection state cleared.
    ClearedAfterFailures,
    /// Identical to current state: nothing emitted (pid still refreshed).
    NoChange,
    /// State updated with the evaluated result.
    Updated,
}

/// Pure post-query decision: fold one evaluation (classification + AX query
/// result, tagged with its activation generation) into the detector state.
/// Performs NO IO — the caller applies logging/emission from the returned
/// outcome while still holding the state lock.
// One flat parameter per input keeps each call site explicit and greppable;
// a bundle struct would just mirror DetectInner's fields.
#[allow(clippy::too_many_arguments)]
fn apply_evaluation(
    g: &mut DetectInner,
    pid: i32,
    bundle_id: &Option<String>,
    app_name: &Option<String>,
    kind: Option<MailKind>,
    detected: bool,
    frame: Option<Frame>,
    fullscreen: bool,
    ax_ok: bool,
    trust_lost: bool,
    my_gen: u64,
) -> ApplyOutcome {
    if trust_lost {
        // Accessibility trust was revoked while watching: demote the phase so
        // the UI surfaces it. Nothing else may change on this path.
        if g.phase == DetectPhase::Watching {
            g.phase = DetectPhase::NeedsPermission;
            return ApplyOutcome::DemotedTrust;
        }
        return ApplyOutcome::NoChange;
    }
    // Discard stale evaluations: a newer activation already superseded this
    // one (its generation is higher).
    if my_gen < g.gen {
        return ApplyOutcome::Stale;
    }
    g.gen = my_gen;
    // The pid is ALWAYS refreshed, even when the result dedupes below: a
    // relaunched app gets a new pid with otherwise identical state, and the
    // watchdog must not keep polling the dead one.
    g.last_pid = Some(pid);
    // Repeated AX failures mean the target quit or its AX server died:
    // after a few strikes, stop polling it and clear the stale detection.
    if !ax_ok {
        g.fail_streak += 1;
        if g.fail_streak >= AX_FAIL_LIMIT {
            g.last_pid = None;
            g.detected = false;
            g.kind = None;
            g.frame = None;
            g.target_fullscreen = false;
            return ApplyOutcome::ClearedAfterFailures;
        }
    } else {
        g.fail_streak = 0;
    }
    // Dedupe: identical results must not emit events or log (change-only).
    if g.detected == detected
        && g.kind == kind
        && g.app_name == *app_name
        && g.bundle_id == *bundle_id
        && g.target_fullscreen == fullscreen
        && frame_eq(g.frame.as_ref(), frame.as_ref())
    {
        return ApplyOutcome::NoChange;
    }
    g.detected = detected;
    g.kind = kind;
    g.frame = frame;
    g.target_fullscreen = fullscreen;
    g.app_name = app_name.clone();
    g.bundle_id = bundle_id.clone();
    ApplyOutcome::Updated
}

fn emit_now(app: &AppHandle) {
    if let Some(s) = app.try_state::<DetectServer>() {
        let _ = app.emit(DETECT_EVENT, s.snapshot());
    }
}

/// The minimize transition implied by one evaluation fold, for the
/// detector to arm/clear its motion episode from (the guard poller is
/// only a backstop — the evaluation sees the minimized flag directly).
#[derive(Debug, PartialEq, Eq)]
pub(super) enum MinimizeFold {
    /// The mail window we were watching just minimized: hide.
    Departure,
    /// The same mail app's window came back (un-minimize, reopen): show.
    Restore,
    /// Not a minimize transition (app switch, AX failure, non-mail
    /// frontmost, or no state change in either direction).
    None,
}

/// Pure decision: does this evaluation result constitute a minimize
/// departure or restore for the mail window the detector was watching?
/// A departure requires the SAME pid's window, previously detected, now
/// reporting minimized — a mail app activated with an already-minimized
/// window while ANOTHER app was detected must not read as a minimize.
/// A restore requires the same pid re-detected after being undetected.
pub(super) fn minimize_fold(
    prev_pid: Option<i32>,
    prev_detected: bool,
    pid: i32,
    kind: Option<&MailKind>,
    ax_ok: bool,
    minimized: bool,
    detected: bool,
) -> MinimizeFold {
    if !ax_ok || kind.is_none() || prev_pid != Some(pid) {
        return MinimizeFold::None;
    }
    if prev_detected && minimized {
        MinimizeFold::Departure
    } else if !prev_detected && detected {
        MinimizeFold::Restore
    } else {
        MinimizeFold::None
    }
}

/// Pure admission gate: a minimize fold may only fire when its
/// evaluation actually landed (Updated) — a fold computed against a
/// stale, deduped, cleared, or demoted evaluation describes a
/// transition that never became state and must not arm or clear a
/// motion episode.
fn gate_minimize(outcome: ApplyOutcome, fold: MinimizeFold) -> MinimizeFold {
    if matches!(outcome, ApplyOutcome::Updated) {
        fold
    } else {
        MinimizeFold::None
    }
}

// ---- Tauri commands ----

#[tauri::command]
pub fn detect_status(state: tauri::State<'_, DetectServer>) -> DetectStatus {
    state.snapshot()
}

/// Shared start path. `allow_prompt` is false on auto-start: the gate
/// principle still holds — only an explicit user action may trigger the
/// system permission dialog.
fn start_internal(app: &AppHandle, allow_prompt: bool) {
    eprintln!("[anymatter:detect] start requested");

    if ax::is_trusted() {
        observer::start_watching(app);
        return;
    }

    if allow_prompt {
        eprintln!("[anymatter:detect] trust=false, showing accessibility prompt");
        unsafe { ax::show_trust_prompt() };
    } else {
        eprintln!("[anymatter:detect] trust=false (auto-start, no prompt)");
    }
    if let Some(s) = app.try_state::<DetectServer>() {
        s.0.lock().unwrap().phase = DetectPhase::NeedsPermission;
    }
    emit_now(app);

    observer::spawn_trust_poller(app.clone());
}

/// The gate: start detection (idempotent) and persist the user's consent.
#[tauri::command]
pub fn detect_start(app: AppHandle, state: tauri::State<'_, DetectServer>) {
    {
        let mut g = state.0.lock().unwrap();
        if g.started {
            return;
        }
        g.started = true;
    }
    // Persist consent OUTSIDE the state lock (disk IO must not block
    // evaluates) and user-private (0600).
    let flag = state.0.lock().unwrap().flag_path.clone();
    let _ = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&flag)
        .and_then(|mut f| f.write_all(b"1"));
    start_internal(&app, true);
}

/// Launch-time auto-start when the persisted consent flag exists. Never
/// prompts — if trust was revoked, the main window shows the needs-permission
/// state with its manual Open Settings path.
pub fn autostart(app: AppHandle) {
    {
        let Some(state) = app.try_state::<DetectServer>() else {
            return;
        };
        let mut g = state.0.lock().unwrap();
        if g.started || !g.flag_path.exists() {
            return;
        }
        g.started = true;
    }
    start_internal(&app, false);
}

#[tauri::command]
pub fn open_accessibility_settings() -> Result<String, String> {
    // Absolute path: never resolve `open` through a manipulable PATH.
    std::process::Command::new("/usr/bin/open")
        .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
        .spawn()
        .map(|_| "opened".to_string())
        .map_err(|e| format!("failed to open accessibility settings: {e}"))
}

#[cfg(test)]
mod tests {

    // ---- motion_transition (ownership discipline) ----

    #[test]
    fn motion_arm_stamps_the_caller_as_owner() {
        assert_eq!(
            motion_transition(false, MotionOwner::None, true, MotionOwner::Press, false),
            Some((true, MotionOwner::Press))
        );
        // Arming while already armed is a no-op: the first owner keeps it.
        assert_eq!(
            motion_transition(true, MotionOwner::Press, true, MotionOwner::Guard, false),
            None
        );
    }

    #[test]
    fn motion_clear_requires_ownership() {
        // Ownership prevents the minimize guard's rest-clear from
        // wiping a press watcher's freshly-armed motion.
        assert_eq!(
            motion_transition(true, MotionOwner::Press, false, MotionOwner::Guard, false),
            None
        );
        // Rightful owner clears fine.
        assert_eq!(
            motion_transition(true, MotionOwner::Press, false, MotionOwner::Press, false),
            Some((false, MotionOwner::None))
        );
    }

    #[test]
    fn motion_force_clear_bypasses_ownership_for_failsafes() {
        assert_eq!(
            motion_transition(true, MotionOwner::Follow, false, MotionOwner::Press, true),
            Some((false, MotionOwner::None))
        );
        // Clearing an already-clear flag is a no-op.
        assert_eq!(
            motion_transition(false, MotionOwner::None, false, MotionOwner::Guard, false),
            None
        );
    }

    // ---- minimize_fold (eval-driven minimize transitions) ----

    #[test]
    fn minimize_fold_detects_departure_and_restore_for_the_same_pid() {
        // Watching a detected mail window that now reports minimized.
        assert_eq!(
            minimize_fold(
                Some(7),
                true,
                7,
                Some(&MailKind::AppleMail),
                true,
                true,
                false
            ),
            MinimizeFold::Departure
        );
        // The same pid's window came back (un-minimize / reopen).
        assert_eq!(
            minimize_fold(
                Some(7),
                false,
                7,
                Some(&MailKind::AppleMail),
                true,
                false,
                true
            ),
            MinimizeFold::Restore
        );
    }

    #[test]
    fn minimize_fold_ignores_cross_app_ax_failure_and_non_mail_folds() {
        // A mail app activated with an already-minimized window while a
        // DIFFERENT app was detected: not our minimize.
        assert_eq!(
            minimize_fold(
                Some(9),
                true,
                7,
                Some(&MailKind::AppleMail),
                true,
                true,
                false
            ),
            MinimizeFold::None
        );
        // AX failed or the frontmost is not a mail client.
        assert_eq!(
            minimize_fold(
                Some(7),
                true,
                7,
                Some(&MailKind::AppleMail),
                false,
                true,
                false
            ),
            MinimizeFold::None
        );
        assert_eq!(
            minimize_fold(Some(7), true, 7, None, true, true, false),
            MinimizeFold::None
        );
        // Same pid, detected before and after: an ordinary frame fold.
        assert_eq!(
            minimize_fold(
                Some(7),
                true,
                7,
                Some(&MailKind::AppleMail),
                true,
                false,
                true
            ),
            MinimizeFold::None
        );
    }

    // ---- gate_minimize (fold admission) ----

    #[test]
    fn gate_minimize_passes_the_fold_through_only_on_updated() {
        assert_eq!(
            gate_minimize(ApplyOutcome::Updated, MinimizeFold::Departure),
            MinimizeFold::Departure
        );
        assert_eq!(
            gate_minimize(ApplyOutcome::Updated, MinimizeFold::Restore),
            MinimizeFold::Restore
        );
        assert_eq!(
            gate_minimize(ApplyOutcome::Updated, MinimizeFold::None),
            MinimizeFold::None
        );
    }

    #[test]
    fn gate_minimize_suppresses_the_fold_on_every_non_updated_outcome() {
        // A fold computed against an evaluation that did not land
        // describes a transition that never became state — a Stale
        // Departure must never hide the rail (phantom transition).
        for outcome in [
            ApplyOutcome::Stale,
            ApplyOutcome::NoChange,
            ApplyOutcome::ClearedAfterFailures,
            ApplyOutcome::DemotedTrust,
        ] {
            assert_eq!(
                gate_minimize(outcome, MinimizeFold::Departure),
                MinimizeFold::None
            );
            assert_eq!(
                gate_minimize(outcome, MinimizeFold::Restore),
                MinimizeFold::None
            );
        }
    }

    use super::*;

    fn frame(x: f64, y: f64, width: f64, height: f64) -> Frame {
        Frame {
            x,
            y,
            width,
            height,
        }
    }

    fn server() -> DetectServer {
        DetectServer::new(std::path::PathBuf::from("/tmp/test-flag"))
    }

    // ---- frame_eq ----

    #[test]
    fn frame_eq_within_half_point_on_each_axis() {
        let a = frame(0.0, 0.0, 100.0, 100.0);
        assert!(frame_eq(Some(&a), Some(&frame(0.0, 0.0, 100.0, 100.0))));
        // Just under the 0.5pt threshold, one axis at a time.
        assert!(frame_eq(Some(&a), Some(&frame(0.49, 0.0, 100.0, 100.0))));
        assert!(frame_eq(Some(&a), Some(&frame(0.0, 0.49, 100.0, 100.0))));
        assert!(frame_eq(Some(&a), Some(&frame(0.0, 0.0, 100.49, 100.0))));
        assert!(frame_eq(Some(&a), Some(&frame(0.0, 0.0, 100.0, 100.49))));
    }

    #[test]
    fn frame_eq_rejects_delta_above_threshold() {
        let a = frame(0.0, 0.0, 100.0, 100.0);
        assert!(!frame_eq(Some(&a), Some(&frame(0.51, 0.0, 100.0, 100.0))));
        assert!(!frame_eq(Some(&a), Some(&frame(0.0, 0.51, 100.0, 100.0))));
        assert!(!frame_eq(Some(&a), Some(&frame(0.0, 0.0, 100.51, 100.0))));
        assert!(!frame_eq(Some(&a), Some(&frame(0.0, 0.0, 100.0, 100.51))));
    }

    #[test]
    fn frame_eq_none_semantics() {
        let f = frame(1.0, 2.0, 3.0, 4.0);
        assert!(frame_eq(None, None));
        assert!(!frame_eq(Some(&f), None));
        assert!(!frame_eq(None, Some(&f)));
    }

    // ---- apply_evaluation ----

    #[test]
    fn apply_discards_stale_generation_without_mutation() {
        let s = server();
        let mut g = s.0.lock().unwrap();
        g.gen = 6;
        g.detected = true;
        let out = apply_evaluation(
            &mut g,
            111,
            &Some("com.apple.mail".into()),
            &Some("Mail".into()),
            Some(MailKind::AppleMail),
            true,
            Some(frame(1.0, 2.0, 3.0, 4.0)),
            false,
            true,
            false,
            5,
        );
        assert_eq!(out, ApplyOutcome::Stale);
        // Nothing was written.
        assert_eq!(g.gen, 6);
        assert_eq!(g.last_pid, None);
        assert!(g.detected);
        assert_eq!(g.fail_streak, 0);
    }

    #[test]
    fn apply_accepts_same_generation() {
        let s = server();
        let mut g = s.0.lock().unwrap();
        g.gen = 3;
        let out = apply_evaluation(
            &mut g,
            111,
            &Some("com.apple.mail".into()),
            &Some("Mail".into()),
            Some(MailKind::AppleMail),
            true,
            Some(frame(1.0, 2.0, 3.0, 4.0)),
            false,
            true,
            false,
            3,
        );
        assert_eq!(out, ApplyOutcome::Updated);
        assert_eq!(g.gen, 3);
    }

    #[test]
    fn apply_advances_generation_to_evaluation_gen() {
        let s = server();
        let mut g = s.0.lock().unwrap();
        g.gen = 2;
        let out = apply_evaluation(
            &mut g, 111, &None, &None, None, false, None, false, true, false, 7,
        );
        assert_eq!(out, ApplyOutcome::NoChange);
        assert_eq!(g.gen, 7);
    }

    #[test]
    fn apply_refreshes_last_pid_even_on_dedupe_no_change() {
        // Relaunch: same detection values, new pid — the watchdog must not
        // keep polling the dead pid.
        let s = server();
        let mut g = s.0.lock().unwrap();
        g.gen = 4;
        g.detected = true;
        g.kind = Some(MailKind::AppleMail);
        g.app_name = Some("Mail".into());
        g.bundle_id = Some("com.apple.mail".into());
        g.frame = Some(frame(0.0, 0.0, 100.0, 100.0));
        g.last_pid = Some(111);
        let out = apply_evaluation(
            &mut g,
            222,
            &Some("com.apple.mail".into()),
            &Some("Mail".into()),
            Some(MailKind::AppleMail),
            true,
            Some(frame(0.0, 0.0, 100.0, 100.0)),
            false,
            true,
            false,
            4,
        );
        assert_eq!(out, ApplyOutcome::NoChange);
        assert_eq!(g.last_pid, Some(222));
    }

    #[test]
    fn apply_fail_streak_accumulates_then_clears_at_limit() {
        let s = server();
        let mut g = s.0.lock().unwrap();
        g.gen = 1;
        g.last_pid = Some(111);
        g.detected = true;
        g.kind = Some(MailKind::AppleMail);
        g.app_name = Some("Mail".into());
        g.bundle_id = Some("com.apple.mail".into());
        g.frame = Some(frame(1.0, 2.0, 3.0, 4.0));
        let eval = |g: &mut DetectInner, ax_ok: bool| {
            apply_evaluation(
                g,
                111,
                &Some("com.apple.mail".into()),
                &Some("Mail".into()),
                Some(MailKind::AppleMail),
                true,
                Some(frame(1.0, 2.0, 3.0, 4.0)),
                false,
                ax_ok,
                false,
                1,
            )
        };
        // Identical values but failing AX: below the limit the streak grows
        // and the (deduped) detection survives.
        assert_eq!(eval(&mut g, false), ApplyOutcome::NoChange);
        assert_eq!(g.fail_streak, 1);
        assert_eq!(eval(&mut g, false), ApplyOutcome::NoChange);
        assert_eq!(g.fail_streak, 2);
        assert_eq!(g.last_pid, Some(111));
        // Third strike: give up and clear the stale detection.
        assert_eq!(eval(&mut g, false), ApplyOutcome::ClearedAfterFailures);
        assert_eq!(g.fail_streak, AX_FAIL_LIMIT);
        assert_eq!(g.last_pid, None);
        assert!(!g.detected);
        assert_eq!(g.kind, None);
        assert!(g.frame.is_none());
    }

    #[test]
    fn apply_fail_streak_resets_on_success() {
        let s = server();
        let mut g = s.0.lock().unwrap();
        g.gen = 1;
        g.fail_streak = 2;
        let out = apply_evaluation(
            &mut g,
            111,
            &Some("com.apple.mail".into()),
            &Some("Mail".into()),
            Some(MailKind::AppleMail),
            true,
            Some(frame(1.0, 2.0, 3.0, 4.0)),
            false,
            true,
            false,
            1,
        );
        assert_eq!(out, ApplyOutcome::Updated);
        assert_eq!(g.fail_streak, 0);
    }

    #[test]
    fn apply_updated_writes_all_fields() {
        let s = server();
        let mut g = s.0.lock().unwrap();
        g.gen = 2;
        let out = apply_evaluation(
            &mut g,
            333,
            &Some("org.mozilla.firefox".into()),
            &Some("Firefox".into()),
            Some(MailKind::GmailBrowser),
            true,
            Some(frame(10.0, 20.0, 30.0, 40.0)),
            false,
            true,
            false,
            2,
        );
        assert_eq!(out, ApplyOutcome::Updated);
        assert!(g.detected);
        assert_eq!(g.kind, Some(MailKind::GmailBrowser));
        assert_eq!(g.app_name.as_deref(), Some("Firefox"));
        assert_eq!(g.bundle_id.as_deref(), Some("org.mozilla.firefox"));
        let f = g.frame.as_ref().expect("frame written");
        assert_eq!((f.x, f.y, f.width, f.height), (10.0, 20.0, 30.0, 40.0));
        assert_eq!(g.last_pid, Some(333));
        assert_eq!(g.gen, 2);
    }

    #[test]
    fn apply_trust_lost_demotes_watching_phase() {
        let s = server();
        let mut g = s.0.lock().unwrap();
        g.phase = DetectPhase::Watching;
        g.gen = 9;
        let out = apply_evaluation(
            &mut g, 111, &None, &None, None, false, None, false, false, true, 9,
        );
        assert_eq!(out, ApplyOutcome::DemotedTrust);
        assert_eq!(g.phase, DetectPhase::NeedsPermission);
        // Trust path touches nothing else — no gen update, no pid refresh.
        assert_eq!(g.gen, 9);
        assert_eq!(g.last_pid, None);
    }

    #[test]
    fn apply_trust_lost_when_not_watching_is_no_change() {
        let s = server();
        let mut g = s.0.lock().unwrap();
        g.phase = DetectPhase::Off;
        let out = apply_evaluation(
            &mut g, 111, &None, &None, None, false, None, false, false, true, 5,
        );
        assert_eq!(out, ApplyOutcome::NoChange);
        assert_eq!(g.phase, DetectPhase::Off);
        assert_eq!(g.gen, 0);
    }

    // ---- apply_evaluation: fullscreen ----

    #[test]
    fn apply_fullscreen_flip_with_identical_frame_is_updated() {
        // The fullscreen transition lands through the stability-exit full
        // evaluation with the SAME settled frame (screen-bounds frame read
        // identically before the attribute flips) — the flip itself must
        // produce Updated so the feed re-emits and the overlay toggles
        // canJoinAllSpaces.
        let s = server();
        let mut g = s.0.lock().unwrap();
        g.gen = 2;
        g.detected = true;
        g.kind = Some(MailKind::AppleMail);
        g.app_name = Some("Mail".into());
        g.bundle_id = Some("com.apple.mail".into());
        g.frame = Some(frame(0.0, 0.0, 1920.0, 1080.0));
        g.last_pid = Some(111);
        let out = apply_evaluation(
            &mut g,
            111,
            &Some("com.apple.mail".into()),
            &Some("Mail".into()),
            Some(MailKind::AppleMail),
            true,
            Some(frame(0.0, 0.0, 1920.0, 1080.0)),
            true,
            true,
            false,
            2,
        );
        assert_eq!(out, ApplyOutcome::Updated);
        assert!(g.target_fullscreen);
    }

    #[test]
    fn apply_fullscreen_false_resets_and_cleared_failures_wipes_it() {
        let s = server();
        let mut g = s.0.lock().unwrap();
        g.gen = 1;
        g.target_fullscreen = true;
        g.detected = true;
        g.kind = Some(MailKind::AppleMail);
        g.app_name = Some("Mail".into());
        g.bundle_id = Some("com.apple.mail".into());
        g.frame = Some(frame(0.0, 0.0, 100.0, 100.0));
        // Normal exit-fullscreen fold: detected, fullscreen now false.
        let out = apply_evaluation(
            &mut g,
            111,
            &Some("com.apple.mail".into()),
            &Some("Mail".into()),
            Some(MailKind::AppleMail),
            true,
            Some(frame(5.0, 5.0, 800.0, 600.0)),
            false,
            true,
            false,
            1,
        );
        assert_eq!(out, ApplyOutcome::Updated);
        assert!(!g.target_fullscreen);
        // And the fail-limit wipe must not leave a stale fullscreen flag.
        g.fail_streak = AX_FAIL_LIMIT - 1;
        let out = apply_evaluation(
            &mut g,
            111,
            &Some("com.apple.mail".into()),
            &Some("Mail".into()),
            Some(MailKind::AppleMail),
            true,
            Some(frame(5.0, 5.0, 800.0, 600.0)),
            true,
            false,
            false,
            1,
        );
        assert_eq!(out, ApplyOutcome::ClearedAfterFailures);
        assert!(!g.target_fullscreen);
    }
}
