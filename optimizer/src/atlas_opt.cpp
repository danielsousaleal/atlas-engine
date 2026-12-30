// ATLAS placement/consolidation optimizer (C++23 core, C ABI at the bottom).
#include "atlas_opt.h"

#include <algorithm>
#include <array>
#include <cmath>
#include <cstdint>
#include <cstring>
#include <limits>
#include <memory>
#include <numeric>
#include <queue>
#include <random>
#include <set>
#include <thread>
#include <unordered_map>
#include <utility>
#include <vector>

namespace atlas::opt {

constexpr int D = 6;
constexpr int CPU = 0, RAM = 1, STO = 2, NET = 3, GPU = 4, VRAM = 5;
constexpr double EPS = 1e-12;
constexpr double MIGRATION_UNIT = 0.02;

struct Caps { std::array<uint64_t, D> v{}; };

struct Params {
    std::array<double, D> w{};
    double w_frag = 0.0, w_energy = 0.0, w_migration = 0.0;
    double w_waste = 0.0, w_active = 0.0, w_balance = 0.0;
    uint64_t seed = 1;
    uint64_t sa_iterations = 0;
    uint32_t threads = 1;
    uint32_t exact_max_vms = 8;
    uint32_t exact_max_hosts = 6;
};

Params params_of(const atlas_opt_weights *w) {
    Params p;
    p.w = {w->cpu, w->ram, w->storage, w->net, w->gpu, w->vram};
    p.w_frag = w->fragmentation;
    p.w_energy = w->energy;
    p.w_migration = w->migration;
    p.w_waste = w->waste;
    p.w_active = w->active;
    p.w_balance = w->balance;
    p.seed = w->seed ? w->seed : 1ull;
    p.sa_iterations = w->sa_iterations;
    p.threads = w->threads ? w->threads : 1u;
    p.exact_max_vms = w->exact_max_vms;
    p.exact_max_hosts = w->exact_max_hosts;
    double s = 0.0;
    for (double x : p.w) s += x;
    if (s <= 0.0) p.w.fill(1.0);
    return p;
}

struct Host {
    uint64_t id = 0;
    Caps cap{}, free{};
    uint32_t online = 0;
    uint32_t active = 0;
    uint32_t numa = 1;
    uint32_t power_idle = 0;
    uint32_t power_peak = 0;
    std::vector<std::pair<uint32_t, uint32_t>> anti;  // sorted (group, count)

    double util(int d) const {
        return cap.v[d] ? 1.0 - (double)free.v[d] / (double)cap.v[d] : 0.0;
    }
    double energy_w() const {
        if (!active) return 0.0;
        double u = std::clamp(util(CPU), 0.0, 1.0);
        return (double)power_idle + u * (double)power_peak;
    }
    double waste() const {
        if (!active) return 0.0;
        double m = 0.0;
        for (int d = 0; d < D; d++) m = std::max(m, util(d));
        return 1.0 - m;
    }
};

bool anti_has(const Host &h, uint32_t g) {
    auto it = std::lower_bound(h.anti.begin(), h.anti.end(), g,
                               [](const auto &pr, uint32_t v) { return pr.first < v; });
    return it != h.anti.end() && it->first == g && it->second > 0;
}

void anti_inc(Host &h, uint32_t g) {
    auto it = std::lower_bound(h.anti.begin(), h.anti.end(), g,
                               [](const auto &pr, uint32_t v) { return pr.first < v; });
    if (it != h.anti.end() && it->first == g) it->second++;
    else h.anti.insert(it, {g, 1});
}

void anti_dec(Host &h, uint32_t g) {
    auto it = std::lower_bound(h.anti.begin(), h.anti.end(), g,
                               [](const auto &pr, uint32_t v) { return pr.first < v; });
    if (it == h.anti.end() || it->first != g) return;
    if (it->second > 1) it->second--;
    else h.anti.erase(it);
}

Caps demand_of(const atlas_opt_vm &vm) {
    Caps c{};
    uint64_t cmax = vm.cpu_max ? vm.cpu_max : vm.cpu_min;
    uint64_t rmax = vm.ram_max_mb ? vm.ram_max_mb : vm.ram_min_mb;
    bool oc_cpu = (vm.overcommit & 1u) != 0;
    bool oc_ram = (vm.overcommit & 2u) != 0;
    c.v[CPU] = oc_cpu ? vm.cpu_min : cmax;
    c.v[RAM] = oc_ram ? vm.ram_min_mb : rmax;
    c.v[STO] = vm.storage_gb;
    c.v[NET] = vm.net_mbps;
    c.v[GPU] = vm.gpus;
    c.v[VRAM] = vm.vram_mb;
    return c;
}

struct Shared {
    Params p;
    const atlas_opt_host *hs = nullptr;
    const atlas_opt_vm *vs = nullptr;
    uint64_t H = 0, N = 0;
    std::vector<Caps> demand;
    std::array<double, D> gcap{};
};

struct Ctx {
    const Shared *sh = nullptr;
    std::vector<Host> hosts;
    std::unordered_map<uint32_t, int64_t> aff;  // affinity group -> host index
};

Shared build_shared(const atlas_opt_host *hs, uint64_t nh, const atlas_opt_vm *vs, uint64_t nv, const Params &p) {
    Shared s;
    s.p = p;
    s.hs = hs;
    s.vs = vs;
    s.H = nh;
    s.N = nv;
    s.gcap.fill(1.0);
    for (uint64_t i = 0; i < nh; i++) {
        std::array<uint64_t, D> cap{hs[i].cpu, hs[i].ram_mb, hs[i].storage_gb, hs[i].net_mbps,
                                    (uint64_t)hs[i].gpus, hs[i].vram_mb};
        for (int d = 0; d < D; d++) s.gcap[d] = std::max(s.gcap[d], (double)cap[d]);
    }
    s.demand.resize((size_t)nv);
    for (uint64_t i = 0; i < nv; i++) s.demand[(size_t)i] = demand_of(vs[i]);
    return s;
}

Ctx build_ctx(const Shared &s) {
    Ctx c;
    c.sh = &s;
    c.hosts.resize((size_t)s.H);
    for (uint64_t i = 0; i < s.H; i++) {
        Host &h = c.hosts[(size_t)i];
        const atlas_opt_host &in = s.hs[i];
        h.id = in.id;
        h.cap.v = {in.cpu, in.ram_mb, in.storage_gb, in.net_mbps, (uint64_t)in.gpus, in.vram_mb};
        h.free = h.cap;
        h.online = in.online;
        h.numa = std::clamp(in.numa_nodes, 1u, 4u);
        h.power_idle = in.power_idle_w;
        h.power_peak = in.power_peak_w;
    }
    return c;
}

bool fits(const Host &h, const atlas_opt_vm &vm, const Caps &d) {
    if (!h.online) return false;
    for (int k = 0; k < D; k++)
        if (h.free.v[k] < d.v[k]) return false;
    if (vm.numa_strict) {
        uint64_t nn = h.numa;
        if (d.v[CPU] > h.cap.v[CPU] / nn || d.v[RAM] > h.cap.v[RAM] / nn) return false;
    }
    if (vm.anti_affinity_group && anti_has(h, vm.anti_affinity_group)) return false;
    return true;
}

void commit_place(Host &h, const atlas_opt_vm &vm, const Caps &d) {
    for (int k = 0; k < D; k++) h.free.v[k] -= d.v[k];
    h.active++;
    if (vm.anti_affinity_group) anti_inc(h, vm.anti_affinity_group);
}

void undo_place(Host &h, const atlas_opt_vm &vm, const Caps &d) {
    for (int k = 0; k < D; k++) h.free.v[k] += d.v[k];
    h.active--;
    if (vm.anti_affinity_group) anti_dec(h, vm.anti_affinity_group);
}

double energy_if_active(const Host &h, const Caps &d) {
    double u = 0.0;
    if (h.cap.v[CPU] > 0) {
        double used = (double)(h.cap.v[CPU] - h.free.v[CPU]) + (double)d.v[CPU];
        u = used / (double)h.cap.v[CPU];
    }
    u = std::clamp(u, 0.0, 1.0);
    return (double)h.power_idle + u * (double)h.power_peak;
}

/* ---------------------------------------------------------------- segment tree */

struct SegTree {
    size_t S = 1;
    size_t H = 0;
    std::vector<std::array<uint64_t, D>> mx;
    std::vector<std::array<uint64_t, D>> mn;
    std::vector<double> min_energy;

    void pull(size_t i) {
        for (int d = 0; d < D; d++) {
            mx[i][d] = std::max(mx[2 * i][d], mx[2 * i + 1][d]);
            mn[i][d] = std::min(mn[2 * i][d], mn[2 * i + 1][d]);
        }
        min_energy[i] = std::min(min_energy[2 * i], min_energy[2 * i + 1]);
    }

    void build(const std::vector<Host> &hs) {
        H = hs.size();
        S = 1;
        while (S < H) S <<= 1;
        mx.assign(2 * S, {});
        mn.assign(2 * S, {});
        min_energy.assign(2 * S, 0.0);
        for (size_t i = 0; i < S; i++) {
            size_t leaf = S + i;
            if (i < H) {
                mx[leaf] = hs[i].free.v;
                mn[leaf] = hs[i].free.v;
                min_energy[leaf] = hs[i].online ? (double)(hs[i].power_idle + hs[i].power_peak)
                                                : std::numeric_limits<double>::max();
            } else {
                mx[leaf].fill(0);
                mn[leaf].fill(0);
                min_energy[leaf] = 0.0;
            }
        }
        for (size_t i = S - 1; i >= 1; i--) pull(i);
    }

    void update(size_t i, const std::vector<Host> &hs) {
        size_t p = S + i;
        mx[p] = hs[i].free.v;
        mn[p] = hs[i].free.v;
        min_energy[p] = hs[i].online ? (double)(hs[i].power_idle + hs[i].power_peak)
                                     : std::numeric_limits<double>::max();
        while (p > 1) {
            p >>= 1;
            pull(p);
        }
    }
};

inline bool relax_ok(const SegTree &t, size_t node, const uint64_t *need) {
    for (int d = 0; d < D; d++)
        if (t.mx[node][d] < need[d]) return false;
    return true;
}

template <typename Pred>
bool find_rec(const SegTree &t, size_t node, size_t l, size_t r, size_t from, const uint64_t *need,
              const Pred &pred, size_t &out) {
    if (r <= from) return false;
    if (!relax_ok(t, node, need)) return false;
    if (r - l == 1) {
        if (l < t.H && pred(l)) {
            out = l;
            return true;
        }
        return false;
    }
    size_t mid = (l + r) >> 1;
    if (find_rec(t, node * 2, l, mid, from, need, pred, out)) return true;
    return find_rec(t, node * 2 + 1, mid, r, from, need, pred, out);
}

template <typename Pred>
int64_t find_first(const SegTree &t, const uint64_t *need, size_t from, const Pred &pred) {
    size_t out = 0;
    if (find_rec(t, 1, 0, t.S, from, need, pred, out)) return (int64_t)out;
    return -1;
}

std::vector<uint32_t> vm_order(const Shared &s) {
    std::vector<uint32_t> idx((size_t)s.N);
    std::iota(idx.begin(), idx.end(), 0u);
    std::vector<double> key((size_t)s.N, 0.0);
    for (uint64_t i = 0; i < s.N; i++) {
        double k = 0.0;
        for (int d = 0; d < D; d++) k += s.p.w[d] * (double)s.demand[(size_t)i].v[d] / s.gcap[d];
        key[(size_t)i] = k;
    }
    std::stable_sort(idx.begin(), idx.end(), [&](uint32_t a, uint32_t b) {
        if (key[a] != key[b]) return key[a] > key[b];
        return s.vs[a].id < s.vs[b].id;
    });
    return idx;
}

struct PlanResult {
    std::vector<int64_t> host_of;
    std::vector<uint8_t> moved;
};

void finalize_moved(const Shared &s, const Ctx &c, PlanResult &r) {
    r.moved.assign((size_t)s.N, 0);
    for (uint64_t i = 0; i < s.N; i++) {
        const atlas_opt_vm &vm = s.vs[i];
        if (r.host_of[(size_t)i] >= 0 && vm.current_host != ATLAS_OPT_HOST_NONE &&
            c.hosts[(size_t)r.host_of[(size_t)i]].id != vm.current_host)
            r.moved[(size_t)i] = 1;
    }
}

/* ---------------------------------------------------------------- FFD / BFD / WMRS */

PlanResult run_ffd(Ctx &c, SegTree &t) {
    const Shared &s = *c.sh;
    PlanResult r;
    r.host_of.assign((size_t)s.N, -1);
    for (uint32_t vi : vm_order(s)) {
        const atlas_opt_vm &vm = s.vs[vi];
        const Caps &d = s.demand[vi];
        auto pred = [&](size_t hi) { return fits(c.hosts[hi], vm, d); };
        int64_t chosen = -1;
        if (vm.affinity_group != 0) {
            auto it = c.aff.find(vm.affinity_group);
            if (it != c.aff.end()) {
                int64_t hi = it->second;
                if (hi >= 0 && fits(c.hosts[(size_t)hi], vm, d)) chosen = hi;
            } else {
                chosen = find_first(t, d.v.data(), 0, pred);
            }
        } else {
            chosen = find_first(t, d.v.data(), 0, pred);
        }
        if (chosen < 0) continue;
        if (vm.affinity_group != 0) c.aff[vm.affinity_group] = chosen;
        commit_place(c.hosts[(size_t)chosen], vm, d);
        t.update((size_t)chosen, c.hosts);
        r.host_of[vi] = chosen;
    }
    finalize_moved(s, c, r);
    return r;
}

double bfd_key(const Shared &s, const Host &h) {
    double k = 0.0;
    for (int d = 0; d < D; d++) k += s.p.w[d] * (double)h.free.v[d] / s.gcap[d];
    return k;
}

double bfd_lb(const Shared &s, const SegTree &t, size_t node) {
    double k = 0.0;
    for (int d = 0; d < D; d++) k += s.p.w[d] * (double)t.mn[node][d] / s.gcap[d];
    return k;
}

/* Best-fit decreasing via branch and bound over the segment tree: the lower bound of a
 * subtree is the weighted sum of its per-dimension minima; the node budget keeps the
 * heuristic bounded on very large instances (a deterministic feasible host is used as
 * fallback when the budget expires before any leaf). */
int64_t bfd_choose(const Ctx &c, const SegTree &t, const atlas_opt_vm &vm, const Caps &d) {
    const Shared &s = *c.sh;
    struct Node {
        size_t node, l, r;
        double lb;
    };
    struct Cmp {
        bool operator()(const Node &a, const Node &b) const { return a.lb > b.lb; }
    };
    std::priority_queue<Node, std::vector<Node>, Cmp> pq;
    if (!relax_ok(t, 1, d.v.data())) return -1;
    pq.push({1, 0, t.S, bfd_lb(s, t, 1)});
    double best = 1e300;
    int64_t best_h = -1;
    size_t budget = 128;
    while (!pq.empty() && budget-- > 0) {
        Node n = pq.top();
        pq.pop();
        if (best_h >= 0 && n.lb > best + EPS) break;
        if (n.r - n.l <= 1) {
            if (n.l < t.H && fits(c.hosts[n.l], vm, d)) {
                double k = bfd_key(s, c.hosts[n.l]);
                if (best_h < 0 || k < best) {
                    best = k;
                    best_h = (int64_t)n.l;
                }
            }
            continue;
        }
        size_t mid = (n.l + n.r) >> 1;
        size_t kids[2] = {n.node * 2, n.node * 2 + 1};
        size_t ranges[2][2] = {{n.l, mid}, {mid, n.r}};
        for (int k = 0; k < 2; k++) {
            if (!relax_ok(t, kids[k], d.v.data())) continue;
            pq.push({kids[k], ranges[k][0], ranges[k][1], bfd_lb(s, t, kids[k])});
        }
    }
    if (best_h < 0) {
        auto pred = [&](size_t hi) { return fits(c.hosts[hi], vm, d); };
        best_h = find_first(t, d.v.data(), 0, pred);
    }
    return best_h;
}

PlanResult run_bfd(Ctx &c, SegTree &t) {
    const Shared &s = *c.sh;
    PlanResult r;
    r.host_of.assign((size_t)s.N, -1);
    for (uint32_t vi : vm_order(s)) {
        const atlas_opt_vm &vm = s.vs[vi];
        const Caps &d = s.demand[vi];
        int64_t chosen = -1;
        bool locked = false;
        if (vm.affinity_group != 0) {
            auto it = c.aff.find(vm.affinity_group);
            if (it != c.aff.end()) {
                locked = true;
                int64_t hi = it->second;
                if (hi >= 0 && fits(c.hosts[(size_t)hi], vm, d)) chosen = hi;
            }
        }
        if (!locked) chosen = bfd_choose(c, t, vm, d);
        if (chosen < 0) continue;
        if (vm.affinity_group != 0 && !locked) c.aff[vm.affinity_group] = chosen;
        commit_place(c.hosts[(size_t)chosen], vm, d);
        t.update((size_t)chosen, c.hosts);
        r.host_of[vi] = chosen;
    }
    finalize_moved(s, c, r);
    return r;
}

double wmrs_score(const Shared &s, const Host &h, const atlas_opt_vm &vm, const Caps &d) {
    double sumw = 0.0, tilt = 0.0, maxu = 0.0, minu = 1e30;
    for (int k = 0; k < D; k++) {
        double cap = (double)h.cap.v[k];
        double ua = cap > 0.0 ? 1.0 - ((double)h.free.v[k] - (double)d.v[k]) / cap : 0.0;
        ua = std::clamp(ua, 0.0, 1.0);
        tilt += s.p.w[k] * ua;
        sumw += s.p.w[k];
        maxu = std::max(maxu, ua);
        minu = std::min(minu, ua);
    }
    double util = sumw > 0.0 ? tilt / sumw : 0.0;
    double bal = 1.0 - std::clamp(maxu - minu, 0.0, 1.0);
    double sc = util + s.p.w_balance * bal - s.p.w_energy * (energy_if_active(h, d) / 1000.0);
    if (vm.current_host != ATLAS_OPT_HOST_NONE && h.id != vm.current_host)
        sc -= s.p.w_migration * MIGRATION_UNIT;
    return sc;
}

double wmrs_ub(const Shared &s, const SegTree &t, size_t node, const Caps &d) {
    double sumw = 0.0, tilt = 0.0;
    for (int k = 0; k < D; k++) {
        double need = (double)d.v[k];
        double mn = (double)t.mn[node][k];
        double rem = mn > need ? mn - need : 0.0;
        double ubk = std::clamp(1.0 - rem / s.gcap[k], 0.0, 1.0);
        tilt += s.p.w[k] * ubk;
        sumw += s.p.w[k];
    }
    double tildu = sumw > 0.0 ? tilt / sumw : 0.0;
    double e = t.min_energy[node];
    if (e == std::numeric_limits<double>::max()) e = 0.0;
    return tildu + s.p.w_balance - s.p.w_energy * (e / 1000.0);
}

int64_t wmrs_choose(const Ctx &c, const SegTree &t, const atlas_opt_vm &vm, const Caps &d) {
    const Shared &s = *c.sh;
    struct Node {
        size_t node, l, r;
        double ub;
    };
    struct Cmp {
        bool operator()(const Node &a, const Node &b) const { return a.ub < b.ub; }
    };
    std::priority_queue<Node, std::vector<Node>, Cmp> pq;
    if (!relax_ok(t, 1, d.v.data())) return -1;
    pq.push({1, 0, t.S, wmrs_ub(s, t, 1, d)});
    double best = -1e300;
    int64_t best_h = -1;
    // Node budget: exact branch-and-bound is cut off after this many expansions and the
    // best feasible host found so far is kept (falls back to a deterministic feasible
    // host when the budget expires before any leaf is reached).
    size_t budget = 128;
    while (!pq.empty() && budget-- > 0) {
        Node n = pq.top();
        pq.pop();
        if (best_h >= 0 && n.ub <= best + EPS) break;
        if (n.r - n.l <= 1) {
            if (n.l < t.H && fits(c.hosts[n.l], vm, d)) {
                double sc = wmrs_score(s, c.hosts[n.l], vm, d);
                if (best_h < 0 || sc > best) {
                    best = sc;
                    best_h = (int64_t)n.l;
                }
            }
            continue;
        }
        size_t mid = (n.l + n.r) >> 1;
        size_t kids[2] = {n.node * 2, n.node * 2 + 1};
        size_t ranges[2][2] = {{n.l, mid}, {mid, n.r}};
        for (int k = 0; k < 2; k++) {
            if (!relax_ok(t, kids[k], d.v.data())) continue;
            pq.push({kids[k], ranges[k][0], ranges[k][1], wmrs_ub(s, t, kids[k], d)});
        }
    }
    if (best_h < 0) {
        auto pred = [&](size_t hi) { return fits(c.hosts[hi], vm, d); };
        best_h = find_first(t, d.v.data(), 0, pred);
    }
    return best_h;
}

PlanResult run_wmrs(Ctx &c, SegTree &t) {
    const Shared &s = *c.sh;
    PlanResult r;
    r.host_of.assign((size_t)s.N, -1);
    for (uint32_t vi : vm_order(s)) {
        const atlas_opt_vm &vm = s.vs[vi];
        const Caps &d = s.demand[vi];
        int64_t chosen = -1;
        if (vm.affinity_group != 0) {
            auto it = c.aff.find(vm.affinity_group);
            if (it != c.aff.end()) {
                int64_t hi = it->second;
                if (hi >= 0 && fits(c.hosts[(size_t)hi], vm, d)) chosen = hi;
            } else {
                chosen = wmrs_choose(c, t, vm, d);
            }
        } else {
            chosen = wmrs_choose(c, t, vm, d);
        }
        if (chosen < 0) continue;
        if (vm.affinity_group != 0) c.aff[vm.affinity_group] = chosen;
        commit_place(c.hosts[(size_t)chosen], vm, d);
        t.update((size_t)chosen, c.hosts);
        r.host_of[vi] = chosen;
    }
    finalize_moved(s, c, r);
    return r;
}

/* ---------------------------------------------------------------- simulated annealing */

double host_cost(const Shared &s, const Host &h) {
    if (!h.active) return 0.0;
    return s.p.w_waste * h.waste() + s.p.w_energy * (h.energy_w() / 1000.0) + s.p.w_active;
}

double mig_cost(const Shared &s, const atlas_opt_vm &vm, uint64_t host_id) {
    if (vm.current_host == ATLAS_OPT_HOST_NONE) return 0.0;
    return host_id != vm.current_host ? s.p.w_migration * MIGRATION_UNIT : 0.0;
}

struct SaState {
    Ctx c;
    std::vector<int64_t> host_of;
    std::vector<uint32_t> placed;
    SegTree t;
    double cost = 0.0;
    uint64_t seed = 1;
    uint32_t aff_members_multi = 0;
};

SaState sa_state_from(const Shared &s, const PlanResult &base) {
    SaState st;
    st.c = build_ctx(s);
    st.host_of = base.host_of;
    st.cost = 0.0;
    for (uint64_t i = 0; i < s.N; i++) {
        int64_t hi = st.host_of[(size_t)i];
        if (hi < 0) continue;
        commit_place(st.c.hosts[(size_t)hi], s.vs[i], s.demand[(size_t)i]);
        st.cost += mig_cost(s, s.vs[i], st.c.hosts[(size_t)hi].id);
        st.placed.push_back((uint32_t)i);
    }
    for (const Host &h : st.c.hosts) st.cost += host_cost(s, h);
    st.t.build(st.c.hosts);
    // count affinity members per group: a group with more than one placed member is frozen
    std::unordered_map<uint32_t, uint32_t> gc;
    for (uint64_t i = 0; i < s.N; i++) {
        const atlas_opt_vm &vm = s.vs[i];
        if (vm.affinity_group && st.host_of[(size_t)i] >= 0) gc[vm.affinity_group]++;
    }
    for (const auto &kv : gc) {
        if (kv.second > 1) st.aff_members_multi++;
    }
    return st;
}

bool sa_frozen(const SaState &st, const Shared &s, uint32_t vi) {
    const atlas_opt_vm &vm = s.vs[vi];
    if (vm.affinity_group == 0) return false;
    uint32_t cnt = 0;
    for (uint32_t x : st.placed) {
        if (s.vs[x].affinity_group == vm.affinity_group) cnt++;
    }
    return cnt > 1;
}

void sa_run(SaState &st, const Shared &s, uint64_t iters, double t0, double t1) {
    std::mt19937_64 rng(st.seed);
    std::uniform_real_distribution<double> uni(0.0, 1.0);
    const double log_ratio = std::log(t1 / t0);
    for (uint64_t it = 0; it < iters; it++) {
        double progress = iters > 1 ? (double)it / (double)(iters - 1) : 1.0;
        double temp = t0 * std::exp(log_ratio * progress);
        if (st.placed.empty()) break;
        uint64_t pick = rng() % 10u;
        uint32_t vi = st.placed[rng() % st.placed.size()];
        int64_t old = st.host_of[vi];
        if (old < 0) continue;
        const atlas_opt_vm &vm = s.vs[vi];
        const Caps &d = s.demand[vi];
        if (pick < 8) {
            /* move neighborhood */
            if (sa_frozen(st, s, vi)) continue;
            size_t start = (size_t)(rng() % st.c.hosts.size());
            auto pred = [&](size_t hi) { return fits(st.c.hosts[hi], vm, d); };
            int64_t target = find_first(st.t, d.v.data(), start, pred);
            if (target < 0 || target == old) continue;
            Host &ho = st.c.hosts[(size_t)old];
            Host &hn = st.c.hosts[(size_t)target];
            double before = host_cost(s, ho) + host_cost(s, hn);
            double mig_before = mig_cost(s, vm, ho.id);
            undo_place(ho, vm, d);
            commit_place(hn, vm, d);
            double after = host_cost(s, ho) + host_cost(s, hn);
            double mig_after = mig_cost(s, vm, hn.id);
            double delta = (after - before) + (mig_after - mig_before);
            if (delta < 0.0 || uni(rng) < std::exp(-delta / std::max(temp, 1e-9))) {
                st.host_of[vi] = target;
                st.cost += delta;
                st.t.update((size_t)old, st.c.hosts);
                st.t.update((size_t)target, st.c.hosts);
            } else {
                undo_place(hn, vm, d);
                commit_place(ho, vm, d);
            }
        } else {
            /* swap neighborhood */
            uint32_t vj = st.placed[rng() % st.placed.size()];
            if (vj == vi) continue;
            int64_t h2 = st.host_of[vj];
            if (h2 < 0 || h2 == old) continue;
            if (sa_frozen(st, s, vi) || sa_frozen(st, s, vj)) continue;
            const atlas_opt_vm &vmj = s.vs[vj];
            const Caps &dj = s.demand[vj];
            Host &h1 = st.c.hosts[(size_t)old];
            Host &h2h = st.c.hosts[(size_t)h2];
            double before = host_cost(s, h1) + host_cost(s, h2h);
            double mb = mig_cost(s, vm, h1.id) + mig_cost(s, vmj, h2h.id);
            undo_place(h1, vm, d);
            undo_place(h2h, vmj, dj);
            if (!fits(h1, vm, d) || !fits(h2h, vmj, dj)) {
                commit_place(h1, vm, d);
                commit_place(h2h, vmj, dj);
                continue;
            }
            if (!fits(h2h, vm, d) || !fits(h1, vmj, dj)) {
                commit_place(h1, vm, d);
                commit_place(h2h, vmj, dj);
                continue;
            }
            commit_place(h2h, vm, d);
            commit_place(h1, vmj, dj);
            double after = host_cost(s, h1) + host_cost(s, h2h);
            double ma = mig_cost(s, vm, h2h.id) + mig_cost(s, vmj, h1.id);
            double delta = (after - before) + (ma - mb);
            if (delta < 0.0 || uni(rng) < std::exp(-delta / std::max(temp, 1e-9))) {
                st.host_of[vi] = h2;
                st.host_of[vj] = old;
                st.cost += delta;
                st.t.update((size_t)old, st.c.hosts);
                st.t.update((size_t)h2, st.c.hosts);
            } else {
                undo_place(h2h, vm, d);
                undo_place(h1, vmj, dj);
                commit_place(h1, vm, d);
                commit_place(h2h, vmj, dj);
            }
        }
    }
}

/* Builds a starting solution that keeps VMs on their current host whenever the current
 * placement is feasible in the model; remaining VMs are placed with best-fit decreasing. */
PlanResult base_from_current(const Shared &s) {
    Ctx c = build_ctx(s);
    SegTree t;
    t.build(c.hosts);
    PlanResult r;
    r.host_of.assign((size_t)s.N, -1);
    std::unordered_map<uint64_t, uint32_t> id_to_ix;
    for (size_t i = 0; i < c.hosts.size(); i++) id_to_ix[c.hosts[i].id] = (uint32_t)i;
    std::unordered_map<uint32_t, int64_t> aff;
    size_t kept = 0;
    for (uint64_t i = 0; i < s.N; i++) {
        const atlas_opt_vm &vm = s.vs[i];
        if (vm.current_host == ATLAS_OPT_HOST_NONE) continue;
        auto it = id_to_ix.find(vm.current_host);
        if (it == id_to_ix.end()) continue;
        uint32_t hi = it->second;
        if (vm.affinity_group != 0) {
            auto ag = aff.find(vm.affinity_group);
            if (ag != aff.end() && ag->second != (int64_t)hi) continue;
        }
        if (!fits(c.hosts[hi], vm, s.demand[(size_t)i])) continue;
        if (vm.affinity_group != 0) aff[vm.affinity_group] = (int64_t)hi;
        commit_place(c.hosts[hi], vm, s.demand[(size_t)i]);
        t.update(hi, c.hosts);
        r.host_of[(size_t)i] = (int64_t)hi;
        kept++;
    }
    if (kept < s.N) {
        for (uint32_t vi : vm_order(s)) {
            if (r.host_of[vi] >= 0) continue;
            const atlas_opt_vm &vm = s.vs[vi];
            const Caps &d = s.demand[vi];
            int64_t chosen = -1;
            bool locked = false;
            if (vm.affinity_group != 0) {
                auto it = aff.find(vm.affinity_group);
                if (it != aff.end()) {
                    locked = true;
                    int64_t hi = it->second;
                    if (hi >= 0 && fits(c.hosts[(size_t)hi], vm, d)) chosen = hi;
                }
            }
            if (!locked) chosen = bfd_choose(c, t, vm, d);
            if (chosen < 0) continue;
            Host &h = c.hosts[(size_t)chosen];
            if (vm.affinity_group != 0 && !locked) aff[vm.affinity_group] = chosen;
            commit_place(h, vm, d);
            t.update((size_t)chosen, c.hosts);
            r.host_of[vi] = chosen;
        }
    }
    return r;
}

PlanResult run_sa(const Shared &s, const PlanResult &base) {
    uint64_t iters = s.p.sa_iterations ? s.p.sa_iterations : std::max<uint64_t>(20000, s.N * 4);
    uint32_t threads = std::clamp(s.p.threads, 1u, 12u);
    PlanResult best = base;
    double best_cost = std::numeric_limits<double>::max();
    auto eval = [&](SaState &st) {
        if (st.cost < best_cost) {
            best_cost = st.cost;
            best.host_of = st.host_of;
        }
    };
    if (threads == 1) {
        SaState st = sa_state_from(s, base);
        st.seed = s.p.seed;
        sa_run(st, s, iters, 0.6, 0.02);
        eval(st);
    } else {
        std::vector<std::unique_ptr<SaState>> states;
        std::vector<std::thread> pool;
        for (uint32_t i = 0; i < threads; i++) {
            states.push_back(std::make_unique<SaState>(sa_state_from(s, base)));
            states.back()->seed = s.p.seed + 0x9e3779b97f4a7c15ull * (uint64_t)(i + 1);
        }
        for (uint32_t i = 0; i < threads; i++) {
            SaState *pst = states[i].get();
            uint64_t per = iters / threads;
            pool.emplace_back([pst, &s, per]() { sa_run(*pst, s, per, 0.6, 0.02); });
        }
        for (auto &th : pool) th.join();
        for (auto &st : states) eval(*st);
    }
    Ctx c = build_ctx(s);
    for (uint64_t i = 0; i < s.N; i++) {
        int64_t hi = best.host_of[(size_t)i];
        if (hi >= 0) commit_place(c.hosts[(size_t)hi], s.vs[i], s.demand[(size_t)i]);
    }
    finalize_moved(s, c, best);
    return best;
}

/* ---------------------------------------------------------------- exact branch and bound */

struct ExactSearch {
    const Shared &s;
    Ctx &c;
    SegTree &t;
    std::vector<uint32_t> order;
    std::vector<int64_t> cur;
    std::vector<int64_t> best;
    std::vector<std::array<uint64_t, D>> suffix;
    std::array<uint64_t, D> free_online{};
    int64_t best_active = std::numeric_limits<int64_t>::max();
    int64_t best_moves = std::numeric_limits<int64_t>::max();
    bool have = false;
    uint64_t nodes = 0;
    uint64_t node_limit = 4'000'000ull;
    bool aborted = false;
    std::unordered_map<uint32_t, int64_t> aff;

    ExactSearch(const Shared &s_, Ctx &c_, SegTree &t_) : s(s_), c(c_), t(t_) {}

    void init() {
        order = vm_order(s);
        cur.assign((size_t)s.N, -1);
        best.assign((size_t)s.N, -1);
        suffix.assign((size_t)s.N + 1, {});
        for (int64_t k = (int64_t)s.N - 1; k >= 0; k--) {
            suffix[(size_t)k] = suffix[(size_t)k + 1];
            for (int d = 0; d < D; d++) suffix[(size_t)k][d] += s.demand[(size_t)order[(size_t)k]].v[d];
        }
        free_online.fill(0);
        for (const Host &h : c.hosts)
            if (h.online)
                for (int d = 0; d < D; d++) free_online[d] += h.free.v[d];
    }

    void dfs(size_t k, int64_t active_used, int64_t moves) {
        if (aborted) return;
        if (++nodes > node_limit) {
            aborted = true;
            return;
        }
        if (have && active_used > best_active) return;
        if (have && active_used == best_active && moves >= best_moves) return;
        for (int d = 0; d < D; d++)
            if (suffix[k][d] > free_online[d]) return;
        if (k == s.N) {
            if (!have || active_used < best_active || (active_used == best_active && moves < best_moves)) {
                have = true;
                best_active = active_used;
                best_moves = moves;
                best = cur;
            }
            return;
        }
        uint32_t vi = order[k];
        const atlas_opt_vm &vm = s.vs[vi];
        const Caps &d = s.demand[vi];
        std::vector<std::array<uint64_t, 16>> tried;
        bool locked = false;
        int64_t locked_h = -1;
        if (vm.affinity_group != 0) {
            auto it = aff.find(vm.affinity_group);
            if (it != aff.end()) {
                locked = true;
                locked_h = it->second;
            }
        }
        for (size_t hi = 0; hi < c.hosts.size(); hi++) {
            if (locked && (int64_t)hi != locked_h) continue;
            Host &h = c.hosts[hi];
            if (!fits(h, vm, d)) continue;
            std::array<uint64_t, 16> sig{};
            for (int j = 0; j < D; j++) sig[(size_t)j] = h.cap.v[j];
            for (int j = 0; j < D; j++) sig[(size_t)(D + j)] = h.free.v[j];
            sig[12] = (uint64_t)h.active;
            sig[13] = (uint64_t)h.numa;
            sig[14] = (uint64_t)h.power_idle;
            sig[15] = (uint64_t)h.power_peak;
            bool dup = false;
            for (const auto &x : tried)
                if (x == sig) {
                    dup = true;
                    break;
                }
            if (dup) continue;
            tried.push_back(sig);
            bool had_aff = false;
            if (vm.affinity_group != 0 && !locked) {
                aff[vm.affinity_group] = (int64_t)hi;
                had_aff = true;
            }
            int64_t na = active_used + (h.active == 0 ? 1 : 0);
            commit_place(h, vm, d);
            t.update(hi, c.hosts);
            for (int dd = 0; dd < D; dd++)
                if (free_online[dd] >= d.v[dd]) free_online[dd] -= d.v[dd];
            cur[vi] = (int64_t)hi;
            dfs(k + 1, na, moves + (mig_cost(s, vm, h.id) > 0.0 ? 1 : 0));
            cur[vi] = -1;
            for (int dd = 0; dd < D; dd++) free_online[dd] += d.v[dd];
            undo_place(h, vm, d);
            t.update(hi, c.hosts);
            if (had_aff) aff.erase(vm.affinity_group);
        }
    }
};

PlanResult run_exact(const Shared &s, Ctx &c, SegTree &t, bool &ok) {
    PlanResult r;
    r.host_of.assign((size_t)s.N, -1);
    ok = s.N <= s.p.exact_max_vms && s.H <= s.p.exact_max_hosts;
    if (!ok) return r;
    ExactSearch es(s, c, t);
    es.init();
    es.dfs(0, 0, 0);
    if (!es.have || es.aborted) {
        ok = es.have;
        if (!es.have) return r;
    }
    r.host_of = es.best;
    Ctx c2 = build_ctx(s);
    for (uint64_t i = 0; i < s.N; i++) {
        int64_t hi = r.host_of[(size_t)i];
        if (hi >= 0) commit_place(c2.hosts[(size_t)hi], s.vs[i], s.demand[(size_t)i]);
    }
    finalize_moved(s, c2, r);
    return r;
}

/* ---------------------------------------------------------------- metrics */

atlas_opt_metrics compute_metrics(const Shared &s, const Ctx &c, const PlanResult &r) {
    atlas_opt_metrics m{};
    uint64_t active = 0, placed = 0, migrations = 0;
    for (const Host &h : c.hosts)
        if (h.active > 0) active++;
    for (uint64_t i = 0; i < s.N; i++) {
        if (r.host_of[(size_t)i] >= 0) {
            placed++;
            if (r.moved[(size_t)i]) migrations++;
        }
    }
    m.active_hosts = active;
    m.placed_vms = placed;
    m.unplaced_vms = s.N - placed;
    m.migrations = migrations;

    std::array<double, D> used{}, cap{}, mean{};
    double waste_sum = 0.0;
    double energy_w = 0.0;
    for (const Host &h : c.hosts) {
        if (h.active == 0) continue;
        waste_sum += h.waste();
        energy_w += h.energy_w();
        for (int d = 0; d < D; d++) {
            used[d] += (double)(h.cap.v[d] - h.free.v[d]);
            cap[d] += (double)h.cap.v[d];
        }
    }
    for (int d = 0; d < D; d++) {
        double u = cap[d] > 0.0 ? used[d] / cap[d] : 0.0;
        switch (d) {
            case CPU: m.util_cpu = u; break;
            case RAM: m.util_ram = u; break;
            case STO: m.util_storage = u; break;
            case NET: m.util_net = u; break;
            case GPU: m.util_gpu = u; break;
            default: m.util_vram = u; break;
        }
    }
    m.waste = active > 0 ? waste_sum / (double)active : 0.0;
    m.energy_kw = energy_w / 1000.0;

    if (placed > 0) {
        for (uint64_t i = 0; i < s.N; i++) {
            if (r.host_of[(size_t)i] < 0) continue;
            for (int d = 0; d < D; d++) mean[d] += (double)s.demand[(size_t)i].v[d];
        }
        for (int d = 0; d < D; d++) mean[d] /= (double)placed;
    }
    double total_free = 0.0, usable_free = 0.0;
    for (const Host &h : c.hosts) {
        if (!h.online) continue;
        double wf = 0.0;
        for (int d = 0; d < D; d++)
            wf += s.p.w[d] * (h.cap.v[d] ? (double)h.free.v[d] / (double)h.cap.v[d] : 0.0);
        total_free += wf;
        bool can = true;
        for (int d = 0; d < D; d++)
            if ((double)h.free.v[d] < mean[d]) can = false;
        if (can) usable_free += wf;
    }
    m.fragmentation = total_free > 0.0 ? 1.0 - usable_free / total_free : 0.0;

    // Dimensionless composite: every term is normalised to [0,1] and the sum is divided by
    // the total weight, so the objective is comparable across cluster sizes and strategies.
    double peak_w = 0.0;
    for (const Host &h : c.hosts)
        if (h.online) peak_w += (double)h.power_idle + (double)h.power_peak;
    double energy_norm = peak_w > 0.0 ? energy_w / peak_w : 0.0;
    double rejection = s.N > 0 ? (double)(s.N - placed) / (double)s.N : 0.0;
    double num = s.p.w_waste * m.waste + s.p.w_frag * m.fragmentation + s.p.w_energy * energy_norm +
                 s.p.w_migration * (placed ? (double)migrations / (double)placed : 0.0) +
                 s.p.w_active * (s.H ? (double)active / (double)s.H : 0.0) + s.p.w_active * rejection;
    double den = s.p.w_waste + s.p.w_frag + s.p.w_energy + s.p.w_migration + 2.0 * s.p.w_active;
    m.objective = den > 0.0 ? num / den : 0.0;
    return m;
}

}  // namespace atlas::opt

using namespace atlas::opt;

namespace {
enum {
    RC_OK = 0,
    RC_INVALID = -1,
    RC_INTERNAL = -2,
    RC_UNSUPPORTED = -3,
    RC_NOMEM = -4
};
void put_err(char *buf, size_t cap, const char *msg) {
    if (!buf || cap == 0) return;
    std::strncpy(buf, msg, cap - 1);
    buf[cap - 1] = '\0';
}
}  // namespace

extern "C" uint32_t atlas_opt_abi_version(void) { return ATLAS_OPT_ABI_VERSION; }

extern "C" const char *atlas_opt_strategy_name(atlas_opt_strategy s) {
    switch (s) {
        case ATLAS_OPT_FFD: return "ffd";
        case ATLAS_OPT_BFD: return "bfd";
        case ATLAS_OPT_WMRS: return "wmrs";
        case ATLAS_OPT_SA: return "sa";
        case ATLAS_OPT_EXACT: return "exact";
        default: return "unknown";
    }
}

extern "C" void atlas_opt_default_weights(atlas_opt_weights *out) {
    if (!out) return;
    std::memset(out, 0, sizeof(*out));
    out->cpu = 1.0;
    out->ram = 1.0;
    out->storage = 0.6;
    out->net = 0.4;
    out->gpu = 0.8;
    out->vram = 0.8;
    out->fragmentation = 0.5;
    out->energy = 0.02;
    out->migration = 1.0;
    out->waste = 1.0;
    out->active = 0.5;
    out->balance = 0.25;
    out->seed = 0x51A7E5ull;
    out->sa_iterations = 0;
    out->threads = 1;
    out->exact_max_vms = 8;
    out->exact_max_hosts = 6;
}

static int compute_impl(const atlas_opt_host *hosts, uint64_t n_hosts, const atlas_opt_vm *vms, uint64_t n_vms,
                        const atlas_opt_weights *w, atlas_opt_strategy strategy, atlas_opt_plan *plan, char *errbuf,
                        size_t errcap) {
    if (!plan) {
        put_err(errbuf, errcap, "plan is null");
        return RC_INVALID;
    }
    std::memset(plan, 0, sizeof(*plan));
    if ((!hosts && n_hosts > 0) || !w || (!vms && n_vms > 0)) {
        put_err(errbuf, errcap, "null input array");
        return RC_INVALID;
    }
    if (strategy < ATLAS_OPT_FFD || strategy > ATLAS_OPT_EXACT) {
        put_err(errbuf, errcap, "unknown strategy");
        return RC_INVALID;
    }
    Params p = params_of(w);
    Shared s = build_shared(hosts, n_hosts, vms, n_vms, p);

    PlanResult res;
    if (s.N == 0 || s.H == 0) {
        res.host_of.assign((size_t)s.N, -1);
        res.moved.assign((size_t)s.N, 0);
    } else {
        Ctx c = build_ctx(s);
        SegTree t;
        t.build(c.hosts);
        switch (strategy) {
            case ATLAS_OPT_FFD: res = run_ffd(c, t); break;
            case ATLAS_OPT_BFD: res = run_bfd(c, t); break;
            case ATLAS_OPT_WMRS: res = run_wmrs(c, t); break;
            case ATLAS_OPT_SA: {
                bool any_current = false;
                for (uint64_t i = 0; i < s.N; i++)
                    if (s.vs[i].current_host != ATLAS_OPT_HOST_NONE) any_current = true;
                PlanResult base;
                if (any_current) {
                    base = base_from_current(s);
                } else {
                    Ctx c2 = build_ctx(s);
                    SegTree t2;
                    t2.build(c2.hosts);
                    base = run_bfd(c2, t2);
                }
                res = run_sa(s, base);
                break;
            }
            case ATLAS_OPT_EXACT: {
                bool ok = false;
                res = run_exact(s, c, t, ok);
                if (!ok) {
                    put_err(errbuf, errcap, "instance exceeds exact limits");
                    return RC_UNSUPPORTED;
                }
                break;
            }
            default: break;
        }
    }
    if (res.host_of.size() != (size_t)s.N) {
        put_err(errbuf, errcap, "internal: plan length mismatch");
        return RC_INTERNAL;
    }
    {
        Ctx cf = build_ctx(s);
        for (uint64_t i = 0; i < s.N; i++) {
            int64_t hi = res.host_of[(size_t)i];
            if (hi >= 0 && (size_t)hi < cf.hosts.size())
                commit_place(cf.hosts[(size_t)hi], s.vs[i], s.demand[(size_t)i]);
        }
        plan->metrics = compute_metrics(s, cf, res);
    }
    plan->n_vms = s.N;
    plan->n_hosts = s.H;
    if (s.N > 0) {
        plan->vm_ids = (uint64_t *)std::malloc((size_t)s.N * sizeof(uint64_t));
        plan->host_of = (int64_t *)std::malloc((size_t)s.N * sizeof(int64_t));
        plan->moved = (uint8_t *)std::malloc((size_t)s.N * sizeof(uint8_t));
        if (!plan->vm_ids || !plan->host_of || !plan->moved) {
            atlas_opt_plan_free(plan);
            put_err(errbuf, errcap, "out of memory allocating plan");
            return RC_NOMEM;
        }
        for (uint64_t i = 0; i < s.N; i++) {
            plan->vm_ids[i] = s.vs[i].id;
            plan->host_of[i] = res.host_of[(size_t)i];
            plan->moved[i] = res.moved[(size_t)i];
        }
    }
    return RC_OK;
}

extern "C" int atlas_opt_plan_compute(const atlas_opt_host *hosts, uint64_t n_hosts, const atlas_opt_vm *vms,
                                      uint64_t n_vms, const atlas_opt_weights *w, atlas_opt_strategy strategy,
                                      atlas_opt_plan *plan, char *errbuf, size_t errcap) {
    try {
        return compute_impl(hosts, n_hosts, vms, n_vms, w, strategy, plan, errbuf, errcap);
    } catch (const std::bad_alloc &) {
        put_err(errbuf, errcap, "bad_alloc");
        return RC_NOMEM;
    } catch (const std::exception &e) {
        put_err(errbuf, errcap, e.what());
        return RC_INTERNAL;
    } catch (...) {
        put_err(errbuf, errcap, "unknown C++ exception");
        return RC_INTERNAL;
    }
}

extern "C" void atlas_opt_plan_free(atlas_opt_plan *plan) {
    if (!plan) return;
    std::free(plan->vm_ids);
    std::free(plan->host_of);
    std::free(plan->moved);
    std::memset(plan, 0, sizeof(*plan));
}

extern "C" int atlas_opt_validate(const atlas_opt_host *hosts, uint64_t n_hosts, const atlas_opt_vm *vms,
                                  uint64_t n_vms, const atlas_opt_plan *plan, char *errbuf, size_t errcap) {
    try {
        if (!hosts || !vms || !plan) {
            put_err(errbuf, errcap, "null argument");
            return RC_INVALID;
        }
        if (plan->n_vms != n_vms) {
            put_err(errbuf, errcap, "plan size mismatch");
            return RC_INVALID;
        }
        Params def{};
        def.w.fill(1.0);
        def.seed = 1;
        def.threads = 1;
        Shared s = build_shared(hosts, n_hosts, vms, n_vms, def);
        Ctx c = build_ctx(s);
        int violations = 0;
        for (uint64_t i = 0; i < n_vms; i++) {
            if (plan->vm_ids[i] != vms[i].id) violations++;
            int64_t hi = plan->host_of[i];
            if (hi < 0) continue;
            if ((uint64_t)hi >= n_hosts) {
                violations++;
                put_err(errbuf, errcap, "host index out of range");
                continue;
            }
            Host &h = c.hosts[(size_t)hi];
            if (!fits(h, vms[i], s.demand[(size_t)i])) {
                violations++;
                put_err(errbuf, errcap, "capacity/affinity/numa violation");
                continue;
            }
            commit_place(h, vms[i], s.demand[(size_t)i]);
        }
        std::unordered_map<uint32_t, uint64_t> aff;
        for (uint64_t i = 0; i < n_vms; i++) {
            const atlas_opt_vm &vm = vms[i];
            if (vm.affinity_group == 0 || plan->host_of[i] < 0) continue;
            auto it = aff.find(vm.affinity_group);
            if (it == aff.end()) aff[vm.affinity_group] = (uint64_t)plan->host_of[i];
            else if (it->second != (uint64_t)plan->host_of[i]) violations++;
        }
        if (violations > 0 && errcap > 1) {
            char buf[160];
            std::snprintf(buf, sizeof(buf), "%d violation(s)", violations);
            put_err(errbuf, errcap, buf);
        }
        return violations;
    } catch (const std::exception &e) {
        put_err(errbuf, errcap, e.what());
        return RC_INTERNAL;
    } catch (...) {
        put_err(errbuf, errcap, "unknown C++ exception");
        return RC_INTERNAL;
    }
}
