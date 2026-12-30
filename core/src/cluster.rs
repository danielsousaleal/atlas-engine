use crate::allocator::PageAllocator;
use crate::optimizer::{self, AtlasOptHost, AtlasOptOptions, AtlasOptMetrics, OptStrategy, OptVmSpec};
use crate::policy::{
    build_policy_state, migration_plan_json, proposed_vm_json, PolicyClient, PolicyReply,
    PolicyStateInput,
};
use crate::types::*;
use crate::wal::{
    analyze_transactions, read_snapshot, write_snapshot, SnapshotInfo, Wal, REC_ABORT,
    REC_BEGIN, REC_COMMIT, REC_PHASE,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const EVENT_CAP: usize = 5000;
const RES_W: [f64; 6] = [0.25, 0.25, 0.10, 0.10, 0.15, 0.15];

#[derive(Clone, Debug)]
pub struct ClusterConfig {
    pub data_dir: PathBuf,
    pub page_mb: u64,
    pub wal_sync: bool,
    pub use_policy: bool,
    pub policy_bin: Option<PathBuf>,
    pub reservation_ttl_ms: u64,
    pub expiry_tick_ms: u64,
    pub snapshot_interval_ms: Option<u64>,
    pub crash_phase: Option<String>,
    pub scheduler_workers: usize,
}

impl ClusterConfig {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            page_mb: 64,
            wal_sync: true,
            use_policy: false,
            policy_bin: None,
            reservation_ttl_ms: 30_000,
            expiry_tick_ms: 25,
            snapshot_interval_ms: None,
            crash_phase: None,
            scheduler_workers: 2,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Counters {
    pub rejected_ops: u64,
    pub migrations_total: u64,
    pub failures: u64,
    pub recoveries: u64,
    pub reservations_expired: u64,
    pub operations_total: u64,
    pub validations_total: u64,
}

#[derive(Debug, Clone)]
pub enum ClusterError {
    Invalid(String),
    NotFound(String),
    Conflict(String),
    Capacity(String),
    Quota(String),
    PolicyDenied(Vec<String>),
    Policy(String),
    Optimizer(String),
    Io(String),
    Wal(String),
    Corruption(String),
    FaultInjected { phase: String },
}

impl ClusterError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Invalid(_) => "invalid",
            Self::NotFound(_) => "not_found",
            Self::Conflict(_) => "conflict",
            Self::Capacity(_) => "capacity",
            Self::Quota(_) => "quota",
            Self::PolicyDenied(_) => "policy_denied",
            Self::Policy(_) => "policy_error",
            Self::Optimizer(_) => "optimizer_error",
            Self::Io(_) => "io",
            Self::Wal(_) => "wal",
            Self::Corruption(_) => "corruption",
            Self::FaultInjected { .. } => "fault_injected",
        }
    }
    pub fn message(&self) -> String {
        match self {
            Self::Invalid(s)
            | Self::NotFound(s)
            | Self::Conflict(s)
            | Self::Capacity(s)
            | Self::Quota(s)
            | Self::Policy(s)
            | Self::Optimizer(s)
            | Self::Io(s)
            | Self::Wal(s)
            | Self::Corruption(s) => s.clone(),
            Self::PolicyDenied(r) => format!("denied by policy: {}", r.join(",")),
            Self::FaultInjected { phase } => format!("injected fault at phase {}", phase),
        }
    }
    pub fn http_status(&self) -> u16 {
        match self {
            Self::Invalid(_) => 400,
            Self::NotFound(_) => 404,
            Self::Conflict(_) | Self::Capacity(_) | Self::Quota(_) | Self::PolicyDenied(_) => 409,
            Self::Optimizer(_) => 400,
            Self::FaultInjected { .. } => 500,
            Self::Policy(_) | Self::Io(_) | Self::Wal(_) | Self::Corruption(_) => 500,
        }
    }
}

impl std::fmt::Display for ClusterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code(), self.message())
    }
}
impl std::error::Error for ClusterError {}

#[derive(Debug, Clone)]
pub struct CreateOutcome {
    pub vm: Vm,
    pub created: bool,
    pub replayed: bool,
}

#[derive(Debug, Clone)]
pub struct DeleteOutcome {
    pub deleted: bool,
    pub vm_id: u64,
}

#[derive(Debug, Clone)]
pub struct MigrationOutcome {
    pub vm_id: u64,
    pub from_host_id: u64,
    pub to_host_id: u64,
    pub tx_id: u64,
    pub already_there: bool,
    pub cleanup_deferred: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlanEntry {
    pub vm_id: u64,
    pub current_host_id: u64,
    pub target_host_id: u64,
    pub action: String,
}

#[derive(Debug, Clone)]
pub struct OptimizeOutcome {
    pub strategy: String,
    pub metrics: AtlasOptMetrics,
    pub plan: Vec<PlanEntry>,
    pub blood: Option<PolicyReply>,
    pub applied: usize,
    pub apply_errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RecoveryReport {
    pub snapshot_loaded: bool,
    pub snapshot_lsn: u64,
    pub records_scanned: usize,
    pub commits_applied: usize,
    pub incomplete_tail: bool,
    pub corrupted: bool,
    pub rolled_back_migrations: usize,
    pub cleanup_rolled_forward: usize,
    pub incomplete_transactions: usize,
    pub recovered_events: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
enum Command {
    AddHost { host: Host },
    RemoveHost { id: u64 },
    CreateVm { vm: Vm },
    DeleteVm { id: u64 },
    UpdateVmHost { vm_id: u64, to_host_id: u64, history: HistoryEntry },
    SetQuota { quota: Quota },
    Reserve { reservation: Reservation },
    ReleaseReservation { id: u64 },
    ExpireReservation { id: u64 },
    RecordIdempotency { key: String, record: IdempotencyRecord },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SnapshotData {
    hosts: BTreeMap<u64, Host>,
    vms: BTreeMap<u64, Vm>,
    reservations: BTreeMap<u64, Reservation>,
    quotas: BTreeMap<String, Quota>,
    idempotency: BTreeMap<String, IdempotencyRecord>,
    events: Vec<Event>,
    counters: Counters,
    next_host_id: u64,
    next_vm_id: u64,
    next_reservation_id: u64,
    next_event_id: u64,
    next_tx_id: u64,
    last_lsn: u64,
}

struct State {
    hosts: BTreeMap<u64, Host>,
    vms: BTreeMap<u64, Vm>,
    reservations: BTreeMap<u64, Reservation>,
    quotas: BTreeMap<String, Quota>,
    idempotency: BTreeMap<String, IdempotencyRecord>,
    events: VecDeque<Event>,
    allocators: HashMap<u64, PageAllocator>,
    next_host_id: u64,
    next_vm_id: u64,
    next_reservation_id: u64,
    next_event_id: u64,
    next_tx_id: u64,
    last_lsn: u64,
    counters: Counters,
}

impl State {
    fn new() -> Self {
        Self {
            hosts: BTreeMap::new(),
            vms: BTreeMap::new(),
            reservations: BTreeMap::new(),
            quotas: BTreeMap::new(),
            idempotency: BTreeMap::new(),
            events: VecDeque::new(),
            allocators: HashMap::new(),
            next_host_id: 1,
            next_vm_id: 1,
            next_reservation_id: 1,
            next_event_id: 1,
            next_tx_id: 1,
            last_lsn: 0,
            counters: Counters::default(),
        }
    }

    fn push_event(&mut self, kind: &str, detail: String) {
        let id = self.next_event_id;
        self.next_event_id += 1;
        if self.events.len() >= EVENT_CAP {
            self.events.pop_front();
        }
        self.events.push_back(Event { id, ts_ms: now_ms(), kind: kind.to_string(), detail });
    }

    fn next_tx(&mut self) -> u64 {
        let tx = self.next_tx_id;
        self.next_tx_id = self.next_tx_id.wrapping_add(1).max(1);
        tx
    }
}

struct ClusterInner {
    cfg: ClusterConfig,
    state: Mutex<State>,
    wal: Mutex<Wal>,
    policy: Mutex<Option<PolicyClient>>,
    scheduler: Mutex<crate::scheduler::TaskScheduler>,
    stop: AtomicBool,
    report: Mutex<RecoveryReport>,
    opened_at: Instant,
    last_snapshot_ms: AtomicU64,
}

impl Drop for ClusterInner {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

#[derive(Clone)]
pub struct Cluster {
    inner: Arc<ClusterInner>,
}

fn lock_state(inner: &ClusterInner) -> std::sync::MutexGuard<'_, State> {
    inner.state.lock().unwrap_or_else(|e| e.into_inner())
}

fn lock_wal(inner: &ClusterInner) -> std::sync::MutexGuard<'_, Wal> {
    inner.wal.lock().unwrap_or_else(|e| e.into_inner())
}

fn lock_policy(inner: &ClusterInner) -> std::sync::MutexGuard<'_, Option<PolicyClient>> {
    inner.policy.lock().unwrap_or_else(|e| e.into_inner())
}

fn pages_for_ram(ram_mb: u64, page_mb: u64) -> u64 {
    let page_mb = page_mb.max(1);
    (ram_mb.saturating_add(page_mb - 1) / page_mb).max(1)
}

fn host_usage_milli(state: &State, host_id: u64) -> ResourceDemand {
    let mut u = ResourceDemand::default();
    for v in state.vms.values() {
        if v.state.is_active() && v.host_id == Some(host_id) {
            u.add(&v.demand());
        }
    }
    for r in state.reservations.values() {
        if r.host_id == host_id {
            u.add(&r.demand());
        }
    }
    u
}

fn node_usage_milli(state: &State, host_id: u64, node: u32) -> (u64, u64) {
    let mut cpu = 0u64;
    let mut ram = 0u64;
    for v in state.vms.values() {
        if v.state.is_active()
            && v.host_id == Some(host_id)
            && v.numa_strict
            && v.numa_node == Some(node)
        {
            let d = v.demand();
            cpu += d.cpu_milli;
            ram += d.ram_scaled;
        }
    }
    (cpu, ram)
}

fn demand_fits(host: &Host, used: &ResourceDemand, d: &ResourceDemand) -> bool {
    let mut total = *used;
    total.add(d);
    total.fits_host(host)
}

fn numa_fits(state: &State, host: &Host, d: &ResourceDemand, strict: bool, node: Option<u32>) -> bool {
    if !strict {
        return true;
    }
    let node = match node {
        Some(n) => n,
        None => return false,
    };
    let k = host.numa_count() as u64;
    if k == 0 || (node as u64) >= k {
        return false;
    }
    let (node_cpu, node_ram) = node_usage_milli(state, host.id, node);
    (node_cpu + d.cpu_milli) * k <= host.threads as u64 * 1000
        && (node_ram + d.ram_scaled) * k <= host.ram_mb * 3
}

fn anti_allows(state: &State, host_id: u64, vm_id: u64, anti: &[u64]) -> bool {
    for other in state.vms.values() {
        if !other.state.is_active() || other.host_id != Some(host_id) {
            continue;
        }
        if other.id == vm_id {
            continue;
        }
        if vm_id != 0 && other.anti_affinity.contains(&vm_id) {
            return false;
        }
        if anti.contains(&other.id) {
            return false;
        }
    }
    true
}

fn affinity_host(state: &State, affinity: &[u64], exclude_vm: u64) -> Result<Option<u64>, ClusterError> {
    if affinity.is_empty() {
        return Ok(None);
    }
    let mut host: Option<u64> = None;
    for &peer in affinity {
        if peer == exclude_vm {
            return Err(ClusterError::Conflict("affinity references self".into()));
        }
        let vm = state.vms.get(&peer).ok_or_else(|| {
            ClusterError::Conflict(format!("affinity peer {} not found", peer))
        })?;
        if !vm.state.is_active() {
            return Err(ClusterError::Conflict(format!("affinity peer {} inactive", peer)));
        }
        let ph = vm.host_id.ok_or_else(|| ClusterError::Conflict(format!("affinity peer {} unplaced", peer)))?;
        match host {
            None => host = Some(ph),
            Some(h) if h != ph => {
                return Err(ClusterError::Conflict("affinity peers on different hosts".into()))
            }
            _ => {}
        }
    }
    Ok(host)
}

fn query_host_fit(state: &State, host: &Host, vm: &Vm, vm_id: u64) -> bool {
    if !host.is_online() {
        return false;
    }
    let used = host_usage_milli(state, host.id);
    let demand = vm.demand();
    if !demand_fits(host, &used, &demand) {
        return false;
    }
    if !anti_allows(state, host.id, vm_id, &vm.anti_affinity) {
        return false;
    }
    if !numa_fits(state, host, &demand, vm.numa_strict, vm.numa_node) {
        return false;
    }
    true
}

fn score_host_choice(state: &State, host: &Host, vm: &Vm) -> f64 {
    let used = host_usage_milli(state, host.id);
    let used_units = [
        used.cpu_milli as f64 / 1000.0,
        used.ram_scaled as f64 / 3.0,
        used.storage_gb as f64,
        used.net_mbps as f64,
        used.gpu as f64,
        used.vram_mb as f64,
    ];
    let d_units = vm.resources.demand_units(vm.overcommit);
    let caps = host.capacity_units();
    let mut score = 0.0;
    let mut wsum = 0.0;
    for r in 0..6 {
        if caps[r] > 0.0 {
            let rem = caps[r] - used_units[r] - d_units[r];
            let free_frac = (rem / caps[r]).clamp(0.0, 1.0);
            score += RES_W[r] * free_frac;
            wsum += RES_W[r];
        }
    }
    if wsum > 0.0 {
        score /= wsum;
    }
    let active = state.vms.values().any(|v| v.state.is_active() && v.host_id == Some(host.id))
        || state.reservations.values().any(|r| r.host_id == host.id);
    if !active {
        score += 0.0001;
    }
    score
}

fn select_host_for_vm(state: &State, vm: &Vm, vm_id: u64, requested: Option<u64>) -> Result<u64, ClusterError> {
    let affinity = affinity_host(state, &vm.affinity, vm_id)?;
    let mut candidates: Vec<&Host> = Vec::new();
    match (requested, affinity) {
        (Some(req), Some(aff)) if req != aff => {
            return Err(ClusterError::Conflict("affinity and requested host conflict".into()))
        }
        (Some(req), _) => {
            let h = state.hosts.get(&req).ok_or_else(|| ClusterError::NotFound(format!("host {} not found", req)))?;
            candidates.push(h);
        }
        (None, Some(aff)) => {
            let h = state.hosts.get(&aff).ok_or_else(|| ClusterError::NotFound(format!("host {} not found", aff)))?;
            candidates.push(h);
        }
        (None, None) => {
            for h in state.hosts.values() {
                candidates.push(h);
            }
        }
    }
    let mut best: Option<(f64, u64)> = None;
    for h in candidates {
        if query_host_fit(state, h, vm, vm_id) {
            let sc = score_host_choice(state, h, vm);
            match best {
                None => best = Some((sc, h.id)),
                Some((bs, bid)) if sc < bs - 1e-12 || ((sc - bs).abs() <= 1e-12 && h.id < bid) => {
                    best = Some((sc, h.id))
                }
                _ => {}
            }
        }
    }
    best.map(|(_, id)| id).ok_or_else(|| {
        if vm.affinity.is_empty() {
            ClusterError::Capacity("no host with capacity for requested VM".into())
        } else {
            ClusterError::Capacity("affinity host does not fit requested VM".into())
        }
    })
}

fn alloc_pages(state: &mut State, host_id: u64, ram_mb: u64, page_mb: u64) -> Result<u64, ClusterError> {
    let pages = pages_for_ram(ram_mb, page_mb);
    let a = state
        .allocators
        .get_mut(&host_id)
        .ok_or_else(|| ClusterError::Io(format!("allocator missing for host {}", host_id)))?;
    match a.alloc_contiguous(pages) {
        Ok(x) => Ok(x.id),
        Err(_) => match a.alloc_scattered(pages) {
            Ok((x, _)) => Ok(x.id),
            Err(e) => Err(ClusterError::Capacity(format!("page allocation failed: {}", e))),
        },
    }
}

fn reserve_pages(state: &mut State, host_id: u64, ram_mb: u64, page_mb: u64) -> Result<(u64, bool), ClusterError> {
    let pages = pages_for_ram(ram_mb, page_mb);
    let a = state
        .allocators
        .get_mut(&host_id)
        .ok_or_else(|| ClusterError::Io(format!("allocator missing for host {}", host_id)))?;
    match a.reserve_contiguous(pages) {
        Ok(x) => Ok((x.id, true)),
        Err(_) => match a.alloc_scattered(pages) {
            Ok((x, _)) => Ok((x.id, false)),
            Err(e) => Err(ClusterError::Capacity(format!("page reservation failed: {}", e))),
        },
    }
}

fn release_pages(state: &mut State, host_id: u64, alloc_id: u64) -> Result<(), ClusterError> {
    let a = state
        .allocators
        .get_mut(&host_id)
        .ok_or_else(|| ClusterError::Io(format!("allocator missing for host {}", host_id)))?;
    a.release(alloc_id).map_err(|e| ClusterError::Io(format!("page release failed: {}", e)))
}

fn validate_local_state(state: &State) -> PolicyReply {
    let mut reasons: Vec<String> = Vec::new();
    let add = |r: &str, reasons: &mut Vec<String>| {
        if !reasons.iter().any(|x| x == r) {
            reasons.push(r.to_string());
        }
    };
    let mut checks = 0u64;
    for h in state.hosts.values() {
        let used = host_usage_milli(state, h.id);
        if !used.fits_host(h) {
            add("host.capacity.exceeded", &mut reasons);
        }
        if !h.is_online() && (used.cpu_milli > 0 || used.ram_scaled > 0 || used.storage_gb > 0) {
            add("host.offline.in_use", &mut reasons);
        }
        checks += 1;
    }
    for v in state.vms.values() {
        if v.state.is_active() {
            match v.host_id.and_then(|id| state.hosts.get(&id)) {
                Some(h) if h.is_online() => {}
                Some(_) => add("vm.host.offline", &mut reasons),
                None => add("vm.host.missing", &mut reasons),
            }
        } else if v.host_id.is_some() {
            add("vm.inactive.host_set", &mut reasons);
        }
        for &a in &v.affinity {
            if a == v.id {
                add("affinity.self", &mut reasons);
            } else {
                match state.vms.get(&a) {
                    Some(peer) if peer.state.is_active() => {
                        if v.state.is_active() && peer.host_id != v.host_id {
                            add("affinity.violated", &mut reasons);
                        }
                    }
                    _ => add("affinity.missing", &mut reasons),
                }
            }
            checks += 1;
        }
        for &a in &v.anti_affinity {
            if a == v.id {
                add("anti_affinity.self", &mut reasons);
            } else {
                match state.vms.get(&a) {
                    Some(peer) => {
                        if v.state.is_active()
                            && peer.state.is_active()
                            && peer.host_id == v.host_id
                        {
                            add("anti_affinity.violated", &mut reasons);
                        }
                    }
                    None => add("anti_affinity.missing", &mut reasons),
                }
            }
            checks += 1;
        }
        checks += 1;
    }
    for q in state.quotas.values() {
        let u = tenant_usage(state.vms.values(), &q.tenant);
        if u.0 > q.max_vms {
            add("quota.exceeded.vms", &mut reasons);
        }
        if u.1 > q.max_vcpu {
            add("quota.exceeded.vcpu", &mut reasons);
        }
        if u.2 > q.max_ram_mb {
            add("quota.exceeded.ram_mb", &mut reasons);
        }
        if u.3 > q.max_storage_gb {
            add("quota.exceeded.storage_gb", &mut reasons);
        }
        if u.4 > q.max_gpu {
            add("quota.exceeded.gpu", &mut reasons);
        }
        checks += 6;
    }
    for r in state.reservations.values() {
        match state.hosts.get(&r.host_id) {
            Some(h) if h.is_online() => {}
            Some(_) => add("reservation.host.offline", &mut reasons),
            None => add("reservation.host.missing", &mut reasons),
        }
        if r.vm_id != 0
            && state
                .reservations
                .values()
                .filter(|x| x.vm_id == r.vm_id)
                .count()
                > 1
        {
            add("reservation.duplicate.vm", &mut reasons);
        }
        checks += 1;
    }
    for v in state.vms.values() {
        if v.state.is_active() && v.numa_strict && v.numa_node.is_some() {
            let node = v.numa_node.unwrap();
            if let Some(h) = v.host_id.and_then(|id| state.hosts.get(&id)) {
                let k = h.numa_count() as u64;
                if (node as u64) >= k {
                    add("numa.node.invalid", &mut reasons);
                } else {
                    let (cpu, ram) = node_usage_milli(state, h.id, node);
                    if cpu * k > h.threads as u64 * 1000 || ram * k > h.ram_mb * 3 {
                        add("numa.node.exceeded", &mut reasons);
                    }
                }
            }
            checks += 1;
        }
    }
    let ok = reasons.is_empty();
    PolicyReply {
        v: 1,
        op: "local_validate".into(),
        ok,
        verdict: if ok { "valid" } else { "invalid" }.into(),
        reasons,
        checks,
        mismatches: 0,
    }
}

impl Cluster {
    pub fn open(cfg: ClusterConfig) -> Result<Cluster, ClusterError> {
        fs::create_dir_all(&cfg.data_dir).map_err(|e| ClusterError::Io(e.to_string()))?;
        let wal_path = cfg.data_dir.join("wal.log");
        let snap_path = cfg.data_dir.join("snapshot.bin");
        let (mut wal, scan) = Wal::open(&wal_path).map_err(|e| ClusterError::Wal(e.to_string()))?;
        let mut report = RecoveryReport {
            records_scanned: scan.records.len(),
            incomplete_tail: scan.incomplete_tail,
            corrupted: scan.corrupted,
            ..Default::default()
        };
        let mut state = State::new();
        let mut snapshot_loaded = false;
        let mut snapshot_lsn = 0u64;
        if snap_path.exists() {
            match read_snapshot::<SnapshotData>(&snap_path) {
                Ok((lsn, data, _info)) => {
                    snapshot_loaded = true;
                    snapshot_lsn = lsn;
                    state.hosts = data.hosts;
                    state.vms = data.vms;
                    state.reservations = data.reservations;
                    state.quotas = data.quotas;
                    state.idempotency = data.idempotency;
                    state.events = data.events.into_iter().collect();
                    state.counters = data.counters;
                    state.next_host_id = data.next_host_id.max(1);
                    state.next_vm_id = data.next_vm_id.max(1);
                    state.next_reservation_id = data.next_reservation_id.max(1);
                    state.next_event_id = data.next_event_id.max(1);
                    state.next_tx_id = data.next_tx_id.max(1);
                    state.last_lsn = data.last_lsn;
                }
                Err(e) => {
                    return Err(ClusterError::Corruption(format!("snapshot: {}", e)));
                }
            }
        }
        report.snapshot_loaded = snapshot_loaded;
        report.snapshot_lsn = snapshot_lsn;
        let txns = analyze_transactions(&scan.records);
        let mut max_tx = 0u64;
        for tx in &txns {
            if tx.tx_id > max_tx {
                max_tx = tx.tx_id;
            }
        }
        state.next_tx_id = state.next_tx_id.max(max_tx + 1).max(1);
        let mut commits_applied = 0usize;
        for tx in &txns {
            if let (true, Some(lsn), Some(payload)) = (tx.committed && !tx.aborted, tx.commit_lsn, tx.commit_payload.as_ref()) {
                if lsn <= snapshot_lsn {
                    continue;
                }
                let cmd: Command = serde_json::from_slice(payload)
                    .map_err(|e| ClusterError::Corruption(format!("commit payload: {}", e)))?;
                apply_replay_command(&mut state, &cmd);
                commits_applied += 1;
            }
        }
        report.commits_applied = commits_applied;
        let mut recovery_markers: Vec<(u64, bool, Vec<u8>)> = Vec::new();
        for tx in &txns {
            let touched_after_snapshot = tx.commit_lsn.map(|l| l > snapshot_lsn).unwrap_or(false)
                || tx.phases.iter().any(|_| tx.commit_lsn.is_none());
            let is_migration = tx
                .phases
                .iter()
                .any(|p| p == "prepare" || p == "reserve" || p == "transfer");
            if !tx.committed && !tx.aborted && (touched_after_snapshot || snapshot_lsn == 0) {
                if is_migration {
                    report.rolled_back_migrations += 1;
                    state.push_event(
                        "recovery.migration_rollback",
                        format!("tx {} rolled back on recovery (incomplete phases {:?})", tx.tx_id, tx.phases),
                    );
                    state.counters.recoveries += 1;
                } else {
                    report.incomplete_transactions += 1;
                    state.push_event(
                        "recovery.incomplete_transaction",
                        format!("tx {} ignored (no commit)", tx.tx_id),
                    );
                    state.counters.recoveries += 1;
                }
                recovery_markers.push((
                    tx.tx_id,
                    false,
                    serde_json::to_vec(&json!({"phase": "recovery_rollback", "rolled_back": true})).unwrap_or_default(),
                ));
            } else if tx.committed && !tx.aborted && is_migration {
                let has_cleanup = tx.phases.iter().any(|p| p == "cleanup");
                if !has_cleanup && (touched_after_snapshot || snapshot_lsn == 0) {
                    report.cleanup_rolled_forward += 1;
                    state.push_event(
                        "recovery.migration_cleanup_rollforward",
                        format!("tx {} committed without cleanup phase; rolled forward", tx.tx_id),
                    );
                    state.counters.recoveries += 1;
                    recovery_markers.push((
                        tx.tx_id,
                        true,
                        serde_json::to_vec(&json!({"phase": "cleanup", "recovery": true})).unwrap_or_default(),
                    ));
                }
            }
        }
        for (tx_id, is_phase, payload) in &recovery_markers {
            let kind = if *is_phase { REC_PHASE } else { REC_ABORT };
            wal.append(kind, *tx_id, payload, true)
                .map_err(|e| ClusterError::Wal(format!("recovery marker: {}", e)))?;
        }
        if scan.incomplete_tail {
            state.push_event("recovery.wal_incomplete_tail", "truncated trailing WAL record discarded".into());
            state.counters.recoveries += 1;
        }
        if scan.corrupted {
            state.push_event("recovery.wal_corruption", "corrupted WAL suffix discarded at last valid record".into());
            state.counters.recoveries += 1;
            state.counters.failures += 1;
        }
        if snapshot_loaded || commits_applied > 0 {
            state.push_event(
                "recovery.completed",
                format!(
                    "snapshot={} lsn={} commits={} incomplete_tail={} corrupted={}",
                    snapshot_loaded, snapshot_lsn, commits_applied, scan.incomplete_tail, scan.corrupted
                ),
            );
            state.counters.recoveries += 1;
        }
        let mut total_recovered = report.rolled_back_migrations
            + report.cleanup_rolled_forward
            + report.incomplete_transactions
            + usize::from(scan.incomplete_tail)
            + usize::from(scan.corrupted)
            + usize::from(snapshot_loaded || commits_applied > 0);
        report.recovered_events = total_recovered;
        if total_recovered == 0 {
            let _ = &mut total_recovered;
        }
        rebuild_allocators(&mut state, &cfg)?;
        normalize_next_ids(&mut state);
        state.last_lsn = state.last_lsn.max(wal.next_lsn.saturating_sub(1));
        let mut policy_client = None;
        if cfg.use_policy {
            let client = if let Some(bin) = &cfg.policy_bin {
                PolicyClient::spawn(bin)
            } else {
                PolicyClient::discover()
            }
            .map_err(|e| ClusterError::Policy(e.to_string()))?;
            policy_client = Some(client);
        }
        let scheduler = crate::scheduler::TaskScheduler::new(cfg.scheduler_workers, 128);
        let inner = Arc::new(ClusterInner {
            cfg: cfg.clone(),
            state: Mutex::new(state),
            wal: Mutex::new(wal),
            policy: Mutex::new(policy_client),
            scheduler: Mutex::new(scheduler),
            stop: AtomicBool::new(false),
            report: Mutex::new(report),
            opened_at: Instant::now(),
            last_snapshot_ms: AtomicU64::new(now_ms()),
        });
        let weak = Arc::downgrade(&inner);
        let tick = cfg.expiry_tick_ms.max(5);
        let _ = std::thread::Builder::new()
            .name("atlas-timer".into())
            .spawn(move || loop {
                std::thread::sleep(Duration::from_millis(tick));
                let inner = match weak.upgrade() {
                    Some(i) => i,
                    None => break,
                };
                if inner.stop.load(Ordering::Relaxed) {
                    break;
                }
                let cluster = Cluster { inner: Arc::clone(&inner) };
                let should_snap = match inner.cfg.snapshot_interval_ms {
                    Some(ms) if ms > 0 => {
                        let last = inner.last_snapshot_ms.load(Ordering::Relaxed);
                        now_ms().saturating_sub(last) >= ms
                    }
                    _ => false,
                };
                let mut sch = inner.scheduler.lock().unwrap_or_else(|e| e.into_inner());
                if should_snap {
                    let c = cluster.clone();
                    let _ = sch.submit(move || {
                        let _ = c.snapshot();
                    });
                    inner.last_snapshot_ms.store(now_ms(), Ordering::Relaxed);
                }
                let c = cluster.clone();
                let _ = sch.submit(move || {
                    c.expire_reservations();
                });
            });
        Ok(Cluster { inner })
    }

    pub fn data_dir(&self) -> &PathBuf {
        &self.inner.cfg.data_dir
    }

    pub fn uptime_seconds(&self) -> f64 {
        self.inner.opened_at.elapsed().as_secs_f64()
    }

    pub fn policy_enabled(&self) -> bool {
        lock_policy(&self.inner).is_some()
    }

    pub fn recovery_report(&self) -> RecoveryReport {
        self.inner.report.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn commit_command(&self, state: &mut State, tx_id: u64, cmd: &Command) -> Result<u64, ClusterError> {
        let payload = serde_json::to_vec(cmd).map_err(|e| ClusterError::Wal(e.to_string()))?;
        let begin = serde_json::to_vec(&json!({"op": "begin"})).unwrap_or_default();
        let sync = self.inner.cfg.wal_sync;
        let mut wal = lock_wal(&self.inner);
        wal.append(REC_BEGIN, tx_id, &begin, sync)
            .map_err(|e| ClusterError::Wal(e.to_string()))?;
        let lsn = wal
            .append(REC_COMMIT, tx_id, &payload, sync)
            .map_err(|e| ClusterError::Wal(e.to_string()))?;
        state.last_lsn = lsn;
        Ok(lsn)
    }

    fn wal_append(&self, kind: u8, tx_id: u64, payload: &[u8], force_sync: bool) -> Result<u64, ClusterError> {
        let sync = force_sync || self.inner.cfg.wal_sync;
        let mut wal = lock_wal(&self.inner);
        let lsn = wal
            .append(kind, tx_id, payload, sync)
            .map_err(|e| ClusterError::Wal(e.to_string()))?;
        state_last_lsn_update(&mut wal, lsn);
        Ok(lsn)
    }

    pub fn add_host(&self, host: Host) -> Result<Host, ClusterError> {
        let mut guard = lock_state(&self.inner);
        let state = &mut *guard;
        let mut h = host;
        if h.id == 0 {
            let mut cand = state.next_host_id.max(1);
            while state.hosts.contains_key(&cand) {
                cand = cand
                    .checked_add(1)
                    .ok_or_else(|| ClusterError::Invalid("host id overflow".into()))?;
            }
            h.id = cand;
        }
        h.normalize().map_err(ClusterError::Invalid)?;
        if let Some(existing) = state.hosts.get(&h.id) {
            if *existing == h {
                return Ok(existing.clone());
            }
            return Err(ClusterError::Conflict(format!("host {} already exists with different spec", h.id)));
        }
        let pages = pages_for_ram(h.ram_mb, self.inner.cfg.page_mb);
        let allocator = PageAllocator::new(pages)
            .map_err(|e| ClusterError::Io(format!("allocator create failed: {}", e)))?;
        let tx = state.next_tx();
        self.commit_command(state, tx, &Command::AddHost { host: h.clone() })?;
        state.next_host_id = state.next_host_id.max(h.id + 1);
        state.allocators.insert(h.id, allocator);
        state.hosts.insert(h.id, h.clone());
        state.counters.operations_total += 1;
        state.push_event("host.added", format!("host {} capacity {} threads/{}MiB", h.id, h.threads, h.ram_mb));
        Ok(h)
    }

    pub fn remove_host(&self, id: u64) -> Result<bool, ClusterError> {
        let mut guard = lock_state(&self.inner);
        let state = &mut *guard;
        if !state.hosts.contains_key(&id) {
            return Ok(false);
        }
        let in_use_vm = state.vms.values().any(|v| v.state.is_active() && v.host_id == Some(id));
        let in_use_res = state.reservations.values().any(|r| r.host_id == id);
        if in_use_vm || in_use_res {
            return Err(ClusterError::Conflict(format!("host {} still in use", id)));
        }
        let tx = state.next_tx();
        self.commit_command(state, tx, &Command::RemoveHost { id })?;
        state.hosts.remove(&id);
        state.allocators.remove(&id);
        state.counters.operations_total += 1;
        state.push_event("host.removed", format!("host {}", id));
        Ok(true)
    }

    pub fn get_host(&self, id: u64) -> Option<Host> {
        lock_state(&self.inner).hosts.get(&id).cloned()
    }

    pub fn list_hosts(&self) -> Vec<Host> {
        lock_state(&self.inner).hosts.values().cloned().collect()
    }

    pub fn get_vm(&self, id: u64) -> Option<Vm> {
        lock_state(&self.inner).vms.get(&id).cloned()
    }

    pub fn list_vms(&self) -> Vec<Vm> {
        lock_state(&self.inner).vms.values().cloned().collect()
    }

    pub fn set_quota(&self, quota: Quota) -> Result<Quota, ClusterError> {
        if quota.tenant.is_empty() {
            return Err(ClusterError::Invalid("quota tenant required".into()));
        }
        let mut guard = lock_state(&self.inner);
        let state = &mut *guard;
        let tx = state.next_tx();
        self.commit_command(state, tx, &Command::SetQuota { quota: quota.clone() })?;
        state.quotas.insert(quota.tenant.clone(), quota.clone());
        state.counters.operations_total += 1;
        state.push_event("quota.updated", format!("tenant {}", quota.tenant));
        Ok(quota)
    }

    pub fn list_quotas(&self) -> Vec<Quota> {
        lock_state(&self.inner).quotas.values().cloned().collect()
    }

    fn check_quota_for_new_vm(state: &State, vm: &Vm) -> Result<(), ClusterError> {
        if let Some(q) = state.quotas.get(&vm.tenant) {
            let (n, vcpu, ram, storage, gpu) = tenant_usage(state.vms.values(), &vm.tenant);
            if n + 1 > q.max_vms
                || vcpu + vm.resources.vcpu_max as u64 > q.max_vcpu
                || ram + vm.resources.ram_max_mb > q.max_ram_mb
                || storage + vm.resources.storage_gb > q.max_storage_gb
                || gpu + vm.resources.gpu as u64 > q.max_gpu
            {
                return Err(ClusterError::Quota(format!("tenant {} quota exceeded", vm.tenant)));
            }
        }
        Ok(())
    }

    fn build_state_json(state: &State) -> Value {
        build_policy_state(&PolicyStateInput {
            hosts: &state.hosts,
            vms: &state.vms,
            reservations: &state.reservations,
            quotas: &state.quotas,
        })
    }

    pub fn create_vm(
        &self,
        vm_input: Vm,
        idempotency_key: Option<&str>,
    ) -> Result<CreateOutcome, ClusterError> {
        let mut guard = lock_state(&self.inner);
        let state = &mut *guard;
        let mut vm = vm_input;
        vm.resources.normalize();
        let op_hash = fnv1a64(&serde_json::to_vec(&vm).unwrap_or_default());
        if let Some(key) = idempotency_key {
            if !key.is_empty() {
                if let Some(rec) = state.idempotency.get(key) {
                    if rec.op_hash != op_hash {
                        state.counters.rejected_ops += 1;
                        state.push_event("operation.rejected", format!("idempotency conflict key {}", key));
                        return Err(ClusterError::Conflict(
                            "idempotency key reused with different request".into(),
                        ));
                    }
                    if let Ok(prev) = serde_json::from_value::<Vm>(rec.response.clone()) {
                        return Ok(CreateOutcome { vm: prev, created: false, replayed: true });
                    }
                }
            }
        }
        let auto_id = vm.id == 0;
        if auto_id {
            while state.vms.contains_key(&state.next_vm_id) {
                state.next_vm_id += 1;
            }
            vm.id = state.next_vm_id;
        }
        if let Some(existing) = state.vms.get(&vm.id) {
            let same = existing.tenant == vm.tenant
                && existing.resources == vm.resources
                && existing.priority == vm.priority
                && existing.overcommit == vm.overcommit
                && existing.affinity == vm.affinity
                && existing.anti_affinity == vm.anti_affinity
                && existing.numa_strict == vm.numa_strict
                && existing.numa_node == vm.numa_node;
            if same {
                let out = CreateOutcome { vm: existing.clone(), created: false, replayed: true };
                if let Some(key) = idempotency_key {
                    if !key.is_empty() {
                        let rec = IdempotencyRecord {
                            op_hash,
                            response: serde_json::to_value(&out.vm).unwrap_or(Value::Null),
                        };
                        state.idempotency.insert(key.to_string(), rec);
                    }
                }
                return Ok(out);
            }
            state.counters.rejected_ops += 1;
            state.push_event("operation.rejected", format!("vm id {} conflict", vm.id));
            return Err(ClusterError::Conflict(format!("vm {} exists with different spec", vm.id)));
        }
        vm.validate().map_err(ClusterError::Invalid)?;
        for &peer in vm.affinity.iter().chain(vm.anti_affinity.iter()) {
            if !state.vms.contains_key(&peer) {
                state.counters.rejected_ops += 1;
                state.push_event("operation.rejected", format!("vm {} missing constraint peer {}", vm.id, peer));
                return Err(ClusterError::Conflict(format!("constraint peer {} not found", peer)));
            }
        }
        if let Err(e) = Self::check_quota_for_new_vm(state, &vm) {
            state.counters.rejected_ops += 1;
            state.push_event("operation.rejected", format!("quota rejected vm {}: {}", vm.id, e.message()));
            return Err(e);
        }
        let requested_host = vm.host_id;
        let chosen = match select_host_for_vm(state, &vm, vm.id, requested_host) {
            Ok(h) => h,
            Err(e) => {
                state.counters.rejected_ops += 1;
                state.push_event("operation.rejected", format!("vm {} placement rejected: {}", vm.id, e.message()));
                return Err(e);
            }
        };
        let chosen_host = state.hosts.get(&chosen).cloned().unwrap();
        let demand = vm.demand();
        let used = host_usage_milli(state, chosen);
        if !demand_fits(&chosen_host, &used, &demand)
            || !numa_fits(state, &chosen_host, &demand, vm.numa_strict, vm.numa_node)
        {
            state.counters.rejected_ops += 1;
            return Err(ClusterError::Capacity("selected host no longer fits".into()));
        }
        let alloc_id = match alloc_pages(state, chosen, vm.resources.ram_max_mb, self.inner.cfg.page_mb) {
            Ok(id) => id,
            Err(e) => {
                state.counters.rejected_ops += 1;
                state.push_event("operation.rejected", format!("vm {} page allocation failed", vm.id));
                return Err(e);
            }
        };
        let mut policy_denied: Option<Vec<String>> = None;
        {
            let mut pguard = lock_policy(&self.inner);
            if let Some(client) = pguard.as_mut() {
                let state_json = Self::build_state_json(state);
                let proposed = proposed_vm_json(&vm);
                match client.admit(&state_json, &proposed) {
                    Ok(reply) if reply.is_ok() => {}
                    Ok(reply) => {
                        policy_denied = Some(if reply.reasons.is_empty() {
                            vec![reply.verdict.clone()]
                        } else {
                            reply.reasons.clone()
                        });
                    }
                    Err(e) => {
                        let _ = release_pages(state, chosen, alloc_id);
                        state.counters.failures += 1;
                        state.push_event("policy.error", e.to_string());
                        return Err(ClusterError::Policy(e.to_string()));
                    }
                }
            }
        }
        if let Some(reasons) = policy_denied {
            let _ = release_pages(state, chosen, alloc_id);
            state.counters.rejected_ops += 1;
            state.push_event("operation.rejected", format!("policy denied vm {}: {}", vm.id, reasons.join(",")));
            return Err(ClusterError::PolicyDenied(reasons));
        }
        let tx = state.next_tx();
        let ts = now_ms();
        vm.state = VmState::Running;
        vm.host_id = Some(chosen);
        vm.alloc_id = Some(alloc_id);
        vm.created_at_ms = ts;
        vm.history.push(HistoryEntry {
            op: "created".into(),
            ts_ms: ts,
            detail: format!("placed on host {}", chosen),
            tx_id: Some(tx),
        });
        if let Err(e) = self.commit_command(state, tx, &Command::CreateVm { vm: vm.clone() }) {
            let _ = release_pages(state, chosen, alloc_id);
            return Err(e);
        }
        state.next_vm_id = state.next_vm_id.max(vm.id + 1);
        state.vms.insert(vm.id, vm.clone());
        state.counters.operations_total += 1;
        if let Some(key) = idempotency_key {
            if !key.is_empty() {
                let rec = IdempotencyRecord {
                    op_hash,
                    response: serde_json::to_value(&vm).unwrap_or(Value::Null),
                };
                state.idempotency.insert(key.to_string(), rec);
            }
        }
        state.push_event(
            "vm.created",
            format!("vm {} tenant {} on host {} tx {}", vm.id, vm.tenant, chosen, tx),
        );
        Ok(CreateOutcome { vm, created: true, replayed: false })
    }

    pub fn delete_vm(
        &self,
        id: u64,
        idempotency_key: Option<&str>,
    ) -> Result<DeleteOutcome, ClusterError> {
        let mut guard = lock_state(&self.inner);
        let state = &mut *guard;
        let vm_opt = state.vms.get(&id).cloned();
        let vm = match vm_opt {
            Some(v) => v,
            None => {
                let out = DeleteOutcome { deleted: false, vm_id: id };
                if let Some(key) = idempotency_key {
                    if !key.is_empty() {
                        let rec = IdempotencyRecord {
                            op_hash: fnv1a64(format!("delete:{}", id).as_bytes()),
                            response: serde_json::to_value(&out.deleted).unwrap_or(Value::Bool(false)),
                        };
                        if !state.idempotency.contains_key(key) {
                            let tx = state.next_tx();
                            let _ = self.commit_command(
                                state,
                                tx,
                                &Command::RecordIdempotency { key: key.to_string(), record: rec.clone() },
                            );
                            state.idempotency.insert(key.to_string(), rec);
                        }
                    }
                }
                return Ok(out);
            }
        };
        let tx = state.next_tx();
        self.commit_command(state, tx, &Command::DeleteVm { id })?;
        if let (Some(host_id), Some(alloc_id)) = (vm.host_id, vm.alloc_id) {
            if let Err(e) = release_pages(state, host_id, alloc_id) {
                state.counters.failures += 1;
                state.push_event("vm.release_error", e.message());
            }
        }
        state.vms.remove(&id);
        state.counters.operations_total += 1;
        if let Some(key) = idempotency_key {
            if !key.is_empty() {
                let rec = IdempotencyRecord {
                    op_hash: fnv1a64(format!("delete:{}", id).as_bytes()),
                    response: Value::Bool(true),
                };
                state.idempotency.insert(key.to_string(), rec);
            }
        }
        state.push_event("vm.deleted", format!("vm {} on host {:?} tx {}", id, vm.host_id, tx));
        Ok(DeleteOutcome { deleted: true, vm_id: id })
    }

    pub fn reserve_resources(
        &self,
        host_id: u64,
        vcpu: u32,
        ram_mb: u64,
        storage_gb: u64,
        net_mbps: u64,
        gpu: u32,
        vram_mb: u64,
        overcommit: OvercommitPolicy,
        vm_id: u64,
        ttl_ms: Option<u64>,
    ) -> Result<Reservation, ClusterError> {
        let mut guard = lock_state(&self.inner);
        let state = &mut *guard;
        let host = state
            .hosts
            .get(&host_id)
            .cloned()
            .ok_or_else(|| ClusterError::NotFound(format!("host {} not found", host_id)))?;
        if !host.is_online() {
            return Err(ClusterError::Conflict(format!("host {} offline", host_id)));
        }
        if vcpu == 0 || ram_mb == 0 {
            return Err(ClusterError::Invalid("reservation resources invalid".into()));
        }
        if vcpu > 1_000_000 || ram_mb > (1u64 << 40) || storage_gb > (1u64 << 40)
            || net_mbps > (1u64 << 40) || gpu > 1_000_000 || vram_mb > (1u64 << 40)
        {
            return Err(ClusterError::Invalid("reservation resources exceed limits".into()));
        }
        if vm_id != 0 && state.reservations.values().any(|r| r.vm_id == vm_id) {
            state.counters.rejected_ops += 1;
            state.push_event("operation.rejected", format!("duplicate reservation for vm {}", vm_id));
            return Err(ClusterError::Conflict(format!("pending reservation already exists for vm {}", vm_id)));
        }
        let req = Reservation {
            vcpu,
            ram_mb,
            storage_gb,
            net_mbps,
            gpu,
            vram_mb,
            overcommit,
            ..Default::default()
        };
        let demand = req.demand();
        let used = host_usage_milli(state, host_id);
        if !demand_fits(&host, &used, &demand) {
            state.counters.rejected_ops += 1;
            state.push_event("operation.rejected", "reservation capacity exceeded".into());
            return Err(ClusterError::Capacity("host lacks capacity for reservation".into()));
        }
        let (alloc_id, alloc_reserved) = match reserve_pages(state, host_id, ram_mb, self.inner.cfg.page_mb) {
            Ok(x) => x,
            Err(e) => {
                state.counters.rejected_ops += 1;
                state.push_event("operation.rejected", format!("reservation pages failed: {}", e.message()));
                return Err(e);
            }
        };
        let ttl = ttl_ms.filter(|t| *t > 0).unwrap_or(self.inner.cfg.reservation_ttl_ms).max(1);
        let now = now_ms();
        let mut res = Reservation::default();
        res.id = state.next_reservation_id;
        res.vm_id = vm_id;
        res.host_id = host_id;
        res.vcpu = vcpu;
        res.ram_mb = ram_mb;
        res.storage_gb = storage_gb;
        res.net_mbps = net_mbps;
        res.gpu = gpu;
        res.vram_mb = vram_mb;
        res.overcommit = overcommit;
        res.kind = ReservationKind::Temp;
        res.created_at_ms = now;
        res.expires_at_ms = now.saturating_add(ttl);
        res.alloc_id = Some(alloc_id);
        res.alloc_reserved = alloc_reserved;
        res.alloc_pages = pages_for_ram(ram_mb, self.inner.cfg.page_mb);
        let tx = state.next_tx();
        if let Err(e) = self.commit_command(state, tx, &Command::Reserve { reservation: res.clone() }) {
            let _ = release_pages(state, host_id, alloc_id);
            return Err(e);
        }
        state.next_reservation_id = res.id + 1;
        state.reservations.insert(res.id, res.clone());
        state.counters.operations_total += 1;
        state.push_event(
            "reservation.created",
            format!("reservation {} host {} vm {} ttl {}ms", res.id, host_id, vm_id, ttl),
        );
        Ok(res)
    }

    pub fn release_reservation(&self, id: u64) -> Result<bool, ClusterError> {
        let mut guard = lock_state(&self.inner);
        let state = &mut *guard;
        let res = match state.reservations.get(&id).cloned() {
            Some(r) => r,
            None => return Ok(false),
        };
        let tx = state.next_tx();
        self.commit_command(state, tx, &Command::ReleaseReservation { id })?;
        if let Some(aid) = res.alloc_id {
            if let Err(e) = release_pages(state, res.host_id, aid) {
                state.counters.failures += 1;
                state.push_event("reservation.release_error", e.message());
            }
        }
        state.reservations.remove(&id);
        state.counters.operations_total += 1;
        state.push_event("reservation.released", format!("reservation {} host {}", id, res.host_id));
        Ok(true)
    }

    pub fn list_reservations(&self) -> Vec<Reservation> {
        lock_state(&self.inner).reservations.values().cloned().collect()
    }

    pub fn expire_reservations(&self) -> usize {
        let mut guard = lock_state(&self.inner);
        let state = &mut *guard;
        let now = now_ms();
        let expired: Vec<u64> = state
            .reservations
            .values()
            .filter(|r| r.expires_at_ms <= now)
            .map(|r| r.id)
            .collect();
        let mut count = 0usize;
        for id in expired {
            let res = match state.reservations.get(&id).cloned() {
                Some(r) => r,
                None => continue,
            };
            let tx = state.next_tx();
            if self
                .commit_command(state, tx, &Command::ExpireReservation { id })
                .is_err()
            {
                state.counters.failures += 1;
                continue;
            }
            if let Some(aid) = res.alloc_id {
                if let Err(e) = release_pages(state, res.host_id, aid) {
                    state.counters.failures += 1;
                    state.push_event("reservation.expire_error", e.message());
                }
            }
            state.reservations.remove(&id);
            state.counters.reservations_expired += 1;
            state.counters.operations_total += 1;
            state.push_event("reservation.expired", format!("reservation {} host {} released", id, res.host_id));
            count += 1;
        }
        count
    }

    pub fn migrate_vm(
        &self,
        vm_id: u64,
        to_host_id: u64,
        inject_fault: Option<&str>,
    ) -> Result<MigrationOutcome, ClusterError> {
        let mut guard = lock_state(&self.inner);
        let state = &mut *guard;
        let vm = match state.vms.get(&vm_id).cloned() {
            Some(v) => v,
            None => return Err(ClusterError::NotFound(format!("vm {} not found", vm_id))),
        };
        let from_host_id = match vm.host_id {
            Some(h) => h,
            None => return Err(ClusterError::Conflict(format!("vm {} unplaced", vm_id))),
        };
        if vm.state == VmState::Running && from_host_id == to_host_id {
            let tx = state.next_tx();
            state.push_event(
                "migration.noop",
                format!("vm {} already on host {} (idempotent)", vm_id, to_host_id),
            );
            let _ = tx;
            return Ok(MigrationOutcome {
                vm_id,
                from_host_id,
                to_host_id,
                tx_id: 0,
                already_there: true,
                cleanup_deferred: false,
            });
        }
        if vm.state != VmState::Running {
            return Err(ClusterError::Conflict(format!("vm {} is not running", vm_id)));
        }
        let target = state
            .hosts
            .get(&to_host_id)
            .cloned()
            .ok_or_else(|| ClusterError::NotFound(format!("host {} not found", to_host_id)))?;
        if !target.is_online() {
            return Err(ClusterError::Conflict(format!("host {} offline", to_host_id)));
        }
        let d = vm.demand();
        let used = host_usage_milli(state, to_host_id);
        if !demand_fits(&target, &used, &d) {
            state.counters.rejected_ops += 1;
            state.push_event("operation.rejected", format!("migration {} capacity rejected", vm_id));
            return Err(ClusterError::Capacity("target host lacks capacity".into()));
        }
        if !anti_allows(state, to_host_id, vm.id, &vm.anti_affinity) {
            state.counters.rejected_ops += 1;
            state.push_event("operation.rejected", format!("migration {} anti-affinity rejected", vm_id));
            return Err(ClusterError::Conflict("anti-affinity violation on target".into()));
        }
        if !numa_fits(state, &target, &d, vm.numa_strict, vm.numa_node) {
            state.counters.rejected_ops += 1;
            return Err(ClusterError::Conflict("NUMA constraint violation on target".into()));
        }
        if !vm.affinity.is_empty() {
            let mut all_on_target = true;
            for &peer in &vm.affinity {
                match state.vms.get(&peer) {
                    Some(p) if p.state.is_active() && p.host_id == Some(to_host_id) => {}
                    _ => all_on_target = false,
                }
            }
            if !all_on_target {
                state.counters.rejected_ops += 1;
                return Err(ClusterError::Conflict("affinity peers not on target host".into()));
            }
        }
        let tx = state.next_tx();
        let begin_payload = serde_json::to_vec(&json!({
            "op": "migrate", "vm_id": vm_id, "from_host_id": from_host_id, "to_host_id": to_host_id
        }))
        .unwrap_or_default();
        self.wal_append(REC_BEGIN, tx, &begin_payload, true)?;
        let crash_phase = self.inner.cfg.crash_phase.clone();
        let fault_at = inject_fault.map(|s| s.to_lowercase());
        let is_fault = |phase: &str| fault_at.as_deref() == Some(phase);
        let is_crash = |phase: &str| crash_phase.as_deref() == Some(phase);
        let phase_payload = |phase: &str, extra: Value| -> Vec<u8> {
            let mut v = json!({ "phase": phase, "vm_id": vm_id, "tx_id": tx });
            if let (Some(obj), Some(extra_obj)) = (v.as_object_mut(), extra.as_object()) {
                for (k, val) in extra_obj {
                    obj.insert(k.clone(), val.clone());
                }
            }
            serde_json::to_vec(&v).unwrap_or_default()
        };
        self.wal_append(REC_PHASE, tx, &phase_payload("prepare", json!({})), true)?;
        state.last_lsn = lock_wal(&self.inner).next_lsn.saturating_sub(1);
        state.push_event("migration.phase.prepare", format!("vm {} tx {}", vm_id, tx));
        if is_crash("prepare") {
            std::process::abort();
        }
        if is_fault("prepare") {
            self.rollback_migration(state, tx, vm.id, None, None, false, "prepare")?;
            return Err(ClusterError::FaultInjected { phase: "prepare".into() });
        }
        let (target_alloc_id, target_alloc_reserved) =
            match reserve_pages(state, to_host_id, vm.resources.ram_max_mb, self.inner.cfg.page_mb) {
                Ok(x) => x,
                Err(e) => {
                    self.rollback_migration(state, tx, vm.id, None, None, false, "reserve_alloc")?;
                    state.counters.rejected_ops += 1;
                    return Err(e);
                }
            };
        let res_id = state.next_reservation_id;
        state.next_reservation_id += 1;
        let res = Reservation {
            id: res_id,
            vm_id: vm_id,
            host_id: to_host_id,
            vcpu: vm.resources.vcpu_max,
            ram_mb: vm.resources.ram_max_mb,
            storage_gb: vm.resources.storage_gb,
            net_mbps: vm.resources.net_mbps,
            gpu: vm.resources.gpu,
            vram_mb: vm.resources.vram_mb,
            overcommit: vm.overcommit,
            kind: ReservationKind::Migration,
            created_at_ms: now_ms(),
            expires_at_ms: now_ms().saturating_add(self.inner.cfg.reservation_ttl_ms.max(60_000)),
            alloc_id: Some(target_alloc_id),
            alloc_reserved: target_alloc_reserved,
            alloc_pages: pages_for_ram(vm.resources.ram_max_mb, self.inner.cfg.page_mb),
        };
        state.reservations.insert(res_id, res.clone());
        if let Some(v) = state.vms.get_mut(&vm_id) {
            v.state = VmState::Migrating;
            v.history.push(HistoryEntry {
                op: "migration_reserved".into(),
                ts_ms: now_ms(),
                detail: format!("reserved host {} tx {}", to_host_id, tx),
                tx_id: Some(tx),
            });
        }
        self.wal_append(
            REC_PHASE,
            tx,
            &phase_payload("reserve", json!({"reservation_id": res_id, "to_host_id": to_host_id})),
            true,
        )?;
        state.last_lsn = lock_wal(&self.inner).next_lsn.saturating_sub(1);
        state.push_event("migration.phase.reserve", format!("vm {} target host {} res {}", vm_id, to_host_id, res_id));
        if is_crash("reserve") {
            std::process::abort();
        }
        if is_fault("reserve") {
            self.rollback_migration(
                state,
                tx,
                vm.id,
                Some(res_id),
                Some((to_host_id, target_alloc_id)),
                true,
                "reserve",
            )?;
            return Err(ClusterError::FaultInjected { phase: "reserve".into() });
        }
        self.wal_append(REC_PHASE, tx, &phase_payload("transfer", json!({"reservation_id": res_id})), true)?;
        state.last_lsn = lock_wal(&self.inner).next_lsn.saturating_sub(1);
        state.push_event("migration.phase.transfer", format!("vm {} tx {}", vm_id, tx));
        if is_crash("transfer") {
            std::process::abort();
        }
        if is_fault("transfer") {
            self.rollback_migration(
                state,
                tx,
                vm.id,
                Some(res_id),
                Some((to_host_id, target_alloc_id)),
                true,
                "transfer",
            )?;
            return Err(ClusterError::FaultInjected { phase: "transfer".into() });
        }
        if is_fault("commit") {
            self.rollback_migration(
                state,
                tx,
                vm.id,
                Some(res_id),
                Some((to_host_id, target_alloc_id)),
                true,
                "commit",
            )?;
            return Err(ClusterError::FaultInjected { phase: "commit".into() });
        }
        let commit_history = HistoryEntry {
            op: "migrated".into(),
            ts_ms: now_ms(),
            detail: format!("from {} to {} tx {}", from_host_id, to_host_id, tx),
            tx_id: Some(tx),
        };
        let cmd = Command::UpdateVmHost {
            vm_id,
            to_host_id,
            history: commit_history.clone(),
        };
        let commit_payload = serde_json::to_vec(&cmd).map_err(|e| ClusterError::Wal(e.to_string()))?;
        let commit_lsn = self.wal_append(REC_COMMIT, tx, &commit_payload, true)?;
        state.last_lsn = commit_lsn;
        if is_crash("commit") {
            std::process::abort();
        }
        let old_alloc = state.vms.get(&vm_id).and_then(|v| v.alloc_id);
        if let Some(oa) = old_alloc {
            if let Err(e) = release_pages(state, from_host_id, oa) {
                state.counters.failures += 1;
                state.push_event("migration.release_error", e.message());
            }
        }
        if target_alloc_reserved {
            if let Some(alloc) = state.allocators.get_mut(&to_host_id) {
                let _ = alloc.commit_reserved(target_alloc_id);
            }
        }
        if let Some(v) = state.vms.get_mut(&vm_id) {
            v.host_id = Some(to_host_id);
            v.state = VmState::Running;
            v.alloc_id = Some(target_alloc_id);
            v.history.push(commit_history);
        }
        state.reservations.remove(&res_id);
        state.counters.migrations_total += 1;
        state.counters.operations_total += 1;
        state.push_event(
            "migration.committed",
            format!("vm {} migrated {} -> {} tx {}", vm_id, from_host_id, to_host_id, tx),
        );
        if is_crash("cleanup") {
            std::process::abort();
        }
        if is_fault("cleanup") {
            state.counters.failures += 1;
            state.push_event(
                "migration.cleanup_deferred",
                format!("vm {} committed; cleanup phase fault injected tx {}", vm_id, tx),
            );
            return Err(ClusterError::FaultInjected { phase: "cleanup".into() });
        }
        self.wal_append(REC_PHASE, tx, &phase_payload("cleanup", json!({})), true)?;
        state.last_lsn = lock_wal(&self.inner).next_lsn.saturating_sub(1);
        if let Some(v) = state.vms.get_mut(&vm_id) {
            v.history.push(HistoryEntry {
                op: "migration_cleanup".into(),
                ts_ms: now_ms(),
                detail: format!("tx {} cleanup complete", tx),
                tx_id: Some(tx),
            });
        }
        state.push_event("migration.cleanup", format!("vm {} tx {}", vm_id, tx));
        Ok(MigrationOutcome {
            vm_id,
            from_host_id,
            to_host_id,
            tx_id: tx,
            already_there: false,
            cleanup_deferred: false,
        })
    }

    fn rollback_migration(
        &self,
        state: &mut State,
        tx: u64,
        vm_id: u64,
        reservation_id: Option<u64>,
        target_alloc: Option<(u64, u64)>,
        vm_was_migrating: bool,
        phase: &str,
    ) -> Result<(), ClusterError> {
        if let Some(rid) = reservation_id {
            state.reservations.remove(&rid);
        }
        if let Some((host_id, alloc_id)) = target_alloc {
            if let Err(e) = release_pages(state, host_id, alloc_id) {
                state.counters.failures += 1;
                state.push_event("migration.rollback_release_error", e.message());
            }
        }
        if vm_was_migrating {
            if let Some(v) = state.vms.get_mut(&vm_id) {
                v.state = VmState::Running;
                v.history.push(HistoryEntry {
                    op: "migration_rolled_back".into(),
                    ts_ms: now_ms(),
                    detail: format!("phase {} rolled back tx {}", phase, tx),
                    tx_id: Some(tx),
                });
            }
        }
        let payload = serde_json::to_vec(&json!({"phase": phase, "rolled_back": true})).unwrap_or_default();
        self.wal_append(REC_ABORT, tx, &payload, true)?;
        state.last_lsn = lock_wal(&self.inner).next_lsn.saturating_sub(1);
        state.counters.failures += 1;
        state.push_event("migration.rolled_back", format!("vm {} rollback at phase {} tx {}", vm_id, phase, tx));
        Ok(())
    }

    pub fn snapshot(&self) -> Result<SnapshotInfo, ClusterError> {
        let mut guard = lock_state(&self.inner);
        let state = &mut *guard;
        let data = SnapshotData {
            hosts: state.hosts.clone(),
            vms: state.vms.clone(),
            reservations: state.reservations.clone(),
            quotas: state.quotas.clone(),
            idempotency: state.idempotency.clone(),
            events: state.events.iter().cloned().collect(),
            counters: state.counters.clone(),
            next_host_id: state.next_host_id,
            next_vm_id: state.next_vm_id,
            next_reservation_id: state.next_reservation_id,
            next_event_id: state.next_event_id,
            next_tx_id: state.next_tx_id,
            last_lsn: state.last_lsn,
        };
        let path = self.inner.cfg.data_dir.join("snapshot.bin");
        let lsn = state.last_lsn;
        let info = write_snapshot(&path, lsn, &data)
            .map_err(|e| ClusterError::Io(format!("snapshot write: {}", e)))?;
        {
            let mut wal = lock_wal(&self.inner);
            let _ = wal.reset_after_snapshot(lsn);
        }
        state.counters.operations_total += 1;
        state.push_event("cluster.snapshot", format!("snapshot lsn {} size {}", info.lsn, info.size));
        Ok(info)
    }

    pub fn validate_cluster(&self) -> Result<PolicyReply, ClusterError> {
        let mut guard = lock_state(&self.inner);
        let state = &mut *guard;
        state.counters.validations_total += 1;
        let state_json = Self::build_state_json(state);
        let mut pguard = lock_policy(&self.inner);
        match pguard.as_mut() {
            Some(client) => client.validate_state(&state_json).map_err(|e| ClusterError::Policy(e.to_string())),
            None => Ok(validate_local_state(state)),
        }
    }

    pub fn audit_cluster(&self) -> Result<PolicyReply, ClusterError> {
        let mut guard = lock_state(&self.inner);
        let state = &mut *guard;
        let state_json = Self::build_state_json(state);
        let mut pguard = lock_policy(&self.inner);
        match pguard.as_mut() {
            Some(client) => client.audit_state(&state_json).map_err(|e| ClusterError::Policy(e.to_string())),
            None => Ok(validate_local_state(state)),
        }
    }

    pub fn validate_migration_plan(&self, moves: &[(u64, u64, u64)]) -> Result<Option<PolicyReply>, ClusterError> {
        let guard = lock_state(&self.inner);
        let state = &*guard;
        let state_json = Self::build_state_json(state);
        let mut pguard = lock_policy(&self.inner);
        match pguard.as_mut() {
            Some(client) => {
                let plan = migration_plan_json(moves);
                client
                    .validate_migration(&state_json, &plan)
                    .map(Some)
                    .map_err(|e| ClusterError::Policy(e.to_string()))
            }
            None => Ok(None),
        }
    }

    pub fn optimize_cluster(
        &self,
        strategy: OptStrategy,
        opts: Option<AtlasOptOptions>,
        apply: bool,
    ) -> Result<OptimizeOutcome, ClusterError> {
        let mut plan_entries: Vec<PlanEntry> = Vec::new();
        let metrics: AtlasOptMetrics;
        let mut blood: Option<PolicyReply> = None;
        let mut moves: Vec<(u64, u64, u64)> = Vec::new();
        {
            let mut guard = lock_state(&self.inner);
            let state = &mut *guard;
            let mut c_hosts: Vec<AtlasOptHost> = Vec::new();
            let mut host_ids: Vec<u64> = Vec::new();
            let mut host_idx: HashMap<u64, i32> = HashMap::new();
            for h in state.hosts.values() {
                let idx = c_hosts.len() as i32;
                host_idx.insert(h.id, idx);
                host_ids.push(h.id);
                c_hosts.push(AtlasOptHost {
                    id: h.id,
                    physical_cpus: h.physical_cpus,
                    threads: h.threads,
                    ram_mb: h.ram_mb,
                    storage_gb: h.storage_gb,
                    net_mbps: h.net_mbps,
                    gpu_count: h.gpu_count,
                    vram_mb: h.vram_mb,
                    numa_nodes: h.numa_count(),
                    failure_domain: h.failure_domain,
                    online: if h.is_online() { 1 } else { 0 },
                    reserved: 0,
                    idle_watts: h.idle_watts,
                    peak_watts: h.peak_watts,
                });
            }
            let active_vms: Vec<&Vm> = state.vms.values().filter(|v| v.state.is_active()).collect();
            let mut vm_idx: HashMap<u64, u32> = HashMap::new();
            for (i, v) in active_vms.iter().enumerate() {
                vm_idx.insert(v.id, i as u32);
            }
            let mut specs: Vec<OptVmSpec> = Vec::with_capacity(active_vms.len());
            for v in &active_vms {
                let aff: Vec<u32> = v.affinity.iter().filter_map(|id| vm_idx.get(id).copied()).collect();
                let anti: Vec<u32> = v.anti_affinity.iter().filter_map(|id| vm_idx.get(id).copied()).collect();
                let current = v.host_id.and_then(|id| host_idx.get(&id).copied()).unwrap_or(-1);
                specs.push(OptVmSpec {
                    id: v.id,
                    tenant: (fnv1a64(v.tenant.as_bytes()) & 0xffff_ffff) as u32,
                    priority: v.priority as u32,
                    vcpu_max: v.resources.vcpu_max,
                    ram_max_mb: v.resources.ram_max_mb,
                    storage_gb: v.resources.storage_gb,
                    net_mbps: v.resources.net_mbps,
                    gpu: v.resources.gpu,
                    vram_mb: v.resources.vram_mb,
                    overcommit: v.overcommit.to_u8(),
                    numa_strict: v.numa_strict,
                    numa_node: v.numa_node.map(|n| n as i32).unwrap_or(-1),
                    affinity: aff,
                    anti,
                    current_host: current,
                    state: v.state.to_u64() as u32,
                    migration_cost: 0,
                });
            }
            let solved = optimizer::solve(&c_hosts, &specs, strategy, opts.as_ref())
                .map_err(|e| {
                    if e.code == 1 {
                        ClusterError::Invalid(format!("optimizer: {}", e.message))
                    } else {
                        ClusterError::Optimizer(format!("{}: {}", e.name, e.message))
                    }
                })?;
            metrics = solved.metrics;
            for (i, v) in active_vms.iter().enumerate() {
                let target_idx = solved.assignment.get(i).copied().unwrap_or(-1);
                let target_host_id = if target_idx >= 0 {
                    host_ids.get(target_idx as usize).copied().unwrap_or(0)
                } else {
                    0
                };
                let current_id = v.host_id.unwrap_or(0);
                let action = if target_host_id == 0 {
                    "reject"
                } else if current_id == 0 {
                    "place"
                } else if current_id == target_host_id {
                    "stay"
                } else {
                    "move"
                };
                plan_entries.push(PlanEntry {
                    vm_id: v.id,
                    current_host_id: current_id,
                    target_host_id,
                    action: action.to_string(),
                });
                if action == "move" {
                    moves.push((v.id, current_id, target_host_id));
                }
            }
            if !moves.is_empty() {
                let mut pguard = lock_policy(&self.inner);
                if let Some(client) = pguard.as_mut() {
                    let state_json = Self::build_state_json(state);
                    let plan = migration_plan_json(&moves);
                    match client.validate_migration(&state_json, &plan) {
                        Ok(reply) => blood = Some(reply),
                        Err(e) => return Err(ClusterError::Policy(e.to_string())),
                    }
                }
            }
        }
        let mut applied = 0usize;
        let mut apply_errors: Vec<String> = Vec::new();
        if apply {
            if let Some(b) = &blood {
                if !b.is_ok() {
                    apply_errors.push("policy rejected plan; apply skipped".into());
                } else {
                    for &(vm_id, _from, to) in &moves {
                        match self.migrate_vm(vm_id, to, None) {
                            Ok(_) => applied += 1,
                            Err(e) => apply_errors.push(format!("vm {} -> {}: {}", vm_id, to, e.message())),
                        }
                    }
                }
            } else {
                for &(vm_id, _from, to) in &moves {
                    match self.migrate_vm(vm_id, to, None) {
                        Ok(_) => applied += 1,
                        Err(e) => apply_errors.push(format!("vm {} -> {}: {}", vm_id, to, e.message())),
                    }
                }
            }
        }
        Ok(OptimizeOutcome {
            strategy: strategy.name().to_string(),
            metrics,
            plan: plan_entries,
            blood,
            applied,
            apply_errors,
        })
    }

    pub fn metrics_json(&self) -> Value {
        let guard = lock_state(&self.inner);
        let state = &*guard;
        let mut online_cap = [0.0f64; 6];
        let mut online_used = [0.0f64; 6];
        let active_hosts;
        let mut active_vms = 0u64;
        let mut used_set: Vec<u64> = Vec::new();
        for h in state.hosts.values() {
            if !h.is_online() {
                continue;
            }
            let caps = h.capacity_units();
            for r in 0..6 {
                online_cap[r] += caps[r];
            }
        }
        for v in state.vms.values() {
            if v.state.is_active() {
                active_vms += 1;
                if let Some(hid) = v.host_id {
                    if !used_set.contains(&hid) {
                        used_set.push(hid);
                    }
                }
                let d = v.demand();
                online_used[0] += d.cpu_milli as f64 / 1000.0;
                online_used[1] += d.ram_scaled as f64 / 3.0;
                online_used[2] += d.storage_gb as f64;
                online_used[3] += d.net_mbps as f64;
                online_used[4] += d.gpu as f64;
                online_used[5] += d.vram_mb as f64;
            }
        }
        active_hosts = used_set.len() as u64;
        let mut util = [0.0f64; 6];
        for r in 0..6 {
            util[r] = if online_cap[r] > 0.0 {
                (online_used[r] / online_cap[r]).clamp(0.0, 1.0)
            } else {
                0.0
            };
        }
        let mut total_free = 0u64;
        let mut total_largest = 0u64;
        let mut internal_waste = 0.0f64;
        let mut frag_sum = 0.0f64;
        let mut frag_hosts = 0u64;
        for h in state.hosts.values() {
            if let Some(a) = state.allocators.get(&h.id) {
                if let Ok(st) = a.stats() {
                    total_free += st.free_pages;
                    total_largest += st.largest_free_block;
                    internal_waste += st.internal_waste;
                    frag_sum += st.fragmentation;
                    frag_hosts += 1;
                }
            }
        }
        let fragmentation = if total_free > 0 {
            1.0 - (total_largest as f64 / total_free as f64)
        } else {
            0.0
        };
        let host_fragmentation_avg = if frag_hosts > 0 { frag_sum / frag_hosts as f64 } else { 0.0 };
        let pending = state.reservations.len() as u64;
        json!({
            "vms": state.vms.len(),
            "active_vms": active_vms,
            "hosts": state.hosts.len(),
            "active_hosts": active_hosts,
            "fragmentation": fragmentation,
            "host_fragmentation_avg": host_fragmentation_avg,
            "allocator_internal_waste_pages": internal_waste,
            "utilization": {
                "cpu": util[0],
                "ram": util[1],
                "storage": util[2],
                "net": util[3],
                "gpu": util[4],
                "vram": util[5],
            },
            "pending_reservations": pending,
            "reservations_expired": state.counters.reservations_expired,
            "migrations": state.counters.migrations_total,
            "rejected_operations": state.counters.rejected_ops,
            "failures": state.counters.failures,
            "recoveries": state.counters.recoveries,
            "operations_total": state.counters.operations_total,
            "validations_total": state.counters.validations_total,
            "wal_lsn": state.last_lsn,
            "policy_enabled": lock_policy(&self.inner).is_some(),
        })
    }

    pub fn events(&self, after_id: Option<u64>, limit: Option<usize>) -> (Vec<Event>, u64) {
        let guard = lock_state(&self.inner);
        let total = guard.events.len() as u64;
        let lim = limit.unwrap_or(200).min(2000);
        let filtered: Vec<Event> = guard
            .events
            .iter()
            .filter(|e| after_id.map(|a| e.id > a).unwrap_or(true))
            .take(lim)
            .cloned()
            .collect();
        (filtered, total)
    }

    pub fn shutdown(&self) {
        self.inner.stop.store(true, Ordering::SeqCst);
    }
}

fn state_last_lsn_update(wal: &mut Wal, _lsn: u64) {
    if wal.next_lsn == 0 {
        wal.next_lsn = 1;
    }
}

fn apply_replay_command(state: &mut State, cmd: &Command) {
    match cmd {
        Command::AddHost { host } => {
            state.next_host_id = state.next_host_id.max(host.id + 1);
            state.hosts.insert(host.id, host.clone());
        }
        Command::RemoveHost { id } => {
            state.hosts.remove(id);
            state.vms.retain(|_, v| v.host_id != Some(*id));
            state.reservations.retain(|_, r| r.host_id != *id);
        }
        Command::CreateVm { vm } => {
            state.next_vm_id = state.next_vm_id.max(vm.id + 1);
            let mut v = vm.clone();
            v.alloc_id = None;
            state.vms.insert(v.id, v);
        }
        Command::DeleteVm { id } => {
            state.vms.remove(id);
        }
        Command::UpdateVmHost { vm_id, to_host_id, history } => {
            if let Some(v) = state.vms.get_mut(vm_id) {
                v.host_id = Some(*to_host_id);
                v.state = VmState::Running;
                v.history.push(history.clone());
                state.counters.migrations_total += 1;
            }
        }
        Command::SetQuota { quota } => {
            state.quotas.insert(quota.tenant.clone(), quota.clone());
        }
        Command::Reserve { reservation } => {
            state.next_reservation_id = state.next_reservation_id.max(reservation.id + 1);
            let mut r = reservation.clone();
            r.alloc_id = None;
            state.reservations.insert(r.id, r);
        }
        Command::ReleaseReservation { id } | Command::ExpireReservation { id } => {
            state.reservations.remove(id);
        }
        Command::RecordIdempotency { key, record } => {
            state.idempotency.insert(key.clone(), record.clone());
        }
    }
}

fn normalize_next_ids(state: &mut State) {
    let max_host = state.hosts.keys().copied().max().unwrap_or(0);
    let max_vm = state.vms.keys().copied().max().unwrap_or(0);
    let max_res = state.reservations.keys().copied().max().unwrap_or(0);
    let max_ev = state.events.back().map(|e| e.id).unwrap_or(0);
    state.next_host_id = state.next_host_id.max(max_host + 1).max(1);
    state.next_vm_id = state.next_vm_id.max(max_vm + 1).max(1);
    state.next_reservation_id = state.next_reservation_id.max(max_res + 1).max(1);
    state.next_event_id = state.next_event_id.max(max_ev + 1).max(1);
    state.next_tx_id = state.next_tx_id.max(1);
}

fn rebuild_allocators(state: &mut State, cfg: &ClusterConfig) -> Result<(), ClusterError> {
    state.allocators.clear();
    for h in state.hosts.values() {
        let pages = pages_for_ram(h.ram_mb, cfg.page_mb);
        let a = PageAllocator::new(pages)
            .map_err(|e| ClusterError::Io(format!("rebuild allocator host {}: {}", h.id, e)))?;
        state.allocators.insert(h.id, a);
    }
    let mut vm_ids: Vec<u64> = state.vms.keys().copied().collect();
    vm_ids.sort_unstable();
    for vm_id in vm_ids {
        let (host_id, active, ram) = {
            let v = state.vms.get(&vm_id).unwrap();
            (v.host_id, v.state.is_active(), v.resources.ram_max_mb)
        };
        if !active {
            if let Some(v) = state.vms.get_mut(&vm_id) {
                v.alloc_id = None;
            }
            continue;
        }
        if let Some(hid) = host_id {
            if state.allocators.contains_key(&hid) {
                match alloc_pages(state, hid, ram, cfg.page_mb) {
                    Ok(aid) => {
                        if let Some(v) = state.vms.get_mut(&vm_id) {
                            v.alloc_id = Some(aid);
                        }
                    }
                    Err(e) => {
                        return Err(ClusterError::Capacity(format!(
                            "rebuild vm {} pages: {}",
                            vm_id,
                            e.message()
                        )));
                    }
                }
            }
        }
    }
    let res_ids: Vec<u64> = state.reservations.keys().copied().collect();
    for rid in res_ids {
        let (host_id, ram) = {
            let r = state.reservations.get(&rid).unwrap();
            (r.host_id, r.ram_mb)
        };
        if state.allocators.contains_key(&host_id) {
            match reserve_pages(state, host_id, ram, cfg.page_mb) {
                Ok((aid, reserved)) => {
                    if let Some(r) = state.reservations.get_mut(&rid) {
                        r.alloc_id = Some(aid);
                        r.alloc_reserved = reserved;
                    }
                }
                Err(e) => {
                    return Err(ClusterError::Capacity(format!(
                        "rebuild reservation {} pages: {}",
                        rid,
                        e.message()
                    )));
                }
            }
        }
    }
    Ok(())
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::find_policy_bin;
    use crate::types::{HostState, NumaNode, VmResources};
    use std::sync::Barrier;
    use std::thread;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn tdir(tag: &str) -> PathBuf {
        let n = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let p = std::env::temp_dir().join(format!(
            "atlas_cluster_{}_{}_{}",
            tag,
            std::process::id(),
            n
        ));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    fn cfg(tag: &str) -> ClusterConfig {
        let mut c = ClusterConfig::new(tdir(tag));
        c.expiry_tick_ms = 10;
        c.use_policy = false;
        c
    }

    fn mk_host(id: u64, threads: u32, ram_mb: u64) -> Host {
        Host {
            id,
            name: String::new(),
            physical_cpus: 0,
            threads,
            ram_mb,
            storage_gb: 10_000,
            net_mbps: 100_000,
            numa_nodes: Vec::new(),
            gpu_count: 0,
            vram_mb: 0,
            failure_domain: 0,
            state: HostState::Online,
            idle_watts: 50.0,
            peak_watts: 300.0,
        }
    }

    fn mk_vm(id: u64, tenant: &str, vcpu: u32, ram_mb: u64) -> Vm {
        let mut v = Vm::default();
        v.id = id;
        v.tenant = tenant.to_string();
        v.resources = VmResources {
            vcpu_min: vcpu,
            vcpu_max: vcpu,
            ram_min_mb: ram_mb,
            ram_max_mb: ram_mb,
            storage_gb: 100,
            net_mbps: 1000,
            gpu: 0,
            vram_mb: 0,
        };
        v
    }

    #[test]
    fn host_add_normalize_and_idempotent() {
        let c = Cluster::open(cfg("host_add")).unwrap();
        let h = c.add_host(mk_host(0, 8, 32768)).unwrap();
        assert_eq!(h.id, 1);
        assert_eq!(h.name, "host-1");
        assert_eq!(h.numa_nodes.len(), 1);
        assert_eq!(h.physical_cpus, 8);
        let again = c.add_host(h.clone()).unwrap();
        assert_eq!(again, h);
        let mut diff = mk_host(1, 16, 32768);
        diff.id = 1;
        let e = c.add_host(diff).unwrap_err();
        assert!(matches!(e, ClusterError::Conflict(_)));
        let h2 = c.add_host(mk_host(0, 4, 16384)).unwrap();
        assert_eq!(h2.id, 2);
        assert_eq!(c.list_hosts().len(), 2);
    }

    #[test]
    fn host_remove_requires_no_vms() {
        let c = Cluster::open(cfg("host_remove")).unwrap();
        let h = c.add_host(mk_host(0, 8, 32768)).unwrap();
        let vm = c.create_vm(mk_vm(0, "t1", 4, 8192), None).unwrap().vm;
        let e = c.remove_host(h.id).unwrap_err();
        assert!(matches!(e, ClusterError::Conflict(_)));
        let d = c.delete_vm(vm.id, None).unwrap();
        assert!(d.deleted);
        assert!(c.remove_host(h.id).unwrap());
        assert!(!c.remove_host(h.id).unwrap());
        assert_eq!(c.list_hosts().len(), 0);
    }

    #[test]
    fn create_vm_basic_and_allocator_pages() {
        let c = Cluster::open(cfg("vm_basic")).unwrap();
        let h = c.add_host(mk_host(0, 8, 32768)).unwrap();
        let out = c.create_vm(mk_vm(0, "t1", 4, 8192), None).unwrap();
        assert!(out.created && !out.replayed);
        assert_eq!(out.vm.state, VmState::Running);
        assert_eq!(out.vm.host_id, Some(h.id));
        assert!(out.vm.alloc_id.is_some());
        assert!(out.vm.history.iter().any(|x| x.op == "created"));
        let m = c.metrics_json();
        assert_eq!(m["vms"], json!(1));
        assert_eq!(m["active_hosts"], json!(1));
        assert!(m["utilization"]["cpu"].as_f64().unwrap() > 0.49);
        let rep = c.validate_cluster().unwrap();
        assert!(rep.is_ok());
        assert_eq!(rep.op, "local_validate");
    }

    #[test]
    fn create_vm_quota_rejected_state_unchanged() {
        let c = Cluster::open(cfg("quota")).unwrap();
        c.add_host(mk_host(0, 32, 131072)).unwrap();
        let q = Quota {
            tenant: "t1".into(),
            max_vms: 1,
            max_vcpu: 8,
            max_ram_mb: 65536,
            max_storage_gb: 10_000,
            max_gpu: 1,
        };
        c.set_quota(q).unwrap();
        let v1 = c.create_vm(mk_vm(0, "t1", 4, 8192), None).unwrap();
        let e = c.create_vm(mk_vm(0, "t1", 2, 4096), None).unwrap_err();
        assert!(matches!(e, ClusterError::Quota(_)));
        assert_eq!(c.list_vms().len(), 1);
        assert_eq!(c.get_vm(v1.vm.id).unwrap().id, v1.vm.id);
        let m = c.metrics_json();
        assert_eq!(m["rejected_operations"], json!(1));
        let v2 = c.create_vm(mk_vm(0, "t2", 2, 4096), None).unwrap();
        assert_eq!(c.list_vms().len(), 2);
        assert_eq!(v2.vm.id, v1.vm.id + 1);
    }

    #[test]
    fn create_vm_capacity_rejected_and_state_unchanged() {
        let c = Cluster::open(cfg("capacity")).unwrap();
        c.add_host(mk_host(0, 4, 8192)).unwrap();
        let ok = c.create_vm(mk_vm(0, "t1", 4, 8192), None).unwrap();
        let e = c.create_vm(mk_vm(0, "t2", 4, 8192), None).unwrap_err();
        assert!(matches!(e, ClusterError::Capacity(_)));
        assert_eq!(c.list_vms().len(), 1);
        assert_eq!(c.get_vm(ok.vm.id).unwrap().host_id, Some(1));
        let m = c.metrics_json();
        assert_eq!(m["rejected_operations"], json!(1));
        let (evs, _) = c.events(None, Some(50));
        assert!(evs.iter().any(|e| e.kind == "operation.rejected"));
    }

    #[test]
    fn create_vm_idempotent_key_and_same_id() {
        let c = Cluster::open(cfg("idem")).unwrap();
        c.add_host(mk_host(0, 16, 65536)).unwrap();
        let mut vm = mk_vm(0, "t1", 4, 8192);
        let first = c.create_vm(vm.clone(), Some("key-1")).unwrap();
        assert!(first.created);
        let second = c.create_vm(vm.clone(), Some("key-1")).unwrap();
        assert!(!second.created && second.replayed);
        assert_eq!(second.vm.id, first.vm.id);
        assert_eq!(c.list_vms().len(), 1);
        let mut diff = vm.clone();
        diff.resources.vcpu_max = 8;
        diff.resources.vcpu_min = 8;
        let e = c.create_vm(diff, Some("key-1")).unwrap_err();
        assert!(matches!(e, ClusterError::Conflict(_)));
        let mut explicit = mk_vm(77, "t2", 2, 4096);
        let e1 = c.create_vm(explicit.clone(), None).unwrap();
        assert!(e1.created);
        let e2 = c.create_vm(explicit.clone(), None).unwrap();
        assert!(!e2.created && e2.replayed);
        explicit.resources.vcpu_max = 4;
        explicit.resources.vcpu_min = 4;
        let e3 = c.create_vm(explicit, None).unwrap_err();
        assert!(matches!(e3, ClusterError::Conflict(_)));
        vm.id = 0;
        let third = c.create_vm(vm, Some("key-2")).unwrap();
        assert_eq!(third.vm.id, 78);
        assert_eq!(c.list_vms().len(), 3);
    }

    #[test]
    fn delete_vm_releases_pages_and_is_idempotent() {
        let c = Cluster::open(cfg("delete")).unwrap();
        c.add_host(mk_host(0, 8, 32768)).unwrap();
        let v = c.create_vm(mk_vm(0, "t1", 8, 32768), None).unwrap().vm;
        let d1 = c.delete_vm(v.id, None).unwrap();
        assert!(d1.deleted);
        let d2 = c.delete_vm(v.id, None).unwrap();
        assert!(!d2.deleted);
        let v2 = c.create_vm(mk_vm(0, "t1", 8, 32768), None).unwrap();
        assert!(v2.created);
        let m = c.metrics_json();
        assert_eq!(m["vms"], json!(1));
        let rep = c.validate_cluster().unwrap();
        assert!(rep.is_ok());
    }

    #[test]
    fn concurrent_creation_last_resources_only_one_succeeds() {
        let mut cc = cfg("concurrent");
        cc.use_policy = false;
        let c = Cluster::open(cc).unwrap();
        c.add_host(mk_host(0, 8, 16384)).unwrap();
        let barrier = Arc::new(Barrier::new(8));
        let mut handles = Vec::new();
        for i in 0..8u64 {
            let cl = c.clone();
            let b = Arc::clone(&barrier);
            handles.push(thread::spawn(move || {
                b.wait();
                let vm = mk_vm(0, &format!("t{}", i), 8, 16384);
                cl.create_vm(vm, None).map(|o| o.vm.id)
            }));
        }
        let mut ok = 0;
        for h in handles {
            if h.join().unwrap().is_ok() {
                ok += 1;
            }
        }
        assert_eq!(ok, 1);
        assert_eq!(c.list_vms().len(), 1);
        let m = c.metrics_json();
        assert_eq!(m["rejected_operations"], json!(7));
        let rep = c.validate_cluster().unwrap();
        assert!(rep.is_ok());
    }

    #[test]
    fn reservation_expiry_releases_resources() {
        let mut cc = cfg("reserve_expire");
        cc.reservation_ttl_ms = 40;
        cc.expiry_tick_ms = 10;
        let c = Cluster::open(cc).unwrap();
        let h = c.add_host(mk_host(0, 8, 32768)).unwrap();
        let r = c
            .reserve_resources(h.id, 8, 32768, 100, 1000, 0, 0, OvercommitPolicy::None, 0, Some(40))
            .unwrap();
        assert!(r.alloc_reserved);
        let e = c
            .reserve_resources(h.id, 1, 1024, 100, 1000, 0, 0, OvercommitPolicy::None, 0, Some(100))
            .unwrap_err();
        assert!(matches!(e, ClusterError::Capacity(_)));
        let e2 = c.create_vm(mk_vm(0, "t1", 8, 32768), None).unwrap_err();
        assert!(matches!(e2, ClusterError::Capacity(_)));
        let mut expired = false;
        for _ in 0..100 {
            if c.list_reservations().is_empty() {
                expired = true;
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(expired, "reservation should expire via scheduler");
        let v = c.create_vm(mk_vm(0, "t1", 8, 32768), None).unwrap();
        assert!(v.created);
        let m = c.metrics_json();
        assert!(m["reservations_expired"].as_u64().unwrap() >= 1);
        assert_eq!(m["pending_reservations"], json!(0));
        assert!(c.validate_cluster().unwrap().is_ok());
    }

    #[test]
    fn reservation_duplicate_vm_and_release_idempotent() {
        let c = Cluster::open(cfg("reserve_dup")).unwrap();
        let h = c.add_host(mk_host(0, 16, 65536)).unwrap();
        let r1 = c
            .reserve_resources(h.id, 2, 4096, 100, 1000, 0, 0, OvercommitPolicy::None, 55, Some(10_000))
            .unwrap();
        let e = c
            .reserve_resources(h.id, 2, 4096, 100, 1000, 0, 0, OvercommitPolicy::None, 55, Some(10_000))
            .unwrap_err();
        assert!(matches!(e, ClusterError::Conflict(_)));
        let r2 = c
            .reserve_resources(h.id, 2, 4096, 100, 1000, 0, 0, OvercommitPolicy::None, 56, Some(10_000))
            .unwrap();
        assert_ne!(r1.id, r2.id);
        assert!(c.release_reservation(r1.id).unwrap());
        assert!(!c.release_reservation(r1.id).unwrap());
        assert_eq!(c.list_reservations().len(), 1);
        assert!(c.validate_cluster().unwrap().is_ok());
    }

    #[test]
    fn affinity_and_anti_affinity_placement() {
        let c = Cluster::open(cfg("affinity")).unwrap();
        let h1 = c.add_host(mk_host(0, 16, 65536)).unwrap();
        let h2 = c.add_host(mk_host(0, 16, 65536)).unwrap();
        let v1 = c.create_vm(mk_vm(0, "t1", 4, 8192), None).unwrap().vm;
        let mut aff = mk_vm(0, "t1", 4, 8192);
        aff.affinity.push(v1.id);
        let v2 = c.create_vm(aff, None).unwrap().vm;
        assert_eq!(v1.host_id, v2.host_id);
        let mut anti = mk_vm(0, "t2", 4, 8192);
        anti.anti_affinity.push(v1.id);
        let v3 = c.create_vm(anti, None).unwrap().vm;
        assert_ne!(v3.host_id, v1.host_id);
        assert_eq!(v3.host_id, Some(h2.id));
        assert_eq!(v1.host_id, Some(h1.id));
        let mut anti_missing = mk_vm(0, "t2", 4, 8192);
        anti_missing.anti_affinity.push(999);
        let e = c.create_vm(anti_missing, None).unwrap_err();
        assert!(matches!(e, ClusterError::Conflict(_)));
        let rep = c.validate_cluster().unwrap();
        assert!(rep.is_ok());
    }

    #[test]
    fn anti_affinity_with_single_host_rejects_second() {
        let c = Cluster::open(cfg("anti_one")).unwrap();
        c.add_host(mk_host(0, 16, 65536)).unwrap();
        let v1 = c.create_vm(mk_vm(0, "t1", 4, 8192), None).unwrap().vm;
        let mut v2 = mk_vm(0, "t2", 4, 8192);
        v2.anti_affinity.push(v1.id);
        let e = c.create_vm(v2, None).unwrap_err();
        assert!(matches!(e, ClusterError::Capacity(_)));
        assert_eq!(c.list_vms().len(), 1);
    }

    #[test]
    fn numa_strict_admission_and_validation() {
        let c = Cluster::open(cfg("numa")).unwrap();
        let mut h = mk_host(0, 16, 65536);
        h.numa_nodes = vec![
            NumaNode { node_id: 0, cpus: 8, memory_mb: 32768 },
            NumaNode { node_id: 1, cpus: 8, memory_mb: 32768 },
        ];
        c.add_host(h).unwrap();
        let mut big = mk_vm(0, "t1", 12, 16384);
        big.numa_strict = true;
        big.numa_node = Some(0);
        let e = c.create_vm(big, None).unwrap_err();
        assert!(matches!(e, ClusterError::Capacity(_)));
        let mut a = mk_vm(0, "t1", 6, 16384);
        a.numa_strict = true;
        a.numa_node = Some(0);
        let va = c.create_vm(a, None).unwrap().vm;
        assert_eq!(va.host_id, Some(1));
        let mut b = mk_vm(0, "t1", 6, 16384);
        b.numa_strict = true;
        b.numa_node = Some(0);
        let e2 = c.create_vm(b, None).unwrap_err();
        assert!(matches!(e2, ClusterError::Capacity(_)));
        let mut d = mk_vm(0, "t1", 6, 16384);
        d.numa_strict = true;
        d.numa_node = Some(1);
        let vd = c.create_vm(d, None).unwrap().vm;
        assert_eq!(vd.host_id, Some(1));
        let rep = c.validate_cluster().unwrap();
        assert!(rep.is_ok(), "{:?}", rep.reasons);
    }

    #[test]
    fn overcommit_accounting_allows_more_vms() {
        let c = Cluster::open(cfg("overcommit")).unwrap();
        c.add_host(mk_host(0, 8, 65536)).unwrap();
        let mut a = mk_vm(0, "t1", 8, 32768);
        a.overcommit = OvercommitPolicy::Aggressive;
        let mut b = mk_vm(0, "t2", 8, 32768);
        b.overcommit = OvercommitPolicy::Aggressive;
        let v1 = c.create_vm(a, None).unwrap().vm;
        let v2 = c.create_vm(b, None).unwrap().vm;
        assert_eq!(v1.host_id, Some(1));
        assert_eq!(v2.host_id, Some(1));
        let cc = Cluster::open(cfg("overcommit_none")).unwrap();
        cc.add_host(mk_host(0, 8, 65536)).unwrap();
        let n1 = mk_vm(0, "t1", 8, 32768);
        let n2 = mk_vm(0, "t2", 8, 32768);
        assert!(cc.create_vm(n1, None).is_ok());
        let e = cc.create_vm(n2, None).unwrap_err();
        assert!(matches!(e, ClusterError::Capacity(_)));
    }

    #[test]
    fn gpu_and_storage_constraints() {
        let c = Cluster::open(cfg("gpu")).unwrap();
        c.add_host(mk_host(0, 16, 65536)).unwrap();
        let mut gv = mk_vm(0, "t1", 4, 8192);
        gv.resources.gpu = 1;
        gv.resources.vram_mb = 4096;
        let e = c.create_vm(gv.clone(), None).unwrap_err();
        assert!(matches!(e, ClusterError::Capacity(_)));
        let mut h2 = mk_host(0, 16, 65536);
        h2.gpu_count = 1;
        h2.vram_mb = 4096;
        c.add_host(h2).unwrap();
        let v = c.create_vm(gv, None).unwrap().vm;
        assert_eq!(v.host_id, Some(2));
    }

    #[test]
    fn migration_success_phases_and_idempotent_noop() {
        let c = Cluster::open(cfg("migrate_ok")).unwrap();
        let h1 = c.add_host(mk_host(0, 16, 65536)).unwrap();
        let h2 = c.add_host(mk_host(0, 16, 65536)).unwrap();
        let mut vm = mk_vm(0, "t1", 4, 8192);
        vm.host_id = Some(h1.id);
        let v = c.create_vm(vm, None).unwrap().vm;
        assert_eq!(v.host_id, Some(h1.id));
        let out = c.migrate_vm(v.id, h2.id, None).unwrap();
        assert!(!out.already_there && !out.cleanup_deferred);
        assert_eq!(out.from_host_id, h1.id);
        assert_eq!(out.to_host_id, h2.id);
        assert!(out.tx_id > 0);
        let v2 = c.get_vm(v.id).unwrap();
        assert_eq!(v2.host_id, Some(h2.id));
        assert_eq!(v2.state, VmState::Running);
        assert!(v2.history.iter().any(|h| h.op == "migration_reserved"));
        assert!(v2.history.iter().any(|h| h.op == "migrated"));
        assert!(v2.history.iter().any(|h| h.op == "migration_cleanup"));
        assert!(c.list_reservations().is_empty());
        let m = c.metrics_json();
        assert_eq!(m["migrations"], json!(1));
        let out2 = c.migrate_vm(v.id, h2.id, None).unwrap();
        assert!(out2.already_there);
        assert_eq!(c.metrics_json()["migrations"], json!(1));
        let rep = c.validate_cluster().unwrap();
        assert!(rep.is_ok(), "{:?}", rep.reasons);
        let (evs, _) = c.events(None, Some(100));
        for kind in [
            "migration.phase.prepare",
            "migration.phase.reserve",
            "migration.phase.transfer",
            "migration.committed",
            "migration.cleanup",
        ] {
            assert!(evs.iter().any(|e| e.kind == kind), "missing event {}", kind);
        }
    }

    #[test]
    fn migration_rejections_constraints_and_missing() {
        let c = Cluster::open(cfg("migrate_rej")).unwrap();
        let h1 = c.add_host(mk_host(0, 16, 65536)).unwrap();
        let h2 = c.add_host(mk_host(0, 8, 32768)).unwrap();
        let mut vm1 = mk_vm(0, "t1", 4, 8192);
        vm1.host_id = Some(h1.id);
        let v1 = c.create_vm(vm1, None).unwrap().vm;
        let mut vm2 = mk_vm(0, "t2", 4, 8192);
        vm2.host_id = Some(h1.id);
        vm2.anti_affinity.push(v1.id);
        let e = c.create_vm(vm2, None);
        assert!(e.is_err());
        let mut peer = mk_vm(0, "t2", 4, 8192);
        peer.host_id = Some(h2.id);
        let vp = c.create_vm(peer, None).unwrap().vm;
        let mut anti_vm = mk_vm(0, "t3", 4, 8192);
        anti_vm.host_id = Some(h1.id);
        anti_vm.anti_affinity.push(vp.id);
        let va = c.create_vm(anti_vm, None).unwrap().vm;
        let e1 = c.migrate_vm(va.id, h2.id, None).unwrap_err();
        assert!(matches!(e1, ClusterError::Conflict(_)));
        let mut aff_vm = mk_vm(0, "t4", 4, 8192);
        aff_vm.host_id = Some(h1.id);
        aff_vm.affinity.push(v1.id);
        let vf = c.create_vm(aff_vm, None).unwrap().vm;
        let e2 = c.migrate_vm(vf.id, h2.id, None).unwrap_err();
        assert!(matches!(e2, ClusterError::Conflict(_)));
        let e3 = c.migrate_vm(999, h2.id, None).unwrap_err();
        assert!(matches!(e3, ClusterError::NotFound(_)));
        let e4 = c.migrate_vm(v1.id, 999, None).unwrap_err();
        assert!(matches!(e4, ClusterError::NotFound(_)));
    }

    #[test]
    fn migration_fault_injection_each_phase_rolls_back() {
        for phase in ["prepare", "reserve", "transfer", "commit"] {
            let c = Cluster::open(cfg(&format!("fault_{}", phase))).unwrap();
            let h1 = c.add_host(mk_host(0, 16, 65536)).unwrap();
            let h2 = c.add_host(mk_host(0, 16, 65536)).unwrap();
            let mut vm = mk_vm(0, "t1", 4, 8192);
            vm.host_id = Some(h1.id);
            let v = c.create_vm(vm, None).unwrap().vm;
            let e = c.migrate_vm(v.id, h2.id, Some(phase)).unwrap_err();
            assert!(matches!(e, ClusterError::FaultInjected { .. }), "phase {}", phase);
            let after = c.get_vm(v.id).unwrap();
            assert_eq!(after.host_id, Some(h1.id), "phase {} stays source", phase);
            assert_eq!(after.state, VmState::Running);
            assert!(c.list_reservations().is_empty());
            let m = c.metrics_json();
            assert_eq!(m["migrations"], json!(0));
            assert!(m["failures"].as_u64().unwrap() >= 1);
            assert!(c.validate_cluster().unwrap().is_ok());
            let (evs, _) = c.events(None, Some(200));
            assert!(evs.iter().any(|e| e.kind == "migration.rolled_back"));
        }
    }

    #[test]
    fn migration_fault_cleanup_commits_and_defers_cleanup() {
        let c = Cluster::open(cfg("fault_cleanup")).unwrap();
        let h1 = c.add_host(mk_host(0, 16, 65536)).unwrap();
        let h2 = c.add_host(mk_host(0, 16, 65536)).unwrap();
        let mut vm = mk_vm(0, "t1", 4, 8192);
        vm.host_id = Some(h1.id);
        let v = c.create_vm(vm, None).unwrap().vm;
        let e = c.migrate_vm(v.id, h2.id, Some("cleanup")).unwrap_err();
        assert!(matches!(e, ClusterError::FaultInjected { phase } if phase == "cleanup"));
        let after = c.get_vm(v.id).unwrap();
        assert_eq!(after.host_id, Some(h2.id));
        assert_eq!(after.state, VmState::Running);
        assert!(c.list_reservations().is_empty());
        let m = c.metrics_json();
        assert_eq!(m["migrations"], json!(1));
        assert!(c.validate_cluster().unwrap().is_ok());
        let (evs, _) = c.events(None, Some(200));
        assert!(evs.iter().any(|e| e.kind == "migration.cleanup_deferred"));
    }

    #[test]
    fn wal_recovery_incomplete_migration_rolls_back() {
        let mut cc = cfg("wal_rollback");
        cc.use_policy = false;
        let c = Cluster::open(cc.clone()).unwrap();
        let h1 = c.add_host(mk_host(0, 16, 65536)).unwrap();
        let h2 = c.add_host(mk_host(0, 16, 65536)).unwrap();
        let mut vm = mk_vm(0, "t1", 4, 8192);
        vm.host_id = Some(h1.id);
        let v = c.create_vm(vm, None).unwrap().vm;
        c.snapshot().unwrap();
        drop(c);
        let wal_path = cc.data_dir.join("wal.log");
        {
            let (mut wal, _) = Wal::open(&wal_path).unwrap();
            wal.append(REC_BEGIN, 900, br#"{"op":"migrate"}"#, true).unwrap();
            wal.append(
                REC_PHASE,
                900,
                br#"{"phase":"prepare","vm_id":10,"tx_id":900}"#,
                true,
            )
            .unwrap();
            wal.append(
                REC_PHASE,
                900,
                br#"{"phase":"reserve","vm_id":10,"reservation_id":77,"tx_id":900}"#,
                true,
            )
            .unwrap();
        }
        let c2 = Cluster::open(cc).unwrap();
        let rep = c2.recovery_report();
        assert_eq!(rep.rolled_back_migrations, 1);
        assert!(rep.recovered_events >= 1);
        let after = c2.get_vm(v.id).unwrap();
        assert_eq!(after.host_id, Some(h1.id));
        assert_eq!(after.state, VmState::Running);
        assert!(c2.list_reservations().is_empty());
        let (evs, _) = c2.events(None, Some(200));
        assert!(evs.iter().any(|e| e.kind == "recovery.migration_rollback"));
        assert!(c2.validate_cluster().unwrap().is_ok());
        let _ = h2;
    }

    #[test]
    fn wal_recovery_committed_migration_rolls_forward_cleanup() {
        let cc = cfg("wal_cleanup");
        let c = Cluster::open(cc.clone()).unwrap();
        let h1 = c.add_host(mk_host(0, 16, 65536)).unwrap();
        let h2 = c.add_host(mk_host(0, 16, 65536)).unwrap();
        let mut vm = mk_vm(0, "t1", 4, 8192);
        vm.host_id = Some(h1.id);
        let v = c.create_vm(vm, None).unwrap().vm;
        c.snapshot().unwrap();
        drop(c);
        let wal_path = cc.data_dir.join("wal.log");
        {
            let (mut wal, _) = Wal::open(&wal_path).unwrap();
            wal.append(REC_BEGIN, 901, br#"{"op":"migrate"}"#, true).unwrap();
            wal.append(REC_PHASE, 901, br#"{"phase":"transfer","vm_id":10}"#, true).unwrap();
            let cmd = Command::UpdateVmHost {
                vm_id: v.id,
                to_host_id: h2.id,
                history: HistoryEntry {
                    op: "migrated".into(),
                    ts_ms: now_ms(),
                    detail: "replayed".into(),
                    tx_id: Some(901),
                },
            };
            let payload = serde_json::to_vec(&cmd).unwrap();
            wal.append(REC_COMMIT, 901, &payload, true).unwrap();
        }
        let c2 = Cluster::open(cc).unwrap();
        let rep = c2.recovery_report();
        assert!(rep.cleanup_rolled_forward >= 1);
        let after = c2.get_vm(v.id).unwrap();
        assert_eq!(after.host_id, Some(h2.id));
        assert_eq!(after.state, VmState::Running);
        let (evs, _) = c2.events(None, Some(200));
        assert!(evs.iter().any(|e| e.kind == "recovery.migration_cleanup_rollforward"));
        assert!(c2.validate_cluster().unwrap().is_ok());
    }

    #[test]
    fn wal_corruption_and_truncated_tail_recovery() {
        let cc = cfg("wal_corrupt");
        let c = Cluster::open(cc.clone()).unwrap();
        c.add_host(mk_host(0, 16, 65536)).unwrap();
        let v = c.create_vm(mk_vm(0, "t1", 4, 8192), None).unwrap().vm;
        drop(c);
        let wal_path = cc.data_dir.join("wal.log");
        let mut bytes = fs::read(&wal_path).unwrap();
        bytes.extend_from_slice(b"GARBAGE_TRAILING");
        fs::write(&wal_path, &bytes).unwrap();
        let c2 = Cluster::open(cc.clone()).unwrap();
        let rep = c2.recovery_report();
        assert!(rep.corrupted);
        assert!(c2.get_vm(v.id).is_some());
        let (evs, _) = c2.events(None, Some(200));
        assert!(evs.iter().any(|e| e.kind == "recovery.wal_corruption"));
        assert!(c2.validate_cluster().unwrap().is_ok());
        drop(c2);

        let cc2 = cfg("wal_trunc");
        let c3 = Cluster::open(cc2.clone()).unwrap();
        c3.add_host(mk_host(0, 16, 65536)).unwrap();
        let v3 = c3.create_vm(mk_vm(0, "t1", 4, 8192), None).unwrap().vm;
        drop(c3);
        let wal_path2 = cc2.data_dir.join("wal.log");
        let bytes2 = fs::read(&wal_path2).unwrap();
        let cut = bytes2.len().saturating_sub(5);
        fs::write(&wal_path2, &bytes2[..cut]).unwrap();
        let c4 = Cluster::open(cc2).unwrap();
        let rep4 = c4.recovery_report();
        assert!(rep4.incomplete_tail);
        assert!(c4.get_vm(v3.id).is_none());
        assert!(c4.validate_cluster().unwrap().is_ok());
        let vnew = c4.create_vm(mk_vm(0, "t1", 4, 8192), None).unwrap();
        assert!(vnew.created);
    }

    #[test]
    fn snapshot_restore_preserves_state_and_reservations() {
        let cc = cfg("snapshot_restore");
        let c = Cluster::open(cc.clone()).unwrap();
        let h = c.add_host(mk_host(0, 16, 65536)).unwrap();
        let v = c.create_vm(mk_vm(0, "t1", 4, 8192), None).unwrap().vm;
        let q = Quota {
            tenant: "t1".into(),
            max_vms: 5,
            max_vcpu: 32,
            max_ram_mb: 131072,
            max_storage_gb: 10000,
            max_gpu: 1,
        };
        c.set_quota(q.clone()).unwrap();
        let r = c
            .reserve_resources(h.id, 4, 8192, 100, 1000, 0, 0, OvercommitPolicy::None, 0, Some(120_000))
            .unwrap();
        let info = c.snapshot().unwrap();
        assert!(info.size > 0);
        drop(c);
        let c2 = Cluster::open(cc).unwrap();
        let rep = c2.recovery_report();
        assert!(rep.snapshot_loaded);
        let v2 = c2.get_vm(v.id).unwrap();
        assert_eq!(v2.host_id, Some(h.id));
        assert!(v2.alloc_id.is_some());
        let res2 = c2.list_reservations();
        assert_eq!(res2.len(), 1);
        assert_eq!(res2[0].id, r.id);
        assert!(res2[0].alloc_id.is_some());
        assert_eq!(c2.list_quotas().len(), 1);
        assert!(c2.validate_cluster().unwrap().is_ok());
        assert!(c2.release_reservation(r.id).unwrap());
        let v3 = c2.create_vm(mk_vm(0, "t2", 4, 8192), None).unwrap();
        assert!(v3.created);
        let m = c2.metrics_json();
        assert!(m["fragmentation"].as_f64().unwrap() >= 0.0);
        assert!(m["vms"].as_u64().unwrap() == 2);
    }

    #[test]
    fn replay_from_wal_without_snapshot_rebuilds_state() {
        let cc = cfg("wal_replay");
        let c = Cluster::open(cc.clone()).unwrap();
        let h = c.add_host(mk_host(0, 16, 65536)).unwrap();
        let v = c.create_vm(mk_vm(0, "t1", 4, 8192), None).unwrap().vm;
        let v2 = c.create_vm(mk_vm(0, "t1", 4, 8192), None).unwrap().vm;
        c.delete_vm(v2.id, None).unwrap();
        drop(c);
        let c2 = Cluster::open(cc).unwrap();
        let rep = c2.recovery_report();
        assert_eq!(rep.commits_applied, 4);
        assert!(c2.get_host(h.id).is_some());
        let vv = c2.get_vm(v.id).unwrap();
        assert_eq!(vv.host_id, Some(h.id));
        assert!(vv.alloc_id.is_some());
        assert!(c2.get_vm(v2.id).is_none());
        assert!(c2.validate_cluster().unwrap().is_ok());
        let v3 = c2.create_vm(mk_vm(0, "t1", 4, 8192), None).unwrap();
        assert!(v3.vm.id > v2.id);
        let m = c2.metrics_json();
        assert_eq!(m["vms"], json!(2));
    }

    #[test]
    fn events_and_metrics_fields() {
        let c = Cluster::open(cfg("events_metrics")).unwrap();
        c.add_host(mk_host(0, 8, 32768)).unwrap();
        let v1 = c.create_vm(mk_vm(0, "t1", 4, 8192), None).unwrap().vm;
        let v2 = c.create_vm(mk_vm(0, "t2", 2, 8192), None).unwrap().vm;
        let _ = c.create_vm(mk_vm(0, "t1", 8, 8192), None);
        let (evs, total) = c.events(None, Some(2));
        assert_eq!(evs.len(), 2);
        assert!(total >= 2);
        assert!(evs[0].id < evs[1].id);
        let after = c.events(Some(evs[0].id), Some(100)).0;
        assert!(after.iter().all(|e| e.id > evs[0].id));
        let m = c.metrics_json();
        for key in [
            "vms",
            "hosts",
            "active_hosts",
            "fragmentation",
            "utilization",
            "pending_reservations",
            "migrations",
            "rejected_operations",
            "failures",
            "recoveries",
        ] {
            assert!(m.get(key).is_some(), "missing metrics key {}", key);
        }
        assert_eq!(m["vms"], json!(2));
        assert_eq!(m["hosts"], json!(1));
        assert_eq!(m["rejected_operations"], json!(1));
        assert!(m["utilization"]["cpu"].as_f64().unwrap() > 0.5);
        assert_eq!(v1.host_id, Some(1));
        assert_eq!(v2.host_id, Some(1));
    }

    #[test]
    fn policy_integration_validate_audit_and_admission() {
        let bin = find_policy_bin().expect("policy daemon binary must be built before tests");
        let mut cc = cfg("policy_int");
        cc.use_policy = true;
        cc.policy_bin = Some(bin);
        let c = Cluster::open(cc).unwrap();
        c.add_host(mk_host(0, 8, 32768)).unwrap();
        let v = c.create_vm(mk_vm(0, "t1", 4, 8192), None).unwrap().vm;
        let val = c.validate_cluster().unwrap();
        assert!(val.is_ok(), "reasons {:?}", val.reasons);
        assert_eq!(val.op, "validate");
        let audit = c.audit_cluster().unwrap();
        assert!(audit.is_ok());
        assert_eq!(audit.verdict, "consistent");
        let q = Quota {
            tenant: "t1".into(),
            max_vms: 1,
            max_vcpu: 8,
            max_ram_mb: 65536,
            max_storage_gb: 10000,
            max_gpu: 1,
        };
        c.set_quota(q).unwrap();
        let e = c.create_vm(mk_vm(0, "t1", 2, 4096), None).unwrap_err();
        assert!(matches!(e, ClusterError::Quota(_)));
        assert_eq!(c.list_vms().len(), 1);
        let _ = v;
        let val2 = c.validate_cluster().unwrap();
        assert!(val2.is_ok());
    }

    #[test]
    fn optimize_cluster_plan_metrics_and_apply() {
        let c = Cluster::open(cfg("optimize")).unwrap();
        let mut host_ids = Vec::new();
        for _ in 0..4 {
            host_ids.push(c.add_host(mk_host(0, 32, 131072)).unwrap().id);
        }
        let mut vm_ids = Vec::new();
        for i in 0..8u64 {
            let mut vm = mk_vm(0, "t1", 4, 16384);
            vm.host_id = Some(host_ids[(i % 4) as usize]);
            vm_ids.push(c.create_vm(vm, None).unwrap().vm.id);
        }
        let mut opts = optimizer::default_options();
        opts.max_iters = 8000;
        opts.sa_restarts = 2;
        opts.threads = 2;
        opts.seed = 5;
        let out = c
            .optimize_cluster(OptStrategy::SimulatedAnnealing, Some(opts), false)
            .unwrap();
        assert_eq!(out.strategy, "sa");
        assert_eq!(out.plan.len(), 8);
        assert!(out.metrics.placed_vms == 8);
        assert!(out.blood.is_none());
        assert_eq!(out.applied, 0);
        assert!(out.plan.iter().any(|p| p.action == "move" || p.action == "stay"));
        let before = c.metrics_json()["vms"].as_u64().unwrap();
        assert_eq!(before, 8);
        let out_all = c
            .optimize_cluster(OptStrategy::Ffd, None, false)
            .unwrap();
        assert_eq!(out_all.strategy, "ffd");
        assert_eq!(out_all.plan.len(), 8);
        let mut cc = cfg("optimize_policy");
        cc.use_policy = true;
        cc.policy_bin = Some(find_policy_bin().expect("policy bin"));
        let cp = Cluster::open(cc).unwrap();
        let hp1 = cp.add_host(mk_host(0, 32, 131072)).unwrap();
        let hp2 = cp.add_host(mk_host(0, 32, 131072)).unwrap();
        for i in 0..4u64 {
            let mut vm = mk_vm(0, "t1", 4, 16384);
            vm.host_id = Some(if i < 2 { hp1.id } else { hp2.id });
            cp.create_vm(vm, None).unwrap();
        }
        let outp = cp.optimize_cluster(OptStrategy::Ffd, None, false).unwrap();
        let b = outp.blood.expect("blood validation present");
        assert!(b.is_ok(), "blood reasons {:?}", b.reasons);
        assert!(outp.plan.iter().any(|p| p.action == "move"));
        let _ = vm_ids.len();
    }

    #[test]
    fn snapshot_periodic_scheduler_not_required_but_expiry_runs() {
        let mut cc = cfg("timer");
        cc.expiry_tick_ms = 10;
        let c = Cluster::open(cc).unwrap();
        let h = c.add_host(mk_host(0, 8, 32768)).unwrap();
        c.reserve_resources(h.id, 2, 4096, 100, 1000, 0, 0, OvercommitPolicy::None, 0, Some(30))
            .unwrap();
        let mut gone = false;
        for _ in 0..100 {
            if c.list_reservations().is_empty() {
                gone = true;
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(gone);
        assert!(c.validate_cluster().unwrap().is_ok());
    }

    #[test]
    fn local_validation_catches_tampered_snapshot_state() {
        let cc = cfg("tamper");
        let c = Cluster::open(cc.clone()).unwrap();
        c.add_host(mk_host(0, 8, 32768)).unwrap();
        c.create_vm(mk_vm(0, "t1", 8, 32768), None).unwrap();
        c.snapshot().unwrap();
        drop(c);
        let snap_path = cc.data_dir.join("snapshot.bin");
        let (lsn, mut data, _) = crate::wal::read_snapshot::<SnapshotData>(&snap_path).unwrap();
        let v = data.vms.values_mut().next().unwrap();
        v.resources.vcpu_max = 16;
        v.resources.vcpu_min = 16;
        write_snapshot(&snap_path, lsn, &data).unwrap();
        let c2 = Cluster::open(cc).unwrap();
        let rep = c2.validate_cluster().unwrap();
        assert!(!rep.is_ok());
        assert!(rep.reasons.contains(&"host.capacity.exceeded".to_string()));
    }
}
