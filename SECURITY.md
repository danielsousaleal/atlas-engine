# ATLAS Security Notes

ATLAS is a local development/simulation engine. This document records the safety
controls implemented in the repository, the sanitizer results, and explicit
limitations.

## Operational constraints respected

- HTTP API binds **only** to loopback (`HttpServer::start` rejects any non-loopback address; tested). Default is `127.0.0.1:9080`; port 8080 is never used.
- No external database: WAL, snapshots, reservations and recovery are implemented in-repo (Rust + files).
- No external publishing, no SSH/firewall/network changes, no GPU/ROCm changes, no llama.cpp interaction.
- Compilation capped at 12 parallel jobs (`JOBS := 12`); tests/benchmarks use synthetic data only and stay under 16 GiB (scenario E measured peak RSS ≤ 478 MiB in the benchmark child).
- All project writes are under `/root/atlas-engine` or test temp directories.

## Cross-language memory safety

- **Rust ↔ C allocator**: the raw `atlas_allocator*` lives only inside `PageAllocator` (private `NonNull`, `Drop` destroys). Null checks, error codes, width conversions and overflow checks occur in C before arithmetic (page limits 2^22, page-count overflow guards). Double free is rejected using monotonic IDs; bounds/usable-page limits are enforced. All `unsafe` FFI calls are confined to `core/src/allocator.rs`.
- **Rust ↔ C++ optimizer**: all `extern "C"` functions are wrapped in `try { ... } catch (Error) / catch (bad_alloc) / catch (...)`; no C++ exception can cross FFI. Input validation rejects null pointers, out-of-range affinity/anti indices, self anti-affinity, invalid overcommit, bad current host, negative/NaN weights, and oversized inputs (max hosts/VMs 2,000,000). Output plan memory is explicitly freed via `atlas_opt_plan_free`; Rust copies and frees. `AtlasOptHost`/`AtlasOptVm`/options/metrics layouts are `#[repr(C)]` and validated through real FFI tests.
- **Rust ↔ Blood**: no shared memory or raw pointers; persistent child process communicates via line-delimited JSON on inherited pipes. Rust constructs owned JSON, validates protocol version, and drops/closes stdin on shutdown (`Drop` waits for the daemon). Blood uses ownership-checked strings/Vecs; malformed input is rejected with `protocol.malformed` / `protocol.state` / `protocol.plan`. Daemon stderr is discarded and the process is spawned directly without a shell.

## Input validation and resource limits

- HTTP: body size ≤ 4 MiB, header/body read timeouts 5 s, body must be a JSON object; resource fields bounded (`vcpu_max ≤ 1e6`, RAM/storage/network/VRAM ≤ 2^40, GPU ≤ 1e6) preventing integer overflow in accounting/scaled page math; host limits checked before calling C allocator; reservation/VM/host IDs parsed strictly.
- Router uses fixed path patterns and typed ID parsing; no filesystem path is derived from request input (snapshot path is fixed inside data dir).
- Event ring capped at 5,000; WAL payload length capped at 64 MiB; allocator capacity ≤ 4,194,304 pages; histogram ring capped at 50,000 samples; scheduler queue bounded (128).
- Idempotency: `X-Idempotency-Key` hash binds key to request payload; reusing a key with different payload is rejected without effects; repeated create/delete/migrate are idempotent.

## Persistence integrity

- WAL records contain magic, kind, tx id, LSN, payload length, CRC32 and payload. CRC is verified before applying; truncated or corrupted suffixes are detected and truncated to the last valid prefix; an oversized payload length is rejected as corruption.
- Snapshots: magic, version, LSN, payload length, CRC32, JSON payload; written via temp file + fsync + rename; corrupted/truncated snapshots fail closed (`Corruption` error) instead of silently loading partial state.
- Commits and migration phase records are fsynced by default (`wal_sync=true`). Recovery rebuilds C allocators deterministically, detects incomplete/cleanup-missing migrations, emits events/counters, and appends recovery markers so subsequent reopens do not repeatedly replay the same incomplete transaction.

## Verification and sanitizers

- `make sanitize` builds C/C++ with `-fsanitize=address,undefined -fno-omit-frame-pointer` and runs `ASAN_OPTIONS=detect_leaks=1:halt_on_error=1` / `UBSAN_OPTIONS=halt_on_error=1`: **atlas_alloc_tests 150 checks / 0 failures**, **atlas_opt_tests 120 checks / 0 failures**, plus Blood tests (37 pass).
- `make verify` runs build + full tests + sanitizer + a real loopback HTTP smoke suite (22 requests covering CRUD, idempotency, migration fault, optimize, Blood validation, snapshot, events, reservations, quotas, metrics).
- Acceptance tests include FFI boundary invalid inputs, integer overflow, concurrent last-resource contention, duplicate free, WAL corruption/truncation, abrupt process kill (`SIGKILL`) recovery, crash injection at all five migration phases, quota/anti-affinity violations, idempotent repeats, and cross-language differential checks.

## Known limitations / security notes

- API is plain HTTP on loopback without authentication/authorization or TLS; it must not be exposed to untrusted networks. Binding to non-loopback is refused in code.
- Policy daemon binary path is resolved from env/cwd; treat local filesystem permissions as part of the trust boundary. Policy daemon is not restarted automatically if it exits unexpectedly (requests report `policy_error`).
- Blood is pre-alpha 0.0.28; model checking certifies reduced bounded abstractions (documented limits in `ARCHITECTURE.md`), not unbounded production behavior.
- WAL/corruption detection truncates at the first invalid record; valid records after a corrupted middle record are not reconstructed (documented behavior, tested).
- In-process fault injection is test-only via request parameter `inject_fault`/CLI flag; the API is intended for local development.
- No secrets are read or written; no personal files or credentials are accessed.
