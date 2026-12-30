# ATLAS Benchmarks

All numbers below are **real measurements** collected on this machine by
`make benchmark` (`atlas benchmark --seed 1 --repeats-a-c 3 --repeats-d-e 2`),
stored in [`benchmarks/results/benchmarks.json`](benchmarks/results/benchmarks.json)
and [`benchmarks/results/benchmarks.csv`](benchmarks/results/benchmarks.csv).
Nothing is extrapolated.

## Environment and methodology

- Host: Ubuntu 26.04 (WSL2), 12 threads, 15 GiB RAM, release builds (`-O2` C/C++, Rust release, Blood native).
- Every (scenario, mode, strategy) row is measured in a **fresh child process** (`atlas bench-run`), so `peak_rss_mb` is the process high-water mark (`VmHWM` in `/proc/self/status`) including deterministic generation and solver allocations; `peak_rss_delta_mb` estimates solver incremental peak over post-generation RSS.
- Generation is deterministic (`SplitMix64`, seed 1): 40% standard hosts (256 threads, 2 TiB RAM, 16 TiB storage, 25 Gbps), 20% compute hosts (512 threads, 4 TiB, 32 TiB, 50 Gbps), 40% GPU hosts (256 threads, 2 TiB, 16 TiB, 50 Gbps, 8 GPUs / 512 GiB VRAM, 2 NUMA nodes). VMs: 1/2/4 vCPU mixture (55/30/15%), 2–6 GiB per vCPU, storage 20–219 GiB, network 20–499 Mbps, overcommit 60% none / 25% conservative / 15% aggressive, 2% GPU VMs (4–32 GiB VRAM).
- `placement`: VMs unplaced (`current_host = -1`), strategies build placements from scratch.
- `consolidate`: baseline is a deterministic **spread** placement (checks capacity/GPU/NUMA and rotates over hosts), then strategies run with migrations counted relative to that baseline. This exercises consolidation and migration-cost avoidance.
- Scenarios: A = 10 hosts / 100 VMs, B = 100 / 5 000, C = 1 000 / 50 000, D = 5 000 / 250 000, E = 10 000 / 1 000 000.
- Repeats: 3 for A–C, 2 for D–E (solver seed varied per repeat for SA; FFD/BFD/weighted deterministic), 1 for EXACT.
- No exponential algorithm is executed on large instances; EXACT only runs on the small bounded instance (4 hosts, 10 VMs, ≤ 12 groups / 6 hosts / 1 000 000 nodes limits).

## Placement results (mean over repeats)

| Scenario | Strategy | Hosts | VMs | Avg ms | Min ms | Max ms | Peak RSS MiB | Active hosts | Placed | Rejected | Migrations | Objective |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| A | FFD | 10 | 100 | 0.02 | 0.02 | 0.04 | 5.1 | 1.0 | 100 | 0 | 0 | 12.0186 |
| A | BFD | 10 | 100 | 0.02 | 0.02 | 0.04 | 4.9 | 2.0 | 100 | 0 | 0 | 23.3791 |
| A | Weighted | 10 | 100 | 0.02 | 0.01 | 0.04 | 5.0 | 2.0 | 100 | 0 | 0 | 23.3737 |
| A | SA | 10 | 100 | 5.20 | 4.96 | 5.32 | 5.4 | 1.0 | 100 | 0 | 0 | 12.0186 |
| B | FFD | 100 | 5 000 | 1.30 | 1.05 | 1.60 | 6.7 | 38.0 | 5 000 | 0 | 0 | 423.2697 |
| B | BFD | 100 | 5 000 | 2.40 | 1.91 | 3.16 | 6.8 | 48.0 | 5 000 | 0 | 0 | 521.7131 |
| B | Weighted | 100 | 5 000 | 2.84 | 2.59 | 2.99 | 6.7 | 51.0 | 5 000 | 0 | 0 | 556.1100 |
| B | SA | 100 | 5 000 | 14.42 | 12.41 | 16.04 | 8.3 | 38.0 | 5 000 | 0 | 0 | 422.1889 |
| C | FFD | 1 000 | 50 000 | 23.75 | 21.21 | 28.16 | 23.0 | 383.0 | 50 000 | 0 | 0 | 4273.1011 |
| C | BFD | 1 000 | 50 000 | 57.20 | 51.60 | 60.44 | 23.0 | 484.0 | 50 000 | 0 | 0 | 5252.9426 |
| C | Weighted | 1 000 | 50 000 | 105.00 | 98.13 | 117.25 | 23.3 | 523.0 | 50 000 | 0 | 0 | 5699.6758 |
| C | SA | 1 000 | 50 000 | 126.52 | 122.09 | 129.19 | 31.7 | 383.0 | 50 000 | 0 | 0 | 4271.3472 |
| D | FFD | 5 000 | 250 000 | 186.73 | 185.13 | 188.33 | 95.3 | 1913.0 | 250 000 | 0 | 0 | 21338.8955 |
| D | BFD | 5 000 | 250 000 | 916.53 | 910.30 | 922.77 | 95.3 | 2399.0 | 250 000 | 0 | 0 | 26017.2803 |
| D | Weighted | 5 000 | 250 000 | 2828.71 | 2577.75 | 3079.66 | 95.4 | 2681.0 | 250 000 | 0 | 0 | 29249.5967 |
| D | SA | 5 000 | 250 000 | 3003.95 | 2923.18 | 3084.73 | 136.2 | 1913.0 | 250 000 | 0 | 0 | 21338.7768 |
| E | FFD | 10 000 | 1 000 000 | 2523.36 | 2400.54 | 2646.18 | 361.6 | 6678.0 | 1 000 000 | 0 | 0 | 72787.3907 |
| E | BFD | 10 000 | 1 000 000 | 13927.78 | 13144.65 | 14710.91 | 362.1 | 8602.0 | 1 000 000 | 0 | 0 | 94147.5742 |
| E | Weighted | 10 000 | 1 000 000 | 35734.34 | 35321.41 | 36147.28 | 362.3 | 7819.0 | 1 000 000 | 0 | 0 | 84576.3485 |
| E | SA | 10 000 | 1 000 000 | 7724.09 | 7289.62 | 8158.55 | 478.1 | 6678.0 | 1 000 000 | 0 | 0 | 72680.6832 |

All placement runs placed every VM of the synthetic scenarios (rejection rate 0.00%; the generator sizes total capacity above demand). FFD achieves the lowest active host counts and objective; BFD/weighted trade tighter host fit for more active hosts in this objective; SA matches FFD's host consolidation and slightly improves objective on B/E while respecting the migration cost term.

## Consolidation results (spread baseline)

| Scenario | Strategy | Avg ms | Peak RSS MiB | Active hosts | Migrations | Objective |
|---|---|---:|---:|---:|---:|---:|
| A | FFD | 0.02 | 5.0 | 1.0 | 89.0 | 50.4786 |
| A | BFD | 0.02 | 5.0 | 2.0 | 90.0 | 62.2491 |
| A | Weighted | 0.02 | 5.0 | 2.0 | 89.0 | 61.2257 |
| A | SA | 6.68 | 5.5 | 2.0 | 79.7 | 57.2131 |
| B | FFD | 1.17 | 6.8 | 38.0 | 4 954.0 | 2582.6617 |
| B | BFD | 2.30 | 6.8 | 48.0 | 4 949.0 | 2678.8671 |
| B | Weighted | 2.53 | 6.9 | 51.0 | 4 937.0 | 2707.1520 |
| B | SA | 66.52 | 8.1 | 100.0 | 0.0 | 1135.1154 |
| C | FFD | 18.23 | 23.0 | 383.0 | 49 944.0 | 26194.5291 |
| C | BFD | 47.84 | 22.9 | 484.0 | 49 946.0 | 27175.7446 |
| C | Weighted | 103.76 | 23.1 | 523.0 | 49 937.0 | 27617.4898 |
| C | SA | 1126.72 | 31.3 | 1000.0 | 0.0 | 11347.3624 |

Interpretation: on A the sparse baseline (10 VMs/host) offers profitable consolidation; SA consolidates from 10 to 2 active hosts with 79.7 migrations and objective 57.2 (better than starting baseline and close to FFD's 50.5). On B/C each host holds ~50 VMs of the baseline; moving a whole host's VMs costs more migration units than the host/waste/power savings, so SA (starting from current placement with migration penalty) performs **zero** unnecessary migrations and keeps the baseline objective 1135.1 / 11347.4, while from-scratch FFD/BFD/weighted migrate ~99% of VMs and pay much larger objectives. This demonstrates both consolidation detection and unnecessary-migration avoidance.

## Exact vs heuristics (EXACT instance: 4 hosts, 10 VMs, constraints incl. GPU/NUMA/affinity/anti)

| Strategy | Avg ms | Active hosts | Migrations | Objective | Gap vs optimum |
|---|---:|---:|---:|---:|---:|
| Exact (proven) | 0.44 | 3.0 | 4.0 | 33.8219 | 0.00% |
| FFD | 0.01 | 3.0 | 6.0 | 35.4967 | 4.95% |
| BFD | 0.01 | 4.0 | 7.0 | 46.4440 | 37.32% |
| Weighted | 0.01 | 4.0 | 7.0 | 46.4440 | 37.32% |
| SA | 5.82 | 3.0 | 4.0 | 33.8219 | 0.00% |

Exact search completed within its limits (`exact_proven = 1`); SA found the optimum on this small constrained instance, FFD within 4.95%.

## Parallelism measurement (SA multi-start, scenario C placement)

| SA threads | Runs | Avg ms | Min ms | Objective |
|---:|---:|---:|---:|---:|
| 1 | 3 | 374.02 | 368.19 | 4273.039 |
| 4 | 3 | 122.39 | 113.59 | 4273.039 |

Measured speedup **3.06×** with identical deterministic objective (4 independent chains over 4 workers, capped at 12 threads). Peak RSS remains bounded (scenario E SA 478.1 MiB, far below the 16 GiB test limit).

## Reproduce

```sh
make benchmark
# or one case:
./core/target/release/atlas bench-run --scenario C --mode placement --strategy sa --seed 1 --repeats 3
ATLAS_BENCH_SA_THREADS=1 ./core/target/release/atlas bench-run --scenario C --mode placement --strategy sa --seed 1 --repeats 3
```

Results are regenerated into `benchmarks/results/benchmarks.json` and `.csv` with per-repeat raw measurements (`runs` array: time, objective, utilization, fragmentation, energy, migrations, etc.).
