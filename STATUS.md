# ATLAS — Status

## Phase 0 — environment (done)
- Linux Ubuntu 24.04, 20 vCPU (Intel Xeon 8568Y+), 235 GiB RAM, 170 GiB free disk.
- Installed: rustc/cargo 1.101.0, rustfmt 1.12.0, clippy 0.1.101 (rustup), gcc/g++ 13.3.0
  (C++23), clang 18.1.3, lld, llvm, cmake 3.28.3, ninja 1.11.1, blood 0.0.28, git 2.43.0.
- Project at `/root/atlas-engine`, git repo initialised, `docs/ENVIRONMENT.md` records versions.

## Phase 1 — architecture (done)
- `ARCHITECTURE.md` written (components, flow, contracts, ownership, concurrency, invariants,
  failure handling, modelling limits).

## Phase 3 — C allocator (done)
- C17 buddy allocator with dynamic bitmaps: contiguous/scatter reservations, double-free and
  bounds/overflow rejection, transactions with rollback, fragmentation statistics, invariants
  checker. 24 unit tests pass, ASan+UBSan clean.

## Phase 4 — C++23 optimizer (done, first pass)
- FFD, BFD (residual-ordered set), WMRS (branch-and-bound over a max/min segment tree),
  simulated annealing + swap/move neighbourhoods with parallel restarts, exact branch-and-bound.
  C ABI with exception barrier, plan validation. 18 tests pass (incl. exact vs brute force).

## Pending
- Phase 2 Rust core, Phase 5 Blood policy engine, Phase 6 WAL/snapshots, Phase 7 API,
  Phase 8 simulator/benchmarks, Phase 9 acceptance tests, Phase 10 docs/Makefile.
