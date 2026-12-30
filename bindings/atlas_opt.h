#ifndef ATLAS_OPT_H
#define ATLAS_OPT_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define ATLAS_OPT_ABI_VERSION 1u
#define ATLAS_OPT_MAX_HOSTS 2000000u
#define ATLAS_OPT_MAX_VMS 2000000u
#define ATLAS_OPT_RESOURCES 6u

enum atlas_opt_error {
    ATLAS_OPT_OK = 0,
    ATLAS_OPT_ERR_INVALID = 1,
    ATLAS_OPT_ERR_NULL = 2,
    ATLAS_OPT_ERR_NOMEM = 3,
    ATLAS_OPT_ERR_UNSUPPORTED = 4,
    ATLAS_OPT_ERR_LIMIT = 5,
    ATLAS_OPT_ERR_EXCEPTION = 6
};

enum atlas_opt_strategy {
    ATLAS_OPT_FFD = 0,
    ATLAS_OPT_BFD = 1,
    ATLAS_OPT_WEIGHTED = 2,
    ATLAS_OPT_SIMULATED_ANNEALING = 3,
    ATLAS_OPT_EXACT = 4
};

enum atlas_opt_resource {
    ATLAS_RES_CPU = 0,
    ATLAS_RES_RAM = 1,
    ATLAS_RES_STORAGE = 2,
    ATLAS_RES_NET = 3,
    ATLAS_RES_GPU = 4,
    ATLAS_RES_VRAM = 5
};

typedef struct atlas_opt_host {
    uint64_t id;
    uint32_t physical_cpus;
    uint32_t threads;
    uint64_t ram_mb;
    uint64_t storage_gb;
    uint64_t net_mbps;
    uint32_t gpu_count;
    uint64_t vram_mb;
    uint32_t numa_nodes;
    uint32_t failure_domain;
    uint8_t online;
    uint8_t reserved;
    double idle_watts;
    double peak_watts;
} atlas_opt_host_t;

typedef struct atlas_opt_vm {
    uint64_t id;
    uint32_t tenant;
    uint32_t priority;
    uint32_t vcpu_max;
    uint64_t ram_max_mb;
    uint64_t storage_gb;
    uint64_t net_mbps;
    uint32_t gpu;
    uint64_t vram_mb;
    uint8_t overcommit;
    uint8_t numa_strict;
    int32_t numa_node;
    uint32_t affinity_len;
    const uint32_t *affinity;
    uint32_t anti_len;
    const uint32_t *anti;
    int32_t current_host;
    uint32_t state;
    uint64_t migration_cost;
} atlas_opt_vm_t;

typedef struct atlas_opt_options {
    uint64_t seed;
    uint32_t max_iters;
    uint32_t threads;
    uint32_t sa_restarts;
    double sa_start_temp;
    double sa_min_temp;
    double w_hosts;
    double w_waste;
    double w_power;
    double w_migration;
    double w_reject;
    double w_frag;
    double w_res[ATLAS_OPT_RESOURCES];
    uint32_t exact_max_vms;
    uint32_t exact_max_hosts;
    uint64_t exact_node_limit;
} atlas_opt_options_t;

typedef struct atlas_opt_plan {
    int32_t *assignment;
    uint32_t n_vms;
    uint32_t n_hosts;
    uint32_t chosen_strategy;
} atlas_opt_plan_t;

typedef struct atlas_opt_metrics {
    uint32_t active_hosts;
    uint32_t placed_vms;
    uint32_t rejected_vms;
    uint32_t migrations;
    double cpu_utilization;
    double ram_utilization;
    double storage_utilization;
    double net_utilization;
    double gpu_utilization;
    double vram_utilization;
    double waste;
    double fragmentation;
    double energy_watts;
    double migration_cost;
    double objective;
    uint64_t iterations;
    uint64_t states_evaluated;
    uint32_t threads_used;
    uint32_t exact_proven;
    uint32_t exact_hit_limit;
    int32_t error_code;
} atlas_opt_metrics_t;

uint32_t atlas_opt_abi_version(void);
const char *atlas_opt_error_name(uint32_t code);
void atlas_opt_default_options(atlas_opt_options_t *opts);
void atlas_opt_plan_free(atlas_opt_plan_t *plan);

int atlas_opt_solve(const atlas_opt_host_t *hosts, uint32_t n_hosts,
                    const atlas_opt_vm_t *vms, uint32_t n_vms,
                    uint32_t strategy, const atlas_opt_options_t *opts,
                    atlas_opt_plan_t *out_plan, atlas_opt_metrics_t *out_metrics,
                    char *err_buf, uint32_t err_cap);

#ifdef __cplusplus
}
#endif

#endif
