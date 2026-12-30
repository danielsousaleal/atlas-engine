# ATLAS Architecture

## 1. Components and responsibilities

| Component | Language | Responsibility | Location |
|---|---|---|---|
| Core state machine | Rust | Cluster state, hosts, VMs, reservations, expiry, migration protocol, idempotency, events, metrics, quotas, WAL/snapshot/recovery, CLI | `core/src/cluster.rs`, `types.rs`, `wal.rs` |
| Page allocator | C17 | Buddy bitmap page allocator: contiguous/scattered allocation, reservations, transactions/rollback, fragmentation, validation, stable C ABI | `allocator/atlas_alloc.c`, `bindings/atlas_alloc.h` |
| Optimizer | C++23 | Multi-resource placement/consolidation: FFD, BFD, weighted scoring, SA multi-neighborhood search, exact branch-and-bound for small instances; C ABI | `optimizer/atlas_opt.cpp`, `bindings/atlas_opt.h` |
| Policy/model checker | Blood | Admission, quotas, affinity/anti-affinity, NUMA, migration plan verification, independent state audit, model checking (`verify.Model`) | `policy/*.blood` |
| FFI wrappers | Rust | Safe encapsulation of C/C++ pointers, error mapping, deterministic solver options | `core/src/allocator.rs`, `optimizer.rs`, `policy.rs` |
| HTTP API / CLI | Rust | REST at `127.0.0.1:9080`, latency/ops metrics, real socket server, CLI | `core/src/api.rs`, `main.rs` |
| Simulator/benchmarks | Rust | Deterministic synthetic infra generator, real time/RSS measurement, exact comparison, child-process orchestration | `core/src/simulator.rs`, `benchmark.rs` |
| Scheduler | Rust | Worker pool for expiry/snapshot jobs; timer thread only holds `Weak<ClusterInner>` | `core/src/scheduler.rs`, `cluster.rs` |

## 2. Data flow

### 2.1 Admission / VM creation

1. HTTP `POST /vms` (or `Cluster::create_vm`) validates JSON/fields, normalizes min/max resources, enforces overflow limits.
2. Core takes the cluster state mutex, checks `X-Idempotency-Key` (hash + stored response) or duplicate VM ID (same spec → idempotent replay, different spec → 409).
3. Local checks: affinity peer existence/co-location, anti-affinity, tenant quota, per-host accounting, NUMA strict placement; host chosen by deterministic compact-fit score over online hosts (or requested/affinity host).
4. C allocator (`atlas_alloc`) allocates simulated memory pages on the chosen host (`alloc_contiguous`, fallback `alloc_scattered`).
5. If policy daemon is enabled, Rust serializes the audited state (`build_policy_state`) and sends Blood `admit`. Blood independently recomputes usage, quota, capacity, affinity/anti/NUMA and returns allow/deny with reason codes.
6. WAL `BEGIN` + `COMMIT(CreateVm)` are written (fsync when `wal_sync`). Only after durable commit is state mutated and events/counters updated. Any failure releases the allocated pages and leaves state untouched.

### 2.2 Migration (simulated, five explicit phases)

`PREPARE → RESERVE → TRANSFER → COMMIT → CLEANUP` executed while holding the state lock:

- **PREPARE**: validate target (online, capacity, anti/affinity, NUMA), log WAL `PHASE prepare` + event.
- **RESERVE**: allocate target pages via C `atlas_alloc_reserve_contiguous` (fallback scattered), create a `Reservation(kind=Migration)`, set VM `Migrating`, write WAL `PHASE reserve`.
- **TRANSFER**: simulated copy step, WAL `PHASE transfer`.
- **COMMIT**: WAL `COMMIT(UpdateVmHost)` durable write, then in-memory switch: release source pages, convert target reserved allocation with C `atlas_alloc_commit_reserved` (when reserved), set VM host/state, consume reservation, history + event.
- **CLEANUP**: WAL `PHASE cleanup`, final history marker.
- Fault injection (`inject_fault` or `--crash-phase` subprocess) at each phase:
  - before COMMIT: in-process faults release target pages, remove reservation, restore VM to source and write WAL `ABORT` (process crash leaves incomplete tx detected on recovery).
  - at COMMIT/cleanup: commit record is durable; crash or cleanup fault leaves tx committed without cleanup phase; recovery rolls it forward.
- Repeating a migration to the current host is an idempotent no-op.

### 2.3 Optimizer plan and Blood verification

`POST /cluster/optimize` snapshots hosts/VMs under the state lock, builds C ABI arrays (host capacities, VM max demands, overcommit, affinity/anti indices, current host index, NUMA) and calls `atlas_opt_solve`. The returned plan is checked against migration feasibility by Blood `validate_migration` (when policy is enabled) before optional best-effort application through the normal migration protocol.

### 2.4 Recovery

Startup (`Cluster::open`) loads `snapshot.bin` if present (magic/version/length/CRC32 check), opens `wal.log` (scans records, CRC32 per record; truncates incomplete/corrupted suffix to last valid prefix), replays committed commands with `lsn > snapshot_lsn`, detects incomplete/cleanup-missing migration transactions, emits recovery events and increments counters, then rebuilds every host's C page allocator and re-allocates pages for active VMs and pending reservations deterministically by ID.

## 3. Cross-language contracts

### 3.1 Rust ↔ C allocator (`bindings/atlas_alloc.h`, ABI v1)

- Stable `extern "C"` functions; opaque `atlas_allocator*`; `uint32_t` error codes (`ok`, `null`, `invalid`, `overflow`, `double_free`, `full`, `too_large`, ...).
- **Buddy choice**: allocation/free O(log N) on power-of-two blocks with bitmap per order (total bitmap bits < 2×pages), natural coalescing, bounded fragmentation; contiguous allocation rounds internally to the next power of two and records internal waste; scattered allocation takes only individual free pages by splitting along the buddy path (interoperates safely with contiguous blocks).
- Supports `pages <= 2^22`; creation rounds capacity up to power of two but usable pages are bounded (no allocation crosses `usable`). Overflow checks on page counts and arithmetic before mutation.
- IDs monotonic; freeing an id below `next_id` that is no longer active returns `double_free`. `validate` recomputes occupancy from bitmaps + allocation table and checks overlaps, canonical buddy bits, bounds and used/free sums.
- Reservations: `reserve_contiguous` marks `kind=RESERVED`, `commit_reserved` converts to normal, `release` frees either. Transactions: one active txn; all allocations tagged; rollback frees recorded allocations; commit keeps them.
- **Ownership**: Rust `PageAllocator` owns `NonNull<AtlasAllocator>` and calls `atlas_alloc_destroy` in `Drop`; C owns bitmaps/entries/scatter buffers; no C pointer outlives its allocator; all `unsafe` calls are hidden inside the wrapper. `PageAllocator` is `Send` and used under the cluster state lock.

### 3.2 Rust ↔ C++ optimizer (`bindings/atlas_opt.h`, ABI v1)

- All input/output structs are `#[repr(C)]` (verified by Rust tests through real FFI calls): `atlas_opt_host_t`, `atlas_opt_vm_t`, `atlas_opt_options_t`, `atlas_opt_plan_t`, `atlas_opt_metrics_t`.
- Affinity/anti pointers are borrowed `const uint32_t*` into caller-owned slices valid for the duration of the call; `current_host` is an input host-array index or `-1`.
- Output `plan.assignment` is allocated with `malloc` by C++ and returned; Rust copies into a `Vec` and calls `atlas_opt_plan_free`; no C++-owned memory escapes.
- Every `extern "C"` entry catches `Error`, `std::bad_alloc` and `...`; it never lets a C++ exception cross the boundary. Errors return numeric codes plus a NUL-terminated message buffer.
- Resource accounting inside optimizer: demand = `vcpu_max / cpu_ratio` (1, 1.25, 2.0) and `ram_max_mb / ram_ratio` (1, 1, 1.5), other dimensions raw; capacities in matching units. Host index is a cache-friendly segment tree storing max remaining capacity per resource plus min linearized free score; FFD/BFD/weighted queries prune by node maxima and score lower bounds. SA uses SoA arrays, incremental O(1) objective updates, per-host group lists and the same tree for target selection.
- Exact solver is limited to `exact_max_vms=12` affinity groups, `exact_max_hosts=6`, `exact_node_limit=1,000,000` search nodes; returns `unsupported` beyond limits; `exact_proven=1` only when the search completed within the limit.
- Parallelism: SA multi-start chains (up to 4) execute on `std::thread` workers, capped at `min(hw, 12)` and `opts.threads`; each chain has an independent state and deterministic seed; results are merged by lowest objective then lowest chain index, so output is independent of scheduling.

### 3.3 Rust ↔ Blood policy (`atlas-policy/1`)

- Blood daemon (`policy/target/atlas_policy`) is spawned once per `Cluster` and kept as a persistent child process communicating over stdin/stdout JSON lines (UTF-8, one compact JSON object per line).
- Requests always include `{"v":1,"op":...}`. Ops: `ping`, `version`, `validate`, `audit`, `validate_quota`, `admit`, `validate_migration`.
- `state` contains hosts (capacities, online, NUMA count), VMs (tenant, state 0..4, host_id 0=unplaced, raw max resources, overcommit 0..2, affinity/anti, NUMA), quotas, pending reservations, and a `reported` summary (counts + used CPU/ram/storage) used for independent audit.
- Blood recomputes effective demand with exact integer scaling (`cpu_milli` factors 1000/800/500; `ram_scaled` ×3 or ×2) matching the Rust/C++ double accounting, checks every invariant, and compares `reported` values with tolerance (0.01 CPU, 1.0 MiB).
- Response: `{"v":1,"op":...,"ok":bool,"verdict":...,"reasons":[codes],"checks":n,"mismatches":n}`. Malformed/non-versioned lines return `protocol.malformed` / `protocol.version`.
- **Ownership**: Blood owns its heap; Rust serializes state to an owned JSON string and reads one response line; no shared memory, no FFI lifetime coupling. Daemon lives until `ChildStdin` closes (EOF) and exits cleanly; Rust `Drop` waits for it.

## 4. Memory ownership summary

| Resource | Owner | Lifetime |
|---|---|---|
| Cluster maps/events/counters | Rust (`Mutex<State>`) | Cluster lifetime; persisted by snapshot/WAL |
| Per-host page allocator | Rust wrapper owning C pointer | Created on host add, rebuilt on recovery, destroyed on host remove/drop |
| Pages/bitmaps/allocation table | C allocator | Freed by `atlas_alloc_destroy` or per-id release |
| Optimizer input arrays | Rust (borrowed by C++ call) | Call duration |
| Optimizer plan assignment | C++ malloc | Freed by Rust via `atlas_opt_plan_free` |
| Policy state JSON / reply | Rust strings | Per request |
| Blood daemon state/models | Blood process | Persistent process lifetime |
| HTTP body buffers | Rust per connection | Connection thread |

## 5. Concurrency strategy

- Single `Mutex<State>` serializes all mutating operations and snapshots, guaranteeing atomic validation + reservation + WAL commit; lock order is **state → wal → policy** everywhere.
- HTTP server: accept loop on a loopback socket with a thread per connection (timeouts 5 s, body cap 4 MiB); workers call `api::dispatch`.
- Reservations expiry: `TaskScheduler` (2 workers, bounded queue) receives expiry jobs submitted by a timer thread holding only `Weak<ClusterInner>` (no strong cycle). Tick default 20–25 ms; expiry uses the same state/WAL path and releases C pages.
- Optional periodic snapshots submit snapshot jobs to the same scheduler.
- Concurrent allocation contention is resolved by the state mutex: in the 8-thread test competing for the last CPU/RAM, exactly one create succeeds and seven are rejected with state unchanged.
- C++ SA uses cache-friendly SoA arrays and multi-start parallelism (measured 3.06× speedup at 4 threads on scenario C with identical objective); thread count never exceeds 12.
- Blood daemon is single-process sequential request/response; Rust serializes access through a `Mutex<Option<PolicyClient>>`.

## 6. System invariants

1. Unique IDs for hosts, VMs, reservations, event ids and transaction ids; IDs are never reused after deletion (monotonic next counters persisted/replayed).
2. A VM is active (`running`/`migrating`) on at most one host; unplaced VMs have `host_id = 0`/None; deleted VMs disappear atomically.
3. Host capacity: sum of accounted demands of active VMs + pending reservations ≤ host capacity on CPU/RAM/storage/network/GPU/VRAM, with exact integer scaling.
4. NUMA strict: per-node accounted CPU/RAM ≤ `host_capacity / numa_nodes` using the documented even-split model.
5. Quotas: per-tenant live VM count / vCPU / RAM / storage / GPU ≤ configured limits (pending/running/migrating count; stopped/failed excluded).
6. Affinity: active VM's listed affinity peers are active on the same host. Anti-affinity: no two active VMs with an anti relationship share a host (symmetric check).
7. Reservations: pending reservation references online host, has positive resources, at most one pending reservation per non-zero `vm_id`, is not redundant with an active VM on the same host, and counts against host capacity.
8. Allocator: buddy bitmaps canonical (no parent with free children), free/used pages disjoint, used pages = block pages (contig) + page counts (scatter), double-free rejected, no allocation beyond usable.
9. WAL: records are CRC32-protected; committed state changes are applied only after durable `COMMIT`; incomplete transactions ignored on replay; migration without commit rolls back on recovery; commit without cleanup rolls forward.
10. Idempotency: repeated VM create with same key/id+spec or repeated delete returns stored/existing outcome without duplicating effects; same key with different payload conflicts without state change.
11. Rejected operations never mutate confirmed state (validation occurs before WAL commit/allocation release).
12. Migration protocol: all five phase/commit records ordered; a VM is never simultaneously on source and target and never lost; interrupted migrations recover to source (before commit) or target (after commit).
13. Independent audit: Blood recomputation must match Rust-reported summary counters/used resources (mismatches fail audit).

## 7. Failure handling

- **Errors**: typed `ClusterError` variants map to HTTP statuses (400 invalid, 404 missing, 409 conflict/capacity/quota/policy denied, 500 fault/internal). Failed add-host/create paths free transient allocations and do not advance ID counters.
- **FFI boundaries**: C functions return codes and validate null/limits/overflow; C++ catches all exceptions; Rust wrappers convert codes/messages into `AllocError`/`OptError` and never expose raw pointers.
- **Persistence**: WAL fsync on commits/phases; snapshot written atomically (temp + fsync + rename) with CRC32; recovery truncates invalid suffix and logs recovery events (`recovery.*`) and counters (`recoveries`, `failures`). A corrupt snapshot fails open with `Corruption` rather than silently discarding state.
- **Allocator partial failures**: contiguous failure falls back to scattered; if scattered fails, no pages remain allocated; C transactions roll back allocations on failure; Rust migration rollback releases reserved pages.
- **Policy failures**: daemon errors become `Policy` failures (no state change); if policy is disabled, local Rust validation provides fallback verdicts labeled `local_validate`.
- **Resource limits**: request body ≤4 MiB, events ring 5000, WAL payload ≤64 MiB, allocator pages ≤2^22, resource limits per VM/host/reservation prevent integer overflow in accounting and page math.

## 8. Optimization model and objective

Placement respects all hard constraints (online hosts, capacity, GPU/VRAM, affinity grouping via union-find, anti-affinity adjacency symmetric checks, strict NUMA per-node capacity, overcommit accounting). Objective minimized:

```
objective = w_hosts * active_hosts
          + w_waste * Σ_active_hosts Σ_r w_res[r] * free_fraction_r(host)
          + w_power * Σ_active_hosts (idle_w + (peak_w - idle_w) * max_utilization(host)) / 1000
          + w_frag  * weighted Simpson dispersion of utilization across active hosts
          + w_migration * Σ_moved_vm (1 + storage_gb/100)
          + w_reject * rejected_vms
```

Defaults: `w_hosts=10, w_waste=2, w_power=0.5, w_migration=0.2, w_reject=1000, w_frag=1`, resource weights `{0.25,0.25,0.10,0.10,0.15,0.15}`. Exclusion of wasted capacity encourages consolidation; migration weight prevents needless moves; reject weight forbids dropping VMs unless impossible.

Strategies: FFD (descending normalized volume, first fitting host in descending-capacity order via segment tree), BFD (tightest linear leftover), Weighted (capacity-reference-weighted leftover + idle-power penalty), SA/local search (move, consolidation move, random move, swap, host evacuation neighborhoods; geometric cooling; multi-restart deterministic), Exact (DFS branch-and-bound with symmetry breaking for identical empty hosts, lower bound from active hosts/energy/migrations/rejections, node limit).

## 9. Explicit model-checking bounds (Blood `verify`)

- **Migration model** (`MigModel`): reduced system with 2 hosts of capacity 2 CPU units, 2 VMs (1 unit each), 5 migration phases, reservations and VM location bitmasks; actions = create(idempotent allowed), delete, prepare/reserve/transfer/commit/cleanup/abort/interrupt. Invariants: `vm.double_active`, `vm.lost`, `deleted.artifact`, reservation/target phase consistency, `reservation.double_allocated`, `host.resource.overbooked`. Exhaustive BFS bound: `max_states = 500,000`, `deadlock=false`, configured in `policy/model_tests.blood`. Correct model is proven; four mutants (`DoubleActiveCommit`, `LoseVmOnAbort`, `LeakReservationAfterCommit`, `LoseVmOnRecover`) are detected as `Violated` with pinned failure ids in isolated tests.
- **Admission/quota/idempotency model** (`AdmModel`): 1 VM slot with tenant quota 1, actions Create/RetryCreate/Delete; invariants: `count <= 1` (no duplicate quota/idempotent effects) and `rejected_touched == false` (rejected op cannot change state). Same 500,000-state bound; correct model proven; mutants `DuplicateIdempotent` and `AllowOverQuota` detected.
- These are finite abstractions: they certify the modeled protocol logic under the stated capacities/bounds, not unbounded real cluster behavior; runtime invariants are additionally checked over full states by Blood `validate`/`audit`.
- Exact optimizer bounds: ≤12 affinity groups, ≤6 hosts, ≤1,000,000 states; outside these limits the exact strategy returns `unsupported`.

## 10. Limitations

- Infrastructure and infrastructure power are synthetic; API is HTTP only on loopback (no TLS/auth) for local development.
- Page allocator rounds contiguous requests to power-of-two buddy blocks (internal waste tracked); RAM pages are 64 MiB by default and rounding means small VMs consume one page minimum.
- Blood is pre-alpha 0.0.28; syntax/features documented against this installed version only.
- Simulator benchmarks model VMs without affinity/anti constraints except the EXACT micro-instance; constraint behavior is covered by C++/Rust/Blood unit tests and the differential acceptance test.
