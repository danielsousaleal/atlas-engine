# ATLAS Engine

> [!WARNING]
> **Experimental · v0.1.0**  
> Use ATLAS with simulated workloads. A valid plan can leave previously assigned VMs without a host. Review unplaced VMs before interpreting a benchmark result.

ATLAS models VM placement across a cluster. It compares scheduling strategies by the number of VMs placed, migrations, resource usage and estimated power consumption.

| Component | Role |
| --- | --- |
| Rust | Cluster state, write-ahead log, snapshots, REST API, CLI and simulation |
| C17 | Buddy allocator for resource reservations |
| C++23 | Placement algorithms and plan validation through a C ABI |
| Blood 0.0.28 | Admission policies and model checks over a JSON Lines interface |

See the [architecture](ARCHITECTURE.md) and [benchmark results](docs/BENCHMARKS_RAW.md). The largest synthetic scenario models 1,000,000 VMs on 10,000 hosts.

## Build on Linux

Install Rust with Cargo, a C17 and C++23 toolchain, CMake, Ninja and Blood 0.0.28. Run these commands from the repository root with the tools on your PATH.

```sh
cmake -S allocator -B allocator/build -G Ninja
cmake --build allocator/build
cmake -S optimizer -B optimizer/build -G Ninja
cmake --build optimizer/build
(cd policy && mkdir -p build && blood build -o build/atlas-policy)
cargo build --release
```

## Run tests

```sh
ctest --test-dir allocator/build --output-on-failure
./optimizer/build/test_optimizer
(cd policy && blood test)
cargo test --workspace
```

## Try a simulation

Start with the smallest benchmark. The full suite includes the million-VM scenario.

```sh
./target/release/atlas-cli bench --scenarios A --reps 1
./target/release/atlas-benchmarks --scenarios A,B,C,D,E --reps 3
```

To start the local API on `127.0.0.1:9080`, run `./target/release/atlas-cli serve`.

## Known limitations

- The API checks Blood admission on VM creation only when the request includes `?policy=blood`. The scheduler can choose a different host from the one Blood checked.
- Single-VM placement does not fully enforce anti-affinity against existing VMs.
- The simulator generates affinity and anti-affinity groups independently. Some workloads contain conflicting constraints.
- The dedicated property and differential test modules are placeholders. The [status notes](STATUS.md) describe an earlier development checkpoint.
