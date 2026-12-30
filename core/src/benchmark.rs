use crate::optimizer::{self, AtlasOptMetrics, AtlasOptOptions, OptStrategy};
use crate::simulator;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

#[derive(Debug, Clone)]
pub struct RunConfig {
    pub scenario: String,
    pub mode: String,
    pub strategy: String,
    pub seed: u64,
    pub repeats: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepeatMetrics {
    pub time_ms: f64,
    pub objective: f64,
    pub active_hosts: u32,
    pub placed_vms: u32,
    pub rejected_vms: u32,
    pub migrations: u32,
    pub cpu_utilization: f64,
    pub ram_utilization: f64,
    pub storage_utilization: f64,
    pub net_utilization: f64,
    pub gpu_utilization: f64,
    pub vram_utilization: f64,
    pub waste: f64,
    pub fragmentation: f64,
    pub energy_watts: f64,
    pub migration_cost: f64,
    pub iterations: u64,
    pub states_evaluated: u64,
    pub threads_used: u32,
    pub exact_proven: u32,
    pub exact_hit_limit: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunReport {
    pub scenario: String,
    pub mode: String,
    pub strategy: String,
    pub seed: u64,
    pub hosts: u32,
    pub vms: u32,
    pub repeats: u32,
    pub generation_ms: f64,
    pub baseline_ms: f64,
    pub avg_time_ms: f64,
    pub min_time_ms: f64,
    pub max_time_ms: f64,
    pub peak_rss_mb: f64,
    pub peak_rss_delta_mb: f64,
    pub runs: Vec<RepeatMetrics>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SuiteEntry {
    pub report: RunReport,
    #[serde(default)]
    pub optimality_gap_pct: Option<f64>,
}

fn repeat_metrics(ms: &AtlasOptMetrics, time_ms: f64) -> RepeatMetrics {
    RepeatMetrics {
        time_ms,
        objective: ms.objective,
        active_hosts: ms.active_hosts,
        placed_vms: ms.placed_vms,
        rejected_vms: ms.rejected_vms,
        migrations: ms.migrations,
        cpu_utilization: ms.cpu_utilization,
        ram_utilization: ms.ram_utilization,
        storage_utilization: ms.storage_utilization,
        net_utilization: ms.net_utilization,
        gpu_utilization: ms.gpu_utilization,
        vram_utilization: ms.vram_utilization,
        waste: ms.waste,
        fragmentation: ms.fragmentation,
        energy_watts: ms.energy_watts,
        migration_cost: ms.migration_cost,
        iterations: ms.iterations,
        states_evaluated: ms.states_evaluated,
        threads_used: ms.threads_used,
        exact_proven: ms.exact_proven,
        exact_hit_limit: ms.exact_hit_limit,
    }
}

pub fn read_memory_mb() -> (f64, f64) {
    if let Ok(text) = fs::read_to_string("/proc/self/status") {
        let mut rss = 0.0;
        let mut hwm = 0.0;
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                rss = rest
                    .split_whitespace()
                    .next()
                    .and_then(|x| x.parse::<f64>().ok())
                    .unwrap_or(0.0)
                    / 1024.0;
            } else if let Some(rest) = line.strip_prefix("VmHWM:") {
                hwm = rest
                    .split_whitespace()
                    .next()
                    .and_then(|x| x.parse::<f64>().ok())
                    .unwrap_or(0.0)
                    / 1024.0;
            }
        }
        return (rss, hwm);
    }
    (0.0, 0.0)
}

fn strategy_opts(sc: simulator::Scenario, strategy: OptStrategy, seed: u64) -> AtlasOptOptions {
    let mut o = optimizer::default_options();
    o.seed = seed;
    if strategy == OptStrategy::SimulatedAnnealing {
        o.threads = std::env::var("ATLAS_BENCH_SA_THREADS")
            .ok()
            .and_then(|x| x.parse::<u32>().ok())
            .unwrap_or(4);
        o.sa_restarts = 4;
        let ng = sc.vms as u64;
        let auto = (ng * 2).max(20_000).min(1_000_000);
        o.max_iters = auto as u32;
    } else {
        o.threads = 1;
        o.sa_restarts = 1;
        o.max_iters = 0;
    }
    o
}


fn spread_baseline(
    hosts: &[crate::optimizer::AtlasOptHost],
    vms: &[crate::optimizer::OptVmSpec],
) -> Vec<i32> {
    let nh = hosts.len();
    if nh == 0 {
        return vec![-1; vms.len()];
    }
    let caps: Vec<[f64; 6]> = hosts
        .iter()
        .map(|h| {
            [
                h.threads as f64,
                h.ram_mb as f64,
                h.storage_gb as f64,
                h.net_mbps as f64,
                h.gpu_count as f64,
                h.vram_mb as f64,
            ]
        })
        .collect();
    let mut used = vec![[0.0f64; 6]; nh];
    let mut out = vec![-1i32; vms.len()];
    for (i, v) in vms.iter().enumerate() {
        let cpu_ratio = match v.overcommit {
            2 => 2.0,
            1 => 1.25,
            _ => 1.0,
        };
        let ram_ratio = if v.overcommit == 2 { 1.5 } else { 1.0 };
        let d = [
            v.vcpu_max as f64 / cpu_ratio,
            v.ram_max_mb as f64 / ram_ratio,
            v.storage_gb as f64,
            v.net_mbps as f64,
            v.gpu as f64,
            v.vram_mb as f64,
        ];
        for off in 0..nh {
            let h = (i + off) % nh;
            if hosts[h].online == 0 {
                continue;
            }
            let mut fits = true;
            for r in 0..6 {
                if used[h][r] + d[r] > caps[h][r] + 1e-9 {
                    fits = false;
                    break;
                }
            }
            if v.numa_strict && v.numa_node >= 0 {
                if (v.numa_node as u32) >= hosts[h].numa_nodes.max(1) {
                    fits = false;
                }
            }
            if fits {
                for r in 0..6 {
                    used[h][r] += d[r];
                }
                out[i] = h as i32;
                break;
            }
        }
    }
    out
}

pub fn run_bench(cfg: &RunConfig) -> Result<RunReport, String> {
    let strategy = OptStrategy::from_name(&cfg.strategy.to_lowercase())
        .ok_or_else(|| format!("unknown strategy {}", cfg.strategy))?;
    if cfg.mode != "placement" && cfg.mode != "consolidate" {
        return Err(format!("unknown mode {}", cfg.mode));
    }
    let sc = simulator::scenario_by_name(&cfg.scenario)
        .ok_or_else(|| format!("unknown scenario {}", cfg.scenario))?;
    if strategy == OptStrategy::Exact && sc.name != "EXACT" {
        return Err("exact strategy only allowed on EXACT scenario".into());
    }
    let tgen = Instant::now();
    let infra = simulator::generate_scenario(sc, cfg.seed);
    let generation_ms = tgen.elapsed().as_secs_f64() * 1000.0;
    let hosts = infra.hosts;
    let mut vms = infra.vms;
    if hosts.is_empty() || vms.is_empty() {
        return Err("empty scenario".into());
    }
    let (_rss_gen, hwm_gen) = read_memory_mb();
    let mut baseline_ms = 0.0;
    if cfg.mode == "consolidate" && sc.name != "EXACT" {
        let mut base_vms = Vec::with_capacity(vms.len());
        for v in &vms {
            let mut c = v.clone();
            c.current_host = -1;
            base_vms.push(c);
        }
        let tb = Instant::now();
        let base_assignment = spread_baseline(&hosts, &base_vms);
        baseline_ms = tb.elapsed().as_secs_f64() * 1000.0;
        for (i, v) in vms.iter_mut().enumerate() {
            let a = base_assignment.get(i).copied().unwrap_or(-1);
            v.current_host = a;
            v.migration_cost = 0;
        }
    }
    let repeats = cfg.repeats.max(1);
    let mut runs = Vec::with_capacity(repeats as usize);
    for r in 0..repeats {
        let seed = cfg.seed.wrapping_add(r as u64);
        let opts = strategy_opts(sc, strategy, seed);
        let t0 = Instant::now();
        let out = optimizer::solve(&hosts, &vms, strategy, Some(&opts))
            .map_err(|e| e.to_string())?;
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        runs.push(repeat_metrics(&out.metrics, ms));
    }
    let (_rss_end, hwm_end) = read_memory_mb();
    let avg_time_ms = runs.iter().map(|r| r.time_ms).sum::<f64>() / runs.len() as f64;
    let min_time_ms = runs.iter().map(|r| r.time_ms).fold(f64::INFINITY, f64::min);
    let max_time_ms = runs.iter().map(|r| r.time_ms).fold(0.0f64, f64::max);
    let delta = (hwm_end - hwm_gen.max(0.0)).max(0.0);
    let _ = hwm_gen;
    Ok(RunReport {
        scenario: sc.name.to_string(),
        mode: cfg.mode.clone(),
        strategy: strategy.name().to_string(),
        seed: cfg.seed,
        hosts: sc.hosts,
        vms: sc.vms,
        repeats,
        generation_ms,
        baseline_ms,
        avg_time_ms,
        min_time_ms,
        max_time_ms,
        peak_rss_mb: hwm_end,
        peak_rss_delta_mb: delta,
        runs,
    })
}

fn avg_field<F: Fn(&RepeatMetrics) -> f64>(report: &RunReport, f: F) -> f64 {
    if report.runs.is_empty() {
        return 0.0;
    }
    report.runs.iter().map(f).sum::<f64>() / report.runs.len() as f64
}

pub fn write_suite_files(out_dir: &Path, entries: &[SuiteEntry]) -> Result<(PathBuf, PathBuf), String> {
    fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    let json_path = out_dir.join("benchmarks.json");
    let csv_path = out_dir.join("benchmarks.csv");
    let text = serde_json::to_string_pretty(&json!({
        "generated_at_ms": crate::types::now_ms(),
        "tool_version": env!("CARGO_PKG_VERSION"),
        "entries": entries,
    }))
    .map_err(|e| e.to_string())?;
    fs::write(&json_path, text).map_err(|e| e.to_string())?;
    let mut csv = String::new();
    csv.push_str("scenario,mode,strategy,seed,repeats,hosts,vms,avg_time_ms,min_time_ms,max_time_ms,peak_rss_mb,peak_rss_delta_mb,active_hosts,placed_vms,rejected_vms,migrations,objective,cpu_util,ram_util,storage_util,net_util,gpu_util,vram_util,waste,fragmentation,energy_watts,migration_cost,threads_used,exact_proven,optimality_gap_pct\n");
    for e in entries {
        let r = &e.report;
        let row = format!(
            "{},{},{},{},{},{},{},{:.3},{:.3},{:.3},{:.3},{:.3},{:.3},{:.3},{:.3},{:.3},{:.6},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{},{},{}",
            r.scenario,
            r.mode,
            r.strategy,
            r.seed,
            r.repeats,
            r.hosts,
            r.vms,
            r.avg_time_ms,
            r.min_time_ms,
            r.max_time_ms,
            r.peak_rss_mb,
            r.peak_rss_delta_mb,
            avg_field(r, |x| x.active_hosts as f64),
            avg_field(r, |x| x.placed_vms as f64),
            avg_field(r, |x| x.rejected_vms as f64),
            avg_field(r, |x| x.migrations as f64),
            avg_field(r, |x| x.objective),
            avg_field(r, |x| x.cpu_utilization),
            avg_field(r, |x| x.ram_utilization),
            avg_field(r, |x| x.storage_utilization),
            avg_field(r, |x| x.net_utilization),
            avg_field(r, |x| x.gpu_utilization),
            avg_field(r, |x| x.vram_utilization),
            avg_field(r, |x| x.waste),
            avg_field(r, |x| x.fragmentation),
            avg_field(r, |x| x.energy_watts),
            avg_field(r, |x| x.migration_cost),
            r.runs.first().map(|x| x.threads_used).unwrap_or(0),
            r.runs.first().map(|x| x.exact_proven).unwrap_or(0),
            e.optimality_gap_pct
                .map(|g| format!("{:.4}", g))
                .unwrap_or_default(),
        );
        csv.push_str(&row);
        csv.push('\n');
    }
    fs::write(&csv_path, csv).map_err(|e| e.to_string())?;
    Ok((json_path, csv_path))
}

pub struct SuiteOptions {
    pub out_dir: PathBuf,
    pub seed: u64,
    pub repeats_a_c: u32,
    pub repeats_d_e: u32,
}

impl SuiteOptions {
    pub fn default_for(out_dir: PathBuf, seed: u64) -> Self {
        Self { out_dir, seed, repeats_a_c: 3, repeats_d_e: 2 }
    }
}

fn spawn_run(exe: &Path, cfg: &RunConfig) -> Result<RunReport, String> {
    let out = Command::new(exe)
        .arg("bench-run")
        .arg("--scenario")
        .arg(&cfg.scenario)
        .arg("--mode")
        .arg(&cfg.mode)
        .arg("--strategy")
        .arg(&cfg.strategy)
        .arg("--seed")
        .arg(cfg.seed.to_string())
        .arg("--repeats")
        .arg(cfg.repeats.to_string())
        .output()
        .map_err(|e| format!("spawn bench-run: {}", e))?;
    if !out.status.success() {
        return Err(format!(
            "bench-run failed for {}/{}/{}: {}",
            cfg.scenario,
            cfg.mode,
            cfg.strategy,
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    serde_json::from_str::<RunReport>(text.trim())
        .map_err(|e| format!("parse bench-run output: {} ({})", e, text))
}

pub fn run_suite(opts: &SuiteOptions) -> Result<Vec<SuiteEntry>, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut entries = Vec::new();
    let strategies = ["ffd", "bfd", "weighted", "sa"];
    for sc in simulator::all_scenarios() {
        let repeats = if sc.name == "A" || sc.name == "B" || sc.name == "C" {
            opts.repeats_a_c
        } else {
            opts.repeats_d_e
        };
        for strategy in strategies {
            let cfg = RunConfig {
                scenario: sc.name.to_string(),
                mode: "placement".into(),
                strategy: strategy.into(),
                seed: opts.seed,
                repeats,
            };
            let report = spawn_run(&exe, &cfg)?;
            entries.push(SuiteEntry { report, optimality_gap_pct: None });
        }
        if sc.name == "A" || sc.name == "B" || sc.name == "C" {
            for strategy in strategies {
                let cfg = RunConfig {
                    scenario: sc.name.to_string(),
                    mode: "consolidate".into(),
                    strategy: strategy.into(),
                    seed: opts.seed,
                    repeats,
                };
                let report = spawn_run(&exe, &cfg)?;
                entries.push(SuiteEntry { report, optimality_gap_pct: None });
            }
        }
    }
    let exact_cfg = RunConfig {
        scenario: "EXACT".into(),
        mode: "placement".into(),
        strategy: "exact".into(),
        seed: opts.seed,
        repeats: 1,
    };
    let exact_report = spawn_run(&exe, &exact_cfg)?;
    let exact_obj = exact_report
        .runs
        .first()
        .map(|r| r.objective)
        .unwrap_or(0.0);
    entries.push(SuiteEntry { report: exact_report, optimality_gap_pct: Some(0.0) });
    for strategy in ["ffd", "bfd", "weighted", "sa"] {
        let cfg = RunConfig {
            scenario: "EXACT".into(),
            mode: "placement".into(),
            strategy: strategy.into(),
            seed: opts.seed,
            repeats: 1,
        };
        let report = spawn_run(&exe, &cfg)?;
        let obj = report.runs.first().map(|r| r.objective).unwrap_or(0.0);
        let gap = if exact_obj > 0.0 {
            Some((obj - exact_obj) / exact_obj * 100.0)
        } else {
            None
        };
        entries.push(SuiteEntry { report, optimality_gap_pct: gap });
    }
    write_suite_files(&opts.out_dir, &entries)?;
    Ok(entries)
}

pub fn exact_gap_for(hosts: &[crate::optimizer::AtlasOptHost], vms: &[crate::optimizer::OptVmSpec]) -> Result<f64, String> {
    let ex = optimizer::solve(hosts, vms, OptStrategy::Exact, None).map_err(|e| e.to_string())?;
    let mut o = optimizer::default_options();
    o.seed = 7;
    let ffd = optimizer::solve(hosts, vms, OptStrategy::Ffd, Some(&o)).map_err(|e| e.to_string())?;
    if ex.metrics.objective > 0.0 {
        Ok((ffd.metrics.objective - ex.metrics.objective) / ex.metrics.objective * 100.0)
    } else {
        Ok(0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bench_ffd_scenario_a_metrics_measured() {
        let cfg = RunConfig {
            scenario: "A".into(),
            mode: "placement".into(),
            strategy: "ffd".into(),
            seed: 11,
            repeats: 2,
        };
        let rep = run_bench(&cfg).unwrap();
        assert_eq!(rep.hosts, 10);
        assert_eq!(rep.vms, 100);
        assert_eq!(rep.runs.len(), 2);
        assert_eq!(rep.runs[0].placed_vms, rep.runs[1].placed_vms);
        assert!(rep.avg_time_ms >= 0.0 && rep.max_time_ms >= rep.min_time_ms);
        assert!(rep.peak_rss_mb > 0.0);
        for r in &rep.runs {
            assert!(r.objective > 0.0 && r.active_hosts > 0);
            assert!(r.cpu_utilization > 0.0 && r.cpu_utilization <= 1.0);
            assert!(r.threads_used == 1);
        }
    }

    #[test]
    fn bench_sa_runs_parallel_and_seeded() {
        let mut cfg = RunConfig {
            scenario: "A".into(),
            mode: "placement".into(),
            strategy: "sa".into(),
            seed: 5,
            repeats: 2,
        };
        let rep = run_bench(&cfg).unwrap();
        assert_eq!(rep.runs.len(), 2);
        for r in &rep.runs {
            assert!(r.placed_vms >= 90);
            assert!(r.threads_used >= 1 && r.threads_used <= 12);
            assert!(r.states_evaluated > 0 && r.iterations > 0);
            assert!(r.objective.is_finite());
        }
        cfg.seed = 6;
        let rep2 = run_bench(&cfg).unwrap();
        assert_eq!(rep2.vms, 100);
    }

    #[test]
    fn bench_consolidate_mode_measures_baseline_and_migrations() {
        let cfg = RunConfig {
            scenario: "A".into(),
            mode: "consolidate".into(),
            strategy: "bfd".into(),
            seed: 21,
            repeats: 1,
        };
        let rep = run_bench(&cfg).unwrap();
        assert_eq!(rep.mode, "consolidate");
        assert!(rep.baseline_ms >= 0.0);
        assert!(rep.runs[0].active_hosts > 0);
        assert!(rep.runs[0].placed_vms >= 90);
    }

    #[test]
    fn bench_exact_instance_and_gap() {
        let infra = simulator::generate_exact_instance(33);
        let gap = exact_gap_for(&infra.hosts, &infra.vms).unwrap();
        assert!(gap >= -1e-6);
        assert!(gap < 100.0);
        let cfg = RunConfig {
            scenario: "EXACT".into(),
            mode: "placement".into(),
            strategy: "exact".into(),
            seed: 33,
            repeats: 1,
        };
        let rep = run_bench(&cfg).unwrap();
        let r = &rep.runs[0];
        assert_eq!(r.exact_proven, 1);
        assert!(r.objective > 0.0);
        assert!(r.placed_vms >= 8);
    }

    #[test]
    fn bench_invalid_configs_error() {
        let base = RunConfig {
            scenario: "Z".into(),
            mode: "placement".into(),
            strategy: "ffd".into(),
            seed: 1,
            repeats: 1,
        };
        assert!(run_bench(&base).is_err());
        let mut c = base.clone();
        c.scenario = "A".into();
        c.strategy = "nope".into();
        assert!(run_bench(&c).is_err());
        c.strategy = "exact".into();
        assert!(run_bench(&c).is_err());
        c.strategy = "ffd".into();
        c.mode = "other".into();
        assert!(run_bench(&c).is_err());
    }

    #[test]
    fn bench_memory_reader_positive() {
        let (rss, hwm) = read_memory_mb();
        assert!(rss > 0.0);
        assert!(hwm >= rss);
    }

    #[test]
    fn beneficiary_files_written_and_reloaded() {
        let dir = std::env::temp_dir().join(format!(
            "atlas_bench_{}_{}",
            std::process::id(),
            crate::types::now_ms()
        ));
        let cfg = RunConfig {
            scenario: "A".into(),
            mode: "placement".into(),
            strategy: "ffd".into(),
            seed: 3,
            repeats: 1,
        };
        let rep = run_bench(&cfg).unwrap();
        let entry = SuiteEntry { report: rep, optimality_gap_pct: None };
        let (j, c) = write_suite_files(&dir, &[entry]).unwrap();
        let json_text = fs::read_to_string(&j).unwrap();
        let v: serde_json::Value = serde_json::from_str(&json_text).unwrap();
        assert_eq!(v["entries"].as_array().unwrap().len(), 1);
        let csv_text = fs::read_to_string(&c).unwrap();
        assert!(csv_text.starts_with("scenario,mode,strategy"));
        assert!(csv_text.lines().count() >= 2);
        let _ = fs::remove_dir_all(&dir);
    }

}
