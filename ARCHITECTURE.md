# ATLAS — Architecture

ATLAS is a simulated virtual-infrastructure management and optimisation engine. It manages
clusters of thousands of physical hosts and hundreds of thousands of VMs. All infrastructure is
synthetic; nothing talks to a real hypervisor.

## 1. Components and responsibilities

| Directory | Language | Responsibility |
|---|---|---|
| `allocator/` | C17 | Resource arena: buddy allocator with dynamic bitmaps for contiguous reservations, scatter (non-contiguous) reservations, double-free rejection, fragmentation statistics, transaction-tracked rollback. Stable C ABI (`atlas_alloc_*`, ABI v1). |
| `optimizer/` | C++23 | Multidimensional VM placement and consolidation: FFD, BFD, WMRS scoring, simulated annealing + local search, exact branch-and-bound for small instances. C ABI (`atlas_opt_*`, ABI v1), all exceptions stopped at the boundary. |
| `policy/` | Blood | Independent policy/audit engine: admission control, tenant quota checks, affinity/anti-affinity checks, migration-plan verification, state audit, bounded model checking of system invariants (`verify` package). Runs as a persistent local process speaking a versioned JSON-lines protocol. |
| `bindings/` | Rust | Raw FFI declarations + safe RAII wrappers around the C and C++ libraries (`AllocArena`, `OptProblem`, `OptPlan`, `PolicyClient`). All `unsafe` is here. |
| `core/` | Rust | Domain model, cluster state machine, hosts/VMs, reservations with expiry, events, task scheduler, idempotency table, transactional WAL + snapshots + deterministic replay, metrics registry. |
| `api/` | Rust | HTTP/1.1 REST server on 127.0.0.1:9080 (no external crates). Routes, JSON codec, metrics endpoint. |
| `simulator/` | Rust | Deterministic synthetic infrastructure generator (SplitMix64, seed configurable). |
| `benchmarks/` | Rust | Scenario runner A–E, strategy comparison, repeated measurements, real timings/memory. |
| `cli/` | Rust | `atlas-cli` binary: `serve`, `sim`, `bench`, `validate`, `snapshot`, `policy`, `version`. |
| `tests/` | Rust | Acceptance/integration tests (100+), property-based tests, cross-language differential tests. |
| `scripts/`, `docs/` | shell/markdown | Environment capture, protocol docs, design notes. |

## 2. Data flow

```
HTTP request
  -> api (parse JSON, idempotency key)
     -> core::Cluster (single-writer state machine under RwLock)
        -> bindings::AllocArena (C buddy allocator: RAM pages + vCPU slots per host)
        -> core::wal (append record, fsync)
        -> bindings::PolicyClient --- JSON lines ---> policy process (Blood)
     <- response + metrics sample
periodic: core::snapshot -> state file + WAL LSN
background: core::Scheduler -> reservation expiry, snapshot cadence
offline: simulator -> core::Cluster -> optimizer (C ABI) -> plan -> validated by Blood -> applied
```

1. The API parses a request and looks up the `Idempotency-Key`. A key that already
   completed returns the stored response; the same key with a different body is rejected (409).
2. The cluster takes the write lock and validates the request against the current state.
3. Resource reservation: per host, `allocator` (C) reserves RAM pages and vCPU slots; other
   dimensions are counters in `core`. All-or-nothing: partial failure rolls back through the
   allocator transaction (`atlas_alloc_txn_rollback`).
4. The mutation is appended to the WAL as a *record of effect* (not an operation), with a
   CRC32 checksum, then applied in memory.
5. The Blood policy engine is asked to audit the resulting state (asynchronous barrier for
   `POST /cluster/validate`, inline for `POST /vms` admission when enabled).
6. Response + latency sample to the metrics registry.

## 3. Cross-language contracts

### 3.1 C allocator (`allocator/include/atlas_alloc.h`, ABI 1)

* `atlas_alloc_create(max_order, unit_bytes)` → handle; arena holds `2^max_order` units.
* `atlas_alloc_reserve(a, units, &start, &granted)` → contiguous power-of-two block;
  `granted` is the rounded size; `start` is the block index (unit index).
* `atlas_alloc_release(a, start, granted)` → rejects double free, misalignment, non-power-of-two
  `granted`, and out-of-bounds. `free_units` is the single source of truth for capacity.
* `atlas_alloc_scatter` / `atlas_alloc_release_scatter` → non-contiguous unit pool.
* `atlas_alloc_txn_begin/track/track_scatter/commit/rollback` → reservation transactions.
* `atlas_alloc_stats_get` → fragmentation (`1 - largest_free_block/free_units`), counters.
* Errors are negative `int` codes; no allocation is returned on error.

### 3.2 C++ optimizer (`optimizer/include/atlas_opt.h`, ABI 1)

* Input: `atlas_opt_host[]`, `atlas_opt_vm[]`, `atlas_opt_weights`, strategy.
* Output: `atlas_opt_plan { vm_ids[], host_of[], moved[], metrics }` allocated with `malloc`
  inside the library and released by `atlas_opt_plan_free` only.
* `atlas_opt_validate` re-checks a plan against all hard constraints.
* Return codes: `0` ok, `-1` invalid argument, `-2` internal exception, `-3` exact limits
  exceeded, `-4` out of memory. No exception crosses `extern "C"`.

### 3.3 Blood policy protocol (`docs/PROTOCOL.md`, protocol v1)

JSON lines over stdin/stdout of one persistent child process, `{"v":1,"op":...}` requests and
`{"v":1,"ok":...,...}` responses. Operations: `ping`, `audit` (full state snapshot),
`admit` (admission decision), `plan_check` (migration plan verification), `verify` (bounded
model check). The Rust side spawns `blood run`/built binary with piped stdio and enforces a
request timeout; a dead child is restarted (max 3 attempts) and the call fails closed.

## 4. Memory ownership

* **C allocator** — the handle owns every bitmap; the caller only receives integer indices.
  No pointer escapes; `atlas_alloc_destroy` frees everything.
* **C++ optimizer** — the library copies all inputs into internal vectors; the returned plan
  arrays are owned by the caller and freed by `atlas_opt_plan_free`. Input arrays are never
  mutated (`const`).
* **Rust** — `AllocArena` and `OptPlan` own their native handles and release them in `Drop`.
  Raw handles never escape the `bindings` crate (`#![forbid(unsafe_op_in_unsafe_fn)]`).
* **Blood** — the policy process owns its state; Rust only sends and parses strings.

## 5. Concurrency strategy

* `Cluster` is guarded by `RwLock<ClusterState>`; mutations are serialised on the write lock,
  reads (`GET /hosts`, `/vms`, `/metrics`, `/events`) run concurrently.
* Per-host allocator handles are only touched under the write lock; a host's arena is
  created at host registration and destroyed with the host.
* `Scheduler` is a dedicated thread (expiry ticks every 200 ms; snapshot every N ticks).
  It communicates with the state through the same lock, so there is exactly one writer.
* Immutable snapshots (`Arc<Snapshot>`) are handed to the optimizer and to Blood; the
  optimizer itself uses `std::thread` only for parallel annealing restarts.
* HTTP connections are served from a bounded pool of worker threads with a request queue.
* The Blood process is single-threaded by construction: requests are serialised by the client
  mutex, so audit order is total.

## 6. System invariants

1. A VM is `active` on at most one host: `vm.host` is a single `Option<HostId>`; creating an
   active VM requires an existing reservation on that host.
2. Reserved resources are allocated once: the C arena rejects double free/release, and
   `free_units + allocated_units + reserved_units == total_units` is checked by
   `atlas_alloc_check_invariants` in debug paths and tests.
3. An interrupted migration never loses a VM: the VM stays active on the source host until the
   `COMMIT` record is durable; `CLEANUP` releases the source. Recovery replays WAL and either
   completes `COMMIT` or rolls back `RESERVE`.
4. A tenant cannot exceed its quota: quota is checked before reservation and re-checked by
   Blood during audit.
5. A rejected operation never changes confirmed state: all validation happens before the WAL
   record and before in-memory mutation; rollback releases partial reservations.
6. An idempotent operation never duplicates its effects: `Idempotency-Key` maps to
   `(request_hash, response)`; repeated keys return the stored response without executing.
7. `vm.count(active on host)` equals the number of VMs in the state; every VM id is unique.
8. Event log is append-only and monotonic in sequence number.

## 7. Failure handling

* **Allocation failure** — reservation is transactional: `atlas_alloc_txn_rollback` restores
  every partial block; the API answers 409 with `capacity_exhausted`.
* **WAL/record corruption** — every record has magic + length + CRC32; a torn record at the
  tail is truncated (and counted in `recovered.torn_records`), a CRC mismatch inside the file
  stops replay and reports the LSN. Replay is deterministic because records carry effects.
* **Crash during migration** — recovery reads the last snapshot, replays the WAL and resolves
  each transaction: `PREPARE`-only → abort; `RESERVE` → rollback target reservation;
  `TRANSFER` → finish transfer (commit); `CLEANUP` → finish cleanup. Exposed by
  `POST /cluster/recover` and by the restart path.
* **Blood process failure** — fails closed: audit/admission reports `policy_unavailable` and
  the mutation is refused when policy checks are required.
* **FFI misuse** — the C/C++ layers validate arguments (null, bounds, overflow) and return
  error codes; Rust wrappers convert to `Result`.
* **Integer overflow** — all capacity arithmetic is checked (`checked_sub`, saturating
  conversions); allocator validates `start <= total - granted` before any subtraction.

## 8. Modelling limits (explicit)

* NUMA is modelled as a static per-node capacity bound: a host with N nodes exposes N equal
  node shares (`cap/N`); a strict VM must fit one share. Per-node occupancy is not tracked.
* RAM granularity in the C allocator is a power-of-two number of units (1 GiB units in the
  simulator); a request is rounded up to the next power of two (buddy semantics).
* Fragmentation reported by the optimizer is the share of free capacity that cannot host a
  mean-sized VM; fragmentation reported by the C allocator is `1 - largest_free_block/free`.
* GC/VRAM/NET/STO are counters, not bitmaps; the C arena manages RAM pages and vCPU slots.
