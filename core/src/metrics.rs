//! Runtime metrics: counters, latency percentiles and operation rate.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

#[derive(Default, Clone, Copy, Debug)]
pub struct LatencySnapshot {
    pub count: u64,
    pub p50: u64,
    pub p95: u64,
    pub p99: u64,
}

#[derive(Default)]
struct LatencyRing {
    samples: Vec<u64>,
    pos: usize,
    total: u64,
}

const LAT_CAP: usize = 4096;

impl LatencyRing {
    fn push(&mut self, v: u64) {
        if self.samples.len() < LAT_CAP {
            self.samples.push(v);
        } else {
            self.samples[self.pos] = v;
            self.pos = (self.pos + 1) % LAT_CAP;
        }
        self.total += 1;
    }
    fn snapshot(&self) -> LatencySnapshot {
        if self.samples.is_empty() {
            return LatencySnapshot { count: self.total, p50: 0, p95: 0, p99: 0 };
        }
        let mut v = self.samples.clone();
        v.sort_unstable();
        let pick = |q: f64| -> u64 {
            let idx = ((v.len() as f64 - 1.0) * q).round() as usize;
            v[idx.min(v.len() - 1)]
        };
        LatencySnapshot { count: self.total, p50: pick(0.50), p95: pick(0.95), p99: pick(0.99) }
    }
}

struct RateWindow {
    start: Instant,
    count: u64,
    window_ops: u64,
}

impl Default for RateWindow {
    fn default() -> Self {
        RateWindow { start: Instant::now(), count: 0, window_ops: 0 }
    }
}

#[derive(Default)]
pub struct Metrics {
    pub ops_total: AtomicU64,
    pub ops_rejected: AtomicU64,
    pub vm_created: AtomicU64,
    pub vm_deleted: AtomicU64,
    pub hosts_added: AtomicU64,
    pub migrations_ok: AtomicU64,
    pub migrations_failed: AtomicU64,
    pub reservation_expiries: AtomicU64,
    pub recoveries: AtomicU64,
    pub torn_records: AtomicU64,
    pub policy_failures: AtomicU64,
    pub wal_commits: AtomicU64,
    pub snapshots: AtomicU64,
    lat: Mutex<LatencyRing>,
    rate: Mutex<RateWindow>,
}

impl Metrics {
    pub fn new() -> Metrics {
        Metrics {
            rate: Mutex::new(RateWindow { start: Instant::now(), count: 0, window_ops: 0 }),
            ..Default::default()
        }
    }

    pub fn observe(&self, latency_us: u64) {
        self.ops_total.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut g) = self.lat.lock() {
            g.push(latency_us);
        }
        if let Ok(mut r) = self.rate.lock() {
            r.count += 1;
            r.window_ops += 1;
        }
    }

    pub fn latency(&self) -> LatencySnapshot {
        match self.lat.lock() {
            Ok(g) => g.snapshot(),
            Err(_) => LatencySnapshot::default(),
        }
    }

    /// Operations per second over the current process lifetime.
    pub fn ops_per_sec(&self) -> f64 {
        match self.rate.lock() {
            Ok(r) => {
                let secs = r.start.elapsed().as_secs_f64();
                if secs <= 0.0 {
                    0.0
                } else {
                    r.count as f64 / secs
                }
            }
            Err(_) => 0.0,
        }
    }
}
