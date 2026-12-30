use atlas_core::model::*;
use atlas_simulator::*;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let h: u64 = args[1].parse().unwrap();
    let v: u64 = args[2].parse().unwrap();
    let inst = generate(&SimConfig::new(0x51A7E5, h, v));
    let mut cap = [0u64; 6];
    let mut dem = [0u64; 6];
    for hs in &inst.hosts {
        cap[0] += hs.threads as u64;
        cap[1] += hs.ram_mb;
        cap[2] += hs.storage_gb;
        cap[3] += hs.net_mbps;
        cap[4] += hs.gpus as u64;
        cap[5] += hs.vram_mb;
    }
    for vm in &inst.vms {
        dem[0] += next_pow2(vm.cpu_reserve() as u64);
        dem[1] += next_pow2(vm.ram_reserve_gb()) * RAM_UNIT_MB;
        dem[2] += vm.storage_gb;
        dem[3] += vm.net_mbps;
        dem[4] += vm.gpus as u64;
        dem[5] += vm.vram_mb;
    }
    println!("cap {:?}", cap);
    println!("dem {:?}", dem);
    for d in 0..6 {
        println!("dim {} ratio {:.3}", d, dem[d] as f64 / cap[d].max(1) as f64);
    }
    println!(
        "gpu vms {} gpu hosts {} gpuhost threads {}",
        inst.vms.iter().filter(|v| v.gpus > 0).count(),
        inst.hosts.iter().filter(|h| h.gpus > 0).count(),
        inst.hosts.iter().find(|h| h.gpus > 0).map(|h| h.threads).unwrap_or(0)
    );
    let mut gpu_cap = 0u64;
    let mut gpu_dem = 0u64;
    for hs in &inst.hosts {
        gpu_cap += hs.gpus as u64;
    }
    for vm in &inst.vms {
        gpu_dem += vm.gpus as u64;
    }
    println!("gpus cap {} dem {}", gpu_cap, gpu_dem);
    let aff = inst.vms.iter().filter(|v| v.affinity_group != 0).count();
    let anti = inst.vms.iter().filter(|v| v.anti_affinity_group != 0).count();
    let numa = inst.vms.iter().filter(|v| v.numa_strict).count();
    println!("affinity vms {} anti {} numa {}", aff, anti, numa);
    println!(
        "placed {} / {}",
        inst.placement.iter().filter(|x| **x != u64::MAX).count(),
        inst.vms.len()
    );
    let h0 = &inst.hosts[0];
    println!("host0 threads {} ram {} storage {} net {} numa {} gpus {}", h0.threads, h0.ram_mb, h0.storage_gb, h0.net_mbps, h0.numa_nodes, h0.gpus);
}
