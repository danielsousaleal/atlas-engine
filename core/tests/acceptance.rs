use atlas_core::allocator::PageAllocator;
use atlas_core::cluster::{Cluster, ClusterConfig, ClusterError};
use atlas_core::optimizer::{self, AtlasOptHost, OptStrategy, OptVmSpec};
use atlas_core::policy::{find_policy_bin, PolicyClient};
use atlas_core::simulator::SplitMix64;
use atlas_core::types::*;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn tdir(tag: &str) -> PathBuf {
    let n = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let p = std::env::temp_dir().join(format!(
        "atlas_accept_{}_{}_{}",
        tag,
        std::process::id(),
        n
    ));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

fn mk_host(threads: u32, ram_mb: u64) -> Host {
    let mut h = Host::default();
    h.threads = threads;
    h.ram_mb = ram_mb;
    h.storage_gb = 10_000;
    h.net_mbps = 100_000;
    h
}

fn mk_vm(tenant: &str, vcpu: u32, ram_mb: u64) -> Vm {
    let mut v = Vm::default();
    v.tenant = tenant.into();
    v.resources.vcpu_max = vcpu;
    v.resources.vcpu_min = vcpu;
    v.resources.ram_max_mb = ram_mb;
    v.resources.ram_min_mb = ram_mb;
    v
}

fn no_policy_cfg(dir: PathBuf) -> ClusterConfig {
    let mut c = ClusterConfig::new(dir);
    c.use_policy = false;
    c.expiry_tick_ms = 15;
    c
}

fn policy_cfg(dir: PathBuf) -> ClusterConfig {
    let mut c = ClusterConfig::new(dir);
    c.use_policy = true;
    c.policy_bin = Some(find_policy_bin().expect("policy binary must be built"));
    c.expiry_tick_ms = 15;
    c
}

fn atlas_bin() -> &'static str {
    env!("CARGO_BIN_EXE_atlas")
}

fn run_cli(args: &[&str]) -> (bool, i32, String, String) {
    let out = Command::new(atlas_bin()).args(args).output().expect("run atlas cli");
    (
        out.status.success(),
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

fn recover_via_cli(dir: &PathBuf) -> Value {
    let (ok, code, stdout, stderr) = run_cli(&["recover", "--data-dir", dir.to_str().unwrap()]);
    assert!(ok, "recover failed code={} stderr={}", code, stderr);
    serde_json::from_str::<Value>(&stdout).expect("recover JSON")
}

fn crash_and_recover(phase: &str, tag: &str) -> Value {
    let dir = tdir(tag);
    let (success, code, _out, err) = run_cli(&[
        "scenario-crash",
        "--data-dir",
        dir.to_str().unwrap(),
        "--phase",
        phase,
    ]);
    assert!(!success, "crash phase {} unexpectedly succeeded", phase);
    assert_ne!(code, 3, "crash phase {} did not trigger crash: {}", phase, err);
    recover_via_cli(&dir)
}

fn http_call(addr: &str, method: &str, path: &str, body: Option<&str>) -> (u16, Value) {
    let mut s = TcpStream::connect(addr).expect("connect api");
    let payload = body.unwrap_or("");
    let req = format!(
        "{} {} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        method,
        path,
        payload.len(),
        payload
    );
    s.write_all(req.as_bytes()).unwrap();
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).unwrap();
    let text = String::from_utf8_lossy(&raw);
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|x| x.parse::<u16>().ok())
        .unwrap_or(0);
    let body_text = text.split("\r\n\r\n").nth(1).unwrap_or("{}");
    let val: Value = serde_json::from_str(body_text).unwrap_or(Value::Null);
    (status, val)
}

#[test]
fn acceptance_http_server_abrupt_kill_and_recovery() {
    let dir = tdir("http_serve_crash");
    let mut child = Command::new(atlas_bin())
        .args([
            "serve",
            "--data-dir",
            dir.to_str().unwrap(),
            "--addr",
            "127.0.0.1:0",
            "--no-policy",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn serve");
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    reader.read_line(&mut line).expect("server announce");
    let announce: Value = serde_json::from_str(line.trim()).expect("announce JSON");
    assert_eq!(announce["status"], "listening");
    let addr = announce["addr"].as_str().unwrap().to_string();
    assert!(addr.starts_with("127.0.0.1:"));

    let (st_h, v_h) = http_call(
        &addr,
        "POST",
        "/hosts",
        Some(r#"{"threads":8,"ram_mb":32768,"storage_gb":2000,"net_mbps":10000}"#),
    );
    assert_eq!(st_h, 201, "{}", v_h);
    let (st_v, v_v) = http_call(
        &addr,
        "POST",
        "/vms",
        Some(r#"{"tenant":"t1","vcpu":4,"ram_mb":8192}"#),
    );
    assert_eq!(st_v, 201, "{}", v_v);
    let (st_health, _) = http_call(&addr, "GET", "/health", None);
    assert_eq!(st_health, 200);

    child.kill().expect("SIGKILL server");
    let _ = child.wait();

    let rec = recover_via_cli(&dir);
    assert_eq!(rec["vms"], 1);
    assert_eq!(rec["hosts"], 1);
    assert_eq!(rec["vms_detail"][0]["host_id"], 1);
    assert_eq!(rec["valid"]["ok"], true);
}

#[test]
fn acceptance_crash_phase_prepare_recovery() {
    let rec = crash_and_recover("prepare", "crash_prepare");
    assert!(rec["recovery"]["rolled_back_migrations"].as_u64().unwrap() >= 1);
    assert_eq!(rec["vms"], 1);
    assert_eq!(rec["vms_detail"][0]["host_id"], 1);
    assert_eq!(rec["vms_detail"][0]["state"], "running");
    assert_eq!(rec["valid"]["ok"], true);
}

#[test]
fn acceptance_crash_phase_reserve_recovery() {
    let rec = crash_and_recover("reserve", "crash_reserve");
    assert!(rec["recovery"]["rolled_back_migrations"].as_u64().unwrap() >= 1);
    assert_eq!(rec["vms"], 1);
    assert_eq!(rec["vms_detail"][0]["host_id"], 1);
    assert_eq!(rec["reservations"], 0);
    assert_eq!(rec["valid"]["ok"], true);
}

#[test]
fn acceptance_crash_phase_transfer_recovery() {
    let rec = crash_and_recover("transfer", "crash_transfer");
    assert!(rec["recovery"]["rolled_back_migrations"].as_u64().unwrap() >= 1);
    assert_eq!(rec["vms"], 1);
    assert_eq!(rec["vms_detail"][0]["host_id"], 1);
    assert_eq!(rec["valid"]["ok"], true);
}

#[test]
fn acceptance_crash_phase_commit_recovery() {
    let rec = crash_and_recover("commit", "crash_commit");
    assert!(rec["recovery"]["cleanup_rolled_forward"].as_u64().unwrap() >= 1);
    assert_eq!(rec["vms"], 1);
    assert_eq!(rec["vms_detail"][0]["host_id"], 2);
    assert_eq!(rec["vms_detail"][0]["state"], "running");
    assert_eq!(rec["valid"]["ok"], true);
}

#[test]
fn acceptance_crash_phase_cleanup_recovery() {
    let rec = crash_and_recover("cleanup", "crash_cleanup");
    assert!(rec["recovery"]["cleanup_rolled_forward"].as_u64().unwrap() >= 1);
    assert_eq!(rec["vms"], 1);
    assert_eq!(rec["vms_detail"][0]["host_id"], 2);
    assert_eq!(rec["valid"]["ok"], true);
}

#[test]
fn acceptance_property_quota_never_exceeded_random_ops() {
    let c = Cluster::open(no_policy_cfg(tdir("prop_quota"))).unwrap();
    c.add_host(mk_host(1024, 1_048_576)).unwrap();
    c.set_quota(Quota {
        tenant: "tq".into(),
        max_vms: 3,
        max_vcpu: 16,
        max_ram_mb: 131_072,
        max_storage_gb: 100_000,
        max_gpu: 10,
    })
    .unwrap();
    let mut rng = SplitMix64::new(0xfeed_beef);
    let mut active: Vec<u64> = Vec::new();
    for step in 0..200 {
        if rng.range(100) < 65 || active.is_empty() {
            let vcpu = 1 + rng.range(6) as u32;
            let ram = (vcpu as u64) * 4096;
            let res = c.create_vm(mk_vm("tq", vcpu, ram), None);
            if let Ok(out) = res {
                active.push(out.vm.id);
            }
        } else {
            let idx = rng.range(active.len() as u64) as usize;
            let id = active.swap_remove(idx);
            c.delete_vm(id, None).unwrap();
        }
        let vms = c.list_vms();
        let tq: Vec<&Vm> = vms.iter().filter(|v| v.tenant == "tq").collect();
        assert!(tq.len() <= 3, "step {} vms {} > 3", step, tq.len());
        let vcpu_sum: u64 = tq.iter().map(|v| v.resources.vcpu_max as u64).sum();
        let ram_sum: u64 = tq.iter().map(|v| v.resources.ram_max_mb).sum();
        assert!(vcpu_sum <= 16, "step {} vcpu {}", step, vcpu_sum);
        assert!(ram_sum <= 131_072, "step {} ram {}", step, ram_sum);
        if step % 10 == 0 {
            let v = c.validate_cluster().unwrap();
            assert!(v.ok, "step {} invalid {:?}", step, v.reasons);
        }
    }
    let v = c.validate_cluster().unwrap();
    assert!(v.ok);
    c.shutdown();
}

#[test]
fn acceptance_property_idempotency_random_requests() {
    let c = Cluster::open(no_policy_cfg(tdir("prop_idem"))).unwrap();
    c.add_host(mk_host(64, 524_288)).unwrap();
    let mut rng = SplitMix64::new(0x1234_5678);
    for i in 0..60u64 {
        let vcpu = 1 + rng.range(8) as u32;
        let ram = (vcpu as u64) * 2048;
        let mut vm = mk_vm(&format!("t{}", i % 5), vcpu, ram);
        vm.id = 0;
        let key = format!("k-{}", i % 17);
        let first = c.create_vm(vm.clone(), Some(&key));
        let second = c.create_vm(vm.clone(), Some(&key));
        match (first, second) {
            (Ok(a), Ok(b)) => {
                assert_eq!(a.vm.id, b.vm.id);
                assert!(a.created);
                assert!(!b.created && b.replayed);
            }
            (Err(_), Err(_)) => {}
            (a, b) => panic!("inconsistent idempotency outcomes {:?} {:?}", a.is_ok(), b.is_ok()),
        }
        let before = c.list_vms().len();
        let d1 = c.delete_vm(1_000_000_000 + i, Some(&format!("del-{}", i)));
        let d2 = c.delete_vm(1_000_000_000 + i, Some(&format!("del-{}", i)));
        assert!(d1.is_ok() && d2.is_ok());
        assert_eq!(c.list_vms().len(), before);
        if let Some(v) = c.list_vms().into_iter().find(|v| v.tenant == format!("t{}", i % 5)) {
            let d3 = c.delete_vm(v.id, None);
            let d4 = c.delete_vm(v.id, None);
            assert!(d3.unwrap().deleted);
            assert!(!d4.unwrap().deleted);
        }
        if i % 10 == 0 {
            assert!(c.validate_cluster().unwrap().ok);
        }
    }
    assert!(c.validate_cluster().unwrap().ok);
    c.shutdown();
}

#[test]
fn acceptance_property_migration_preserves_capacity_and_balance() {
    let c = Cluster::open(no_policy_cfg(tdir("prop_mig"))).unwrap();
    let hosts: Vec<u64> = (0..3)
        .map(|_| c.add_host(mk_host(64, 131_072)).unwrap().id)
        .collect();
    let mut ids = Vec::new();
    for i in 0..12u64 {
        let mut vm = mk_vm(&format!("t{}", i % 4), 4, 16_384);
        vm.host_id = Some(hosts[(i % 3) as usize]);
        ids.push(c.create_vm(vm, None).unwrap().vm.id);
    }
    let mut rng = SplitMix64::new(0xabcdef);
    let faults = ["prepare", "reserve", "transfer", "commit", "cleanup"];
    for step in 0..100 {
        let vm_id = ids[rng.range(ids.len() as u64) as usize];
        let to = hosts[rng.range(hosts.len() as u64) as usize];
        let fault = if rng.range(100) < 15 {
            Some(faults[rng.range(faults.len() as u64) as usize])
        } else {
            None
        };
        let res = c.migrate_vm(vm_id, to, fault);
        if let Err(ClusterError::FaultInjected { phase }) = &res {
            assert!(faults.contains(&phase.as_str()));
        }
        let vms = c.list_vms();
        assert_eq!(vms.len(), 12);
        for v in &vms {
            assert!(v.host_id.is_some(), "step {} vm {} unplaced", step, v.id);
            assert!(v.alloc_id.is_some(), "step {} vm {} no alloc", step, v.id);
            assert_eq!(v.state, VmState::Running);
        }
        for h in c.list_hosts() {
            let used_cpu: u64 = vms
                .iter()
                .filter(|v| v.host_id == Some(h.id))
                .map(|v| v.demand().cpu_milli)
                .sum();
            assert!(used_cpu <= h.capacity_cpu_milli(), "step {} host {} cpu", step, h.id);
        }
        if step % 5 == 0 {
            let val = c.validate_cluster().unwrap();
            assert!(val.ok, "step {} invalid {:?}", step, val.reasons);
        }
    }
    assert!(c.list_reservations().is_empty());
    assert!(c.validate_cluster().unwrap().ok);
    c.shutdown();
}

fn vm_signature(vms: &[Vm]) -> Vec<(u64, String, Option<u64>, VmState, u32, u64)> {
    vms.iter()
        .map(|v| {
            (
                v.id,
                v.tenant.clone(),
                v.host_id,
                v.state,
                v.resources.vcpu_max,
                v.resources.ram_max_mb,
            )
        })
        .collect()
}

#[test]
fn acceptance_property_snapshot_and_reopen_consistency() {
    let dir = tdir("prop_reopen");
    let c = Cluster::open(no_policy_cfg(dir.clone())).unwrap();
    c.add_host(mk_host(256, 1_048_576)).unwrap();
    let mut rng = SplitMix64::new(0x9999);
    let mut live: Vec<u64> = Vec::new();
    for _ in 0..80 {
        if rng.range(100) < 60 || live.is_empty() {
            let vcpu = 1 + rng.range(8) as u32;
            let ram = (vcpu as u64) * 4096;
            if let Ok(o) = c.create_vm(mk_vm(&format!("t{}", rng.range(5)), vcpu, ram), None) {
                live.push(o.vm.id);
            }
        } else {
            let idx = rng.range(live.len() as u64) as usize;
            let id = live.swap_remove(idx);
            c.delete_vm(id, None).unwrap();
        }
    }
    c.set_quota(Quota {
        tenant: "t0".into(),
        max_vms: 50,
        max_vcpu: 400,
        max_ram_mb: 1_000_000,
        max_storage_gb: 1_000_000,
        max_gpu: 10,
    })
    .unwrap();
    c.reserve_resources(1, 2, 4096, 10, 100, 0, 0, OvercommitPolicy::None, 0, Some(600_000))
        .unwrap();
    let sig_before = vm_signature(&c.list_vms());
    let hosts_before = c.list_hosts();
    let quotas_before = c.list_quotas();
    c.snapshot().unwrap();
    c.shutdown();
    drop(c);
    let c2 = Cluster::open(no_policy_cfg(dir)).unwrap();
    let rep = c2.recovery_report();
    assert!(rep.snapshot_loaded);
    assert_eq!(vm_signature(&c2.list_vms()), sig_before);
    assert_eq!(c2.list_hosts(), hosts_before);
    assert_eq!(c2.list_quotas(), quotas_before);
    assert_eq!(c2.list_reservations().len(), 1);
    let val = c2.validate_cluster().unwrap();
    assert!(val.ok, "{:?}", val.reasons);
    c2.shutdown();
}

#[test]
fn acceptance_wal_only_reopen_and_replay() {
    let dir = tdir("wal_only");
    let c = Cluster::open(no_policy_cfg(dir.clone())).unwrap();
    c.add_host(mk_host(64, 262_144)).unwrap();
    let v1 = c.create_vm(mk_vm("t1", 4, 8192), None).unwrap().vm;
    let v2 = c.create_vm(mk_vm("t1", 8, 16384), None).unwrap().vm;
    c.delete_vm(v1.id, None).unwrap();
    let sig = vm_signature(&c.list_vms());
    c.shutdown();
    drop(c);
    let c2 = Cluster::open(no_policy_cfg(dir)).unwrap();
    let rep = c2.recovery_report();
    assert!(!rep.snapshot_loaded);
    assert!(rep.commits_applied >= 4);
    assert_eq!(vm_signature(&c2.list_vms()), sig);
    assert!(c2.get_vm(v2.id).unwrap().alloc_id.is_some());
    assert_eq!(c2.validate_cluster().unwrap().ok, true);
    c2.shutdown();
}

#[test]
fn acceptance_cross_language_differential_optimizer_blood_core() {
    let c = Cluster::open(policy_cfg(tdir("differential"))).unwrap();
    let hosts: Vec<u64> = (0..3)
        .map(|_| c.add_host(mk_host(32, 131_072)).unwrap().id)
        .collect();
    let mut ids = Vec::new();
    for i in 0..8u64 {
        let target = hosts[((i % 3) as usize).min(2)];
        let mut vm = mk_vm("t1", 4, 16_384);
        vm.host_id = Some(target);
        ids.push(c.create_vm(vm, None).unwrap().vm.id);
    }
    let out = c.optimize_cluster(OptStrategy::Ffd, None, false).unwrap();
    let blood = out.blood.expect("blood validation must run");
    assert!(blood.ok, "blood reasons {:?}", blood.reasons);
    assert_eq!(blood.op, "validate_migration");
    let moves_count = out.plan.iter().filter(|p| p.action == "move").count();
    assert!(moves_count > 0);
    let applied = c.optimize_cluster(OptStrategy::Ffd, None, true).unwrap();
    assert!(applied.apply_errors.is_empty(), "{:?}", applied.apply_errors);
    assert_eq!(applied.applied, moves_count);
    let val = c.validate_cluster().unwrap();
    assert!(val.ok, "{:?}", val.reasons);
    assert_eq!(val.op, "validate");
    let audit = c.audit_cluster().unwrap();
    assert!(audit.ok && audit.verdict == "consistent");
    let metrics = c.metrics_json();
    assert_eq!(metrics["active_hosts"], json!(1));
    assert_eq!(metrics["vms"], json!(8));
    assert_eq!(c.list_vms().len(), 8);
    let _ = ids;
    c.shutdown();
}

#[test]
fn acceptance_ffi_boundary_invalid_and_overflow_safe() {
    let hosts = vec![AtlasOptHost {
        id: 1,
        physical_cpus: 8,
        threads: 8,
        ram_mb: 32768,
        storage_gb: 1000,
        net_mbps: 10000,
        gpu_count: 0,
        vram_mb: 0,
        numa_nodes: 1,
        failure_domain: 0,
        online: 1,
        reserved: 0,
        idle_watts: 50.0,
        peak_watts: 300.0,
    }];
    let mut spec = OptVmSpec::simple(1, 2, 4096);
    spec.anti = vec![0];
    let e = optimizer::solve(&hosts, &[spec], OptStrategy::Ffd, None).unwrap_err();
    assert_eq!(e.code, 1);

    let e2 = PageAllocator::new(u64::MAX).err().expect("huge allocator rejected");
    assert_eq!(e2.name, "invalid");
    let mut pa = PageAllocator::new(8).unwrap();
    let e3 = pa.alloc_contiguous(u64::MAX).unwrap_err();
    assert!(e3.code == 2 || e3.code == 4);

    let c = Cluster::open(no_policy_cfg(tdir("ffi_overflow"))).unwrap();
    let mut big_host = mk_host(8, 32768);
    big_host.ram_mb = 1u64 << 42;
    let e4 = c.add_host(big_host).unwrap_err();
    assert!(matches!(e4, ClusterError::Io(_) | ClusterError::Invalid(_)));
    c.add_host(mk_host(8, 32768)).unwrap();
    let mut huge = mk_vm("t1", u32::MAX, u64::MAX);
    huge.resources.vcpu_max = u32::MAX;
    huge.resources.vcpu_min = u32::MAX;
    huge.resources.ram_max_mb = u64::MAX;
    huge.resources.ram_min_mb = u64::MAX;
    let e5 = c.create_vm(huge, None).unwrap_err();
    assert!(matches!(e5, ClusterError::Invalid(_)));
    assert_eq!(c.list_vms().len(), 0);
    let v = c.create_vm(mk_vm("t1", 2, 4096), None).unwrap();
    assert!(v.created);
    let e6 = c
        .reserve_resources(1, u32::MAX, u64::MAX, 0, 0, 0, 0, OvercommitPolicy::None, 0, None)
        .unwrap_err();
    assert!(matches!(e6, ClusterError::Invalid(_)));
    assert!(c.validate_cluster().unwrap().ok);
    c.shutdown();
}

#[test]
fn acceptance_policy_daemon_protocol_error_handling() {
    let mut c = PolicyClient::discover().expect("policy binary");
    let r = c.ping().unwrap();
    assert!(r.ok);
    let bad = c
        .request(&json!({"v": 999, "op": "validate", "state": {}}))
        .unwrap();
    assert!(!bad.ok && bad.reasons.contains(&"protocol.version".to_string()));
    let mal = c.request(&json!({"v": 1, "op": "admit"})).unwrap();
    assert!(!mal.ok && mal.reasons.contains(&"protocol.state".to_string()));
}

#[test]
fn acceptance_benchmark_scenario_b_real_measurement() {
    let cfg = atlas_core::benchmark::RunConfig {
        scenario: "B".into(),
        mode: "placement".into(),
        strategy: "bfd".into(),
        seed: 7,
        repeats: 2,
    };
    let rep = atlas_core::benchmark::run_bench(&cfg).unwrap();
    assert_eq!(rep.hosts, 100);
    assert_eq!(rep.vms, 5000);
    assert_eq!(rep.runs.len(), 2);
    assert!(rep.peak_rss_mb > 0.0);
    assert!(rep.avg_time_ms > 0.0);
    for r in &rep.runs {
        assert_eq!(r.placed_vms + r.rejected_vms, 5000);
        assert!(r.objective.is_finite());
        assert!(r.cpu_utilization <= 1.0);
    }
}
