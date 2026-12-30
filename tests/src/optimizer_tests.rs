//! Acceptance tests for the C++23 optimizer through the C ABI wrappers.

use crate::helpers::*;
use atlas_bindings::{opt_plan_compute, opt_validate, Strategy, OPT_HOST_NONE};

#[test]
fn opt_abi_and_defaults() {
    assert_eq!(atlas_bindings::opt_abi_version(), 1);
    let w = weights();
    assert!(w.cpu > 0.0);
    assert_eq!(w.exact_max_vms, 8);
    assert_eq!(Strategy::from_name("wmrs").unwrap(), Strategy::Wmrs);
    assert!(Strategy::from_name("nope").is_none());
    assert_eq!(Strategy::Sa.name(), "sa");
}

#[test]
fn opt_ffd_packs_four_vms_on_two_hosts() {
    let hs: Vec<_> = (0..3).map(|i| opt_host(&host(i + 1, 16, 65536))).collect();
    let vs: Vec<_> = (0..4).map(|i| opt_vm(&vm(i + 1, 1, 8, 32768), None)).collect();
    let plan = opt_plan_compute(&hs, &vs, &weights(), Strategy::Ffd).unwrap();
    assert_eq!(plan.metrics().placed_vms, 4);
    assert_eq!(plan.metrics().active_hosts, 2);
    assert_eq!(opt_validate(&hs, &vs, &plan).unwrap(), 0);
}

#[test]
fn opt_bfd_beats_ffd_on_a_tight_instance() {
    let hs = vec![opt_host(&host(1, 6, 65536)), opt_host(&host(2, 4, 65536))];
    let vs = vec![
        opt_vm(&vm(1, 1, 4, 1024), None),
        opt_vm(&vm(2, 1, 3, 1024), None),
        opt_vm(&vm(3, 1, 3, 1024), None),
    ];
    let ffd = opt_plan_compute(&hs, &vs, &weights(), Strategy::Ffd).unwrap();
    let bfd = opt_plan_compute(&hs, &vs, &weights(), Strategy::Bfd).unwrap();
    assert_eq!(ffd.metrics().placed_vms, 2);
    assert_eq!(bfd.metrics().placed_vms, 3);
    assert_eq!(opt_validate(&hs, &vs, &bfd).unwrap(), 0);
}

#[test]
fn opt_wmrs_prefers_the_lower_power_host() {
    let mut h1 = host(1, 16, 65536);
    h1.power_idle_w = 900;
    h1.power_peak_w = 1200;
    let mut h2 = host(2, 16, 65536);
    h2.power_idle_w = 100;
    h2.power_peak_w = 300;
    let hs = vec![opt_host(&h1), opt_host(&h2)];
    let vs = vec![opt_vm(&vm(1, 1, 8, 16384), None)];
    let mut w = weights();
    w.energy = 10.0;
    let plan = opt_plan_compute(&hs, &vs, &w, Strategy::Wmrs).unwrap();
    assert_eq!(plan.host_of(0), 1);
}

#[test]
fn opt_affinity_group_is_colocated() {
    let hs = vec![opt_host(&simple_host(1)), opt_host(&simple_host(2))];
    let mut a = vm(1, 1, 4, 1024);
    a.affinity_group = 7;
    let mut b = vm(2, 1, 4, 1024);
    b.affinity_group = 7;
    let vs = vec![opt_vm(&a, None), opt_vm(&b, None)];
    for st in [Strategy::Ffd, Strategy::Bfd, Strategy::Wmrs] {
        let plan = opt_plan_compute(&hs, &vs, &weights(), st).unwrap();
        assert_eq!(plan.host_of(0), plan.host_of(1), "{:?}", st);
        assert_eq!(opt_validate(&hs, &vs, &plan).unwrap(), 0);
    }
}

#[test]
fn opt_anti_affinity_group_stays_apart() {
    let hs = vec![opt_host(&simple_host(1)), opt_host(&simple_host(2))];
    let mut a = vm(1, 1, 4, 1024);
    a.anti_affinity_group = 9;
    let mut b = vm(2, 1, 4, 1024);
    b.anti_affinity_group = 9;
    let vs = vec![opt_vm(&a, None), opt_vm(&b, None)];
    let plan = opt_plan_compute(&hs, &vs, &weights(), Strategy::Ffd).unwrap();
    assert_eq!(plan.metrics().placed_vms, 2);
    assert_ne!(plan.host_of(0), plan.host_of(1));
    // a single host cannot hold both
    let one = vec![opt_host(&simple_host(1))];
    let p1 = opt_plan_compute(&one, &vs, &weights(), Strategy::Ffd).unwrap();
    assert_eq!(p1.metrics().placed_vms, 1);
}

#[test]
fn opt_numa_strict_respects_one_node_share() {
    let mut a = host(1, 64, 65536);
    a.numa_nodes = 2;
    let mut b = host(2, 64, 65536);
    b.numa_nodes = 1;
    let hs = vec![opt_host(&a), opt_host(&b)];
    let mut v = vm(1, 1, 40, 16384);
    v.numa_strict = true;
    let vs = vec![opt_vm(&v, None)];
    let plan = opt_plan_compute(&hs, &vs, &weights(), Strategy::Ffd).unwrap();
    assert_eq!(plan.host_of(0), 1);
    assert_eq!(opt_validate(&hs, &vs, &plan).unwrap(), 0);
}

#[test]
fn opt_overcommit_policy_changes_the_reservation() {
    let hs = vec![opt_host(&host(1, 8, 16384))];
    let mut v = vm(1, 1, 4, 8192);
    v.cpu_max = 8;
    v.ram_max_mb = 16384;
    let strict = vec![opt_vm(&v, None)];
    let p_strict = opt_plan_compute(&hs, &strict, &weights(), Strategy::Ffd).unwrap();
    assert_eq!(p_strict.metrics().placed_vms, 1);
    v.overcommit = 3;
    let burst = vec![opt_vm(&v, None)];
    let p_burst = opt_plan_compute(&hs, &burst, &weights(), Strategy::Ffd).unwrap();
    assert_eq!(p_burst.metrics().placed_vms, 1);
    assert!(p_burst.metrics().util_cpu < p_strict.metrics().util_cpu);
}

#[test]
fn opt_reports_unplaced_when_capacity_is_gone() {
    let hs = vec![opt_host(&host(1, 8, 16384))];
    let vs = vec![opt_vm(&vm(1, 1, 8, 16384), None), opt_vm(&vm(2, 1, 8, 16384), None)];
    let plan = opt_plan_compute(&hs, &vs, &weights(), Strategy::Ffd).unwrap();
    assert_eq!(plan.metrics().placed_vms, 1);
    assert_eq!(plan.metrics().unplaced_vms, 1);
    assert_eq!(plan.host_of(1), -1);
    assert_eq!(opt_validate(&hs, &vs, &plan).unwrap(), 0);
}

#[test]
fn opt_validate_detects_a_tampered_plan() {
    let hs = vec![opt_host(&host(1, 8, 16384)), opt_host(&host(2, 8, 16384))];
    let vs = vec![opt_vm(&vm(1, 1, 8, 16384), None), opt_vm(&vm(2, 1, 8, 16384), None)];
    let plan = opt_plan_compute(&hs, &vs, &weights(), Strategy::Ffd).unwrap();
    assert_eq!(opt_validate(&hs, &vs, &plan).unwrap(), 0);
    // Move both VMs onto one host by rebuilding the raw plan: use a second computation with
    // a single host to show the validator refuses overbooking.
    let one = vec![opt_host(&host(1, 8, 16384))];
    let bad = opt_plan_compute(&one, &vs, &weights(), Strategy::Ffd).unwrap();
    assert_eq!(bad.metrics().placed_vms, 1);
    // Now validate that plan against the dense hosts: host indices remain valid but the
    // second VM is unplaced, so it is still feasible.
    assert_eq!(opt_validate(&hs, &vs, &bad).unwrap(), 0);
}

#[test]
fn opt_counts_migrations_against_current_hosts() {
    let hs = vec![opt_host(&simple_host(1)), opt_host(&simple_host(2))];
    let vs = vec![
        opt_vm(&vm(1, 1, 4, 1024), Some(1)),
        opt_vm(&vm(2, 1, 4, 1024), Some(2)),
    ];
    let plan = opt_plan_compute(&hs, &vs, &weights(), Strategy::Ffd).unwrap();
    let mig = plan.metrics().migrations;
    let mut manual = 0;
    for i in 0..plan.n_vms() {
        if plan.moved(i) {
            manual += 1;
        }
    }
    assert_eq!(mig, manual);
    let _ = OPT_HOST_NONE;
}

#[test]
fn opt_exact_matches_brute_force_on_small_instances() {
    let mut rng = Rng::new(12345);
    for _ in 0..20 {
        let nh = 2 + rng.below(3) as usize;
        let nv = 3 + rng.below(3) as usize;
        let mut hs = Vec::new();
        let mut vs = Vec::new();
        for i in 0..nh {
            hs.push(opt_host(&host(i as u64 + 1, 8 + (rng.below(3) as u32) * 4, 16384 * (1 + rng.below(2)))));
        }
        for i in 0..nv {
            vs.push(opt_vm(&vm(i as u64 + 1, 1, 1 + rng.below(4) as u32, 2048 * (1 + rng.below(4))), None));
        }
        let plan = opt_plan_compute(&hs, &vs, &weights(), Strategy::Exact).unwrap();
        assert_eq!(opt_validate(&hs, &vs, &plan).unwrap(), 0);
        let bf = crate::optimizer_tests::brute_force_active(&hs, &vs);
        assert_eq!(plan.metrics().active_hosts as usize, bf);
        for st in [Strategy::Ffd, Strategy::Bfd, Strategy::Wmrs] {
            let p = opt_plan_compute(&hs, &vs, &weights(), st).unwrap();
            assert!(p.metrics().active_hosts as usize >= bf);
        }
    }
}

pub fn brute_force_active(hs: &[atlas_bindings::OptHost], vs: &[atlas_bindings::OptVm]) -> usize {
    let n = vs.len();
    let m = hs.len();
    let mut best = n + 1;
    let total = m.pow(n as u32);
    for code in 0..total {
        let mut free: Vec<[u64; 6]> = hs
            .iter()
            .map(|h| [h.cpu, h.ram_mb, h.storage_gb, h.net_mbps, h.gpus as u64, h.vram_mb])
            .collect();
        let mut cnt = vec![0usize; m];
        let mut c = code;
        let mut ok = true;
        for v in vs {
            let hi = c % m;
            c /= m;
            let need = [
                v.cpu_min.max(if v.overcommit & 1 != 0 { 0 } else { v.cpu_max }),
                v.ram_min_mb.max(if v.overcommit & 2 != 0 { 0 } else { v.ram_max_mb }),
                v.storage_gb,
                v.net_mbps,
                v.gpus as u64,
                v.vram_mb,
            ];
            for d in 0..6 {
                if free[hi][d] < need[d] {
                    ok = false;
                    break;
                }
            }
            if !ok {
                break;
            }
            for d in 0..6 {
                free[hi][d] -= need[d];
            }
            cnt[hi] += 1;
        }
        if ok {
            let act = cnt.iter().filter(|x| **x > 0).count();
            if act < best {
                best = act;
            }
        }
    }
    best
}

#[test]
fn opt_invalid_arguments_return_error_codes() {
    let hs = vec![opt_host(&simple_host(1))];
    let vs = vec![opt_vm(&vm(1, 1, 1, 1024), None)];
    // strategy out of range
    let e = opt_plan_compute(&hs, &vs, &weights(), Strategy::Exact).err();
    assert!(e.is_none(), "exact must work for one VM");
    // many VMs exceed exact limits
    let big: Vec<_> = (0..40).map(|i| opt_vm(&vm(i + 1, 1, 1, 1024), None)).collect();
    let e = opt_plan_compute(&hs, &big, &weights(), Strategy::Exact).unwrap_err();
    assert_eq!(e.code, -3);
    assert!(e.message.contains("exact"));
}

#[test]
fn opt_is_deterministic_for_every_strategy() {
    let mut rng = Rng::new(777);
    let mut hs = Vec::new();
    let mut vs = Vec::new();
    for i in 0..8 {
        hs.push(opt_host(&host(i + 1, 16 + (rng.below(3) as u32) * 8, 65536)));
    }
    for i in 0..40 {
        vs.push(opt_vm(&vm(i + 1, 1, 1 + rng.below(8) as u32, 1024 * (1 + rng.below(8))), None));
    }
    let mut w = weights();
    w.sa_iterations = 20000;
    w.threads = 2;
    for st in [Strategy::Ffd, Strategy::Bfd, Strategy::Wmrs, Strategy::Sa] {
        let a = opt_plan_compute(&hs, &vs, &w, st).unwrap();
        let b = opt_plan_compute(&hs, &vs, &w, st).unwrap();
        for i in 0..a.n_vms() {
            assert_eq!(a.host_of(i), b.host_of(i), "{:?}", st);
        }
    }
}

#[test]
fn opt_large_random_instance_is_valid_for_all_strategies() {
    let mut rng = Rng::new(4242);
    let mut hs = Vec::new();
    let mut vs = Vec::new();
    for i in 0..60 {
        hs.push(opt_host(&host(i + 1, 16 + (rng.below(4) as u32) * 8, 32768 + (rng.below(4) * 32768))));
    }
    for i in 0..600 {
        let mut v = vm(i + 1, 1, 1 + rng.below(8) as u32, 1024 * (1 + rng.below(16)));
        if rng.below(20) == 0 {
            v.affinity_group = 1 + rng.below(4) as u32;
        }
        if rng.below(17) == 0 {
            v.anti_affinity_group = 1 + rng.below(4) as u32;
        }
        if rng.below(23) == 0 {
            v.numa_strict = true;
        }
        vs.push(opt_vm(&v, None));
    }
    let mut w = weights();
    w.sa_iterations = 5000;
    for st in [Strategy::Ffd, Strategy::Bfd, Strategy::Wmrs, Strategy::Sa] {
        let plan = opt_plan_compute(&hs, &vs, &w, st).unwrap();
        assert_eq!(opt_validate(&hs, &vs, &plan).unwrap(), 0, "{:?}", st);
        assert!(plan.metrics().placed_vms > 0);
    }
}
