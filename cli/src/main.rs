//! atlas-cli: single entry point for the ATLAS engine (serve, sim, bench, validate, ...).

use atlas_api::ApiServer;
use atlas_benchmarks::{markdown_into, run_scenario_full};
use atlas_bindings::Strategy;
use atlas_core::json::Json;
use atlas_core::*;
use atlas_simulator::{generate, SimConfig};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1).cloned())
}

fn flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

fn data_dir(args: &[String]) -> Option<PathBuf> {
    arg(args, "--data-dir").map(PathBuf::from)
}

fn policy_bin(args: &[String]) -> Option<PathBuf> {
    let default = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("policy/build/atlas-policy");
    match arg(args, "--policy") {
        Some(p) => Some(PathBuf::from(p)),
        None if default.exists() => Some(default),
        None => None,
    }
}

fn open_cluster(args: &[String], wal: bool) -> Result<Arc<Cluster>, AtlasError> {
    let opts = ClusterOptions {
        data_dir: data_dir(args),
        policy_bin: policy_bin(args),
        wal_enabled: wal,
        ..Default::default()
    };
    let snap = opts.data_dir.as_ref().map(|d| d.join("snapshot.atl").exists()).unwrap_or(false);
    let wal_file = opts.data_dir.as_ref().map(|d| d.join("wal.atl").exists() && std::fs::metadata(d.join("wal.atl")).map(|m| m.len() > 0).unwrap_or(false)).unwrap_or(false);
    if snap || wal_file {
        let (c, rep) = Cluster::recover(opts)?;
        eprintln!("{}", recover_json(&rep));
        Ok(Arc::new(c))
    } else {
        Ok(Arc::new(Cluster::new(opts)?))
    }
}

fn recover_json(rep: &RecoverReport) -> Json {
    Json::obj(vec![
        ("recovered", Json::Bool(true)),
        ("snapshot_lsn", Json::Int(rep.snapshot_lsn as i64)),
        ("snapshot_records", Json::Int(rep.snapshot_records as i64)),
        ("records_replayed", Json::Int(rep.records_replayed as i64)),
        ("torn_bytes", Json::Int(rep.torn_bytes as i64)),
        ("corrupt_records", Json::Int(rep.corrupt_records as i64)),
        ("open_txn_resolved", match &rep.open_txn_resolved {
            Some(s) => Json::Str(s.clone()),
            None => Json::Null,
        }),
        ("snapshot_error", match &rep.snapshot_error {
            Some(s) => Json::Str(s.clone()),
            None => Json::Null,
        }),
    ])
}

fn usage() {
    eprintln!(
        "atlas-cli <command> [options]\n\n\
         commands:\n\
         \x20 serve   [--port 9080] [--data-dir DIR] [--policy PATH] [--wal]\n\
         \x20 sim     [--hosts N] [--vms M] [--seed S]\n\
         \x20 bench   [--scenarios A,B,C] [--reps N] [--seed S] [--sa-iters N] [--threads N]\n\
         \x20 validate [--data-dir DIR] [--policy PATH] [--no-blood]\n\
         \x20 snapshot [--data-dir DIR]\n\
         \x20 policy  [--policy PATH] [--op ping|verify|audit]\n\
         \x20 version"
    );
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let cmd = args.get(1).map(|s| s.as_str()).unwrap_or("");
    match cmd {
        "serve" => {
            let port: u16 = arg(&args, "--port").and_then(|v| v.parse().ok()).unwrap_or(atlas_api::DEFAULT_PORT);
            let cluster = match open_cluster(&args, flag(&args, "--wal")) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("failed to open cluster: {:?}", e);
                    std::process::exit(1);
                }
            };
            let mut scheduler = if data_dir(&args).is_some() {
                Some(Scheduler::start(cluster.clone(), 200, 30))
            } else {
                None
            };
            let mut server = match ApiServer::start(cluster.clone(), port) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("bind 127.0.0.1:{port}: {e}");
                    std::process::exit(1);
                }
            };
            println!("{}", Json::obj(vec![
                ("listening", Json::Str(server.addr.clone())),
                ("policy", Json::Str(cluster.opts.policy_bin.as_ref().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default())),
                ("wal", Json::Bool(cluster.opts.wal_enabled)),
            ]));
            loop {
                std::thread::sleep(Duration::from_secs(3600));
                let _ = &mut server;
            }
            #[allow(unreachable_code)]
            {
                scheduler.as_mut().map(|s| s.stop());
            }
        }
        "sim" => {
            let hosts: u64 = arg(&args, "--hosts").and_then(|v| v.parse().ok()).unwrap_or(10);
            let vms: u64 = arg(&args, "--vms").and_then(|v| v.parse().ok()).unwrap_or(100);
            let seed: u64 = arg(&args, "--seed").and_then(|v| v.parse().ok()).unwrap_or(0x51A7E5);
            let inst = generate(&SimConfig::new(seed, hosts, vms));
            let placed = inst.placement.iter().filter(|h| **h != u64::MAX).count();
            println!("{}", Json::obj(vec![
                ("hosts", Json::Int(inst.hosts.len() as i64)),
                ("vms", Json::Int(inst.vms.len() as i64)),
                ("placed", Json::Int(placed as i64)),
                ("seed", Json::Int(seed as i64)),
                ("first_host", Json::obj(vec![
                    ("id", Json::Int(inst.hosts[0].id as i64)),
                    ("threads", Json::Int(inst.hosts[0].threads as i64)),
                    ("ram_mb", Json::Int(inst.hosts[0].ram_mb as i64)),
                ])),
            ]));
        }
        "bench" => {
            let scenarios: Vec<String> = arg(&args, "--scenarios")
                .map(|s| s.split(',').map(|x| x.trim().to_string()).collect())
                .unwrap_or_else(|| atlas_simulator::scenario_names().iter().map(|s| s.to_string()).collect());
            let seed: u64 = arg(&args, "--seed").and_then(|v| v.parse().ok()).unwrap_or(0x51A7E5);
            let sa_iters: u64 = arg(&args, "--sa-iters").and_then(|v| v.parse().ok()).unwrap_or(0);
            let threads: u32 = arg(&args, "--threads").and_then(|v| v.parse().ok()).unwrap_or(4);
            let strategies = [Strategy::Ffd, Strategy::Bfd, Strategy::Wmrs, Strategy::Sa, Strategy::Exact];
            let mut reports = Vec::new();
            for name in &scenarios {
                let reps = arg(&args, "--reps")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(match name.as_str() {
                        "A" | "B" => 3,
                        "C" => 2,
                        _ => 1,
                    });
                let r = run_scenario_full(name, seed, &strategies, reps, sa_iters, threads);
                eprintln!("scenario {}: {} hosts, {} vms, {} runs", r.name, r.hosts, r.vms, r.runs.len());
                reports.push(r);
            }
            let mut out = String::new();
            markdown_into(&mut out, &reports);
            print!("{out}");
        }
        "validate" => {
            let cluster = match open_cluster(&args, false) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("failed to open cluster: {:?}", e);
                    std::process::exit(1);
                }
            };
            let rep = cluster.validate(!flag(&args, "--no-blood"));
            println!("{}", rep.json());
        }
        "snapshot" => {
            let opts = ClusterOptions {
                data_dir: data_dir(&args),
                policy_bin: policy_bin(&args),
                wal_enabled: false,
                ..Default::default()
            };
            match Cluster::new(opts).and_then(|c| c.snapshot()) {
                Ok(info) => println!("{}", Json::obj(vec![
                    ("lsn", Json::Int(info.lsn as i64)),
                    ("records", Json::Int(info.records as i64)),
                    ("bytes", Json::Int(info.bytes as i64)),
                    ("path", Json::Str(info.path)),
                ])),
                Err(e) => {
                    eprintln!("snapshot failed: {:?}", e);
                    std::process::exit(1);
                }
            }
        }
        "policy" => {
            let bin = policy_bin(&args);
            match bin {
                None => {
                    eprintln!("no policy binary (build policy first)");
                    std::process::exit(2);
                }
                Some(p) => {
                    let op = arg(&args, "--op").unwrap_or_else(|| "ping".to_string());
                    let cluster = Cluster::new(ClusterOptions {
                        policy_bin: Some(p),
                        ..Default::default()
                    })
                    .unwrap();
                    let out = match op.as_str() {
                        "verify" => cluster.policy_verify(),
                        "audit" => cluster.policy_audit(),
                        _ => cluster.policy_audit().map(|_| Json::obj(vec![("ok", Json::Bool(true)), ("op", Json::Str("ping".into()))])),
                    };
                    match out {
                        Ok(j) => println!("{j}"),
                        Err(e) => {
                            eprintln!("policy error: {:?}", e);
                            std::process::exit(1);
                        }
                    }
                }
            }
        }
        "version" => {
            println!("{}", Json::obj(vec![
                ("name", Json::Str("atlas".into())),
                ("version", Json::Str(atlas_api::SERVER_VERSION.into())),
                ("alloc_abi", Json::Int(atlas_bindings::AllocArena::abi_version() as i64)),
                ("opt_abi", Json::Int(atlas_bindings::opt_abi_version() as i64)),
                ("policy_protocol", Json::Int(atlas_bindings::policy::PROTOCOL_VERSION as i64)),
            ]));
        }
        _ => usage(),
    }
}
