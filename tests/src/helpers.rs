//! Shared helpers for the ATLAS acceptance tests.

#![allow(dead_code)]

use atlas_bindings::{OptHost, OptVm, OptWeights};
use atlas_core::json::Json;
use atlas_core::*;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub fn tmp_dir(tag: &str) -> PathBuf {
    let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let p = std::env::temp_dir().join(format!("atlas-test-{}-{}-{}", std::process::id(), tag, n));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

pub fn host(id: u64, threads: u32, ram_mb: u64) -> HostSpec {
    HostSpec {
        id,
        cpus_phys: threads,
        threads,
        ram_mb,
        storage_gb: 2000,
        net_mbps: 20000,
        numa_nodes: 2,
        gpus: 1,
        vram_mb: 16384,
        failure_domain: 0,
        power_idle_w: 100,
        power_peak_w: 100 + threads * 4,
        state: HostState::Online,
    }
}

pub fn simple_host(id: u64) -> HostSpec {
    host(id, 16, 65536)
}

pub fn vm(id: u64, tenant: u32, cpu: u32, ram_mb: u64) -> VmSpec {
    VmSpec {
        id,
        tenant,
        priority: 100,
        cpu_min: cpu,
        cpu_max: cpu,
        ram_min_mb: ram_mb,
        ram_max_mb: ram_mb,
        storage_gb: 20,
        net_mbps: 500,
        gpus: 0,
        vram_mb: 0,
        affinity_group: 0,
        anti_affinity_group: 0,
        numa_strict: false,
        overcommit: 0,
    }
}

pub fn mem_cluster() -> Cluster {
    Cluster::new(ClusterOptions::default()).unwrap()
}

pub fn policy_path() -> Option<PathBuf> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("policy/build/atlas-policy");
    if p.exists() {
        Some(p)
    } else {
        None
    }
}

pub fn cluster_with_policy() -> Option<Cluster> {
    let p = policy_path()?;
    Some(
        Cluster::new(ClusterOptions { policy_bin: Some(p), ..Default::default() }).unwrap(),
    )
}

pub fn opt_host(spec: &HostSpec) -> OptHost {
    OptHost {
        id: spec.id,
        cpu: spec.threads as u64,
        ram_mb: spec.ram_mb,
        storage_gb: spec.storage_gb,
        net_mbps: spec.net_mbps,
        vram_mb: spec.vram_mb,
        gpus: spec.gpus as u32,
        numa_nodes: spec.numa_nodes.max(1) as u32,
        failure_domain: spec.failure_domain,
        online: if spec.state.schedulable() { 1 } else { 0 },
        power_idle_w: spec.power_idle_w,
        power_peak_w: spec.power_peak_w,
        cpus_phys: spec.cpus_phys,
        pad: 0,
    }
}

pub fn opt_vm(spec: &VmSpec, current: Option<u64>) -> OptVm {
    OptVm {
        id: spec.id,
        cpu_min: spec.cpu_min as u64,
        cpu_max: spec.cpu_max as u64,
        ram_min_mb: spec.ram_min_mb,
        ram_max_mb: spec.ram_max_mb,
        storage_gb: spec.storage_gb,
        net_mbps: spec.net_mbps,
        vram_mb: spec.vram_mb,
        current_host: current.unwrap_or(atlas_bindings::OPT_HOST_NONE),
        gpus: spec.gpus as u32,
        tenant: spec.tenant,
        priority: spec.priority as u32,
        overcommit: spec.overcommit as u32,
        numa_strict: if spec.numa_strict { 1 } else { 0 },
        affinity_group: spec.affinity_group,
        anti_affinity_group: spec.anti_affinity_group,
        pad: 0,
    }
}

pub fn weights() -> OptWeights {
    OptWeights::default()
}

pub fn jget_u64(j: &Json, key: &str) -> u64 {
    j.get(key).and_then(|v| v.as_u64()).unwrap_or(0)
}

pub fn jget_bool(j: &Json, key: &str) -> bool {
    j.get(key).and_then(|v| v.as_bool()).unwrap_or(false)
}

/// Deterministic RNG for property tests (SplitMix64).
pub struct Rng(pub u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed)
    }
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    pub fn below(&mut self, n: u64) -> u64 {
        if n == 0 {
            0
        } else {
            self.next() % n
        }
    }
}

pub fn hash_body(s: &str) -> u64 {
    atlas_core::parse::request_hash(s)
}
