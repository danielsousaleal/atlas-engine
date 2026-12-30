use atlas_core::api::{HttpServer, DEFAULT_ADDR};
use atlas_core::benchmark::{self, RunConfig, SuiteOptions};
use atlas_core::cluster::{Cluster, ClusterConfig};
use atlas_core::policy::{find_policy_bin, PolicyClient};
use atlas_core::types::*;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::exit;

fn usage() {
    println!(
        "atlas-engine CLI\n\
         usage:\n\
           atlas serve [--data-dir DIR] [--addr 127.0.0.1:9080] [--no-policy] [--policy-bin PATH]\n\
           atlas recover --data-dir DIR\n\
           atlas query --data-dir DIR --what hosts|vms|metrics|events|validate|reservations|quotas|recovery\n\
           atlas validate --data-dir DIR [--policy]\n\
           atlas scenario-crash --data-dir DIR --phase prepare|reserve|transfer|commit|cleanup\n\
           atlas policy-ping [--policy-bin PATH]\n\
           atlas bench-run --scenario A|B|C|D|E|EXACT --mode placement|consolidate --strategy ffd|bfd|weighted|sa|exact --seed N --repeats N\n\
           atlas benchmark [--out DIR] [--seed N] [--repeats-a-c N] [--repeats-d-e N]\n\
           atlas --version"
    );
}

fn arg_value(args: &[String], key: &str) -> Option<String> {
    let mut i = 0;
    while i < args.len() {
        if args[i] == key {
            return args.get(i + 1).cloned();
        }
        if let Some(rest) = args[i].strip_prefix(&format!("{}=", key)) {
            return Some(rest.to_string());
        }
        i += 1;
    }
    None
}

fn flag_set(args: &[String], key: &str) -> bool {
    args.iter().any(|a| a == key)
}

fn parse_u64_arg(args: &[String], key: &str, default: u64) -> Result<u64, String> {
    match arg_value(args, key) {
        Some(v) => v.parse::<u64>().map_err(|_| format!("invalid {} value: {}", key, v)),
        None => Ok(default),
    }
}

fn open_cluster(args: &[String], use_policy_requested: bool) -> Result<Cluster, String> {
    let data_dir = PathBuf::from(arg_value(args, "--data-dir").unwrap_or_else(|| "atlas-data".into()));
    let mut cfg = ClusterConfig::new(data_dir);
    cfg.expiry_tick_ms = 20;
    let mut use_policy = use_policy_requested && !flag_set(args, "--no-policy");
    let explicit_bin = arg_value(args, "--policy-bin").map(PathBuf::from);
    let found_bin = if let Some(b) = explicit_bin {
        Some(b)
    } else {
        find_policy_bin()
    };
    if use_policy {
        match found_bin {
            Some(b) if b.is_file() => {
                cfg.policy_bin = Some(b);
            }
            Some(b) => return Err(format!("policy binary not found: {}", b.display())),
            None => {
                if flag_set(args, "--require-policy") {
                    return Err("policy binary not found".into());
                }
                use_policy = false;
            }
        }
    }
    cfg.use_policy = use_policy;
    Cluster::open(cfg).map_err(|e| e.to_string())
}

fn cmd_serve(args: &[String]) -> i32 {
    let addr = arg_value(args, "--addr").unwrap_or_else(|| DEFAULT_ADDR.to_string());
    let cluster = match open_cluster(args, true) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("serve: {}", e);
            return 1;
        }
    };
    let server = match HttpServer::start(cluster.clone(), &addr) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("serve: bind {}: {}", addr, e);
            cluster.shutdown();
            return 1;
        }
    };
    let policy = cluster.policy_enabled();
    println!(
        "{}",
        json!({
            "status": "listening",
            "addr": server.local_addr().to_string(),
            "data_dir": cluster.data_dir().display().to_string(),
            "policy_enabled": policy,
        })
    );
    use std::io::Write as _;
    let _ = std::io::stdout().flush();
    loop {
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

fn cmd_recover(args: &[String]) -> i32 {
    let cluster = match open_cluster(args, false) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("recover: {}", e);
            return 1;
        }
    };
    let report = cluster.recovery_report();
    let hosts = cluster.list_hosts();
    let vms = cluster.list_vms();
    let reservations = cluster.list_reservations();
    let val = cluster.validate_cluster().ok();
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "recovery": report,
            "hosts": hosts.len(),
            "vms": vms.len(),
            "reservations": reservations.len(),
            "vms_detail": vms.iter().map(|v| json!({
                "id": v.id,
                "tenant": v.tenant,
                "state": v.state,
                "host_id": v.host_id,
                "history_len": v.history.len(),
            })).collect::<Vec<_>>(),
            "valid": val.map(|r| json!({"ok": r.ok, "verdict": r.verdict, "reasons": r.reasons})),
        }))
        .unwrap_or_else(|_| "{}".into())
    );
    cluster.shutdown();
    0
}

fn cmd_query(args: &[String]) -> i32 {
    let what = arg_value(args, "--what").unwrap_or_else(|| "metrics".into());
    let cluster = match open_cluster(args, false) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("query: {}", e);
            return 1;
        }
    };
    let value = match what.as_str() {
        "hosts" => {
            let hosts = cluster.list_hosts();
            json!({"hosts": hosts, "count": hosts.len()})
        }
        "vms" => {
            let vms = cluster.list_vms();
            json!({"vms": vms, "count": vms.len()})
        }
        "metrics" => cluster.metrics_json(),
        "events" => {
            let (evs, total) = cluster.events(None, Some(200));
            json!({"events": evs, "count": evs.len(), "total": total})
        }
        "validate" => cluster
            .validate_cluster()
            .map(|r| json!({"ok": r.ok, "verdict": r.verdict, "reasons": r.reasons, "checks": r.checks, "mismatches": r.mismatches, "op": r.op}))
            .unwrap_or_else(|e| json!({"error": e.to_string()})),
        "reservations" => {
            let rs = cluster.list_reservations();
            json!({"reservations": rs, "count": rs.len()})
        }
        "quotas" => {
            let qs = cluster.list_quotas();
            json!({"quotas": qs, "count": qs.len()})
        }
        "recovery" => serde_json::to_value(cluster.recovery_report()).unwrap_or(Value::Null),
        _ => json!({"error": format!("unknown query {}", what)}),
    };
    println!("{}", serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".into()));
    cluster.shutdown();
    0
}

fn cmd_validate(args: &[String]) -> i32 {
    let cluster = match open_cluster(args, flag_set(args, "--policy")) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("validate: {}", e);
            return 1;
        }
    };
    match cluster.validate_cluster() {
        Ok(r) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "op": r.op,
                    "ok": r.ok,
                    "verdict": r.verdict,
                    "reasons": r.reasons,
                    "checks": r.checks,
                    "mismatches": r.mismatches,
                }))
                .unwrap_or_else(|_| "{}".into())
            );
            cluster.shutdown();
            if r.ok { 0 } else { 2 }
        }
        Err(e) => {
            eprintln!("validate: {}", e);
            cluster.shutdown();
            1
        }
    }
}

fn cmd_scenario_crash(args: &[String]) -> i32 {
    let phase = match arg_value(args, "--phase") {
        Some(p) => p,
        None => {
            eprintln!("scenario-crash: --phase is required");
            return 2;
        }
    };
    if !matches!(phase.as_str(), "prepare" | "reserve" | "transfer" | "commit" | "cleanup") {
        eprintln!("scenario-crash: invalid phase {}", phase);
        return 2;
    }
    let data_dir = PathBuf::from(arg_value(args, "--data-dir").unwrap_or_else(|| "atlas-crash".into()));
    let mut cfg = ClusterConfig::new(data_dir);
    cfg.use_policy = false;
    cfg.wal_sync = true;
    cfg.crash_phase = Some(phase.clone());
    let cluster = match Cluster::open(cfg) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("scenario-crash: open: {}", e);
            return 1;
        }
    };
    let mut h1 = Host::default();
    h1.threads = 16;
    h1.ram_mb = 65536;
    h1.storage_gb = 10000;
    h1.net_mbps = 100000;
    h1.name = "crash-h1".into();
    let mut h2 = h1.clone();
    h2.name = "crash-h2".into();
    let h1 = match cluster.add_host(h1) {
        Ok(h) => h,
        Err(e) => {
            if let Some(existing) = cluster.list_hosts().into_iter().find(|h| h.name == "crash-h1") {
                existing
            } else {
                eprintln!("scenario-crash: add host1: {}", e);
                return 1;
            }
        }
    };
    let h2 = match cluster.add_host(h2) {
        Ok(h) => h,
        Err(e) => {
            if let Some(existing) = cluster.list_hosts().into_iter().find(|h| h.name == "crash-h2") {
                existing
            } else {
                eprintln!("scenario-crash: add host2: {}", e);
                return 1;
            }
        }
    };
    let mut vm = Vm::default();
    vm.tenant = "crash".into();
    vm.resources.vcpu_max = 4;
    vm.resources.vcpu_min = 4;
    vm.resources.ram_max_mb = 8192;
    vm.resources.ram_min_mb = 8192;
    vm.host_id = Some(h1.id);
    vm.id = 1;
    let vm = match cluster.get_vm(1) {
        Some(existing) => existing,
        None => match cluster.create_vm(vm, None) {
            Ok(o) => o.vm,
            Err(e) => {
                eprintln!("scenario-crash: create vm: {}", e);
                return 1;
            }
        },
    };
    let _ = cluster.migrate_vm(vm.id, h2.id, None);
    eprintln!("scenario-crash: migration completed without crash for phase {}", phase);
    cluster.shutdown();
    3
}

fn cmd_policy_ping(args: &[String]) -> i32 {
    let bin = match arg_value(args, "--policy-bin").map(PathBuf::from).or_else(find_policy_bin) {
        Some(b) => b,
        None => {
            eprintln!("policy binary not found");
            return 1;
        }
    };
    match PolicyClient::spawn(&bin) {
        Ok(mut c) => match c.ping() {
            Ok(r) => {
                println!("{}", json!({"ok": r.ok, "verdict": r.verdict, "v": r.v, "checks": r.checks}));
                0
            }
            Err(e) => {
                eprintln!("policy ping failed: {}", e);
                1
            }
        },
        Err(e) => {
            eprintln!("policy spawn failed: {}", e);
            1
        }
    }
}

fn cmd_bench_run(args: &[String]) -> i32 {
    let scenario = arg_value(args, "--scenario").unwrap_or_else(|| "A".into());
    let mode = arg_value(args, "--mode").unwrap_or_else(|| "placement".into());
    let strategy = arg_value(args, "--strategy").unwrap_or_else(|| "ffd".into());
    let seed = match parse_u64_arg(args, "--seed", 1) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("bench-run: {}", e);
            return 2;
        }
    };
    let repeats = match parse_u64_arg(args, "--repeats", 1) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("bench-run: {}", e);
            return 2;
        }
    } as u32;
    let cfg = RunConfig { scenario, mode, strategy, seed, repeats };
    match benchmark::run_bench(&cfg) {
        Ok(report) => {
            println!("{}", serde_json::to_string(&report).unwrap_or_else(|_| "{}".into()));
            0
        }
        Err(e) => {
            eprintln!("{}", e);
            1
        }
    }
}

fn cmd_benchmark(args: &[String]) -> i32 {
    let out_dir = PathBuf::from(arg_value(args, "--out").unwrap_or_else(|| "benchmarks/results".into()));
    let seed = match parse_u64_arg(args, "--seed", 1) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("benchmark: {}", e);
            return 2;
        }
    };
    let repeats_a_c = match parse_u64_arg(args, "--repeats-a-c", 3) {
        Ok(x) => x.max(1) as u32,
        Err(e) => {
            eprintln!("benchmark: {}", e);
            return 2;
        }
    };
    let repeats_d_e = match parse_u64_arg(args, "--repeats-d-e", 2) {
        Ok(x) => x.max(1) as u32,
        Err(e) => {
            eprintln!("benchmark: {}", e);
            return 2;
        }
    };
    let opts = SuiteOptions { out_dir: out_dir.clone(), seed, repeats_a_c, repeats_d_e };
    match benchmark::run_suite(&opts) {
        Ok(entries) => {
            println!("scenario mode strategy hosts vms avg_ms min_ms max_ms peak_rss_mb active placed rejected migrations objective gap_pct");
            for e in &entries {
                let r = &e.report;
                let avg = |f: fn(&benchmark::RepeatMetrics) -> f64| -> f64 {
                    if r.runs.is_empty() { 0.0 } else { r.runs.iter().map(f).sum::<f64>() / r.runs.len() as f64 }
                };
                println!(
                    "{} {} {} {} {} {:.2} {:.2} {:.2} {:.1} {:.1} {:.1} {:.1} {:.1} {:.4} {}",
                    r.scenario,
                    r.mode,
                    r.strategy,
                    r.hosts,
                    r.vms,
                    r.avg_time_ms,
                    r.min_time_ms,
                    r.max_time_ms,
                    r.peak_rss_mb,
                    avg(|x| x.active_hosts as f64),
                    avg(|x| x.placed_vms as f64),
                    avg(|x| x.rejected_vms as f64),
                    avg(|x| x.migrations as f64),
                    avg(|x| x.objective),
                    e.optimality_gap_pct.map(|g| format!("{:.2}", g)).unwrap_or_else(|| "-".into()),
                );
            }
            println!("results written to {}", out_dir.display());
            0
        }
        Err(e) => {
            eprintln!("benchmark failed: {}", e);
            1
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        usage();
        return;
    }
    let cmd = args[1].as_str();
    let rest = &args[2..];
    let code = match cmd {
        "--version" | "-V" | "version" => {
            println!("atlas {}", env!("CARGO_PKG_VERSION"));
            0
        }
        "help" | "--help" | "-h" => {
            usage();
            0
        }
        "serve" => cmd_serve(rest),
        "recover" => cmd_recover(rest),
        "query" => cmd_query(rest),
        "validate" => cmd_validate(rest),
        "scenario-crash" => cmd_scenario_crash(rest),
        "policy-ping" => cmd_policy_ping(rest),
        "bench-run" => cmd_bench_run(rest),
        "benchmark" => cmd_benchmark(rest),
        other => {
            eprintln!("unknown command: {}", other);
            usage();
            2
        }
    };
    exit(code);
}
