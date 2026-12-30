//! Integration between the Rust core and the persistent Blood policy process.

use atlas_core::*;
use std::path::PathBuf;

fn policy_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("policy/build/atlas-policy")
}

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
fn blood_audit_accepts_the_rust_state() {
    if !policy_bin().exists() {
        eprintln!("policy binary missing; run make build first");
        return;
    }
    let opts = ClusterOptions { policy_bin: Some(policy_bin()), ..Default::default() };
    let c = Cluster::new(opts).unwrap();
    c.add_host(&host(1), None).unwrap();
    c.add_host(&host(2), None).unwrap();
    c.create_vm(&vm(1, 1), None).unwrap();
    c.create_vm(&vm(2, 1), None).unwrap();
    let rep = c.validate(true);
    assert!(rep.invariants_ok, "{:?}", rep.invariants_error);
    assert_eq!(rep.blood_ok, Some(true), "violations: {:?} err: {:?}", rep.blood_violations, rep.blood_error);
    assert!(rep.blood_digest.is_some());
    let chk = rep.blood_checked.unwrap();
    assert_eq!(chk.u64_or("hosts", 0), 2);
    assert_eq!(chk.u64_or("vms", 0), 2);
    let audit = c.policy_audit().unwrap();
    assert!(audit.bool_or("ok", false));
}

#[test]
fn blood_admission_matches_core_limits() {
    if !policy_bin().exists() {
        return;
    }
    let opts = ClusterOptions { policy_bin: Some(policy_bin()), ..Default::default() };
    let c = Cluster::new(opts).unwrap();
    c.add_host(&host(1), None).unwrap();
    let ok = c.policy_admit(&vm(1, 1), 1).unwrap();
    assert!(ok.bool_or("ok", false), "{ok}");
    let mut big = vm(2, 1);
    big.cpu_min = 64;
    big.cpu_max = 64;
    let bad = c.policy_admit(&big, 1).unwrap();
    assert!(!bad.bool_or("ok", true));
    let viols = bad.get("violations").and_then(|v| v.as_arr()).map(|a| a.len()).unwrap_or(0);
    assert!(viols >= 1);
}

#[test]
fn missing_policy_binary_fails_closed() {
    let opts = ClusterOptions {
        policy_bin: Some(PathBuf::from("/nonexistent/atlas-policy")),
        ..Default::default()
    };
    let c = Cluster::new(opts).unwrap();
    c.add_host(&host(1), None).unwrap();
    let rep = c.validate(true);
    assert!(rep.invariants_ok);
    assert_eq!(rep.blood_ok, Some(false));
    assert!(rep.blood_error.is_some());
    assert!(c.policy_audit().is_err());
}
