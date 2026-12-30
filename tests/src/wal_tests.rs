//! WAL, snapshot and crash-recovery acceptance tests.

use crate::helpers::*;
use atlas_core::wal::*;
use atlas_core::*;
use std::path::PathBuf;

fn wal_cluster(dir: &PathBuf) -> Cluster {
    Cluster::new(ClusterOptions {
        data_dir: Some(dir.clone()),
        wal_enabled: true,
        ..Default::default()
    })
    .unwrap()
}

fn recover(dir: &PathBuf) -> (Cluster, RecoverReport) {
    Cluster::recover(ClusterOptions {
        data_dir: Some(dir.clone()),
        wal_enabled: true,
        ..Default::default()
    })
    .unwrap()
}

fn seed_two_hosts(c: &Cluster) -> u64 {
    c.add_host(&simple_host(1), None).unwrap();
    c.add_host(&simple_host(2), None).unwrap();
    c.create_vm(&vm(1, 1, 4, 4096), None).unwrap();
    c.vms()[0].host.unwrap()
}

#[test]
fn wal_record_framing_roundtrip() {
    let recs = vec![
        Record::new(1, 1, K_TX_BEGIN, vec![]),
        Record::new(2, 1, K_HOST_ADD, vec![1, 2, 3]),
        Record::new(3, 1, K_TX_COMMIT, vec![]),
    ];
    let mut buf = Vec::new();
    for r in &recs {
        buf.extend_from_slice(&r.frame());
    }
    let p = parse_records(&buf);
    assert_eq!(p.records.len(), 3);
    assert_eq!(p.torn_bytes, 0);
    assert_eq!(p.corrupt_records, 0);
    assert_eq!(p.records[1].lsn, 2);
    assert_eq!(p.records[1].txn, 1);
    assert_eq!(p.records[1].kind, K_HOST_ADD);
    assert_eq!(p.records[1].payload, vec![1, 2, 3]);
    assert_eq!(kind_name(K_VM_CREATE), "vm_create");
}

#[test]
fn wal_crc_detects_a_corrupted_record() {
    let mut f = Record::new(5, 9, K_VM_CREATE, vec![9, 9, 9]).frame();
    f[26] ^= 0xFF; // flip a payload byte
    let p = parse_records(&f);
    assert_eq!(p.records.len(), 0);
    assert_eq!(p.corrupt_records, 1);
    assert_eq!(p.crc_fail_lsn, Some(5));
    assert!(p.torn_bytes > 0);
}

#[test]
fn wal_detects_a_torn_tail() {
    let mut buf = Vec::new();
    for i in 0..2u64 {
        buf.extend_from_slice(&Record::new(i + 1, 1, K_TX_COMMIT, vec![7, 7]).frame());
    }
    let mut third = Record::new(3, 1, K_HOST_ADD, vec![1u8; 128]).frame();
    third.truncate(40);
    buf.extend_from_slice(&third);
    let p = parse_records(&buf);
    assert_eq!(p.records.len(), 2);
    assert!(p.torn_bytes > 0);
    assert_eq!(p.corrupt_records, 0);
}

#[test]
fn snapshot_roundtrip() {
    let dir = tmp_dir("snap");
    let path = dir.join("snapshot.atl");
    let snap = Snapshot { lsn: 77, records: vec![Record::new(0, 0, K_TX_COMMIT, vec![1])] };
    write_snapshot(&path, &snap).unwrap();
    let got = read_snapshot(&path).unwrap().unwrap();
    assert_eq!(got.lsn, 77);
    assert_eq!(got.records.len(), 1);
    assert!(read_snapshot(&dir.join("absent.atl")).unwrap().is_none());
}

#[test]
fn snapshot_corruption_is_detected() {
    let dir = tmp_dir("snapbad");
    let path = dir.join("snapshot.atl");
    let snap = Snapshot { lsn: 5, records: vec![Record::new(0, 0, K_TX_COMMIT, vec![1, 2, 3, 4])] };
    write_snapshot(&path, &snap).unwrap();
    let mut bytes = std::fs::read(&path).unwrap();
    let n = bytes.len();
    bytes[n - 2] ^= 0x11;
    std::fs::write(&path, &bytes).unwrap();
    let err = read_snapshot(&path).unwrap_err();
    assert!(matches!(err, SnapshotError::Corrupt(_)), "{err:?}");
}

#[test]
fn wal_replay_after_clean_restart() {
    let dir = tmp_dir("walclean");
    {
        let c = wal_cluster(&dir);
        c.add_host(&simple_host(1), None).unwrap();
        c.create_vm(&vm(1, 1, 4, 4096), None).unwrap();
        c.create_vm(&vm(2, 1, 2, 1024), None).unwrap();
    }
    let (c, rep) = recover(&dir);
    assert_eq!(rep.snapshot_records, 0);
    assert!(rep.records_replayed >= 9);
    assert_eq!(c.stats().hosts, 1);
    assert_eq!(c.stats().vms, 2);
    assert!(c.validate(false).invariants_ok);
    let used: u64 = c.hosts().iter().map(|h| h.used_cpu).sum();
    assert_eq!(used, 6);
}

fn migration_crash_case(phase: u8) -> (Cluster, u64, u64) {
    let dir = tmp_dir(&format!("crash{phase}"));
    let from;
    {
        let c = wal_cluster(&dir);
        from = seed_two_hosts(&c);
        let to = if from == 1 { 2 } else { 1 };
        let e = c.migrate_vm(1, Some(to), Some(phase)).unwrap_err();
        assert_eq!(e.code(), "crash_simulated");
    }
    let to = if from == 1 { 2 } else { 1 };
    let (c, rep) = recover(&dir);
    assert!(rep.open_txn_resolved.is_some(), "phase {phase}: open txn must be resolved");
    assert_eq!(c.stats().vms, 1, "phase {phase}: the VM must not be lost");
    assert!(c.validate(false).invariants_ok, "phase {phase}: invariants");
    let used: u64 = c.hosts().iter().map(|h| h.used_cpu).sum();
    assert_eq!(used, 4, "phase {phase}: resources must be allocated exactly once");
    (c, from, to)
}

#[test]
fn crash_before_reserve_aborts_the_migration() {
    let (c, from, _to) = migration_crash_case(0);
    assert_eq!(c.vms()[0].host, Some(from));
}

#[test]
fn crash_after_reserve_rolls_back_the_target() {
    let (c, from, _to) = migration_crash_case(1);
    assert_eq!(c.vms()[0].host, Some(from));
    assert_eq!(c.stats().migrations_active, 0);
}

#[test]
fn crash_after_transfer_rolls_back_the_target() {
    let (c, from, _to) = migration_crash_case(2);
    assert_eq!(c.vms()[0].host, Some(from));
}

#[test]
fn crash_after_commit_completes_the_cleanup() {
    let (c, _from, to) = migration_crash_case(3);
    assert_eq!(c.vms()[0].host, Some(to));
    let hosts = c.hosts();
    let src = hosts.iter().find(|h| h.spec.id != to).unwrap();
    assert_eq!(src.used_cpu, 0);
}

#[test]
fn crash_after_cleanup_just_commits() {
    let (c, _from, to) = migration_crash_case(4);
    assert_eq!(c.vms()[0].host, Some(to));
}

#[test]
fn crash_during_reservation_expires_later() {
    let dir = tmp_dir("reserve");
    {
        let c = wal_cluster(&dir);
        c.add_host(&simple_host(1), None).unwrap();
        c.reserve_vm(&vm(9, 1, 4, 4096), Some(60_000), None).unwrap();
    }
    let (c, _rep) = recover(&dir);
    assert_eq!(c.stats().reservations_pending, 1);
    assert_eq!(c.stats().vms, 0);
    assert!(c.hosts()[0].used_cpu >= 4);
    let n = c.expire_reservations(metrics::now_ms() + 120_000);
    assert_eq!(n, 1);
    assert_eq!(c.hosts()[0].used_cpu, 0);
    assert!(c.validate(false).invariants_ok);
}

#[test]
fn recovery_is_idempotent() {
    let dir = tmp_dir("idem");
    {
        let c = wal_cluster(&dir);
        seed_two_hosts(&c);
    }
    let (c1, _) = recover(&dir);
    let s1 = (c1.stats().hosts, c1.stats().vms);
    drop(c1);
    let (c2, _) = recover(&dir);
    let s2 = (c2.stats().hosts, c2.stats().vms);
    assert_eq!(s1, s2);
    assert!(c2.validate(false).invariants_ok);
}

#[test]
fn snapshot_compaction_then_tail_replay() {
    let dir = tmp_dir("tail");
    {
        let c = wal_cluster(&dir);
        c.add_host(&simple_host(1), None).unwrap();
        c.add_host(&simple_host(2), None).unwrap();
        c.create_vm(&vm(1, 1, 2, 1024), None).unwrap();
        let info = c.snapshot().unwrap();
        assert!(info.records >= 3);
        assert!(info.wal_truncated);
        assert_eq!(c.wal_bytes(), 0);
        c.create_vm(&vm(2, 1, 2, 1024), None).unwrap();
        c.create_vm(&vm(3, 1, 2, 1024), None).unwrap();
    }
    let (c, rep) = recover(&dir);
    assert!(rep.snapshot_records >= 3);
    assert!(rep.records_replayed >= 6);
    assert_eq!(c.stats().vms, 3);
    assert!(c.validate(false).invariants_ok);
}

#[test]
fn torn_wal_tail_is_truncated_on_recovery() {
    let dir = tmp_dir("torn");
    {
        let c = wal_cluster(&dir);
        c.add_host(&simple_host(1), None).unwrap();
        c.create_vm(&vm(1, 1, 2, 1024), None).unwrap();
    }
    let wal = dir.join("wal.atl");
    let mut bytes = std::fs::read(&wal).unwrap();
    bytes.extend_from_slice(&[0x41, 0x54, 0x57, 0x31, 0, 0, 0, 0, 9, 9]); // partial frame
    std::fs::write(&wal, &bytes).unwrap();
    let (c, rep) = recover(&dir);
    assert!(rep.torn_bytes > 0);
    assert_eq!(c.stats().vms, 1);
    assert!(c.validate(false).invariants_ok);
    // the WAL was truncated and is usable again
    c.create_vm(&vm(2, 1, 2, 1024), None).unwrap();
    drop(c);
    let (c2, _) = recover(&dir);
    assert_eq!(c2.stats().vms, 2);
}

#[test]
fn crash_child_entry() {
    let Ok(dir) = std::env::var("ATLAS_CRASH_DIR") else {
        return;
    };
    let phase: u8 = std::env::var("ATLAS_CRASH_PHASE").ok().and_then(|v| v.parse().ok()).unwrap_or(2);
    let dir = PathBuf::from(dir);
    let c = wal_cluster(&dir);
    let from = seed_two_hosts(&c);
    let to = if from == 1 { 2 } else { 1 };
    let _ = c.migrate_vm(1, Some(to), Some(phase));
    std::process::abort();
}

#[test]
fn abrupt_process_termination_is_recovered() {
    let dir = tmp_dir("abrupt");
    let exe = std::env::current_exe().unwrap();
    let mp = module_path!();
    let filter = match mp.split_once("::") {
        Some((_, rest)) => format!("{rest}::crash_child_entry"),
        None => "crash_child_entry".to_string(),
    };
    let out = std::process::Command::new(exe)
        .arg(&filter)
        .arg("--exact")
        .env("ATLAS_CRASH_DIR", &dir)
        .env("ATLAS_CRASH_PHASE", "2")
        .output()
        .unwrap();
    assert!(!out.status.success(), "child must die abruptly");
    let (c, rep) = recover(&dir);
    assert!(rep.open_txn_resolved.is_some(), "report: {rep:?}");
    assert_eq!(c.stats().vms, 1);
    assert!(c.validate(false).invariants_ok);
    let used: u64 = c.hosts().iter().map(|h| h.used_cpu).sum();
    assert_eq!(used, 4);
}
