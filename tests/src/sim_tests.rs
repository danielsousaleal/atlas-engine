//! Simulator and benchmark sanity tests (small scenarios only; full runs live in `make benchmark`).

use crate::helpers::*;
use atlas_bindings::{self, Strategy};
use atlas_simulator::*;

#[test]
fn sim_scenario_table_matches_the_spec() {
    assert_eq!(scenario("A"), Some((10, 100)));
    assert_eq!(scenario("B"), Some((100, 5_000)));
    assert_eq!(scenario("C"), Some((1_000, 50_000)));
    assert_eq!(scenario("D"), Some((5_000, 250_000)));
    assert_eq!(scenario("E"), Some((10_000, 1_000_000)));
    assert_eq!(scenario("Z"), None);
    assert_eq!(scenario_names().len(), 5);
}

#[test]
fn sim_generation_is_deterministic() {
    let a = generate(&SimConfig::new(0x51A7E5, 20, 500));
    let b = generate(&SimConfig::new(0x51A7E5, 20, 500));
    assert_eq!(a.hosts.len(), b.hosts.len());
    assert_eq!(a.vms.len(), b.vms.len());
    for (x, y) in a.hosts.iter().zip(b.hosts.iter()) {
        assert_eq!(x.id, y.id);
        assert_eq!(x.threads, y.threads);
        assert_eq!(x.ram_mb, y.ram_mb);
    }
    for (x, y) in a.vms.iter().zip(b.vms.iter()) {
        assert_eq!(x.id, y.id);
        assert_eq!(x.cpu_max, y.cpu_max);
        assert_eq!(x.ram_max_mb, y.ram_max_mb);
    }
    assert_eq!(a.placement, b.placement);
}

#[test]
fn sim_different_seeds_differ() {
    let a = generate(&SimConfig::new(1, 20, 500));
    let b = generate(&SimConfig::new(2, 20, 500));
    assert_ne!(a.vms.iter().map(|v| v.cpu_max).collect::<Vec<_>>(), b.vms.iter().map(|v| v.cpu_max).collect::<Vec<_>>());
}

#[test]
fn sim_profiles_scale_with_density() {
    let low = profiles_for(10.0);
    let high = profiles_for(200.0);
    assert_eq!(low.len(), high.len());
    assert!(high[0].threads > low[0].threads);
    assert!(high[0].ram_mb > low[0].ram_mb);
    assert_eq!(default_profiles().len(), 3);
}

#[test]
fn sim_instance_is_mostly_placeable_and_respects_capacity() {
    let inst = generate(&SimConfig::new(0x51A7E5, 10, 100));
    assert_eq!(inst.hosts.len(), 10);
    assert_eq!(inst.vms.len(), 100);
    let placed = inst.placement.iter().filter(|p| **p != u64::MAX).count();
    assert!(placed > 80, "first-fit placement {placed}/100 too low");
    // check no host is over capacity
    let mut used: std::collections::HashMap<u64, (u64, u64)> = std::collections::HashMap::new();
    for (i, v) in inst.vms.iter().enumerate() {
        let h = inst.placement[i];
        if h == u64::MAX {
            continue;
        }
        let e = used.entry(h).or_insert((0, 0));
        e.0 += atlas_core::model::next_pow2(v.cpu_reserve() as u64);
        e.1 += atlas_core::model::next_pow2(v.ram_reserve_gb()) * atlas_core::model::RAM_UNIT_MB;
    }
    for h in &inst.hosts {
        if let Some((cpu, ram)) = used.get(&h.id) {
            assert!(*cpu <= h.threads as u64, "host {} cpu {cpu} > {}", h.id, h.threads);
            assert!(*ram <= h.ram_mb, "host {} ram {ram} > {}", h.id, h.ram_mb);
        }
    }
}

#[test]
fn sim_every_strategy_produces_a_valid_plan_on_scenario_a() {
    let inst = generate(&SimConfig::new(0x51A7E5, 10, 100));
    let (hosts, vms) = atlas_benchmarks::to_opt(&inst);
    let mut w = weights();
    w.sa_iterations = 20000;
    w.seed = 7;
    for st in [Strategy::Ffd, Strategy::Bfd, Strategy::Wmrs, Strategy::Sa] {
        let run = atlas_benchmarks::run_strategy(&hosts, &vms, &w, st, 1);
        assert_eq!(run.status, "ok", "{:?}: {}", st, run.error);
        assert!(run.valid, "{:?} produced {} violations", st, run.violations);
        assert!(run.placed_vms >= 80, "{:?} placed {}", st, run.placed_vms);
        assert_eq!(run.placed_vms + run.unplaced_vms, vms.len() as u64);
        assert!(run.objective > 0.0 && run.objective < 1000.0);
        assert!(run.median_ms >= 0.0);
    }
}

#[test]
fn sim_exact_reports_limits_instead_of_hanging() {
    let inst = generate(&SimConfig::new(0x51A7E5, 10, 100));
    let (hosts, vms) = atlas_benchmarks::to_opt(&inst);
    let run = atlas_benchmarks::run_strategy(&hosts, &vms, &weights(), Strategy::Exact, 1);
    assert_eq!(run.status, "skipped");
    assert!(run.error.contains("exact limits"), "{}", run.error);
}

#[test]
fn sim_sa_respects_the_migration_budget_of_the_current_placement() {
    let inst = generate(&SimConfig::new(99, 10, 100));
    let (hosts, vms) = atlas_benchmarks::to_opt(&inst);
    let mut w = weights();
    w.sa_iterations = 5000;
    let sa = atlas_benchmarks::run_strategy(&hosts, &vms, &w, Strategy::Sa, 1);
    assert!(sa.valid);
    assert!(sa.migrations <= sa.placed_vms);
}

#[test]
fn sim_peak_rss_reads_proc_status() {
    let bytes = atlas_benchmarks::peak_rss_bytes();
    assert!(bytes > 1_000_000, "peak rss {bytes}");
    assert!(atlas_benchmarks::rss_bytes() > 1_000_000);
    assert!(atlas_benchmarks::markdown_header().contains("Strategy"));
}
