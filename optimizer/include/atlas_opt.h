/* ATLAS VM placement / consolidation optimizer - C ABI, version 1.
 *
 * Multidimensional placement over CPU, RAM, storage, network, GPU and VRAM with
 * affinity/anti-affinity, NUMA-node bounds, fragmentation, energy and migration cost.
 * Strategies: 0 FFD, 1 BFD, 2 WMRS (weighted multi-resource scoring), 3 SA (simulated
 * annealing + local search), 4 EXACT (branch and bound for small instances).
 *
 * Ownership: atlas_opt_plan_compute allocates the plan arrays with malloc; the caller
 * must release them with atlas_opt_plan_free on the same plan (never across libraries).
 * No C++ exception crosses this boundary: every entry point catches and returns an rc.
 */
#ifndef ATLAS_OPT_H_
#define ATLAS_OPT_H_

#include <stdint.h>
#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

#define ATLAS_OPT_ABI_VERSION 1u
#define ATLAS_OPT_HOST_NONE UINT64_MAX

typedef enum atlas_opt_strategy {
    ATLAS_OPT_FFD = 0,
    ATLAS_OPT_BFD = 1,
    ATLAS_OPT_WMRS = 2,
    ATLAS_OPT_SA = 3,
    ATLAS_OPT_EXACT = 4
} atlas_opt_strategy;

typedef struct atlas_opt_host {
    uint64_t id;
    uint64_t cpu;          /* vCPU slots */
    uint64_t ram_mb;
    uint64_t storage_gb;
    uint64_t net_mbps;
    uint64_t vram_mb;
    uint32_t gpus;
    uint32_t numa_nodes;   /* 1..4 modelled */
    uint32_t failure_domain;
    uint32_t online;       /* 0 = unschedulable */
    uint32_t power_idle_w;
    uint32_t power_peak_w; /* peak draw at 100% CPU */
    uint32_t cpus_phys;
    uint32_t pad;
} atlas_opt_host;

typedef struct atlas_opt_vm {
    uint64_t id;
    uint64_t cpu_min;
    uint64_t cpu_max;
    uint64_t ram_min_mb;
    uint64_t ram_max_mb;
    uint64_t storage_gb;
    uint64_t net_mbps;
    uint64_t vram_mb;
    uint64_t current_host;  /* ATLAS_OPT_HOST_NONE when unplaced */
    uint32_t gpus;
    uint32_t tenant;
    uint32_t priority;
    uint32_t overcommit;        /* bit0 = cpu burst allowed, bit1 = ram burst allowed */
    uint32_t numa_strict;       /* 1 = must fit inside one NUMA node share */
    uint32_t affinity_group;    /* 0 = none; equal non-zero groups co-locate */
    uint32_t anti_affinity_group; /* 0 = none; equal non-zero groups stay apart */
    uint32_t pad;
} atlas_opt_vm;

typedef struct atlas_opt_weights {
    double cpu, ram, storage, net, gpu, vram;
    double fragmentation;
    double energy;      /* per kW */
    double migration;   /* per migrated VM (scaled internally) */
    double waste;
    double active;      /* per active host */
    double balance;     /* WMRS balance term */
    uint64_t seed;
    uint64_t sa_iterations;
    uint32_t threads;
    uint32_t exact_max_vms;
    uint32_t exact_max_hosts;
    uint32_t pad;
} atlas_opt_weights;

typedef struct atlas_opt_metrics {
    uint64_t active_hosts;
    uint64_t placed_vms;
    uint64_t unplaced_vms;
    uint64_t migrations;
    double objective;
    double waste;
    double fragmentation;
    double energy_kw;
    double util_cpu, util_ram, util_storage, util_net, util_gpu, util_vram;
} atlas_opt_metrics;

typedef struct atlas_opt_plan {
    uint64_t n_vms;
    uint64_t n_hosts;
    uint64_t *vm_ids;     /* n_vms */
    int64_t  *host_of;    /* n_vms: index in the hosts array, -1 = unplaced */
    uint8_t  *moved;      /* n_vms: 1 when the host differs from current_host */
    atlas_opt_metrics metrics;
} atlas_opt_plan;

uint32_t atlas_opt_abi_version(void);
const char *atlas_opt_strategy_name(atlas_opt_strategy s);
void atlas_opt_default_weights(atlas_opt_weights *out);

int atlas_opt_plan_compute(const atlas_opt_host *hosts, uint64_t n_hosts,
                           const atlas_opt_vm *vms, uint64_t n_vms,
                           const atlas_opt_weights *w,
                           atlas_opt_strategy strategy,
                           atlas_opt_plan *plan,
                           char *errbuf, size_t errcap);

void atlas_opt_plan_free(atlas_opt_plan *plan);

/* Returns 0 when the plan is feasible; otherwise the number of violations found
 * (capacity, affinity, anti-affinity, NUMA, offline host, duplicate placement). */
int atlas_opt_validate(const atlas_opt_host *hosts, uint64_t n_hosts,
                       const atlas_opt_vm *vms, uint64_t n_vms,
                       const atlas_opt_plan *plan,
                       char *errbuf, size_t errcap);

#ifdef __cplusplus
}
#endif
#endif /* ATLAS_OPT_H_ */
