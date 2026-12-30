//! Core cluster tests: hosts, VMs, quotas, reservations, affinity, concurrency, migrations.

use crate::helpers::*;
use atlas_core::*;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

#[test]
fn core_add_and_remove_host() {
    let c = mem_cluster();
    let h = c.add_host(&simple_host(1), None).unwrap();
    assert_eq!(h.spec.id, 1);
    assert_eq!(c.stats().hosts, 1);
    c.remove_host(1).unwrap();
    assert_eq!(c.stats().hosts, 0);
}

#[test]
fn core_duplicate_host_is_a_conflict() {
    let c = mem_cluster();
    c.add_host(&simple_host(1), None).unwrap();
    let e = c.add_host(&simple_host(1), None).unwrap_err();
    assert_eq!(e.status(), 409);
    assert_eq!(c.stats().hosts, 1);
}

#[test]
fn core_remove_unknown_host_is_not_found() {
    let c = mem_cluster();
    assert_eq!(c.remove_host(42).unwrap_err().status(), 404);
}

#[test]
fn core_remove_busy_host_is_refused() {
    let c = mem_cluster();
    c.add_host(&simple_host(1), None).unwrap();
    c.create_vm(&vm(1, 1, 4, 4096), None).unwrap();
    let e = c.remove_host(1).unwrap_err();
    assert_eq!(e.status(), 409);
    assert_eq!(c.stats().hosts, 1);
}

#[test]
fn core_create_vm_consumes_resources() {
    let c = mem_cluster();
    c.add_host(&simple_host(1), None).unwrap();
    let v = c.create_vm(&vm(1, 1, 4, 16384), None).unwrap();
    assert_eq!(v.host, Some(1));
    let h = &c.hosts()[0];
    assert_eq!(h.used_cpu, 4);
    assert_eq!(h.used_ram_mb, 16384);
    assert_eq!(h.active_vms, 1);
    assert!(c.validate(false).invariants_ok);
}

#[test]
fn core_create_vm_rounds_ram_to_power_of_two() {
    let c = mem_cluster();
    c.add_host(&simple_host(1), None).unwrap();
    c.create_vm(&vm(1, 1, 3, 3072), None).unwrap(); // 3 vcpu -> 4, 3 GiB -> 4
    let h = &c.hosts()[0];
    assert_eq!(h.used_cpu, 4);
    assert_eq!(h.used_ram_mb, 4096);
}

#[test]
fn core_second_vm_spills_to_the_second_host() {
    let c = mem_cluster();
    c.add_host(&host(1, 8, 16384), None).unwrap();
    c.add_host(&host(2, 8, 16384), None).unwrap();
    let a = c.create_vm(&vm(1, 1, 8, 8192), None).unwrap();
    let b = c.create_vm(&vm(2, 1, 8, 8192), None).unwrap();
    assert_ne!(a.host, b.host);
    assert_eq!(c.stats().vms, 2);
}

#[test]
fn core_capacity_exhaustion_is_reported() {
    let c = mem_cluster();
    c.add_host(&host(1, 4, 1024), None).unwrap();
    c.create_vm(&vm(1, 1, 4, 1024), None).unwrap();
    let e = c.create_vm(&vm(2, 1, 4, 1024), None).unwrap_err();
    assert_eq!(e.status(), 409);
    assert_eq!(e.code(), "capacity_exhausted");
    assert_eq!(c.stats().vms, 1);
}

#[test]
fn core_tenant_quota_is_enforced() {
    let c = mem_cluster();
    c.add_host(&simple_host(1), None).unwrap();
    let mut t = Tenant::unlimited(5, "five".into());
    t.quota_vms = 1;
    c.put_tenant(t).unwrap();
    c.create_vm(&vm(1, 5, 1, 1024), None).unwrap();
    let e = c.create_vm(&vm(2, 5, 1, 1024), None).unwrap_err();
    assert_eq!(e.status(), 403);
    assert_eq!(e.code(), "quota_exceeded");
}

#[test]
fn core_tenant_vcpu_quota_is_enforced() {
    let c = mem_cluster();
    c.add_host(&simple_host(1), None).unwrap();
    let mut t = Tenant::unlimited(6, "six".into());
    t.quota_vcpu = 4;
    c.put_tenant(t).unwrap();
    c.create_vm(&vm(1, 6, 4, 1024), None).unwrap();
    let e = c.create_vm(&vm(2, 6, 4, 1024), None).unwrap_err();
    assert_eq!(e.status(), 403);
}

#[test]
fn core_delete_vm_releases_resources() {
    let c = mem_cluster();
    c.add_host(&simple_host(1), None).unwrap();
    c.create_vm(&vm(1, 1, 4, 16384), None).unwrap();
    c.delete_vm(1).unwrap();
    let h = &c.hosts()[0];
    assert_eq!(h.used_cpu, 0);
    assert_eq!(h.used_ram_mb, 0);
    assert_eq!(h.active_vms, 0);
    assert_eq!(c.stats().vms, 0);
    c.delete_vm(1).unwrap_err();
}

#[test]
fn core_reservation_commit_creates_the_vm() {
    let c = mem_cluster();
    c.add_host(&simple_host(1), None).unwrap();
    let r = c.reserve_vm(&vm(7, 1, 4, 4096), Some(60_000), None).unwrap();
    assert_eq!(c.stats().reservations_pending, 1);
    assert_eq!(c.stats().vms, 0);
    assert!(c.hosts()[0].used_cpu >= 4);
    let v = c.commit_reservation(r.id).unwrap();
    assert_eq!(v.id, 7);
    assert_eq!(c.stats().vms, 1);
    assert_eq!(c.stats().reservations_pending, 0);
    c.commit_reservation(r.id).unwrap_err();
}

#[test]
fn core_reservation_expiry_rolls_back() {
    let c = mem_cluster();
    c.add_host(&simple_host(1), None).unwrap();
    c.reserve_vm(&vm(7, 1, 4, 4096), Some(1), None).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    let n = c.expire_reservations(metrics::now_ms());
    assert_eq!(n, 1);
    assert_eq!(c.stats().reservations_pending, 0);
    assert_eq!(c.hosts()[0].used_cpu, 0);
    assert_eq!(c.stats().vms, 0);
    assert!(c.validate(false).invariants_ok);
}

#[test]
fn core_commit_of_expired_reservation_is_refused() {
    let c = mem_cluster();
    c.add_host(&simple_host(1), None).unwrap();
    let r = c.reserve_vm(&vm(7, 1, 4, 4096), Some(1), None).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    let e = c.commit_reservation(r.id).unwrap_err();
    assert_eq!(e.status(), 409);
}

#[test]
fn core_affinity_group_lands_on_one_host() {
    let c = mem_cluster();
    c.add_host(&simple_host(1), None).unwrap();
    c.add_host(&simple_host(2), None).unwrap();
    let mut a = vm(1, 1, 2, 1024);
    a.affinity_group = 33;
    let mut b = vm(2, 1, 2, 1024);
    b.affinity_group = 33;
    let va = c.create_vm(&a, None).unwrap();
    let vb = c.create_vm(&b, None).unwrap();
    assert_eq!(va.host, vb.host);
    assert!(c.validate(false).invariants_ok);
}

#[test]
fn core_anti_affinity_group_is_split() {
    let c = mem_cluster();
    c.add_host(&host(1, 16, 65536), None).unwrap();
    c.add_host(&host(2, 16, 65536), None).unwrap();
    let mut a = vm(1, 1, 2, 1024);
    a.anti_affinity_group = 44;
    let mut b = vm(2, 1, 2, 1024);
    b.anti_affinity_group = 44;
    let va = c.create_vm(&a, None).unwrap();
    let vb = c.create_vm(&b, None).unwrap();
    assert_ne!(va.host, vb.host);
}

#[test]
fn core_numa_strict_skips_too_small_nodes() {
    let c = mem_cluster();
    let mut h1 = host(1, 64, 65536);
    h1.numa_nodes = 2; // 32 vcpu per node
    let mut h2 = host(2, 64, 65536);
    h2.numa_nodes = 1;
    c.add_host(&h1, None).unwrap();
    c.add_host(&h2, None).unwrap();
    let mut v = vm(1, 1, 40, 16384);
    v.numa_strict = true;
    let info = c.create_vm(&v, None).unwrap();
    assert_eq!(info.host, Some(2));
}

#[test]
fn core_idempotent_create_returns_the_same_response() {
    let c = mem_cluster();
    c.add_host(&simple_host(1), None).unwrap();
    let idem = Idem { key: "k-1", hash: hash_body("{\"cpu\":4}") };
    let a = c.create_vm(&vm(1, 1, 4, 4096), Some(idem)).unwrap();
    assert_eq!(a.id, 1);
    let e = c.create_vm(&vm(1, 1, 4, 4096), Some(idem)).unwrap_err();
    assert_eq!(e.status(), 200);
    assert!(matches!(e, AtlasError::IdempotentReplay(_)));
    assert_eq!(c.stats().vms, 1, "idempotent replay must not duplicate effects");
    assert_eq!(c.hosts()[0].used_cpu, 4, "resources must be reserved once");
}

#[test]
fn core_idempotency_key_reused_with_another_body_conflicts() {
    let c = mem_cluster();
    c.add_host(&simple_host(1), None).unwrap();
    let idem = Idem { key: "k-2", hash: hash_body("{\"cpu\":4}") };
    c.create_vm(&vm(1, 1, 4, 4096), Some(idem)).unwrap();
    let other = Idem { key: "k-2", hash: hash_body("{\"cpu\":8}") };
    let e = c.create_vm(&vm(2, 1, 8, 4096), Some(other)).unwrap_err();
    assert_eq!(e.status(), 409);
    assert_eq!(e.code(), "idempotency_conflict");
    assert_eq!(c.stats().vms, 1);
}

#[test]
fn core_migration_moves_the_vm_and_frees_the_source() {
    let c = mem_cluster();
    c.add_host(&host(1, 16, 65536), None).unwrap();
    c.add_host(&host(2, 16, 65536), None).unwrap();
    let v = c.create_vm(&vm(1, 1, 4, 16384), None).unwrap();
    let from = v.host.unwrap();
    let to = if from == 1 { 2 } else { 1 };
    let m = c.migrate_vm(1, Some(to), None).unwrap();
    assert_eq!(m.phases, vec!["prepare", "reserve", "transfer", "commit", "cleanup"]);
    assert_eq!(c.vms()[0].host, Some(to));
    let used: u64 = c.hosts().iter().map(|h| h.used_cpu).sum();
    assert_eq!(used, 4, "source reservation must be released by cleanup");
    assert!(c.validate(false).invariants_ok);
}

#[test]
fn core_migration_to_the_same_host_is_invalid() {
    let c = mem_cluster();
    c.add_host(&host(1, 16, 65536), None).unwrap();
    c.create_vm(&vm(1, 1, 4, 16384), None).unwrap();
    let e = c.migrate_vm(1, Some(1), None).unwrap_err();
    assert_eq!(e.status(), 400);
}

#[test]
fn core_migration_to_a_full_host_is_refused() {
    let c = mem_cluster();
    c.add_host(&host(1, 16, 65536), None).unwrap();
    c.add_host(&host(2, 4, 1024), None).unwrap();
    c.create_vm(&vm(1, 1, 4, 16384), None).unwrap();
    let from = c.vms()[0].host.unwrap();
    let to = if from == 1 { 2 } else { 1 };
    c.create_vm(&vm(2, 1, 4, 1024), None).unwrap(); // fills the small host
    let e = c.migrate_vm(1, Some(to), None).unwrap_err();
    assert_eq!(e.status(), 409);
    assert_eq!(c.vms().len(), 2);
}

#[test]
fn core_events_are_monotonic() {
    let c = mem_cluster();
    c.add_host(&simple_host(1), None).unwrap();
    c.create_vm(&vm(1, 1, 2, 1024), None).unwrap();
    c.delete_vm(1).unwrap();
    let evs = c.events(0, 100);
    assert!(evs.len() >= 3);
    let mut last = 0;
    for e in &evs {
        assert!(e.seq > last);
        last = e.seq;
    }
    let since = evs[evs.len() - 1].seq;
    assert_eq!(c.events(since, 100).len(), 0);
}

#[test]
fn core_metrics_expose_the_required_fields() {
    let c = mem_cluster();
    c.add_host(&simple_host(1), None).unwrap();
    c.create_vm(&vm(1, 1, 2, 1024), None).unwrap();
    let m = c.metrics_json();
    for key in [
        "ops_total",
        "ops_per_second",
        "latency_us",
        "vms",
        "hosts",
        "fragmentation",
        "utilization",
        "reservations_pending",
        "migrations_active",
        "operations_rejected",
        "failures",
        "recoveries",
    ] {
        assert!(m.get(key).is_some(), "missing metric {key}");
    }
    let lat = m.get("latency_us").unwrap();
    assert!(lat.get("p50").is_some() && lat.get("p95").is_some() && lat.get("p99").is_some());
}

#[test]
fn core_stats_report_utilization() {
    let c = mem_cluster();
    c.add_host(&host(1, 10, 10240), None).unwrap();
    c.create_vm(&vm(1, 1, 4, 4096), None).unwrap();
    let st = c.stats();
    assert!((st.util_cpu - 0.4).abs() < 1e-9);
    assert!(st.util_ram > 0.3 && st.util_ram < 0.5);
    assert!(st.util_storage > 0.0 && st.util_storage < 0.05);
}

#[test]
fn core_concurrent_creates_never_double_book() {
    let c = Arc::new(mem_cluster());
    c.add_host(&host(1, 64, 65536), None).unwrap();
    c.add_host(&host(2, 64, 65536), None).unwrap();
    let ok = Arc::new(AtomicU64::new(0));
    let mut hs = Vec::new();
    for t in 0..16u64 {
        let c2 = c.clone();
        let ok2 = ok.clone();
        hs.push(std::thread::spawn(move || {
            for i in 0..4u64 {
                let id = t * 100 + i + 1;
                if c2.create_vm(&vm(id, 1, 4, 4096), None).is_ok() {
                    ok2.fetch_add(1, Ordering::Relaxed);
                }
            }
        }));
    }
    for h in hs {
        h.join().unwrap();
    }
    let created = ok.load(Ordering::Relaxed);
    // 2 hosts x 64 vcpu = 128 vcpu, each VM needs 4 vcpu -> exactly 32 fit
    assert_eq!(created, 32);
    assert_eq!(c.stats().vms, 32);
    let total_used: u64 = c.hosts().iter().map(|h| h.used_cpu).sum();
    assert_eq!(total_used, 128);
    assert!(c.validate(false).invariants_ok);
}

#[test]
fn core_optimize_returns_a_valid_plan() {
    let c = mem_cluster();
    for i in 0..4 {
        c.add_host(&host(i + 1, 16, 65536), None).unwrap();
    }
    for i in 0..12 {
        c.create_vm(&vm(i + 1, 1, 2, 4096), None).unwrap();
    }
    let r = c.optimize(atlas_bindings::Strategy::Bfd, &weights(), 100).unwrap();
    assert!(r.valid);
    assert_eq!(r.violations, 0);
    assert_eq!(r.metrics.placed_vms, 12);
    assert_eq!(r.assignments.len(), 12);
}

#[test]
fn core_validate_reports_invariants_and_counts() {
    let c = mem_cluster();
    c.add_host(&simple_host(1), None).unwrap();
    c.create_vm(&vm(1, 1, 2, 1024), None).unwrap();
    let rep = c.validate(false);
    assert!(rep.invariants_ok, "{:?}", rep.invariants_error);
    assert_eq!(rep.hosts, 1);
    assert_eq!(rep.vms, 1);
    assert!(rep.blood_ok.is_none());
    assert!(rep.json().get("ok").is_some());
}

#[test]
fn core_migration_while_migrating_is_refused() {
    let c = mem_cluster();
    c.add_host(&host(1, 16, 65536), None).unwrap();
    c.add_host(&host(2, 16, 65536), None).unwrap();
    c.create_vm(&vm(1, 1, 4, 16384), None).unwrap();
    let from = c.vms()[0].host.unwrap();
    let to = if from == 1 { 2 } else { 1 };
    // interrupt after PREPARE: the migration stays open in memory
    let e = c.migrate_vm(1, Some(to), Some(0)).unwrap_err();
    assert_eq!(e.code(), "crash_simulated");
    let e2 = c.migrate_vm(1, Some(to), None).unwrap_err();
    assert_eq!(e2.status(), 409);
}
