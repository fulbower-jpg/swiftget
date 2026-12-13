use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Global bandwidth limiter shared by all active HTTP connections and torrent peers.
pub struct SpeedLimiter {
    limit_bps: AtomicU64,
    start: Instant,
    next_secs: Mutex<f64>,
}

impl SpeedLimiter {
    pub fn new() -> Self {
        Self {
            limit_bps: AtomicU64::new(0),
            start: Instant::now(),
            next_secs: Mutex::new(0.0),
        }
    }

    pub fn set_limit_kbps(&self, kbps: u64) {
        self.limit_bps.store(kbps.saturating_mul(1024), Ordering::Relaxed);
    }

    pub async fn wait(&self, bytes: usize) {
        let limit = self.limit_bps.load(Ordering::Relaxed);
        if limit == 0 || bytes == 0 {
            return;
        }
        let delay = {
            let mut next = self.next_secs.lock().unwrap();
            let now = self.start.elapsed().as_secs_f64();
            if *next < now {
                *next = now;
            }
            *next += (bytes as f64) / (limit as f64);
            *next - now
        };
        if delay > 0.05 {
            tokio::time::sleep(Duration::from_secs_f64(delay)).await;
        }
    }
}
