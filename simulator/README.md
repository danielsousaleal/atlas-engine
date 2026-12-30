# Synthetic Infrastructure Simulator

Implemented in `core/src/simulator.rs` as a deterministic generator with a
configurable 64-bit seed (`SplitMix64`).

## Scenarios

| Name | Hosts | VMs |
|---|---:|---:|
| A | 10 | 100 |
| B | 100 | 5,000 |
| C | 1,000 | 50,000 |
| D | 5,000 | 250,000 |
| E | 10,000 | 1,000,000 |
| EXACT | 4 | 10 (constrained: GPU, NUMA strict, affinity, anti-affinity, current placements) |

## Host profiles (deterministic random choice per host, seed-split stream)

- 40% standard: 256 threads, 2 TiB RAM, 16 TiB storage, 25 Gbps, no GPU.
- 20% compute: 512 threads, 4 TiB RAM, 32 TiB storage, 50 Gbps, no GPU.
- 40% GPU: 256 threads, 2 TiB RAM, 16 TiB storage, 50 Gbps, 8 GPUs / 512 GiB VRAM, 2 NUMA nodes.
- Failure domains = `i % 32`; idle 50–80 W; peak idle+200–400 W; all online.

## VM distribution (independent seed-split stream)

- vCPU: 55% 1, 30% 2, 15% 4.
- RAM: `vcpu * (2048 + [0,3072])` MiB.
- Storage: 20–219 GiB; network 20–499 Mbps.
- Overcommit: 60% none, 25% conservative, 15% aggressive.
- GPU: 2% GPU VMs with 1 GPU and 4–32 GiB VRAM.
- Tenant = `index % 200`, priority 0–3, state running, unplaced (`current_host = -1`), no affinity/anti/NUMA constraints in the large synthetic scenarios (constraints are exercised by EXACT and the test suites).

## Usage

```sh
./core/target/release/atlas bench-run --scenario C --mode placement --strategy ffd --seed 1 --repeats 3
./core/target/release/atlas bench-run --scenario E --mode placement --strategy sa --seed 1 --repeats 2
```

The generator allocates compact SoA-compatible structs; estimated model memory
for scenario E is roughly 150–250 MiB plus solver state, measured peak RSS
361–478 MiB in `BENCHMARKS.md`.
