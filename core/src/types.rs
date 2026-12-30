use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum OvercommitPolicy {
    #[default]
    None,
    Conservative,
    Aggressive,
}

impl OvercommitPolicy {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::None),
            1 => Some(Self::Conservative),
            2 => Some(Self::Aggressive),
            _ => None,
        }
    }
    pub fn to_u8(self) -> u8 {
        match self {
            Self::None => 0,
            Self::Conservative => 1,
            Self::Aggressive => 2,
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "none" | "0" => Some(Self::None),
            "conservative" | "1" => Some(Self::Conservative),
            "aggressive" | "2" => Some(Self::Aggressive),
            _ => None,
        }
    }
    pub fn cpu_milli_factor(self) -> u64 {
        match self {
            Self::None => 1000,
            Self::Conservative => 800,
            Self::Aggressive => 500,
        }
    }
    pub fn cpu_ratio(self) -> f64 {
        match self {
            Self::None => 1.0,
            Self::Conservative => 1.25,
            Self::Aggressive => 2.0,
        }
    }
    pub fn ram_scaled_factor(self) -> u64 {
        match self {
            Self::Aggressive => 2,
            _ => 3,
        }
    }
    pub fn ram_ratio(self) -> f64 {
        match self {
            Self::Aggressive => 1.5,
            _ => 1.0,
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum HostState {
    #[default]
    Online,
    Draining,
    Offline,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum VmState {
    Pending,
    Running,
    Migrating,
    Stopped,
    Failed,
}

impl VmState {
    pub fn is_active(self) -> bool {
        matches!(self, Self::Running | Self::Migrating)
    }
    pub fn to_u64(self) -> u64 {
        match self {
            Self::Pending => 0,
            Self::Running => 1,
            Self::Migrating => 2,
            Self::Stopped => 3,
            Self::Failed => 4,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct NumaNode {
    pub node_id: u32,
    pub cpus: u32,
    pub memory_mb: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Host {
    pub id: u64,
    pub name: String,
    pub physical_cpus: u32,
    pub threads: u32,
    pub ram_mb: u64,
    pub storage_gb: u64,
    pub net_mbps: u64,
    pub numa_nodes: Vec<NumaNode>,
    pub gpu_count: u32,
    pub vram_mb: u64,
    pub failure_domain: u32,
    pub state: HostState,
    pub idle_watts: f64,
    pub peak_watts: f64,
}

impl Default for Host {
    fn default() -> Self {
        Self {
            id: 0,
            name: String::new(),
            physical_cpus: 0,
            threads: 0,
            ram_mb: 0,
            storage_gb: 1000,
            net_mbps: 10000,
            numa_nodes: Vec::new(),
            gpu_count: 0,
            vram_mb: 0,
            failure_domain: 0,
            state: HostState::Online,
            idle_watts: 50.0,
            peak_watts: 300.0,
        }
    }
}

impl Host {
    pub fn is_online(&self) -> bool {
        self.state == HostState::Online
    }
    pub fn capacity_cpu_milli(&self) -> u64 {
        self.threads as u64 * 1000
    }
    pub fn capacity_ram_scaled(&self) -> u64 {
        self.ram_mb * 3
    }
    pub fn capacity_units(&self) -> [f64; 6] {
        [
            self.threads as f64,
            self.ram_mb as f64,
            self.storage_gb as f64,
            self.net_mbps as f64,
            self.gpu_count as f64,
            self.vram_mb as f64,
        ]
    }
    pub fn numa_count(&self) -> u32 {
        self.numa_nodes.len().max(1) as u32
    }
    pub fn normalize(&mut self) -> Result<(), String> {
        if self.threads == 0 {
            return Err("host threads must be > 0".into());
        }
        if self.ram_mb == 0 {
            return Err("host ram_mb must be > 0".into());
        }
        if self.threads > 10_000_000 || self.ram_mb > (1u64 << 42) || self.storage_gb > (1u64 << 42)
            || self.net_mbps > (1u64 << 42) || self.vram_mb > (1u64 << 42) || self.gpu_count > 1_000_000
        {
            return Err("host capacity exceeds limit".into());
        }
        if self.physical_cpus == 0 {
            self.physical_cpus = self.threads;
        }
        if self.name.is_empty() {
            self.name = format!("host-{}", self.id);
        }
        if self.numa_nodes.is_empty() {
            self.numa_nodes.push(NumaNode {
                node_id: 0,
                cpus: self.threads,
                memory_mb: self.ram_mb,
            });
        } else {
            let node_len = self.numa_nodes.len().max(1) as u64;
            let threads = self.threads;
            let ram = self.ram_mb;
            let mut seen = Vec::new();
            for n in self.numa_nodes.iter_mut() {
                if seen.contains(&n.node_id) {
                    return Err("duplicate numa node_id".into());
                }
                seen.push(n.node_id);
                if n.cpus == 0 {
                    n.cpus = (threads as u64 / node_len) as u32;
                }
                if n.memory_mb == 0 {
                    n.memory_mb = ram / node_len;
                }
            }
        }
        if self.peak_watts < self.idle_watts {
            self.peak_watts = self.idle_watts;
        }
        if !self.idle_watts.is_finite() || !self.peak_watts.is_finite() || self.idle_watts < 0.0 {
            return Err("invalid power values".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default)]
pub struct VmResources {
    pub vcpu_min: u32,
    pub vcpu_max: u32,
    pub ram_min_mb: u64,
    pub ram_max_mb: u64,
    pub storage_gb: u64,
    pub net_mbps: u64,
    pub gpu: u32,
    pub vram_mb: u64,
}

impl VmResources {
    pub fn validate(&self) -> Result<(), String> {
        if self.vcpu_max == 0 {
            return Err("vcpu_max must be > 0".into());
        }
        if self.vcpu_max > 1_000_000 {
            return Err("vcpu_max exceeds limit".into());
        }
        if self.vcpu_min > self.vcpu_max {
            return Err("vcpu_min > vcpu_max".into());
        }
        if self.ram_max_mb == 0 {
            return Err("ram_max_mb must be > 0".into());
        }
        if self.ram_max_mb > (1u64 << 40) {
            return Err("ram_max_mb exceeds limit".into());
        }
        if self.ram_min_mb > self.ram_max_mb {
            return Err("ram_min_mb > ram_max_mb".into());
        }
        if self.storage_gb > (1u64 << 40) || self.net_mbps > (1u64 << 40) || self.vram_mb > (1u64 << 40) {
            return Err("resource value exceeds limit".into());
        }
        if self.gpu > 1_000_000 {
            return Err("gpu exceeds limit".into());
        }
        Ok(())
    }
    pub fn normalize(&mut self) {
        if self.vcpu_min == 0 {
            self.vcpu_min = self.vcpu_max;
        }
        if self.ram_min_mb == 0 {
            self.ram_min_mb = self.ram_max_mb;
        }
    }
    pub fn demand_milli(&self, oc: OvercommitPolicy) -> ResourceDemand {
        ResourceDemand {
            cpu_milli: self.vcpu_max as u64 * oc.cpu_milli_factor(),
            ram_scaled: self.ram_max_mb * oc.ram_scaled_factor(),
            storage_gb: self.storage_gb,
            net_mbps: self.net_mbps,
            gpu: self.gpu as u64,
            vram_mb: self.vram_mb,
        }
    }
    pub fn demand_units(&self, oc: OvercommitPolicy) -> [f64; 6] {
        [
            self.vcpu_max as f64 / oc.cpu_ratio(),
            self.ram_max_mb as f64 / oc.ram_ratio(),
            self.storage_gb as f64,
            self.net_mbps as f64,
            self.gpu as f64,
            self.vram_mb as f64,
        ]
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct ResourceDemand {
    pub cpu_milli: u64,
    pub ram_scaled: u64,
    pub storage_gb: u64,
    pub net_mbps: u64,
    pub gpu: u64,
    pub vram_mb: u64,
}

impl ResourceDemand {
    pub fn add(&mut self, other: &ResourceDemand) {
        self.cpu_milli += other.cpu_milli;
        self.ram_scaled += other.ram_scaled;
        self.storage_gb += other.storage_gb;
        self.net_mbps += other.net_mbps;
        self.gpu += other.gpu;
        self.vram_mb += other.vram_mb;
    }
    pub fn fits_host(&self, h: &Host) -> bool {
        self.cpu_milli <= h.capacity_cpu_milli()
            && self.ram_scaled <= h.capacity_ram_scaled()
            && self.storage_gb <= h.storage_gb
            && self.net_mbps <= h.net_mbps
            && self.gpu <= h.gpu_count as u64
            && self.vram_mb <= h.vram_mb
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct HistoryEntry {
    pub op: String,
    pub ts_ms: u64,
    pub detail: String,
    #[serde(default)]
    pub tx_id: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Vm {
    pub id: u64,
    pub tenant: String,
    pub priority: u8,
    pub state: VmState,
    pub host_id: Option<u64>,
    pub resources: VmResources,
    pub overcommit: OvercommitPolicy,
    pub affinity: Vec<u64>,
    pub anti_affinity: Vec<u64>,
    pub numa_strict: bool,
    pub numa_node: Option<u32>,
    pub alloc_id: Option<u64>,
    pub history: Vec<HistoryEntry>,
    pub created_at_ms: u64,
}

impl Default for Vm {
    fn default() -> Self {
        Self {
            id: 0,
            tenant: String::new(),
            priority: 1,
            state: VmState::Pending,
            host_id: None,
            resources: VmResources::default(),
            overcommit: OvercommitPolicy::None,
            affinity: Vec::new(),
            anti_affinity: Vec::new(),
            numa_strict: false,
            numa_node: None,
            alloc_id: None,
            history: Vec::new(),
            created_at_ms: 0,
        }
    }
}

impl Vm {
    pub fn validate(&self) -> Result<(), String> {
        if self.id == 0 {
            return Err("vm id must be > 0".into());
        }
        if self.tenant.is_empty() {
            return Err("vm tenant must be non-empty".into());
        }
        if self.priority > 3 {
            return Err("vm priority must be 0..=3".into());
        }
        self.resources.validate()?;
        if self.numa_strict && self.numa_node.is_none() {
            return Err("numa_strict requires numa_node".into());
        }
        if self.affinity.contains(&self.id) {
            return Err("vm cannot have affinity to itself".into());
        }
        if self.anti_affinity.contains(&self.id) {
            return Err("vm cannot have anti-affinity to itself".into());
        }
        Ok(())
    }
    pub fn demand(&self) -> ResourceDemand {
        self.resources.demand_milli(self.overcommit)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default)]
pub struct Quota {
    pub tenant: String,
    pub max_vms: u64,
    pub max_vcpu: u64,
    pub max_ram_mb: u64,
    pub max_storage_gb: u64,
    pub max_gpu: u64,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ReservationKind {
    #[default]
    Temp,
    Migration,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Reservation {
    pub id: u64,
    pub vm_id: u64,
    pub host_id: u64,
    pub vcpu: u32,
    pub ram_mb: u64,
    pub storage_gb: u64,
    pub net_mbps: u64,
    pub gpu: u32,
    pub vram_mb: u64,
    pub overcommit: OvercommitPolicy,
    pub kind: ReservationKind,
    pub created_at_ms: u64,
    pub expires_at_ms: u64,
    pub alloc_id: Option<u64>,
    pub alloc_reserved: bool,
    pub alloc_pages: u64,
}

impl Default for Reservation {
    fn default() -> Self {
        Self {
            id: 0,
            vm_id: 0,
            host_id: 0,
            vcpu: 0,
            ram_mb: 0,
            storage_gb: 0,
            net_mbps: 0,
            gpu: 0,
            vram_mb: 0,
            overcommit: OvercommitPolicy::None,
            kind: ReservationKind::Temp,
            created_at_ms: 0,
            expires_at_ms: 0,
            alloc_id: None,
            alloc_reserved: false,
            alloc_pages: 0,
        }
    }
}

impl Reservation {
    pub fn demand(&self) -> ResourceDemand {
        ResourceDemand {
            cpu_milli: self.vcpu as u64 * self.overcommit.cpu_milli_factor(),
            ram_scaled: self.ram_mb * self.overcommit.ram_scaled_factor(),
            storage_gb: self.storage_gb,
            net_mbps: self.net_mbps,
            gpu: self.gpu as u64,
            vram_mb: self.vram_mb,
        }
    }
    pub fn demand_units(&self) -> [f64; 6] {
        [
            self.vcpu as f64 / self.overcommit.cpu_ratio(),
            self.ram_mb as f64 / self.overcommit.ram_ratio(),
            self.storage_gb as f64,
            self.net_mbps as f64,
            self.gpu as f64,
            self.vram_mb as f64,
        ]
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Event {
    pub id: u64,
    pub ts_ms: u64,
    pub kind: String,
    pub detail: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IdempotencyRecord {
    pub op_hash: u64,
    pub response: serde_json::Value,
}

pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn tenant_usage<'a, I>(vms: I, tenant: &str) -> (u64, u64, u64, u64, u64)
where
    I: Iterator<Item = &'a Vm>,
{
    let mut vms_n = 0u64;
    let mut vcpu = 0u64;
    let mut ram = 0u64;
    let mut storage = 0u64;
    let mut gpu = 0u64;
    for vm in vms {
        if vm.tenant == tenant && vm.state != VmState::Stopped && vm.state != VmState::Failed {
            vms_n += 1;
            vcpu += vm.resources.vcpu_max as u64;
            ram += vm.resources.ram_max_mb;
            storage += vm.resources.storage_gb;
            gpu += vm.resources.gpu as u64;
        }
    }
    (vms_n, vcpu, ram, storage, gpu)
}
