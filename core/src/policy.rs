use crate::types::{Host, Quota, Reservation, Vm};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

pub const POLICY_PROTOCOL_VERSION: u64 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyError {
    MissingBinary(String),
    Spawn(String),
    Io(String),
    Protocol(String),
    Json(String),
}

impl std::fmt::Display for PolicyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingBinary(p) => write!(f, "policy binary not found at {}", p),
            Self::Spawn(s) => write!(f, "policy spawn failed: {}", s),
            Self::Io(s) => write!(f, "policy io: {}", s),
            Self::Protocol(s) => write!(f, "policy protocol: {}", s),
            Self::Json(s) => write!(f, "policy json: {}", s),
        }
    }
}
impl std::error::Error for PolicyError {}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct PolicyReply {
    #[serde(default)]
    pub v: u64,
    #[serde(default)]
    pub op: String,
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub verdict: String,
    #[serde(default)]
    pub reasons: Vec<String>,
    #[serde(default)]
    pub checks: u64,
    #[serde(default)]
    pub mismatches: u64,
}

impl PolicyReply {
    pub fn is_ok(&self) -> bool {
        self.ok && matches!(self.verdict.as_str(), "ok" | "valid" | "consistent" | "allow")
    }
    pub fn is_verdict(&self, v: &str) -> bool {
        self.verdict == v
    }
}

pub fn find_policy_bin() -> Option<PathBuf> {
    let candidates: Vec<PathBuf> = {
        let mut c = Vec::new();
        if let Ok(p) = std::env::var("ATLAS_POLICY_BIN") {
            if !p.is_empty() {
                c.push(PathBuf::from(p));
            }
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                c.push(dir.join("atlas_policy"));
                c.push(dir.parent().map(|p| p.join("policy/target/atlas_policy")).unwrap_or_default());
            }
        }
        if let Ok(manifest) = std::env::var("CARGO_MANIFEST_DIR") {
            let root = PathBuf::from(manifest);
            c.push(root.join("../policy/target/atlas_policy"));
            if let Some(parent) = root.parent() {
                c.push(parent.join("policy/target/atlas_policy"));
                c.push(parent.join("policy/atlas_policy"));
            }
        }
        if let Ok(cwd) = std::env::current_dir() {
            c.push(cwd.join("policy/target/atlas_policy"));
            c.push(cwd.join("../policy/target/atlas_policy"));
            c.push(cwd.join("atlas_policy"));
        }
        c
    };
    candidates.into_iter().find(|p| p.is_file())
}

pub struct PolicyClient {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    requests: u64,
}

impl PolicyClient {
    pub fn spawn(bin: &Path) -> Result<Self, PolicyError> {
        if !bin.is_file() {
            return Err(PolicyError::MissingBinary(bin.display().to_string()));
        }
        let mut child = Command::new(bin)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| PolicyError::Spawn(e.to_string()))?;
        let stdin = child.stdin.take().ok_or_else(|| PolicyError::Spawn("no stdin".into()))?;
        let stdout = child.stdout.take().ok_or_else(|| PolicyError::Spawn("no stdout".into()))?;
        Ok(Self {
            child,
            stdin: Some(stdin),
            stdout: BufReader::new(stdout),
            requests: 0,
        })
    }

    pub fn discover() -> Result<Self, PolicyError> {
        let bin = find_policy_bin()
            .ok_or_else(|| PolicyError::MissingBinary("search path".into()))?;
        Self::spawn(&bin)
    }

    pub fn request_count(&self) -> u64 {
        self.requests
    }

    pub fn request(&mut self, req: &Value) -> Result<PolicyReply, PolicyError> {
        let line = serde_json::to_string(req).map_err(|e| PolicyError::Json(e.to_string()))?;
        if line.contains('\n') {
            return Err(PolicyError::Protocol("request contains newline".into()));
        }
        let stdin = self.stdin.as_mut().ok_or_else(|| PolicyError::Io("stdin closed".into()))?;
        stdin
            .write_all(line.as_bytes())
            .and_then(|_| stdin.write_all(b"\n"))
            .and_then(|_| stdin.flush())
            .map_err(|e| PolicyError::Io(e.to_string()))?;
        let mut resp = String::new();
        let n = self
            .stdout
            .read_line(&mut resp)
            .map_err(|e| PolicyError::Io(e.to_string()))?;
        if n == 0 {
            return Err(PolicyError::Protocol("daemon closed stdout".into()));
        }
        self.requests += 1;
        serde_json::from_str(&resp)
            .map_err(|e| PolicyError::Json(format!("{}: {}", e, resp.trim())))
    }

    pub fn ping(&mut self) -> Result<PolicyReply, PolicyError> {
        self.request(&json!({ "v": POLICY_PROTOCOL_VERSION, "op": "ping" }))
    }

    pub fn version(&mut self) -> Result<PolicyReply, PolicyError> {
        self.request(&json!({ "v": POLICY_PROTOCOL_VERSION, "op": "version" }))
    }

    pub fn validate_state(&mut self, state: &Value) -> Result<PolicyReply, PolicyError> {
        self.request(&json!({
            "v": POLICY_PROTOCOL_VERSION,
            "op": "validate",
            "state": state
        }))
    }

    pub fn audit_state(&mut self, state: &Value) -> Result<PolicyReply, PolicyError> {
        self.request(&json!({
            "v": POLICY_PROTOCOL_VERSION,
            "op": "audit",
            "state": state
        }))
    }

    pub fn validate_quota(&mut self, state: &Value) -> Result<PolicyReply, PolicyError> {
        self.request(&json!({
            "v": POLICY_PROTOCOL_VERSION,
            "op": "validate_quota",
            "state": state
        }))
    }

    pub fn admit(&mut self, state: &Value, vm: &Value) -> Result<PolicyReply, PolicyError> {
        self.request(&json!({
            "v": POLICY_PROTOCOL_VERSION,
            "op": "admit",
            "state": state,
            "vm": vm
        }))
    }

    pub fn validate_migration(&mut self, state: &Value, plan: &Value) -> Result<PolicyReply, PolicyError> {
        self.request(&json!({
            "v": POLICY_PROTOCOL_VERSION,
            "op": "validate_migration",
            "state": state,
            "plan": plan
        }))
    }
}

impl Drop for PolicyClient {
    fn drop(&mut self) {
        self.stdin.take();
        let _ = self.child.wait();
    }
}

pub struct PolicyStateInput<'a> {
    pub hosts: &'a BTreeMap<u64, Host>,
    pub vms: &'a BTreeMap<u64, Vm>,
    pub reservations: &'a BTreeMap<u64, Reservation>,
    pub quotas: &'a BTreeMap<String, Quota>,
}

fn u64_array(v: &[u64]) -> Value {
    Value::Array(v.iter().map(|x| json!(x)).collect())
}

pub fn build_policy_state(input: &PolicyStateInput<'_>) -> Value {
    let mut hosts_v = Vec::new();
    for h in input.hosts.values() {
        hosts_v.push(json!({
            "id": h.id,
            "threads": h.threads,
            "ram_mb": h.ram_mb,
            "storage_gb": h.storage_gb,
            "net_mbps": h.net_mbps,
            "gpu_count": h.gpu_count,
            "vram_mb": h.vram_mb,
            "numa_nodes": h.numa_count(),
            "online": h.is_online(),
            "failure_domain": h.failure_domain,
        }));
    }
    let mut vms_v = Vec::new();
    let mut placed_vms = 0u64;
    let mut used_cpu_milli = 0u64;
    let mut used_ram_scaled = 0u64;
    let mut used_storage = 0u64;
    let mut active_hosts: std::collections::BTreeSet<u64> = std::collections::BTreeSet::new();
    for v in input.vms.values() {
        let host_id = v.host_id.unwrap_or(0);
        vms_v.push(json!({
            "id": v.id,
            "tenant": v.tenant,
            "priority": v.priority,
            "state": v.state.to_u64(),
            "host_id": host_id,
            "vcpu": v.resources.vcpu_max,
            "ram_mb": v.resources.ram_max_mb,
            "storage_gb": v.resources.storage_gb,
            "net_mbps": v.resources.net_mbps,
            "gpu": v.resources.gpu,
            "vram_mb": v.resources.vram_mb,
            "overcommit": v.overcommit.to_u8(),
            "numa_strict": v.numa_strict,
            "numa_node": v.numa_node.map(|n| n as i64).unwrap_or(-1),
            "affinity": u64_array(&v.affinity),
            "anti_affinity": u64_array(&v.anti_affinity),
        }));
        if v.state.is_active() {
            placed_vms += 1;
            let d = v.demand();
            used_cpu_milli += d.cpu_milli;
            used_ram_scaled += d.ram_scaled;
            used_storage += d.storage_gb;
            if let Some(hid) = v.host_id {
                active_hosts.insert(hid);
            }
        }
    }
    let mut quotas_v = Vec::new();
    for q in input.quotas.values() {
        quotas_v.push(json!({
            "tenant": q.tenant,
            "max_vms": q.max_vms,
            "max_vcpu": q.max_vcpu,
            "max_ram_mb": q.max_ram_mb,
            "max_storage_gb": q.max_storage_gb,
            "max_gpu": q.max_gpu,
        }));
    }
    let mut res_v = Vec::new();
    for r in input.reservations.values() {
        res_v.push(json!({
            "id": r.id,
            "vm_id": r.vm_id,
            "host_id": r.host_id,
            "vcpu": r.vcpu,
            "ram_mb": r.ram_mb,
            "storage_gb": r.storage_gb,
            "net_mbps": r.net_mbps,
            "gpu": r.gpu,
            "vram_mb": r.vram_mb,
            "overcommit": r.overcommit.to_u8(),
            "pending": true,
        }));
    }
    json!({
        "hosts": hosts_v,
        "vms": vms_v,
        "quotas": quotas_v,
        "reservations": res_v,
        "reported": {
            "total_hosts": input.hosts.len(),
            "total_vms": input.vms.len(),
            "active_hosts": active_hosts.len(),
            "placed_vms": placed_vms,
            "pending_reservations": input.reservations.len(),
            "total_used_cpu": used_cpu_milli as f64 / 1000.0,
            "total_used_ram_mb": used_ram_scaled as f64 / 3.0,
            "total_used_storage_gb": used_storage as f64,
        }
    })
}

pub fn proposed_vm_json(vm: &Vm) -> Value {
    json!({
        "id": vm.id,
        "tenant": vm.tenant,
        "priority": vm.priority,
        "vcpu": vm.resources.vcpu_max,
        "ram_mb": vm.resources.ram_max_mb,
        "storage_gb": vm.resources.storage_gb,
        "net_mbps": vm.resources.net_mbps,
        "gpu": vm.resources.gpu,
        "vram_mb": vm.resources.vram_mb,
        "overcommit": vm.overcommit.to_u8(),
        "numa_strict": vm.numa_strict,
        "numa_node": vm.numa_node.map(|n| n as i64).unwrap_or(-1),
        "affinity": u64_array(&vm.affinity),
        "anti_affinity": u64_array(&vm.anti_affinity),
    })
}

pub fn migration_plan_json(moves: &[(u64, u64, u64)]) -> Value {
    let arr: Vec<Value> = moves
        .iter()
        .map(|(vm, from, to)| json!({ "vm_id": vm, "from_host_id": from, "to_host_id": to }))
        .collect();
    json!({ "moves": arr })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{HostState, OvercommitPolicy, VmResources, VmState};
    use std::collections::BTreeMap;

    fn test_host(id: u64) -> Host {
        let mut h = Host::default();
        h.id = id;
        h.threads = 8;
        h.physical_cpus = 4;
        h.ram_mb = 32768;
        h.storage_gb = 1000;
        h.net_mbps = 10000;
        h.name = format!("h{}", id);
        h
    }

    fn test_vm(id: u64, host: u64, tenant: &str) -> Vm {
        let mut v = Vm::default();
        v.id = id;
        v.tenant = tenant.into();
        v.state = VmState::Running;
        v.host_id = Some(host);
        v.resources = VmResources {
            vcpu_min: 4,
            vcpu_max: 4,
            ram_min_mb: 8192,
            ram_max_mb: 8192,
            storage_gb: 100,
            net_mbps: 1000,
            gpu: 0,
            vram_mb: 0,
        };
        v
    }

    fn build_state(hosts: &BTreeMap<u64, Host>, vms: &BTreeMap<u64, Vm>, quotas: &BTreeMap<String, Quota>, res: &BTreeMap<u64, Reservation>) -> Value {
        build_policy_state(&PolicyStateInput { hosts, vms, reservations: res, quotas })
    }

    fn require_client() -> PolicyClient {
        match PolicyClient::discover() {
            Ok(c) => c,
            Err(e) => panic!("policy daemon required for tests: {}", e),
        }
    }

    #[test]
    fn client_ping_and_version() {
        let mut c = require_client();
        let p = c.ping().unwrap();
        assert!(p.ok && p.verdict == "ok" && p.v == 1);
        let v = c.version().unwrap();
        assert!(v.ok && v.reasons.iter().any(|r| r.contains("atlas-policy/1")));
        assert_eq!(c.request_count(), 2);
    }

    #[test]
    fn client_rejects_unknown_op_and_version() {
        let mut c = require_client();
        let r = c.request(&json!({"v": 1, "op": "bogus"})).unwrap();
        assert!(!r.ok && r.verdict == "error" && r.reasons.contains(&"protocol.unknown_op".to_string()));
        let r2 = c.request(&json!({"v": 77, "op": "ping"})).unwrap();
        assert!(!r2.ok && r2.reasons.contains(&"protocol.version".to_string()));
        let r3 = c.request(&json!({"v": 1, "op": "validate"})).unwrap();
        assert!(r3.reasons.contains(&"protocol.state".to_string()));
    }

    #[test]
    fn client_validate_valid_state() {
        let mut c = require_client();
        let mut hosts = BTreeMap::new();
        hosts.insert(1u64, test_host(1));
        let mut vms = BTreeMap::new();
        vms.insert(10u64, test_vm(10, 1, "t1"));
        let quotas = BTreeMap::new();
        let res = BTreeMap::new();
        let state = build_state(&hosts, &vms, &quotas, &res);
        let r = c.validate_state(&state).unwrap();
        assert!(r.is_ok());
        assert_eq!(r.verdict, "valid");
        assert!(r.checks > 0);
    }

    #[test]
    fn client_validate_detects_invalid_host_usage() {
        let mut c = require_client();
        let mut hosts = BTreeMap::new();
        hosts.insert(1u64, test_host(1));
        let mut vms = BTreeMap::new();
        vms.insert(10u64, test_vm(10, 1, "t1"));
        let mut v2 = test_vm(11, 1, "t2");
        v2.resources.vcpu_max = 8;
        v2.resources.vcpu_min = 8;
        v2.resources.ram_max_mb = 16384;
        v2.resources.ram_min_mb = 16384;
        vms.insert(11u64, v2);
        let state = build_state(&hosts, &vms, &BTreeMap::new(), &BTreeMap::new());
        let r = c.validate_state(&state).unwrap();
        assert!(!r.ok);
        assert!(r.reasons.contains(&"host.capacity.exceeded".to_string()));
    }

    #[test]
    fn client_audit_detects_reported_mismatch() {
        let mut c = require_client();
        let mut hosts = BTreeMap::new();
        hosts.insert(1u64, test_host(1));
        let mut vms = BTreeMap::new();
        vms.insert(10u64, test_vm(10, 1, "t1"));
        let mut state = build_state(&hosts, &vms, &BTreeMap::new(), &BTreeMap::new());
        state["reported"]["total_vms"] = json!(999);
        state["reported"]["total_used_cpu"] = json!(12.5);
        let r = c.audit_state(&state).unwrap();
        assert!(!r.ok);
        assert_eq!(r.verdict, "inconsistent");
        assert!(r.mismatches >= 2);
        assert!(r.reasons.iter().any(|x| x.starts_with("reported.mismatch")));
    }

    #[test]
    fn client_admission_quota_and_references() {
        let mut c = require_client();
        let mut hosts = BTreeMap::new();
        hosts.insert(1u64, test_host(1));
        let mut vms = BTreeMap::new();
        vms.insert(10u64, test_vm(10, 1, "t1"));
        let mut quotas = BTreeMap::new();
        quotas.insert("t1".into(), Quota {
            tenant: "t1".into(),
            max_vms: 1,
            max_vcpu: 8,
            max_ram_mb: 65536,
            max_storage_gb: 2000,
            max_gpu: 1,
        });
        let state = build_state(&hosts, &vms, &quotas, &BTreeMap::new());
        let mut proposed = test_vm(20, 0, "t1");
        proposed.state = VmState::Pending;
        proposed.host_id = None;
        proposed.resources.vcpu_max = 2;
        proposed.resources.vcpu_min = 2;
        proposed.resources.ram_max_mb = 4096;
        proposed.resources.ram_min_mb = 4096;
        let r = c.admit(&state, &proposed_vm_json(&proposed)).unwrap();
        assert!(!r.ok && r.verdict == "deny");
        assert!(r.reasons.contains(&"quota.exceeded.vms".to_string()));
        quotas.get_mut("t1").unwrap().max_vms = 3;
        let state2 = build_state(&hosts, &vms, &quotas, &BTreeMap::new());
        let r2 = c.admit(&state2, &proposed_vm_json(&proposed)).unwrap();
        assert!(r2.is_ok() && r2.verdict == "allow");
    }

    #[test]
    fn client_migration_validation_valid_and_invalid() {
        let mut c = require_client();
        let mut hosts = BTreeMap::new();
        hosts.insert(1u64, test_host(1));
        hosts.insert(2u64, test_host(2));
        let mut vms = BTreeMap::new();
        vms.insert(10u64, test_vm(10, 1, "t1"));
        let state = build_state(&hosts, &vms, &BTreeMap::new(), &BTreeMap::new());
        let ok_plan = migration_plan_json(&[(10, 1, 2)]);
        let r = c.validate_migration(&state, &ok_plan).unwrap();
        assert!(r.is_ok() && r.verdict == "valid");
        let same_plan = migration_plan_json(&[(10, 1, 1)]);
        let r2 = c.validate_migration(&state, &same_plan).unwrap();
        assert!(!r2.ok && r2.reasons.contains(&"migration.same_host".to_string()));
    }

    #[test]
    fn client_quota_validation() {
        let mut c = require_client();
        let mut hosts = BTreeMap::new();
        hosts.insert(1u64, test_host(1));
        let mut vms = BTreeMap::new();
        vms.insert(10u64, test_vm(10, 1, "t1"));
        let mut quotas = BTreeMap::new();
        quotas.insert("t1".into(), Quota {
            tenant: "t1".into(),
            max_vms: 0,
            max_vcpu: 0,
            max_ram_mb: 0,
            max_storage_gb: 0,
            max_gpu: 0,
        });
        let state = build_state(&hosts, &vms, &quotas, &BTreeMap::new());
        let r = c.validate_quota(&state).unwrap();
        assert!(!r.ok && r.reasons.contains(&"quota.exceeded.vms".to_string()));
    }

    #[test]
    fn client_builder_reported_counts_match() {
        let mut hosts = BTreeMap::new();
        hosts.insert(1u64, test_host(1));
        hosts.insert(2u64, test_host(2));
        let mut vms = BTreeMap::new();
        vms.insert(10u64, test_vm(10, 1, "t1"));
        let mut v2 = test_vm(11, 2, "t1");
        v2.overcommit = OvercommitPolicy::Conservative;
        vms.insert(11u64, v2);
        let mut res = BTreeMap::new();
        let mut r = Reservation::default();
        r.id = 1;
        r.host_id = 2;
        r.vcpu = 1;
        r.ram_mb = 1024;
        res.insert(1u64, r);
        let state = build_state(&hosts, &vms, &BTreeMap::new(), &res);
        assert_eq!(state["reported"]["total_hosts"], json!(2));
        assert_eq!(state["reported"]["total_vms"], json!(2));
        assert_eq!(state["reported"]["placed_vms"], json!(2));
        assert_eq!(state["reported"]["active_hosts"], json!(2));
        assert_eq!(state["reported"]["pending_reservations"], json!(1));
        assert_eq!(state["reported"]["total_used_cpu"], json!(7.2));
    }

    #[test]
    fn client_multiple_requests_persistent_process() {
        let mut c = require_client();
        for i in 0..20 {
            let r = c.ping().unwrap();
            assert!(r.ok, "ping {} failed", i);
        }
        assert_eq!(c.request_count(), 20);
    }

    #[test]
    fn client_spawn_missing_binary_errors() {
        let e = PolicyClient::spawn(Path::new("/nonexistent/atlas_policy"));
        assert!(matches!(e, Err(PolicyError::MissingBinary(_))));
    }

    #[test]
    fn client_builder_rejects_nonactive_vm_reported() {
        let mut hosts = BTreeMap::new();
        hosts.insert(1u64, test_host(1));
        let mut vms = BTreeMap::new();
        let mut v = test_vm(10, 0, "t1");
        v.state = VmState::Stopped;
        v.host_id = None;
        vms.insert(10u64, v);
        let state = build_state(&hosts, &vms, &BTreeMap::new(), &BTreeMap::new());
        assert_eq!(state["reported"]["placed_vms"], json!(0));
        assert_eq!(state["reported"]["active_hosts"], json!(0));
        assert_eq!(state["reported"]["total_vms"], json!(1));
    }

    #[test]
    fn host_state_serialization_smoke() {
        let mut h = test_host(3);
        h.state = HostState::Draining;
        let s = serde_json::to_string(&h).unwrap();
        assert!(s.contains("\"draining\""));
    }
}
