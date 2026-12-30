//! ATLAS REST API: HTTP/1.1 on 127.0.0.1:9080 (std only, bounded worker pool).

use atlas_bindings::{OptWeights, Strategy};
use atlas_core::json::{self, Json};
use atlas_core::parse::{parse_host_spec, parse_tenant, parse_vm_spec, request_hash};
use atlas_core::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub const DEFAULT_PORT: u16 = 9080;
pub const SERVER_VERSION: &str = "0.1.0";

pub struct ApiServer {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    pub addr: String,
}

impl ApiServer {
    pub fn start(cluster: Arc<Cluster>, port: u16) -> std::io::Result<ApiServer> {
        let listener = TcpListener::bind(("127.0.0.1", port))?;
        listener.set_nonblocking(false)?;
        let addr = listener.local_addr()?.to_string();
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let (tx, rx) = sync_channel::<TcpStream>(2048);
        let rx = Arc::new(std::sync::Mutex::new(rx));
        let workers = 8usize;
        for i in 0..workers {
            let rx = rx.clone();
            let cluster = cluster.clone();
            thread::Builder::new()
                .name(format!("atlas-http-{i}"))
                .spawn(move || loop {
                    let stream = {
                        let guard = match rx.lock() {
                            Ok(g) => g,
                            Err(_) => return,
                        };
                        guard.recv()
                    };
                    match stream {
                        Ok(s) => handle_connection(s, &cluster),
                        Err(_) => return,
                    }
                })
                .expect("spawn http worker");
        }
        let handle = thread::Builder::new()
            .name("atlas-http-accept".into())
            .spawn(move || {
                for conn in listener.incoming() {
                    if stop2.load(Ordering::Relaxed) {
                        break;
                    }
                    match conn {
                        Ok(s) => {
                            if tx.try_send(s).is_err() {
                                // queue full: shed load, the stream is dropped (peer sees EOF)
                            }
                        }
                        Err(_) => continue,
                    }
                }
            })
            .expect("spawn accept loop");
        Ok(ApiServer { stop, handle: Some(handle), addr })
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Wake the blocking accept() so the accept thread can observe the flag.
        let _ = std::net::TcpStream::connect(self.addr.as_str());
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for ApiServer {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Request {
    method: String,
    path: String,
    query: Vec<(String, String)>,
    headers: Vec<(String, String)>,
    body: String,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
    fn param(&self, name: &str) -> Option<&str> {
        self.query.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
    fn body_json(&self) -> Result<Json, AtlasError> {
        if self.body.trim().is_empty() {
            return Ok(Json::Obj(Vec::new()));
        }
        json::parse(&self.body).map_err(|e| AtlasError::Invalid(format!("bad json body: {e}")))
    }
}

fn handle_connection(stream: TcpStream, cluster: &Arc<Cluster>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let mut reader = match stream.try_clone() {
        Ok(s) => BufReader::new(s),
        Err(_) => return,
    };
    let mut writer = stream;
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() || line.trim().is_empty() {
        return;
    }
    let parts: Vec<&str> = line.trim().split_whitespace().collect();
    if parts.len() < 2 {
        return;
    }
    let method = parts[0].to_string();
    let target = parts[1].to_string();
    let mut headers = Vec::new();
    loop {
        let mut h = String::new();
        match reader.read_line(&mut h) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let t = h.trim_end_matches(['\r', '\n']);
                if t.is_empty() {
                    break;
                }
                if let Some((k, v)) = t.split_once(':') {
                    headers.push((k.trim().to_string(), v.trim().to_string()));
                }
            }
        }
    }
    let mut content_len = 0usize;
    for (k, v) in &headers {
        if k.eq_ignore_ascii_case("content-length") {
            content_len = v.parse::<usize>().unwrap_or(0);
        }
    }
    if content_len > 4 * 1024 * 1024 {
        let body = Json::obj(vec![
            ("error", Json::Str("payload_too_large".into())),
            ("message", Json::Str("request body exceeds 4 MiB".into())),
        ]);
        let _ = write_response(&mut writer, 413, &body.to_string());
        return;
    }
    let mut body = vec![0u8; content_len];
    if content_len > 0 && reader.read_exact(&mut body).is_err() {
        return;
    }
    let (path, query) = split_target(&target);
    let req = Request {
        method,
        path,
        query,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    };
    let (status, payload) = dispatch(&req, cluster);
    let _ = write_response(&mut writer, status, &payload);
}

fn split_target(target: &str) -> (String, Vec<(String, String)>) {
    match target.split_once('?') {
        None => (target.to_string(), Vec::new()),
        Some((p, q)) => {
            let mut params = Vec::new();
            for kv in q.split('&') {
                if let Some((k, v)) = kv.split_once('=') {
                    params.push((k.to_string(), v.to_string()));
                } else if !kv.is_empty() {
                    params.push((kv.to_string(), String::new()));
                }
            }
            (p.to_string(), params)
        }
    }
}

fn write_response(stream: &mut TcpStream, status: u16, body: &str) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        201 => "Created",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Payload Too Large",
        422 => "Unprocessable Entity",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Status",
    };
    let out = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\nServer: atlas/{SERVER_VERSION}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(out.as_bytes())?;
    stream.flush()
}

fn ok(body: Json) -> (u16, String) {
    (200, body.to_string())
}

fn err_status(e: &AtlasError) -> (u16, String) {
    if let AtlasError::IdempotentReplay(body) = e {
        return (200, body.clone());
    }
    let status = e.status();
    let body = Json::obj(vec![
        ("error", Json::Str(e.code().to_string())),
        ("message", Json::Str(e.message())),
    ]);
    (status, body.to_string())
}

fn dispatch(req: &Request, cluster: &Arc<Cluster>) -> (u16, String) {
    let t0 = std::time::Instant::now();
    let res = route(req, cluster);
    let out = match res {
        Ok(v) => ok(v),
        Err(e) => {
            if e.status() >= 400 {
                cluster.metrics.ops_rejected.fetch_add(1, Ordering::Relaxed);
            }
            err_status(&e)
        }
    };
    cluster.metrics.observe(t0.elapsed().as_micros() as u64);
    out
}

fn idem_of(req: &Request) -> Option<Idem<'_>> {
    req.header("Idempotency-Key").map(|k| Idem { key: k, hash: request_hash(&req.body) })
}

fn route(req: &Request, cluster: &Arc<Cluster>) -> Result<Json, AtlasError> {
    let path = req.path.as_str();
    let method = req.method.as_str();
    match (method, path) {
        ("GET", "/health") => {
            let st = cluster.stats();
            Ok(Json::obj(vec![
                ("ok", Json::Bool(true)),
                ("service", Json::Str("atlas".into())),
                ("version", Json::Str(SERVER_VERSION.into())),
                ("hosts", Json::Int(st.hosts as i64)),
                ("vms", Json::Int(st.vms as i64)),
                ("policy_required", Json::Bool(cluster.policy_required())),
            ]))
        }
        ("GET", "/metrics") => Ok(cluster.metrics_json()),
        ("GET", "/hosts") => {
            let limit = req.param("limit").and_then(|v| v.parse().ok()).unwrap_or(0);
            let offset = req.param("offset").and_then(|v| v.parse().ok()).unwrap_or(0);
            Ok(cluster.hosts_json(limit, offset))
        }
        ("POST", "/hosts") => {
            let j = req.body_json()?;
            let spec = parse_host_spec(&j)?;
            let info = cluster.add_host(&spec, idem_of(req))?;
            Ok(Json::obj(vec![
                ("id", Json::Int(info.spec.id as i64)),
                ("threads", Json::Int(info.spec.threads as i64)),
                ("ram_mb", Json::Int(info.spec.ram_mb as i64)),
                ("state", Json::Str(host_state_name(info.spec.state).into())),
            ]))
        }
        ("GET", "/vms") => {
            let limit = req.param("limit").and_then(|v| v.parse().ok()).unwrap_or(0);
            let offset = req.param("offset").and_then(|v| v.parse().ok()).unwrap_or(0);
            Ok(cluster.vms_json(limit, offset))
        }
        ("POST", "/vms") => {
            let j = req.body_json()?;
            let id = j.get("id").and_then(|v| v.as_u64()).unwrap_or_else(|| cluster.alloc_vm_id());
            let spec = parse_vm_spec(&j, id)?;
            if req.param("policy") == Some("blood") {
                if let Err(e) = check_admit(cluster, &spec) {
                    return Err(e);
                }
            }
            if j.bool_or("reserve", false) {
                let ttl = j.get("ttl_ms").and_then(|v| v.as_u64());
                let r = cluster.reserve_vm(&spec, ttl, idem_of(req))?;
                return Ok(Json::obj(vec![
                    ("reservation", Json::Int(r.id as i64)),
                    ("host", Json::Int(r.host as i64)),
                    ("vm", Json::Int(r.vm_id as i64)),
                    ("expires_at_ms", Json::Int(r.expires_at_ms as i64)),
                ]));
            }
            let info = cluster.create_vm(&spec, idem_of(req))?;
            Ok(vm_json(&info))
        }
        ("DELETE", p) if p.starts_with("/vms/") => {
            let id: u64 = p
                .trim_start_matches("/vms/")
                .trim_end_matches("/migrate")
                .parse()
                .map_err(|_| AtlasError::Invalid(format!("bad vm id in {p}")))?;
            if p.ends_with("/migrate") {
                return Err(AtlasError::Invalid("use POST for migrations".into()));
            }
            cluster.delete_vm(id)?;
            Ok(Json::obj(vec![
                ("deleted", Json::Int(id as i64)),
                ("ok", Json::Bool(true)),
            ]))
        }
        ("POST", p) if p.starts_with("/vms/") && p.ends_with("/migrate") => {
            let id: u64 = p
                .trim_start_matches("/vms/")
                .trim_end_matches("/migrate")
                .parse()
                .map_err(|_| AtlasError::Invalid(format!("bad vm id in {p}")))?;
            let j = req.body_json()?;
            let to = j.get("to").and_then(|v| v.as_u64());
            let fail = j.get("fail_phase").and_then(|v| v.as_u64()).map(|v| v as u8);
            let m = cluster.migrate_vm(id, to, fail)?;
            Ok(Json::obj(vec![
                ("vm", Json::Int(m.vm as i64)),
                ("from", Json::Int(m.from as i64)),
                ("to", Json::Int(m.to as i64)),
                (
                    "phases",
                    Json::Arr(m.phases.iter().map(|p| Json::Str((*p).into())).collect()),
                ),
            ]))
        }
        ("POST", "/cluster/optimize") => {
            let j = req.body_json()?;
            let strat = j.str_or("strategy", "wmrs");
            let strategy = Strategy::from_name(&strat)
                .ok_or_else(|| AtlasError::Invalid(format!("unknown strategy '{strat}'")))?;
            let mut w = OptWeights::default();
            if let Some(wj) = j.get("weights") {
                if let Some(v) = wj.get("energy").and_then(|v| v.as_i64()) { w.energy = v as f64; }
                if let Some(v) = wj.get("migration").and_then(|v| v.as_i64()) { w.migration = v as f64; }
                if let Some(v) = wj.get("waste").and_then(|v| v.as_i64()) { w.waste = v as f64; }
                if let Some(v) = wj.get("active").and_then(|v| v.as_i64()) { w.active = v as f64; }
                if let Some(v) = wj.get("seed").and_then(|v| v.as_u64()) { w.seed = v; }
                if let Some(v) = wj.get("sa_iterations").and_then(|v| v.as_u64()) { w.sa_iterations = v; }
                if let Some(v) = wj.get("threads").and_then(|v| v.as_u64()) { w.threads = v as u32; }
            }
            let limit = j.u64_or("limit", 0) as usize;
            let want = if limit == 0 { usize::MAX } else { limit };
            let r = cluster.optimize(strategy, &w, want)?;
            let m = r.metrics;
            Ok(Json::obj(vec![
                ("strategy", Json::Str(r.strategy.into())),
                ("valid", Json::Bool(r.valid)),
                ("violations", Json::Int(r.violations as i64)),
                (
                    "metrics",
                    Json::obj(vec![
                        ("active_hosts", Json::Int(m.active_hosts as i64)),
                        ("placed_vms", Json::Int(m.placed_vms as i64)),
                        ("unplaced_vms", Json::Int(m.unplaced_vms as i64)),
                        ("migrations", Json::Int(m.migrations as i64)),
                        ("objective", Json::Num(m.objective)),
                        ("waste", Json::Num(m.waste)),
                        ("fragmentation", Json::Num(m.fragmentation)),
                        ("energy_kw", Json::Num(m.energy_kw)),
                        (
                            "utilization",
                            Json::obj(vec![
                                ("cpu", Json::Num(m.util_cpu)),
                                ("ram", Json::Num(m.util_ram)),
                                ("storage", Json::Num(m.util_storage)),
                                ("network", Json::Num(m.util_net)),
                                ("gpu", Json::Num(m.util_gpu)),
                                ("vram", Json::Num(m.util_vram)),
                            ]),
                        ),
                    ]),
                ),
                (
                    "assignments",
                    Json::Arr(
                        r.assignments
                            .iter()
                            .map(|(vm, h)| {
                                Json::obj(vec![
                                    ("vm", Json::Int(*vm as i64)),
                                    ("host_index", Json::Int(*h)),
                                ])
                            })
                            .collect(),
                    ),
                ),
            ]))
        }
        ("POST", "/cluster/validate") => {
            let j = req.body_json()?;
            let blood = j.bool_or("blood", true);
            let rep = cluster.validate(blood);
            Ok(rep.json())
        }
        ("POST", "/cluster/snapshot") => {
            let info = cluster.snapshot()?;
            Ok(Json::obj(vec![
                ("ok", Json::Bool(true)),
                ("lsn", Json::Int(info.lsn as i64)),
                ("records", Json::Int(info.records as i64)),
                ("bytes", Json::Int(info.bytes as i64)),
                ("path", Json::Str(info.path)),
                ("wal_truncated", Json::Bool(info.wal_truncated)),
            ]))
        }
        ("GET", "/events") => {
            let since = req.param("since").and_then(|v| v.parse().ok()).unwrap_or(0);
            let limit = req.param("limit").and_then(|v| v.parse().ok()).unwrap_or(100);
            Ok(cluster.events_json(since, limit))
        }
        ("GET", "/tenants") => Ok(cluster.tenants_json()),
        ("POST", "/tenants") => {
            let j = req.body_json()?;
            let t = parse_tenant(&j)?;
            let t = cluster.put_tenant(t)?;
            Ok(Json::obj(vec![
                ("id", Json::Int(t.id as i64)),
                ("quota_vcpu", Json::Int(t.quota_vcpu.min(i64::MAX as u64) as i64)),
                ("quota_vms", Json::Int(t.quota_vms as i64)),
            ]))
        }
        ("GET", "/reservations") => Ok(cluster.reservations_json()),
        ("POST", p) if p.starts_with("/reservations/") && p.ends_with("/commit") => {
            let id: u64 = p
                .trim_start_matches("/reservations/")
                .trim_end_matches("/commit")
                .parse()
                .map_err(|_| AtlasError::Invalid(format!("bad reservation id in {p}")))?;
            let info = cluster.commit_reservation(id)?;
            Ok(vm_json(&info))
        }
        ("GET", "/migrations") => Ok(cluster.migrations_json()),
        ("GET", "/policy/audit") => cluster.policy_audit(),
        ("POST", "/policy/verify") => {
            let req = Json::obj(vec![
                ("v", Json::Int(1)),
                ("op", Json::Str("verify".into())),
            ]);
            let _ = req;
            cluster.policy_verify()
        }
        _ => Err(AtlasError::NotFound(format!("{method} {path}"))),
    }
}

fn check_admit(cluster: &Arc<Cluster>, spec: &VmSpec) -> Result<(), AtlasError> {
    let st = cluster.stats();
    if st.hosts_online == 0 {
        return Err(AtlasError::Capacity("no online host".into()));
    }
    // ask Blood for every online host until one accepts
    let hosts = cluster.hosts();
    let mut reasons: Vec<String> = Vec::new();
    for h in hosts.iter().filter(|h| h.spec.state.schedulable()) {
        match cluster.policy_admit(spec, h.spec.id) {
            Ok(v) => {
                if v.bool_or("ok", false) {
                    return Ok(());
                }
                if let Some(arr) = v.get("violations").and_then(|x| x.as_arr()) {
                    for x in arr {
                        if let Some(s) = x.as_str() {
                            reasons.push(s.to_string());
                        }
                    }
                }
            }
            Err(e) => return Err(e),
        }
    }
    Err(AtlasError::Capacity(format!(
        "blood admission rejected the request: {}",
        reasons.join("; ")
    )))
}

pub fn vm_json(v: &VmInfo) -> Json {
    Json::obj(vec![
        ("id", Json::Int(v.id as i64)),
        ("tenant", Json::Int(v.tenant as i64)),
        (
            "host",
            match v.host {
                Some(h) => Json::Int(h as i64),
                None => Json::Null,
            },
        ),
        ("state", Json::Str(vm_state_name(v.state).into())),
        ("cpu_min", Json::Int(v.spec.cpu_min as i64)),
        ("cpu_max", Json::Int(v.spec.cpu_max as i64)),
        ("ram_min_mb", Json::Int(v.spec.ram_min_mb as i64)),
        ("ram_max_mb", Json::Int(v.spec.ram_max_mb as i64)),
    ])
}

// ------------------------------------------------------------------ tiny test client

/// Minimal HTTP/1.1 client used by the acceptance tests and the CLI.
pub fn http_request(
    addr: &str,
    method: &str,
    path: &str,
    body: Option<&str>,
    headers: &[(&str, &str)],
) -> std::io::Result<(u16, String)> {
    let mut stream = TcpStream::connect(addr)?;
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    let payload = body.unwrap_or("");
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        payload.len()
    );
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(payload);
    stream.write_all(req.as_bytes())?;
    stream.flush()?;
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf)?;
    let text = String::from_utf8_lossy(&buf).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((text.as_str(), ""));
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    Ok((status, body.to_string()))
}
