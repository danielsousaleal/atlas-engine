//! Deterministic synthetic infrastructure generator (SplitMix64, configurable seed).

use atlas_core::model::*;

/// SplitMix64: small, fast, fully deterministic.
pub struct Rng {
    state: u64,
}

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng { state: seed.wrapping_add(0x9e37_79b9_7f4a_7c15) }
    }
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    pub fn below(&mut self, n: u64) -> u64 {
        if n == 0 {
            0
        } else {
            self.next_u64() % n
        }
    }
    pub fn chance(&mut self, num: u64, den: u64) -> bool {
        self.below(den) < num
    }
    /// Weighted pick: weights must be non-empty; returns an index.
    pub fn weighted(&mut self, weights: &[u64]) -> usize {
        let total: u64 = weights.iter().sum();
        let mut r = self.below(total.max(1));
        for (i, w) in weights.iter().enumerate() {
            if r < *w {
                return i;
            }
            r -= *w;
        }
        weights.len().saturating_sub(1)
    }
}

#[derive(Clone, Debug)]
pub struct HostProfile {
    pub name: &'static str,
    pub threads: u32,
    pub ram_mb: u64,
    pub storage_gb: u64,
    pub net_mbps: u64,
    pub numa_nodes: u8,
    pub gpus: u8,
    pub vram_mb: u64,
    pub power_idle_w: u32,
    pub power_per_cpu_w: u32,
}

/// Host profiles sized from the VM density so that a scenario keeps a realistic
/// CPU utilisation (~75-85%) and RAM utilisation (~55-65%).
pub fn profiles_for(vms_per_host: f64) -> Vec<HostProfile> {
    let threads = (((vms_per_host * 4.72 / 0.72) as u32).max(32)).div_ceil(64) * 64;
    let ram_gb = (((vms_per_host * 14.1 / 0.75) as u64).max(128)).div_ceil(64) * 64;
    let storage_gb = (((vms_per_host * 100.0 / 0.58) as u64).max(512)).div_ceil(256) * 256;
    let net_mbps = (((vms_per_host * 275.0 / 0.55) as u64).max(10_000)).div_ceil(1000) * 1000;
    vec![
        HostProfile {
            name: "compute",
            threads,
            ram_mb: ram_gb * 1024,
            storage_gb,
            net_mbps,
            numa_nodes: 2,
            gpus: 0,
            vram_mb: 0,
            power_idle_w: 120,
            power_per_cpu_w: 4,
        },
        HostProfile {
            name: "gpu",
            threads: (threads / 2).max(16),
            ram_mb: ram_gb * 1024,
            storage_gb: storage_gb / 2,
            net_mbps,
            numa_nodes: 2,
            gpus: 4,
            vram_mb: 4 * 80 * 1024,
            power_idle_w: 150,
            power_per_cpu_w: 5,
        },
        HostProfile {
            name: "memory",
            threads,
            ram_mb: ram_gb * 2 * 1024,
            storage_gb,
            net_mbps,
            numa_nodes: 4,
            gpus: 0,
            vram_mb: 0,
            power_idle_w: 140,
            power_per_cpu_w: 4,
        },
    ]
}

pub fn default_profiles() -> Vec<HostProfile> {
    profiles_for(50.0)
}

#[derive(Clone, Debug)]
pub struct SimConfig {
    pub seed: u64,
    pub hosts: u64,
    pub vms: u64,
    pub tenant_count: u32,
    pub profiles: Vec<HostProfile>,
    /// Emulate a pre-existing cluster (first-fit current placement) for migration accounting.
    pub place_current: bool,
}

impl SimConfig {
    pub fn new(seed: u64, hosts: u64, vms: u64) -> SimConfig {
        SimConfig {
            seed,
            hosts,
            vms,
            tenant_count: 16,
            profiles: Vec::new(),
            place_current: true,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Instance {
    pub seed: u64,
    pub hosts: Vec<HostSpec>,
    pub vms: Vec<VmSpec>,
    /// host id currently running each VM, or `u64::MAX` when unplaced
    pub placement: Vec<u64>,
}

pub fn generate(cfg: &SimConfig) -> Instance {
    let mut rng = Rng::new(cfg.seed);
    let profiles = if cfg.profiles.is_empty() {
        let r = cfg.vms as f64 / cfg.hosts.max(1) as f64;
        profiles_for(r)
    } else {
        cfg.profiles.clone()
    };
    let gpu_pct: u64 = if cfg.vms > cfg.hosts.max(1) * 64 { 1 } else { 2 };

    let mut hosts = Vec::with_capacity(cfg.hosts as usize);
    for i in 0..cfg.hosts {
        let p = &profiles[rng.below(profiles.len() as u64) as usize];
        hosts.push(HostSpec {
            id: i + 1,
            cpus_phys: p.threads,
            threads: p.threads,
            ram_mb: p.ram_mb,
            storage_gb: p.storage_gb,
            net_mbps: p.net_mbps,
            numa_nodes: p.numa_nodes,
            gpus: p.gpus,
            vram_mb: p.vram_mb,
            failure_domain: (i % 8) as u32,
            power_idle_w: p.power_idle_w,
            power_peak_w: p.power_idle_w + p.power_per_cpu_w * p.threads,
            state: HostState::Online,
        });
    }

    let cpu_choices = [1u64, 2, 4, 8, 16, 32];
    let cpu_weights = [30u64, 25, 20, 15, 8, 2];
    let ram_choices = [1u64, 2, 4, 8, 16, 32, 64, 128];
    let ram_weights = [18u64, 20, 18, 16, 12, 8, 5, 3];

    let mut vms = Vec::with_capacity(cfg.vms as usize);
    for i in 0..cfg.vms {
        let cpu = cpu_choices[rng.weighted(&cpu_weights)];
        let ram_gb = ram_choices[rng.weighted(&ram_weights)];
        let gpu = rng.chance(gpu_pct, 100);
        let vram_mb = if gpu { 8 * 1024 } else { 0 };
        let mut spec = VmSpec {
            id: i + 1,
            tenant: rng.below(cfg.tenant_count.max(1) as u64) as TenantId,
            priority: (rng.below(4) as u8) + 1,
            cpu_min: cpu as u32,
            cpu_max: cpu as u32,
            ram_min_mb: ram_gb * 1024,
            ram_max_mb: ram_gb * 1024,
            storage_gb: 10 + rng.below(180),
            net_mbps: 50 + rng.below(450),
            gpus: if gpu { 1 } else { 0 },
            vram_mb,
            affinity_group: 0,
            anti_affinity_group: 0,
            numa_strict: rng.chance(8, 100),
            overcommit: 0,
        };
        if rng.chance(20, 100) {
            spec.overcommit |= 1;
            spec.cpu_max = spec.cpu_min * 2;
        }
        if rng.chance(10, 100) {
            spec.overcommit |= 2;
            spec.ram_max_mb = spec.ram_min_mb * 2;
        }
        vms.push(spec);
    }

    // affinity/anti-affinity groups: assign in small clusters
    let mut i = 0usize;
    while i < vms.len() {
        if rng.chance(3, 100) {
            let g = (rng.below(u32::MAX as u64 / 2) as u32) | 1;
            let members = 2 + rng.below(2) as usize;
            for k in 0..members {
                if i + k < vms.len() {
                    vms[i + k].affinity_group = g;
                }
            }
            i += members;
        } else {
            i += 1;
        }
    }
    let mut i = 0usize;
    while i < vms.len() {
        if rng.chance(4, 100) {
            let g = (rng.below(u32::MAX as u64 / 2) as u32) | 1;
            let members = 2 + rng.below(3) as usize;
            for k in 0..members {
                if i + k < vms.len() {
                    vms[i + k].anti_affinity_group = g;
                }
            }
            i += members;
        } else {
            i += 1;
        }
    }

    let mut placement = vec![u64::MAX; vms.len()];
    if cfg.place_current {
        // Emulate an existing cluster with first-fit over per-host counters.
        let nh = hosts.len();
        let mut free = vec![[0u64; 6]; nh];
        for (j, h) in hosts.iter().enumerate() {
            free[j] = [
                h.threads as u64,
                h.ram_mb,
                h.storage_gb,
                h.net_mbps,
                h.gpus as u64,
                h.vram_mb,
            ];
        }
        for (vi, v) in vms.iter().enumerate() {
            let need = [
                next_pow2(v.cpu_reserve() as u64),
                next_pow2(v.ram_reserve_gb()) * RAM_UNIT_MB,
                v.storage_gb,
                v.net_mbps,
                v.gpus as u64,
                v.vram_mb,
            ];
            let start = rng.below(nh as u64) as usize;
            for k in 0..nh {
                let j = (start + k) % nh;
                let mut ok = true;
                for d in 0..6 {
                    if free[j][d] < need[d] {
                        ok = false;
                        break;
                    }
                }
                if !ok {
                    continue;
                }
                if v.numa_strict {
                    let nn = hosts[j].numa_nodes.max(1) as u64;
                    if need[0] > hosts[j].threads as u64 / nn || need[1] > hosts[j].ram_mb / nn {
                        continue;
                    }
                }
                for d in 0..6 {
                    free[j][d] -= need[d];
                }
                placement[vi] = hosts[j].id;
                break;
            }
        }
    }

    Instance { seed: cfg.seed, hosts, vms, placement }
}

/// Scenario table of the specification (A..E).
pub fn scenario(name: &str) -> Option<(u64, u64)> {
    match name {
        "A" => Some((10, 100)),
        "B" => Some((100, 5_000)),
        "C" => Some((1_000, 50_000)),
        "D" => Some((5_000, 250_000)),
        "E" => Some((10_000, 1_000_000)),
        _ => None,
    }
}

pub fn scenario_names() -> [&'static str; 5] {
    ["A", "B", "C", "D", "E"]
}
