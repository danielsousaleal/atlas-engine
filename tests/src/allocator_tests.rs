//! Acceptance tests for the C17 allocator through the safe Rust wrappers.

use crate::helpers::*;
use atlas_bindings::AllocArena;

#[test]
fn alloc_abi_version_is_one() {
    assert_eq!(AllocArena::abi_version(), 1);
}

#[test]
fn alloc_reserve_and_release_roundtrip() {
    let mut a = AllocArena::new(10, 4096).unwrap();
    assert_eq!(a.total_units(), 1024);
    let (s, g) = a.reserve(33).unwrap();
    assert_eq!(g, 64);
    assert_eq!(s % 64, 0);
    a.release(s, g).unwrap();
    let st = a.stats();
    assert_eq!(st.free_units, 1024);
    assert_eq!(st.free_blocks, 1);
}

#[test]
fn alloc_rounds_up_to_power_of_two() {
    let mut a = AllocArena::new(8, 1).unwrap();
    for (want, got) in [(1u64, 1u64), (2, 2), (3, 4), (5, 8), (17, 32), (64, 64)] {
        let (s, g) = a.reserve(want).unwrap();
        assert_eq!(g, got, "want {want}");
        a.release(s, g).unwrap();
    }
}

#[test]
fn alloc_release_rejects_double_free() {
    let mut a = AllocArena::new(8, 1).unwrap();
    let (s, g) = a.reserve(8).unwrap();
    a.release(s, g).unwrap();
    let e = a.release(s, g).unwrap_err();
    assert_eq!(e.0, -3);
    assert!(e.message().contains("double free"));
    assert_eq!(a.stats().double_free_rejects, 1);
}

#[test]
fn alloc_release_rejects_bad_bounds_and_alignment() {
    let mut a = AllocArena::new(8, 1).unwrap();
    let (s, g) = a.reserve(16).unwrap();
    assert!(a.release(s + 1, g).is_err());
    assert!(a.release(s, 3).is_err());
    assert!(a.release(256, 1).is_err());
    assert!(a.release(u64::MAX, 1).is_err());
    a.release(s, g).unwrap();
    assert!(a.check_invariants().is_ok());
}

#[test]
fn alloc_exhaustion_returns_nomem() {
    let mut a = AllocArena::new(6, 1).unwrap();
    let mut live = Vec::new();
    for _ in 0..64 {
        live.push(a.reserve(1).unwrap());
    }
    assert!(a.reserve(1).is_err());
    for (s, g) in live {
        a.release(s, g).unwrap();
    }
    assert_eq!(a.stats().free_units, 64);
}

#[test]
fn alloc_scatter_roundtrip_and_double_free() {
    let mut a = AllocArena::new(8, 1).unwrap();
    let units = a.scatter(40).unwrap();
    assert_eq!(units.len(), 40);
    assert_eq!(a.stats().free_units, 256 - 40);
    a.release_scatter(&units).unwrap();
    assert_eq!(a.stats().free_units, 256);
    assert!(a.release_scatter(&units).is_err());
    assert!(a.check_invariants().is_ok());
}

#[test]
fn alloc_transaction_rollback_restores_state() {
    let mut a = AllocArena::new(10, 1).unwrap();
    let txn = a.txn_begin().unwrap();
    let (s, g) = a.reserve(16).unwrap();
    a.txn_track(txn, s, g).unwrap();
    assert!(a.txn_active(txn));
    assert_eq!(a.stats().reserved_units, 16);
    a.txn_rollback(txn).unwrap();
    assert!(!a.txn_active(txn));
    let st = a.stats();
    assert_eq!(st.free_units, 1024);
    assert_eq!(st.rollbacks, 1);
    assert!(a.check_invariants().is_ok());
}

#[test]
fn alloc_transaction_commit_keeps_allocation() {
    let mut a = AllocArena::new(10, 1).unwrap();
    let txn = a.txn_begin().unwrap();
    let (s, g) = a.reserve(16).unwrap();
    a.txn_track(txn, s, g).unwrap();
    a.txn_commit(txn).unwrap();
    assert_eq!(a.stats().free_units, 1024 - 16);
    assert_eq!(a.stats().reserved_units, 0);
    a.release(s, g).unwrap();
    assert_eq!(a.stats().free_units, 1024);
}

#[test]
fn alloc_fragmentation_is_reported() {
    let mut a = AllocArena::new(8, 1).unwrap();
    let mut all = Vec::new();
    for _ in 0..256 {
        all.push(a.reserve(1).unwrap());
    }
    a.release(all[0].0, all[0].1).unwrap();
    let st = a.stats();
    assert_eq!(st.free_units, 1);
    assert_eq!(st.largest_free_block, 1);
    assert!(st.fragmentation >= 0.0);
}

#[test]
fn alloc_invalid_arguments_are_rejected() {
    assert!(AllocArena::new(0, 1).is_err());
    assert!(AllocArena::new(99, 1).is_err());
    let mut a = AllocArena::new(4, 1).unwrap();
    assert!(a.reserve(0).is_err());
    assert!(a.reserve(u64::MAX).is_err());
}

#[test]
fn alloc_random_ops_match_a_reference_model() {
    let mut a = AllocArena::new(12, 1).unwrap();
    let mut rng = Rng::new(0xABCDEF);
    let mut recs: Vec<(u64, u64)> = Vec::new();
    let mut live: u64 = 0;
    for step in 0..3000 {
        let do_release = !recs.is_empty() && (rng.below(100) < 45 || recs.len() > 1000);
        if do_release {
            let i = rng.below(recs.len() as u64) as usize;
            let (s, g) = recs.swap_remove(i);
            a.release(s, g).unwrap();
            live -= g;
        } else {
            let want = 1 + rng.below(96);
            match a.reserve(want) {
                Ok((s, g)) => {
                    assert!(g >= want && g.is_power_of_two());
                    assert_eq!(s % g, 0);
                    recs.push((s, g));
                    live += g;
                }
                Err(_) => {}
            }
        }
        if step % 211 == 0 {
            assert_eq!(a.stats().free_units, 4096 - live);
            a.check_invariants().unwrap();
        }
    }
    for (s, g) in recs {
        a.release(s, g).unwrap();
        live -= g;
    }
    assert_eq!(live, 0);
    assert_eq!(a.stats().free_blocks, 1);
    a.check_invariants().unwrap();
}
