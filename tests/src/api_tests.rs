//! REST API acceptance tests. Every test binds 127.0.0.1 on an ephemeral port.

use crate::helpers::*;
use atlas_api::{http_request, ApiServer};
use atlas_core::json::{self, Json};
use atlas_core::*;
use std::sync::Arc;

struct Srv {
    api: ApiServer,
    addr: String,
}

impl Srv {
    fn new(c: Arc<Cluster>) -> Srv {
        let api = ApiServer::start(c, 0).unwrap();
        let addr = api.addr.clone();
        assert!(addr.starts_with("127.0.0.1:"), "{addr}");
        Srv { api, addr }
    }
    fn call_h(&self, m: &str, p: &str, b: Option<&str>, h: &[(&str, &str)]) -> (u16, Json) {
        let (st, body) = http_request(&self.addr, m, p, b, h).unwrap();
        let j = json::parse(&body).unwrap_or(Json::Null);
        (st, j)
    }
    fn call(&self, m: &str, p: &str, b: Option<&str>) -> (u16, Json) {
        self.call_h(m, p, b, &[])
    }
}

impl Drop for Srv {
    fn drop(&mut self) {
        self.api.stop();
    }
}

fn setup() -> (Arc<Cluster>, Srv) {
    let c = Arc::new(mem_cluster());
    let s = Srv::new(c.clone());
    (c, s)
}

fn add_host(s: &Srv, id: u64) -> u16 {
    s.call(
        "POST",
        "/hosts",
        Some(&format!(
            "{{\"id\":{id},\"threads\":16,\"ram_mb\":65536,\"storage_gb\":4000,\"net_mbps\":40000}}"
        )),
    )
    .0
}

#[test]
fn api_health_ok() {
    let (_c, s) = setup();
    let (st, j) = s.call("GET", "/health", None);
    assert_eq!(st, 200);
    assert!(j.bool_or("ok", false));
    assert_eq!(j.str_or("service", ""), "atlas");
    assert_eq!(j.u64_or("hosts", 9), 0);
}

#[test]
fn api_add_and_list_hosts() {
    let (_c, s) = setup();
    assert_eq!(add_host(&s, 1), 200);
    assert_eq!(add_host(&s, 2), 200);
    let (st, j) = s.call("GET", "/hosts", None);
    assert_eq!(st, 200);
    let arr = j.get("hosts").and_then(|v| v.as_arr()).unwrap();
    assert_eq!(arr.len(), 2);
    // pagination
    let (_, j2) = s.call("GET", "/hosts?limit=1", None);
    assert_eq!(j2.get("hosts").and_then(|v| v.as_arr()).unwrap().len(), 1);
}

#[test]
fn api_duplicate_host_conflict_409() {
    let (_c, s) = setup();
    add_host(&s, 1);
    let (st, j) = s.call(
        "POST",
        "/hosts",
        Some("{\"id\":1,\"threads\":8,\"ram_mb\":8192}"),
    );
    assert_eq!(st, 409);
    assert_eq!(j.str_or("error", ""), "conflict");
}

#[test]
fn api_create_vm_and_list() {
    let (_c, s) = setup();
    add_host(&s, 1);
    let (st, j) = s.call(
        "POST",
        "/vms",
        Some("{\"id\":10,\"tenant\":1,\"cpu\":4,\"ram_mb\":4096,\"storage_gb\":20,\"net_mbps\":200}"),
    );
    assert_eq!(st, 200);
    assert_eq!(j.u64_or("id", 0), 10);
    assert_eq!(j.u64_or("host", 0), 1);
    let (_, list) = s.call("GET", "/vms", None);
    assert_eq!(list.get("vms").and_then(|v| v.as_arr()).unwrap().len(), 1);
}

#[test]
fn api_delete_vm_and_404() {
    let (_c, s) = setup();
    add_host(&s, 1);
    s.call("POST", "/vms", Some("{\"id\":5,\"cpu\":2,\"ram_mb\":1024}"));
    let (st, j) = s.call("DELETE", "/vms/5", None);
    assert_eq!(st, 200);
    assert!(j.bool_or("ok", false));
    let (st2, _) = s.call("DELETE", "/vms/5", None);
    assert_eq!(st2, 404);
}

#[test]
fn api_unknown_route_404_and_bad_json_400() {
    let (_c, s) = setup();
    let (st, j) = s.call("GET", "/nope", None);
    assert_eq!(st, 404);
    assert_eq!(j.str_or("error", ""), "not_found");
    let (st, j) = s.call("POST", "/hosts", Some("{not json"));
    assert_eq!(st, 400);
    assert_eq!(j.str_or("error", ""), "invalid");
    let (st, _) = s.call("DELETE", "/vms/abc", None);
    assert_eq!(st, 400);
}

#[test]
fn api_capacity_conflict_409() {
    let (_c, s) = setup();
    s.call("POST", "/hosts", Some("{\"id\":1,\"threads\":4,\"ram_mb\":1024}"));
    let (st, _) = s.call("POST", "/vms", Some("{\"id\":1,\"cpu\":4,\"ram_mb\":1024}"));
    assert_eq!(st, 200);
    let (st, j) = s.call("POST", "/vms", Some("{\"id\":2,\"cpu\":4,\"ram_mb\":1024}"));
    assert_eq!(st, 409);
    assert_eq!(j.str_or("error", ""), "capacity_exhausted");
}

#[test]
fn api_tenant_quota_403() {
    let (_c, s) = setup();
    add_host(&s, 1);
    let (st, _) = s.call("POST", "/tenants", Some("{\"id\":7,\"quota_vms\":1}"));
    assert_eq!(st, 200);
    assert_eq!(s.call("POST", "/vms", Some("{\"id\":1,\"tenant\":7,\"cpu\":1,\"ram_mb\":1024}")).0, 200);
    let (st, j) = s.call("POST", "/vms", Some("{\"id\":2,\"tenant\":7,\"cpu\":1,\"ram_mb\":1024}"));
    assert_eq!(st, 403);
    assert_eq!(j.str_or("error", ""), "quota_exceeded");
    let (_, list) = s.call("GET", "/tenants", None);
    assert_eq!(list.get("tenants").and_then(|v| v.as_arr()).unwrap().len(), 1);
}

#[test]
fn api_idempotency_replay_and_conflict() {
    let (_c, s) = setup();
    add_host(&s, 1);
    let body = "{\"id\":77,\"cpu\":2,\"ram_mb\":2048}";
    let h = [("Idempotency-Key", "key-abc")];
    let (st, j) = s.call_h("POST", "/vms", Some(body), &h);
    assert_eq!(st, 200);
    assert_eq!(j.u64_or("id", 0), 77);
    let (st, j) = s.call_h("POST", "/vms", Some(body), &h);
    assert_eq!(st, 200, "replay must return the original result");
    assert_eq!(j.u64_or("id", 0), 77);
    let (_, list) = s.call("GET", "/vms", None);
    assert_eq!(list.get("vms").and_then(|v| v.as_arr()).unwrap().len(), 1);
    let (st, j) = s.call_h("POST", "/vms", Some("{\"id\":78,\"cpu\":2,\"ram_mb\":2048}"), &h);
    assert_eq!(st, 409);
    assert_eq!(j.str_or("error", ""), "idempotency_conflict");
}

#[test]
fn api_migrate_vm_and_list_migrations() {
    let (_c, s) = setup();
    add_host(&s, 1);
    add_host(&s, 2);
    s.call("POST", "/vms", Some("{\"id\":1,\"cpu\":4,\"ram_mb\":4096}"));
    let (_, v) = s.call("GET", "/vms", None);
    let host = v.get("vms").unwrap().as_arr().unwrap()[0].u64_or("host", 0);
    let to = if host == 1 { 2 } else { 1 };
    let (st, j) = s.call("POST", "/vms/1/migrate", Some(&format!("{{\"to\":{to}}}")));
    assert_eq!(st, 200);
    assert_eq!(j.u64_or("to", 0), to);
    assert_eq!(j.get("phases").unwrap().as_arr().unwrap().len(), 5);
    // the migration record is removed once CLEANUP completes
    let (_, m) = s.call("GET", "/migrations", None);
    assert_eq!(m.u64_or("count", 1), 0);
}

#[test]
fn api_migrate_unknown_vm_404() {
    let (_c, s) = setup();
    add_host(&s, 1);
    let (st, _) = s.call("POST", "/vms/999/migrate", Some("{}"));
    assert_eq!(st, 404);
}

#[test]
fn api_optimize_ffd_and_wmrs() {
    let (_c, s) = setup();
    add_host(&s, 1);
    add_host(&s, 2);
    for i in 1..=4u64 {
        s.call("POST", "/vms", Some(&format!("{{\"id\":{i},\"cpu\":2,\"ram_mb\":2048}}")));
    }
    let (st, j) = s.call("POST", "/cluster/optimize", Some("{\"strategy\":\"ffd\"}"));
    assert_eq!(st, 200);
    assert_eq!(j.str_or("strategy", ""), "ffd");
    assert!(j.bool_or("valid", false));
    assert_eq!(j.u64_or("violations", 1), 0);
    assert_eq!(j.get("assignments").unwrap().as_arr().unwrap().len(), 4);
    let (st, _) = s.call("POST", "/cluster/optimize", Some("{\"strategy\":\"nope\"}"));
    assert_eq!(st, 400);
    let (st, j) = s.call("POST", "/cluster/optimize", Some("{\"strategy\":\"wmrs\",\"weights\":{\"energy\":4}}"));
    assert_eq!(st, 200);
    assert_eq!(j.str_or("strategy", ""), "wmrs");
}

#[test]
fn api_validate_plain_and_metrics() {
    let (_c, s) = setup();
    add_host(&s, 1);
    s.call("POST", "/vms", Some("{\"id\":1,\"cpu\":2,\"ram_mb\":1024}"));
    let (st, j) = s.call("POST", "/cluster/validate", Some("{\"blood\":false}"));
    assert_eq!(st, 200);
    assert!(j.bool_or("ok", false));
    let (st, m) = s.call("GET", "/metrics", None);
    assert_eq!(st, 200);
    assert!(m.get("utilization").is_some());
    assert!(m.get("vms").is_some());
}

#[test]
fn api_events_returns_recent_events() {
    let (_c, s) = setup();
    add_host(&s, 1);
    s.call("POST", "/vms", Some("{\"id\":1,\"cpu\":2,\"ram_mb\":1024}"));
    let (st, j) = s.call("GET", "/events?since=0&limit=50", None);
    assert_eq!(st, 200);
    let arr = j.get("events").unwrap().as_arr().unwrap();
    assert!(arr.len() >= 2);
    assert_eq!(j.u64_or("count", 0) as usize, arr.len());
    let last = arr[arr.len() - 1].u64_or("seq", 0);
    let (_, j2) = s.call("GET", &format!("/events?since={last}"), None);
    assert_eq!(j2.get("events").unwrap().as_arr().unwrap().len(), 0);
}

#[test]
fn api_reservation_flow() {
    let (_c, s) = setup();
    add_host(&s, 1);
    let (st, j) = s.call(
        "POST",
        "/vms",
        Some("{\"id\":9,\"cpu\":2,\"ram_mb\":2048,\"reserve\":true,\"ttl_ms\":60000}"),
    );
    assert_eq!(st, 200);
    let rid = j.u64_or("reservation", 0);
    assert!(rid > 0);
    let (_, list) = s.call("GET", "/reservations", None);
    assert_eq!(list.get("reservations").and_then(|v| v.as_arr()).unwrap().len(), 1);
    let (st, j) = s.call("POST", &format!("/reservations/{rid}/commit"), None);
    assert_eq!(st, 200);
    assert_eq!(j.u64_or("id", 0), 9);
    let (st, _) = s.call("POST", &format!("/reservations/{rid}/commit"), None);
    assert!(st == 409 || st == 404, "second commit must be refused, got {st}");
}

#[test]
fn api_policy_audit_requires_the_policy_engine() {
    let (_c, s) = setup();
    add_host(&s, 1);
    let (st, j) = s.call("GET", "/policy/audit", None);
    assert_eq!(st, 503, "no policy binary configured: {}", j.str_or("error", ""));
    assert_eq!(j.str_or("error", ""), "policy_unavailable");
}

#[test]
fn api_policy_verify_with_policy_binary() {
    let Some(c) = cluster_with_policy() else {
        eprintln!("skip: policy binary missing");
        return;
    };
    let c = Arc::new(c);
    let s = Srv::new(c.clone());
    add_host(&s, 1);
    add_host(&s, 2);
    s.call("POST", "/vms", Some("{\"id\":1,\"cpu\":2,\"ram_mb\":1024}"));
    let (st, j) = s.call("GET", "/policy/audit", None);
    assert_eq!(st, 200, "{j:?}");
    assert!(j.bool_or("ok", false));
    let (st, j) = s.call("POST", "/policy/verify", Some("{}"));
    assert_eq!(st, 200);
    assert!(j.bool_or("proved", false), "{j:?}");
    assert!(j.u64_or("states", 0) > 0);
}

#[test]
fn api_snapshot_endpoint() {
    let dir = tmp_dir("api-snap");
    let c = Arc::new(
        Cluster::new(ClusterOptions {
            data_dir: Some(dir),
            wal_enabled: true,
            ..Default::default()
        })
        .unwrap(),
    );
    let s = Srv::new(c);
    add_host(&s, 1);
    s.call("POST", "/vms", Some("{\"id\":1,\"cpu\":2,\"ram_mb\":1024}"));
    let (st, j) = s.call("POST", "/cluster/snapshot", Some("{}"));
    assert_eq!(st, 200);
    assert!(j.bool_or("ok", false));
    assert!(j.bool_or("wal_truncated", false));
    assert!(j.u64_or("records", 0) >= 2);
}

#[test]
fn api_concurrent_clients_do_not_lose_requests() {
    let (c, s) = setup();
    let (st, _) = s.call(
        "POST",
        "/hosts",
        Some("{\"id\":1,\"threads\":64,\"ram_mb\":262144,\"storage_gb\":8000,\"net_mbps\":80000}"),
    );
    assert_eq!(st, 200);
    let addr = s.addr.clone();
    let mut hs = Vec::new();
    for t in 0..8u64 {
        let addr = addr.clone();
        hs.push(std::thread::spawn(move || {
            let mut ok = 0;
            for i in 0..5u64 {
                let body = format!("{{\"id\":{},\"cpu\":1,\"ram_mb\":512}}", t * 10 + i + 1);
                let (st, _) = http_request(&addr, "POST", "/vms", Some(&body), &[]).unwrap();
                if st == 200 {
                    ok += 1;
                }
            }
            ok
        }));
    }
    let total: i32 = hs.into_iter().map(|h| h.join().unwrap()).sum();
    assert_eq!(total, 40);
    assert_eq!(c.stats().vms, 40);
}

#[test]
fn api_empty_body_uses_defaults_and_still_needs_capacity() {
    let (_c, s) = setup();
    // no hosts: a default VM spec cannot be placed
    let (st, j) = s.call("POST", "/vms", None);
    assert_eq!(st, 409, "{j:?}");
    add_host(&s, 1);
    let (st, j) = s.call("POST", "/vms", None);
    assert_eq!(st, 200, "{j:?}");
    assert_eq!(j.u64_or("cpu_min", 0), 1);
}

#[test]
fn api_vm_policy_admit_blood_rejects_unknown_host() {
    let Some(c) = cluster_with_policy() else {
        eprintln!("skip: policy binary missing");
        return;
    };
    let s = Srv::new(Arc::new(c));
    add_host(&s, 1);
    let (st, j) = s.call("POST", "/vms?policy=blood", Some("{\"id\":1,\"cpu\":2,\"ram_mb\":1024}"));
    assert_eq!(st, 200, "{j:?}");
    let (st, _) = s.call("POST", "/vms?policy=blood", Some("{\"id\":2,\"cpu\":64,\"ram_mb\":1024}"));
    assert!(st == 409 || st == 403, "oversized VM must be refused, got {st}");
}

#[test]
fn api_head_style_unknown_method_is_404() {
    let (_c, s) = setup();
    let (st, _) = s.call("PUT", "/health", Some("{}"));
    assert_eq!(st, 404);
}

#[test]
fn api_error_codes_are_stable_json() {
    let (_c, s) = setup();
    add_host(&s, 1);
    s.call("POST", "/vms", Some("{\"id\":1,\"cpu\":16,\"ram_mb\":65536}"));
    let (st, j) = s.call("POST", "/vms", Some("{\"id\":2,\"cpu\":1,\"ram_mb\":64}"));
    assert_eq!(st, 409);
    assert!(j.get("error").is_some(), "error envelope missing: {j:?}");
}
