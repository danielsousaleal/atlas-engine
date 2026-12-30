# ATLAS Engine

> [!WARNING]
> **Experimental · v0.1.0**
>
> Use isolated test clusters. A manual migration can separate two VMs when only the VM that stays behind declares their affinity. After a migration, run `POST /cluster/validate` and check the response for `affinity.violated`.

ATLAS is a high-performance virtualized-infrastructure management and optimization engine built in four languages with real, inseparable responsibilities:

- **Rust** (`core/`): cluster state, hosts/VMs, reservations and expiry, migration phases, idempotency, concurrency, WAL + snapshots + recovery, REST API, CLI, simulator and benchmarks.
- **C17** (`allocator/`, ABI in `bindings/atlas_alloc.h`): buddy page allocator with bitmaps, contiguous/scattered allocation, reservations, transactions/rollback, fragmentation and allocator validation.
- **C++23** (`optimizer/`, ABI in `bindings/atlas_opt.h`): multi-dimensional placement/rebalancing engine (FFD, BFD, weighted scoring, simulated annealing/local search, exact small-instance solver).
- **Blood** (`policy/`): independent policy engine and model checker (admission, quotas, affinity/anti-affinity, migration plan verification, state audit) served over a persistent line-delimited, versioned local IPC protocol.

## Environment

Installed and recorded in [`versions.txt`](versions.txt):

| Tool | Version |
|---|---|
| OS | Ubuntu 26.04.1 LTS (WSL2, Linux 6.18 x86_64) |
| CPU / RAM | 12 threads / 15 GiB |
| rustc / cargo | 1.97.1 / 1.97.1 (rustfmt, clippy present) |
| GCC / G++ | 15.2.0 (C17, C++23) |
| Clang | 21.1.8 |
| CMake / Ninja | 4.2.3 / 1.13.2 |
| Blood | 0.0.28 (`~/.blood/bin/blood`) |

`scripts/install_deps.sh` reproduces the toolchain installation steps.

## Single-command workflow

```sh
make build       # CMake/Ninja C+C++ libs, Blood daemon, Rust release binary
make test        # C tests, C++ tests, Blood tests (incl. model checking), Rust tests
make run         # HTTP API on http://127.0.0.1:9080 (data in ./data)
make benchmark   # real measurements for scenarios A-E + exact comparison
make sanitize    # ASan + UBSan on C/C++ tests, Blood tests under sanitizer run
make verify      # build + test + sanitize + real HTTP smoke test
```

Compilation is capped at 12 jobs (`JOBS := 12` in `Makefile`). Tests/benchmarks stay far below 16 GiB (scenario E measured peak RSS ≈ 361–478 MiB). APIs bind only to loopback; the default HTTP port is `127.0.0.1:9080` (never 8080).

## Layout

```
core/        Rust crate (lib + `atlas` CLI)
allocator/   C17 allocator + tests
optimizer/   C++23 optimizer + tests
policy/      Blood package: types, parser, validation, model checking, daemon, tests
bindings/    Stable C ABIs (`atlas_alloc.h`, `atlas_opt.h`)
api/         OpenAPI 3 specification for the REST API
simulator/   Synthetic infrastructure scenario documentation
benchmarks/  Runner notes and generated `results/benchmarks.{json,csv}`
tests/       Real HTTP smoke test (`api_smoke.py`) and acceptance references
scripts/     Environment setup, API smoke launcher, version recorder
docs/        Protocol and testing documentation
```

## CLI (`atlas`)

```
atlas serve [--data-dir DIR] [--addr 127.0.0.1:9080] [--no-policy] [--policy-bin PATH]
atlas recover --data-dir DIR
atlas query --data-dir DIR --what hosts|vms|metrics|events|validate|reservations|quotas|recovery
atlas validate --data-dir DIR [--policy]
atlas scenario-crash --data-dir DIR --phase prepare|reserve|transfer|commit|cleanup
atlas policy-ping [--policy-bin PATH]
atlas bench-run --scenario A|B|C|D|E|EXACT --mode placement|consolidate --strategy ffd|bfd|weighted|sa|exact --seed N --repeats N
atlas benchmark [--out DIR] [--seed N] [--repeats-a-c N] [--repeats-d-e N]
```

## REST API

Base: `http://127.0.0.1:9080` (see `api/openapi.yaml`).

| Method | Path | Purpose |
|---|---|---|
| GET | `/health` | Liveness/version/policy status |
| GET | `/metrics` | Latency p50/p95/p99, ops/s, VMs, fragmentation, utilization, reservations, migrations, rejections, failures, recoveries |
| GET | `/hosts` | List hosts |
| POST | `/hosts` | Register host |
| GET | `/hosts/{id}` | Get host |
| DELETE | `/hosts/{id}` | Remove idle host |
| GET | `/vms` | List VMs |
| POST | `/vms` | Create/place VM (supports `X-Idempotency-Key`) |
| GET | `/vms/{id}` | Get VM |
| DELETE | `/vms/{id}` | Destroy VM (idempotent) |
| POST | `/vms/{id}/migrate` | Simulated migration through PREPARE/RESERVE/TRANSFER/COMMIT/CLEANUP, optional fault injection |
| POST | `/cluster/optimize` | C++ optimizer plan + metrics + Blood plan validation (`apply` optional) |
| POST | `/cluster/validate` | Blood independent validation/audit |
| POST | `/cluster/audit` | Blood consistency audit against reported counters |
| POST | `/cluster/snapshot` | Atomic checksummed snapshot |
| GET | `/events` | Event stream (`limit`, `after_id`) |
| POST/GET | `/quotas` | Tenant quota management |
| POST/GET | `/reservations` | Temporary reservations |
| DELETE | `/reservations/{id}` | Release reservation |

Example:

```sh
make run &
curl -s http://127.0.0.1:9080/health
curl -s -X POST http://127.0.0.1:9080/hosts -H 'Content-Type: application/json' \
  -d '{"threads":32,"ram_mb":131072,"storage_gb":4000,"net_mbps":25000}'
curl -s -X POST http://127.0.0.1:9080/vms -H 'Content-Type: application/json' \
  -d '{"tenant":"acme","vcpu":4,"ram_mb":16384}'
curl -s -X POST http://127.0.0.1:9080/cluster/validate
```

## Documentation

- [`ARCHITECTURE.md`](ARCHITECTURE.md): components, data flow, cross-language contracts, memory ownership, concurrency, invariants, failure handling.
- [`BENCHMARKS.md`](BENCHMARKS.md): real measured results (scenarios A-E, consolidation, exact gaps, parallel speedup).
- [`SECURITY.md`](SECURITY.md): safety/validation model, sanitizer results, limitations.
- [`STATUS.md`](STATUS.md): completed work, issues found/fixed, pending items, next steps.
- [`docs/TESTING.md`](docs/TESTING.md): test inventory and acceptance coverage.
- [`docs/PROTOCOL.md`](docs/PROTOCOL.md): Blood IPC wire protocol and WAL/snapshot formats.
