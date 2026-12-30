//! atlas-benchmarks: runs the progressive scenarios and prints a markdown report.

use atlas_bindings::Strategy;
use atlas_benchmarks::{markdown_into, run_scenario_full};
use atlas_simulator::scenario_names;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut scenarios: Vec<String> = scenario_names().iter().map(|s| s.to_string()).collect();
    let mut seed: u64 = 0x51A7E5;
    let mut reps: Option<usize> = None;
    let mut sa_iters: u64 = 0;
    let mut threads: u32 = 4;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--scenarios" if i + 1 < args.len() => {
                scenarios = args[i + 1].split(',').map(|s| s.trim().to_string()).collect();
                i += 2;
            }
            "--seed" if i + 1 < args.len() => {
                seed = args[i + 1].parse().unwrap_or(seed);
                i += 2;
            }
            "--reps" if i + 1 < args.len() => {
                reps = args[i + 1].parse().ok();
                i += 2;
            }
            "--sa-iters" if i + 1 < args.len() => {
                sa_iters = args[i + 1].parse().unwrap_or(0);
                i += 2;
            }
            "--threads" if i + 1 < args.len() => {
                threads = args[i + 1].parse().unwrap_or(4);
                i += 2;
            }
            other => {
                eprintln!("unknown argument {other}");
                i += 1;
            }
        }
    }
    let strategies = [
        Strategy::Ffd,
        Strategy::Bfd,
        Strategy::Wmrs,
        Strategy::Sa,
        Strategy::Exact,
    ];
    let mut reports = Vec::new();
    for name in &scenarios {
        let default_reps = match name.as_str() {
            "A" | "B" => 3,
            "C" => 2,
            _ => 1,
        };
        let r = run_scenario_full(name, seed, &strategies, reps.unwrap_or(default_reps), sa_iters, threads);
        eprintln!(
            "scenario {}: {} hosts, {} vms -> {} runs done",
            r.name,
            r.hosts,
            r.vms,
            r.runs.len()
        );
        reports.push(r);
    }
    let mut out = String::new();
    markdown_into(&mut out, &reports);
    print!("{out}");
}
