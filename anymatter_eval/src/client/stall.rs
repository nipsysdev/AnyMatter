//! The pipeline stall detector: a pure (phase, done-count) watchdog
//! for the drain loop. A frozen pair for a full window means the
//! pipeline made no observable progress and the run fails on the
//! stall, not on the (much larger) total budget behind it. Tokio-free
//! by construction — time enters through the `now` argument, so the
//! tests drive the clock directly.

use std::time::Duration;

/// Watches (phase, done) samples and reports whether the pipeline is
/// moving, likely frozen, or stalled past the window.
pub struct StallDetector {
    window: Duration,
    last_key: Option<(Option<String>, Option<u64>)>,
    frozen_since: Option<std::time::Instant>,
    warned: bool,
}

/// One observation's verdict. `Suspected` fires at most once per
/// freeze, halfway into the window; `Stalled` at the full window.
pub enum StallOutcome {
    Progress,
    Suspected,
    Stalled,
}

impl StallDetector {
    pub fn new(window: Duration) -> Self {
        Self {
            window,
            last_key: None,
            frozen_since: None,
            warned: false,
        }
    }

    /// Feed one (phase, done) sample. A key change — phase moved or
    /// done advanced — resets the freeze clock; a repeated key ages
    /// toward `Suspected` (half window, once) and `Stalled` (full
    /// window). Only complete pairs are judged: a snapshot can carry
    /// a phase whose progress read failed (`Some` phase, `None`
    /// done), and such a partial sample is a different key from any
    /// complete pair, so letting it into the compare would reset the
    /// freeze clock during a real stall — partial samples pass
    /// through untouched. The lens-less no-signal poll
    /// (`None`/`None`) is ignored for the same reason: the stretch it
    /// reports is already guarded by per-call read timeouts, a
    /// transport-streak limit, and the total cap, so a real freeze
    /// straddling the stretch still trips on its original start.
    pub fn observe(
        &mut self,
        phase: Option<&str>,
        done: Option<u64>,
        now: std::time::Instant,
    ) -> StallOutcome {
        if phase.is_none() || done.is_none() {
            return StallOutcome::Progress;
        }
        let key = Some((phase.map(str::to_string), done));
        if self.last_key.as_ref() != key.as_ref() {
            self.last_key = key;
            self.frozen_since = Some(now);
            self.warned = false;
            return StallOutcome::Progress;
        }
        let frozen_since = self
            .frozen_since
            .expect("a stored key always carries its freeze start");
        let elapsed = now.saturating_duration_since(frozen_since);
        if elapsed >= self.window {
            StallOutcome::Stalled
        } else if elapsed >= self.window / 2 && !self.warned {
            self.warned = true;
            StallOutcome::Suspected
        } else {
            StallOutcome::Progress
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    /// A (phase, done) pair that never changes trips at the window —
    /// the half-window poll warns once on the way, and every later
    /// poll of the same freeze keeps tripping.
    #[test]
    fn a_frozen_pair_trips_at_the_window() {
        let mut stall = StallDetector::new(Duration::from_secs(10));
        let t0 = Instant::now();
        assert!(matches!(
            stall.observe(Some("extracting"), Some(3), t0),
            StallOutcome::Progress
        ));
        assert!(matches!(
            stall.observe(Some("extracting"), Some(3), t0 + Duration::from_secs(9)),
            StallOutcome::Suspected
        ));
        assert!(matches!(
            stall.observe(Some("extracting"), Some(3), t0 + Duration::from_secs(10)),
            StallOutcome::Stalled
        ));
        assert!(matches!(
            stall.observe(Some("extracting"), Some(3), t0 + Duration::from_secs(60)),
            StallOutcome::Stalled
        ));
    }

    /// A key change restarts the freeze clock: extracting sits one
    /// second short of the window, the drain moves to filing, and the
    /// fresh pair gets its own full window before tripping.
    #[test]
    fn a_key_change_resets_the_freeze() {
        let mut stall = StallDetector::new(Duration::from_secs(10));
        let t0 = Instant::now();
        assert!(matches!(
            stall.observe(Some("extracting"), Some(3), t0),
            StallOutcome::Progress
        ));
        assert!(matches!(
            stall.observe(Some("extracting"), Some(3), t0 + Duration::from_secs(9)),
            StallOutcome::Suspected
        ));
        assert!(matches!(
            stall.observe(Some("filing"), Some(0), t0 + Duration::from_millis(9500)),
            StallOutcome::Progress
        ));
        assert!(matches!(
            stall.observe(Some("filing"), Some(0), t0 + Duration::from_secs(18)),
            StallOutcome::Suspected
        ));
        assert!(matches!(
            stall.observe(Some("filing"), Some(0), t0 + Duration::from_millis(19600)),
            StallOutcome::Stalled
        ));
    }

    /// Done advancing — at any cadence, even slower than the window
    /// per step — resets on every sample and can never trip.
    #[test]
    fn advancing_done_never_trips() {
        let mut stall = StallDetector::new(Duration::from_secs(5));
        let t0 = Instant::now();
        for step in 0..10u64 {
            let done = Some(step);
            let at = t0 + Duration::from_secs(3 * step);
            let at_secs = 3 * step;
            assert!(
                matches!(
                    stall.observe(Some("extracting"), done, at),
                    StallOutcome::Progress
                ),
                "sample {step} at +{at_secs}s must count as progress"
            );
        }
    }

    /// The half-window warning fires exactly once per freeze — not on
    /// every poll after it — and a new freeze warns again.
    #[test]
    fn suspected_fires_once_per_freeze() {
        let mut stall = StallDetector::new(Duration::from_secs(10));
        let t0 = Instant::now();
        assert!(matches!(
            stall.observe(Some("extracting"), Some(1), t0),
            StallOutcome::Progress
        ));
        assert!(matches!(
            stall.observe(Some("extracting"), Some(1), t0 + Duration::from_secs(4)),
            StallOutcome::Progress
        ));
        assert!(matches!(
            stall.observe(Some("extracting"), Some(1), t0 + Duration::from_secs(5)),
            StallOutcome::Suspected
        ));
        for secs in [6, 7, 9] {
            assert!(
                matches!(
                    stall.observe(Some("extracting"), Some(1), t0 + Duration::from_secs(secs)),
                    StallOutcome::Progress
                ),
                "poll at +{secs}s must not re-warn"
            );
        }
        assert!(matches!(
            stall.observe(Some("extracting"), Some(1), t0 + Duration::from_secs(10)),
            StallOutcome::Stalled
        ));
        // A fresh freeze resets the warning latch.
        assert!(matches!(
            stall.observe(Some("extracting"), Some(2), t0 + Duration::from_secs(11)),
            StallOutcome::Progress
        ));
        assert!(matches!(
            stall.observe(Some("extracting"), Some(2), t0 + Duration::from_secs(16)),
            StallOutcome::Suspected
        ));
        assert!(matches!(
            stall.observe(Some("extracting"), Some(2), t0 + Duration::from_secs(17)),
            StallOutcome::Progress
        ));
    }

    /// The lens-less stretch reports no phase and no done count. Its
    /// guard rails live elsewhere (per-call timeouts, streak limit,
    /// total cap), so the detector must answer Progress forever and
    /// never start a clock on it.
    #[test]
    fn a_lensless_stretch_never_trips() {
        let mut stall = StallDetector::new(Duration::from_secs(10));
        let t0 = Instant::now();
        for secs in [0, 9, 10, 60, 600] {
            assert!(
                matches!(
                    stall.observe(None, None, t0 + Duration::from_secs(secs)),
                    StallOutcome::Progress
                ),
                "no-signal poll at +{secs}s must count as progress"
            );
        }
    }

    /// No-signal polls must not shield a real freeze: the extracting
    /// clock keeps running through the silent stretch and still trips
    /// at its original full window.
    #[test]
    fn a_lensless_stretch_does_not_shield_a_real_freeze() {
        let mut stall = StallDetector::new(Duration::from_secs(10));
        let t0 = Instant::now();
        assert!(matches!(
            stall.observe(Some("extracting"), Some(5), t0),
            StallOutcome::Progress
        ));
        assert!(matches!(
            stall.observe(Some("extracting"), Some(5), t0 + Duration::from_secs(6)),
            StallOutcome::Suspected
        ));
        for secs in [7, 8, 9] {
            assert!(
                matches!(
                    stall.observe(None, None, t0 + Duration::from_secs(secs)),
                    StallOutcome::Progress
                ),
                "stretch poll at +{secs}s must pass through"
            );
        }
        assert!(matches!(
            stall.observe(Some("extracting"), Some(5), t0 + Duration::from_secs(10)),
            StallOutcome::Stalled
        ));
    }

    /// A lens that returns with a new key after the silent stretch
    /// still gets its own full window — the stretch never confused the
    /// key-change reset.
    #[test]
    fn a_lensless_stretch_between_phases_still_resets_on_key_change() {
        let mut stall = StallDetector::new(Duration::from_secs(10));
        let t0 = Instant::now();
        assert!(matches!(
            stall.observe(Some("extracting"), Some(3), t0),
            StallOutcome::Progress
        ));
        assert!(matches!(
            stall.observe(Some("extracting"), Some(3), t0 + Duration::from_secs(9)),
            StallOutcome::Suspected
        ));
        assert!(matches!(
            stall.observe(None, None, t0 + Duration::from_millis(9500)),
            StallOutcome::Progress
        ));
        assert!(matches!(
            stall.observe(Some("filing"), Some(0), t0 + Duration::from_millis(9600)),
            StallOutcome::Progress
        ));
        assert!(matches!(
            stall.observe(Some("filing"), Some(0), t0 + Duration::from_millis(18600)),
            StallOutcome::Suspected
        ));
        assert!(matches!(
            stall.observe(Some("filing"), Some(0), t0 + Duration::from_millis(19600)),
            StallOutcome::Stalled
        ));
    }

    /// A partial sample — a phase whose progress read failed, so the
    /// done count is missing — is not a complete pair and is never
    /// judged: it answers Progress forever, at any age.
    #[test]
    fn a_phase_without_done_never_trips() {
        let mut stall = StallDetector::new(Duration::from_secs(10));
        let t0 = Instant::now();
        for secs in [0, 9, 10, 60, 600] {
            assert!(
                matches!(
                    stall.observe(Some("extracting"), None, t0 + Duration::from_secs(secs)),
                    StallOutcome::Progress
                ),
                "partial poll at +{secs}s must count as progress"
            );
        }
    }

    /// Partial samples must not shield a real freeze: the extracting
    /// clock keeps running through them and still trips at its
    /// original full window.
    #[test]
    fn a_phase_without_done_does_not_shield_a_real_freeze() {
        let mut stall = StallDetector::new(Duration::from_secs(10));
        let t0 = Instant::now();
        assert!(matches!(
            stall.observe(Some("extracting"), Some(5), t0),
            StallOutcome::Progress
        ));
        assert!(matches!(
            stall.observe(Some("extracting"), Some(5), t0 + Duration::from_secs(6)),
            StallOutcome::Suspected
        ));
        for secs in [7, 8, 9] {
            assert!(
                matches!(
                    stall.observe(Some("extracting"), None, t0 + Duration::from_secs(secs)),
                    StallOutcome::Progress
                ),
                "partial poll at +{secs}s must pass through"
            );
        }
        assert!(matches!(
            stall.observe(Some("extracting"), Some(5), t0 + Duration::from_secs(10)),
            StallOutcome::Stalled
        ));
    }
}
