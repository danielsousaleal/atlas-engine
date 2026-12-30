# Benchmarks

Run the full suite with:

```sh
make benchmark
```

which executes `core/target/release/atlas benchmark --out benchmarks/results
--seed 1 --repeats-a-c 3 --repeats-d-e 2`. Each `(scenario, mode, strategy)`
case is run in a fresh child process (`atlas bench-run`) so timing and
`VmHWM` peak RSS are measured cleanly; repeats are aggregated with per-run raw
data preserved in JSON.

Outputs:

- `benchmarks/results/benchmarks.json`: metadata + entries, each containing
  the `RunReport` and per-repeat `RepeatMetrics` (time_ms, objective, active
  hosts, placed/rejected VMs, migrations, all utilizations, waste,
  fragmentation, energy, migration cost, iterations, states evaluated,
  threads used, exact flags), plus measured peak RSS and optimality gap for
  EXACT cases.
- `benchmarks/results/benchmarks.csv`: flattened averages per case.

See [`../BENCHMARKS.md`](../BENCHMARKS.md) for the latest real measured tables
and interpretation. Environment overrides:

- `ATLAS_BENCH_SA_THREADS=N` controls SA worker threads for parallelism
  measurement (1 vs 4 measured; capped at 12 by the solver).
- `bench-run --repeats N` controls repeats for a single case.
