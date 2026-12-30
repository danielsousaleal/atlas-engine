use crate::optimizer::{AtlasOptHost, OptVmSpec};

#[derive(Debug, Clone, Copy)]
pub struct Scenario {
    pub name: &'static str,
    pub hosts: u32,
    pub vms: u32,
}

pub fn scenario_by_name(name: &str) -> Option<Scenario> {
    match name.to_uppercase().as_str() {
        "A" => Some(Scenario { name: "A", hosts: 10, vms: 100 }),
        "B" => Some(Scenario { name: "B", hosts: 100, vms: 5_000 }),
        "C" => Some(Scenario { name: "C", hosts: 1_000, vms: 50_000 }),
        "D" => Some(Scenario { name: "D", hosts: 5_000, vms: 250_000 }),
        "E" => Some(Scenario { name: "E", hosts: 10_000, vms: 1_000_000 }),
        "EXACT" => Some(Scenario { name: "EXACT", hosts: 4, vms: 10 }),
        _ => None,
    }
}

pub fn all_scenarios() -> Vec<Scenario> {
    ["A", "B", "C", "D", "E"]
        .iter()
        .filter_map(|s| scenario_by_name(s))
        .collect()
}

pub struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    pub fn new(seed: u64) -> Self {
        Self { state: seed }
    }
    pub fn next(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    pub fn range(&mut self, max: u64) -> u64 {
        if max == 0 {
            0
        } else {
            self.next() % max
        }
    }
}

pub fn generate_hosts(count: u32, seed: u64) -> Vec<AtlasOptHost> {
    let mut rng = SplitMix64::new(seed ^ 0xa5a5_5a5a_1234_5678);
    let mut hosts = Vec::with_capacity(count as usize);
    for i in 0..count {
        let r = rng.range(100);
        let (threads, ram_mb, storage_gb, net_mbps, gpu_count, vram_mb) = if r < 40 {
            (256u32, 2_097_152u64, 16_384u64, 25_000u64, 0u32, 0u64)
        } else if r < 60 {
            (512u32, 4_194_304u64, 32_768u64, 50_000u64, 0u32, 0u64)
        } else {
            (256u32, 2_097_152u64, 16_384u64, 50_000u64, 8u32, 524_288u64)
        };
        let idle = 50.0 + (rng.range(31) as f64);
        let peak = idle + 200.0 + (rng.range(201) as f64);
        hosts.push(AtlasOptHost {
            id: i as u64 + 1,
            physical_cpus: threads / 2,
            threads,
            ram_mb,
            storage_gb,
            net_mbps,
            gpu_count,
            vram_mb,
            numa_nodes: 2,
            failure_domain: i % 32,
            online: 1,
            reserved: 0,
            idle_watts: idle,
            peak_watts: peak,
        });
    }
    hosts
}

pub fn generate_vms(count: u32, seed: u64) -> Vec<OptVmSpec> {
    let mut rng = SplitMix64::new(seed ^ 0x1357_9bdf_2468_ace0);
    let mut vms = Vec::with_capacity(count as usize);
    for i in 0..count {
        let vcpu = match rng.range(100) {
            0..=54 => 1u32,
            55..=84 => 2u32,
            _ => 4u32,
        };
        let ram_mb = (vcpu as u64) * (2048 + rng.range(3073));
        let storage_gb = 20 + rng.range(200);
        let net_mbps = 20 + rng.range(480);
        let overcommit = match rng.range(100) {
            0..=59 => 0u8,
            60..=84 => 1u8,
            _ => 2u8,
        };
        let gpu_roll = rng.range(1000);
        let (gpu, vram_mb) = if gpu_roll < 20 {
            (1u32, 4096 + rng.range(28_673))
        } else {
            (0u32, 0u64)
        };
        let priority = rng.range(4) as u32;
        vms.push(OptVmSpec {
            id: i as u64 + 1,
            tenant: (i % 200) as u32,
            priority,
            vcpu_max: vcpu,
            ram_max_mb: ram_mb,
            storage_gb,
            net_mbps,
            gpu,
            vram_mb,
            overcommit,
            numa_strict: false,
            numa_node: -1,
            affinity: Vec::new(),
            anti: Vec::new(),
            current_host: -1,
            state: 1,
            migration_cost: 0,
        });
    }
    vms
}

pub struct SyntheticInfra {
    pub hosts: Vec<AtlasOptHost>,
    pub vms: Vec<OptVmSpec>,
}

pub fn generate_scenario(sc: Scenario, seed: u64) -> SyntheticInfra {
    if sc.name == "EXACT" {
        return generate_exact_instance(seed);
    }
    SyntheticInfra {
        hosts: generate_hosts(sc.hosts, seed),
        vms: generate_vms(sc.vms, seed),
    }
}

pub fn generate_exact_instance(seed: u64) -> SyntheticInfra {
    let mut rng = SplitMix64::new(seed ^ 0x0bad_f00d_dead_beef);
    let profiles = [
        (16u32, 65_536u64, 2_000u64, 10_000u64, 0u32, 0u64),
        (12u32, 49_152u64, 1_500u64, 8_000u64, 0u32, 0u64),
        (8u32, 32_768u64, 1_000u64, 5_000u64, 1u32, 8_192u64),
        (8u32, 32_768u64, 1_000u64, 5_000u64, 0u32, 0u64),
    ];
    let mut hosts = Vec::new();
    for (i, p) in profiles.iter().enumerate() {
        hosts.push(AtlasOptHost {
            id: i as u64 + 1,
            physical_cpus: p.0 / 2,
            threads: p.0,
            ram_mb: p.1,
            storage_gb: p.2,
            net_mbps: p.3,
            gpu_count: p.4,
            vram_mb: p.5,
            numa_nodes: 2,
            failure_domain: i as u32 % 2,
            online: 1,
            reserved: 0,
            idle_watts: 60.0,
            peak_watts: 300.0,
        });
    }
    let mut vms = Vec::new();
    for i in 0..10u64 {
        let vcpu = 2 + (i % 3) as u32;
        let ram_mb = 4096 * (1 + (rng.range(4)));
        let gpu = if i == 7 { 1u32 } else { 0u32 };
        let vram_mb = if gpu == 1 { 4096 } else { 0 };
        let mut vm = OptVmSpec {
            id: i + 1,
            tenant: (i % 3) as u32,
            priority: (i % 4) as u32,
            vcpu_max: vcpu,
            ram_max_mb: ram_mb,
            storage_gb: 50 + rng.range(100),
            net_mbps: 100 + rng.range(500),
            gpu,
            vram_mb,
            overcommit: if i % 4 == 3 { 2 } else { 0 },
            numa_strict: i == 2,
            numa_node: if i == 2 { 0 } else { -1 },
            affinity: if i == 4 { vec![5] } else { Vec::new() },
            anti: if i == 8 { vec![9] } else { Vec::new() },
            current_host: (i % 4) as i32,
            state: 1,
            migration_cost: 0,
        };
        if i == 5 {
            vm.affinity = vec![4];
        }
        if i == 9 {
            vm.anti = vec![8];
        }
        vms.push(vm);
    }
    SyntheticInfra { hosts, vms }
}

pub fn estimated_infra_bytes(hosts: u32, vms: u32) -> u64 {
    (hosts as u64) * std::mem::size_of::<AtlasOptHost>() as u64
        + (vms as u64) * std::mem::size_of::<OptVmSpec>() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scenario_table_matches_requirements() {
        let a = scenario_by_name("A").unwrap();
        assert_eq!((a.hosts, a.vms), (10, 100));
        let b = scenario_by_name("b").unwrap();
        assert_eq!((b.hosts, b.vms), (100, 5_000));
        let c = scenario_by_name("C").unwrap();
        assert_eq!((c.hosts, c.vms), (1_000, 50_000));
        let d = scenario_by_name("D").unwrap();
        assert_eq!((d.hosts, d.vms), (5_000, 250_000));
        let e = scenario_by_name("E").unwrap();
        assert_eq!((e.hosts, e.vms), (10_000, 1_000_000));
        assert!(scenario_by_name("Z").is_none());
        assert_eq!(all_scenarios().len(), 5);
    }

    #[test]
    fn splitmix_deterministic_and_varies() {
        let mut a = SplitMix64::new(7);
        let mut b = SplitMix64::new(7);
        let mut c = SplitMix64::new(8);
        let x1: Vec<u64> = (0..10).map(|_| a.next()).collect();
        let x2: Vec<u64> = (0..10).map(|_| b.next()).collect();
        let x3: Vec<u64> = (0..10).map(|_| c.next()).collect();
        assert_eq!(x1, x2);
        assert_ne!(x1, x3);
    }

    #[test]
    fn hosts_generation_deterministic_and_valid() {
        let h1 = generate_hosts(20, 42);
        let h2 = generate_hosts(20, 42);
        let h3 = generate_hosts(20, 43);
        assert_eq!(h1, h2);
        assert_ne!(h1, h3);
        assert_eq!(h1.len(), 20);
        for (i, h) in h1.iter().enumerate() {
            assert_eq!(h.id, i as u64 + 1);
            assert!(h.threads > 0 && h.ram_mb > 0 && h.storage_gb > 0 && h.net_mbps > 0);
            assert!(h.peak_watts >= h.idle_watts);
            assert_eq!(h.online, 1);
            assert!(h.numa_nodes >= 1);
            if h.gpu_count > 0 {
                assert!(h.vram_mb > 0);
            }
        }
    }

    #[test]
    fn vms_generation_deterministic_and_valid() {
        let v1 = generate_vms(200, 99);
        let v2 = generate_vms(200, 99);
        let v3 = generate_vms(200, 100);
        assert_eq!(v1.len(), v2.len());
        let sig1: Vec<(u64, u32, u64, u64, u32, u64, u8)> = v1
            .iter()
            .map(|v| (v.id, v.vcpu_max, v.ram_max_mb, v.storage_gb, v.gpu, v.vram_mb, v.overcommit))
            .collect();
        let sig2: Vec<(u64, u32, u64, u64, u32, u64, u8)> = v2
            .iter()
            .map(|v| (v.id, v.vcpu_max, v.ram_max_mb, v.storage_gb, v.gpu, v.vram_mb, v.overcommit))
            .collect();
        assert_eq!(sig1, sig2);
        let sig3: Vec<(u64, u32, u64, u64, u32, u64, u8)> = v3
            .iter()
            .map(|v| (v.id, v.vcpu_max, v.ram_max_mb, v.storage_gb, v.gpu, v.vram_mb, v.overcommit))
            .collect();
        assert_ne!(sig1, sig3);
        for (i, v) in v1.iter().enumerate() {
            assert_eq!(v.id, i as u64 + 1);
            assert!(v.vcpu_max >= 1);
            assert!(v.ram_max_mb >= 2048);
            assert!(v.overcommit <= 2);
            assert_eq!(v.current_host, -1);
            assert!(v.affinity.is_empty() && v.anti.is_empty());
            if v.gpu > 0 {
                assert!(v.vram_mb > 0);
            }
        }
    }

    #[test]
    fn scenario_a_generation_and_capacity_sane() {
        let infra = generate_scenario(scenario_by_name("A").unwrap(), 123);
        assert_eq!(infra.hosts.len(), 10);
        assert_eq!(infra.vms.len(), 100);
        let total_threads: u64 = infra.hosts.iter().map(|h| h.threads as u64).sum();
        let need_cpu: u64 = infra
            .vms
            .iter()
            .map(|v| v.vcpu_max as u64)
            .sum();
        assert!(total_threads > need_cpu);
        let total_gpus: u64 = infra.hosts.iter().map(|h| h.gpu_count as u64).sum();
        let need_gpus: u64 = infra.vms.iter().map(|v| v.gpu as u64).sum();
        assert!(total_gpus >= need_gpus);
    }

    #[test]
    fn exact_instance_is_small_and_constrained() {
        let infra = generate_exact_instance(5);
        assert_eq!(infra.hosts.len(), 4);
        assert_eq!(infra.vms.len(), 10);
        assert!(infra.vms.iter().any(|v| v.gpu > 0));
        assert!(infra.vms.iter().any(|v| v.numa_strict));
        assert!(infra.vms.iter().any(|v| !v.affinity.is_empty()));
        assert!(infra.vms.iter().any(|v| !v.anti.is_empty()));
        assert!(infra.vms.iter().all(|v| v.current_host >= -1 && v.current_host < 4));
        let e1 = generate_exact_instance(5);
        assert_eq!(infra.hosts, e1.hosts);
    }

    #[test]
    fn estimated_bytes_scales_linearly() {
        let small = estimated_infra_bytes(10, 100);
        let big = estimated_infra_bytes(10_000, 1_000_000);
        assert!(big > small);
        assert!(big < 16 * 1024 * 1024 * 1024u64);
    }
}
