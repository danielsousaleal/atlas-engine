use std::collections::VecDeque;
use std::time::Instant;

#[derive(Debug, Clone, Copy, Default)]
pub struct LatencySnapshot {
    pub count: u64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
}

#[derive(Debug)]
pub struct RequestMetrics {
    samples_us: VecDeque<u32>,
    cap: usize,
    total: u64,
    started: Instant,
}

impl Default for RequestMetrics {
    fn default() -> Self {
        Self::new()
    }
}

impl RequestMetrics {
    pub fn new() -> Self {
        Self {
            samples_us: VecDeque::new(),
            cap: 50_000,
            total: 0,
            started: Instant::now(),
        }
    }

    pub fn record(&mut self, latency_us: u64) {
        self.total += 1;
        let v = latency_us.min(u32::MAX as u64) as u32;
        if self.samples_us.len() >= self.cap {
            self.samples_us.pop_front();
        }
        self.samples_us.push_back(v);
    }

    pub fn total(&self) -> u64 {
        self.total
    }

    pub fn elapsed_secs(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    pub fn ops_per_second(&self) -> f64 {
        let e = self.elapsed_secs();
        if e <= 1e-9 {
            self.total as f64
        } else {
            self.total as f64 / e
        }
    }

    pub fn latency_snapshot(&self) -> LatencySnapshot {
        if self.samples_us.is_empty() {
            return LatencySnapshot::default();
        }
        let mut v: Vec<u32> = self.samples_us.iter().copied().collect();
        v.sort_unstable();
        let n = v.len();
        let pick = |q: f64| -> f64 {
            let idx = ((q * n as f64).ceil() as usize).saturating_sub(1).min(n - 1);
            v[idx] as f64 / 1000.0
        };
        LatencySnapshot {
            count: self.total,
            p50_ms: pick(0.50),
            p95_ms: pick(0.95),
            p99_ms: pick(0.99),
            max_ms: v[n - 1] as f64 / 1000.0,
        }
    }

    pub fn sample_count(&self) -> usize {
        self.samples_us.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn histogram_empty_defaults() {
        let m = RequestMetrics::new();
        let s = m.latency_snapshot();
        assert_eq!(s.count, 0);
        assert_eq!(s.p50_ms, 0.0);
    }

    #[test]
    fn histogram_percentiles_ordered() {
        let mut m = RequestMetrics::new();
        for i in 1..=1000u64 {
            m.record(i);
        }
        let s = m.latency_snapshot();
        assert_eq!(s.count, 1000);
        assert!((s.p50_ms - 0.5).abs() < 0.001);
        assert!((s.p95_ms - 0.95).abs() < 0.001);
        assert!((s.p99_ms - 0.99).abs() < 0.001);
        assert!((s.max_ms - 1.0).abs() < 0.001);
    }

    #[test]
    fn histogram_constant_samples() {
        let mut m = RequestMetrics::new();
        for _ in 0..50 {
            m.record(2500);
        }
        let s = m.latency_snapshot();
        assert!((s.p50_ms - 2.5).abs() < 1e-9);
        assert!((s.p99_ms - 2.5).abs() < 1e-9);
        assert_eq!(s.count, 50);
    }

    #[test]
    fn histogram_ring_cap_bounds_memory() {
        let mut m = RequestMetrics::new();
        for i in 0..120_000u64 {
            m.record(i % 1000);
        }
        assert_eq!(m.sample_count(), m.cap);
        assert_eq!(m.total(), 120_000);
        assert!(m.latency_snapshot().p50_ms <= 1.0);
    }

    #[test]
    fn ops_per_second_starts_positive() {
        let mut m = RequestMetrics::new();
        for _ in 0..10 {
            m.record(100);
        }
        assert!(m.ops_per_second() > 0.0);
        assert!(m.elapsed_secs() >= 0.0);
    }

    #[test]
    fn latency_u64_saturates_safely() {
        let mut m = RequestMetrics::new();
        m.record(u64::MAX);
        let s = m.latency_snapshot();
        assert!(s.max_ms > 1_000_000.0);
        assert!(s.max_ms.is_finite());
    }
}
