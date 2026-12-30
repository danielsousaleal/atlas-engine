# Testing Guide

## Inventory (207 test functions)

| Suite | Location | Count | Notes |
|---|---|---:|---|
| C allocator tests | `allocator/atlas_alloc_tests.c` | 17 functions (150 `CHECK`s) | Covers ABI, create/invalid, stats, contiguous/scattered, alignment, fragmentation, reservations, transactions, double-free, bounds, overflow, validation, random stress |
| C++ optimizer tests | `optimizer/atlas_opt_tests.cpp` | 21 functions (120 `CHECK`s) | FFD/BFD/weighted/SA/exact, GPU/VRAM, affinity/anti/NUMA/overcommit, rejection, invalid/null boundaries, parallel determinism and 12-thread cap, metrics/energy/fragmentation |
| Blood tests | `policy/policy_tests.blood`, `policy/model_tests.blood` | 37 tests | Validation/admission/quota/migration/audit/protocol units, 3 `verify.property` property tests, 2 proved models + 6 mutant-detection tests + transition trace |
| Rust unit tests | `core/src/*.rs` | 117 tests | Allocator/optimizer FFI wrappers, WAL CRC/snapshot/corruption, cluster operations/idempotency/concurrency/reservations/migrations/faults/recovery/Blood/optimizer, scheduler, metrics, API dispatch/HTTP, simulator, benchmark |
| Rust acceptance tests | `core/tests/acceptance.rs` | 15 tests | Real HTTP server SIGKILL recovery, CLI crash injection at prepare/reserve/transfer/commit/cleanup, 4 property tests, cross-language optimizer+Blood+core differential, FFI boundary/overflow, policy protocol errors, scenario B real benchmark |

Total: 207 test functions. Property-based coverage: C deterministic random
stress (2,000 ops), Rust acceptance random quota/idempotency/migration/reopen
properties, Blood `verify.property` (demand accounting, anti-affinity
detection, quota monotonicity).

## Commands

```sh
make test       # C tests + C++ tests + Blood test + cargo test (unit + acceptance)
make sanitize   # CMake ASan/UBSan build + C/C++ tests under ASan/UBSan + Blood tests
make api-test   # starts real API on 127.0.0.1:9080, runs tests/api_smoke.py, kills server
make verify     # build + test + sanitize + api-test + policy ping
```

## Model checking

`policy/model_tests.blood` runs `verify.spec(...).try_explore` over reduced
finite models:

- `MigModel` (2 hosts × capacity 2 units, 2 VMs, phases, reservations, abort/interrupt):
  bound `max_states=500000`, `deadlock=false`. Correct model must reach `Proof.Proved`;
  4 mutants must be `Proof.Violated` and pass `verify.breaks` with pinned
  `(op, FailureKind.Custom)` ids.
- `AdmModel` (quota=1 slot, create/retry/delete): 2 mutants (`DuplicateIdempotent`,
  `AllowOverQuota`) caught; proving rejected ops don't alter state and idempotent
  retries don't duplicate effects.

Limits are documented in `ARCHITECTURE.md` §9. Model checking certifies the
abstraction under its documented bounds; full-state runtime invariants are
checked by Blood validation/audit endpoints and acceptance tests.

## Acceptance highlights

- Concurrent creation: 8 threads race for the last full host; exactly 1 succeeds, 7 rejected, state valid.
- Duplicate free: C and Rust wrappers reject; allocator statistics remain accurate.
- Migration faults at every phase (in-process: rollback or committed-cleanup deferred; subprocess crashes: recovery rollback/rollforward).
- WAL partial corruption/truncation files: detected, valid prefix preserved, state valid, new VMs work after recovery.
- Abrupt kill of `atlas serve` subprocess after HTTP writes: reopen recovers host+VM, audit valid.
- FFI invalid data/overflow: null pointers, bad indices, self anti-affinity, huge values, huge allocator page counts all return errors without panic or corruption.
- Idempotent HTTP/VM operations: repeated create key/same id returns stored outcome; repeated DELETE returns `deleted:false`.
- Cross-language differential: C++ optimization plan validated by Blood `validate_migration`, applied through Rust migration protocol (C allocator reservations), then Blood `validate`/`audit` consistent.

## Sanitizer evidence

`make sanitize` uses `-fsanitize=address,undefined -fno-omit-frame-pointer` with
`ASAN_OPTIONS=detect_leaks=1:halt_on_error=1` and
`UBSAN_OPTIONS=halt_on_error=1:print_stacktrace=1`; both C and C++ suites report
0 failures and no sanitizer diagnostics; Blood tests run in the same target.
