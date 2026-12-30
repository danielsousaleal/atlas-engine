use std::ffi::CStr;
use std::os::raw::{c_char, c_int};

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AtlasOptHost {
    pub id: u64,
    pub physical_cpus: u32,
    pub threads: u32,
    pub ram_mb: u64,
    pub storage_gb: u64,
    pub net_mbps: u64,
    pub gpu_count: u32,
    pub vram_mb: u64,
    pub numa_nodes: u32,
    pub failure_domain: u32,
    pub online: u8,
    pub reserved: u8,
    pub idle_watts: f64,
    pub peak_watts: f64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct AtlasOptVm {
    pub id: u64,
    pub tenant: u32,
    pub priority: u32,
    pub vcpu_max: u32,
    pub ram_max_mb: u64,
    pub storage_gb: u64,
    pub net_mbps: u64,
    pub gpu: u32,
    pub vram_mb: u64,
    pub overcommit: u8,
    pub numa_strict: u8,
    pub numa_node: i32,
    pub affinity_len: u32,
    pub affinity: *const u32,
    pub anti_len: u32,
    pub anti: *const u32,
    pub current_host: i32,
    pub state: u32,
    pub migration_cost: u64,
}

impl Default for AtlasOptVm {
    fn default() -> Self {
        Self {
            id: 0,
            tenant: 0,
            priority: 0,
            vcpu_max: 0,
            ram_max_mb: 0,
            storage_gb: 0,
            net_mbps: 0,
            gpu: 0,
            vram_mb: 0,
            overcommit: 0,
            numa_strict: 0,
            numa_node: -1,
            affinity_len: 0,
            affinity: std::ptr::null(),
            anti_len: 0,
            anti: std::ptr::null(),
            current_host: -1,
            state: 0,
            migration_cost: 0,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AtlasOptOptions {
    pub seed: u64,
    pub max_iters: u32,
    pub threads: u32,
    pub sa_restarts: u32,
    pub sa_start_temp: f64,
    pub sa_min_temp: f64,
    pub w_hosts: f64,
    pub w_waste: f64,
    pub w_power: f64,
    pub w_migration: f64,
    pub w_reject: f64,
    pub w_frag: f64,
    pub w_res: [f64; 6],
    pub exact_max_vms: u32,
    pub exact_max_hosts: u32,
    pub exact_node_limit: u64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct AtlasOptPlan {
    pub assignment: *mut i32,
    pub n_vms: u32,
    pub n_hosts: u32,
    pub chosen_strategy: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AtlasOptMetrics {
    pub active_hosts: u32,
    pub placed_vms: u32,
    pub rejected_vms: u32,
    pub migrations: u32,
    pub cpu_utilization: f64,
    pub ram_utilization: f64,
    pub storage_utilization: f64,
    pub net_utilization: f64,
    pub gpu_utilization: f64,
    pub vram_utilization: f64,
    pub waste: f64,
    pub fragmentation: f64,
    pub energy_watts: f64,
    pub migration_cost: f64,
    pub objective: f64,
    pub iterations: u64,
    pub states_evaluated: u64,
    pub threads_used: u32,
    pub exact_proven: u32,
    pub exact_hit_limit: u32,
    pub error_code: i32,
}

extern "C" {
    fn atlas_opt_abi_version() -> u32;
    fn atlas_opt_error_name(code: u32) -> *const c_char;
    fn atlas_opt_default_options(opts: *mut AtlasOptOptions);
    fn atlas_opt_plan_free(plan: *mut AtlasOptPlan);
    fn atlas_opt_solve(
        hosts: *const AtlasOptHost,
        n_hosts: u32,
        vms: *const AtlasOptVm,
        n_vms: u32,
        strategy: u32,
        opts: *const AtlasOptOptions,
        out_plan: *mut AtlasOptPlan,
        out_metrics: *mut AtlasOptMetrics,
        err_buf: *mut c_char,
        err_cap: u32,
    ) -> c_int;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptStrategy {
    Ffd = 0,
    Bfd = 1,
    Weighted = 2,
    SimulatedAnnealing = 3,
    Exact = 4,
}

impl OptStrategy {
    pub fn from_u32(v: u32) -> Option<Self> {
        match v {
            0 => Some(Self::Ffd),
            1 => Some(Self::Bfd),
            2 => Some(Self::Weighted),
            3 => Some(Self::SimulatedAnnealing),
            4 => Some(Self::Exact),
            _ => None,
        }
    }
    pub fn from_name(s: &str) -> Option<Self> {
        match s {
            "ffd" => Some(Self::Ffd),
            "bfd" => Some(Self::Bfd),
            "weighted" => Some(Self::Weighted),
            "sa" | "annealing" => Some(Self::SimulatedAnnealing),
            "exact" => Some(Self::Exact),
            _ => None,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Ffd => "ffd",
            Self::Bfd => "bfd",
            Self::Weighted => "weighted",
            Self::SimulatedAnnealing => "sa",
            Self::Exact => "exact",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OptError {
    pub code: u32,
    pub name: String,
    pub message: String,
}

impl std::fmt::Display for OptError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "optimizer error {} ({}): {}", self.code, self.name, self.message)
    }
}
impl std::error::Error for OptError {}

#[derive(Debug, Clone)]
pub struct OptVmSpec {
    pub id: u64,
    pub tenant: u32,
    pub priority: u32,
    pub vcpu_max: u32,
    pub ram_max_mb: u64,
    pub storage_gb: u64,
    pub net_mbps: u64,
    pub gpu: u32,
    pub vram_mb: u64,
    pub overcommit: u8,
    pub numa_strict: bool,
    pub numa_node: i32,
    pub affinity: Vec<u32>,
    pub anti: Vec<u32>,
    pub current_host: i32,
    pub state: u32,
    pub migration_cost: u64,
}

#[derive(Debug, Clone)]
pub struct SolveOutcome {
    pub assignment: Vec<i32>,
    pub metrics: AtlasOptMetrics,
    pub strategy: OptStrategy,
}

pub fn opt_abi_version() -> u32 {
    unsafe { atlas_opt_abi_version() }
}

pub fn default_options() -> AtlasOptOptions {
    let mut o = std::mem::MaybeUninit::<AtlasOptOptions>::zeroed();
    unsafe {
        atlas_opt_default_options(o.as_mut_ptr());
        o.assume_init()
    }
}

pub fn opt_error_name(code: u32) -> String {
    unsafe {
        let p = atlas_opt_error_name(code);
        if p.is_null() {
            "unknown".into()
        } else {
            CStr::from_ptr(p).to_string_lossy().into_owned()
        }
    }
}

pub fn solve(
    hosts: &[AtlasOptHost],
    specs: &[OptVmSpec],
    strategy: OptStrategy,
    opts: Option<&AtlasOptOptions>,
) -> Result<SolveOutcome, OptError> {
    let mut c_vms: Vec<AtlasOptVm> = Vec::with_capacity(specs.len());
    for s in specs {
        let mut v = AtlasOptVm::default();
        v.id = s.id;
        v.tenant = s.tenant;
        v.priority = s.priority;
        v.vcpu_max = s.vcpu_max;
        v.ram_max_mb = s.ram_max_mb;
        v.storage_gb = s.storage_gb;
        v.net_mbps = s.net_mbps;
        v.gpu = s.gpu;
        v.vram_mb = s.vram_mb;
        v.overcommit = s.overcommit;
        v.numa_strict = if s.numa_strict { 1 } else { 0 };
        v.numa_node = s.numa_node;
        v.affinity_len = s.affinity.len() as u32;
        v.affinity = if s.affinity.is_empty() {
            std::ptr::null()
        } else {
            s.affinity.as_ptr()
        };
        v.anti_len = s.anti.len() as u32;
        v.anti = if s.anti.is_empty() {
            std::ptr::null()
        } else {
            s.anti.as_ptr()
        };
        v.current_host = s.current_host;
        v.state = s.state;
        v.migration_cost = s.migration_cost;
        c_vms.push(v);
    }
    let mut plan = AtlasOptPlan::default();
    let mut metrics = AtlasOptMetrics::default();
    let mut errbuf = [0 as c_char; 256];
    let opts_ptr = match opts {
        Some(o) => o as *const AtlasOptOptions,
        None => std::ptr::null(),
    };
    let rc = unsafe {
        atlas_opt_solve(
            if hosts.is_empty() { std::ptr::null() } else { hosts.as_ptr() },
            hosts.len() as u32,
            if c_vms.is_empty() { std::ptr::null() } else { c_vms.as_ptr() },
            c_vms.len() as u32,
            strategy as u32,
            opts_ptr,
            &mut plan,
            &mut metrics,
            errbuf.as_mut_ptr(),
            errbuf.len() as u32,
        )
    };
    if rc != 0 {
        unsafe { atlas_opt_plan_free(&mut plan) };
        let msg = if errbuf[0] != 0 {
            unsafe { CStr::from_ptr(errbuf.as_ptr()) }.to_string_lossy().into_owned()
        } else {
            String::new()
        };
        return Err(OptError { code: rc as u32, name: opt_error_name(rc as u32), message: msg });
    }
    let mut assignment = Vec::new();
    if plan.n_vms > 0 && !plan.assignment.is_null() {
        unsafe {
            assignment.extend_from_slice(std::slice::from_raw_parts(
                plan.assignment,
                plan.n_vms as usize,
            ));
        }
    }
    unsafe { atlas_opt_plan_free(&mut plan) };
    Ok(SolveOutcome { assignment, metrics, strategy })
}

impl OptVmSpec {
    pub fn simple(id: u64, vcpu: u32, ram_mb: u64) -> Self {
        Self {
            id,
            tenant: 0,
            priority: 1,
            vcpu_max: vcpu,
            ram_max_mb: ram_mb,
            storage_gb: 100,
            net_mbps: 1000,
            gpu: 0,
            vram_mb: 0,
            overcommit: 0,
            numa_strict: false,
            numa_node: -1,
            affinity: Vec::new(),
            anti: Vec::new(),
            current_host: -1,
            state: 1,
            migration_cost: 0,
        }
    }
}

pub fn simple_host(id: u64, threads: u32, ram_mb: u64) -> AtlasOptHost {
    AtlasOptHost {
        id,
        physical_cpus: threads,
        threads,
        ram_mb,
        storage_gb: 1000,
        net_mbps: 10000,
        gpu_count: 0,
        vram_mb: 0,
        numa_nodes: 1,
        failure_domain: 0,
        online: 1,
        reserved: 0,
        idle_watts: 60.0,
        peak_watts: 300.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ffi_abi_version_and_defaults() {
        assert_eq!(opt_abi_version(), 1);
        assert_eq!(opt_error_name(1), "invalid");
        let o = default_options();
        assert_eq!(o.seed, 1);
        assert_eq!(o.sa_restarts, 4);
        assert_eq!(o.exact_max_vms, 12);
        assert!(o.w_res[0] > 0.0);
    }

    #[test]
    fn ffi_ffd_basic() {
        let hosts = vec![simple_host(1, 16, 65536), simple_host(2, 16, 65536)];
        let specs: Vec<OptVmSpec> = (0..4).map(|i| OptVmSpec::simple(i + 1, 4, 16384)).collect();
        let o = default_options();
        let res = solve(&hosts, &specs, OptStrategy::Ffd, Some(&o)).unwrap();
        assert_eq!(res.metrics.placed_vms, 4);
        assert_eq!(res.metrics.rejected_vms, 0);
        assert_eq!(res.metrics.active_hosts, 1);
        assert!(res.assignment.iter().all(|&a| a == 0));
        assert!(res.metrics.objective > 0.0);
        assert_eq!(res.metrics.threads_used, 1);
    }

    #[test]
    fn ffi_bfd_prefers_tight_host() {
        let hosts = vec![simple_host(1, 16, 131072), simple_host(2, 8, 65536)];
        let specs = vec![OptVmSpec::simple(1, 4, 32768), OptVmSpec::simple(2, 4, 32768)];
        let o = default_options();
        let ffd = solve(&hosts, &specs, OptStrategy::Ffd, Some(&o)).unwrap();
        let bfd = solve(&hosts, &specs, OptStrategy::Bfd, Some(&o)).unwrap();
        assert_eq!(ffd.assignment[0], 0);
        assert_eq!(bfd.assignment[0], 1);
        assert_eq!(bfd.assignment[1], 1);
        assert_eq!(bfd.metrics.active_hosts, 1);
    }

    #[test]
    fn ffi_rejection_and_penalty() {
        let hosts = vec![simple_host(1, 4, 16384)];
        let specs = vec![OptVmSpec::simple(1, 4, 8192), OptVmSpec::simple(2, 4, 8192)];
        let o = default_options();
        let res = solve(&hosts, &specs, OptStrategy::Ffd, Some(&o)).unwrap();
        assert_eq!(res.metrics.placed_vms, 1);
        assert_eq!(res.metrics.rejected_vms, 1);
        assert_eq!(res.assignment[0], 0);
        assert_eq!(res.assignment[1], -1);
        assert!(res.metrics.objective >= o.w_reject);
    }

    #[test]
    fn ffi_gpu_and_vram() {
        let mut h1 = simple_host(1, 32, 131072);
        let mut h2 = simple_host(2, 32, 131072);
        h2.gpu_count = 2;
        h2.vram_mb = 16384;
        let hosts = vec![h1, h2];
        let mut a = OptVmSpec::simple(1, 4, 16384);
        a.gpu = 1;
        a.vram_mb = 8192;
        let mut b = OptVmSpec::simple(2, 4, 16384);
        b.gpu = 2;
        b.vram_mb = 20000;
        let o = default_options();
        let res = solve(&hosts, &[a, b], OptStrategy::Ffd, Some(&o)).unwrap();
        assert_eq!(res.metrics.placed_vms, 1);
        assert_eq!(res.metrics.rejected_vms, 1);
        assert_eq!(res.assignment[0], 1);
        assert_eq!(res.assignment[1], -1);
        h1.online = 0;
        assert_eq!(h1.online, 0);
    }

    #[test]
    fn ffi_affinity_and_anti() {
        let hosts = vec![simple_host(1, 16, 65536), simple_host(2, 16, 65536)];
        let mut v1 = OptVmSpec::simple(1, 4, 16384);
        v1.affinity = vec![1];
        let v2 = OptVmSpec::simple(2, 4, 16384);
        let o = default_options();
        let res = solve(&hosts, &[v1, v2], OptStrategy::Bfd, Some(&o)).unwrap();
        assert_eq!(res.assignment[0], res.assignment[1]);

        let mut a = OptVmSpec::simple(10, 4, 16384);
        a.anti = vec![1];
        let mut b = OptVmSpec::simple(11, 4, 16384);
        b.anti = vec![0];
        let res2 = solve(&hosts, &[a, b], OptStrategy::Ffd, Some(&o)).unwrap();
        assert_ne!(res2.assignment[0], res2.assignment[1]);
        assert_eq!(res2.metrics.placed_vms, 2);
    }

    #[test]
    fn ffi_anti_affinity_inside_affinity_invalid() {
        let hosts = vec![simple_host(1, 16, 65536)];
        let mut a = OptVmSpec::simple(1, 4, 16384);
        a.affinity = vec![1];
        let mut b = OptVmSpec::simple(2, 4, 16384);
        b.anti = vec![0];
        let e = solve(&hosts, &[a, b], OptStrategy::Ffd, None).unwrap_err();
        assert_eq!(e.code, 1);
        assert!(e.message.contains("affinity"));
    }

    #[test]
    fn ffi_numa_strict() {
        let mut h = simple_host(1, 16, 65536);
        h.numa_nodes = 2;
        let hosts = vec![h];
        let mut a = OptVmSpec::simple(1, 6, 24576);
        a.numa_strict = true;
        a.numa_node = 0;
        let mut b = OptVmSpec::simple(2, 6, 24576);
        b.numa_strict = true;
        b.numa_node = 0;
        let mut c = OptVmSpec::simple(3, 6, 24576);
        c.numa_strict = true;
        c.numa_node = 1;
        let o = default_options();
        let res = solve(&hosts, &[a, b, c], OptStrategy::Ffd, Some(&o)).unwrap();
        assert_eq!(res.metrics.placed_vms, 2);
        assert_eq!(res.metrics.rejected_vms, 1);
        assert_eq!(res.assignment[0], 0);
        assert_eq!(res.assignment[1], -1);
        assert_eq!(res.assignment[2], 0);
    }

    #[test]
    fn ffi_overcommit_accounting() {
        let hosts = vec![simple_host(1, 8, 65536)];
        let mut a = OptVmSpec::simple(1, 8, 32768);
        a.overcommit = 2;
        let mut b = OptVmSpec::simple(2, 8, 32768);
        b.overcommit = 2;
        let o = default_options();
        let res = solve(&hosts, &[a, b], OptStrategy::Ffd, Some(&o)).unwrap();
        assert_eq!(res.metrics.placed_vms, 2);
    }

    #[test]
    fn ffi_sa_consolidation_and_parallel_determinism() {
        let mut hosts = Vec::new();
        for i in 0..4 {
            hosts.push(simple_host(i + 1, 32, 131072));
        }
        let mut specs = Vec::new();
        for i in 0..8 {
            let mut v = OptVmSpec::simple(i + 1, 4, 16384);
            v.current_host = (i % 4) as i32;
            specs.push(v);
        }
        let mut o = default_options();
        o.max_iters = 40000;
        o.sa_restarts = 2;
        o.seed = 77;
        o.threads = 1;
        let r1 = solve(&hosts, &specs, OptStrategy::SimulatedAnnealing, Some(&o)).unwrap();
        assert_eq!(r1.metrics.placed_vms, 8);
        assert!(r1.metrics.active_hosts < 4);
        assert!(r1.metrics.migrations > 0);
        o.threads = 4;
        let r2 = solve(&hosts, &specs, OptStrategy::SimulatedAnnealing, Some(&o)).unwrap();
        assert_eq!(r1.metrics.objective, r2.metrics.objective);
        assert_eq!(r1.assignment, r2.assignment);
        assert!(r2.metrics.threads_used <= 12);
    }

    #[test]
    fn ffi_exact_proves_small_instances() {
        let hosts = vec![simple_host(1, 12, 49152), simple_host(2, 8, 32768), simple_host(3, 6, 24576)];
        let specs: Vec<OptVmSpec> = (0..6)
            .map(|i| {
                let mut v = OptVmSpec::simple(i + 1, 2 + (i % 2) as u32, 8192);
                v.current_host = if i < 4 { (i % 2) as i32 } else { -1 };
                v
            })
            .collect();
        let o = default_options();
        let exact = solve(&hosts, &specs, OptStrategy::Exact, Some(&o)).unwrap();
        assert_eq!(exact.metrics.exact_proven, 1);
        for st in [OptStrategy::Ffd, OptStrategy::Bfd, OptStrategy::Weighted, OptStrategy::SimulatedAnnealing] {
            let r = solve(&hosts, &specs, st, Some(&o)).unwrap();
            assert!(r.metrics.objective >= exact.metrics.objective - 1e-6);
        }
        let mut o2 = default_options();
        o2.exact_max_hosts = 2;
        let e = solve(&hosts, &specs, OptStrategy::Exact, Some(&o2)).unwrap_err();
        assert_eq!(e.code, 4);
        o2.exact_max_hosts = 6;
        o2.exact_node_limit = 10;
        let r = solve(&hosts, &specs, OptStrategy::Exact, Some(&o2)).unwrap();
        assert_eq!(r.metrics.exact_hit_limit, 1);
        assert_eq!(r.metrics.exact_proven, 0);
    }

    #[test]
    fn ffi_invalid_inputs_return_errors() {
        let hosts = vec![simple_host(1, 8, 32768)];
        let mut v = OptVmSpec::simple(1, 2, 4096);
        v.affinity = vec![5];
        let e = solve(&hosts, &[v], OptStrategy::Ffd, None).unwrap_err();
        assert_eq!(e.code, 1);
        assert!(e.message.contains("affinity"));
        let mut v2 = OptVmSpec::simple(1, 2, 4096);
        v2.current_host = 9;
        let e2 = solve(&hosts, &[v2], OptStrategy::Ffd, None).unwrap_err();
        assert_eq!(e2.code, 1);
        let mut o = default_options();
        o.w_hosts = -3.0;
        let e3 = solve(&hosts, &[OptVmSpec::simple(1, 2, 4096)], OptStrategy::Ffd, Some(&o)).unwrap_err();
        assert_eq!(e3.code, 1);
        assert!(e3.message.contains("weight"));
    }

    #[test]
    fn ffi_null_boundary_is_safe() {
        let mut plan = AtlasOptPlan::default();
        let mut metrics = AtlasOptMetrics::default();
        let rc = unsafe {
            atlas_opt_solve(
                std::ptr::null(),
                1,
                std::ptr::null(),
                0,
                0,
                std::ptr::null(),
                &mut plan,
                &mut metrics,
                std::ptr::null_mut(),
                0,
            )
        };
        assert_eq!(rc, 2);
        assert_eq!(metrics.error_code, 2);
        let rc2 = unsafe {
            atlas_opt_solve(
                std::ptr::null(),
                0,
                std::ptr::null(),
                0,
                0,
                std::ptr::null(),
                std::ptr::null_mut(),
                &mut metrics,
                std::ptr::null_mut(),
                0,
            )
        };
        assert_eq!(rc2, 2);
    }

    #[test]
    fn ffi_empty_inputs_ok() {
        let o = default_options();
        let r = solve(&[], &[], OptStrategy::Ffd, Some(&o)).unwrap();
        assert_eq!(r.metrics.placed_vms, 0);
        assert!(r.assignment.is_empty());
        let r2 = solve(&[], &[OptVmSpec::simple(1, 2, 1024)], OptStrategy::Ffd, Some(&o)).unwrap();
        assert_eq!(r2.metrics.rejected_vms, 1);
        assert_eq!(r2.assignment, vec![-1]);
    }

    #[test]
    fn ffi_weighted_strategy_metrics() {
        let mut h1 = simple_host(1, 32, 131072);
        h1.gpu_count = 1;
        h1.vram_mb = 16384;
        let hosts = vec![h1, simple_host(2, 64, 262144), simple_host(3, 16, 65536)];
        let specs: Vec<OptVmSpec> = (0..12).map(|i| OptVmSpec::simple(i + 1, 4, 16384)).collect();
        let o = default_options();
        let r = solve(&hosts, &specs, OptStrategy::Weighted, Some(&o)).unwrap();
        assert_eq!(r.metrics.placed_vms, 12);
        assert!(r.metrics.active_hosts <= 2);
        assert!(r.metrics.cpu_utilization > 0.0 && r.metrics.cpu_utilization <= 1.0);
        assert!(r.metrics.energy_watts > 0.0);
        assert!(r.metrics.fragmentation >= 0.0 && r.metrics.fragmentation <= 1.0);
    }

    #[test]
    fn ffi_thread_count_capped() {
        let hosts = vec![simple_host(1, 16, 65536), simple_host(2, 16, 65536)];
        let mut specs = Vec::new();
        for i in 0..4 {
            specs.push(OptVmSpec::simple(i + 1, 2, 8192));
        }
        let mut o = default_options();
        o.max_iters = 1000;
        o.sa_restarts = 16;
        o.threads = 99;
        let r = solve(&hosts, &specs, OptStrategy::SimulatedAnnealing, Some(&o)).unwrap();
        assert!(r.metrics.threads_used <= 12);
    }
}
