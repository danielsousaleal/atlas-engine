// Unit and differential tests for the ATLAS C++23 placement optimizer.
#include "atlas_opt.h"

#include <algorithm>
#include <array>
#include <cmath>
#include <cstdio>
#include <cstring>
#include <random>
#include <vector>

static int g_pass = 0, g_fail = 0;

#define CHECK(cond)                                                              \
    do {                                                                         \
        if (!(cond)) {                                                           \
            std::fprintf(stderr, "FAIL %s:%d: %s\n", __FILE__, __LINE__, #cond); \
            return 1;                                                            \
        }                                                                        \
    } while (0)

static atlas_opt_host mkhost(uint64_t id, uint64_t cpu, uint64_t ram, uint64_t sto = 1000,
                             uint64_t net = 10000, uint32_t gpus = 0, uint64_t vram = 0, uint32_t numa = 1,
                             uint32_t idle = 100, uint32_t peak = 300) {
    atlas_opt_host h{};
    h.id = id;
    h.cpu = cpu;
    h.ram_mb = ram;
    h.storage_gb = sto;
    h.net_mbps = net;
    h.gpus = gpus;
    h.vram_mb = vram;
    h.numa_nodes = numa;
    h.online = 1;
    h.power_idle_w = idle;
    h.power_peak_w = peak;
    h.cpus_phys = (uint32_t)(cpu ? cpu : 1);
    return h;
}

static atlas_opt_vm mkvm(uint64_t id, uint64_t cpu, uint64_t ram, uint64_t sto = 10, uint64_t net = 100,
                         uint32_t gpus = 0, uint64_t vram = 0) {
    atlas_opt_vm v{};
    v.id = id;
    v.cpu_min = cpu;
    v.cpu_max = cpu;
    v.ram_min_mb = ram;
    v.ram_max_mb = ram;
    v.storage_gb = sto;
    v.net_mbps = net;
    v.gpus = gpus;
    v.vram_mb = vram;
    v.current_host = ATLAS_OPT_HOST_NONE;
    return v;
}

static atlas_opt_weights defaults() {
    atlas_opt_weights w{};
    atlas_opt_default_weights(&w);
    return w;
}

static int compute(const std::vector<atlas_opt_host> &hs, const std::vector<atlas_opt_vm> &vs,
                   const atlas_opt_weights &w, atlas_opt_strategy st, atlas_opt_plan &plan) {
    char err[256] = {0};
    int rc = atlas_opt_plan_compute(hs.data(), hs.size(), vs.data(), vs.size(), &w, st, &plan, err, sizeof(err));
    if (rc != 0) std::fprintf(stderr, "compute rc=%d err=%s\n", rc, err);
    return rc;
}

static int validate(const std::vector<atlas_opt_host> &hs, const std::vector<atlas_opt_vm> &vs,
                    const atlas_opt_plan &plan) {
    char err[256] = {0};
    int rc = atlas_opt_validate(hs.data(), hs.size(), vs.data(), vs.size(), &plan, err, sizeof(err));
    if (rc != 0) std::fprintf(stderr, "validate rc=%d err=%s\n", rc, err);
    return rc;
}

static int t_abi(void) {
    CHECK(atlas_opt_abi_version() == 1u);
    CHECK(std::strcmp(atlas_opt_strategy_name(ATLAS_OPT_FFD), "ffd") == 0);
    CHECK(std::strcmp(atlas_opt_strategy_name(ATLAS_OPT_EXACT), "exact") == 0);
    CHECK(std::strcmp(atlas_opt_strategy_name((atlas_opt_strategy)99), "unknown") == 0);
    atlas_opt_weights w{};
    atlas_opt_default_weights(&w);
    CHECK(w.cpu > 0.0 && w.sa_iterations == 0 && w.exact_max_vms == 8);
    atlas_opt_default_weights(nullptr);
    return 0;
}

static int t_empty(void) {
    std::vector<atlas_opt_host> hs{mkhost(1, 8, 1024)};
    std::vector<atlas_opt_vm> vs;
    atlas_opt_weights w = defaults();
    atlas_opt_plan plan{};
    CHECK(compute(hs, vs, w, ATLAS_OPT_FFD, plan) == 0);
    CHECK(plan.n_vms == 0);
    CHECK(plan.metrics.placed_vms == 0);
    atlas_opt_plan_free(&plan);
    std::vector<atlas_opt_host> hs2;
    std::vector<atlas_opt_vm> vs2{mkvm(1, 1, 64)};
    CHECK(compute(hs2, vs2, w, ATLAS_OPT_FFD, plan) == 0);
    CHECK(plan.metrics.unplaced_vms == 1);
    atlas_opt_plan_free(&plan);
    return 0;
}

static int t_ffd_basic(void) {
    std::vector<atlas_opt_host> hs{mkhost(1, 16, 65536), mkhost(2, 16, 65536), mkhost(3, 16, 65536)};
    std::vector<atlas_opt_vm> vs;
    for (int i = 0; i < 4; i++) vs.push_back(mkvm((uint64_t)i + 1, 8, 32768));
    atlas_opt_weights w = defaults();
    atlas_opt_plan plan{};
    CHECK(compute(hs, vs, w, ATLAS_OPT_FFD, plan) == 0);
    CHECK(validate(hs, vs, plan) == 0);
    CHECK(plan.metrics.placed_vms == 4);
    CHECK(plan.metrics.active_hosts == 2);
    CHECK(plan.metrics.util_cpu > 0.999 && plan.metrics.util_cpu < 1.001);
    atlas_opt_plan_free(&plan);
    return 0;
}

static int t_bfd_beats_ffd(void) {
    std::vector<atlas_opt_host> hs{mkhost(1, 6, 65536), mkhost(2, 4, 65536)};
    std::vector<atlas_opt_vm> vs{mkvm(1, 4, 1024), mkvm(2, 3, 1024), mkvm(3, 3, 1024)};
    atlas_opt_weights w = defaults();
    atlas_opt_plan pf{}, pb{};
    CHECK(compute(hs, vs, w, ATLAS_OPT_FFD, pf) == 0);
    CHECK(compute(hs, vs, w, ATLAS_OPT_BFD, pb) == 0);
    CHECK(validate(hs, vs, pf) == 0);
    CHECK(validate(hs, vs, pb) == 0);
    CHECK(pf.metrics.placed_vms == 2);
    CHECK(pb.metrics.placed_vms == 3);
    CHECK(pb.metrics.active_hosts == 2);
    atlas_opt_plan_free(&pf);
    atlas_opt_plan_free(&pb);
    return 0;
}

static int t_wmrs_prefers_energy(void) {
    std::vector<atlas_opt_host> hs{mkhost(1, 16, 65536, 1000, 10000, 0, 0, 1, 900, 1200),
                                   mkhost(2, 16, 65536, 1000, 10000, 0, 0, 1, 100, 300)};
    std::vector<atlas_opt_vm> vs{mkvm(1, 8, 16384)};
    atlas_opt_weights w = defaults();
    w.energy = 10.0;  // make energy dominate
    atlas_opt_plan plan{};
    CHECK(compute(hs, vs, w, ATLAS_OPT_WMRS, plan) == 0);
    CHECK(validate(hs, vs, plan) == 0);
    CHECK(plan.host_of[0] == 1);  // host 2 has lower power draw
    atlas_opt_plan_free(&plan);
    return 0;
}

static int t_affinity(void) {
    std::vector<atlas_opt_host> hs{mkhost(1, 16, 65536), mkhost(2, 16, 65536)};
    std::vector<atlas_opt_vm> vs{mkvm(1, 4, 1024), mkvm(2, 4, 1024)};
    vs[0].affinity_group = 7;
    vs[1].affinity_group = 7;
    atlas_opt_weights w = defaults();
    atlas_opt_plan plan{};
    CHECK(compute(hs, vs, w, ATLAS_OPT_FFD, plan) == 0);
    CHECK(validate(hs, vs, plan) == 0);
    CHECK(plan.host_of[0] >= 0 && plan.host_of[0] == plan.host_of[1]);
    atlas_opt_plan_free(&plan);
    return 0;
}

static int t_anti_affinity(void) {
    std::vector<atlas_opt_host> hs{mkhost(1, 32, 65536)};
    std::vector<atlas_opt_vm> vs{mkvm(1, 4, 1024), mkvm(2, 4, 1024)};
    vs[0].anti_affinity_group = 3;
    vs[1].anti_affinity_group = 3;
    atlas_opt_weights w = defaults();
    atlas_opt_plan plan{};
    CHECK(compute(hs, vs, w, ATLAS_OPT_FFD, plan) == 0);
    CHECK(validate(hs, vs, plan) == 0);
    CHECK(plan.metrics.placed_vms == 1);
    atlas_opt_plan_free(&plan);
    /* with two hosts both fit and stay apart */
    hs.push_back(mkhost(2, 32, 65536));
    CHECK(compute(hs, vs, w, ATLAS_OPT_FFD, plan) == 0);
    CHECK(validate(hs, vs, plan) == 0);
    CHECK(plan.metrics.placed_vms == 2);
    CHECK(plan.host_of[0] != plan.host_of[1]);
    atlas_opt_plan_free(&plan);
    return 0;
}

static int t_numa_strict(void) {
    std::vector<atlas_opt_host> hs{mkhost(1, 64, 65536, 1000, 10000, 0, 0, 2), mkhost(2, 64, 65536, 1000, 10000, 0, 0, 1)};
    std::vector<atlas_opt_vm> vs{mkvm(1, 40, 16384)};
    vs[0].numa_strict = 1;  // 40 vCPU does not fit in a 32-vCPU NUMA node
    atlas_opt_weights w = defaults();
    atlas_opt_plan plan{};
    CHECK(compute(hs, vs, w, ATLAS_OPT_FFD, plan) == 0);
    CHECK(plan.host_of[0] == 1);  // host 1 has one node, where 40 fits the whole host
    CHECK(validate(hs, vs, plan) == 0);
    atlas_opt_plan_free(&plan);
    return 0;
}

static int t_overcommit(void) {
    std::vector<atlas_opt_host> hs{mkhost(1, 8, 16384)};
    std::vector<atlas_opt_vm> vs{mkvm(1, 4, 8192)};
    vs[0].cpu_max = 8;
    vs[0].ram_max_mb = 16384;
    atlas_opt_weights w = defaults();
    atlas_opt_plan p1{}, p2{};
    vs[0].overcommit = 0;  // reserve max: 8 cpu / 16 GiB fits exactly
    CHECK(compute(hs, vs, w, ATLAS_OPT_FFD, p1) == 0);
    CHECK(p1.metrics.placed_vms == 1);
    vs[0].overcommit = 3;  // burst allowed: reserve min (4 cpu / 8 GiB)
    CHECK(compute(hs, vs, w, ATLAS_OPT_FFD, p2) == 0);
    CHECK(p2.metrics.placed_vms == 1);
    atlas_opt_plan_free(&p1);
    atlas_opt_plan_free(&p2);
    return 0;
}

static int t_unplaced_when_full(void) {
    std::vector<atlas_opt_host> hs{mkhost(1, 8, 16384)};
    std::vector<atlas_opt_vm> vs{mkvm(1, 8, 16384), mkvm(2, 8, 16384)};
    atlas_opt_weights w = defaults();
    atlas_opt_plan plan{};
    CHECK(compute(hs, vs, w, ATLAS_OPT_FFD, plan) == 0);
    CHECK(plan.metrics.placed_vms == 1);
    CHECK(plan.metrics.unplaced_vms == 1);
    CHECK(validate(hs, vs, plan) == 0);
    atlas_opt_plan_free(&plan);
    return 0;
}

static int t_validate_detects_violation(void) {
    std::vector<atlas_opt_host> hs{mkhost(1, 8, 16384), mkhost(2, 8, 16384)};
    std::vector<atlas_opt_vm> vs{mkvm(1, 8, 16384), mkvm(2, 8, 16384)};
    atlas_opt_weights w = defaults();
    atlas_opt_plan plan{};
    CHECK(compute(hs, vs, w, ATLAS_OPT_FFD, plan) == 0);
    CHECK(validate(hs, vs, plan) == 0);
    int64_t saved = plan.host_of[0];
    plan.host_of[0] = plan.host_of[1];  // force a capacity violation
    CHECK(validate(hs, vs, plan) > 0);
    plan.host_of[0] = saved;
    plan.host_of[1] = -1;
    CHECK(validate(hs, vs, plan) == 0);
    atlas_opt_plan_free(&plan);
    return 0;
}

static int t_migrations_counted(void) {
    std::vector<atlas_opt_host> hs{mkhost(1, 16, 65536), mkhost(2, 16, 65536)};
    std::vector<atlas_opt_vm> vs{mkvm(1, 8, 16384), mkvm(2, 8, 16384)};
    vs[0].current_host = 1;
    vs[1].current_host = 2;
    atlas_opt_weights w = defaults();
    atlas_opt_plan plan{};
    CHECK(compute(hs, vs, w, ATLAS_OPT_FFD, plan) == 0);
    CHECK(validate(hs, vs, plan) == 0);
    CHECK(plan.metrics.migrations <= 2);
    uint64_t mig = 0;
    for (uint64_t i = 0; i < plan.n_vms; i++) mig += plan.moved[i];
    CHECK(mig == plan.metrics.migrations);
    atlas_opt_plan_free(&plan);
    return 0;
}

static int t_determinism(void) {
    std::vector<atlas_opt_host> hs;
    std::vector<atlas_opt_vm> vs;
    std::mt19937_64 rng(42);
    for (int i = 0; i < 8; i++) hs.push_back(mkhost((uint64_t)i + 1, 16 + (rng() % 3) * 8, 65536));
    for (int i = 0; i < 40; i++) vs.push_back(mkvm((uint64_t)i + 1, 1 + rng() % 8, 1024 * (1 + rng() % 8)));
    atlas_opt_weights w = defaults();
    w.sa_iterations = 20000;
    w.threads = 1;
    for (int st = 0; st < 4; st++) {
        atlas_opt_plan a{}, b{};
        CHECK(compute(hs, vs, w, (atlas_opt_strategy)st, a) == 0);
        CHECK(compute(hs, vs, w, (atlas_opt_strategy)st, b) == 0);
        CHECK(validate(hs, vs, a) == 0);
        for (uint64_t i = 0; i < a.n_vms; i++) CHECK(a.host_of[i] == b.host_of[i]);
        atlas_opt_plan_free(&a);
        atlas_opt_plan_free(&b);
    }
    /* threads > 1 must still be valid and deterministic */
    w.threads = 3;
    atlas_opt_plan a{}, b{};
    CHECK(compute(hs, vs, w, ATLAS_OPT_SA, a) == 0);
    CHECK(compute(hs, vs, w, ATLAS_OPT_SA, b) == 0);
    CHECK(validate(hs, vs, a) == 0);
    for (uint64_t i = 0; i < a.n_vms; i++) CHECK(a.host_of[i] == b.host_of[i]);
    CHECK(a.metrics.placed_vms == b.metrics.placed_vms);
    atlas_opt_plan_free(&a);
    atlas_opt_plan_free(&b);
    return 0;
}

static int t_invalid_args(void) {
    std::vector<atlas_opt_host> hs{mkhost(1, 8, 1024)};
    std::vector<atlas_opt_vm> vs{mkvm(1, 1, 64)};
    atlas_opt_weights w = defaults();
    atlas_opt_plan plan{};
    char err[128];
    CHECK(atlas_opt_plan_compute(nullptr, 1, vs.data(), vs.size(), &w, ATLAS_OPT_FFD, &plan, err, sizeof(err)) < 0);
    CHECK(atlas_opt_plan_compute(hs.data(), hs.size(), vs.data(), vs.size(), &w, ATLAS_OPT_FFD, nullptr, err,
                                 sizeof(err)) < 0);
    CHECK(atlas_opt_plan_compute(hs.data(), hs.size(), vs.data(), vs.size(), &w, (atlas_opt_strategy)77, &plan,
                                 err, sizeof(err)) < 0);
    atlas_opt_plan_free(&plan);

    return 0;
}

static int t_exact_limits(void) {
    std::vector<atlas_opt_host> hs;
    std::vector<atlas_opt_vm> vs;
    for (int i = 0; i < 20; i++) hs.push_back(mkhost((uint64_t)i + 1, 16, 65536));
    for (int i = 0; i < 30; i++) vs.push_back(mkvm((uint64_t)i + 1, 2, 2048));
    atlas_opt_weights w = defaults();
    atlas_opt_plan plan{};
    char err[128] = {0};
    int rc = atlas_opt_plan_compute(hs.data(), hs.size(), vs.data(), vs.size(), &w, ATLAS_OPT_EXACT, &plan, err,
                                    sizeof(err));
    CHECK(rc == -3);
    atlas_opt_plan_free(&plan);
    return 0;
}

static int brute_force_min_active(const std::vector<atlas_opt_host> &hs, const std::vector<atlas_opt_vm> &vs) {
    size_t n = vs.size(), m = hs.size();
    int best = (int)n + 1;
    uint64_t total = 1;
    for (size_t i = 0; i < n; i++) total *= m;
    for (uint64_t code = 0; code < total; code++) {
        std::vector<std::array<uint64_t, 6>> free;
        std::vector<int> cnt(m, 0);
        for (auto &h : hs) free.push_back({h.cpu, h.ram_mb, h.storage_gb, h.net_mbps, h.gpus, h.vram_mb});
        uint64_t c = code;
        bool ok = true;
        for (size_t i = 0; i < n && ok; i++) {
            size_t hi = (size_t)(c % m);
            c /= m;
            const atlas_opt_vm &v = vs[i];
            uint64_t need[6] = {v.cpu_min, v.ram_min_mb, v.storage_gb, v.net_mbps, v.gpus, v.vram_mb};
            bool fit = true;
            for (int d = 0; d < 6; d++)
                if (free[hi][d] < need[d]) fit = false;
            if (!fit) {
                ok = false;
                break;
            }
            for (int d = 0; d < 6; d++) free[hi][d] -= need[d];
            cnt[hi]++;
        }
        if (!ok) continue;
        int act = 0;
        for (int x : cnt)
            if (x > 0) act++;
        best = std::min(best, act);
    }
    return best;
}

static int t_exact_vs_bruteforce(void) {
    std::mt19937_64 rng(7);
    for (int rep = 0; rep < 30; rep++) {
        size_t nh = 2 + (rng() % 3);
        size_t nv = 3 + (rng() % 3);
        std::vector<atlas_opt_host> hs;
        std::vector<atlas_opt_vm> vs;
        for (size_t i = 0; i < nh; i++) hs.push_back(mkhost((uint64_t)i + 1, 8 + (rng() % 3) * 4, 16384 * (1 + rng() % 2)));
        for (size_t i = 0; i < nv; i++) vs.push_back(mkvm((uint64_t)i + 1, 1 + rng() % 4, 2048 * (1 + rng() % 4)));
        atlas_opt_weights w = defaults();
        atlas_opt_plan plan{};
        CHECK(compute(hs, vs, w, ATLAS_OPT_EXACT, plan) == 0);
        CHECK(validate(hs, vs, plan) == 0);
        int bf = brute_force_min_active(hs, vs);
        CHECK((int)plan.metrics.active_hosts == bf);
        if (bf <= (int)nh) {
            /* every heuristic must use at least as many hosts as the exact optimum */
            for (int st = 0; st < 4; st++) {
                atlas_opt_plan p2{};
                CHECK(compute(hs, vs, w, (atlas_opt_strategy)st, p2) == 0);
                CHECK(validate(hs, vs, p2) == 0);
                CHECK((int)p2.metrics.active_hosts >= bf);
                atlas_opt_plan_free(&p2);
            }
        }
        atlas_opt_plan_free(&plan);
    }
    return 0;
}

static int t_random_all_strategies(void) {
    std::mt19937_64 rng(1234);
    std::vector<atlas_opt_host> hs;
    std::vector<atlas_opt_vm> vs;
    for (int i = 0; i < 30; i++)
        hs.push_back(mkhost((uint64_t)i + 1, 8 + (rng() % 4) * 8, 32768 + (rng() % 4) * 32768, 1000, 10000,
                            (rng() % 3 == 0) ? 1 : 0, (rng() % 3 == 0) ? 16384 : 0, 1 + (rng() % 2)));
    for (int i = 0; i < 300; i++) {
        atlas_opt_vm v = mkvm((uint64_t)i + 1, 1 + rng() % 8, 1024 * (1 + rng() % 16), 10 + rng() % 50, 100 + rng() % 900);
        if ((rng() % 20) == 0) v.affinity_group = (uint32_t)(1 + rng() % 5);
        if ((rng() % 17) == 0) v.anti_affinity_group = (uint32_t)(1 + rng() % 5);
        if ((rng() % 23) == 0) v.numa_strict = 1;
        if ((rng() % 13) == 0) v.overcommit = 1 + (rng() % 3);
        if ((rng() % 5) == 0) v.current_host = hs[rng() % hs.size()].id;
        vs.push_back(v);
    }
    atlas_opt_weights w = defaults();
    w.sa_iterations = 5000;
    w.threads = 2;
    for (int st = 0; st < 4; st++) {
        atlas_opt_plan plan{};
        CHECK(compute(hs, vs, w, (atlas_opt_strategy)st, plan) == 0);
        CHECK(validate(hs, vs, plan) == 0);
        CHECK(plan.metrics.placed_vms > 0);
        CHECK(plan.metrics.objective >= 0.0);
        atlas_opt_plan_free(&plan);
    }
    return 0;
}

static int t_consolidation_sa(void) {
    /* 6 hosts half-empty, 60 identical VMs: consolidation must pack them onto 3 hosts */
    std::vector<atlas_opt_host> hs;
    for (int i = 0; i < 6; i++) hs.push_back(mkhost((uint64_t)i + 1, 16, 65536));
    std::vector<atlas_opt_vm> vs;
    for (int i = 0; i < 24; i++) {
        atlas_opt_vm v = mkvm((uint64_t)i + 1, 2, 4096);
        v.current_host = hs[(size_t)(i % 6)].id;
        vs.push_back(v);
    }
    atlas_opt_weights w = defaults();
    w.sa_iterations = 60000;
    w.migration = 0.05;  // cheap migrations: consolidation wins
    atlas_opt_plan pb{}, ps{};
    CHECK(compute(hs, vs, w, ATLAS_OPT_BFD, pb) == 0);
    CHECK(compute(hs, vs, w, ATLAS_OPT_SA, ps) == 0);
    CHECK(validate(hs, vs, ps) == 0);
    CHECK(ps.metrics.active_hosts <= pb.metrics.active_hosts);
    CHECK(ps.metrics.active_hosts <= 3);
    atlas_opt_plan_free(&pb);
    atlas_opt_plan_free(&ps);
    return 0;
}

typedef int (*test_fn)(void);
struct test_case {
    const char *name;
    test_fn fn;
};

int main() {
    test_case cases[] = {
        {"abi", t_abi},
        {"empty", t_empty},
        {"ffd_basic", t_ffd_basic},
        {"bfd_beats_ffd", t_bfd_beats_ffd},
        {"wmrs_prefers_energy", t_wmrs_prefers_energy},
        {"affinity", t_affinity},
        {"anti_affinity", t_anti_affinity},
        {"numa_strict", t_numa_strict},
        {"overcommit", t_overcommit},
        {"unplaced_when_full", t_unplaced_when_full},
        {"validate_detects_violation", t_validate_detects_violation},
        {"migrations_counted", t_migrations_counted},
        {"determinism", t_determinism},
        {"invalid_args", t_invalid_args},
        {"exact_limits", t_exact_limits},
        {"exact_vs_bruteforce", t_exact_vs_bruteforce},
        {"random_all_strategies", t_random_all_strategies},
        {"consolidation_sa", t_consolidation_sa},
    };
    for (auto &c : cases) {
        int rc = c.fn();
        if (rc == 0) {
            g_pass++;
            std::printf("ok   optimizer.%s\n", c.name);
        } else {
            g_fail++;
            std::printf("FAIL optimizer.%s\n", c.name);
        }
    }
    std::printf("optimizer tests: passed=%d failed=%d total=%d\n", g_pass, g_fail, g_pass + g_fail);
    return g_fail == 0 ? 0 : 1;
}
