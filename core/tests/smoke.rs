//! Vertical slice smoke test: host -> VM -> validate -> release.

use atlas_core::*;

fn host(id: u64) -> HostSpec {
    HostSpec {
        id,
        cpus_phys: 16,
        threads: 16,
        ram_mb: 65536,
        storage_gb: 2000,
        net_mbps: 20000,
        numa_nodes: 2,
        gpus: 1,
        vram_mb: 16384,
        failure_domain: 0,
        power_idle_w: 100,
        power_peak_w: 400,
        state: HostState::Online,
    }
}

fn vm(id: u64, tenant: u32) -> VmSpec {
    VmSpec {
        id,
        tenant,
        priority: 100,
        cpu_min: 4,
        cpu_max: 4,
        ram_min_mb: 16384,
        ram_max_mb: 16384,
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

#[test]
fn vertical_slice() {
    let c = Cluster::new(ClusterOptions::default()).unwrap();
    c.add_host(&host(1), None).unwrap();
    c.add_host(&host(2), None).unwrap();
    let info = c.create_vm(&vm(1, 1), None).unwrap();
    assert!(info.host == Some(1) || info.host == Some(2));
    let st = c.stats();
    assert_eq!(st.vms, 1);
    assert_eq!(st.vms_active, 1);
    let rep = c.validate(false);
    assert!(rep.invariants_ok, "{:?}", rep.invariants_error);
    let h = c.hosts();
    let used: u64 = h.iter().map(|x| x.used_cpu).sum();
    assert_eq!(used, 4);
    c.delete_vm(1).unwrap();
    assert_eq!(c.stats().vms, 0);
    let h = c.hosts();
    let used: u64 = h.iter().map(|x| x.used_cpu).sum();
    assert_eq!(used, 0);
}

#[test]
fn reservation_flow() {
    let c = Cluster::new(ClusterOptions { reservation_ttl_ms: 50, ..Default::default() }).unwrap();
    c.add_host(&host(1), None).unwrap();
    let r = c.reserve_vm(&vm(7, 1), Some(50), None).unwrap();
    assert_eq!(c.stats().reservations_pending, 1);
    let v = c.commit_reservation(r.id).unwrap();
    assert_eq!(v.id, 7);
    assert_eq!(c.stats().vms, 1);

    let r2 = c.reserve_vm(&vm(8, 1), Some(1), None).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    let n = c.expire_reservations(metrics::now_ms());
    assert_eq!(n, 1);
    assert_eq!(c.stats().reservations_pending, 0);
    let _ = r2;
}

#[test]
fn quota_and_affinity() {
    let c = Cluster::new(ClusterOptions::default()).unwrap();
    c.add_host(&host(1), None).unwrap();
    let mut t = Tenant::unlimited(9, "nine".into());
    t.quota_vms = 1;
    c.put_tenant(t).unwrap();
    c.create_vm(&vm(1, 9), None).unwrap();
    let err = c.create_vm(&vm(2, 9), None);
    assert!(err.is_err());
    assert_eq!(err.unwrap_err().status(), 403);
}

#[test]
fn migration_and_wal_recovery() {
    let dir = std::env::temp_dir().join(format!("atlas-smoke-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = ClusterOptions { data_dir: Some(dir.clone()), wal_enabled: true, ..Default::default() };
    {
        let c = Cluster::new(opts.clone()).unwrap();
        c.add_host(&host(1), None).unwrap();
        c.add_host(&host(2), None).unwrap();
        c.create_vm(&vm(1, 1), None).unwrap();
        let m = c.migrate_vm(1, None, None).unwrap();
        assert_eq!(m.phases.len(), 5);
        c.snapshot().unwrap();
        c.create_vm(&vm(2, 1), None).unwrap();
    }
    let (c, rep) = Cluster::recover(opts).unwrap();
    assert!(rep.snapshot_records >= 2);
    assert_eq!(c.stats().vms, 2);
    assert!(c.validate(false).invariants_ok);
    let _ = std::fs::remove_dir_all(&dir);
}
