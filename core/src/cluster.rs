//! Cluster: the single-writer state machine plus the public operations of ATLAS.

use crate::json::Json;
use crate::metrics::{now_ms, Metrics};
use crate::model::*;
use crate::state::*;
use crate::wal::*;
use crate::{AtlasError, AtlasResult};
use atlas_bindings::policy::PolicyClient;
use atlas_bindings::{self, OptHost, OptVm, OptWeights, Strategy};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, RwLock};
use std::time::Instant;

#[derive(Clone, Debug)]
pub struct ClusterOptions {
    pub data_dir: Option<PathBuf>,
    pub policy_bin: Option<PathBuf>,
    pub wal_enabled: bool,
    pub reservation_ttl_ms: u64,
    pub policy_required: bool,
}

impl Default for ClusterOptions {
    fn default() -> Self {
        ClusterOptions {
            data_dir: None,
            policy_bin: None,
            wal_enabled: false,
            reservation_ttl_ms: 30_000,
            policy_required: false,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Idem<'a> {
    pub key: &'a str,
    pub hash: u64,
}

struct PolicySlot {
    client: Option<PolicyClient>,
    spawn_failures: u32,
}

pub struct Cluster {
    state: RwLock<State>,
    pub metrics: Metrics,
    policy: Mutex<PolicySlot>,
    pub opts: ClusterOptions,
    policy_required: AtomicBool,
    id_seq: AtomicU64,
    res_seq: AtomicU64,
}

#[derive(Clone, Debug, Default)]
pub struct RecoverReport {
    pub snapshot_lsn: u64,
    pub snapshot_records: u64,
    pub records_replayed: u64,
    pub torn_bytes: u64,
    pub corrupt_records: u64,
    pub open_txn_resolved: Option<String>,
    pub snapshot_error: Option<String>,
    pub applied_forwards: u64,
}

#[derive(Clone, Debug)]
pub struct HostInfo {
    pub spec: HostSpec,
    pub used_cpu: u64,
    pub used_ram_mb: u64,
    pub used_storage_gb: u64,
    pub used_net_mbps: u64,
    pub used_gpus: u32,
    pub used_vram_mb: u64,
    pub active_vms: u32,
    pub fragmentation: f64,
}

#[derive(Clone, Debug)]
pub struct VmInfo {
    pub id: VmId,
    pub tenant: TenantId,
    pub host: Option<HostId>,
    pub state: VmState,
    pub spec: VmSpec,
}

#[derive(Clone, Debug)]
pub struct ReservationInfo {
    pub id: u64,
    pub host: HostId,
    pub vm_id: VmId,
    pub expires_at_ms: u64,
}

#[derive(Clone, Debug)]
pub struct MigrationOutcome {
    pub vm: VmId,
    pub from: HostId,
    pub to: HostId,
    pub phases: Vec<&'static str>,
}

#[derive(Clone, Debug, Default)]
pub struct ClusterStats {
    pub hosts: usize,
    pub hosts_online: usize,
    pub vms: usize,
    pub vms_active: usize,
    pub vms_pending: usize,
    pub reservations_pending: usize,
    pub migrations_active: usize,
    pub fragmentation: f64,
    pub util_cpu: f64,
    pub util_ram: f64,
    pub util_storage: f64,
    pub util_net: f64,
    pub util_gpu: f64,
    pub util_vram: f64,
}

fn wal_path(dir: &std::path::Path) -> PathBuf {
    dir.join("wal.atl")
}
fn snap_path(dir: &std::path::Path) -> PathBuf {
    dir.join("snapshot.atl")
}

impl Cluster {
    pub fn new(opts: ClusterOptions) -> AtlasResult<Cluster> {
        let wal = if opts.wal_enabled {
            let dir = opts
                .data_dir
                .clone()
                .ok_or_else(|| AtlasError::Invalid("wal_enabled requires data_dir".into()))?;
            Some(Wal::open(&wal_path(&dir)).map_err(|e| AtlasError::Wal(format!("open wal: {e}")))?)
        } else {
            None
        };
        let policy_required = opts.policy_required;
        Ok(Cluster {
            state: RwLock::new(State::new(wal)),
            metrics: Metrics::new(),
            policy: Mutex::new(PolicySlot { client: None, spawn_failures: 0 }),
            opts,
            policy_required: AtomicBool::new(policy_required),
            id_seq: AtomicU64::new(1),
            res_seq: AtomicU64::new(1),
        })
    }

    /// Rebuilds the cluster from the snapshot + WAL, resolving an interrupted transaction.
    pub fn recover(opts: ClusterOptions) -> AtlasResult<(Cluster, RecoverReport)> {
        let dir = opts
            .data_dir
            .clone()
            .ok_or_else(|| AtlasError::Invalid("recover requires data_dir".into()))?;
        let mut st = State::new(None);
        st.replaying = true;
        let mut report = RecoverReport::default();

        let snap_lsn = match read_snapshot(&snap_path(&dir)) {
            Ok(Some(s)) => {
                for r in &s.records {
                    st.apply_record(r)?;
                }
                report.snapshot_lsn = s.lsn;
                report.snapshot_records = s.records.len() as u64;
                st.lsn = st.lsn.max(s.lsn);
                s.lsn
            }
            Ok(None) => 0,
            Err(e) => {
                report.snapshot_error = Some(format!("{e:?}"));
                0
            }
        };

        let bytes = read_file_bytes(&wal_path(&dir)).unwrap_or_default();
        let parsed = parse_records(&bytes);
        report.torn_bytes = parsed.torn_bytes as u64;
        report.corrupt_records = parsed.corrupt_records as u64;
        let valid_len = (bytes.len() - parsed.torn_bytes) as u64;

        let mut wal = Wal::open(&wal_path(&dir)).map_err(|e| AtlasError::Wal(format!("open wal: {e}")))?;
        wal.truncate(valid_len).map_err(|e| AtlasError::Wal(format!("truncate wal: {e}")))?;
        st.wal = Some(wal);

        let recs: Vec<Record> = parsed
            .records
            .into_iter()
            .filter(|r| r.lsn > snap_lsn)
            .collect();
        let mut open_begin: Option<usize> = None;
        for (i, r) in recs.iter().enumerate() {
            match r.kind {
                K_TX_BEGIN => open_begin = Some(i),
                K_TX_COMMIT | K_TX_ABORT => open_begin = None,
                _ => {}
            }
        }
        let (committed, tail): (Vec<Record>, Vec<Record>) = match open_begin {
            Some(i) => (recs[..i].to_vec(), recs[i..].to_vec()),
            None => (recs.clone(), Vec::new()),
        };
        for r in &committed {
            st.apply_record(r)?;
            st.lsn = st.lsn.max(r.lsn);
            report.records_replayed += 1;
        }
        if !tail.is_empty() {
            let txn = tail[0].txn;
            for r in &tail[1..] {
                if r.kind == K_TX_BEGIN || r.kind == K_TX_COMMIT || r.kind == K_TX_ABORT {
                    continue;
                }
                st.apply_record(r)?;
                st.lsn = st.lsn.max(r.lsn);
                report.records_replayed += 1;
            }
            let resolution = resolve_tail(&mut st, txn, &tail[1..], &mut report)?;
            report.open_txn_resolved = Some(resolution);
            report.applied_forwards += 1;
        }
        st.replaying = false;
        st.recovered += 1;
        st.torn_records += report.torn_bytes;

        let cluster = Cluster::new(ClusterOptions { wal_enabled: true, ..opts })?;
        if let Ok(mut g) = cluster.state.write() {
            *g = st;
        }
        cluster.id_seq.store(report_next_vm(&cluster), Ordering::Relaxed);
        cluster.res_seq.store(report_next_res(&cluster), Ordering::Relaxed);
        cluster.metrics.recoveries.fetch_add(1, Ordering::Relaxed);
        cluster.metrics.torn_records.fetch_add(report.torn_bytes, Ordering::Relaxed);
        Ok((cluster, report))
    }

    // ------------------------------------------------------------ basic accessors

    pub fn alloc_vm_id(&self) -> u64 {
        self.id_seq.fetch_add(1, Ordering::Relaxed)
    }
    pub fn alloc_res_id(&self) -> u64 {
        self.res_seq.fetch_add(1, Ordering::Relaxed)
    }
    pub fn policy_required(&self) -> bool {
        self.policy_required.load(Ordering::Relaxed)
    }
    pub fn set_policy_required(&self, v: bool) {
        self.policy_required.store(v, Ordering::Relaxed)
    }

    // ------------------------------------------------------------ hosts

    pub fn add_host(&self, spec: &HostSpec, idem: Option<Idem>) -> AtlasResult<HostInfo> {
        let t0 = Instant::now();
        let mut st = self.state.write().map_err(|_| AtlasError::Internal("lock poisoned".into()))?;
        let replay = idem_lookup(&st, idem)?;
        if let Some(s) = replay {
            return Err(AtlasError::IdempotentReplay(s));
        }
        if st.host_ix.contains_key(&spec.id) {
            self.metrics.ops_rejected.fetch_add(1, Ordering::Relaxed);
            return Err(AtlasError::Conflict(format!("host {} already exists", spec.id)));
        }
        let txn = next_txn(&mut st);
        let mut w = Writer::new();
        put_host_spec(&mut w, spec);
        st.log_and_apply(txn, K_TX_BEGIN, Vec::new())?;
        st.log_and_apply(txn, K_HOST_ADD, w.buf)?;
        st.log_and_apply(txn, K_TX_COMMIT, Vec::new())?;
        st.push_event("host_add", format!("host {} added", spec.id), spec.id, spec.threads as u64);
        let info = host_info(&st.hosts[st.host_ix[&spec.id]]);
        let json = host_info_json(&info).to_string();
        store_idem(&mut st, idem, &json);
        self.metrics.hosts_added.fetch_add(1, Ordering::Relaxed);
        self.metrics.wal_commits.fetch_add(1, Ordering::Relaxed);
        self.metrics.observe(t0.elapsed().as_micros() as u64);
        Ok(info)
    }

    pub fn remove_host(&self, id: HostId) -> AtlasResult<()> {
        let t0 = Instant::now();
        let mut st = self.state.write().map_err(|_| AtlasError::Internal("lock poisoned".into()))?;
        let ix = st
            .host_ix(id)
            .ok_or_else(|| AtlasError::NotFound(format!("host {id}")))?;
        let s = &st.hosts[ix];
        if s.active_vms > 0 || s.used_cpu > 0 || s.used_ram_mb > 0 || s.used_storage_gb > 0 {
            self.metrics.ops_rejected.fetch_add(1, Ordering::Relaxed);
            return Err(AtlasError::Conflict(format!("host {id} still hosts allocations")));
        }
        let txn = next_txn(&mut st);
        let mut w = Writer::new();
        w.u64(id);
        st.log_and_apply(txn, K_TX_BEGIN, Vec::new())?;
        st.log_and_apply(txn, K_HOST_REMOVE, w.buf)?;
        st.log_and_apply(txn, K_TX_COMMIT, Vec::new())?;
        st.push_event("host_remove", format!("host {id} removed"), id, 0);
        self.metrics.wal_commits.fetch_add(1, Ordering::Relaxed);
        self.metrics.observe(t0.elapsed().as_micros() as u64);
        Ok(())
    }

    pub fn hosts(&self) -> Vec<HostInfo> {
        match self.state.read() {
            Ok(st) => st.hosts.iter().map(|h| host_info(h)).collect(),
            Err(_) => Vec::new(),
        }
    }

    pub fn hosts_json(&self, limit: usize, offset: usize) -> Json {
        let hs = self.hosts();
        let items: Vec<Json> = hs
            .iter()
            .skip(offset)
            .take(if limit == 0 { usize::MAX } else { limit })
            .map(host_info_json)
            .collect();
        Json::obj(vec![
            ("count", Json::Int(hs.len() as i64)),
            ("hosts", Json::Arr(items)),
        ])
    }

    // ------------------------------------------------------------ VMs

    pub fn create_vm(&self, spec: &VmSpec, idem: Option<Idem>) -> AtlasResult<VmInfo> {
        let t0 = Instant::now();
        let mut st = self.state.write().map_err(|_| AtlasError::Internal("lock poisoned".into()))?;
        if let Some(s) = idem_lookup(&st, idem)? {
            return Err(AtlasError::IdempotentReplay(s));
        }
        if st.vms.contains_key(&spec.id) {
            self.metrics.ops_rejected.fetch_add(1, Ordering::Relaxed);
            return Err(AtlasError::Conflict(format!("vm {} already exists", spec.id)));
        }
        quota_check(&st, spec)?;
        let ix = choose_host(&mut st, spec, None)?;
        let host_id = st.hosts[ix].spec.id;
        let txn = next_txn(&mut st);
        let mut w = Writer::new();
        put_vm_spec(&mut w, spec);
        w.u64(host_id);
        st.log_and_apply(txn, K_TX_BEGIN, Vec::new())?;
        st.log_and_apply(txn, K_VM_CREATE, w.buf)?;
        st.log_and_apply(txn, K_TX_COMMIT, Vec::new())?;
        st.push_event("vm_create", format!("vm {} on host {}", spec.id, host_id), spec.id, host_id);
        let vm = st.vms.get(&spec.id).unwrap();
        let info = vm_info(vm);
        let json = vm_info_json(&info).to_string();
        store_idem(&mut st, idem, &json);
        self.metrics.vm_created.fetch_add(1, Ordering::Relaxed);
        self.metrics.wal_commits.fetch_add(1, Ordering::Relaxed);
        self.metrics.observe(t0.elapsed().as_micros() as u64);
        Ok(info)
    }

    pub fn delete_vm(&self, id: VmId) -> AtlasResult<()> {
        let t0 = Instant::now();
        let mut st = self.state.write().map_err(|_| AtlasError::Internal("lock poisoned".into()))?;
        let vm = st
            .vms
            .get(&id)
            .ok_or_else(|| AtlasError::NotFound(format!("vm {id}")))?;
        if vm.state == VmState::Migrating || st.migrations.contains_key(&id) {
            self.metrics.ops_rejected.fetch_add(1, Ordering::Relaxed);
            return Err(AtlasError::Conflict(format!("vm {id} has a migration in progress")));
        }
        let txn = next_txn(&mut st);
        let mut w = Writer::new();
        w.u64(id);
        st.log_and_apply(txn, K_TX_BEGIN, Vec::new())?;
        st.log_and_apply(txn, K_VM_DELETE, w.buf)?;
        st.log_and_apply(txn, K_TX_COMMIT, Vec::new())?;
        st.push_event("vm_delete", format!("vm {id} deleted"), id, 0);
        self.metrics.vm_deleted.fetch_add(1, Ordering::Relaxed);
        self.metrics.wal_commits.fetch_add(1, Ordering::Relaxed);
        self.metrics.observe(t0.elapsed().as_micros() as u64);
        Ok(())
    }

    pub fn vms(&self) -> Vec<VmInfo> {
        match self.state.read() {
            Ok(st) => st.vms.values().map(vm_info).collect(),
            Err(_) => Vec::new(),
        }
    }

    pub fn vms_json(&self, limit: usize, offset: usize) -> Json {
        let vs = self.vms();
        let items: Vec<Json> = vs
            .iter()
            .skip(offset)
            .take(if limit == 0 { usize::MAX } else { limit })
            .map(vm_info_json)
            .collect();
        Json::obj(vec![
            ("count", Json::Int(vs.len() as i64)),
            ("vms", Json::Arr(items)),
        ])
    }

    // ------------------------------------------------------------ reservations

    pub fn reserve_vm(&self, spec: &VmSpec, ttl_ms: Option<u64>, idem: Option<Idem>) -> AtlasResult<ReservationInfo> {
        let t0 = Instant::now();
        let mut st = self.state.write().map_err(|_| AtlasError::Internal("lock poisoned".into()))?;
        if let Some(s) = idem_lookup(&st, idem)? {
            return Err(AtlasError::IdempotentReplay(s));
        }
        if st.vms.contains_key(&spec.id) {
            return Err(AtlasError::Conflict(format!("vm {} already exists", spec.id)));
        }
        quota_check(&st, spec)?;
        let ix = choose_host(&mut st, spec, None)?;
        let host_id = st.hosts[ix].spec.id;
        let rid = self.alloc_res_id();
        let ttl = ttl_ms.unwrap_or(self.opts.reservation_ttl_ms);
        let expires = now_ms() + ttl;
        let txn = next_txn(&mut st);
        let mut w = Writer::new();
        w.u64(rid);
        w.u64(host_id);
        put_vm_spec(&mut w, spec);
        w.u64(expires);
        st.log_and_apply(txn, K_TX_BEGIN, Vec::new())?;
        st.log_and_apply(txn, K_RESERVE, w.buf)?;
        st.log_and_apply(txn, K_TX_COMMIT, Vec::new())?;
        st.push_event("reserve", format!("reservation {rid} for vm {}", spec.id), rid, host_id);
        let info = ReservationInfo { id: rid, host: host_id, vm_id: spec.id, expires_at_ms: expires };
        let json = res_info_json(&info).to_string();
        store_idem(&mut st, idem, &json);
        self.metrics.wal_commits.fetch_add(1, Ordering::Relaxed);
        self.metrics.observe(t0.elapsed().as_micros() as u64);
        Ok(info)
    }

    pub fn commit_reservation(&self, rid: u64) -> AtlasResult<VmInfo> {
        let t0 = Instant::now();
        let mut st = self.state.write().map_err(|_| AtlasError::Internal("lock poisoned".into()))?;
        let res = st
            .reservations
            .get(&rid)
            .ok_or_else(|| AtlasError::NotFound(format!("reservation {rid}")))?;
        if res.state != ResState::Pending {
            return Err(AtlasError::Conflict(format!("reservation {rid} is not pending")));
        }
        if now_ms() > res.expires_at_ms {
            return Err(AtlasError::Conflict(format!("reservation {rid} expired")));
        }
        let vm_id = res.vm_spec.id;
        let txn = next_txn(&mut st);
        let mut w = Writer::new();
        w.u64(rid);
        st.log_and_apply(txn, K_TX_BEGIN, Vec::new())?;
        st.log_and_apply(txn, K_RESERVE_COMMIT, w.buf)?;
        st.log_and_apply(txn, K_TX_COMMIT, Vec::new())?;
        st.push_event("reserve_commit", format!("reservation {rid} committed"), rid, vm_id);
        let vm = st.vms.get(&vm_id).unwrap();
        let info = vm_info(vm);
        self.metrics.vm_created.fetch_add(1, Ordering::Relaxed);
        self.metrics.wal_commits.fetch_add(1, Ordering::Relaxed);
        self.metrics.observe(t0.elapsed().as_micros() as u64);
        Ok(info)
    }

    /// Expires pending reservations; returns how many were rolled back.
    pub fn expire_reservations(&self, now: u64) -> usize {
        let mut expired = Vec::new();
        if let Ok(mut st) = self.state.write() {
            for (rid, r) in st.reservations.iter() {
                if r.state == ResState::Pending && r.expires_at_ms <= now {
                    expired.push(*rid);
                }
            }
            expired.sort_unstable();
            for rid in &expired {
                let txn = next_txn(&mut st);
                let mut w = Writer::new();
                w.u64(*rid);
                let _ = st.log_and_apply(txn, K_TX_BEGIN, Vec::new());
                let _ = st.log_and_apply(txn, K_RESERVE_EXPIRE, w.buf);
                let _ = st.log_and_apply(txn, K_TX_COMMIT, Vec::new());
                st.push_event("reserve_expire", format!("reservation {rid} expired"), *rid, 0);
            }
        }
        self.metrics
            .reservation_expiries
            .fetch_add(expired.len() as u64, Ordering::Relaxed);
        expired.len()
    }

    pub fn reservations_json(&self) -> Json {
        let mut items = Vec::new();
        if let Ok(st) = self.state.read() {
            for r in st.reservations.values() {
                items.push(Json::obj(vec![
                    ("id", Json::Int(r.id as i64)),
                    ("host", Json::Int(r.host as i64)),
                    ("vm", Json::Int(r.vm_spec.id as i64)),
                    ("expires_at_ms", Json::Int(r.expires_at_ms as i64)),
                    ("state", Json::Str(res_state_name(r.state).to_string())),
                ]));
            }
        }
        Json::obj(vec![("count", Json::Int(items.len() as i64)), ("reservations", Json::Arr(items))])
    }

    // ------------------------------------------------------------ migration

    pub fn migrate_vm(&self, vm_id: VmId, target: Option<HostId>, fail_phase: Option<u8>) -> AtlasResult<MigrationOutcome> {
        let t0 = Instant::now();
        let mut st = self.state.write().map_err(|_| AtlasError::Internal("lock poisoned".into()))?;
        let vm = st
            .vms
            .get(&vm_id)
            .ok_or_else(|| AtlasError::NotFound(format!("vm {vm_id}")))?;
        if vm.state != VmState::Active {
            return Err(AtlasError::Conflict(format!("vm {vm_id} is not active")));
        }
        let from = vm.host.ok_or_else(|| AtlasError::Conflict(format!("vm {vm_id} has no host")))?;
        if st.migrations.contains_key(&vm_id) {
            return Err(AtlasError::Conflict(format!("vm {vm_id} already migrating")));
        }
        let spec = vm.spec.clone();
        let to_ix = match target {
            Some(t) => {
                if t == from {
                    return Err(AtlasError::Invalid("target host equals source".into()));
                }
                st.host_ix(t).ok_or_else(|| AtlasError::NotFound(format!("host {t}")))?
            }
            None => choose_host(&mut st, &spec, Some(from))?,
        };
        let to = st.hosts[to_ix].spec.id;
        // preflight the destination allocation before writing any record
        match st.hosts[to_ix].try_alloc(&spec, false, false) {
            Ok(g) => {
                st.hosts[to_ix]
                    .release_grant(&spec, &g, false)
                    .map_err(|e| AtlasError::Internal(format!("preflight release: {e:?}")))?;
            }
            Err(e) => {
                self.metrics.ops_rejected.fetch_add(1, Ordering::Relaxed);
                return Err(e);
            }
        }
        let txn = next_txn(&mut st);
        let mut phases: Vec<&'static str> = Vec::new();
        st.log_and_apply(txn, K_TX_BEGIN, Vec::new())?;
        mig_phase(&mut st, txn, vm_id, from, to, PH_PREPARE, &mut phases)?;
        if fail_phase == Some(0) {
            self.metrics.migrations_failed.fetch_add(1, Ordering::Relaxed);
            return Err(AtlasError::CrashSimulated);
        }
        mig_phase(&mut st, txn, vm_id, from, to, PH_RESERVE, &mut phases)?;
        if fail_phase == Some(1) {
            self.metrics.migrations_failed.fetch_add(1, Ordering::Relaxed);
            return Err(AtlasError::CrashSimulated);
        }
        mig_phase(&mut st, txn, vm_id, from, to, PH_TRANSFER, &mut phases)?;
        if fail_phase == Some(2) {
            self.metrics.migrations_failed.fetch_add(1, Ordering::Relaxed);
            return Err(AtlasError::CrashSimulated);
        }
        mig_phase(&mut st, txn, vm_id, from, to, PH_COMMIT, &mut phases)?;
        if fail_phase == Some(3) {
            self.metrics.migrations_failed.fetch_add(1, Ordering::Relaxed);
            return Err(AtlasError::CrashSimulated);
        }
        mig_phase(&mut st, txn, vm_id, from, to, PH_CLEANUP, &mut phases)?;
        if fail_phase == Some(4) {
            self.metrics.migrations_failed.fetch_add(1, Ordering::Relaxed);
            return Err(AtlasError::CrashSimulated);
        }
        st.log_and_apply(txn, K_TX_COMMIT, Vec::new())?;
        let cur_lsn = st.lsn;
        if let Some(vm) = st.vms.get_mut(&vm_id) {
            vm.history.push(VmOp { op: "migrate", host: Some(to), seq: cur_lsn });
            if vm.history.len() > 16 {
                vm.history.remove(0);
            }
        }
        st.push_event("migrate", format!("vm {vm_id} migrated {from} -> {to}"), vm_id, to);
        self.metrics.migrations_ok.fetch_add(1, Ordering::Relaxed);
        self.metrics.wal_commits.fetch_add(1, Ordering::Relaxed);
        self.metrics.observe(t0.elapsed().as_micros() as u64);
        Ok(MigrationOutcome { vm: vm_id, from, to, phases })
    }

    pub fn migrations_json(&self) -> Json {
        let mut items = Vec::new();
        if let Ok(st) = self.state.read() {
            for m in st.migrations.values() {
                items.push(Json::obj(vec![
                    ("vm", Json::Int(m.vm as i64)),
                    ("from", Json::Int(m.from as i64)),
                    ("to", Json::Int(m.to as i64)),
                    ("phase", Json::Str(phase_name(m.phase).to_string())),
                ]));
            }
        }
        Json::obj(vec![("count", Json::Int(items.len() as i64)), ("migrations", Json::Arr(items))])
    }

    // ------------------------------------------------------------ stats & metrics

    pub fn stats(&self) -> ClusterStats {
        let mut s = ClusterStats::default();
        let Ok(st) = self.state.read() else { return s };
        s.hosts = st.hosts.len();
        s.hosts_online = st.hosts.iter().filter(|h| h.spec.state.schedulable()).count();
        s.vms = st.vms.len();
        for v in st.vms.values() {
            match v.state {
                VmState::Active => s.vms_active += 1,
                VmState::Pending | VmState::Migrating => s.vms_pending += 1,
            }
        }
        s.reservations_pending = st.reservations.len();
        s.migrations_active = st.migrations.len();
        let (mut free_blocks, mut free_units) = (0u64, 0u64);
        let (mut su, mut sc) = ([0u64; 6], [0u64; 6]);
        for h in &st.hosts {
            let ast = h.ram.stats();
            free_blocks += ast.largest_free_block;
            free_units += ast.free_units;
            let caps = [h.spec.threads as u64, h.spec.ram_mb, h.spec.storage_gb, h.spec.net_mbps, h.spec.gpus as u64, h.spec.vram_mb];
            let used = [h.used_cpu, h.used_ram_mb, h.used_storage_gb, h.used_net_mbps, h.used_gpus as u64, h.used_vram_mb];
            for i in 0..6 {
                su[i] += used[i];
                sc[i] += caps[i];
            }
        }
        s.fragmentation = if free_units > 0 { 1.0 - free_blocks as f64 / free_units as f64 } else { 0.0 };
        let ratio = |i: usize| if sc[i] > 0 { su[i] as f64 / sc[i] as f64 } else { 0.0 };
        s.util_cpu = ratio(0);
        s.util_ram = ratio(1);
        s.util_storage = ratio(2);
        s.util_net = ratio(3);
        s.util_gpu = ratio(4);
        s.util_vram = ratio(5);
        s
    }

    pub fn metrics_json(&self) -> Json {
        let st = self.stats();
        let lat = self.metrics.latency();
        let g = |a: &AtomicU64| a.load(Ordering::Relaxed) as i64;
        Json::obj(vec![
            ("ops_total", Json::Int(g(&self.metrics.ops_total))),
            ("ops_per_second", Json::Num(self.metrics.ops_per_sec())),
            ("latency_us", Json::obj(vec![
                ("p50", Json::Int(lat.p50 as i64)),
                ("p95", Json::Int(lat.p95 as i64)),
                ("p99", Json::Int(lat.p99 as i64)),
                ("samples", Json::Int(lat.count as i64)),
            ])),
            ("vms", Json::obj(vec![
                ("total", Json::Int(st.vms as i64)),
                ("active", Json::Int(st.vms_active as i64)),
                ("pending_or_migrating", Json::Int(st.vms_pending as i64)),
            ])),
            ("hosts", Json::obj(vec![
                ("total", Json::Int(st.hosts as i64)),
                ("online", Json::Int(st.hosts_online as i64)),
            ])),
            ("fragmentation", Json::Num(st.fragmentation)),
            ("utilization", Json::obj(vec![
                ("cpu", Json::Num(st.util_cpu)),
                ("ram", Json::Num(st.util_ram)),
                ("storage", Json::Num(st.util_storage)),
                ("network", Json::Num(st.util_net)),
                ("gpu", Json::Num(st.util_gpu)),
                ("vram", Json::Num(st.util_vram)),
            ])),
            ("reservations_pending", Json::Int(st.reservations_pending as i64)),
            ("migrations_active", Json::Int(st.migrations_active as i64)),
            ("migrations_ok", Json::Int(g(&self.metrics.migrations_ok))),
            ("migrations_failed", Json::Int(g(&self.metrics.migrations_failed))),
            ("operations_rejected", Json::Int(g(&self.metrics.ops_rejected))),
            ("reservation_expiries", Json::Int(g(&self.metrics.reservation_expiries))),
            ("failures", Json::obj(vec![
                ("policy_failures", Json::Int(g(&self.metrics.policy_failures))),
                ("migration_failures", Json::Int(g(&self.metrics.migrations_failed))),
            ])),
            ("recoveries", Json::Int(g(&self.metrics.recoveries))),
            ("torn_records_bytes", Json::Int(g(&self.metrics.torn_records))),
            ("wal_commits", Json::Int(g(&self.metrics.wal_commits))),
            ("snapshots", Json::Int(g(&self.metrics.snapshots))),
        ])
    }

    // ------------------------------------------------------------ events

    pub fn events(&self, since: u64, limit: usize) -> Vec<Event> {
        match self.state.read() {
            Ok(st) => st
                .events
                .iter()
                .filter(|e| e.seq > since)
                .take(if limit == 0 { usize::MAX } else { limit })
                .cloned()
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    pub fn events_json(&self, since: u64, limit: usize) -> Json {
        let evs: Vec<Json> = self
            .events(since, limit)
            .iter()
            .map(|e| {
                Json::obj(vec![
                    ("seq", Json::Int(e.seq as i64)),
                    ("ts_ms", Json::Int(e.ts_ms as i64)),
                    ("kind", Json::Str(e.kind.to_string())),
                    ("msg", Json::Str(e.msg.clone())),
                    ("a", Json::Int(e.a as i64)),
                    ("b", Json::Int(e.b as i64)),
                ])
            })
            .collect();
        Json::obj(vec![("count", Json::Int(evs.len() as i64)), ("events", Json::Arr(evs))])
    }
}

// ---------------------------------------------------------------- helpers

fn mig_phase(
    st: &mut State,
    txn: u64,
    vm_id: u64,
    from: u64,
    to: u64,
    ph: u8,
    phases: &mut Vec<&'static str>,
) -> AtlasResult<()> {
    let mut w = Writer::new();
    w.u64(vm_id);
    w.u64(from);
    w.u64(to);
    w.u8(ph);
    st.log_and_apply(txn, K_MIG_PHASE, w.buf)?;
    phases.push(phase_name(ph));
    Ok(())
}

fn next_txn(st: &mut State) -> u64 {
    let t = st.next_txn;
    st.next_txn += 1;
    t
}

fn host_info(h: &HostSlot) -> HostInfo {
    HostInfo {
        spec: h.spec.clone(),
        used_cpu: h.used_cpu,
        used_ram_mb: h.used_ram_mb,
        used_storage_gb: h.used_storage_gb,
        used_net_mbps: h.used_net_mbps,
        used_gpus: h.used_gpus,
        used_vram_mb: h.used_vram_mb,
        active_vms: h.active_vms,
        fragmentation: h.ram.stats().fragmentation,
    }
}

fn host_info_json(h: &HostInfo) -> Json {
    Json::obj(vec![
        ("id", Json::Int(h.spec.id as i64)),
        ("cpus_phys", Json::Int(h.spec.cpus_phys as i64)),
        ("threads", Json::Int(h.spec.threads as i64)),
        ("ram_mb", Json::Int(h.spec.ram_mb as i64)),
        ("storage_gb", Json::Int(h.spec.storage_gb as i64)),
        ("net_mbps", Json::Int(h.spec.net_mbps as i64)),
        ("numa_nodes", Json::Int(h.spec.numa_nodes as i64)),
        ("gpus", Json::Int(h.spec.gpus as i64)),
        ("vram_mb", Json::Int(h.spec.vram_mb as i64)),
        ("failure_domain", Json::Int(h.spec.failure_domain as i64)),
        ("power_idle_w", Json::Int(h.spec.power_idle_w as i64)),
        ("power_peak_w", Json::Int(h.spec.power_peak_w as i64)),
        ("state", Json::Str(host_state_name(h.spec.state).to_string())),
        ("active_vms", Json::Int(h.active_vms as i64)),
        ("fragmentation", Json::Num(h.fragmentation)),
        ("used", Json::obj(vec![
            ("cpu", Json::Int(h.used_cpu as i64)),
            ("ram_mb", Json::Int(h.used_ram_mb as i64)),
            ("storage_gb", Json::Int(h.used_storage_gb as i64)),
            ("net_mbps", Json::Int(h.used_net_mbps as i64)),
            ("gpus", Json::Int(h.used_gpus as i64)),
            ("vram_mb", Json::Int(h.used_vram_mb as i64)),
        ])),
    ])
}

fn vm_info(v: &Vm) -> VmInfo {
    VmInfo {
        id: v.spec.id,
        tenant: v.spec.tenant,
        host: v.host,
        state: v.state,
        spec: v.spec.clone(),
    }
}

fn vm_info_json(v: &VmInfo) -> Json {
    Json::obj(vec![
        ("id", Json::Int(v.id as i64)),
        ("tenant", Json::Int(v.tenant as i64)),
        ("host", match v.host {
            Some(h) => Json::Int(h as i64),
            None => Json::Null,
        }),
        ("state", Json::Str(vm_state_name(v.state).to_string())),
        ("cpu_min", Json::Int(v.spec.cpu_min as i64)),
        ("cpu_max", Json::Int(v.spec.cpu_max as i64)),
        ("ram_min_mb", Json::Int(v.spec.ram_min_mb as i64)),
        ("ram_max_mb", Json::Int(v.spec.ram_max_mb as i64)),
        ("storage_gb", Json::Int(v.spec.storage_gb as i64)),
        ("net_mbps", Json::Int(v.spec.net_mbps as i64)),
        ("gpus", Json::Int(v.spec.gpus as i64)),
        ("vram_mb", Json::Int(v.spec.vram_mb as i64)),
        ("priority", Json::Int(v.spec.priority as i64)),
        ("affinity_group", Json::Int(v.spec.affinity_group as i64)),
        ("anti_affinity_group", Json::Int(v.spec.anti_affinity_group as i64)),
        ("numa_strict", Json::Bool(v.spec.numa_strict)),
        ("overcommit", Json::Int(v.spec.overcommit as i64)),
    ])
}

fn res_info_json(r: &ReservationInfo) -> Json {
    Json::obj(vec![
        ("id", Json::Int(r.id as i64)),
        ("host", Json::Int(r.host as i64)),
        ("vm", Json::Int(r.vm_id as i64)),
        ("expires_at_ms", Json::Int(r.expires_at_ms as i64)),
        ("state", Json::Str("pending".to_string())),
    ])
}

pub fn host_state_name(s: HostState) -> &'static str {
    match s {
        HostState::Online => "online",
        HostState::Draining => "draining",
        HostState::Offline => "offline",
    }
}

pub fn vm_state_name(s: VmState) -> &'static str {
    match s {
        VmState::Active => "active",
        VmState::Migrating => "migrating",
        VmState::Pending => "pending",
    }
}

pub fn res_state_name(s: ResState) -> &'static str {
    match s {
        ResState::Pending => "pending",
        ResState::Committed => "committed",
        ResState::Expired => "expired",
        ResState::RolledBack => "rolled_back",
    }
}

pub fn phase_name(p: u8) -> &'static str {
    match p {
        PH_PREPARE => "prepare",
        PH_RESERVE => "reserve",
        PH_TRANSFER => "transfer",
        PH_COMMIT => "commit",
        PH_CLEANUP => "cleanup",
        PH_ABORT => "abort",
        _ => "unknown",
    }
}

fn idem_lookup(st: &State, idem: Option<Idem>) -> AtlasResult<Option<String>> {
    let Some(i) = idem else { return Ok(None) };
    if let Some(e) = st.idem.get(i.key) {
        if e.hash == i.hash {
            return Ok(Some(e.response.clone()));
        }
        return Err(AtlasError::IdempotencyConflict);
    }
    Ok(None)
}

fn store_idem(st: &mut State, idem: Option<Idem>, response: &str) {
    if let Some(i) = idem {
        st.idem.insert(
            i.key.to_string(),
            IdemEntry { hash: i.hash, response: response.to_string() },
        );
        if st.idem.len() > 100_000 {
            let mut keys: Vec<String> = st.idem.keys().take(1000).cloned().collect();
            keys.sort();
            for k in keys {
                st.idem.remove(&k);
            }
        }
    }
}

fn report_next_vm(cluster: &Cluster) -> u64 {
    cluster.state.read().map(|st| st.next_vm_id).unwrap_or(1)
}
fn report_next_res(cluster: &Cluster) -> u64 {
    cluster.state.read().map(|st| st.next_res_id).unwrap_or(1)
}

fn quota_check(st: &State, spec: &VmSpec) -> AtlasResult<()> {
    let Some(t) = st.tenants.get(&spec.tenant) else { return Ok(()) };
    let need_cpu = spec.cpu_reserve() as u64;
    let need_ram = spec.ram_reserve_mb();
    if t.used_vcpu + need_cpu > t.quota_vcpu {
        return Err(AtlasError::Quota(format!("tenant {} vcpu quota exceeded", t.id)));
    }
    if t.used_ram_mb + need_ram > t.quota_ram_mb {
        return Err(AtlasError::Quota(format!("tenant {} ram quota exceeded", t.id)));
    }
    if t.used_storage_gb + spec.storage_gb > t.quota_storage_gb {
        return Err(AtlasError::Quota(format!("tenant {} storage quota exceeded", t.id)));
    }
    if t.used_vms + 1 > t.quota_vms {
        return Err(AtlasError::Quota(format!("tenant {} vm quota exceeded", t.id)));
    }
    Ok(())
}

/// Chooses the host for a VM: affinity pin, then the C++ optimizer over free capacities,
/// then a linear scan using the real allocator for exact feasibility.
fn choose_host(st: &mut State, spec: &VmSpec, exclude: Option<HostId>) -> AtlasResult<usize> {
    if spec.affinity_group != 0 {
        let mut found: Option<HostId> = None;
        for vm in st.vms.values() {
            if vm.state == VmState::Active && vm.spec.affinity_group == spec.affinity_group {
                if let Some(h) = vm.host {
                    found = Some(h);
                    break;
                }
            }
        }
        if let Some(h) = found {
            if Some(h) != exclude {
                let ix = st
                    .host_ix(h)
                    .ok_or_else(|| AtlasError::NotFound(format!("host {h}")))?;
                if preflight(st, ix, spec) {
                    return Ok(ix);
                }
                return Err(AtlasError::Capacity(format!(
                    "affinity group {} host {h} cannot fit vm {}",
                    spec.affinity_group, spec.id
                )));
            }
        }
    }
    // optimizer pass over the current free capacities
    let hosts: Vec<OptHost> = st
        .hosts
        .iter()
        .map(|h| {
            let mut oh = host_to_opt(
                &h.spec,
                h.free_cpu(),
                h.free_ram_mb(),
                h.free_storage_gb(),
                h.free_net_mbps(),
                h.free_gpus(),
                h.free_vram_mb(),
            );
            if Some(h.spec.id) == exclude || h.free_cpu() == 0 || h.free_ram_mb() == 0 {
                oh.online = 0;
            }
            oh
        })
        .collect();
    let vms = vec![vm_to_opt(spec, None)];
    let mut w = OptWeights::default();
    w.threads = 1;
    if let Ok(plan) = atlas_bindings::opt_plan_compute(&hosts, &vms, &w, Strategy::Wmrs) {
        let hi = plan.host_of(0);
        if hi >= 0 {
            let ix = hi as usize;
            if Some(st.hosts[ix].spec.id) != exclude && preflight(st, ix, spec) {
                return Ok(ix);
            }
        }
    }
    // fallback: first host that the real allocator accepts
    for ix in 0..st.hosts.len() {
        if Some(st.hosts[ix].spec.id) == exclude {
            continue;
        }
        if preflight(st, ix, spec) {
            return Ok(ix);
        }
    }
    Err(AtlasError::Capacity("no host can fit the workload".into()))
}

fn preflight(st: &mut State, ix: usize, spec: &VmSpec) -> bool {
    match st.hosts[ix].try_alloc(spec, true, false) {
        Ok(g) => {
            let _ = st.hosts[ix].release_grant(spec, &g, true);
            true
        }
        Err(_) => false,
    }
}

fn resolve_tail(st: &mut State, txn: u64, effects: &[Record], report: &mut RecoverReport) -> AtlasResult<String> {
    let names: Vec<&'static str> = effects.iter().map(|r| kind_name(r.kind)).collect();
    let last_mig = effects.iter().rev().find(|r| r.kind == K_MIG_PHASE);
    if let Some(m) = last_mig {
        let mut rd = Reader::new(&m.payload);
        let vm = rd.u64().unwrap_or(0);
        let from = rd.u64().unwrap_or(0);
        let to = rd.u64().unwrap_or(0);
        let phase = rd.u8().unwrap_or(0);
        match phase {
            PH_PREPARE | PH_RESERVE | PH_TRANSFER => {
                let mut w = Writer::new();
                w.u64(vm);
                w.u64(from);
                w.u64(to);
                w.u8(PH_ABORT);
                st.log_and_apply(txn, K_MIG_PHASE, w.buf)?;
                st.log_and_apply(txn, K_TX_ABORT, Vec::new())?;
                report.applied_forwards += 1;
                Ok(format!("migration aborted at phase {}", phase_name(phase)))
            }
            PH_COMMIT => {
                let mut w = Writer::new();
                w.u64(vm);
                w.u64(from);
                w.u64(to);
                w.u8(PH_CLEANUP);
                st.log_and_apply(txn, K_MIG_PHASE, w.buf)?;
                st.log_and_apply(txn, K_TX_COMMIT, Vec::new())?;
                Ok("migration completed (cleanup replayed)".to_string())
            }
            PH_CLEANUP => {
                st.log_and_apply(txn, K_TX_COMMIT, Vec::new())?;
                Ok("migration committed (cleanup already durable)".to_string())
            }
            PH_ABORT => {
                st.log_and_apply(txn, K_TX_ABORT, Vec::new())?;
                Ok("migration abort finalized".to_string())
            }
            other => Err(AtlasError::Wal(format!("bad migration phase {other}"))),
        }
    } else {
        st.log_and_apply(txn, K_TX_COMMIT, Vec::new())?;
        Ok(format!("forward commit of {}", names.join(",")))
    }
}

#[derive(Clone, Debug)]
pub struct OptResult {
    pub strategy: &'static str,
    pub metrics: atlas_bindings::OptMetrics,
    pub assignments: Vec<(u64, i64)>,
    pub violations: usize,
    pub valid: bool,
}

#[derive(Clone, Debug, Default)]
pub struct SnapshotInfo {
    pub lsn: u64,
    pub records: u64,
    pub bytes: u64,
    pub path: String,
    pub wal_truncated: bool,
}

#[derive(Clone, Debug, Default)]
pub struct ValidateReport {
    pub invariants_ok: bool,
    pub invariants_error: Option<String>,
    pub hosts: usize,
    pub vms: usize,
    pub tenants: usize,
    pub reservations: usize,
    pub blood_ok: Option<bool>,
    pub blood_violations: Vec<String>,
    pub blood_checked: Option<Json>,
    pub blood_digest: Option<String>,
    pub blood_error: Option<String>,
}

impl ValidateReport {
    pub fn json(&self) -> Json {
        Json::obj(vec![
            ("ok", Json::Bool(self.invariants_ok && self.blood_ok.unwrap_or(true))),
            ("invariants_ok", Json::Bool(self.invariants_ok)),
            ("invariants_error", match &self.invariants_error {
                Some(e) => Json::Str(e.clone()),
                None => Json::Null,
            }),
            ("hosts", Json::Int(self.hosts as i64)),
            ("vms", Json::Int(self.vms as i64)),
            ("tenants", Json::Int(self.tenants as i64)),
            ("reservations", Json::Int(self.reservations as i64)),
            ("blood", Json::obj(vec![
                ("ok", match self.blood_ok { Some(b) => Json::Bool(b), None => Json::Null }),
                ("violations", Json::Arr(self.blood_violations.iter().map(|s| Json::Str(s.clone())).collect())),
                ("checked", self.blood_checked.clone().unwrap_or(Json::Null)),
                ("digest", match &self.blood_digest { Some(d) => Json::Str(d.clone()), None => Json::Null }),
                ("error", match &self.blood_error { Some(e) => Json::Str(e.clone()), None => Json::Null }),
            ])),
        ])
    }
}

/// Builds the audit payload sent to the Blood policy engine.
pub fn state_snapshot_json(st: &State) -> Json {
    let mut hosts = Vec::new();
    for h in &st.hosts {
        hosts.push(Json::obj(vec![
            ("id", Json::Int(h.spec.id as i64)),
            ("cpu", Json::Int(h.spec.threads as i64)),
            ("ram_mb", Json::Int(h.spec.ram_mb as i64)),
            ("storage_gb", Json::Int(h.spec.storage_gb as i64)),
            ("net_mbps", Json::Int(h.spec.net_mbps as i64)),
            ("gpus", Json::Int(h.spec.gpus as i64)),
            ("vram_mb", Json::Int(h.spec.vram_mb as i64)),
            ("online", Json::Bool(h.spec.state.schedulable())),
            ("used_cpu", Json::Int(h.used_cpu as i64)),
            ("used_ram_mb", Json::Int(h.used_ram_mb as i64)),
            ("used_storage_gb", Json::Int(h.used_storage_gb as i64)),
            ("used_net_mbps", Json::Int(h.used_net_mbps as i64)),
            ("used_gpus", Json::Int(h.used_gpus as i64)),
            ("used_vram_mb", Json::Int(h.used_vram_mb as i64)),
            ("active_vms", Json::Int(h.active_vms as i64)),
        ]));
    }
    let mut vms = Vec::new();
    for v in st.vms.values() {
        vms.push(Json::obj(vec![
            ("id", Json::Int(v.spec.id as i64)),
            ("host", match v.host { Some(h) => Json::Int(h as i64), None => Json::Null }),
            ("tenant", Json::Int(v.spec.tenant as i64)),
            ("state", Json::Str(vm_state_name(v.state).to_string())),
            ("billed_cpu", Json::Int(cpu_units_of(&v.spec) as i64)),
            ("billed_ram_mb", Json::Int((ram_units_of(&v.spec) * RAM_UNIT_MB) as i64)),
            ("req_cpu", Json::Int(v.spec.cpu_reserve() as i64)),
            ("req_ram_mb", Json::Int(v.spec.ram_reserve_mb() as i64)),
            ("storage_gb", Json::Int(v.spec.storage_gb as i64)),
            ("net_mbps", Json::Int(v.spec.net_mbps as i64)),
            ("gpus", Json::Int(v.spec.gpus as i64)),
            ("vram_mb", Json::Int(v.spec.vram_mb as i64)),
        ]));
    }
    let mut tenants = Vec::new();
    for t in st.tenants.values() {
        tenants.push(Json::obj(vec![
            ("id", Json::Int(t.id as i64)),
            ("quota_vcpu", Json::Int(t.quota_vcpu.min(i64::MAX as u64) as i64)),
            ("quota_ram_mb", Json::Int(t.quota_ram_mb.min(i64::MAX as u64) as i64)),
            ("quota_storage_gb", Json::Int(t.quota_storage_gb.min(i64::MAX as u64) as i64)),
            ("quota_vms", Json::Int(t.quota_vms as i64)),
            ("used_vcpu", Json::Int(t.used_vcpu as i64)),
            ("used_ram_mb", Json::Int(t.used_ram_mb as i64)),
            ("used_storage_gb", Json::Int(t.used_storage_gb as i64)),
            ("used_vms", Json::Int(t.used_vms as i64)),
        ]));
    }
    let mut reservations = Vec::new();
    for r in st.reservations.values() {
        reservations.push(Json::obj(vec![
            ("id", Json::Int(r.id as i64)),
            ("host", Json::Int(r.host as i64)),
            ("vm", Json::Int(r.vm_spec.id as i64)),
            ("tenant", Json::Int(r.vm_spec.tenant as i64)),
            ("billed_cpu", Json::Int(cpu_units_of(&r.vm_spec) as i64)),
            ("billed_ram_mb", Json::Int((ram_units_of(&r.vm_spec) * RAM_UNIT_MB) as i64)),
            ("req_cpu", Json::Int(r.vm_spec.cpu_reserve() as i64)),
            ("req_ram_mb", Json::Int(r.vm_spec.ram_reserve_mb() as i64)),
            ("storage_gb", Json::Int(r.vm_spec.storage_gb as i64)),
            ("net_mbps", Json::Int(r.vm_spec.net_mbps as i64)),
            ("gpus", Json::Int(r.vm_spec.gpus as i64)),
            ("vram_mb", Json::Int(r.vm_spec.vram_mb as i64)),
        ]));
    }
    let mut migrations = Vec::new();
    for m in st.migrations.values() {
        migrations.push(Json::obj(vec![
            ("vm", Json::Int(m.vm as i64)),
            ("from", Json::Int(m.from as i64)),
            ("to", Json::Int(m.to as i64)),
            ("phase", Json::Str(phase_name(m.phase).to_string())),
        ]));
    }
    Json::obj(vec![
        ("v", Json::Int(1)),
        ("op", Json::Str("audit".to_string())),
        ("now_ms", Json::Int(now_ms() as i64)),
        ("hosts", Json::Arr(hosts)),
        ("vms", Json::Arr(vms)),
        ("tenants", Json::Arr(tenants)),
        ("reservations", Json::Arr(reservations)),
        ("migrations", Json::Arr(migrations)),
    ])
}

impl Cluster {
    fn policy_request(&self, req: &Json) -> AtlasResult<Json> {
        let path = self
            .opts
            .policy_bin
            .clone()
            .ok_or_else(|| AtlasError::PolicyUnavailable("no policy binary configured".into()))?;
        let mut slot = self
            .policy
            .lock()
            .map_err(|_| AtlasError::Internal("policy lock poisoned".into()))?;
        if slot.client.is_none() {
            match PolicyClient::spawn(path.to_string_lossy().as_ref()) {
                Ok(c) => slot.client = Some(c),
                Err(e) => {
                    slot.spawn_failures += 1;
                    self.metrics.policy_failures.fetch_add(1, Ordering::Relaxed);
                    return Err(AtlasError::PolicyUnavailable(e.message));
                }
            }
        }
        let line = req.to_string();
        let resp = slot.client.as_mut().unwrap().request(&line);
        match resp {
            Ok(s) => crate::json::parse(&s)
                .map_err(|e| AtlasError::PolicyUnavailable(format!("bad policy response: {e}"))),
            Err(e) => {
                slot.client = None;
                self.metrics.policy_failures.fetch_add(1, Ordering::Relaxed);
                Err(AtlasError::PolicyUnavailable(e.message))
            }
        }
    }

    /// Sends the full state snapshot to Blood so it can audit it independently.
    pub fn policy_audit(&self) -> AtlasResult<Json> {
        let req = match self.state.read() {
            Ok(st) => state_snapshot_json(&st),
            Err(_) => return Err(AtlasError::Internal("lock poisoned".into())),
        };
        self.policy_request(&req)
    }

    /// Runs the Blood bounded model check on demand.
    pub fn policy_verify(&self) -> AtlasResult<Json> {
        let req = Json::obj(vec![
            ("v", Json::Int(1)),
            ("op", Json::Str("verify".to_string())),
        ]);
        self.policy_request(&req)
    }

    /// Admission check performed by Blood for a candidate VM on a candidate host.
    pub fn policy_admit(&self, spec: &VmSpec, host: HostId) -> AtlasResult<Json> {
        let st = self.state.read().map_err(|_| AtlasError::Internal("lock poisoned".into()))?;
        let h = st
            .host(host)
            .ok_or_else(|| AtlasError::NotFound(format!("host {host}")))?;
        let t = st.tenants.get(&spec.tenant);
        let req = Json::obj(vec![
            ("v", Json::Int(1)),
            ("op", Json::Str("admit".to_string())),
            ("host", Json::obj(vec![
                ("id", Json::Int(h.spec.id as i64)),
                ("online", Json::Bool(h.spec.state.schedulable())),
                ("free_cpu", Json::Int(h.free_cpu() as i64)),
                ("free_ram_mb", Json::Int(h.free_ram_mb() as i64)),
                ("free_storage_gb", Json::Int(h.free_storage_gb() as i64)),
                ("free_net_mbps", Json::Int(h.free_net_mbps() as i64)),
                ("free_gpus", Json::Int(h.free_gpus() as i64)),
                ("free_vram_mb", Json::Int(h.free_vram_mb() as i64)),
                ("numa_nodes", Json::Int(h.spec.numa_nodes as i64)),
            ])),
            ("vm", Json::obj(vec![
                ("id", Json::Int(spec.id as i64)),
                ("cpu", Json::Int(spec.cpu_reserve() as i64)),
                ("ram_mb", Json::Int(spec.ram_reserve_mb() as i64)),
                ("storage_gb", Json::Int(spec.storage_gb as i64)),
                ("net_mbps", Json::Int(spec.net_mbps as i64)),
                ("gpus", Json::Int(spec.gpus as i64)),
                ("vram_mb", Json::Int(spec.vram_mb as i64)),
                ("numa_strict", Json::Bool(spec.numa_strict)),
                ("tenant", Json::Int(spec.tenant as i64)),
            ])),
            ("tenant", match t {
                Some(t) => Json::obj(vec![
                    ("id", Json::Int(t.id as i64)),
                    ("quota_vcpu", Json::Int(t.quota_vcpu.min(i64::MAX as u64) as i64)),
                    ("quota_ram_mb", Json::Int(t.quota_ram_mb.min(i64::MAX as u64) as i64)),
                    ("quota_storage_gb", Json::Int(t.quota_storage_gb.min(i64::MAX as u64) as i64)),
                    ("quota_vms", Json::Int(t.quota_vms as i64)),
                    ("used_vcpu", Json::Int(t.used_vcpu as i64)),
                    ("used_ram_mb", Json::Int(t.used_ram_mb as i64)),
                    ("used_storage_gb", Json::Int(t.used_storage_gb as i64)),
                    ("used_vms", Json::Int(t.used_vms as i64)),
                ]),
                None => Json::Null,
            }),
        ]);
        drop(st);
        self.policy_request(&req)
    }

    pub fn validate(&self, with_blood: bool) -> ValidateReport {
        let mut rep = ValidateReport::default();
        let snap = match self.state.read() {
            Ok(st) => {
                rep.hosts = st.hosts.len();
                rep.vms = st.vms.len();
                rep.tenants = st.tenants.len();
                rep.reservations = st.reservations.len();
                match st.check_invariants() {
                    Ok(()) => rep.invariants_ok = true,
                    Err(e) => {
                        rep.invariants_ok = false;
                        rep.invariants_error = Some(format!("{e:?}"));
                    }
                }
                state_snapshot_json(&st)
            }
            Err(_) => {
                rep.invariants_error = Some("lock poisoned".into());
                return rep;
            }
        };
        if with_blood && self.opts.policy_bin.is_some() {
            match self.policy_request(&snap) {
                Ok(v) => {
                    let ok = v.bool_or("ok", false);
                    rep.blood_ok = Some(ok);
                    rep.blood_digest = v.get("digest").and_then(|d| d.as_str()).map(|s| s.to_string());
                    rep.blood_checked = v.get("checked").cloned();
                    if let Some(arr) = v.get("violations").and_then(|x| x.as_arr()) {
                        rep.blood_violations =
                            arr.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect();
                    }
                }
                Err(e) => {
                    rep.blood_ok = Some(false);
                    rep.blood_error = Some(format!("{e:?}"));
                }
            }
        }
        rep
    }

    pub fn optimize(&self, strategy: Strategy, w: &OptWeights, want: usize) -> AtlasResult<OptResult> {
        let t0 = Instant::now();
        let st = self.state.read().map_err(|_| AtlasError::Internal("lock poisoned".into()))?;
        let hosts: Vec<OptHost> = st.hosts.iter().map(|h| opt_host_online(&h.spec)).collect();
        let mut vms: Vec<OptVm> = st.vms.values().map(|v| vm_to_opt(&v.spec, v.host)).collect();
        vms.sort_by_key(|v| v.id);
        drop(st);
        let plan = atlas_bindings::opt_plan_compute(&hosts, &vms, w, strategy)
            .map_err(|e| AtlasError::Optimizer(format!("{} ({})", e.message, e.code)))?;
        let violations = atlas_bindings::opt_validate(&hosts, &vms, &plan)
            .map_err(|e| AtlasError::Optimizer(format!("{} ({})", e.message, e.code)))?;
        let metrics = plan.metrics();
        let n = plan.n_vms();
        let mut assignments = Vec::new();
        for i in 0..n.min(want) {
            assignments.push((plan.vm_id(i), plan.host_of(i)));
        }
        self.metrics.observe(t0.elapsed().as_micros() as u64);
        Ok(OptResult {
            strategy: strategy.name(),
            metrics,
            assignments,
            violations,
            valid: violations == 0,
        })
    }

    pub fn snapshot(&self) -> AtlasResult<SnapshotInfo> {
        let mut st = self.state.write().map_err(|_| AtlasError::Internal("lock poisoned".into()))?;
        let dir = self
            .opts
            .data_dir
            .clone()
            .ok_or_else(|| AtlasError::Invalid("snapshot requires data_dir".into()))?;
        let mut records = Vec::new();
        for h in &st.hosts {
            let mut w = Writer::new();
            put_host_spec(&mut w, &h.spec);
            records.push(Record::new(0, 0, K_HOST_ADD, w.buf));
        }
        let mut vm_ids: Vec<VmId> = st.vms.keys().copied().collect();
        vm_ids.sort_unstable();
        for id in &vm_ids {
            let v = &st.vms[id];
            if let Some(host) = v.host {
                let mut w = Writer::new();
                put_vm_spec(&mut w, &v.spec);
                w.u64(host);
                records.push(Record::new(0, 0, K_VM_CREATE, w.buf));
            }
        }
        let mut res_ids: Vec<u64> = st.reservations.keys().copied().collect();
        res_ids.sort_unstable();
        for rid in &res_ids {
            let r = &st.reservations[rid];
            let mut w = Writer::new();
            w.u64(r.id);
            w.u64(r.host);
            put_vm_spec(&mut w, &r.vm_spec);
            w.u64(r.expires_at_ms);
            records.push(Record::new(0, 0, K_RESERVE, w.buf));
        }
        let path = snap_path(&dir);
        let nrec = records.len() as u64;
        let snap = Snapshot { lsn: st.lsn, records };
        write_snapshot(&path, &snap).map_err(|e| AtlasError::Wal(format!("write snapshot: {e}")))?;
        let bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let mut truncated = false;
        if let Some(w) = &mut st.wal {
            if w.truncate(0).is_ok() {
                truncated = true;
            }
        }
        st.snapshots += 1;
        let lsn_now = st.lsn;
        st.push_event("snapshot", format!("snapshot at lsn {lsn_now}"), lsn_now, nrec);
        self.metrics.snapshots.fetch_add(1, Ordering::Relaxed);
        Ok(SnapshotInfo {
            lsn: st.lsn,
            records: nrec,
            bytes,
            path: path.to_string_lossy().into_owned(),
            wal_truncated: truncated,
        })
    }

    /// Compaction helper: total WAL bytes currently on disk.
    pub fn wal_bytes(&self) -> u64 {
        self.opts
            .data_dir
            .as_ref()
            .and_then(|d| std::fs::metadata(wal_path(d)).ok())
            .map(|m| m.len())
            .unwrap_or(0)
    }
}

impl Cluster {
    /// Registers or updates a tenant (quota policy).
    pub fn put_tenant(&self, t: Tenant) -> AtlasResult<Tenant> {
        let mut st = self.state.write().map_err(|_| AtlasError::Internal("lock poisoned".into()))?;
        let entry = st.tenants.entry(t.id).or_insert_with(|| Tenant::unlimited(t.id, t.name.clone()));
        entry.name = t.name;
        entry.quota_vcpu = t.quota_vcpu;
        entry.quota_ram_mb = t.quota_ram_mb;
        entry.quota_storage_gb = t.quota_storage_gb;
        entry.quota_vms = t.quota_vms;
        let out = entry.clone();
        st.push_event("tenant", format!("tenant {} quota set", out.id), out.id as u64, out.quota_vms as u64);
        Ok(out)
    }

    pub fn tenants_json(&self) -> Json {
        let mut items = Vec::new();
        if let Ok(st) = self.state.read() {
            for t in st.tenants.values() {
                items.push(Json::obj(vec![
                    ("id", Json::Int(t.id as i64)),
                    ("name", Json::Str(t.name.clone())),
                    ("quota_vcpu", Json::Int(t.quota_vcpu.min(i64::MAX as u64) as i64)),
                    ("quota_ram_mb", Json::Int(t.quota_ram_mb.min(i64::MAX as u64) as i64)),
                    ("quota_storage_gb", Json::Int(t.quota_storage_gb.min(i64::MAX as u64) as i64)),
                    ("quota_vms", Json::Int(t.quota_vms as i64)),
                    ("used_vcpu", Json::Int(t.used_vcpu as i64)),
                    ("used_ram_mb", Json::Int(t.used_ram_mb as i64)),
                    ("used_storage_gb", Json::Int(t.used_storage_gb as i64)),
                    ("used_vms", Json::Int(t.used_vms as i64)),
                ]));
            }
        }
        Json::obj(vec![("count", Json::Int(items.len() as i64)), ("tenants", Json::Arr(items))])
    }

    pub fn tenant_json(&self, id: TenantId) -> Option<Json> {
        let st = self.state.read().ok()?;
        let t = st.tenants.get(&id)?;
        Some(Json::obj(vec![
            ("id", Json::Int(t.id as i64)),
            ("quota_vcpu", Json::Int(t.quota_vcpu.min(i64::MAX as u64) as i64)),
            ("quota_ram_mb", Json::Int(t.quota_ram_mb.min(i64::MAX as u64) as i64)),
            ("quota_storage_gb", Json::Int(t.quota_storage_gb.min(i64::MAX as u64) as i64)),
            ("quota_vms", Json::Int(t.quota_vms as i64)),
            ("used_vcpu", Json::Int(t.used_vcpu as i64)),
            ("used_ram_mb", Json::Int(t.used_ram_mb as i64)),
            ("used_storage_gb", Json::Int(t.used_storage_gb as i64)),
            ("used_vms", Json::Int(t.used_vms as i64)),
        ]))
    }
}
