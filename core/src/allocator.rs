use std::ffi::CStr;
use std::os::raw::{c_char, c_int};
use std::ptr::NonNull;

#[repr(C)]
pub struct AtlasAllocator {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct AtlasAllocInfo {
    pub id: u64,
    pub start: u64,
    pub pages: u64,
    pub block_pages: u64,
    pub order: u32,
    pub kind: u32,
    pub flags: u32,
    pub txn_id: u32,
}

#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct AtlasAllocStats {
    pub total_pages: u64,
    pub usable_pages: u64,
    pub used_pages: u64,
    pub free_pages: u64,
    pub free_blocks: u64,
    pub largest_free_block: u64,
    pub active_allocations: u32,
    pub active_reservations: u32,
    pub txns_started: u32,
    pub txns_rolled_back: u32,
    pub fragmentation: f64,
    pub internal_waste: f64,
}

pub const ATLAS_OK: u32 = 0;
pub const ATLAS_ERR_INVALID: u32 = 2;
pub const ATLAS_ERR_OVERFLOW: u32 = 4;
pub const ATLAS_ERR_DOUBLE_FREE: u32 = 5;

extern "C" {
    fn atlas_alloc_abi_version() -> u32;
    fn atlas_alloc_error_name(err: u32) -> *const c_char;
    fn atlas_alloc_create(pages: u64, err: *mut u32) -> *mut AtlasAllocator;
    fn atlas_alloc_destroy(a: *mut AtlasAllocator);
    fn atlas_alloc_alloc_contiguous(
        a: *mut AtlasAllocator,
        pages: u64,
        out_id: *mut u64,
        out_start: *mut u64,
        err: *mut u32,
    ) -> c_int;
    fn atlas_alloc_alloc_scattered(
        a: *mut AtlasAllocator,
        pages: u64,
        out_pages: *mut u64,
        out_cap: u32,
        out_count: *mut u32,
        out_id: *mut u64,
        err: *mut u32,
    ) -> c_int;
    fn atlas_alloc_reserve_contiguous(
        a: *mut AtlasAllocator,
        pages: u64,
        out_id: *mut u64,
        out_start: *mut u64,
        err: *mut u32,
    ) -> c_int;
    fn atlas_alloc_commit_reserved(a: *mut AtlasAllocator, id: u64, err: *mut u32) -> c_int;
    fn atlas_alloc_release(a: *mut AtlasAllocator, id: u64, err: *mut u32) -> c_int;
    fn atlas_alloc_get_info(
        a: *const AtlasAllocator,
        id: u64,
        out: *mut AtlasAllocInfo,
    ) -> c_int;
    fn atlas_alloc_get_stats(
        a: *const AtlasAllocator,
        out: *mut AtlasAllocStats,
    ) -> c_int;
    fn atlas_alloc_validate(a: *const AtlasAllocator, err: *mut u32) -> c_int;
    fn atlas_alloc_find_free_run(
        a: *const AtlasAllocator,
        pages: u64,
        out_start: *mut u64,
        err: *mut u32,
    ) -> c_int;
    fn atlas_alloc_txn_begin(
        a: *mut AtlasAllocator,
        out_txn_id: *mut u64,
        err: *mut u32,
    ) -> c_int;
    fn atlas_alloc_txn_commit(a: *mut AtlasAllocator, txn_id: u64, err: *mut u32) -> c_int;
    fn atlas_alloc_txn_rollback(a: *mut AtlasAllocator, txn_id: u64, err: *mut u32) -> c_int;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllocError {
    pub code: u32,
    pub name: String,
}

impl std::fmt::Display for AllocError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "allocator error {} ({})", self.code, self.name)
    }
}
impl std::error::Error for AllocError {}

fn error_from(code: u32) -> AllocError {
    let name = if code == ATLAS_OK {
        "ok".to_string()
    } else {
        unsafe {
            let p = atlas_alloc_error_name(code);
            if p.is_null() {
                "unknown".to_string()
            } else {
                CStr::from_ptr(p).to_string_lossy().into_owned()
            }
        }
    };
    AllocError { code, name }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Allocation {
    pub id: u64,
    pub start: u64,
    pub pages: u64,
    pub block_pages: u64,
    pub order: u32,
    pub kind: u32,
}

pub struct PageAllocator {
    ptr: NonNull<AtlasAllocator>,
}

unsafe impl Send for PageAllocator {}

impl PageAllocator {
    pub fn new(pages: u64) -> Result<Self, AllocError> {
        let mut err = 0u32;
        let ptr = unsafe { atlas_alloc_create(pages, &mut err) };
        let nonnull = NonNull::new(ptr).ok_or_else(|| error_from(if err == 0 { 3 } else { err }))?;
        Ok(Self { ptr: nonnull })
    }

    pub fn abi_version() -> u32 {
        unsafe { atlas_alloc_abi_version() }
    }

    pub fn alloc_contiguous(&mut self, pages: u64) -> Result<Allocation, AllocError> {
        let mut id = 0u64;
        let mut start = 0u64;
        let mut err = 0u32;
        let rc = unsafe {
            atlas_alloc_alloc_contiguous(self.ptr.as_ptr(), pages, &mut id, &mut start, &mut err)
        };
        if rc != 0 {
            return Err(error_from(if err == 0 { rc as u32 } else { err }));
        }
        let info = self.info(id)?;
        Ok(Allocation {
            id,
            start,
            pages,
            block_pages: info.block_pages,
            order: info.order,
            kind: info.kind,
        })
    }

    pub fn alloc_scattered(&mut self, pages: u64) -> Result<(Allocation, Vec<u64>), AllocError> {
        let mut buf = vec![0u64; pages as usize];
        let mut count = 0u32;
        let mut id = 0u64;
        let mut err = 0u32;
        let rc = unsafe {
            atlas_alloc_alloc_scattered(
                self.ptr.as_ptr(),
                pages,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut count,
                &mut id,
                &mut err,
            )
        };
        if rc != 0 {
            return Err(error_from(if err == 0 { rc as u32 } else { err }));
        }
        buf.truncate(count as usize);
        let info = self.info(id)?;
        Ok((
            Allocation {
                id,
                start: 0,
                pages,
                block_pages: info.block_pages,
                order: info.order,
                kind: info.kind,
            },
            buf,
        ))
    }

    pub fn reserve_contiguous(&mut self, pages: u64) -> Result<Allocation, AllocError> {
        let mut id = 0u64;
        let mut start = 0u64;
        let mut err = 0u32;
        let rc = unsafe {
            atlas_alloc_reserve_contiguous(self.ptr.as_ptr(), pages, &mut id, &mut start, &mut err)
        };
        if rc != 0 {
            return Err(error_from(if err == 0 { rc as u32 } else { err }));
        }
        let info = self.info(id)?;
        Ok(Allocation {
            id,
            start,
            pages,
            block_pages: info.block_pages,
            order: info.order,
            kind: info.kind,
        })
    }

    pub fn commit_reserved(&mut self, id: u64) -> Result<(), AllocError> {
        let mut err = 0u32;
        let rc = unsafe { atlas_alloc_commit_reserved(self.ptr.as_ptr(), id, &mut err) };
        if rc != 0 {
            return Err(error_from(if err == 0 { rc as u32 } else { err }));
        }
        Ok(())
    }

    pub fn release(&mut self, id: u64) -> Result<(), AllocError> {
        let mut err = 0u32;
        let rc = unsafe { atlas_alloc_release(self.ptr.as_ptr(), id, &mut err) };
        if rc != 0 {
            return Err(error_from(if err == 0 { rc as u32 } else { err }));
        }
        Ok(())
    }

    pub fn info(&self, id: u64) -> Result<AtlasAllocInfo, AllocError> {
        let mut info = AtlasAllocInfo::default();
        let rc = unsafe { atlas_alloc_get_info(self.ptr.as_ptr(), id, &mut info) };
        if rc != 0 {
            return Err(error_from(rc as u32));
        }
        Ok(info)
    }

    pub fn stats(&self) -> Result<AtlasAllocStats, AllocError> {
        let mut stats = AtlasAllocStats::default();
        let rc = unsafe { atlas_alloc_get_stats(self.ptr.as_ptr(), &mut stats) };
        if rc != 0 {
            return Err(error_from(rc as u32));
        }
        Ok(stats)
    }

    pub fn validate(&self) -> Result<bool, AllocError> {
        let mut err = 0u32;
        let ok = unsafe { atlas_alloc_validate(self.ptr.as_ptr(), &mut err) };
        if err != 0 {
            return Err(error_from(err));
        }
        Ok(ok == 1)
    }

    pub fn find_free_run(&self, pages: u64) -> Result<u64, AllocError> {
        let mut start = 0u64;
        let mut err = 0u32;
        let rc =
            unsafe { atlas_alloc_find_free_run(self.ptr.as_ptr(), pages, &mut start, &mut err) };
        if rc != 0 {
            return Err(error_from(if err == 0 { rc as u32 } else { err }));
        }
        Ok(start)
    }

    pub fn txn_begin(&mut self) -> Result<u64, AllocError> {
        let mut id = 0u64;
        let mut err = 0u32;
        let rc = unsafe { atlas_alloc_txn_begin(self.ptr.as_ptr(), &mut id, &mut err) };
        if rc != 0 {
            return Err(error_from(if err == 0 { rc as u32 } else { err }));
        }
        Ok(id)
    }

    pub fn txn_commit(&mut self, txn_id: u64) -> Result<(), AllocError> {
        let mut err = 0u32;
        let rc = unsafe { atlas_alloc_txn_commit(self.ptr.as_ptr(), txn_id, &mut err) };
        if rc != 0 {
            return Err(error_from(if err == 0 { rc as u32 } else { err }));
        }
        Ok(())
    }

    pub fn txn_rollback(&mut self, txn_id: u64) -> Result<(), AllocError> {
        let mut err = 0u32;
        let rc = unsafe { atlas_alloc_txn_rollback(self.ptr.as_ptr(), txn_id, &mut err) };
        if rc != 0 {
            return Err(error_from(if err == 0 { rc as u32 } else { err }));
        }
        Ok(())
    }
}

impl Drop for PageAllocator {
    fn drop(&mut self) {
        unsafe { atlas_alloc_destroy(self.ptr.as_ptr()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrapper_abi_and_errors() {
        assert_eq!(PageAllocator::abi_version(), 1);
        let e = error_from(ATLAS_ERR_DOUBLE_FREE);
        assert_eq!(e.name, "double_free");
        assert!(PageAllocator::new(0).is_err());
    }

    #[test]
    fn wrapper_alloc_info_and_release() {
        let mut a = PageAllocator::new(16).unwrap();
        let alloc = a.alloc_contiguous(3).unwrap();
        assert_eq!(alloc.start, 0);
        assert_eq!(alloc.block_pages, 4);
        let info = a.info(alloc.id).unwrap();
        assert_eq!(info.pages, 3);
        assert_eq!(info.kind, 0);
        a.release(alloc.id).unwrap();
        let err = a.release(alloc.id).unwrap_err();
        assert_eq!(err.code, ATLAS_ERR_DOUBLE_FREE);
        assert!(a.validate().unwrap());
    }

    #[test]
    fn wrapper_scattered_and_stats() {
        let mut a = PageAllocator::new(32).unwrap();
        let mut c1 = a.alloc_contiguous(4).unwrap();
        let c2 = a.alloc_contiguous(4).unwrap();
        a.release(c2.id).unwrap();
        let (sc, pages) = a.alloc_scattered(3).unwrap();
        assert_eq!(pages.len(), 3);
        let st = a.stats().unwrap();
        assert_eq!(st.used_pages, 4 + 3);
        assert_eq!(st.active_allocations, 2);
        assert!(sc.pages == 3);
        a.release(sc.id).unwrap();
        a.release(c1.id).unwrap();
        let st2 = a.stats().unwrap();
        assert_eq!(st2.used_pages, 0);
        assert_eq!(st2.free_blocks, 1);
        c1.id = 0;
        assert_eq!(c1.kind, 0);
        assert!(a.validate().unwrap());
    }

    #[test]
    fn wrapper_reservation_commit_and_txn() {
        let mut a = PageAllocator::new(64).unwrap();
        let r = a.reserve_contiguous(2).unwrap();
        let st = a.stats().unwrap();
        assert_eq!(st.active_reservations, 1);
        a.commit_reserved(r.id).unwrap();
        assert_eq!(a.stats().unwrap().active_reservations, 0);
        let t = a.txn_begin().unwrap();
        let x = a.alloc_contiguous(4).unwrap();
        assert_eq!(a.stats().unwrap().used_pages, 2 + 4);
        a.txn_rollback(t).unwrap();
        assert_eq!(a.stats().unwrap().used_pages, 2);
        assert!(a.info(x.id).is_err());
        assert!(a.validate().unwrap());
        a.release(r.id).unwrap();
    }

    #[test]
    fn wrapper_fragmentation_and_find_run() {
        let mut a = PageAllocator::new(16).unwrap();
        let mut ids = Vec::new();
        for _ in 0..8 {
            ids.push(a.alloc_contiguous(2).unwrap().id);
        }
        for i in (0..8).step_by(2) {
            a.release(ids[i]).unwrap();
        }
        let st = a.stats().unwrap();
        assert_eq!(st.free_pages, 8);
        assert!((st.fragmentation - 0.75).abs() < 0.01);
        let start = a.find_free_run(2).unwrap();
        assert_eq!(start, 0);
        assert!(a.find_free_run(9).is_err());
        assert!(a.validate().unwrap());
    }

    #[test]
    fn wrapper_overflow_and_invalid() {
        let mut a = PageAllocator::new(8).unwrap();
        let e = a.alloc_contiguous(9).unwrap_err();
        assert_eq!(e.code, 11);
        let e2 = a.alloc_contiguous(0).unwrap_err();
        assert_eq!(e2.code, ATLAS_ERR_INVALID);
        let e3 = a.alloc_contiguous(1u64 << 23).unwrap_err();
        assert_eq!(e3.code, ATLAS_ERR_INVALID);
        assert_eq!(PageAllocator::new((1u64 << 22) + 1).is_err(), true);
    }

    #[test]
    fn wrapper_random_stress_preserves_invariants() {
        let mut a = PageAllocator::new(256).unwrap();
        let mut rng = 0x1234_5678_9abc_def0u64;
        let mut active: Vec<u64> = Vec::new();
        for step in 0..800 {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            if rng % 100 < 60 || active.is_empty() {
                let pages = 1 + (rng % 8);
                if let Ok(x) = a.alloc_contiguous(pages) {
                    active.push(x.id);
                }
            } else {
                let idx = (rng as usize) % active.len();
                let id = active.swap_remove(idx);
                a.release(id).unwrap();
                let e = a.release(id).unwrap_err();
                assert_eq!(e.code, ATLAS_ERR_DOUBLE_FREE);
            }
            if step % 17 == 0 {
                assert!(a.validate().unwrap());
            }
        }
        for id in active {
            a.release(id).unwrap();
        }
        let st = a.stats().unwrap();
        assert_eq!(st.used_pages, 0);
        assert!(a.validate().unwrap());
    }
}
