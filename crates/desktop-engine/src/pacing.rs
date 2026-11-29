//! Viewer video presentation pacer engineered for zero-drop 120/144/360 Hz dragging.
//!
//! Directly addresses the root causes identified in the drag-pacing audit:
//! - **`LowLatency` mode**: strict single-slot drain-to-latest (capacity = 1). Never latches at
//!   a sticky +1 frame (+8.33 ms) delay when two decoded frames overlap; always delivers the
//!   freshest decoded frame immediately.
//! - **`Balanced` mode**: smooths genuine network arrival jitter without misclassifying
//!   event-driven desktop capture gaps (e.g., 90 fps mouse drags on a 120 Hz ProMotion display)
//!   as network stalls or re-entering 36 ms re-priming freezes whenever the queue drains.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use crate::settings::FramePacingMode;

const BALANCED_MAX_CAPACITY: usize = 4;
const BALANCED_INITIAL_PRIME_WAIT: Duration = Duration::from_millis(24);
const EVENT_DRIVEN_GAP_THRESHOLD: Duration = Duration::from_millis(12);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PacerStats {
    pub depth: usize,
    pub target_depth: usize,
    pub dropped_superseded: u64,
}

/// Bounded presentation queue decoupling decode cadence from display presentation.
pub struct PresentPacer<T> {
    mode: FramePacingMode,
    queue: VecDeque<(T, Instant)>,
    target_depth: usize,
    initial_primed: bool,
    priming_started_at: Option<Instant>,
    last_arrival: Option<Instant>,
    dropped_superseded: u64,
}

impl<T> PresentPacer<T> {
    pub fn new(mode: FramePacingMode) -> Self {
        Self {
            mode,
            queue: VecDeque::with_capacity(BALANCED_MAX_CAPACITY),
            target_depth: match mode {
                FramePacingMode::LowLatency => 1,
                FramePacingMode::Balanced => 2,
            },
            initial_primed: false,
            priming_started_at: None,
            last_arrival: None,
            dropped_superseded: 0,
        }
    }

    pub fn mode(&self) -> FramePacingMode {
        self.mode
    }

    pub fn set_mode(&mut self, mode: FramePacingMode) {
        if self.mode == mode {
            return;
        }
        self.mode = mode;
        self.target_depth = match mode {
            FramePacingMode::LowLatency => 1,
            FramePacingMode::Balanced => 2,
        };
        if mode == FramePacingMode::LowLatency {
            // Drain immediately down to the single latest frame.
            while self.queue.len() > 1 {
                let _ = self.queue.pop_front();
                self.dropped_superseded += 1;
            }
        }
    }

    pub fn push(&mut self, frame: T, now: Instant) {
        self.last_arrival = Some(now);
        match self.mode {
            FramePacingMode::LowLatency => {
                // Drain-to-latest: keep at most 1 unconsumed frame so there is never a
                // sticky +1 frame latency backlog.
                while !self.queue.is_empty() {
                    let _ = self.queue.pop_front();
                    self.dropped_superseded += 1;
                }
                self.queue.push_back((frame, now));
            }
            FramePacingMode::Balanced => {
                if !self.initial_primed && self.priming_started_at.is_none() {
                    self.priming_started_at = Some(now);
                }
                while self.queue.len() >= BALANCED_MAX_CAPACITY {
                    let _ = self.queue.pop_front();
                    self.dropped_superseded += 1;
                }
                self.queue.push_back((frame, now));
            }
        }
    }

    /// Pops the next frame ready for immediate presentation.
    ///
    /// - In `LowLatency`: always pops the latest frame immediately (leaving depth == 0).
    /// - In `Balanced`: only primes once at stream start; after that, draining to empty on
    ///   event-driven desktop pauses (e.g. 90 fps drag on 120 Hz) NEVER re-enters a priming
    ///   stall — the next arriving frame presents immediately.
    pub fn pop_ready(&mut self, now: Instant) -> Option<T> {
        if self.queue.is_empty() {
            return None;
        }
        match self.mode {
            FramePacingMode::LowLatency => {
                // Always take the freshest frame in case mode switched or multiple frames existed.
                while self.queue.len() > 1 {
                    let _ = self.queue.pop_front();
                    self.dropped_superseded += 1;
                }
                self.queue.pop_front().map(|(f, _)| f)
            }
            FramePacingMode::Balanced => {
                if !self.initial_primed {
                    let waited = self
                        .priming_started_at
                        .map_or(Duration::ZERO, |t| now.saturating_duration_since(t));
                    if self.queue.len() < self.target_depth && waited < BALANCED_INITIAL_PRIME_WAIT
                    {
                        return None;
                    }
                    self.initial_primed = true;
                }
                // If an event-driven pause caused a fresh burst after a gap, trim surplus above
                // target_depth so latency never creeps upward.
                let after_gap = self.last_arrival.is_some_and(|t| {
                    now.saturating_duration_since(t) >= EVENT_DRIVEN_GAP_THRESHOLD
                });
                let max_keep = if after_gap { 1 } else { self.target_depth };
                while self.queue.len() > max_keep {
                    let _ = self.queue.pop_front();
                    self.dropped_superseded += 1;
                }
                self.queue.pop_front().map(|(f, _)| f)
            }
        }
    }

    pub fn stats(&self) -> PacerStats {
        PacerStats {
            depth: self.queue.len(),
            target_depth: self.target_depth,
            dropped_superseded: self.dropped_superseded,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn low_latency_drains_to_latest_with_zero_sticky_backlog() {
        let mut pacer = PresentPacer::new(FramePacingMode::LowLatency);
        let t0 = Instant::now();
        pacer.push(1u64, t0);
        pacer.push(2u64, t0 + Duration::from_millis(2));
        pacer.push(3u64, t0 + Duration::from_millis(4));

        assert_eq!(pacer.stats().depth, 1);
        assert_eq!(pacer.stats().dropped_superseded, 2);
        assert_eq!(pacer.pop_ready(t0 + Duration::from_millis(5)), Some(3));
        assert_eq!(pacer.stats().depth, 0);
        assert_eq!(pacer.pop_ready(t0 + Duration::from_millis(6)), None);
    }

    #[test]
    fn balanced_mode_does_not_reprime_stall_on_event_driven_90fps_drag() {
        let mut pacer = PresentPacer::new(FramePacingMode::Balanced);
        let t0 = Instant::now();
        // Initial stream start primes with 2 frames.
        pacer.push(1u64, t0);
        assert_eq!(pacer.pop_ready(t0 + Duration::from_millis(4)), None);
        pacer.push(2u64, t0 + Duration::from_millis(8));
        assert_eq!(pacer.pop_ready(t0 + Duration::from_millis(8)), Some(1));
        assert_eq!(pacer.pop_ready(t0 + Duration::from_millis(16)), Some(2));
        assert_eq!(pacer.stats().depth, 0);

        // Simulated 90fps drag on 120Hz monitor: queue naturally empties for one vsync (16.7ms gap).
        // Next arriving frame MUST present immediately (zero 36ms re-priming freeze!).
        let t_next = t0 + Duration::from_millis(33);
        pacer.push(3u64, t_next);
        assert_eq!(pacer.pop_ready(t_next + Duration::from_millis(1)), Some(3));
    }
}
