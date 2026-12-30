//! Safe Rust wrappers around the ATLAS native libraries (C17 allocator, C++23 optimizer)
//! and the persistent Blood policy process. Every `unsafe` block of the workspace lives here.
#![forbid(unsafe_op_in_unsafe_fn)]
#![allow(clippy::missing_safety_doc)]

use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int};

pub mod policy;

pub const ALLOC_ABI_VERSION: u32 = 1;
pub const OPT_ABI_VERSION: u32 = 1;

// ------------------------------------------------------------------ C allocator ABI

#[repr(C)]
pub struct AtlasAllocator {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct AllocStats {
    pub total_units: u64,
    pub free_units: u64,
    pub reserved_units: u64,
    pub largest_free_block: u64,
    pub free_blocks: u64,
    pub free_blocks_by_order: [u64; 25],
    pub max_order: u32,
    pub largest_free_order: u32,
    pub fragmentation: f64,
    pub active_txns: u64,
    pub ops_alloc: u64,
    pub ops_free: u64,
    pub rollbacks: u64,
    pub double_free_rejects: u64,
}

#[link(name = "atlas_alloc")]
extern "C" {
    fn atlas_alloc_abi_version() -> u32;
    fn atlas_alloc_create(max_order: u32, unit_bytes: u64) -> *mut AtlasAllocator;
    fn atlas_alloc_destroy(a: *mut AtlasAllocator);
    fn atlas_alloc_total_units(a: *const AtlasAllocator) -> u64;
    fn atlas_alloc_reserve(a: *mut AtlasAllocator, units: u64, out_start: *mut u64, out_granted: *mut u64) -> c_int;
    fn atlas_alloc_release(a: *mut AtlasAllocator, start: u64, granted: u64) -> c_int;
    fn atlas_alloc_scatter(
        a: *mut AtlasAllocator,
        units: u64,
        out_units: *mut u64,
        capacity: u64,
        out_err: *mut c_int,
    ) -> u64;
    fn atlas_alloc_release_scatter(a: *mut AtlasAllocator, units: *const u64, count: u64) -> c_int;
    fn atlas_alloc_stats_get(a: *const AtlasAllocator, out: *mut AllocStats) -> c_int;
    fn atlas_alloc_txn_begin(a: *mut AtlasAllocator, out_err: *mut c_int) -> u64;
    fn atlas_alloc_txn_track(a: *mut AtlasAllocator, txn: u64, start: u64, granted: u64) -> c_int;
    fn atlas_alloc_txn_track_scatter(a: *mut AtlasAllocator, txn: u64, units: *const u64, count: u64) -> c_int;
    fn atlas_alloc_txn_commit(a: *mut AtlasAllocator, txn: u64) -> c_int;
    fn atlas_alloc_txn_rollback(a: *mut AtlasAllocator, txn: u64) -> c_int;
    fn atlas_alloc_txn_active(a: *const AtlasAllocator, txn: u64) -> c_int;
    fn atlas_alloc_check_invariants(a: *const AtlasAllocator) -> c_int;
    fn atlas_alloc_error_string(code: c_int) -> *const c_char;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AllocError(pub i32);

impl AllocError {
    pub fn message(&self) -> String {
        unsafe {
            let p = atlas_alloc_error_string(self.0);
            if p.is_null() {
                return format!("alloc error {}", self.0);
            }
            CStr::from_ptr(p).to_string_lossy().into_owned()
        }
    }
}

pub type AllocResult<T> = Result<T, AllocError>;

/// Owns a native buddy-allocator arena. The handle is freed on drop.
pub struct AllocArena {
    ptr: *mut AtlasAllocator,
}

// The arena is only ever mutated through `&mut self`; `&self` methods are read-only.
// Callers (atlas-core) serialise all access through an `RwLock`, so concurrent readers are sound.
unsafe impl Send for AllocArena {}
unsafe impl Sync for AllocArena {}

impl AllocArena {
    pub fn new(max_order: u32, unit_bytes: u64) -> AllocResult<Self> {
        let ptr = unsafe { atlas_alloc_create(max_order, unit_bytes) };
        if ptr.is_null() {
            Err(AllocError(-4))
        } else {
            Ok(Self { ptr })
        }
    }

    pub fn abi_version() -> u32 {
        unsafe { atlas_alloc_abi_version() }
    }

    pub fn total_units(&self) -> u64 {
        unsafe { atlas_alloc_total_units(self.ptr) }
    }

    /// Contiguous buddy reservation. Returns `(start, granted)` with `granted` rounded up
    /// to a power of two.
    pub fn reserve(&mut self, units: u64) -> AllocResult<(u64, u64)> {
        let mut start = 0u64;
        let mut granted = 0u64;
        let rc = unsafe { atlas_alloc_reserve(self.ptr, units, &mut start, &mut granted) };
        if rc == 0 {
            Ok((start, granted))
        } else {
            Err(AllocError(rc))
        }
    }

    pub fn release(&mut self, start: u64, granted: u64) -> AllocResult<()> {
        let rc = unsafe { atlas_alloc_release(self.ptr, start, granted) };
        if rc == 0 {
            Ok(())
        } else {
            Err(AllocError(rc))
        }
    }

    pub fn scatter(&mut self, units: u64) -> AllocResult<Vec<u64>> {
        let mut out = vec![0u64; units as usize];
        let mut err: c_int = 0;
        let n = unsafe {
            atlas_alloc_scatter(self.ptr, units, out.as_mut_ptr(), units, &mut err)
        };
        if err != 0 {
            return Err(AllocError(err));
        }
        out.truncate(n as usize);
        Ok(out)
    }

    pub fn release_scatter(&mut self, units: &[u64]) -> AllocResult<()> {
        let rc = unsafe { atlas_alloc_release_scatter(self.ptr, units.as_ptr(), units.len() as u64) };
        if rc == 0 {
            Ok(())
        } else {
            Err(AllocError(rc))
        }
    }

    pub fn stats(&self) -> AllocStats {
        let mut s = AllocStats::default();
        unsafe {
            atlas_alloc_stats_get(self.ptr, &mut s);
        }
        s
    }

    pub fn txn_begin(&mut self) -> AllocResult<u64> {
        let mut err: c_int = 0;
        let id = unsafe { atlas_alloc_txn_begin(self.ptr, &mut err) };
        if err == 0 {
            Ok(id)
        } else {
            Err(AllocError(err))
        }
    }

    pub fn txn_track(&mut self, txn: u64, start: u64, granted: u64) -> AllocResult<()> {
        let rc = unsafe { atlas_alloc_txn_track(self.ptr, txn, start, granted) };
        if rc == 0 {
            Ok(())
        } else {
            Err(AllocError(rc))
        }
    }

    pub fn txn_commit(&mut self, txn: u64) -> AllocResult<()> {
        let rc = unsafe { atlas_alloc_txn_commit(self.ptr, txn) };
        if rc == 0 {
            Ok(())
        } else {
            Err(AllocError(rc))
        }
    }

    pub fn txn_rollback(&mut self, txn: u64) -> AllocResult<()> {
        let rc = unsafe { atlas_alloc_txn_rollback(self.ptr, txn) };
        if rc == 0 {
            Ok(())
        } else {
            Err(AllocError(rc))
        }
    }

    pub fn txn_active(&self, txn: u64) -> bool {
        unsafe { atlas_alloc_txn_active(self.ptr, txn) != 0 }
    }

    pub fn check_invariants(&self) -> AllocResult<()> {
        let rc = unsafe { atlas_alloc_check_invariants(self.ptr) };
        if rc == 0 {
            Ok(())
        } else {
            Err(AllocError(rc))
        }
    }
}

impl Drop for AllocArena {
    fn drop(&mut self) {
        unsafe { atlas_alloc_destroy(self.ptr) };
    }
}

// ------------------------------------------------------------------ C++ optimizer ABI

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct OptHost {
    pub id: u64,
    pub cpu: u64,
    pub ram_mb: u64,
    pub storage_gb: u64,
    pub net_mbps: u64,
    pub vram_mb: u64,
    pub gpus: u32,
    pub numa_nodes: u32,
    pub failure_domain: u32,
    pub online: u32,
    pub power_idle_w: u32,
    pub power_peak_w: u32,
    pub cpus_phys: u32,
    pub pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct OptVm {
    pub id: u64,
    pub cpu_min: u64,
    pub cpu_max: u64,
    pub ram_min_mb: u64,
    pub ram_max_mb: u64,
    pub storage_gb: u64,
    pub net_mbps: u64,
    pub vram_mb: u64,
    pub current_host: u64,
    pub gpus: u32,
    pub tenant: u32,
    pub priority: u32,
    pub overcommit: u32,
    pub numa_strict: u32,
    pub affinity_group: u32,
    pub anti_affinity_group: u32,
    pub pad: u32,
}

pub const OPT_HOST_NONE: u64 = u64::MAX;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct OptWeights {
    pub cpu: f64,
    pub ram: f64,
    pub storage: f64,
    pub net: f64,
    pub gpu: f64,
    pub vram: f64,
    pub fragmentation: f64,
    pub energy: f64,
    pub migration: f64,
    pub waste: f64,
    pub active: f64,
    pub balance: f64,
    pub seed: u64,
    pub sa_iterations: u64,
    pub threads: u32,
    pub exact_max_vms: u32,
    pub exact_max_hosts: u32,
    pub pad: u32,
}

impl Default for OptWeights {
    fn default() -> Self {
        let mut w = OptWeights {
            cpu: 1.0,
            ram: 1.0,
            storage: 0.6,
            net: 0.4,
            gpu: 0.8,
            vram: 0.8,
            fragmentation: 0.5,
            energy: 0.02,
            migration: 1.0,
            waste: 1.0,
            active: 0.5,
            balance: 0.25,
            seed: 0x51A7E5,
            sa_iterations: 0,
            threads: 1,
            exact_max_vms: 8,
            exact_max_hosts: 6,
            pad: 0,
        };
        unsafe { atlas_opt_default_weights(&mut w) };
        w
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct OptMetrics {
    pub active_hosts: u64,
    pub placed_vms: u64,
    pub unplaced_vms: u64,
    pub migrations: u64,
    pub objective: f64,
    pub waste: f64,
    pub fragmentation: f64,
    pub energy_kw: f64,
    pub util_cpu: f64,
    pub util_ram: f64,
    pub util_storage: f64,
    pub util_net: f64,
    pub util_gpu: f64,
    pub util_vram: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct OptPlanRaw {
    pub n_vms: u64,
    pub n_hosts: u64,
    pub vm_ids: *mut u64,
    pub host_of: *mut i64,
    pub moved: *mut u8,
    pub metrics: OptMetrics,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Strategy {
    Ffd = 0,
    Bfd = 1,
    Wmrs = 2,
    Sa = 3,
    Exact = 4,
}

impl Strategy {
    pub fn name(&self) -> &'static str {
        match self {
            Strategy::Ffd => "ffd",
            Strategy::Bfd => "bfd",
            Strategy::Wmrs => "wmrs",
            Strategy::Sa => "sa",
            Strategy::Exact => "exact",
        }
    }
    pub fn from_name(s: &str) -> Option<Strategy> {
        match s {
            "ffd" => Some(Strategy::Ffd),
            "bfd" => Some(Strategy::Bfd),
            "wmrs" => Some(Strategy::Wmrs),
            "sa" => Some(Strategy::Sa),
            "exact" => Some(Strategy::Exact),
            _ => None,
        }
    }
    pub fn all() -> [Strategy; 5] {
        [Strategy::Ffd, Strategy::Bfd, Strategy::Wmrs, Strategy::Sa, Strategy::Exact]
    }
}

#[derive(Clone, Debug)]
pub struct OptError {
    pub code: i32,
    pub message: String,
}

#[link(name = "atlas_opt")]
extern "C" {
    fn atlas_opt_abi_version() -> u32;
    fn atlas_opt_default_weights(out: *mut OptWeights);
    fn atlas_opt_plan_compute(
        hosts: *const OptHost,
        n_hosts: u64,
        vms: *const OptVm,
        n_vms: u64,
        w: *const OptWeights,
        strategy: c_int,
        plan: *mut OptPlanRaw,
        errbuf: *mut c_char,
        errcap: usize,
    ) -> c_int;
    fn atlas_opt_plan_free(plan: *mut OptPlanRaw);
    fn atlas_opt_validate(
        hosts: *const OptHost,
        n_hosts: u64,
        vms: *const OptVm,
        n_vms: u64,
        plan: *const OptPlanRaw,
        errbuf: *mut c_char,
        errcap: usize,
    ) -> c_int;
}

/// Owns a native plan produced by the C++ optimizer.
pub struct OptPlan {
    raw: OptPlanRaw,
}

unsafe impl Send for OptPlan {}

impl OptPlan {
    pub fn n_vms(&self) -> usize {
        self.raw.n_vms as usize
    }
    pub fn host_of(&self, i: usize) -> i64 {
        debug_assert!(i < self.n_vms());
        unsafe { *self.raw.host_of.add(i) }
    }
    pub fn vm_id(&self, i: usize) -> u64 {
        debug_assert!(i < self.n_vms());
        unsafe { *self.raw.vm_ids.add(i) }
    }
    pub fn moved(&self, i: usize) -> bool {
        debug_assert!(i < self.n_vms());
        unsafe { *self.raw.moved.add(i) != 0 }
    }
    pub fn metrics(&self) -> OptMetrics {
        self.raw.metrics
    }
}

impl std::fmt::Debug for OptPlan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OptPlan")
            .field("n_vms", &self.raw.n_vms)
            .field("n_hosts", &self.raw.n_hosts)
            .finish()
    }
}

impl Drop for OptPlan {
    fn drop(&mut self) {
        unsafe { atlas_opt_plan_free(&mut self.raw) };
    }
}

pub fn opt_abi_version() -> u32 {
    unsafe { atlas_opt_abi_version() }
}

fn err_string(buf: &[c_char]) -> String {
    unsafe {
        CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned()
    }
}

pub fn opt_plan_compute(
    hosts: &[OptHost],
    vms: &[OptVm],
    w: &OptWeights,
    strategy: Strategy,
) -> Result<OptPlan, OptError> {
    let mut raw = OptPlanRaw {
        n_vms: 0,
        n_hosts: 0,
        vm_ids: std::ptr::null_mut(),
        host_of: std::ptr::null_mut(),
        moved: std::ptr::null_mut(),
        metrics: OptMetrics::default(),
    };
    let mut errbuf = [0 as c_char; 256];
    let rc = unsafe {
        atlas_opt_plan_compute(
            hosts.as_ptr(),
            hosts.len() as u64,
            vms.as_ptr(),
            vms.len() as u64,
            w,
            strategy as c_int,
            &mut raw,
            errbuf.as_mut_ptr(),
            errbuf.len(),
        )
    };
    if rc == 0 {
        Ok(OptPlan { raw })
    } else {
        Err(OptError { code: rc, message: err_string(&errbuf) })
    }
}

pub fn opt_validate(hosts: &[OptHost], vms: &[OptVm], plan: &OptPlan) -> Result<usize, OptError> {
    let mut errbuf = [0 as c_char; 256];
    let rc = unsafe {
        atlas_opt_validate(
            hosts.as_ptr(),
            hosts.len() as u64,
            vms.as_ptr(),
            vms.len() as u64,
            &plan.raw,
            errbuf.as_mut_ptr(),
            errbuf.len(),
        )
    };
    if rc < 0 {
        Err(OptError { code: rc, message: err_string(&errbuf) })
    } else {
        Ok(rc as usize)
    }
}

/// Formats a string for passing to C (kept for diagnostics).
pub fn c_string(s: &str) -> CString {
    CString::new(s).unwrap_or_else(|_| CString::new("").unwrap())
}
