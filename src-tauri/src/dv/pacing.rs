//! Frame pacing for the preview stream. Deadlines are anchored to a fixed
//! schedule (`start + n × interval`) instead of `sleep(interval)` after each
//! frame, so per-frame decode/encode/send cost does not accumulate as
//! progressive lag — the drift the naive sleep loop produces at 25 fps.

use std::time::{Duration, Instant};

/// How far behind schedule the stream may fall before the pacer re-anchors
/// at "now" instead of racing through a burst of overdue frames. A stall this
/// long (blocked source, suspended process) is a discontinuity to recover
/// from, not lag to catch up on.
pub const RESYNC_AFTER: Duration = Duration::from_millis(250);

/// Computes how long the streaming loop must sleep before each next frame,
/// keeping the schedule anchored so costs don't drift and re-anchoring after
/// a long stall.
pub struct FramePacer {
    interval: Duration,
    next_deadline: Option<Instant>,
}

impl FramePacer {
    pub fn new(interval: Duration) -> Self {
        FramePacer {
            interval,
            next_deadline: None,
        }
    }

    /// Switches the frame cadence (PAL ↔ NTSC source swap) and re-anchors the
    /// schedule; a no-op when the interval is unchanged.
    pub fn set_interval(&mut self, interval: Duration) {
        if interval != self.interval {
            self.interval = interval;
            self.next_deadline = None;
        }
    }

    /// Advances the schedule one frame and returns how long to sleep from
    /// `now` until that frame is due. Returns zero when already overdue (the
    /// loop catches up by not sleeping); re-anchors after a stall longer than
    /// [`RESYNC_AFTER`].
    pub fn delay_until_next(&mut self, now: Instant) -> Duration {
        let scheduled = match self.next_deadline {
            Some(deadline) => deadline + self.interval,
            None => now + self.interval,
        };
        let deadline = if now.saturating_duration_since(scheduled) > RESYNC_AFTER {
            now + self.interval
        } else {
            scheduled
        };
        self.next_deadline = Some(deadline);
        deadline.saturating_duration_since(now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INTERVAL: Duration = Duration::from_millis(40);

    #[test]
    fn paces_at_the_interval_when_frames_cost_nothing() {
        let mut pacer = FramePacer::new(INTERVAL);
        let mut now = Instant::now();

        for _ in 0..5 {
            let delay = pacer.delay_until_next(now);
            assert_eq!(delay, INTERVAL);
            now += delay;
        }
    }

    #[test]
    fn absorbs_per_frame_cost_without_accumulating_drift() {
        let cost = Duration::from_millis(10);
        let mut pacer = FramePacer::new(INTERVAL);
        let start = Instant::now();

        // Frame 0 is emitted at `start` and costs 10 ms before the pacer is
        // first consulted, which anchors the schedule grid at `start + cost`.
        let mut now = start + cost;
        for frame in 1..=50u32 {
            now += pacer.delay_until_next(now);
            // The naive sleep loop would put frame n at n × 50 ms — lag that
            // grows by 10 ms every frame. The anchored schedule keeps every
            // frame at n × 40 ms behind one constant cost offset.
            assert_eq!(
                now.duration_since(start),
                INTERVAL * frame + cost,
                "frame {frame} must sit on the schedule grid",
            );
            now += cost;
        }
    }

    #[test]
    fn a_late_frame_eats_into_the_next_delay_and_realigns() {
        let mut pacer = FramePacer::new(INTERVAL);
        let start = Instant::now();

        assert_eq!(pacer.delay_until_next(start), INTERVAL); // due at +40ms

        // The next frame arrives 20 ms late (at +100ms, due +80ms): no sleep.
        let late = start + Duration::from_millis(100);
        assert_eq!(pacer.delay_until_next(late), Duration::ZERO);

        // The following delay realigns to the original grid (+120ms).
        assert_eq!(
            pacer.delay_until_next(late),
            Duration::from_millis(20),
            "the schedule stays anchored to the start, not to the late frame",
        );
    }

    #[test]
    fn reanchors_after_a_long_stall_instead_of_bursting() {
        let mut pacer = FramePacer::new(INTERVAL);
        let start = Instant::now();
        pacer.delay_until_next(start); // due at +40ms

        // Stall far past the resync threshold.
        let stalled = start + Duration::from_secs(2);
        assert_eq!(
            pacer.delay_until_next(stalled),
            INTERVAL,
            "a long stall must re-anchor, not return a burst of zero delays",
        );
        assert_eq!(pacer.delay_until_next(stalled + INTERVAL), INTERVAL);
    }

    #[test]
    fn switching_the_interval_reanchors_the_schedule() {
        let ntsc = Duration::from_nanos(33_366_667);
        let mut pacer = FramePacer::new(INTERVAL);
        let now = Instant::now();
        pacer.delay_until_next(now);

        pacer.set_interval(ntsc);

        assert_eq!(
            pacer.delay_until_next(now + INTERVAL),
            ntsc,
            "a PAL→NTSC swap must pace at the new cadence immediately",
        );
    }
}
