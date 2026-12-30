//! JSON -> domain parsing with validation at the API boundary.

use crate::json::Json;
use crate::model::*;
use crate::{AtlasError, AtlasResult};

fn req_u64(j: &Json, key: &str) -> AtlasResult<u64> {
    j.get(key)
        .and_then(|v| v.as_u64())
        .ok_or_else(|| AtlasError::Invalid(format!("missing or invalid field '{key}'")))
}

pub fn parse_host_spec(j: &Json) -> AtlasResult<HostSpec> {
    let id = req_u64(j, "id")?;
    let threads = req_u64(j, "threads").or_else(|_| req_u64(j, "vcpus"))?;
    if threads == 0 || threads > 4096 {
        return Err(AtlasError::Invalid("threads must be in 1..=4096".into()));
    }
    let ram_mb = req_u64(j, "ram_mb")?;
    if ram_mb < RAM_UNIT_MB || ram_mb > (1 << 40) {
        return Err(AtlasError::Invalid("ram_mb out of range".into()));
    }
    let storage_gb = j.u64_or("storage_gb", 1000);
    let net_mbps = j.u64_or("net_mbps", 10000);
    let numa_nodes = j.u64_or("numa_nodes", 1).clamp(1, 4) as u8;
    let gpus = j.u64_or("gpus", 0).min(64) as u8;
    let vram_mb = j.u64_or("vram_mb", 0);
    let failure_domain = j.u64_or("failure_domain", 0) as u32;
    let power_idle_w = j.u64_or("power_idle_w", 80) as u32;
    let power_peak_w = j.u64_or("power_peak_w", (threads * 12).min(u32::MAX as u64) as u64) as u32;
    let cpus_phys = j.u64_or("cpus_phys", threads).min(u32::MAX as u64) as u32;
    let state = match j.str_or("state", "online").as_str() {
        "online" => HostState::Online,
        "draining" => HostState::Draining,
        "offline" => HostState::Offline,
        other => return Err(AtlasError::Invalid(format!("bad host state '{other}'"))),
    };
    Ok(HostSpec {
        id,
        cpus_phys,
        threads: threads as u32,
        ram_mb,
        storage_gb,
        net_mbps,
        numa_nodes,
        gpus,
        vram_mb,
        failure_domain,
        power_idle_w,
        power_peak_w,
        state,
    })
}

pub fn parse_vm_spec(j: &Json, default_id: u64) -> AtlasResult<VmSpec> {
    let id = j.get("id").and_then(|v| v.as_u64()).unwrap_or(default_id);
    let cpu_min = j.u64_or("cpu_min", j.u64_or("cpu", 1));
    if cpu_min == 0 || cpu_min > 4096 {
        return Err(AtlasError::Invalid("cpu_min must be in 1..=4096".into()));
    }
    let cpu_max = j.u64_or("cpu_max", cpu_min).max(cpu_min);
    let ram_min_mb = j.u64_or("ram_min_mb", j.u64_or("ram_mb", 1024));
    if ram_min_mb == 0 || ram_min_mb > (1 << 40) {
        return Err(AtlasError::Invalid("ram_min_mb out of range".into()));
    }
    let ram_max_mb = j.u64_or("ram_max_mb", ram_min_mb).max(ram_min_mb);
    Ok(VmSpec {
        id,
        tenant: j.u64_or("tenant", 0) as TenantId,
        priority: j.u64_or("priority", 128).min(255) as u8,
        cpu_min: cpu_min as u32,
        cpu_max: cpu_max as u32,
        ram_min_mb,
        ram_max_mb,
        storage_gb: j.u64_or("storage_gb", 10),
        net_mbps: j.u64_or("net_mbps", 100),
        gpus: j.u64_or("gpus", 0).min(64) as u8,
        vram_mb: j.u64_or("vram_mb", 0),
        affinity_group: j.u64_or("affinity_group", 0) as u32,
        anti_affinity_group: j.u64_or("anti_affinity_group", 0) as u32,
        numa_strict: j.bool_or("numa_strict", false),
        overcommit: j.u64_or("overcommit", 0).min(3) as u8,
    })
}

pub fn parse_tenant(j: &Json) -> AtlasResult<Tenant> {
    let id = req_u64(j, "id")? as TenantId;
    Ok(Tenant {
        id,
        name: j.str_or("name", &format!("tenant-{id}")),
        quota_vcpu: j.u64_or("quota_vcpu", u64::MAX / 4),
        quota_ram_mb: j.u64_or("quota_ram_mb", u64::MAX / 4),
        quota_storage_gb: j.u64_or("quota_storage_gb", u64::MAX / 4),
        quota_vms: j.u64_or("quota_vms", u32::MAX as u64).min(u32::MAX as u64) as u32,
        used_vcpu: 0,
        used_ram_mb: 0,
        used_storage_gb: 0,
        used_vms: 0,
    })
}

/// FNV-1a 64-bit hash of a request body, used for idempotency conflict detection.
pub fn request_hash(body: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in body.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}
