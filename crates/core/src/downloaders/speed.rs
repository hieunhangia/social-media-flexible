use std::collections::VecDeque;
use std::time::{Duration, Instant};

const WINDOW_DURATION: Duration = Duration::from_millis(1500);
const EWMA_ALPHA: f64 = 0.35;

pub struct SpeedEstimator {
    samples: VecDeque<(Instant, u64)>,
    ewma_bps: f64,
    initialized: bool,
}

impl Default for SpeedEstimator {
    fn default() -> Self {
        Self::new()
    }
}

impl SpeedEstimator {
    pub fn new() -> Self {
        Self {
            samples: VecDeque::with_capacity(16),
            ewma_bps: 0.0,
            initialized: false,
        }
    }

    pub fn record(&mut self, total_downloaded_bytes: u64) -> u64 {
        self.record_at(Instant::now(), total_downloaded_bytes)
    }

    pub fn record_at(&mut self, now: Instant, total_downloaded_bytes: u64) -> u64 {
        while let Some((ts, _)) = self.samples.front() {
            if now.saturating_duration_since(*ts) > WINDOW_DURATION && self.samples.len() > 1 {
                self.samples.pop_front();
            } else {
                break;
            }
        }

        let instant_bps = if let Some((oldest_ts, oldest_bytes)) = self.samples.front() {
            let elapsed = now.saturating_duration_since(*oldest_ts).as_secs_f64();
            if elapsed > 0.001 {
                total_downloaded_bytes.saturating_sub(*oldest_bytes) as f64 / elapsed
            } else {
                self.ewma_bps
            }
        } else {
            0.0
        };

        self.samples.push_back((now, total_downloaded_bytes));

        if !self.initialized {
            if instant_bps > 0.0 {
                self.ewma_bps = instant_bps;
                self.initialized = true;
            }
        } else {
            self.ewma_bps = EWMA_ALPHA * instant_bps + (1.0 - EWMA_ALPHA) * self.ewma_bps;
        }

        self.speed_bps()
    }

    pub fn speed_bps(&self) -> u64 {
        if self.ewma_bps.is_finite() && self.ewma_bps > 0.0 {
            self.ewma_bps.round() as u64
        } else {
            0
        }
    }

    pub fn eta_secs(&self, remaining_bytes: u64) -> Option<f64> {
        let bps = self.ewma_bps;
        if !bps.is_finite() || bps <= 0.0 {
            return None;
        }
        Some(remaining_bytes as f64 / bps)
    }
}
