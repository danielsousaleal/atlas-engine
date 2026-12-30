#include "../bindings/atlas_opt.h"

#include <cmath>
#include <cstdio>
#include <cstring>
#include <vector>

static int passes = 0;
static int failures = 0;

#define CHECK(cond, name) do { if (!(cond)) { printf("FAIL %s (line %d)\n", name, __LINE__); failures++; } else { passes++; } } while (0)

static atlas_opt_host_t mk_host(uint64_t id, uint32_t threads, uint64_t ram_mb,
                                uint64_t storage_gb, uint64_t net_mbps,
                                uint32_t gpu, uint64_t vram_mb,
                                uint32_t numa_nodes = 1, uint8_t online = 1) {
    atlas_opt_host_t h;
    std::memset(&h, 0, sizeof(h));
    h.id = id;
    h.physical_cpus = threads / 2;
    h.threads = threads;
    h.ram_mb = ram_mb;
    h.storage_gb = storage_gb;
    h.net_mbps = net_mbps;
    h.gpu_count = gpu;
    h.vram_mb = vram_mb;
    h.numa_nodes = numa_nodes;
    h.failure_domain = (uint32_t)(id % 4);
    h.online = online;
    h.idle_watts = 60.0;
    h.peak_watts = 300.0;
    return h;
}

static atlas_opt_vm_t mk_vm(uint64_t id, uint32_t vcpu, uint64_t ram_mb,
                            uint64_t storage_gb = 100, uint64_t net_mbps = 1000,
                            uint32_t gpu = 0, uint64_t vram_mb = 0,
                            uint8_t overcommit = 0) {
    atlas_opt_vm_t v;
    std::memset(&v, 0, sizeof(v));
    v.id = id;
    v.tenant = (uint32_t)(id % 5);
    v.priority = 1;
    v.vcpu_max = vcpu;
    v.ram_max_mb = ram_mb;
    v.storage_gb = storage_gb;
    v.net_mbps = net_mbps;
    v.gpu = gpu;
    v.vram_mb = vram_mb;
    v.overcommit = overcommit;
    v.numa_node = -1;
    v.current_host = -1;
    return v;
}

static atlas_opt_metrics_t solve(const std::vector<atlas_opt_host_t> &hosts,
                                 const std::vector<atlas_opt_vm_t> &vms,
                                 uint32_t strategy,
                                 const atlas_opt_options_t *opts,
                                 atlas_opt_plan_t &plan,
                                 int *code_out = nullptr,
                                 char *err = nullptr,
                                 uint32_t err_cap = 0) {
    atlas_opt_metrics_t m;
    std::memset(&m, 0, sizeof(m));
    std::memset(&plan, 0, sizeof(plan));
    int rc = atlas_opt_solve(hosts.data(), (uint32_t)hosts.size(),
                             vms.data(), (uint32_t)vms.size(),
                             strategy, opts, &plan, &m, err, err_cap);
    if (code_out) *code_out = rc;
    return m;
}

static bool valid_assignment(const std::vector<atlas_opt_host_t> &hosts,
                             const std::vector<atlas_opt_vm_t> &vms,
                             const atlas_opt_plan_t &plan) {
    std::vector<double> used(hosts.size() * ATLAS_OPT_RESOURCES, 0.0);
    for (size_t i = 0; i < vms.size(); i++) {
        int32_t h = plan.assignment[i];
        if (h < 0) continue;
        if ((size_t)h >= hosts.size() || !hosts[(size_t)h].online) return false;
        double d[ATLAS_OPT_RESOURCES] = {
            (double)vms[i].vcpu_max / (vms[i].overcommit == 2 ? 2.0 : (vms[i].overcommit == 1 ? 1.25 : 1.0)),
            (double)vms[i].ram_max_mb / (vms[i].overcommit == 2 ? 1.5 : 1.0),
            (double)vms[i].storage_gb,
            (double)vms[i].net_mbps,
            (double)vms[i].gpu,
            (double)vms[i].vram_mb
        };
        for (uint32_t r = 0; r < ATLAS_OPT_RESOURCES; r++) {
            used[(size_t)h * ATLAS_OPT_RESOURCES + r] += d[r];
        }
    }
    for (size_t h = 0; h < hosts.size(); h++) {
        double cap[ATLAS_OPT_RESOURCES] = {
            (double)hosts[h].threads, (double)hosts[h].ram_mb,
            (double)hosts[h].storage_gb, (double)hosts[h].net_mbps,
            (double)hosts[h].gpu_count, (double)hosts[h].vram_mb
        };
        for (uint32_t r = 0; r < ATLAS_OPT_RESOURCES; r++) {
            if (used[h * ATLAS_OPT_RESOURCES + r] > cap[r] + 1e-6) return false;
        }
    }
    for (size_t i = 0; i < vms.size(); i++) {
        int32_t hi = plan.assignment[i];
        if (hi < 0) continue;
        for (uint32_t k = 0; k < vms[i].anti_len; k++) {
            uint32_t j = vms[i].anti[k];
            if (j < vms.size() && plan.assignment[j] == hi) return false;
        }
        for (uint32_t k = 0; k < vms[i].affinity_len; k++) {
            uint32_t j = vms[i].affinity[k];
            if (j < vms.size() && plan.assignment[j] != hi) return false;
        }
    }
    return true;
}

static void test_abi_and_defaults(void) {
    CHECK(atlas_opt_abi_version() == ATLAS_OPT_ABI_VERSION, "abi_version");
    CHECK(std::strcmp(atlas_opt_error_name(ATLAS_OPT_OK), "ok") == 0, "error_name_ok");
    atlas_opt_options_t o;
    std::memset(&o, 0, sizeof(o));
    atlas_opt_default_options(&o);
    CHECK(o.seed == 1 && o.sa_restarts == 4, "defaults_seed");
    CHECK(o.w_hosts == 10.0 && o.w_reject == 1000.0, "defaults_weights");
    CHECK(o.exact_max_vms == 12 && o.exact_max_hosts == 6, "defaults_exact");
    CHECK(o.w_res[0] > 0 && o.w_res[5] > 0, "defaults_res");
}

static void test_ffd_basic(void) {
    std::vector<atlas_opt_host_t> hosts = {
        mk_host(1, 16, 64 * 1024, 2000, 10000, 0, 0),
        mk_host(2, 16, 64 * 1024, 2000, 10000, 0, 0)
    };
    std::vector<atlas_opt_vm_t> vms;
    for (uint64_t i = 0; i < 4; i++) vms.push_back(mk_vm(i + 1, 4, 16 * 1024));
    atlas_opt_plan_t plan;
    atlas_opt_options_t o;
    atlas_opt_default_options(&o);
    int rc = 0;
    atlas_opt_metrics_t m = solve(hosts, vms, ATLAS_OPT_FFD, &o, plan, &rc);
    CHECK(rc == ATLAS_OPT_OK, "ffd_rc");
    CHECK(m.active_hosts == 1 && m.placed_vms == 4 && m.rejected_vms == 0, "ffd_packed");
    CHECK(m.cpu_utilization > 0.99 && m.cpu_utilization < 1.01, "ffd_cpu_util");
    CHECK(m.ram_utilization > 0.99 && m.ram_utilization < 1.01, "ffd_ram_util");
    CHECK(m.energy_watts > 60 && m.energy_watts < 302, "ffd_energy");
    CHECK(valid_assignment(hosts, vms, plan), "ffd_valid");
    for (int i = 0; i < 4; i++) CHECK(plan.assignment[i] == 0, "ffd_host0");
    atlas_opt_plan_free(&plan);
    CHECK(plan.assignment == nullptr, "plan_free");
}

static void test_bfd_prefers_tight(void) {
    std::vector<atlas_opt_host_t> hosts = {
        mk_host(1, 16, 128 * 1024, 4000, 10000, 0, 0),
        mk_host(2, 8, 64 * 1024, 2000, 10000, 0, 0)
    };
    std::vector<atlas_opt_vm_t> vms = {
        mk_vm(1, 4, 32 * 1024), mk_vm(2, 4, 32 * 1024)
    };
    atlas_opt_options_t o;
    atlas_opt_default_options(&o);
    atlas_opt_plan_t pffd, pbfd;
    int rc1 = 0, rc2 = 0;
    atlas_opt_metrics_t mf = solve(hosts, vms, ATLAS_OPT_FFD, &o, pffd, &rc1);
    atlas_opt_metrics_t mb = solve(hosts, vms, ATLAS_OPT_BFD, &o, pbfd, &rc2);
    CHECK(rc1 == ATLAS_OPT_OK && rc2 == ATLAS_OPT_OK, "bfd_rc");
    CHECK(pffd.assignment[0] == 0, "ffd_big_first");
    CHECK(pbfd.assignment[0] == 1 && pbfd.assignment[1] == 1, "bfd_tight_host");
    CHECK(mf.active_hosts == 1 && mb.active_hosts == 1, "bfd_active");
    CHECK(valid_assignment(hosts, vms, pbfd), "bfd_valid");
    atlas_opt_plan_free(&pffd);
    atlas_opt_plan_free(&pbfd);
}

static void test_rejection_insufficient(void) {
    std::vector<atlas_opt_host_t> hosts = {
        mk_host(1, 4, 16 * 1024, 1000, 5000, 0, 0)
    };
    std::vector<atlas_opt_vm_t> vms = {
        mk_vm(1, 4, 8 * 1024), mk_vm(2, 4, 8 * 1024)
    };
    atlas_opt_options_t o;
    atlas_opt_default_options(&o);
    atlas_opt_plan_t plan;
    int rc = 0;
    atlas_opt_metrics_t m = solve(hosts, vms, ATLAS_OPT_FFD, &o, plan, &rc);
    CHECK(rc == ATLAS_OPT_OK, "reject_rc");
    CHECK(m.placed_vms == 1 && m.rejected_vms == 1, "reject_counts");
    CHECK(plan.assignment[0] == 0 && plan.assignment[1] == -1, "reject_assign");
    CHECK(m.objective >= o.w_reject, "reject_penalty");
    atlas_opt_plan_free(&plan);
}

static void test_gpu_vram_constraint(void) {
    std::vector<atlas_opt_host_t> hosts = {
        mk_host(1, 32, 128 * 1024, 4000, 10000, 0, 0),
        mk_host(2, 32, 128 * 1024, 4000, 10000, 2, 16 * 1024)
    };
    std::vector<atlas_opt_vm_t> vms = {
        mk_vm(1, 4, 16 * 1024, 100, 1000, 1, 8000),
        mk_vm(2, 4, 16 * 1024, 100, 1000, 2, 20000)
    };
    atlas_opt_options_t o;
    atlas_opt_default_options(&o);
    atlas_opt_plan_t plan;
    int rc = 0;
    atlas_opt_metrics_t m = solve(hosts, vms, ATLAS_OPT_FFD, &o, plan, &rc);
    CHECK(rc == ATLAS_OPT_OK && m.placed_vms == 1 && m.rejected_vms == 1, "gpu_counts");
    CHECK(plan.assignment[0] == 1 && plan.assignment[1] == -1, "gpu_vram_reject");
    CHECK(m.gpu_utilization > 0.49 && m.gpu_utilization < 0.51, "gpu_util");
    CHECK(valid_assignment(hosts, vms, plan), "gpu_valid");
    atlas_opt_plan_free(&plan);
}

static void test_affinity(void) {
    std::vector<atlas_opt_host_t> hosts = {
        mk_host(1, 16, 64 * 1024, 2000, 10000, 0, 0),
        mk_host(2, 16, 64 * 1024, 2000, 10000, 0, 0)
    };
    std::vector<atlas_opt_vm_t> vms = {
        mk_vm(1, 4, 16 * 1024), mk_vm(2, 4, 16 * 1024), mk_vm(3, 4, 16 * 1024)
    };
    uint32_t a1[1] = { 1 };
    uint32_t a2[1] = { 0 };
    vms[0].affinity = a1; vms[0].affinity_len = 1;
    vms[1].affinity = a2; vms[1].affinity_len = 1;
    atlas_opt_options_t o;
    atlas_opt_default_options(&o);
    atlas_opt_plan_t plan;
    int rc = 0;
    atlas_opt_metrics_t m = solve(hosts, vms, ATLAS_OPT_BFD, &o, plan, &rc);
    CHECK(rc == ATLAS_OPT_OK && m.placed_vms == 3, "aff_rc");
    CHECK(plan.assignment[0] == plan.assignment[1], "aff_same_host");
    CHECK(plan.assignment[2] == plan.assignment[0], "aff_packed");
    CHECK(valid_assignment(hosts, vms, plan), "aff_valid");
    atlas_opt_plan_free(&plan);
}

static void test_anti_affinity(void) {
    std::vector<atlas_opt_host_t> hosts = {
        mk_host(1, 16, 64 * 1024, 2000, 10000, 0, 0),
        mk_host(2, 16, 64 * 1024, 2000, 10000, 0, 0)
    };
    std::vector<atlas_opt_vm_t> vms = {
        mk_vm(1, 4, 16 * 1024), mk_vm(2, 4, 16 * 1024)
    };
    uint32_t x1[1] = { 1 };
    uint32_t x2[1] = { 0 };
    vms[0].anti = x1; vms[0].anti_len = 1;
    vms[1].anti = x2; vms[1].anti_len = 1;
    atlas_opt_options_t o;
    atlas_opt_default_options(&o);
    for (int st = 0; st <= 3; st++) {
        atlas_opt_plan_t plan;
        int rc = 0;
        atlas_opt_metrics_t m = solve(hosts, vms, (uint32_t)st, &o, plan, &rc);
        CHECK(rc == ATLAS_OPT_OK && m.placed_vms == 2, "anti_placed");
        CHECK(plan.assignment[0] != plan.assignment[1], "anti_diff_host");
        CHECK(valid_assignment(hosts, vms, plan), "anti_valid");
        atlas_opt_plan_free(&plan);
    }
    std::vector<atlas_opt_host_t> one = { mk_host(1, 16, 64 * 1024, 2000, 10000, 0, 0) };
    atlas_opt_plan_t plan;
    int rc = 0;
    atlas_opt_metrics_t m = solve(one, vms, ATLAS_OPT_FFD, &o, plan, &rc);
    CHECK(rc == ATLAS_OPT_OK && m.placed_vms == 1 && m.rejected_vms == 1, "anti_one_host");
    CHECK(valid_assignment(one, vms, plan), "anti_one_valid");
    atlas_opt_plan_free(&plan);
}

static void test_anti_inside_affinity_invalid(void) {
    std::vector<atlas_opt_host_t> hosts = { mk_host(1, 16, 64 * 1024, 2000, 10000, 0, 0) };
    std::vector<atlas_opt_vm_t> vms = { mk_vm(1, 4, 16 * 1024), mk_vm(2, 4, 16 * 1024) };
    uint32_t a[1] = { 1 };
    uint32_t x[1] = { 0 };
    vms[0].affinity = a; vms[0].affinity_len = 1;
    vms[1].anti = x; vms[1].anti_len = 1;
    atlas_opt_plan_t plan;
    int rc = 0;
    char err[128];
    atlas_opt_metrics_t m = solve(hosts, vms, ATLAS_OPT_FFD, nullptr, plan, &rc, err, sizeof(err));
    CHECK(rc == ATLAS_OPT_ERR_INVALID, "contradiction_invalid");
    CHECK(m.error_code == ATLAS_OPT_ERR_INVALID, "contradiction_code");
    CHECK(std::strstr(err, "affinity") != nullptr, "contradiction_msg");
    atlas_opt_plan_free(&plan);
}

static void test_numa_strict(void) {
    std::vector<atlas_opt_host_t> hosts = {
        mk_host(1, 16, 64 * 1024, 2000, 10000, 0, 0, 2)
    };
    std::vector<atlas_opt_vm_t> vms;
    for (uint64_t i = 0; i < 3; i++) {
        atlas_opt_vm_t v = mk_vm(i + 1, 6, 24 * 1024);
        v.numa_strict = 1;
        v.numa_node = (i < 2) ? 0 : 1;
        vms.push_back(v);
    }
    atlas_opt_options_t o;
    atlas_opt_default_options(&o);
    atlas_opt_plan_t plan;
    int rc = 0;
    atlas_opt_metrics_t m = solve(hosts, vms, ATLAS_OPT_FFD, &o, plan, &rc);
    CHECK(rc == ATLAS_OPT_OK, "numa_rc");
    CHECK(m.placed_vms == 2 && m.rejected_vms == 1, "numa_node_limit");
    CHECK(plan.assignment[0] == 0 && plan.assignment[2] == 0 && plan.assignment[1] == -1,
          "numa_nodes_split");
    atlas_opt_plan_free(&plan);
    atlas_opt_vm_t big = mk_vm(10, 10, 24 * 1024);
    big.numa_strict = 1;
    big.numa_node = 0;
    std::vector<atlas_opt_vm_t> v2 = { big };
    int rc2 = 0;
    atlas_opt_metrics_t m2 = solve(hosts, v2, ATLAS_OPT_FFD, &o, plan, &rc2);
    CHECK(rc2 == ATLAS_OPT_OK && m2.rejected_vms == 1, "numa_cap_reject");
    atlas_opt_plan_free(&plan);
}

static void test_overcommit_accounting(void) {
    std::vector<atlas_opt_host_t> hosts = { mk_host(1, 8, 64 * 1024, 2000, 10000, 0, 0) };
    std::vector<atlas_opt_vm_t> vms = {
        mk_vm(1, 8, 32 * 1024, 100, 1000, 0, 0, 2),
        mk_vm(2, 8, 32 * 1024, 100, 1000, 0, 0, 2)
    };
    atlas_opt_options_t o;
    atlas_opt_default_options(&o);
    atlas_opt_plan_t plan;
    int rc = 0;
    atlas_opt_metrics_t m = solve(hosts, vms, ATLAS_OPT_FFD, &o, plan, &rc);
    CHECK(rc == ATLAS_OPT_OK && m.placed_vms == 2, "overcommit_two_place");
    CHECK(plan.assignment[0] == 0 && plan.assignment[1] == 0, "overcommit_same_host");
    atlas_opt_plan_free(&plan);
    for (auto &v : vms) v.overcommit = 0;
    int rc2 = 0;
    atlas_opt_metrics_t m2 = solve(hosts, vms, ATLAS_OPT_FFD, &o, plan, &rc2);
    CHECK(rc2 == ATLAS_OPT_OK && m2.placed_vms == 1 && m2.rejected_vms == 1, "overcommit_none_one");
    atlas_opt_plan_free(&plan);
}

static void test_weighted_strategy(void) {
    std::vector<atlas_opt_host_t> hosts = {
        mk_host(1, 32, 128 * 1024, 4000, 20000, 1, 16000),
        mk_host(2, 64, 256 * 1024, 8000, 40000, 0, 0),
        mk_host(3, 16, 64 * 1024, 2000, 10000, 0, 0)
    };
    std::vector<atlas_opt_vm_t> vms;
    for (uint64_t i = 0; i < 12; i++) {
        vms.push_back(mk_vm(i + 1, 4, 16 * 1024));
    }
    atlas_opt_options_t o;
    atlas_opt_default_options(&o);
    atlas_opt_plan_t plan;
    int rc = 0;
    atlas_opt_metrics_t m = solve(hosts, vms, ATLAS_OPT_WEIGHTED, &o, plan, &rc);
    CHECK(rc == ATLAS_OPT_OK && m.placed_vms == 12, "weighted_rc");
    CHECK(m.active_hosts >= 1 && m.active_hosts <= 2, "weighted_active");
    CHECK(valid_assignment(hosts, vms, plan), "weighted_valid");
    CHECK(m.waste > 0 && m.fragmentation >= 0 && m.fragmentation <= 1, "weighted_metrics");
    CHECK(m.objective > 0 && std::isfinite(m.objective), "weighted_objective");
    atlas_opt_plan_free(&plan);
}

static void test_sa_consolidation(void) {
    std::vector<atlas_opt_host_t> hosts;
    for (int i = 0; i < 4; i++) hosts.push_back(mk_host((uint64_t)i + 1, 32, 128 * 1024, 4000, 20000, 0, 0));
    std::vector<atlas_opt_vm_t> vms;
    for (int i = 0; i < 8; i++) {
        atlas_opt_vm_t v = mk_vm((uint64_t)i + 1, 4, 16 * 1024);
        v.current_host = i % 4;
        vms.push_back(v);
    }
    atlas_opt_options_t o;
    atlas_opt_default_options(&o);
    o.max_iters = 50000;
    o.sa_restarts = 2;
    o.threads = 2;
    atlas_opt_plan_t plan;
    int rc = 0;
    atlas_opt_metrics_t m = solve(hosts, vms, ATLAS_OPT_SIMULATED_ANNEALING, &o, plan, &rc);
    CHECK(rc == ATLAS_OPT_OK, "sa_rc");
    CHECK(m.placed_vms == 8 && m.rejected_vms == 0, "sa_placed");
    CHECK(m.active_hosts < 4, "sa_consolidated");
    CHECK(m.active_hosts <= 2, "sa_consolidated_two");
    CHECK(m.migrations > 0, "sa_migrations");
    CHECK(valid_assignment(hosts, vms, plan), "sa_valid");
    CHECK(m.states_evaluated > 0 && m.iterations > 0, "sa_counters");
    atlas_opt_plan_free(&plan);
}

static void test_sa_no_unnecessary_migration(void) {
    std::vector<atlas_opt_host_t> hosts = {
        mk_host(1, 32, 128 * 1024, 4000, 20000, 0, 0),
        mk_host(2, 32, 128 * 1024, 4000, 20000, 0, 0)
    };
    std::vector<atlas_opt_vm_t> vms;
    for (int i = 0; i < 4; i++) {
        atlas_opt_vm_t v = mk_vm((uint64_t)i + 1, 4, 16 * 1024);
        v.current_host = 0;
        vms.push_back(v);
    }
    atlas_opt_options_t o;
    atlas_opt_default_options(&o);
    o.max_iters = 20000;
    o.sa_restarts = 2;
    atlas_opt_plan_t plan;
    int rc = 0;
    atlas_opt_metrics_t m = solve(hosts, vms, ATLAS_OPT_SIMULATED_ANNEALING, &o, plan, &rc);
    CHECK(rc == ATLAS_OPT_OK, "sa_stable_rc");
    CHECK(m.migrations == 0, "sa_no_migration");
    CHECK(m.active_hosts == 1, "sa_stable_active");
    for (int i = 0; i < 4; i++) CHECK(plan.assignment[i] == 0, "sa_stable_assign");
    atlas_opt_plan_free(&plan);
}

static void test_sa_parallel_determinism(void) {
    std::vector<atlas_opt_host_t> hosts;
    for (int i = 0; i < 3; i++) hosts.push_back(mk_host((uint64_t)i + 1, 16, 64 * 1024, 2000, 10000, 0, 0));
    std::vector<atlas_opt_vm_t> vms;
    for (int i = 0; i < 9; i++) {
        atlas_opt_vm_t v = mk_vm((uint64_t)i + 1, 3, 12 * 1024);
        v.current_host = i % 3;
        vms.push_back(v);
    }
    atlas_opt_options_t o1, o2;
    atlas_opt_default_options(&o1);
    atlas_opt_default_options(&o2);
    o1.seed = 42; o2.seed = 42;
    o1.max_iters = 8000; o2.max_iters = 8000;
    o1.sa_restarts = 4; o2.sa_restarts = 4;
    o1.threads = 1; o2.threads = 4;
    atlas_opt_plan_t p1, p2;
    int rc1 = 0, rc2 = 0;
    atlas_opt_metrics_t m1 = solve(hosts, vms, ATLAS_OPT_SIMULATED_ANNEALING, &o1, p1, &rc1);
    atlas_opt_metrics_t m2 = solve(hosts, vms, ATLAS_OPT_SIMULATED_ANNEALING, &o2, p2, &rc2);
    CHECK(rc1 == ATLAS_OPT_OK && rc2 == ATLAS_OPT_OK, "sa_par_rc");
    CHECK(m1.threads_used == 1 && m2.threads_used >= 1 && m2.threads_used <= 12, "sa_threads_metric");
    CHECK(std::fabs(m1.objective - m2.objective) < 1e-6, "sa_parallel_equal_objective");
    bool same = true;
    for (int i = 0; i < 9; i++) if (p1.assignment[i] != p2.assignment[i]) same = false;
    CHECK(same, "sa_parallel_equal_plan");
    CHECK(valid_assignment(hosts, vms, p2), "sa_par_valid");
    atlas_opt_plan_free(&p1);
    atlas_opt_plan_free(&p2);
}

static void test_exact_small_is_optimal(void) {
    std::vector<atlas_opt_host_t> hosts = {
        mk_host(1, 12, 48 * 1024, 1500, 8000, 0, 0),
        mk_host(2, 8, 32 * 1024, 1000, 5000, 1, 8000),
        mk_host(3, 6, 24 * 1024, 800, 4000, 0, 0)
    };
    std::vector<atlas_opt_vm_t> vms;
    std::vector<uint32_t> anti;
    for (int i = 0; i < 7; i++) {
        atlas_opt_vm_t v = mk_vm((uint64_t)i + 1, (uint32_t)(2 + (i % 2)), 8 * 1024 + (uint64_t)(i % 3) * 1024);
        v.current_host = (i < 4) ? (i % 2) : -1;
        vms.push_back(v);
    }
    uint32_t anti_pair[1] = { 6 };
    vms[5].anti = anti_pair;
    vms[5].anti_len = 1;
    uint32_t anti_pair2[1] = { 5 };
    vms[6].anti = anti_pair2;
    vms[6].anti_len = 1;
    atlas_opt_options_t o;
    atlas_opt_default_options(&o);
    o.exact_node_limit = 2000000;
    atlas_opt_plan_t pexact;
    int rc = 0;
    atlas_opt_metrics_t mexact = solve(hosts, vms, ATLAS_OPT_EXACT, &o, pexact, &rc);
    CHECK(rc == ATLAS_OPT_OK, "exact_rc");
    CHECK(mexact.exact_proven == 1 && mexact.exact_hit_limit == 0, "exact_proven");
    CHECK(valid_assignment(hosts, vms, pexact), "exact_valid");
    for (int st = 0; st <= 3; st++) {
        atlas_opt_plan_t p;
        int r = 0;
        atlas_opt_metrics_t m = solve(hosts, vms, (uint32_t)st, &o, p, &r);
        CHECK(r == ATLAS_OPT_OK, "heuristic_rc");
        CHECK(m.objective >= mexact.objective - 1e-6, "heuristic_not_better_than_opt");
        atlas_opt_plan_free(&p);
    }
    atlas_opt_plan_free(&pexact);
}

static void test_exact_limits_and_hit_limit(void) {
    std::vector<atlas_opt_host_t> many_hosts;
    for (int i = 0; i < 8; i++) many_hosts.push_back(mk_host((uint64_t)i + 1, 8, 32 * 1024, 1000, 5000, 0, 0));
    std::vector<atlas_opt_vm_t> vms = { mk_vm(1, 2, 4 * 1024) };
    atlas_opt_options_t o;
    atlas_opt_default_options(&o);
    atlas_opt_plan_t plan;
    int rc = 0;
    atlas_opt_metrics_t m = solve(many_hosts, vms, ATLAS_OPT_EXACT, &o, plan, &rc);
    CHECK(rc == ATLAS_OPT_ERR_UNSUPPORTED && m.error_code == ATLAS_OPT_ERR_UNSUPPORTED, "exact_host_limit");
    atlas_opt_plan_free(&plan);

    std::vector<atlas_opt_host_t> hosts = {
        mk_host(1, 10, 40 * 1024, 1000, 5000, 0, 0),
        mk_host(2, 10, 40 * 1024, 1000, 5000, 0, 0),
        mk_host(3, 10, 40 * 1024, 1000, 5000, 0, 0)
    };
    std::vector<atlas_opt_vm_t> vlist;
    for (int i = 0; i < 6; i++) vlist.push_back(mk_vm((uint64_t)i + 1, 2, 8 * 1024));
    o.exact_node_limit = 20;
    int rc2 = 0;
    atlas_opt_metrics_t m2 = solve(hosts, vlist, ATLAS_OPT_EXACT, &o, plan, &rc2);
    CHECK(rc2 == ATLAS_OPT_OK, "exact_limit_rc");
    CHECK(m2.exact_hit_limit == 1 && m2.exact_proven == 0, "exact_hit_limit_flag");
    CHECK(valid_assignment(hosts, vlist, plan), "exact_limit_valid");
    atlas_opt_plan_free(&plan);
}

static void test_invalid_inputs(void) {
    atlas_opt_metrics_t m;
    atlas_opt_plan_t plan;
    char err[128];
    int rc = atlas_opt_solve(nullptr, 1, nullptr, 0, ATLAS_OPT_FFD, nullptr, &plan, &m, err, sizeof(err));
    CHECK(rc == ATLAS_OPT_ERR_NULL && m.error_code == ATLAS_OPT_ERR_NULL, "null_hosts");
    atlas_opt_host_t host = mk_host(1, 8, 32 * 1024, 1000, 5000, 0, 0);
    atlas_opt_vm_t vm = mk_vm(1, 2, 4 * 1024);
    rc = atlas_opt_solve(&host, 1, &vm, 1, 99, nullptr, &plan, &m, err, sizeof(err));
    CHECK(rc == ATLAS_OPT_ERR_INVALID, "bad_strategy");
    rc = atlas_opt_solve(&host, 1, &vm, 1, ATLAS_OPT_FFD, nullptr, nullptr, &m, err, sizeof(err));
    CHECK(rc == ATLAS_OPT_ERR_NULL, "null_plan");
    atlas_opt_vm_t bad = vm;
    uint32_t badref[1] = { 5 };
    bad.affinity = badref; bad.affinity_len = 1;
    rc = atlas_opt_solve(&host, 1, &bad, 1, ATLAS_OPT_FFD, nullptr, &plan, &m, err, sizeof(err));
    CHECK(rc == ATLAS_OPT_ERR_INVALID && std::strstr(err, "affinity") != nullptr, "bad_affinity_index");
    bad = vm;
    uint32_t selfref[1] = { 0 };
    bad.anti = selfref; bad.anti_len = 1;
    rc = atlas_opt_solve(&host, 1, &bad, 1, ATLAS_OPT_FFD, nullptr, &plan, &m, err, sizeof(err));
    CHECK(rc == ATLAS_OPT_ERR_INVALID, "self_anti");
    bad = vm;
    bad.current_host = 5;
    rc = atlas_opt_solve(&host, 1, &bad, 1, ATLAS_OPT_FFD, nullptr, &plan, &m, err, sizeof(err));
    CHECK(rc == ATLAS_OPT_ERR_INVALID, "bad_current_host");
    atlas_opt_options_t o;
    atlas_opt_default_options(&o);
    o.w_hosts = -1.0;
    rc = atlas_opt_solve(&host, 1, &vm, 1, ATLAS_OPT_FFD, &o, &plan, &m, err, sizeof(err));
    CHECK(rc == ATLAS_OPT_ERR_INVALID, "negative_weight");
    atlas_opt_plan_free(&plan);
}

static void test_empty_and_all_offline(void) {
    atlas_opt_options_t o;
    atlas_opt_default_options(&o);
    atlas_opt_host_t host = mk_host(1, 8, 32 * 1024, 1000, 5000, 0, 0, 1, 0);
    atlas_opt_vm_t vm = mk_vm(1, 2, 4 * 1024);
    atlas_opt_plan_t plan;
    atlas_opt_metrics_t m;
    plan.assignment = nullptr;
    int rc = atlas_opt_solve(&host, 1, nullptr, 0, ATLAS_OPT_FFD, &o, &plan, &m, nullptr, 0);
    CHECK(rc == ATLAS_OPT_OK && m.placed_vms == 0 && m.rejected_vms == 0 && plan.assignment == nullptr, "zero_vms");
    atlas_opt_plan_free(&plan);
    rc = atlas_opt_solve(&host, 1, &vm, 1, ATLAS_OPT_FFD, &o, &plan, &m, nullptr, 0);
    CHECK(rc == ATLAS_OPT_OK && m.rejected_vms == 1 && plan.assignment[0] == -1, "offline_reject");
    atlas_opt_plan_free(&plan);
    rc = atlas_opt_solve(nullptr, 0, &vm, 1, ATLAS_OPT_FFD, &o, &plan, &m, nullptr, 0);
    CHECK(rc == ATLAS_OPT_OK && m.rejected_vms == 1 && m.active_hosts == 0, "no_hosts");
    atlas_opt_plan_free(&plan);
}

static void test_sa_respects_anti_and_numa(void) {
    std::vector<atlas_opt_host_t> hosts = {
        mk_host(1, 16, 64 * 1024, 2000, 10000, 0, 0, 2),
        mk_host(2, 16, 64 * 1024, 2000, 10000, 0, 0, 2)
    };
    std::vector<atlas_opt_vm_t> vms;
    for (int i = 0; i < 4; i++) {
        atlas_opt_vm_t v = mk_vm((uint64_t)i + 1, 4, 16 * 1024);
        v.current_host = i % 2;
        vms.push_back(v);
    }
    vms[0].numa_strict = 1; vms[0].numa_node = 0;
    vms[1].numa_strict = 1; vms[1].numa_node = 1;
    uint32_t a1[1] = { 1 }, a2[1] = { 0 };
    vms[0].anti = a1; vms[0].anti_len = 1;
    vms[1].anti = a2; vms[1].anti_len = 1;
    atlas_opt_options_t o;
    atlas_opt_default_options(&o);
    o.max_iters = 30000;
    o.sa_restarts = 3;
    atlas_opt_plan_t plan;
    int rc = 0;
    atlas_opt_metrics_t m = solve(hosts, vms, ATLAS_OPT_SIMULATED_ANNEALING, &o, plan, &rc);
    CHECK(rc == ATLAS_OPT_OK && m.placed_vms == 4, "sa_constraints_placed");
    CHECK(plan.assignment[0] != plan.assignment[1], "sa_anti_respected");
    CHECK(valid_assignment(hosts, vms, plan), "sa_constraints_valid");
    atlas_opt_plan_free(&plan);
}

static void test_parallel_thread_cap(void) {
    std::vector<atlas_opt_host_t> hosts;
    for (int i = 0; i < 2; i++) hosts.push_back(mk_host((uint64_t)i + 1, 16, 64 * 1024, 2000, 10000, 0, 0));
    std::vector<atlas_opt_vm_t> vms;
    for (int i = 0; i < 4; i++) vms.push_back(mk_vm((uint64_t)i + 1, 2, 8 * 1024));
    atlas_opt_options_t o;
    atlas_opt_default_options(&o);
    o.max_iters = 2000;
    o.sa_restarts = 20;
    o.threads = 64;
    atlas_opt_plan_t plan;
    int rc = 0;
    atlas_opt_metrics_t m = solve(hosts, vms, ATLAS_OPT_SIMULATED_ANNEALING, &o, plan, &rc);
    CHECK(rc == ATLAS_OPT_OK && m.threads_used <= 12, "thread_cap_12");
    CHECK(m.threads_used >= 1, "thread_cap_min");
    atlas_opt_plan_free(&plan);
}

static void test_fragmentation_and_waste_metrics(void) {
    std::vector<atlas_opt_host_t> hosts = {
        mk_host(1, 16, 64 * 1024, 2000, 10000, 0, 0),
        mk_host(2, 16, 64 * 1024, 2000, 10000, 0, 0),
        mk_host(3, 16, 64 * 1024, 2000, 10000, 0, 0),
        mk_host(4, 16, 64 * 1024, 2000, 10000, 0, 0)
    };
    std::vector<atlas_opt_vm_t> vms;
    for (int i = 0; i < 8; i++) {
        atlas_opt_vm_t v = mk_vm((uint64_t)i + 1, 4, 16 * 1024);
        vms.push_back(v);
    }
    atlas_opt_options_t o;
    atlas_opt_default_options(&o);
    atlas_opt_plan_t plan;
    int rc = 0;
    atlas_opt_metrics_t m = solve(hosts, vms, ATLAS_OPT_FFD, &o, plan, &rc);
    CHECK(rc == ATLAS_OPT_OK, "metrics_rc");
    CHECK(m.fragmentation > 0 && m.fragmentation <= 1, "metrics_frag");
    CHECK(m.waste > 0, "metrics_waste");
    CHECK(m.energy_watts >= 60.0 && m.energy_watts <= 4 * 300.0, "metrics_energy");
    CHECK(m.migrations == 0, "ffd_unplaced_no_migrations");
    CHECK(m.threads_used == 1 && m.states_evaluated == 8, "metrics_counters");
    atlas_opt_plan_free(&plan);
    for (auto &v : vms) v.current_host = 3;
    int rc2 = 0;
    atlas_opt_metrics_t m2 = solve(hosts, vms, ATLAS_OPT_FFD, &o, plan, &rc2);
    CHECK(rc2 == ATLAS_OPT_OK && m2.migrations == 8, "ffd_migration_count");
    CHECK(m2.migration_cost > 0, "ffd_migration_cost");
    atlas_opt_plan_free(&plan);
}

int main(void) {
    test_abi_and_defaults();
    test_ffd_basic();
    test_bfd_prefers_tight();
    test_rejection_insufficient();
    test_gpu_vram_constraint();
    test_affinity();
    test_anti_affinity();
    test_anti_inside_affinity_invalid();
    test_numa_strict();
    test_overcommit_accounting();
    test_weighted_strategy();
    test_sa_consolidation();
    test_sa_no_unnecessary_migration();
    test_sa_parallel_determinism();
    test_exact_small_is_optimal();
    test_exact_limits_and_hit_limit();
    test_invalid_inputs();
    test_empty_and_all_offline();
    test_sa_respects_anti_and_numa();
    test_parallel_thread_cap();
    test_fragmentation_and_waste_metrics();
    printf("atlas_opt_tests: %d passed, %d failed\n", passes, failures);
    return failures == 0 ? 0 : 1;
}
