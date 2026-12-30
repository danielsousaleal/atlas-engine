//! Background task scheduler: reservation expiry and periodic snapshots.

use crate::cluster::Cluster;
use crate::metrics::now_ms;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub struct Scheduler {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    pub ticks: Arc<AtomicU64>,
    pub expiries: Arc<AtomicU64>,
    pub snapshots: Arc<AtomicU64>,
}

impl Scheduler {
    pub fn start(cluster: Arc<Cluster>, tick_ms: u64, snapshot_every: u32) -> Scheduler {
        let stop = Arc::new(AtomicBool::new(false));
        let ticks = Arc::new(AtomicU64::new(0));
        let expiries = Arc::new(AtomicU64::new(0));
        let snapshots = Arc::new(AtomicU64::new(0));
        let s2 = stop.clone();
        let t2 = ticks.clone();
        let e2 = expiries.clone();
        let sn2 = snapshots.clone();
        let handle = thread::Builder::new()
            .name("atlas-scheduler".into())
            .spawn(move || {
                let mut n: u32 = 0;
                while !s2.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(tick_ms.max(10)));
                    t2.fetch_add(1, Ordering::Relaxed);
                    let expired = cluster.expire_reservations(now_ms());
                    e2.fetch_add(expired as u64, Ordering::Relaxed);
                    n = n.wrapping_add(1);
                    if snapshot_every > 0 && n % snapshot_every == 0 {
                        if let Ok(info) = cluster.snapshot() {
                            let _ = info;
                            sn2.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            })
            .expect("spawn scheduler");
        Scheduler { stop, handle: Some(handle), ticks, expiries, snapshots }
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for Scheduler {
    fn drop(&mut self) {
        self.stop();
    }
}
