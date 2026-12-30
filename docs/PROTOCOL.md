# Protocols and Formats

## 1. Blood policy IPC protocol `atlas-policy/1`

Transport: persistent child process `policy/target/atlas_policy`, one compact
JSON object per line on stdin/stdout (UTF-8, `\n` terminated). Rust spawns it
with piped stdio and keeps it alive for the Cluster lifetime; EOF on stdin ends
the daemon.

### Request envelope

```json
{"v":1,"op":"admit","state":{...},"vm":{...}}
```

- `v` must be `1`; otherwise reply `{"ok":false,"verdict":"error","reasons":["protocol.version"]}`.
- Unknown `op` → `protocol.unknown_op`; malformed JSON → `protocol.malformed`; missing/invalid state/vm/plan → `protocol.state` / `protocol.vm` / `protocol.plan`.
- Ops: `ping`, `version`, `validate`, `audit`, `validate_quota`, `admit`, `validate_migration`.

### State object

```json
{
  "hosts": [{"id":1,"threads":256,"ram_mb":2097152,"storage_gb":16384,
             "net_mbps":25000,"gpu_count":0,"vram_mb":0,"numa_nodes":2,
             "online":true,"failure_domain":0}],
  "vms": [{"id":10,"tenant":"t1","priority":1,"state":1,"host_id":1,
           "vcpu":4,"ram_mb":16384,"storage_gb":100,"net_mbps":1000,
           "gpu":0,"vram_mb":0,"overcommit":0,"numa_strict":false,
           "numa_node":-1,"affinity":[],"anti_affinity":[]}],
  "quotas": [{"tenant":"t1","max_vms":5,"max_vcpu":64,"max_ram_mb":524288,
              "max_storage_gb":20000,"max_gpu":4}],
  "reservations": [{"id":1,"vm_id":0,"host_id":1,"vcpu":2,"ram_mb":8192,
                    "storage_gb":0,"net_mbps":0,"gpu":0,"vram_mb":0,
                    "overcommit":0,"pending":true}],
  "reported": {"total_hosts":1,"total_vms":1,"active_hosts":1,
               "placed_vms":1,"pending_reservations":0,
               "total_used_cpu":4.0,"total_used_ram_mb":16384.0,
               "total_used_storage_gb":100.0}
}
```

- VM `state`: 0 pending, 1 running, 2 migrating, 3 stopped, 4 failed. Active = 1 or 2.
- `host_id` 0 = unplaced for Blood JSON (Rust API uses `null`/`Option`).
- `overcommit`: 0 none (cpu ×1000, ram ×3 scaling), 1 conservative (cpu ×800, ram ×3), 2 aggressive (cpu ×500, ram ×2).
- Accounting is exact integer scaling in Blood: `accounted_cpu_milli = vcpu * factor`, `accounted_ram_scaled = ram_mb * factor`; capacities are `threads*1000`, `ram_mb*3`. NUMA uses even-split model: node usage × `numa_nodes` ≤ host capacity.
- Missing `state`/malformed fields fail parsing (strict Cursor + full-object validation via `next_field`/`skip_value`).

### Admit request

`vm` object uses the same fields as a VM minus `state`/`host_id`:
`{"id":20,"tenant":"t1","priority":1,"vcpu":2,"ram_mb":4096,"storage_gb":100,"net_mbps":1000,"gpu":0,"vram_mb":0,"overcommit":0,"numa_strict":false,"numa_node":-1,"affinity":[],"anti_affinity":[]}`.

### Migration plan request

`{"plan":{"moves":[{"vm_id":10,"from_host_id":1,"to_host_id":2}]}}`.

### Reply

```json
{"v":1,"op":"validate","ok":true,"verdict":"valid","reasons":[],"checks":42,"mismatches":0}
```

- Verdicts: `ok`, `valid`/`invalid`, `consistent`/`inconsistent`, `allow`/`deny`, `error`.
- `reasons`: deduplicated violation/error codes, e.g. `host.capacity.exceeded`, `quota.exceeded.vms`, `affinity.violated`, `anti_affinity.violated`, `numa.node.exceeded`, `reservation.duplicate.vm`, `reservation.redundant`, `migration.capacity.exceeded`, `migration.anti_affinity.violated`, `reported.mismatch.total_vms`, protocol/error codes.
- `mismatches`: count of reported-summary mismatches from independent recomputation (used by `audit`).
- `checks`: number of invariant checks executed.

## 2. WAL format (`wal.log`)

Each record is binary, little-endian:

| Offset | Size | Field |
|---:|---:|---|
| 0 | 4 | magic `0x41544C57` |
| 4 | 1 | kind: 1 BEGIN, 2 PHASE, 3 COMMIT, 4 ABORT |
| 5 | 8 | tx_id |
| 13 | 8 | lsn (monotonic) |
| 21 | 4 | payload_len (max 64 MiB) |
| 25 | 4 | CRC32 (IEEE) over bytes 4..25 + payload |
| 29 | payload_len | JSON payload |

- Commit payload: tagged JSON command `{"cmd":"create_vm","vm":{...}}`, `add_host`, `remove_host`, `delete_vm`, `update_vm_host`, `set_quota`, `reserve`, `release_reservation`, `expire_reservation`, `record_idempotency`.
- Migration phase payload: `{"phase":"prepare|reserve|transfer|cleanup","vm_id":...,"tx_id":...,"...":...}`.
- Decoder stops at first invalid magic/CRC/oversized length (corrupted) or incomplete header/payload (truncated tail); `Wal::open` truncates the file to the last valid offset. On recovery, markers (`ABORT` or cleanup phase) are appended for incomplete/committed-without-cleanup migration transactions so repeated opens are stable.

## 3. Snapshot format (`snapshot.bin`)

Header 28 bytes little-endian: magic `0x4154534E`, version `u32=1`, lsn `u64`, payload_len `u64`, CRC32 `u32` over JSON payload. Payload = `SnapshotData` (hosts, vms, reservations, quotas, idempotency records, events, counters, next IDs, last_lsn). Written to temp file, fsynced, atomically renamed. Loading validates magic/version/length/CRC and fails closed on corruption. Recovery replays WAL commits with `lsn > snapshot_lsn` and rebuilds per-host C allocators deterministically by VM/reservation ID.

## 4. C ABIs

See `bindings/atlas_alloc.h` (ABI v1, 13 error codes, opaque allocator, allocation info/stats, contiguous/scattered/reserve/commit/release, txn begin/commit/rollback, find_free_run, validate) and `bindings/atlas_opt.h` (ABI v1, repr(C) host/vm/options/plan/metrics, `atlas_opt_solve`, `atlas_opt_default_options`, `atlas_opt_plan_free`, error names/codes). Both headers are included by Rust `build.rs` link step (`libatlas_alloc.a`, `libatlas_opt.a` + `stdc++`/`m`).
