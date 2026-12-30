use crate::cluster::{Cluster, ClusterError, OptimizeOutcome};
use crate::metrics::RequestMetrics;
use crate::optimizer::{
    self, AtlasOptMetrics, AtlasOptOptions, OptStrategy,
};
use crate::policy::{find_policy_bin, PolicyReply};
use crate::types::*;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub const DEFAULT_ADDR: &str = "127.0.0.1:9080";

#[derive(Clone)]
pub struct ApiState {
    pub cluster: Cluster,
    pub metrics: Arc<Mutex<RequestMetrics>>,
    pub started: Instant,
}

impl ApiState {
    pub fn new(cluster: Cluster) -> Self {
        Self {
            cluster,
            metrics: Arc::new(Mutex::new(RequestMetrics::new())),
            started: Instant::now(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ApiResponse {
    pub status: u16,
    pub body: Value,
}

impl ApiResponse {
    pub fn new(status: u16, body: Value) -> Self {
        Self { status, body }
    }
    pub fn ok(body: Value) -> Self {
        Self { status: 200, body }
    }
    pub fn created(body: Value) -> Self {
        Self { status: 201, body }
    }
    pub fn from_error(e: &ClusterError) -> Self {
        Self {
            status: e.http_status(),
            body: json!({ "error": e.code(), "message": e.message(), "ok": false }),
        }
    }
    pub fn bad_request(msg: &str) -> Self {
        Self { status: 400, body: json!({ "error": "bad_request", "message": msg, "ok": false }) }
    }
    pub fn not_found(msg: &str) -> Self {
        Self { status: 404, body: json!({ "error": "not_found", "message": msg, "ok": false }) }
    }
}

fn parse_query(query: &str) -> HashMap<String, String> {
    let mut m = HashMap::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let mut it = pair.splitn(2, '=');
        let k = it.next().unwrap_or("").to_string();
        let v = it.next().unwrap_or("").to_string();
        m.insert(k, v);
    }
    m
}

fn parse_body_json(body: &[u8]) -> Result<Value, ApiResponse> {
    if body.is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_slice(body).map_err(|e| ApiResponse::bad_request(&format!("invalid json: {}", e)))
}

fn header_get<'a>(headers: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    headers.get(&key.to_lowercase()).map(|s| s.as_str())
}

fn parse_overcommit_value(v: Option<&Value>) -> Result<OvercommitPolicy, ApiResponse> {
    match v {
        None | Some(Value::Null) => Ok(OvercommitPolicy::None),
        Some(Value::String(s)) => OvercommitPolicy::parse(s)
            .ok_or_else(|| ApiResponse::bad_request("invalid overcommit policy")),
        Some(Value::Number(n)) => {
            let x = n.as_u64().unwrap_or(99);
            OvercommitPolicy::from_u8(x as u8)
                .ok_or_else(|| ApiResponse::bad_request("invalid overcommit policy"))
        }
        _ => Err(ApiResponse::bad_request("invalid overcommit policy")),
    }
}

fn parse_u64_vec(v: Option<&Value>, field: &str) -> Result<Vec<u64>, ApiResponse> {
    match v {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(a)) => {
            let mut out = Vec::with_capacity(a.len());
            for x in a {
                out.push(
                    x.as_u64()
                        .ok_or_else(|| ApiResponse::bad_request(&format!("{} must contain u64", field)))?,
                );
            }
            Ok(out)
        }
        _ => Err(ApiResponse::bad_request(&format!("{} must be an array", field))),
    }
}

fn body_u64(v: &Value, keys: &[&str]) -> Option<u64> {
    for k in keys {
        if let Some(x) = v.get(*k).and_then(|x| x.as_u64()) {
            return Some(x);
        }
    }
    None
}

fn vm_from_body(body: &Value) -> Result<Vm, ApiResponse> {
    if !body.is_object() {
        return Err(ApiResponse::bad_request("body must be a JSON object"));
    }
    let tenant = body
        .get("tenant")
        .and_then(|x| x.as_str())
        .ok_or_else(|| ApiResponse::bad_request("tenant is required"))?;
    let vcpu = body_u64(body, &["vcpu", "vcpu_max"]).unwrap_or(1) as u32;
    if vcpu == 0 {
        return Err(ApiResponse::bad_request("vcpu must be > 0"));
    }
    let vcpu_min = body_u64(body, &["vcpu_min"]).unwrap_or(vcpu as u64) as u32;
    let ram_mb = body_u64(body, &["ram_mb", "ram_max_mb"]).unwrap_or(512);
    if ram_mb == 0 {
        return Err(ApiResponse::bad_request("ram_mb must be > 0"));
    }
    let ram_min_mb = body_u64(body, &["ram_min_mb"]).unwrap_or(ram_mb);
    let mut vm = Vm::default();
    vm.id = body_u64(body, &["id"]).unwrap_or(0);
    vm.tenant = tenant.to_string();
    vm.priority = body_u64(body, &["priority"]).unwrap_or(1).min(u8::MAX as u64) as u8;
    vm.resources = VmResources {
        vcpu_min,
        vcpu_max: vcpu,
        ram_min_mb,
        ram_max_mb: ram_mb,
        storage_gb: body_u64(body, &["storage_gb"]).unwrap_or(100),
        net_mbps: body_u64(body, &["net_mbps"]).unwrap_or(1000),
        gpu: body_u64(body, &["gpu"]).unwrap_or(0) as u32,
        vram_mb: body_u64(body, &["vram_mb"]).unwrap_or(0),
    };
    vm.resources.normalize();
    vm.overcommit = parse_overcommit_value(body.get("overcommit"))?;
    vm.affinity = parse_u64_vec(body.get("affinity"), "affinity")?;
    vm.anti_affinity = parse_u64_vec(body.get("anti_affinity"), "anti_affinity")?;
    vm.numa_strict = body.get("numa_strict").and_then(|x| x.as_bool()).unwrap_or(false);
    vm.numa_node = body
        .get("numa_node")
        .and_then(|x| x.as_i64())
        .and_then(|x| if x >= 0 { Some(x as u32) } else { None });
    if vm.numa_strict && vm.numa_node.is_none() {
        return Err(ApiResponse::bad_request("numa_strict requires numa_node >= 0"));
    }
    vm.host_id = body_u64(body, &["host_id", "host"]);
    Ok(vm)
}

fn policy_reply_value(reply: &PolicyReply) -> Value {
    json!({
        "v": reply.v,
        "op": reply.op,
        "ok": reply.ok,
        "verdict": reply.verdict,
        "reasons": reply.reasons,
        "checks": reply.checks,
        "mismatches": reply.mismatches,
    })
}

fn opt_metrics_value(m: &AtlasOptMetrics) -> Value {
    json!({
        "active_hosts": m.active_hosts,
        "placed_vms": m.placed_vms,
        "rejected_vms": m.rejected_vms,
        "migrations": m.migrations,
        "cpu_utilization": m.cpu_utilization,
        "ram_utilization": m.ram_utilization,
        "storage_utilization": m.storage_utilization,
        "net_utilization": m.net_utilization,
        "gpu_utilization": m.gpu_utilization,
        "vram_utilization": m.vram_utilization,
        "waste": m.waste,
        "fragmentation": m.fragmentation,
        "energy_watts": m.energy_watts,
        "migration_cost": m.migration_cost,
        "objective": m.objective,
        "iterations": m.iterations,
        "states_evaluated": m.states_evaluated,
        "threads_used": m.threads_used,
        "exact_proven": m.exact_proven,
        "exact_hit_limit": m.exact_hit_limit,
    })
}

fn optimize_value(out: &OptimizeOutcome) -> Value {
    json!({
        "strategy": out.strategy,
        "metrics": opt_metrics_value(&out.metrics),
        "plan": out.plan,
        "blood": out.blood.as_ref().map(policy_reply_value),
        "applied": out.applied,
        "apply_errors": out.apply_errors,
    })
}

fn parse_opt_strategy(v: Option<&Value>) -> Result<OptStrategy, ApiResponse> {
    match v {
        None | Some(Value::Null) => Ok(OptStrategy::Bfd),
        Some(Value::String(s)) => {
            let lower = s.to_lowercase();
            if lower == "simulated_annealing" {
                Ok(OptStrategy::SimulatedAnnealing)
            } else {
                OptStrategy::from_name(&lower)
                    .ok_or_else(|| ApiResponse::bad_request("unknown optimize strategy"))
            }
        }
        Some(Value::Number(n)) => {
            let code = n.as_u64().unwrap_or(99) as u32;
            OptStrategy::from_u32(code)
                .ok_or_else(|| ApiResponse::bad_request("unknown optimize strategy"))
        }
        _ => Err(ApiResponse::bad_request("invalid strategy field")),
    }
}

fn parse_opt_options(body: &Value) -> AtlasOptOptions {
    let mut o = optimizer::default_options();
    if let Some(x) = body.get("seed").and_then(|x| x.as_u64()) {
        o.seed = x;
    }
    if let Some(x) = body.get("max_iters").and_then(|x| x.as_u64()) {
        o.max_iters = x.min(u32::MAX as u64) as u32;
    }
    if let Some(x) = body.get("threads").and_then(|x| x.as_u64()) {
        o.threads = x.min(12) as u32;
    }
    if let Some(x) = body.get("sa_restarts").and_then(|x| x.as_u64()) {
        o.sa_restarts = x.min(64) as u32;
    }
    if let Some(x) = body.get("sa_start_temp").and_then(|x| x.as_f64()) {
        o.sa_start_temp = x;
    }
    if let Some(x) = body.get("sa_min_temp").and_then(|x| x.as_f64()) {
        o.sa_min_temp = x;
    }
    if let Some(x) = body.get("w_hosts").and_then(|x| x.as_f64()) {
        o.w_hosts = x;
    }
    if let Some(x) = body.get("w_waste").and_then(|x| x.as_f64()) {
        o.w_waste = x;
    }
    if let Some(x) = body.get("w_power").and_then(|x| x.as_f64()) {
        o.w_power = x;
    }
    if let Some(x) = body.get("w_migration").and_then(|x| x.as_f64()) {
        o.w_migration = x;
    }
    if let Some(x) = body.get("w_reject").and_then(|x| x.as_f64()) {
        o.w_reject = x;
    }
    if let Some(x) = body.get("w_frag").and_then(|x| x.as_f64()) {
        o.w_frag = x;
    }
    if let Some(x) = body.get("exact_node_limit").and_then(|x| x.as_u64()) {
        o.exact_node_limit = x;
    }
    if let Some(x) = body.get("exact_max_vms").and_then(|x| x.as_u64()) {
        o.exact_max_vms = x as u32;
    }
    if let Some(x) = body.get("exact_max_hosts").and_then(|x| x.as_u64()) {
        o.exact_max_hosts = x as u32;
    }
    o
}

pub fn dispatch(
    state: &ApiState,
    method: &str,
    path: &str,
    query: &str,
    headers: &HashMap<String, String>,
    body: &[u8],
) -> ApiResponse {
    let t0 = Instant::now();
    let resp = route(state, method, path, query, headers, body);
    let us = t0.elapsed().as_micros() as u64;
    if let Ok(mut m) = state.metrics.lock() {
        m.record(us);
    }
    resp
}

fn route(
    state: &ApiState,
    method: &str,
    path: &str,
    query: &str,
    headers: &HashMap<String, String>,
    body: &[u8],
) -> ApiResponse {
    let cluster = &state.cluster;
    let segs: Vec<&str> = path.trim_matches('/').split('/').filter(|s| !s.is_empty()).collect();
    let m = method.to_uppercase();
    if segs.is_empty() {
        if m == "GET" {
            return ApiResponse::ok(json!({
                "name": "atlas-engine",
                "version": env!("CARGO_PKG_VERSION"),
                "endpoints": ["/health","/metrics","/hosts","/vms","/cluster/optimize","/cluster/validate","/cluster/snapshot","/events"]
            }));
        }
        return ApiResponse::not_found("unknown route");
    }
    match (m.as_str(), segs.as_slice()) {
        ("GET", ["health"]) => {
            let policy = cluster.policy_enabled();
            ApiResponse::ok(json!({
                "status": "ok",
                "version": env!("CARGO_PKG_VERSION"),
                "uptime_seconds": cluster.uptime_seconds(),
                "policy_enabled": policy,
                "policy_binary": find_policy_bin().map(|p| p.display().to_string()),
            }))
        }
        ("GET", ["metrics"]) => {
            let mut v = cluster.metrics_json();
            let snap = state
                .metrics
                .lock()
                .map(|m| m.latency_snapshot())
                .unwrap_or_default();
            let (total, ops, elapsed) = state
                .metrics
                .lock()
                .map(|m| (m.total(), m.ops_per_second(), m.elapsed_secs()))
                .unwrap_or((0, 0.0, 0.0));
            if let Some(obj) = v.as_object_mut() {
                obj.insert(
                    "latency_ms".into(),
                    json!({
                        "p50": snap.p50_ms,
                        "p95": snap.p95_ms,
                        "p99": snap.p99_ms,
                        "max": snap.max_ms,
                    }),
                );
                obj.insert("requests_total".into(), json!(total));
                obj.insert("ops_per_second".into(), json!(ops));
                obj.insert("elapsed_seconds".into(), json!(elapsed));
            }
            ApiResponse::ok(v)
        }
        ("GET", ["hosts"]) => {
            let hosts = cluster.list_hosts();
            ApiResponse::ok(json!({ "hosts": hosts, "count": hosts.len() }))
        }
        ("POST", ["hosts"]) => {
            let body = match parse_body_json(body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let host: Host = match serde_json::from_value(body) {
                Ok(h) => h,
                Err(e) => return ApiResponse::bad_request(&format!("invalid host: {}", e)),
            };
            match cluster.add_host(host) {
                Ok(h) => ApiResponse::created(json!({ "host": h })),
                Err(e) => ApiResponse::from_error(&e),
            }
        }
        ("GET", ["hosts", id]) => match id.parse::<u64>() {
            Ok(id) => match cluster.get_host(id) {
                Some(h) => ApiResponse::ok(json!({ "host": h })),
                None => ApiResponse::not_found(&format!("host {} not found", id)),
            },
            Err(_) => ApiResponse::bad_request("invalid host id"),
        },
        ("DELETE", ["hosts", id]) => match id.parse::<u64>() {
            Ok(id) => match cluster.remove_host(id) {
                Ok(removed) => ApiResponse::ok(json!({ "removed": removed, "host_id": id })),
                Err(e) => ApiResponse::from_error(&e),
            },
            Err(_) => ApiResponse::bad_request("invalid host id"),
        },
        ("GET", ["vms"]) => {
            let vms = cluster.list_vms();
            ApiResponse::ok(json!({ "vms": vms, "count": vms.len() }))
        }
        ("POST", ["vms"]) => {
            let body = match parse_body_json(body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let vm = match vm_from_body(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let idem = header_get(headers, "x-idempotency-key");
            match cluster.create_vm(vm, idem) {
                Ok(out) => {
                    let status = if out.created { 201 } else { 200 };
                    ApiResponse::new(
                        status,
                        json!({
                            "vm": out.vm,
                            "created": out.created,
                            "replayed": out.replayed,
                        }),
                    )
                }
                Err(e) => ApiResponse::from_error(&e),
            }
        }
        ("GET", ["vms", id]) => match id.parse::<u64>() {
            Ok(id) => match cluster.get_vm(id) {
                Some(v) => ApiResponse::ok(json!({ "vm": v })),
                None => ApiResponse::not_found(&format!("vm {} not found", id)),
            },
            Err(_) => ApiResponse::bad_request("invalid vm id"),
        },
        ("DELETE", ["vms", id]) => match id.parse::<u64>() {
            Ok(id) => {
                let idem = header_get(headers, "x-idempotency-key");
                match cluster.delete_vm(id, idem) {
                    Ok(out) => ApiResponse::ok(json!({ "deleted": out.deleted, "vm_id": out.vm_id })),
                    Err(e) => ApiResponse::from_error(&e),
                }
            }
            Err(_) => ApiResponse::bad_request("invalid vm id"),
        },
        ("POST", ["vms", id, "migrate"]) => {
            let vm_id = match id.parse::<u64>() {
                Ok(x) => x,
                Err(_) => return ApiResponse::bad_request("invalid vm id"),
            };
            let body = match parse_body_json(body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let to = body_u64(&body, &["to_host_id", "to_host", "target_host_id"]);
            let to = match to {
                Some(x) => x,
                None => return ApiResponse::bad_request("to_host_id is required"),
            };
            let fault = body.get("inject_fault").and_then(|x| x.as_str()).map(|s| s.to_string());
            match cluster.migrate_vm(vm_id, to, fault.as_deref()) {
                Ok(out) => {
                    let vm = cluster.get_vm(vm_id);
                    ApiResponse::ok(json!({
                        "migration": {
                            "vm_id": out.vm_id,
                            "from_host_id": out.from_host_id,
                            "to_host_id": out.to_host_id,
                            "tx_id": out.tx_id,
                            "already_there": out.already_there,
                            "cleanup_deferred": out.cleanup_deferred,
                        },
                        "vm": vm,
                    }))
                }
                Err(e) => ApiResponse::from_error(&e),
            }
        }
        ("POST", ["cluster", "optimize"]) => {
            let body = match parse_body_json(body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let strategy = match parse_opt_strategy(body.get("strategy")) {
                Ok(s) => s,
                Err(r) => return r,
            };
            let opts = parse_opt_options(&body);
            let apply = body.get("apply").and_then(|x| x.as_bool()).unwrap_or(false);
            match cluster.optimize_cluster(strategy, Some(opts), apply) {
                Ok(out) => ApiResponse::ok(optimize_value(&out)),
                Err(e) => ApiResponse::from_error(&e),
            }
        }
        ("POST", ["cluster", "validate"]) => match cluster.validate_cluster() {
            Ok(reply) => ApiResponse::ok(policy_reply_value(&reply)),
            Err(e) => ApiResponse::from_error(&e),
        },
        ("POST", ["cluster", "audit"]) => match cluster.audit_cluster() {
            Ok(reply) => ApiResponse::ok(policy_reply_value(&reply)),
            Err(e) => ApiResponse::from_error(&e),
        },
        ("POST", ["cluster", "snapshot"]) => match cluster.snapshot() {
            Ok(info) => ApiResponse::ok(json!({
                "snapshot": {
                    "lsn": info.lsn,
                    "checksum": info.checksum,
                    "size": info.size,
                    "path": cluster.data_dir().join("snapshot.bin").display().to_string(),
                }
            })),
            Err(e) => ApiResponse::from_error(&e),
        },
        ("GET", ["events"]) => {
            let q = parse_query(query);
            let limit = q.get("limit").and_then(|x| x.parse::<usize>().ok());
            let after = q.get("after_id").and_then(|x| x.parse::<u64>().ok());
            let (events, total) = cluster.events(after, limit);
            let count = events.len();
            ApiResponse::ok(json!({ "events": events, "count": count, "total": total }))
        }
        ("POST", ["quotas"]) => {
            let body = match parse_body_json(body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let quota: Quota = match serde_json::from_value(body) {
                Ok(q) => q,
                Err(e) => return ApiResponse::bad_request(&format!("invalid quota: {}", e)),
            };
            match cluster.set_quota(quota) {
                Ok(q) => ApiResponse::created(json!({ "quota": q })),
                Err(e) => ApiResponse::from_error(&e),
            }
        }
        ("GET", ["quotas"]) => {
            let quotas = cluster.list_quotas();
            ApiResponse::ok(json!({ "quotas": quotas, "count": quotas.len() }))
        }
        ("POST", ["reservations"]) => {
            let body = match parse_body_json(body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let host_id = match body_u64(&body, &["host_id", "host"]) {
                Some(x) => x,
                None => return ApiResponse::bad_request("host_id is required"),
            };
            let vcpu = match body_u64(&body, &["vcpu", "vcpu_max"]) {
                Some(x) if x > 0 => x as u32,
                _ => return ApiResponse::bad_request("vcpu must be > 0"),
            };
            let ram_mb = match body_u64(&body, &["ram_mb", "ram_max_mb"]) {
                Some(x) if x > 0 => x,
                _ => return ApiResponse::bad_request("ram_mb must be > 0"),
            };
            let overcommit = match parse_overcommit_value(body.get("overcommit")) {
                Ok(o) => o,
                Err(r) => return r,
            };
            let ttl = body_u64(&body, &["ttl_ms"]);
            let vm_id = body_u64(&body, &["vm_id"]).unwrap_or(0);
            match cluster.reserve_resources(
                host_id,
                vcpu,
                ram_mb,
                body_u64(&body, &["storage_gb"]).unwrap_or(0),
                body_u64(&body, &["net_mbps"]).unwrap_or(0),
                body_u64(&body, &["gpu"]).unwrap_or(0) as u32,
                body_u64(&body, &["vram_mb"]).unwrap_or(0),
                overcommit,
                vm_id,
                ttl,
            ) {
                Ok(r) => ApiResponse::created(json!({ "reservation": r })),
                Err(e) => ApiResponse::from_error(&e),
            }
        }
        ("GET", ["reservations"]) => {
            let rs = cluster.list_reservations();
            ApiResponse::ok(json!({ "reservations": rs, "count": rs.len() }))
        }
        ("DELETE", ["reservations", id]) => match id.parse::<u64>() {
            Ok(id) => match cluster.release_reservation(id) {
                Ok(released) => ApiResponse::ok(json!({ "released": released, "reservation_id": id })),
                Err(e) => ApiResponse::from_error(&e),
            },
            Err(_) => ApiResponse::bad_request("invalid reservation id"),
        },
        _ => ApiResponse::not_found("unknown route"),
    }
}

fn parse_http_request(buf: &[u8]) -> Result<(String, String, String, HashMap<String, String>, Vec<u8>), String> {
    let mut header_end = None;
    for i in 0..buf.len().saturating_sub(3) {
        if &buf[i..i + 4] == b"\r\n\r\n" {
            header_end = Some(i + 4);
            break;
        }
    }
    let header_end = header_end.ok_or_else(|| "incomplete headers".to_string())?;
    let head = String::from_utf8_lossy(&buf[..header_end - 4]);
    let mut lines = head.split("\r\n");
    let req_line = lines.next().ok_or_else(|| "empty request".to_string())?;
    let mut parts = req_line.split_whitespace();
    let method = parts.next().ok_or_else(|| "missing method".to_string())?.to_string();
    let target = parts.next().ok_or_else(|| "missing path".to_string())?.to_string();
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_lowercase(), v.trim().to_string());
        }
    }
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target, String::new()),
    };
    let body_start = header_end;
    let content_len: usize = headers
        .get("content-length")
        .and_then(|x| x.parse().ok())
        .unwrap_or(0);
    if body_start + content_len > buf.len() {
        return Err("incomplete body".into());
    }
    let body = buf[body_start..body_start + content_len].to_vec();
    Ok((method, path, query, headers, body))
}

fn handle_connection(mut stream: TcpStream, state: ApiState) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let mut buf: Vec<u8> = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break Some(pos + 4);
        }
        match stream.read(&mut tmp) {
            Ok(0) => break None,
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                if buf.len() > 8 * 1024 * 1024 {
                    break None;
                }
            }
            Err(_) => break None,
        }
    };
    let response = match header_end {
        None => ApiResponse::bad_request("malformed HTTP request"),
        Some(_) => {
            let mut content_len = 0usize;
            if let Ok(head_str) = std::str::from_utf8(&buf) {
                if let Some(idx) = head_str.find("\r\n\r\n") {
                    for line in head_str[..idx].split("\r\n") {
                        if let Some((k, v)) = line.split_once(':') {
                            if k.eq_ignore_ascii_case("content-length") {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                }
            }
            if content_len > 4 * 1024 * 1024 {
                ApiResponse::bad_request("body too large")
            } else {
                while buf.len() < {
                    let he = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap_or(buf.len());
                    he + 4 + content_len
                } {
                    match stream.read(&mut tmp) {
                        Ok(0) => break,
                        Ok(n) => buf.extend_from_slice(&tmp[..n]),
                        Err(_) => break,
                    }
                }
                match parse_http_request(&buf) {
                    Ok((method, path, query, headers, body)) => {
                        dispatch(&state, &method, &path, &query, &headers, &body)
                    }
                    Err(e) => ApiResponse::bad_request(&e),
                }
            }
        }
    };
    let reason = match response.status {
        200 => "OK",
        201 => "Created",
        400 => "Bad Request",
        404 => "Not Found",
        409 => "Conflict",
        422 => "Unprocessable Entity",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "OK",
    };
    let body_bytes = serde_json::to_vec(&response.body).unwrap_or_else(|_| b"{}".to_vec());
    let head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n",
        response.status,
        reason,
        body_bytes.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(&body_bytes);
    let _ = stream.flush();
}

pub struct HttpServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    state: ApiState,
}

impl HttpServer {
    pub fn start(cluster: Cluster, addr: &str) -> std::io::Result<Self> {
        let sock: SocketAddr = addr
            .parse()
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("bad addr: {}", e)))?;
        if !sock.ip().is_loopback() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "API must listen on loopback only",
            ));
        }
        let listener = TcpListener::bind(sock)?;
        listener.set_nonblocking(true)?;
        let local = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = Arc::clone(&stop);
        let state = ApiState::new(cluster);
        let state2 = state.clone();
        let handle = thread::Builder::new()
            .name("atlas-http".into())
            .spawn(move || {
                while !stop2.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _peer)) => {
                            let st = state2.clone();
                            let _ = thread::Builder::new()
                                .name("atlas-http-conn".into())
                                .spawn(move || handle_connection(stream, st));
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(2));
                        }
                        Err(_) => thread::sleep(Duration::from_millis(5)),
                    }
                }
            })?;
        Ok(Self { addr: local, stop, handle: Some(handle), state })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn api_state(&self) -> &ApiState {
        &self.state
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for HttpServer {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cluster::{Cluster, ClusterConfig};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn tdir(tag: &str) -> std::path::PathBuf {
        let n = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let p = std::env::temp_dir().join(format!("atlas_api_{}_{}_{}", tag, std::process::id(), n));
        let _ = std::fs::create_dir_all(&p);
        p
    }

    fn test_cluster(tag: &str) -> Cluster {
        let mut cfg = ClusterConfig::new(tdir(tag));
        cfg.use_policy = false;
        cfg.expiry_tick_ms = 10;
        Cluster::open(cfg).unwrap()
    }

    fn test_cluster_policy(tag: &str) -> Cluster {
        let mut cfg = ClusterConfig::new(tdir(tag));
        cfg.use_policy = true;
        cfg.policy_bin = Some(find_policy_bin().expect("policy binary required"));
        cfg.expiry_tick_ms = 10;
        Cluster::open(cfg).unwrap()
    }

    fn api(state: &ApiState, method: &str, path: &str, body: Option<Value>) -> ApiResponse {
        let bytes = match body {
            Some(v) => serde_json::to_vec(&v).unwrap(),
            None => Vec::new(),
        };
        dispatch(state, method, path, "", &HashMap::new(), &bytes)
    }

    fn api_h(state: &ApiState, method: &str, path: &str, headers: &HashMap<String, String>, body: Option<Value>) -> ApiResponse {
        let bytes = match body {
            Some(v) => serde_json::to_vec(&v).unwrap(),
            None => Vec::new(),
        };
        dispatch(state, method, path, "", headers, &bytes)
    }

    #[test]
    fn api_health_and_index() {
        let c = test_cluster("health");
        let st = ApiState::new(c);
        let r = api(&st, "GET", "/health", None);
        assert_eq!(r.status, 200);
        assert_eq!(r.body["status"], "ok");
        assert_eq!(r.body["policy_enabled"], false);
        let idx = api(&st, "GET", "/", None);
        assert_eq!(idx.status, 200);
        let nf = api(&st, "GET", "/nope", None);
        assert_eq!(nf.status, 404);
    }

    #[test]
    fn api_hosts_crud_and_errors() {
        let c = test_cluster("hosts");
        let st = ApiState::new(c);
        let host = json!({"threads": 8, "ram_mb": 32768, "storage_gb": 1000, "net_mbps": 10000});
        let r = api(&st, "POST", "/hosts", Some(host));
        assert_eq!(r.status, 201);
        assert_eq!(r.body["host"]["id"], 1);
        let list = api(&st, "GET", "/hosts", None);
        assert_eq!(list.body["count"], 1);
        let get = api(&st, "GET", "/hosts/1", None);
        assert_eq!(get.status, 200);
        let bad = dispatch(&st, "POST", "/hosts", "", &HashMap::new(), b"{not json");
        assert_eq!(bad.status, 400);
        let invalid = api(&st, "POST", "/hosts", Some(json!({"threads": 0, "ram_mb": 0})));
        assert_eq!(invalid.status, 400);
        let del = api(&st, "DELETE", "/hosts/1", None);
        assert_eq!(del.status, 200);
        assert_eq!(del.body["removed"], true);
        let get2 = api(&st, "GET", "/hosts/1", None);
        assert_eq!(get2.status, 404);
    }

    #[test]
    fn api_vms_create_list_delete_and_idempotency() {
        let c = test_cluster("vms");
        let st = ApiState::new(c);
        api(&st, "POST", "/hosts", Some(json!({"threads": 16, "ram_mb": 65536})));
        let vm_body = json!({"tenant": "t1", "vcpu": 4, "ram_mb": 8192, "priority": 2});
        let r = api(&st, "POST", "/vms", Some(vm_body.clone()));
        assert_eq!(r.status, 201);
        assert_eq!(r.body["created"], true);
        let id = r.body["vm"]["id"].as_u64().unwrap();
        let mut headers = HashMap::new();
        headers.insert("x-idempotency-key".to_string(), "abc".to_string());
        let r1 = api_h(&st, "POST", "/vms", &headers, Some(vm_body.clone()));
        assert_eq!(r1.status, 201);
        let r2 = api_h(&st, "POST", "/vms", &headers, Some(vm_body));
        assert_eq!(r2.status, 200);
        assert_eq!(r2.body["replayed"], true);
        assert_eq!(r2.body["vm"]["id"], r1.body["vm"]["id"]);
        let list = api(&st, "GET", "/vms", None);
        assert_eq!(list.body["count"], 2);
        let get = api(&st, "GET", &format!("/vms/{}", id), None);
        assert_eq!(get.status, 200);
        let del = api(&st, "DELETE", &format!("/vms/{}", id), None);
        assert_eq!(del.status, 200);
        assert_eq!(del.body["deleted"], true);
        let del2 = api(&st, "DELETE", &format!("/vms/{}", id), None);
        assert_eq!(del2.body["deleted"], false);
        let bad = api(&st, "POST", "/vms", Some(json!({"vcpu": 2})));
        assert_eq!(bad.status, 400);
        let bad2 = api(&st, "POST", "/vms", Some(json!({"tenant": "t1", "vcpu": 0, "ram_mb": 512})));
        assert_eq!(bad2.status, 400);
    }

    #[test]
    fn api_migrate_success_and_fault() {
        let c = test_cluster("migrate");
        let st = ApiState::new(c);
        api(&st, "POST", "/hosts", Some(json!({"threads": 16, "ram_mb": 65536})));
        api(&st, "POST", "/hosts", Some(json!({"threads": 16, "ram_mb": 65536})));
        let r = api(&st, "POST", "/vms", Some(json!({"tenant": "t1", "vcpu": 4, "ram_mb": 8192, "host_id": 1})));
        let id = r.body["vm"]["id"].as_u64().unwrap();
        let mig = api(&st, "POST", &format!("/vms/{}/migrate", id), Some(json!({"to_host_id": 2})));
        assert_eq!(mig.status, 200);
        assert_eq!(mig.body["migration"]["from_host_id"], 1);
        assert_eq!(mig.body["migration"]["to_host_id"], 2);
        assert_eq!(mig.body["vm"]["host_id"], 2);
        let r2 = api(&st, "POST", "/vms", Some(json!({"tenant": "t2", "vcpu": 4, "ram_mb": 8192, "host_id": 1})));
        let id2 = r2.body["vm"]["id"].as_u64().unwrap();
        let fault = api(&st, "POST", &format!("/vms/{}/migrate", id2), Some(json!({"to_host_id": 2, "inject_fault": "reserve"})));
        assert_eq!(fault.status, 500);
        assert_eq!(fault.body["error"], "fault_injected");
        let after = api(&st, "GET", &format!("/vms/{}", id2), None);
        assert_eq!(after.body["vm"]["host_id"], 1);
        let bad = api(&st, "POST", &format!("/vms/{}/migrate", id2), Some(json!({})));
        assert_eq!(bad.status, 400);
        let nf = api(&st, "POST", "/vms/999/migrate", Some(json!({"to_host_id": 2})));
        assert_eq!(nf.status, 404);
    }

    #[test]
    fn api_optimize_and_metrics() {
        let c = test_cluster("optimize");
        let st = ApiState::new(c);
        for _ in 0..4 {
            api(&st, "POST", "/hosts", Some(json!({"threads": 32, "ram_mb": 131072})));
        }
        for i in 0..8 {
            api(
                &st,
                "POST",
                "/vms",
                Some(json!({"tenant": "t1", "vcpu": 4, "ram_mb": 16384, "host_id": (i % 4) + 1})),
            );
        }
        let r = api(
            &st,
            "POST",
            "/cluster/optimize",
            Some(json!({"strategy": "ffd"})),
        );
        assert_eq!(r.status, 200);
        assert_eq!(r.body["strategy"], "ffd");
        assert_eq!(r.body["plan"].as_array().unwrap().len(), 8);
        assert!(r.body["metrics"]["active_hosts"].as_u64().unwrap() <= 4);
        let r2 = api(&st, "POST", "/cluster/optimize", Some(json!({"strategy": "bad"})));
        assert_eq!(r2.status, 400);
        let metrics = api(&st, "GET", "/metrics", None);
        assert_eq!(metrics.status, 200);
        for key in ["latency_ms", "ops_per_second", "vms", "fragmentation", "utilization", "migrations", "rejected_operations"] {
            assert!(metrics.body.get(key).is_some(), "missing {}", key);
        }
        assert!(metrics.body["latency_ms"]["p50"].as_f64().unwrap() >= 0.0);
        assert!(metrics.body["requests_total"].as_u64().unwrap() > 10);
    }

    #[test]
    fn api_validate_snapshot_events() {
        let c = test_cluster("validate");
        let st = ApiState::new(c);
        api(&st, "POST", "/hosts", Some(json!({"threads": 8, "ram_mb": 32768})));
        api(&st, "POST", "/vms", Some(json!({"tenant": "t1", "vcpu": 4, "ram_mb": 8192})));
        let v = api(&st, "POST", "/cluster/validate", None);
        assert_eq!(v.status, 200);
        assert_eq!(v.body["ok"], true);
        assert_eq!(v.body["op"], "local_validate");
        let a = api(&st, "POST", "/cluster/audit", None);
        assert_eq!(a.status, 200);
        assert_eq!(a.body["ok"], true);
        let snap = api(&st, "POST", "/cluster/snapshot", None);
        assert_eq!(snap.status, 200);
        assert!(snap.body["snapshot"]["size"].as_u64().unwrap() > 0);
        let ev = dispatch(&st, "GET", "/events", "limit=5&after_id=0", &HashMap::new(), b"");
        assert_eq!(ev.status, 200);
        assert!(ev.body["events"].as_array().unwrap().len() <= 5);
        assert!(ev.body["total"].as_u64().unwrap() >= 1);
        let ev2 = dispatch(&st, "GET", "/events", "limit=1", &HashMap::new(), b"");
        assert_eq!(ev2.body["count"], 1);
    }

    #[test]
    fn api_policy_validation_uses_blood() {
        let c = test_cluster_policy("policy");
        let st = ApiState::new(c);
        api(&st, "POST", "/hosts", Some(json!({"threads": 8, "ram_mb": 32768})));
        api(&st, "POST", "/vms", Some(json!({"tenant": "t1", "vcpu": 4, "ram_mb": 8192})));
        api(&st, "POST", "/quotas", Some(json!({"tenant": "t1", "max_vms": 2, "max_vcpu": 16, "max_ram_mb": 65536, "max_storage_gb": 10000, "max_gpu": 1})));
        let v = api(&st, "POST", "/cluster/validate", None);
        assert_eq!(v.status, 200);
        assert_eq!(v.body["ok"], true);
        assert_eq!(v.body["op"], "validate");
        let a = api(&st, "POST", "/cluster/audit", None);
        assert_eq!(a.body["verdict"], "consistent");
        let opt = api(&st, "POST", "/cluster/optimize", Some(json!({"strategy": "sa", "max_iters": 2000, "sa_restarts": 1})));
        assert_eq!(opt.status, 200);
        let health = api(&st, "GET", "/health", None);
        assert_eq!(health.body["policy_enabled"], true);
    }

    #[test]
    fn api_quotas_and_reservations_endpoints() {
        let c = test_cluster("quota_res");
        let st = ApiState::new(c);
        api(&st, "POST", "/hosts", Some(json!({"threads": 8, "ram_mb": 32768})));
        let q = api(&st, "POST", "/quotas", Some(json!({"tenant": "t1", "max_vms": 1, "max_vcpu": 8, "max_ram_mb": 65536, "max_storage_gb": 10000, "max_gpu": 1})));
        assert_eq!(q.status, 201);
        let ql = api(&st, "GET", "/quotas", None);
        assert_eq!(ql.body["count"], 1);
        let v1 = api(&st, "POST", "/vms", Some(json!({"tenant": "t1", "vcpu": 2, "ram_mb": 4096})));
        assert_eq!(v1.status, 201);
        let v2 = api(&st, "POST", "/vms", Some(json!({"tenant": "t1", "vcpu": 2, "ram_mb": 4096})));
        assert_eq!(v2.status, 409);
        assert_eq!(v2.body["error"], "quota");
        let r = api(&st, "POST", "/reservations", Some(json!({"host_id": 1, "vcpu": 1, "ram_mb": 1024, "ttl_ms": 5000})));
        assert_eq!(r.status, 201);
        let rid = r.body["reservation"]["id"].as_u64().unwrap();
        let list = api(&st, "GET", "/reservations", None);
        assert_eq!(list.body["count"], 1);
        let del = api(&st, "DELETE", &format!("/reservations/{}", rid), None);
        assert_eq!(del.body["released"], true);
        let bad = api(&st, "POST", "/reservations", Some(json!({"host_id": 1})));
        assert_eq!(bad.status, 400);
    }

    #[test]
    fn api_http_server_roundtrip() {
        let c = test_cluster("http_server");
        let st = ApiState::new(c.clone());
        let _ = st;
        let mut server = HttpServer::start(c, "127.0.0.1:0").unwrap();
        let addr = server.local_addr();
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut resp = Vec::new();
        stream.read_to_end(&mut resp).unwrap();
        let text = String::from_utf8_lossy(&resp);
        assert!(text.starts_with("HTTP/1.1 200 OK"));
        let body = text.split("\r\n\r\n").nth(1).unwrap_or("");
        let v: Value = serde_json::from_str(body).unwrap();
        assert_eq!(v["status"], "ok");

        let mut stream2 = TcpStream::connect(addr).unwrap();
        let body_json = serde_json::to_string(&json!({"threads": 8, "ram_mb": 32768})).unwrap();
        let req = format!(
            "POST /hosts HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body_json.len(),
            body_json
        );
        stream2.write_all(req.as_bytes()).unwrap();
        let mut resp2 = Vec::new();
        stream2.read_to_end(&mut resp2).unwrap();
        let text2 = String::from_utf8_lossy(&resp2);
        assert!(text2.starts_with("HTTP/1.1 201 Created"), "{}", text2);
        let v2: Value = serde_json::from_str(text2.split("\r\n\r\n").nth(1).unwrap_or("")).unwrap();
        assert_eq!(v2["host"]["id"], 1);
        server.stop();
    }

    #[test]
    fn api_http_rejects_non_loopback() {
        let c = test_cluster("loopback");
        let err = HttpServer::start(c, "0.0.0.0:0").err().expect("must reject");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    }

    #[test]
    fn api_metrics_percentiles_after_requests() {
        let c = test_cluster("percentiles");
        let st = ApiState::new(c);
        for _ in 0..20 {
            let r = api(&st, "GET", "/health", None);
            assert_eq!(r.status, 200);
        }
        let m = api(&st, "GET", "/metrics", None);
        assert!(m.body["latency_ms"]["p50"].as_f64().unwrap() >= 0.0);
        assert!(m.body["latency_ms"]["p99"].as_f64().unwrap() >= m.body["latency_ms"]["p50"].as_f64().unwrap());
        assert!(m.body["requests_total"].as_u64().unwrap() >= 20);
        assert!(m.body["ops_per_second"].as_f64().unwrap() > 0.0);
    }

    #[test]
    fn api_host_body_defaults_and_serialization() {
        let c = test_cluster("host_defaults");
        let st = ApiState::new(c);
        let r = api(
            &st,
            "POST",
            "/hosts",
            Some(json!({
                "id": 42,
                "threads": 16,
                "physical_cpus": 8,
                "ram_mb": 65536,
                "storage_gb": 2000,
                "net_mbps": 25000,
                "gpu_count": 2,
                "vram_mb": 8192,
                "numa_nodes": [
                    {"node_id": 0, "cpus": 8, "memory_mb": 32768},
                    {"node_id": 1, "cpus": 8, "memory_mb": 32768}
                ],
                "failure_domain": 3,
                "peak_watts": 500.0,
                "idle_watts": 100.0
            })),
        );
        assert_eq!(r.status, 201);
        assert_eq!(r.body["host"]["id"], 42);
        assert_eq!(r.body["host"]["name"], "host-42");
        assert_eq!(r.body["host"]["numa_nodes"].as_array().unwrap().len(), 2);
        let rep = api(&st, "POST", "/cluster/validate", None);
        assert_eq!(rep.body["ok"], true);
    }

    #[test]
    fn api_missing_and_bad_ids() {
        let c = test_cluster("badids");
        let st = ApiState::new(c);
        assert_eq!(api(&st, "GET", "/hosts/abc", None).status, 400);
        assert_eq!(api(&st, "GET", "/hosts/99", None).status, 404);
        assert_eq!(api(&st, "GET", "/vms/abc", None).status, 400);
        assert_eq!(api(&st, "GET", "/vms/99", None).status, 404);
        assert_eq!(api(&st, "DELETE", "/vms/99", None).status, 200);
        assert_eq!(api(&st, "DELETE", "/reservations/99", None).body["released"], false);
        assert_eq!(api(&st, "POST", "/reservations", Some(json!({"host_id": 99, "vcpu": 1, "ram_mb": 512}))).status, 404);
    }
}
