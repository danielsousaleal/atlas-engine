//! Cluster state: hosts with native resource arenas, VMs, tenants, reservations, migrations.

use crate::model::*;
use crate::util::FxMap;
use crate::wal::*;
use crate::{AtlasError, AtlasResult};
use atlas_bindings::{AllocArena, AllocError};
use std::collections::VecDeque;

pub const EVENT_CAP: usize = 8192;

pub fn alloc_err(e: AllocError) -> AtlasError {
    AtlasError::Alloc(format!("{} ({})", e.message(), e.0))
}

pub fn cpu_units_of(spec: &VmSpec) -> u64 {
    next_pow2(spec.cpu_reserve() as u64)
}

pub fn ram_units_of(spec: &VmSpec) -> u64 {
    next_pow2(spec.ram_reserve_gb())
}

/// A physical host plus its native buddy arenas (vCPU slots and RAM pages).
pub struct HostSlot {
    pub spec: HostSpec,
    pub cpu: AllocArena,
    pub ram: AllocArena,
    pub used_cpu: u64,
    pub used_ram_mb: u64,
    pub used_storage_gb: u64,
    pub used_net_mbps: u64,
    pub used_gpus: u32,
    pub used_vram_mb: u64,
    pub active_vms: u32,
    pub degraded: bool,
}

impl HostSlot {
    pub fn new(spec: HostSpec) -> AtlasResult<HostSlot> {
        let cpu_order = ceil_log2((spec.threads.max(1)) as u64);
        let cpu = AllocArena::new(cpu_order, 1).map_err(alloc_err)?;
        let ram_units = (spec.ram_mb / RAM_UNIT_MB).max(1);
        let ram_order = ceil_log2(ram_units);
        let ram = AllocArena::new(ram_order, RAM_UNIT_MB * 1024).map_err(alloc_err)?;
        Ok(HostSlot {
            spec,
            cpu,
            ram,
            used_cpu: 0,
            used_ram_mb: 0,
            used_storage_gb: 0,
            used_net_mbps: 0,
            used_gpus: 0,
            used_vram_mb: 0,
            active_vms: 0,
            degraded: false,
        })
    }

    pub fn free_cpu(&self) -> u64 {
        (self.spec.threads as u64).saturating_sub(self.used_cpu)
    }
    pub fn free_ram_mb(&self) -> u64 {
        self.spec.ram_mb.saturating_sub(self.used_ram_mb)
    }
    pub fn free_storage_gb(&self) -> u64 {
        self.spec.storage_gb.saturating_sub(self.used_storage_gb)
    }
    pub fn free_net_mbps(&self) -> u64 {
        self.spec.net_mbps.saturating_sub(self.used_net_mbps)
    }
    pub fn free_gpus(&self) -> u32 {
        (self.spec.gpus as u32).saturating_sub(self.used_gpus)
    }
    pub fn free_vram_mb(&self) -> u64 {
        self.spec.vram_mb.saturating_sub(self.used_vram_mb)
    }

    fn counter_check(&self, spec: &VmSpec, cu: u64, ru: u64) -> AtlasResult<()> {
        if !self.spec.state.schedulable() {
            return Err(AtlasError::Capacity(format!("host {} is not schedulable", self.spec.id)));
        }
        if self.used_cpu + cu > self.spec.threads as u64 {
            return Err(AtlasError::Capacity(format!("host {} cpu exhausted", self.spec.id)));
        }
        if self.used_ram_mb + ru * RAM_UNIT_MB > self.spec.ram_mb {
            return Err(AtlasError::Capacity(format!("host {} ram exhausted", self.spec.id)));
        }
        if self.used_storage_gb + spec.storage_gb > self.spec.storage_gb {
            return Err(AtlasError::Capacity(format!("host {} storage exhausted", self.spec.id)));
        }
        if self.used_net_mbps + spec.net_mbps > self.spec.net_mbps {
            return Err(AtlasError::Capacity(format!("host {} network exhausted", self.spec.id)));
        }
        if self.used_gpus + spec.gpus as u32 > self.spec.gpus as u32 {
            return Err(AtlasError::Capacity(format!("host {} gpu exhausted", self.spec.id)));
        }
        if self.used_vram_mb + spec.vram_mb > self.spec.vram_mb {
            return Err(AtlasError::Capacity(format!("host {} vram exhausted", self.spec.id)));
        }
        if spec.numa_strict {
            let nn = self.spec.numa_nodes.max(1) as u64;
            if cu > (self.spec.threads as u64) / nn || spec.ram_reserve_mb() > self.spec.ram_mb / nn {
                return Err(AtlasError::Capacity(format!("host {} numa node too small", self.spec.id)));
            }
        }
        Ok(())
    }

    fn arena_alloc(&mut self, cu: u64, ru: u64) -> AtlasResult<Grant> {
        let txn = self.cpu.txn_begin().map_err(alloc_err)?;
        let (cs, cg) = match self.cpu.reserve(cu) {
            Ok(x) => x,
            Err(e) => {
                let _ = self.cpu.txn_rollback(txn);
                return Err(alloc_err(e));
            }
        };
        self.cpu.txn_track(txn, cs, cg).map_err(alloc_err)?;
        let (rs, rg) = match self.ram.reserve(ru) {
            Ok(x) => x,
            Err(e) => {
                let _ = self.cpu.txn_rollback(txn);
                return Err(alloc_err(e));
            }
        };
        self.cpu.txn_commit(txn).map_err(alloc_err)?;
        Ok(Grant { cpu_start: cs, cpu_units: cg, ram_start: rs, ram_units: rg })
    }

    /// Atomically reserves every resource of `spec` on this host.
    /// `degrade` (replay only) allows the counters to move ahead of the buddy arena when the
    /// arena can no longer represent an allocation after a snapshot rebuild.
    pub fn try_alloc(&mut self, spec: &VmSpec, bump_vms: bool, degrade: bool) -> AtlasResult<Grant> {
        let cu = cpu_units_of(spec);
        let ru = ram_units_of(spec);
        self.counter_check(spec, cu, ru)?;
        let grant = if self.degraded {
            Grant::default()
        } else {
            match self.arena_alloc(cu, ru) {
                Ok(g) => g,
                Err(_) if degrade => {
                    self.degraded = true;
                    Grant::default()
                }
                Err(e) => return Err(e),
            }
        };
        self.used_cpu += cu;
        self.used_ram_mb += ru * RAM_UNIT_MB;
        self.used_storage_gb += spec.storage_gb;
        self.used_net_mbps += spec.net_mbps;
        self.used_gpus += spec.gpus as u32;
        self.used_vram_mb += spec.vram_mb;
        if bump_vms {
            self.active_vms += 1;
        }
        Ok(grant)
    }

    pub fn release_grant(&mut self, spec: &VmSpec, g: &Grant, bump_vms: bool) -> AtlasResult<()> {
        if g.cpu_units > 0 {
            self.cpu.release(g.cpu_start, g.cpu_units).map_err(alloc_err)?;
            self.ram.release(g.ram_start, g.ram_units).map_err(alloc_err)?;
        }
        self.used_cpu = self.used_cpu.saturating_sub(cpu_units_of(spec));
        self.used_ram_mb = self.used_ram_mb.saturating_sub(ram_units_of(spec) * RAM_UNIT_MB);
        self.used_storage_gb = self.used_storage_gb.saturating_sub(spec.storage_gb);
        self.used_net_mbps = self.used_net_mbps.saturating_sub(spec.net_mbps);
        self.used_gpus = self.used_gpus.saturating_sub(spec.gpus as u32);
        self.used_vram_mb = self.used_vram_mb.saturating_sub(spec.vram_mb);
        if bump_vms {
            self.active_vms = self.active_vms.saturating_sub(1);
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct Event {
    pub seq: u64,
    pub ts_ms: u64,
    pub kind: &'static str,
    pub msg: String,
    pub a: u64,
    pub b: u64,
}

#[derive(Clone, Debug, Default)]
pub struct IdemEntry {
    pub hash: u64,
    pub response: String,
}

#[derive(Clone, Debug)]
pub struct Migration {
    pub vm: VmId,
    pub from: HostId,
    pub to: HostId,
    pub from_grant: Grant,
    pub to_grant: Option<Grant>,
    pub phase: u8,
}

pub struct State {
    pub hosts: Vec<HostSlot>,
    pub host_ix: FxMap<HostId, usize>,
    pub vms: FxMap<VmId, Vm>,
    pub tenants: FxMap<TenantId, Tenant>,
    pub reservations: FxMap<u64, Reservation>,
    pub migrations: FxMap<VmId, Migration>,
    pub res_grant: FxMap<u64, Grant>,
    pub events: VecDeque<Event>,
    pub event_seq: u64,
    pub lsn: u64,
    pub next_vm_id: u64,
    pub next_res_id: u64,
    pub next_txn: u64,
    pub idem: FxMap<String, IdemEntry>,
    pub wal: Option<Wal>,
    pub snapshots: u64,
    pub torn_records: u64,
    pub recovered: u64,
    pub reservation_counter: u64,
    pub replaying: bool,
}

impl State {
    pub fn new(wal: Option<Wal>) -> State {
        State {
            hosts: Vec::new(),
            host_ix: FxMap::default(),
            vms: FxMap::default(),
            tenants: FxMap::default(),
            reservations: FxMap::default(),
            migrations: FxMap::default(),
            res_grant: FxMap::default(),
            events: VecDeque::new(),
            event_seq: 0,
            lsn: 0,
            next_vm_id: 1,
            next_res_id: 1,
            next_txn: 1,
            idem: FxMap::default(),
            wal,
            snapshots: 0,
            torn_records: 0,
            recovered: 0,
            reservation_counter: 0,
            replaying: false,
        }
    }

    pub fn push_event(&mut self, kind: &'static str, msg: impl Into<String>, a: u64, b: u64) {
        self.event_seq += 1;
        self.events.push_back(Event {
            seq: self.event_seq,
            ts_ms: crate::metrics::now_ms(),
            kind,
            msg: msg.into(),
            a,
            b,
        });
        while self.events.len() > EVENT_CAP {
            self.events.pop_front();
        }
    }

    pub fn host_ix(&self, id: HostId) -> Option<usize> {
        self.host_ix.get(&id).copied()
    }

    pub fn host(&self, id: HostId) -> Option<&HostSlot> {
        self.host_ix(id).map(|i| &self.hosts[i])
    }

    pub fn host_mut(&mut self, id: HostId) -> Option<&mut HostSlot> {
        self.host_ix(id).map(|i| &mut self.hosts[i])
    }

    pub fn tenant_mut(&mut self, id: TenantId) -> &mut Tenant {
        let entry = self.tenants.entry(id).or_insert_with(|| Tenant::unlimited(id, format!("tenant-{id}")));
        entry
    }

    pub fn tenant_charge(&mut self, spec: &VmSpec) {
        let t = self.tenant_mut(spec.tenant);
        t.used_vcpu += spec.cpu_reserve() as u64;
        t.used_ram_mb += spec.ram_reserve_mb();
        t.used_storage_gb += spec.storage_gb;
        t.used_vms += 1;
    }

    pub fn tenant_refund(&mut self, spec: &VmSpec) {
        let t = self.tenant_mut(spec.tenant);
        t.used_vcpu = t.used_vcpu.saturating_sub(spec.cpu_reserve() as u64);
        t.used_ram_mb = t.used_ram_mb.saturating_sub(spec.ram_reserve_mb());
        t.used_storage_gb = t.used_storage_gb.saturating_sub(spec.storage_gb);
        t.used_vms = t.used_vms.saturating_sub(1);
    }

    // ------------------------------------------------------------ WAL helpers

    pub fn next_lsn(&mut self) -> u64 {
        self.lsn += 1;
        self.lsn
    }

    /// Appends the record to the WAL (if configured) and then applies it in memory.
    pub fn log_and_apply(&mut self, txn: u64, kind: u8, payload: Vec<u8>) -> AtlasResult<()> {
        let lsn = self.next_lsn();
        let rec = Record::new(lsn, txn, kind, payload);
        if let Some(w) = &mut self.wal {
            w.append(&rec).map_err(|e| AtlasError::Wal(format!("wal append: {e}")))?;
        }
        self.apply_record(&rec)
    }

    /// Applies a record without logging (replay path).
    pub fn apply_record(&mut self, rec: &Record) -> AtlasResult<()> {
        let mut r = Reader::new(&rec.payload);
        match rec.kind {
            K_TX_BEGIN | K_TX_COMMIT | K_TX_ABORT | K_SNAPSHOT => Ok(()),
            K_HOST_ADD => {
                let spec = get_host_spec(&mut r)
                    .ok_or_else(|| AtlasError::Wal("bad host_add payload".into()))?;
                self.apply_host_add(spec)
            }
            K_HOST_REMOVE => {
                let id = r.u64().ok_or_else(|| AtlasError::Wal("bad host_remove payload".into()))?;
                self.apply_host_remove(id)
            }
            K_VM_CREATE => {
                let spec = get_vm_spec(&mut r).ok_or_else(|| AtlasError::Wal("bad vm_create".into()))?;
                let host = r.u64().ok_or_else(|| AtlasError::Wal("bad vm_create".into()))?;
                self.apply_vm_create(spec, host)
            }
            K_VM_DELETE => {
                let id = r.u64().ok_or_else(|| AtlasError::Wal("bad vm_delete".into()))?;
                self.apply_vm_delete(id)
            }
            K_RESERVE => {
                let rid = r.u64().ok_or_else(|| AtlasError::Wal("bad reserve".into()))?;
                let host = r.u64().ok_or_else(|| AtlasError::Wal("bad reserve".into()))?;
                let spec = get_vm_spec(&mut r).ok_or_else(|| AtlasError::Wal("bad reserve".into()))?;
                let expires = r.u64().ok_or_else(|| AtlasError::Wal("bad reserve".into()))?;
                self.apply_reserve(rid, host, spec, expires)
            }
            K_RESERVE_COMMIT => {
                let rid = r.u64().ok_or_else(|| AtlasError::Wal("bad reserve_commit".into()))?;
                self.apply_reserve_commit(rid)
            }
            K_RESERVE_EXPIRE => {
                let rid = r.u64().ok_or_else(|| AtlasError::Wal("bad reserve_expire".into()))?;
                self.apply_reserve_expire(rid)
            }
            K_MIG_PHASE => {
                let vm = r.u64().ok_or_else(|| AtlasError::Wal("bad mig".into()))?;
                let from = r.u64().ok_or_else(|| AtlasError::Wal("bad mig".into()))?;
                let to = r.u64().ok_or_else(|| AtlasError::Wal("bad mig".into()))?;
                let phase = r.u8().ok_or_else(|| AtlasError::Wal("bad mig".into()))?;
                self.apply_mig_phase(vm, from, to, phase)
            }
            other => Err(AtlasError::Wal(format!("unknown record kind {other}"))),
        }
    }

    // ------------------------------------------------------------ effects

    fn apply_host_add(&mut self, spec: HostSpec) -> AtlasResult<()> {
        if self.host_ix.contains_key(&spec.id) {
            return Err(AtlasError::Conflict(format!("host {} already exists", spec.id)));
        }
        let slot = HostSlot::new(spec.clone())?;
        let ix = self.hosts.len();
        self.hosts.push(slot);
        self.host_ix.insert(spec.id, ix);
        Ok(())
    }

    fn apply_host_remove(&mut self, id: HostId) -> AtlasResult<()> {
        let ix = self
            .host_ix
            .get(&id)
            .copied()
            .ok_or_else(|| AtlasError::NotFound(format!("host {id}")))?;
        let s = &self.hosts[ix];
        if s.active_vms > 0 || s.used_cpu > 0 || s.used_ram_mb > 0 || s.used_storage_gb > 0 {
            return Err(AtlasError::Conflict(format!("host {id} still has allocations")));
        }
        self.hosts.swap_remove(ix);
        self.host_ix.remove(&id);
        if ix < self.hosts.len() {
            let moved = self.hosts[ix].spec.id;
            self.host_ix.insert(moved, ix);
        }
        Ok(())
    }

    fn apply_vm_create(&mut self, spec: VmSpec, host: HostId) -> AtlasResult<()> {
        if self.vms.contains_key(&spec.id) {
            return Err(AtlasError::Conflict(format!("vm {} exists", spec.id)));
        }
        let ix = self
            .host_ix
            .get(&host)
            .copied()
            .ok_or_else(|| AtlasError::NotFound(format!("host {host}")))?;
        let grant = self.hosts[ix].try_alloc(&spec, true, self.replaying)?;
        self.tenant_charge(&spec);
        let seq = spec.id;
        let vm = Vm {
            spec: spec.clone(),
            host: Some(host),
            state: VmState::Active,
            reservation: None,
            grant,
            history: Vec::new(),
            created_seq: seq,
        };
        self.vms.insert(spec.id, vm);
        self.next_vm_id = self.next_vm_id.max(spec.id + 1);
        Ok(())
    }

    fn apply_vm_delete(&mut self, id: VmId) -> AtlasResult<()> {
        let vm = self
            .vms
            .remove(&id)
            .ok_or_else(|| AtlasError::NotFound(format!("vm {id}")))?;
        if let Some(h) = vm.host {
            let ix = self
                .host_ix
                .get(&h)
                .copied()
                .ok_or_else(|| AtlasError::NotFound(format!("host {h}")))?;
            self.hosts[ix].release_grant(&vm.spec, &vm.grant, true)?;
        }
        self.tenant_refund(&vm.spec);
        Ok(())
    }

    fn apply_reserve(&mut self, rid: u64, host: HostId, spec: VmSpec, expires_at_ms: u64) -> AtlasResult<()> {
        let ix = self
            .host_ix
            .get(&host)
            .copied()
            .ok_or_else(|| AtlasError::NotFound(format!("host {host}")))?;
        let grant = self.hosts[ix].try_alloc(&spec, false, self.replaying)?;
        self.tenant_charge(&spec);
        self.reservations.insert(
            rid,
            Reservation {
                id: rid,
                vm_spec: spec,
                host,
                granted_cpu: grant.cpu_units,
                granted_ram_gb: grant.ram_units,
                expires_at_ms,
                state: ResState::Pending,
                idem_key: None,
                created_seq: rid,
            },
        );
        // keep the grant inside the host slot by encoding it in the reservation's arena state:
        // the reservation store keeps the indices in a side map keyed by reservation id.
        self.res_grant.insert(rid, grant);
        self.next_res_id = self.next_res_id.max(rid + 1);
        Ok(())
    }
}

impl State {
    fn apply_reserve_commit(&mut self, rid: u64) -> AtlasResult<()> {
        let res = self
            .reservations
            .remove(&rid)
            .ok_or_else(|| AtlasError::NotFound(format!("reservation {rid}")))?;
        let grant = self
            .res_grant
            .remove(&rid)
            .ok_or_else(|| AtlasError::Internal(format!("reservation {rid} has no grant")))?;
        let ix = self
            .host_ix
            .get(&res.host)
            .copied()
            .ok_or_else(|| AtlasError::NotFound(format!("host {}", res.host)))?;
        self.hosts[ix].active_vms += 1;
        let vm = Vm {
            spec: res.vm_spec.clone(),
            host: Some(res.host),
            state: VmState::Active,
            reservation: Some(rid),
            grant,
            history: Vec::new(),
            created_seq: rid,
        };
        self.vms.insert(res.vm_spec.id, vm);
        self.next_vm_id = self.next_vm_id.max(res.vm_spec.id + 1);
        Ok(())
    }

    fn apply_reserve_expire(&mut self, rid: u64) -> AtlasResult<()> {
        let res = self
            .reservations
            .remove(&rid)
            .ok_or_else(|| AtlasError::NotFound(format!("reservation {rid}")))?;
        let grant = self
            .res_grant
            .remove(&rid)
            .ok_or_else(|| AtlasError::Internal(format!("reservation {rid} has no grant")))?;
        let ix = self
            .host_ix
            .get(&res.host)
            .copied()
            .ok_or_else(|| AtlasError::NotFound(format!("host {}", res.host)))?;
        self.hosts[ix].release_grant(&res.vm_spec, &grant, false)?;
        self.tenant_refund(&res.vm_spec);
        Ok(())
    }

    fn apply_mig_phase(&mut self, vm_id: VmId, from: HostId, to: HostId, phase: u8) -> AtlasResult<()> {
        match phase {
            PH_PREPARE => {
                let vm = self
                    .vms
                    .get(&vm_id)
                    .ok_or_else(|| AtlasError::NotFound(format!("vm {vm_id}")))?;
                if vm.host != Some(from) {
                    return Err(AtlasError::Conflict(format!(
                        "vm {vm_id} is not on host {from} (migration source mismatch)"
                    )));
                }
                let m = Migration { vm: vm_id, from, to, from_grant: vm.grant, to_grant: None, phase };
                self.migrations.insert(vm_id, m);
                Ok(())
            }
            PH_RESERVE => {
                let to_ix = self
                    .host_ix
                    .get(&to)
                    .copied()
                    .ok_or_else(|| AtlasError::NotFound(format!("host {to}")))?;
                let spec = self
                    .vms
                    .get(&vm_id)
                    .ok_or_else(|| AtlasError::NotFound(format!("vm {vm_id}")))?
                    .spec
                    .clone();
                let g = self.hosts[to_ix].try_alloc(&spec, false, self.replaying)?;
                let m = self
                    .migrations
                    .get_mut(&vm_id)
                    .ok_or_else(|| AtlasError::Internal(format!("no migration for vm {vm_id}")))?;
                m.to_grant = Some(g);
                m.phase = phase;
                Ok(())
            }
            PH_TRANSFER => {
                {
                    let m = self
                        .migrations
                        .get_mut(&vm_id)
                        .ok_or_else(|| AtlasError::Internal(format!("no migration for vm {vm_id}")))?;
                    m.phase = phase;
                }
                let vm = self
                    .vms
                    .get_mut(&vm_id)
                    .ok_or_else(|| AtlasError::NotFound(format!("vm {vm_id}")))?;
                vm.state = VmState::Migrating;
                Ok(())
            }
            PH_COMMIT => {
                let (to_grant, to_id) = {
                    let m = self
                        .migrations
                        .get(&vm_id)
                        .ok_or_else(|| AtlasError::Internal(format!("no migration for vm {vm_id}")))?;
                    (
                        m.to_grant
                            .ok_or_else(|| AtlasError::Internal(format!("vm {vm_id} not reserved")))?,
                        m.to,
                    )
                };
                let to_ix = self
                    .host_ix
                    .get(&to_id)
                    .copied()
                    .ok_or_else(|| AtlasError::NotFound(format!("host {to_id}")))?;
                self.hosts[to_ix].active_vms += 1;
                let vm = self
                    .vms
                    .get_mut(&vm_id)
                    .ok_or_else(|| AtlasError::NotFound(format!("vm {vm_id}")))?;
                vm.host = Some(to_id);
                vm.grant = to_grant;
                vm.state = VmState::Active;
                let m = self.migrations.get_mut(&vm_id).unwrap();
                m.phase = phase;
                Ok(())
            }
            PH_CLEANUP => {
                let m = self
                    .migrations
                    .remove(&vm_id)
                    .ok_or_else(|| AtlasError::Internal(format!("no migration for vm {vm_id}")))?;
                let spec = self
                    .vms
                    .get(&vm_id)
                    .ok_or_else(|| AtlasError::NotFound(format!("vm {vm_id}")))?
                    .spec
                    .clone();
                let from_ix = self
                    .host_ix
                    .get(&m.from)
                    .copied()
                    .ok_or_else(|| AtlasError::NotFound(format!("host {}", m.from)))?;
                self.hosts[from_ix].release_grant(&spec, &m.from_grant, false)?;
                self.hosts[from_ix].active_vms = self.hosts[from_ix].active_vms.saturating_sub(1);
                Ok(())
            }
            PH_ABORT => {
                let m = self
                    .migrations
                    .remove(&vm_id)
                    .ok_or_else(|| AtlasError::Internal(format!("no migration for vm {vm_id}")))?;
                if let Some(g) = m.to_grant {
                    let spec = self
                        .vms
                        .get(&vm_id)
                        .ok_or_else(|| AtlasError::NotFound(format!("vm {vm_id}")))?
                        .spec
                        .clone();
                    let to_ix = self
                        .host_ix
                        .get(&m.to)
                        .copied()
                        .ok_or_else(|| AtlasError::NotFound(format!("host {}", m.to)))?;
                    self.hosts[to_ix].release_grant(&spec, &g, false)?;
                }
                if let Some(vm) = self.vms.get_mut(&vm_id) {
                    vm.state = VmState::Active;
                }
                Ok(())
            }
            other => Err(AtlasError::Invalid(format!("unknown migration phase {other}"))),
        }
    }

    /// Structural self-check used by tests and the validate endpoint.
    pub fn check_invariants(&self) -> AtlasResult<()> {
        let mut active = 0u32;
        for vm in self.vms.values() {
            if vm.state == VmState::Active {
                active += 1;
            }
        }
        let mut host_active = 0u32;
        for h in &self.hosts {
            host_active += h.active_vms;
            h.cpu.check_invariants().map_err(alloc_err)?;
            h.ram.check_invariants().map_err(alloc_err)?;
        }
        if active != host_active {
            return Err(AtlasError::Internal(format!(
                "active vm count {active} != host active counter {host_active}"
            )));
        }
        for (vm_id, m) in &self.migrations {
            let vm = self
                .vms
                .get(vm_id)
                .ok_or_else(|| AtlasError::Internal(format!("migration for missing vm {vm_id}")))?;
            if m.phase < PH_COMMIT && vm.host != Some(m.from) {
                return Err(AtlasError::Internal(format!("vm {vm_id} migrated out of phase")));
            }
        }
        Ok(())
    }
}
