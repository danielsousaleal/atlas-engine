//! Blood policy engine integration tests (JSON-lines protocol v1 + cluster integration).

use crate::helpers::*;
use atlas_bindings::policy::PolicyClient;
use atlas_core::json::{self, Json};
use atlas_core::*;

fn path_str() -> Option<String> {
    policy_path().map(|p| p.to_string_lossy().into_owned())
}

#[test]
fn policy_ping_handshake() {
    let Some(p) = path_str() else {
        eprintln!("skip: policy binary missing");
        return;
    };
    let mut c = PolicyClient::spawn(&p).unwrap();
    let out = c.request("{\"v\":1,\"op\":\"ping\"}").unwrap();
    let j = json::parse(&out).unwrap();
    assert_eq!(j.str_or("op", ""), "ping");
    assert!(j.bool_or("ok", false));
    c.shutdown();
}

#[test]
fn policy_bad_request_is_rejected_not_a_crash() {
    let Some(p) = path_str() else {
        eprintln!("skip: policy binary missing");
        return;
    };
    let mut c = PolicyClient::spawn(&p).unwrap();
    let r = c.request("{\"v\":1,\"op\":\"nope\"}");
    let j = json::parse(&r.unwrap()).unwrap();
    assert!(!j.bool_or("ok", true), "{j:?}");
    // the engine must survive and keep answering
    let out = c.request("{\"v\":1,\"op\":\"ping\"}").unwrap();
    assert!(json::parse(&out).unwrap().bool_or("ok", false));
    c.shutdown();
}

#[test]
fn policy_audit_accepts_a_consistent_cluster() {
    let Some(c) = cluster_with_policy() else {
        eprintln!("skip: policy binary missing");
        return;
    };
    c.add_host(&simple_host(1), None).unwrap();
    c.create_vm(&vm(1, 1, 4, 4096), None).unwrap();
    let j = c.policy_audit().unwrap();
    assert!(j.bool_or("ok", false), "{j:?}");
    assert!(j.get("digest").is_some());
}

#[test]
fn policy_audit_detects_an_inflight_migration() {
    let Some(c) = cluster_with_policy() else {
        eprintln!("skip: policy binary missing");
        return;
    };
    c.add_host(&simple_host(1), None).unwrap();
    c.add_host(&simple_host(2), None).unwrap();
    c.create_vm(&vm(1, 1, 4, 4096), None).unwrap();
    let from = c.vms()[0].host.unwrap();
    let to = if from == 1 { 2 } else { 1 };
    let _ = c.migrate_vm(1, Some(to), Some(1)); // leaves an open migration
    let j = c.policy_audit().unwrap();
    assert!(!j.bool_or("ok", true), "quiescence violation expected: {j:?}");
    let violations = j.get("violations").and_then(|v| v.as_arr()).map(|a| a.len()).unwrap_or(0);
    assert!(violations > 0, "{j:?}");
}

#[test]
fn policy_admit_accepts_and_rejects() {
    let Some(c) = cluster_with_policy() else {
        eprintln!("skip: policy binary missing");
        return;
    };
    c.add_host(&host(1, 8, 16384), None).unwrap();
    let ok = c.policy_admit(&vm(1, 1, 4, 4096), 1).unwrap();
    assert!(ok.bool_or("ok", false), "{ok:?}");
    let too_big = c.policy_admit(&vm(2, 1, 64, 4096), 1).unwrap();
    assert!(!too_big.bool_or("ok", true), "{too_big:?}");
}

#[test]
fn policy_verify_proves_the_sound_model() {
    let Some(c) = cluster_with_policy() else {
        eprintln!("skip: policy binary missing");
        return;
    };
    // verify is model-only and works on an empty cluster
    let j = c.policy_verify().unwrap();
    assert!(j.bool_or("ok", false), "{j:?}");
    assert!(j.bool_or("proved", false), "{j:?}");
    assert!(j.u64_or("states", 0) > 100);
    assert!(j.u64_or("edges", 0) > 100);
}

#[test]
fn policy_is_required_once_configured() {
    let Some(p) = policy_path() else {
        eprintln!("skip: policy binary missing");
        return;
    };
    let c = Cluster::new(ClusterOptions {
        policy_bin: Some(p),
        policy_required: true,
        ..Default::default()
    })
    .unwrap();
    assert!(c.policy_required());
    let plain = mem_cluster();
    assert!(!plain.policy_required());
}

#[test]
fn policy_audit_fails_closed_when_the_binary_is_missing() {
    let c = Cluster::new(ClusterOptions {
        policy_bin: Some(std::path::PathBuf::from("/nonexistent/atlas-policy")),
        ..Default::default()
    })
    .unwrap();
    let e = c.policy_audit().unwrap_err();
    assert_eq!(e.status(), 503);
    assert_eq!(e.code(), "policy_unavailable");
}
