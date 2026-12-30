use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

pub type Job = Box<dyn FnOnce() + Send + 'static>;

pub struct TaskScheduler {
    tx: Option<SyncSender<Job>>,
    handles: Vec<JoinHandle<()>>,
    stop: Arc<AtomicBool>,
    submitted: u64,
}

impl TaskScheduler {
    pub fn new(workers: usize, queue_cap: usize) -> Self {
        let workers = workers.max(1);
        let (tx, rx) = mpsc::sync_channel::<Job>(queue_cap.max(1));
        let rx = Arc::new(std::sync::Mutex::new(rx));
        let stop = Arc::new(AtomicBool::new(false));
        let mut handles = Vec::with_capacity(workers);
        for i in 0..workers {
            let rx = Arc::clone(&rx);
            let stop = Arc::clone(&stop);
            let h = thread::Builder::new()
                .name(format!("atlas-worker-{}", i))
                .spawn(move || loop {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let job = {
                        let guard = rx.lock().unwrap();
                        match guard.try_recv() {
                            Ok(j) => Some(j),
                            Err(mpsc::TryRecvError::Empty) => None,
                            Err(mpsc::TryRecvError::Disconnected) => break,
                        }
                    };
                    match job {
                        Some(j) => j(),
                        None => thread::sleep(std::time::Duration::from_millis(2)),
                    }
                })
                .expect("spawn worker");
            handles.push(h);
        }
        Self { tx: Some(tx), handles, stop, submitted: 0 }
    }

    pub fn submit<F: FnOnce() + Send + 'static>(&mut self, f: F) -> Result<(), String> {
        let tx = self.tx.as_ref().ok_or_else(|| "scheduler shutdown".to_string())?;
        tx.try_send(Box::new(f)).map_err(|_| "scheduler queue full".to_string())?;
        self.submitted += 1;
        Ok(())
    }

    pub fn submitted(&self) -> u64 {
        self.submitted
    }

    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.tx = None;
        for h in self.handles.drain(..) {
            let _ = h.join();
        }
    }
}

impl Drop for TaskScheduler {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;
    use std::sync::Mutex;
    use std::time::Duration;

    #[test]
    fn scheduler_runs_submitted_tasks() {
        let mut s = TaskScheduler::new(2, 16);
        let counter = Arc::new(AtomicU64::new(0));
        for _ in 0..10 {
            let c = Arc::clone(&counter);
            s.submit(move || {
                c.fetch_add(1, Ordering::SeqCst);
            })
            .unwrap();
        }
        for _ in 0..100 {
            if counter.load(Ordering::SeqCst) == 10 {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(counter.load(Ordering::SeqCst), 10);
        assert_eq!(s.submitted(), 10);
    }

    #[test]
    fn scheduler_executes_concurrently() {
        let mut s = TaskScheduler::new(4, 64);
        let active = Arc::new(AtomicU64::new(0));
        let max_seen = Arc::new(AtomicU64::new(0));
        let done = Arc::new(AtomicU64::new(0));
        for _ in 0..8 {
            let a = Arc::clone(&active);
            let m = Arc::clone(&max_seen);
            let d = Arc::clone(&done);
            s.submit(move || {
                let cur = a.fetch_add(1, Ordering::SeqCst) + 1;
                let mut old = m.load(Ordering::SeqCst);
                while cur > old {
                    match m.compare_exchange(old, cur, Ordering::SeqCst, Ordering::SeqCst) {
                        Ok(_) => break,
                        Err(x) => old = x,
                    }
                }
                thread::sleep(Duration::from_millis(5));
                a.fetch_sub(1, Ordering::SeqCst);
                d.fetch_add(1, Ordering::SeqCst);
            })
            .unwrap();
        }
        for _ in 0..200 {
            if done.load(Ordering::SeqCst) == 8 {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(done.load(Ordering::SeqCst), 8);
        assert!(max_seen.load(Ordering::SeqCst) >= 2);
    }

    #[test]
    fn scheduler_queue_full_reports_error() {
        let mut s = TaskScheduler::new(1, 1);
        let (started_tx, started_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        s.submit(move || {
            let _ = started_tx.send(());
            let _ = release_rx.recv();
        })
        .unwrap();
        started_rx.recv().unwrap();
        s.submit(|| {}).unwrap();
        let res = s.submit(|| {});
        assert!(res.is_err());
        let _ = release_tx.send(());
        s.shutdown();
    }

    #[test]
    fn scheduler_shutdown_joins_workers() {
        let mut s = TaskScheduler::new(3, 8);
        let flag = Arc::new(Mutex::new(0u32));
        let f = Arc::clone(&flag);
        s.submit(move || {
            *f.lock().unwrap() = 1;
        })
        .unwrap();
        thread::sleep(Duration::from_millis(10));
        s.shutdown();
        assert_eq!(*flag.lock().unwrap(), 1);
        assert!(s.submit(|| {}).is_err());
    }
}
