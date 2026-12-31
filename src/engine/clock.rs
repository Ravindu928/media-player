//! The clock that sound and picture are both timed against.

use std::time::{Duration, Instant};

/// Below this, the clock drifts gently towards the sound card's time. Reports
/// from the sound card jitter by a few milliseconds, which would make video
/// judder if they were followed exactly.
const SMOOTH_LIMIT: f64 = 0.04;
const SMOOTH_FACTOR: f64 = 0.1;

#[derive(Debug, Clone, Copy)]
pub struct Clock {
    /// Media time, in seconds, at the instant `at`.
    position: f64,
    at: Instant,
    /// Media seconds per real second; 0 while stopped.
    rate: f64,
}

impl Clock {
    pub fn stopped(position: f64) -> Self {
        Self {
            position,
            at: Instant::now(),
            rate: 0.0,
        }
    }

    pub fn at(&self, time: Instant) -> f64 {
        let elapsed = if time >= self.at {
            (time - self.at).as_secs_f64()
        } else {
            -(self.at - time).as_secs_f64()
        };
        self.position + elapsed * self.rate
    }

    pub fn start(&mut self, rate: f64, now: Instant) {
        self.position = self.at(now);
        self.at = now;
        self.rate = rate;
    }

    pub fn stop(&mut self, now: Instant) {
        self.start(0.0, now);
    }

    /// Records that the media time `position` is heard at `time`.
    pub fn follow(&mut self, position: f64, time: Instant, rate: f64) {
        let predicted = self.at(time);
        let error = position - predicted;
        self.position = if self.rate > 0.0 && error.abs() < SMOOTH_LIMIT {
            predicted + error * SMOOTH_FACTOR
        } else {
            position
        };
        self.at = time;
        self.rate = rate;
    }

    pub fn is_stopped(&self) -> bool {
        self.rate == 0.0
    }

    /// Real time until the clock reaches `position`, or `None` while stopped.
    pub fn time_until(&self, position: f64, now: Instant) -> Option<Duration> {
        (self.rate > 0.0).then(|| {
            Duration::from_secs_f64(((position - self.at(now)) / self.rate).clamp(0.0, 3600.0))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_stops_and_follows() {
        let start = Instant::now();
        let later = |ms| start + Duration::from_millis(ms);
        let mut clock = Clock::stopped(10.0);
        assert_eq!(clock.at(later(500)), 10.0);

        clock.start(2.0, start);
        assert!((clock.at(later(500)) - 11.0).abs() < 1e-3);

        // A small error is smoothed, a large one is taken over at once.
        clock.follow(11.02, later(500), 2.0);
        assert!((clock.at(later(500)) - 11.002).abs() < 1e-3);
        clock.follow(5.0, later(500), 1.0);
        assert!((clock.at(later(1500)) - 6.0).abs() < 1e-3);

        clock.stop(later(1500));
        assert!((clock.at(later(9000)) - 6.0).abs() < 1e-3);
    }
}
