//! Scenario runner and strategy comparison with real measurements.

use atlas_bindings::{self, OptHost, OptVm, OptWeights, Strategy, OPT_HOST_NONE};
use atlas_simulator::{generate, scenario, Instance, SimConfig};
use std::time::Instant;

#[derive(Clone, Debug)]
pub struct StrategyRun {
    pub strategy: &'static str,
    pub status: &'static str,
    pub error: String,
    pub reps: usize,
    pub median_ms: f64,
    pub min_ms: f64,
    pub max_ms: f64,
    pub peak_rss_mb: f64,
    pub active_hosts: u64,
    pub placed_vms: u64,
    pub unplaced_vms: u64,
    pub migrations: u64,
    pub objective: f64,
    pub waste: f64,
    pub fragmentation: f64,
    pub energy_kw: f64,
    pub util_cpu: f64,
    pub util_ram: f64,
    pub util_storage: f64,
    pub util_net: f64,
    pub util_gpu: f64,
    pub util_vram: f64,
    pub valid: bool,
    pub violations: usize,
}

#[derive(Clone, Debug)]
pub struct ScenarioReport {
    pub name: String,
    pub seed: u64,
    pub hosts: u64,
    pub vms: u64,
    pub current_placed: u64,
    pub gen_ms: f64,
    pub convert_ms: f64,
    pub runs: Vec<StrategyRun>,
}

pub fn peak_rss_bytes() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmHWM:") {
            let kb: u64 = rest.trim().split_whitespace().next().and_then(|s| s.parse().ok()).unwrap_or(0);
            return kb * 1024;
        }
    }
    0
}

pub fn rss_bytes() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kb: u64 = rest.trim().split_whitespace().next().and_then(|s| s.parse().ok()).unwrap_or(0);
            return kb * 1024;
        }
    }
    0
}

pub fn to_opt(inst: &Instance) -> (Vec<OptHost>, Vec<OptVm>) {
    let hosts: Vec<OptHost> = inst
        .hosts
        .iter()
        .map(|h| OptHost {
            id: h.id,
            cpu: h.threads as u64,
            ram_mb: h.ram_mb,
            storage_gb: h.storage_gb,
            net_mbps: h.net_mbps,
            vram_mb: h.vram_mb,
            gpus: h.gpus as u32,
            numa_nodes: h.numa_nodes.max(1) as u32,
            failure_domain: h.failure_domain,
            online: if h.state.schedulable() { 1 } else { 0 },
            power_idle_w: h.power_idle_w,
            power_peak_w: h.power_peak_w,
            cpus_phys: h.cpus_phys,
            pad: 0,
        })
        .collect();
    let vms: Vec<OptVm> = inst
        .vms
        .iter()
        .enumerate()
        .map(|(i, v)| OptVm {
            id: v.id,
            cpu_min: v.cpu_min as u64,
            cpu_max: v.cpu_max as u64,
            ram_min_mb: v.ram_min_mb,
            ram_max_mb: v.ram_max_mb,
            storage_gb: v.storage_gb,
            net_mbps: v.net_mbps,
            vram_mb: v.vram_mb,
            current_host: match inst.placement[i] {
                u64::MAX => OPT_HOST_NONE,
                h => h,
            },
            gpus: v.gpus as u32,
            tenant: v.tenant,
            priority: v.priority as u32,
            overcommit: v.overcommit as u32,
            numa_strict: if v.numa_strict { 1 } else { 0 },
            affinity_group: v.affinity_group,
            anti_affinity_group: v.anti_affinity_group,
            pad: 0,
        })
        .collect();
    (hosts, vms)
}

pub fn run_strategy(
    hosts: &[OptHost],
    vms: &[OptVm],
    w: &OptWeights,
    st: Strategy,
    reps: usize,
) -> StrategyRun {
    let mut run = StrategyRun {
        strategy: st.name(),
        status: "ok",
        error: String::new(),
        reps,
        median_ms: 0.0,
        min_ms: 0.0,
        max_ms: 0.0,
        peak_rss_mb: 0.0,
        active_hosts: 0,
        placed_vms: 0,
        unplaced_vms: 0,
        migrations: 0,
        objective: 0.0,
        waste: 0.0,
        fragmentation: 0.0,
        energy_kw: 0.0,
        util_cpu: 0.0,
        util_ram: 0.0,
        util_storage: 0.0,
        util_net: 0.0,
        util_gpu: 0.0,
        util_vram: 0.0,
        valid: false,
        violations: 0,
    };
    if st == Strategy::Exact
        && (vms.len() as u32 > w.exact_max_vms || hosts.len() as u32 > w.exact_max_hosts)
    {
        run.status = "skipped";
        run.error = format!(
            "instance exceeds exact limits (vms {} > {}, hosts {} > {})",
            vms.len(),
            w.exact_max_vms,
            hosts.len(),
            w.exact_max_hosts
        );
        return run;
    }
    let mut times = Vec::with_capacity(reps);
    for _ in 0..reps {
        let t0 = Instant::now();
        match atlas_bindings::opt_plan_compute(hosts, vms, w, st) {
            Ok(plan) => {
                let dt = t0.elapsed().as_secs_f64() * 1000.0;
                times.push(dt);
                if let Ok(v) = atlas_bindings::opt_validate(hosts, vms, &plan) {
                    run.violations = run.violations.max(v);
                } else {
                    run.violations = usize::MAX;
                }
                let m = plan.metrics();
                run.active_hosts = m.active_hosts;
                run.placed_vms = m.placed_vms;
                run.unplaced_vms = m.unplaced_vms;
                run.migrations = m.migrations;
                run.objective = m.objective;
                run.waste = m.waste;
                run.fragmentation = m.fragmentation;
                run.energy_kw = m.energy_kw;
                run.util_cpu = m.util_cpu;
                run.util_ram = m.util_ram;
                run.util_storage = m.util_storage;
                run.util_net = m.util_net;
                run.util_gpu = m.util_gpu;
                run.util_vram = m.util_vram;
                run.peak_rss_mb = peak_rss_bytes() as f64 / (1024.0 * 1024.0);
            }
            Err(e) => {
                run.status = "error";
                run.error = format!("{} ({})", e.message, e.code);
                return run;
            }
        }
    }
    run.valid = run.violations == 0;
    times.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    run.min_ms = times.first().copied().unwrap_or(0.0);
    run.max_ms = times.last().copied().unwrap_or(0.0);
    run.median_ms = times[times.len() / 2];
    run
}

pub fn run_scenario_full(
    name: &str,
    seed: u64,
    strategies: &[Strategy],
    reps: usize,
    sa_iters: u64,
    threads: u32,
) -> ScenarioReport {
    let (h, v) = scenario(name).unwrap_or((10, 100));
    let cfg = SimConfig {
        tenant_count: 16,
        ..SimConfig::new(seed, h, v)
    };
    let t0 = Instant::now();
    let inst = generate(&cfg);
    let gen_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let t1 = Instant::now();
    let (hosts, vms) = to_opt(&inst);
    let convert_ms = t1.elapsed().as_secs_f64() * 1000.0;
    let current_placed = inst.placement.iter().filter(|h| **h != u64::MAX).count() as u64;

    let mut w = OptWeights::default();
    w.seed = seed;
    w.threads = threads.max(1);
    w.sa_iterations = if sa_iters > 0 {
        sa_iters
    } else {
        (v * 2).clamp(50_000, 2_000_000)
    };
    let mut runs = Vec::new();
    for st in strategies {
        runs.push(run_strategy(&hosts, &vms, &w, *st, reps));
    }
    ScenarioReport {
        name: name.to_string(),
        seed,
        hosts: h,
        vms: v,
        current_placed,
        gen_ms,
        convert_ms,
        runs,
    }
}

pub fn markdown_header() -> String {
    String::from(
        "| Strategy | Status | Median ms | Min ms | Max ms | Peak RSS MB | Active hosts | Placed | Unplaced | Migrations | Objective | Waste | Fragmentation | Energy kW | Util CPU | Util RAM | Util Storage | Util Net | Valid |\n\
         |---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|\n",
    )
}

pub fn markdown_into(out: &mut String, reports: &[ScenarioReport]) {
    out.push_str("# ATLAS benchmark results (measured)\n\n");
    out.push_str("All numbers below are measured on this machine by `atlas-benchmarks`; no values are extrapolated.\n\n");
    for r in reports {
        out.push_str(&format!(
            "## Scenario {} — {} hosts, {} VMs (seed {}, {} VMs currently placed)\n\n",
            r.name, r.hosts, r.vms, r.seed, r.current_placed
        ));
        out.push_str(&format!(
            "Generation: {:.1} ms; conversion to the C ABI layout: {:.1} ms.\n\n",
            r.gen_ms, r.convert_ms
        ));
        out.push_str(&markdown_header());
        for s in &r.runs {
            if s.status != "ok" {
                out.push_str(&format!(
                    "| {} | {} | - | - | - | - | - | - | - | - | - | - | - | - | - | - | - | - | {}: {} |\n",
                    s.strategy, s.status, s.status, s.error
                ));
                continue;
            }
            out.push_str(&format!(
                "| {} | {} | {:.1} | {:.1} | {:.1} | {:.1} | {} | {} | {} | {} | {:.4} | {:.4} | {:.4} | {:.1} | {:.3} | {:.3} | {:.3} | {:.3} | {} |\n",
                s.strategy,
                s.status,
                s.median_ms,
                s.min_ms,
                s.max_ms,
                s.peak_rss_mb,
                s.active_hosts,
                s.placed_vms,
                s.unplaced_vms,
                s.migrations,
                s.objective,
                s.waste,
                s.fragmentation,
                s.energy_kw,
                s.util_cpu,
                s.util_ram,
                s.util_storage,
                s.util_net,
                if s.valid { "yes" } else { "NO" }
            ));
        }
        out.push('\n');
    }
}
