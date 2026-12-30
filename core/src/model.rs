//! Domain model: hosts, VMs, tenants, reservations.

use atlas_bindings::{OptHost, OptVm, OPT_HOST_NONE};

pub type HostId = u64;
pub type VmId = u64;
pub type TenantId = u32;

pub const RAM_UNIT_MB: u64 = 1024; // one RAM allocation unit = 1 GiB (simulated)

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum HostState {
    Online = 0,
    Draining = 1,
    Offline = 2,
}

impl HostState {
    pub fn from_u8(v: u8) -> HostState {
        match v {
            0 => HostState::Online,
            1 => HostState::Draining,
            _ => HostState::Offline,
        }
    }
    pub fn as_u8(self) -> u8 {
        self as u8
    }
    pub fn schedulable(self) -> bool {
        matches!(self, HostState::Online)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostSpec {
    pub id: HostId,
    pub cpus_phys: u32,
    pub threads: u32,
    pub ram_mb: u64,
    pub storage_gb: u64,
    pub net_mbps: u64,
    pub numa_nodes: u8,
    pub gpus: u8,
    pub vram_mb: u64,
    pub failure_domain: u32,
    pub power_idle_w: u32,
    pub power_peak_w: u32,
    pub state: HostState,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VmSpec {
    pub id: VmId,
    pub tenant: TenantId,
    pub priority: u8,
    pub cpu_min: u32,
    pub cpu_max: u32,
    pub ram_min_mb: u64,
    pub ram_max_mb: u64,
    pub storage_gb: u64,
    pub net_mbps: u64,
    pub gpus: u8,
    pub vram_mb: u64,
    pub affinity_group: u32,
    pub anti_affinity_group: u32,
    pub numa_strict: bool,
    pub overcommit: u8,
}

impl VmSpec {
    /// vCPU slots that must be reserved (burst allowed when overcommit bit 0 is set).
    pub fn cpu_reserve(&self) -> u32 {
        if self.overcommit & 1 != 0 {
            self.cpu_min
        } else {
            self.cpu_min.max(self.cpu_max)
        }
    }
    /// RAM that must be reserved in MiB (burst allowed when overcommit bit 1 is set).
    pub fn ram_reserve_mb(&self) -> u64 {
        if self.overcommit & 2 != 0 {
            self.ram_min_mb
        } else {
            self.ram_min_mb.max(self.ram_max_mb)
        }
    }
    pub fn ram_reserve_gb(&self) -> u64 {
        self.ram_reserve_mb().div_ceil(RAM_UNIT_MB)
    }
}

pub fn next_pow2(v: u64) -> u64 {
    if v <= 1 {
        return 1;
    }
    let mut p = 1u64;
    while p < v {
        p <<= 1;
    }
    p
}

pub fn ceil_log2(v: u64) -> u32 {
    let mut p = 1u64;
    let mut k = 0u32;
    while p < v {
        p <<= 1;
        k += 1;
        if k > 40 {
            break;
        }
    }
    k.max(1)
}

#[derive(Clone, Debug)]
pub struct Tenant {
    pub id: TenantId,
    pub name: String,
    pub quota_vcpu: u64,
    pub quota_ram_mb: u64,
    pub quota_storage_gb: u64,
    pub quota_vms: u32,
    pub used_vcpu: u64,
    pub used_ram_mb: u64,
    pub used_storage_gb: u64,
    pub used_vms: u32,
}

impl Tenant {
    pub fn unlimited(id: TenantId, name: String) -> Tenant {
        Tenant {
            id,
            name,
            quota_vcpu: u64::MAX / 4,
            quota_ram_mb: u64::MAX / 4,
            quota_storage_gb: u64::MAX / 4,
            quota_vms: u32::MAX,
            used_vcpu: 0,
            used_ram_mb: 0,
            used_storage_gb: 0,
            used_vms: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum VmState {
    Pending = 0,
    Active = 1,
    Migrating = 2,
}

impl VmState {
    pub fn from_u8(v: u8) -> VmState {
        match v {
            1 => VmState::Active,
            2 => VmState::Migrating,
            _ => VmState::Pending,
        }
    }
    pub fn as_u8(self) -> u8 {
        self as u8
    }
}

#[derive(Clone, Debug)]
pub struct VmOp {
    pub op: &'static str,
    pub host: Option<HostId>,
    pub seq: u64,
}

/// Allocation granted by a host arena (buddy indices + rounded sizes).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Grant {
    pub cpu_start: u64,
    pub cpu_units: u64,
    pub ram_start: u64,
    pub ram_units: u64,
}

#[derive(Clone, Debug)]
pub struct Vm {
    pub spec: VmSpec,
    pub host: Option<HostId>,
    pub state: VmState,
    pub reservation: Option<u64>,
    pub grant: Grant,
    pub history: Vec<VmOp>,
    pub created_seq: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ResState {
    Pending = 0,
    Committed = 1,
    Expired = 2,
    RolledBack = 3,
}

#[derive(Clone, Debug)]
pub struct Reservation {
    pub id: u64,
    pub vm_spec: VmSpec,
    pub host: HostId,
    pub granted_cpu: u64,
    pub granted_ram_gb: u64,
    pub expires_at_ms: u64,
    pub state: ResState,
    pub idem_key: Option<String>,
    pub created_seq: u64,
}

// ---------------------------------------------------------------- optimizer projections

pub fn host_to_opt(spec: &HostSpec, free_cpu: u64, free_ram_mb: u64, free_storage_gb: u64, free_net: u64, free_gpus: u32, free_vram_mb: u64) -> OptHost {
    OptHost {
        id: spec.id,
        cpu: free_cpu,
        ram_mb: free_ram_mb,
        storage_gb: free_storage_gb,
        net_mbps: free_net,
        vram_mb: free_vram_mb,
        gpus: free_gpus,
        numa_nodes: spec.numa_nodes.max(1) as u32,
        failure_domain: spec.failure_domain,
        online: if spec.state.schedulable() { 1 } else { 0 },
        power_idle_w: spec.power_idle_w,
        power_peak_w: spec.power_peak_w,
        cpus_phys: spec.cpus_phys,
        pad: 0,
    }
}

pub fn vm_to_opt(spec: &VmSpec, current_host: Option<HostId>) -> OptVm {
    OptVm {
        id: spec.id,
        cpu_min: spec.cpu_min as u64,
        cpu_max: spec.cpu_max as u64,
        ram_min_mb: spec.ram_min_mb,
        ram_max_mb: spec.ram_max_mb,
        storage_gb: spec.storage_gb,
        net_mbps: spec.net_mbps,
        vram_mb: spec.vram_mb,
        current_host: current_host.unwrap_or(OPT_HOST_NONE),
        gpus: spec.gpus as u32,
        tenant: spec.tenant,
        priority: spec.priority as u32,
        overcommit: spec.overcommit as u32,
        numa_strict: if spec.numa_strict { 1 } else { 0 },
        affinity_group: spec.affinity_group,
        anti_affinity_group: spec.anti_affinity_group,
        pad: 0,
    }
}

pub fn opt_host_online(spec: &HostSpec) -> OptHost {
    host_to_opt(spec, spec.threads as u64, spec.ram_mb, spec.storage_gb, spec.net_mbps, spec.gpus as u32, spec.vram_mb)
}
