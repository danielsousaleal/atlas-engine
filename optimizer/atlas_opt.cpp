#include "../bindings/atlas_opt.h"

#include <algorithm>
#include <atomic>
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <limits>
#include <new>
#include <stdexcept>
#include <string>
#include <thread>
#include <utility>
#include <vector>

namespace {

constexpr int R = 6;
constexpr double EPS = 1e-9;
constexpr double BIG = 1e300;
constexpr uint32_t MAX_THREADS = 12;

struct Error {
    int code;
    std::string msg;
    Error(int c, std::string m) : code(c), msg(std::move(m)) {}
};

struct Options {
    uint64_t seed = 1;
    uint32_t max_iters = 0;
    uint32_t threads = 0;
    uint32_t sa_restarts = 4;
    double sa_start_temp = 2.0;
    double sa_min_temp = 0.01;
    double w_hosts = 10.0;
    double w_waste = 2.0;
    double w_power = 0.5;
    double w_migration = 0.2;
    double w_reject = 1000.0;
    double w_frag = 1.0;
    double w_res[R] = { 0.25, 0.25, 0.10, 0.10, 0.15, 0.15 };
    uint32_t exact_max_vms = 12;
    uint32_t exact_max_hosts = 6;
    uint64_t exact_node_limit = 1000000;
};

const double UNIT_W[R] = { 1.0, 1.0 / 1024.0, 1.0 / 1024.0, 1.0 / 10000.0, 8.0, 1.0 / 16384.0 };

struct Rng {
    uint64_t s;
    explicit Rng(uint64_t seed) : s(seed ? seed : 0x9e3779b97f4a7c15ULL) {}
    uint64_t next() {
        uint64_t z = (s += 0x9e3779b97f4a7c15ULL);
        z = (z ^ (z >> 30)) * 0xbf58476d1ce4e5b9ULL;
        z = (z ^ (z >> 27)) * 0x94d049bb133111ebULL;
        return z ^ (z >> 31);
    }
    double unit() {
        return (double)(next() >> 11) * (1.0 / 9007199254740992.0);
    }
};

struct HostRec {
    double cap[R];
    uint8_t online;
    double idle_w;
    double peak_w;
    uint32_t numa_nodes;
    uint32_t orig;
    uint64_t id;
};

struct Model {
    uint32_t nh = 0;
    uint32_t nvm = 0;
    uint32_t ng = 0;
    std::vector<double> cap;
    std::vector<uint8_t> online;
    std::vector<double> idle_w;
    std::vector<double> peak_w;
    std::vector<uint32_t> numa_nodes;
    std::vector<uint32_t> orig_host;
    std::vector<uint64_t> host_id;
    std::vector<uint32_t> node_off;
    uint32_t total_nodes = 0;
    std::vector<uint32_t> group_start;
    std::vector<uint32_t> group_list;
    std::vector<uint32_t> group_of_vm;
    std::vector<uint32_t> group_size;
    std::vector<double> gd;
    std::vector<double> g_volume;
    std::vector<double> g_mig_cost;
    std::vector<std::vector<uint32_t>> anti;
    bool has_anti = false;
    std::vector<std::vector<std::pair<uint32_t, double>>> node_cpu_req;
    std::vector<std::vector<std::pair<uint32_t, double>>> node_ram_req;
    bool has_numa = false;
    std::vector<int32_t> vm_current;
    std::vector<double> vm_mig;
    std::vector<uint32_t> order;
    std::vector<uint32_t> online_hosts;
    double ref_cap[R] = { 1, 1, 1, 1, 1, 1 };
};

struct Uf {
    std::vector<uint32_t> p;
    explicit Uf(uint32_t n) : p(n) {
        for (uint32_t i = 0; i < n; i++) p[i] = i;
    }
    uint32_t find(uint32_t x) {
        while (p[x] != x) {
            p[x] = p[p[x]];
            x = p[x];
        }
        return x;
    }
    void unite(uint32_t a, uint32_t b) {
        a = find(a);
        b = find(b);
        if (a != b) p[std::max(a, b)] = std::min(a, b);
    }
};

void build_model(const atlas_opt_host_t *hosts, uint32_t n_hosts,
                 const atlas_opt_vm_t *vms, uint32_t n_vms,
                 const Options &, Model &m) {
    m.nh = n_hosts;
    m.nvm = n_vms;
    std::vector<HostRec> recs(n_hosts);
    double maxcap[R] = { 0, 0, 0, 0, 0, 0 };
    for (uint32_t i = 0; i < n_hosts; i++) {
        const atlas_opt_host_t &h = hosts[i];
        HostRec &r = recs[i];
        r.cap[0] = (double)h.threads;
        r.cap[1] = (double)h.ram_mb;
        r.cap[2] = (double)h.storage_gb;
        r.cap[3] = (double)h.net_mbps;
        r.cap[4] = (double)h.gpu_count;
        r.cap[5] = (double)h.vram_mb;
        r.online = h.online ? 1 : 0;
        r.idle_w = h.idle_watts > 0 ? h.idle_watts : 0.0;
        r.peak_w = h.peak_watts > r.idle_w ? h.peak_watts : r.idle_w;
        r.numa_nodes = h.numa_nodes == 0 ? 1u : h.numa_nodes;
        r.orig = i;
        r.id = h.id;
        for (int k = 0; k < R; k++) if (r.cap[k] > maxcap[k]) maxcap[k] = r.cap[k];
    }
    for (int k = 0; k < R; k++) m.ref_cap[k] = maxcap[k] > 0 ? maxcap[k] : 1.0;
    auto rank_of = [&](const HostRec &r) {
        double s = 0;
        for (int k = 0; k < R; k++) s += r.cap[k] / m.ref_cap[k];
        return s;
    };
    std::stable_sort(recs.begin(), recs.end(), [&](const HostRec &a, const HostRec &b) {
        return rank_of(a) > rank_of(b);
    });
    m.cap.resize((size_t)n_hosts * R);
    m.online.resize(n_hosts);
    m.idle_w.resize(n_hosts);
    m.peak_w.resize(n_hosts);
    m.numa_nodes.resize(n_hosts);
    m.orig_host.resize(n_hosts);
    m.host_id.resize(n_hosts);
    m.node_off.resize(n_hosts);
    uint32_t total_nodes = 0;
    for (uint32_t i = 0; i < n_hosts; i++) {
        const HostRec &r = recs[i];
        for (int k = 0; k < R; k++) m.cap[(size_t)i * R + k] = r.cap[k];
        m.online[i] = r.online;
        m.idle_w[i] = r.idle_w;
        m.peak_w[i] = r.peak_w;
        m.numa_nodes[i] = r.numa_nodes;
        m.orig_host[i] = r.orig;
        m.host_id[i] = r.id;
        m.node_off[i] = total_nodes;
        total_nodes += r.numa_nodes;
        if (r.online) m.online_hosts.push_back(i);
    }
    m.total_nodes = total_nodes;

    bool any_aff = false, any_anti = false, any_numa = false;
    for (uint32_t i = 0; i < n_vms; i++) {
        if (vms[i].affinity_len > 0) any_aff = true;
        if (vms[i].anti_len > 0) any_anti = true;
        if (vms[i].numa_strict && vms[i].numa_node >= 0) any_numa = true;
    }
    m.group_of_vm.resize(n_vms);
    if (any_aff) {
        Uf uf(n_vms);
        for (uint32_t i = 0; i < n_vms; i++) {
            for (uint32_t k = 0; k < vms[i].affinity_len; k++) {
                uint32_t j = vms[i].affinity[k];
                if (j >= n_vms) throw Error(ATLAS_OPT_ERR_INVALID, "affinity index out of range");
                uf.unite(i, j);
            }
        }
        std::vector<int32_t> root_gid(n_vms, -1);
        uint32_t ng = 0;
        for (uint32_t i = 0; i < n_vms; i++) {
            uint32_t r = uf.find(i);
            if (root_gid[r] < 0) root_gid[r] = (int32_t)(ng++);
            m.group_of_vm[i] = (uint32_t)root_gid[r];
        }
        m.ng = ng;
    } else {
        for (uint32_t i = 0; i < n_vms; i++) m.group_of_vm[i] = i;
        m.ng = n_vms;
    }
    m.group_size.assign(m.ng, 0);
    for (uint32_t i = 0; i < n_vms; i++) m.group_size[m.group_of_vm[i]]++;
    m.group_start.assign((size_t)m.ng + 1, 0);
    for (uint32_t g = 0; g < m.ng; g++) m.group_start[g + 1] = m.group_start[g] + m.group_size[g];
    m.group_list.resize(n_vms);
    {
        std::vector<uint32_t> cur(m.ng, 0);
        for (uint32_t i = 0; i < n_vms; i++) {
            uint32_t g = m.group_of_vm[i];
            m.group_list[m.group_start[g] + cur[g]++] = i;
        }
    }
    m.gd.assign((size_t)m.ng * R, 0.0);
    m.g_mig_cost.assign(m.ng, 0.0);
    m.vm_current.resize(n_vms);
    m.vm_mig.resize(n_vms);
    for (uint32_t i = 0; i < n_vms; i++) {
        const atlas_opt_vm_t &v = vms[i];
        if (v.overcommit > 2) throw Error(ATLAS_OPT_ERR_INVALID, "invalid overcommit policy");
        if (v.current_host < -1 || v.current_host >= (int32_t)n_hosts)
            throw Error(ATLAS_OPT_ERR_INVALID, "current_host out of range");
        if (v.numa_strict && v.numa_node < 0)
            throw Error(ATLAS_OPT_ERR_INVALID, "strict numa requires numa_node");
        if (v.anti_len > 0 && v.anti == nullptr) throw Error(ATLAS_OPT_ERR_NULL, "null anti array");
        if (v.affinity_len > 0 && v.affinity == nullptr) throw Error(ATLAS_OPT_ERR_NULL, "null affinity array");
        for (uint32_t k = 0; k < v.anti_len; k++) {
            if (v.anti[k] >= n_vms) throw Error(ATLAS_OPT_ERR_INVALID, "anti index out of range");
            if (v.anti[k] == i) throw Error(ATLAS_OPT_ERR_INVALID, "self anti-affinity");
        }
        double cpu_ratio = v.overcommit == 2 ? 2.0 : (v.overcommit == 1 ? 1.25 : 1.0);
        double ram_ratio = v.overcommit == 2 ? 1.5 : 1.0;
        double d[R];
        d[0] = (double)v.vcpu_max / cpu_ratio;
        d[1] = (double)v.ram_max_mb / ram_ratio;
        d[2] = (double)v.storage_gb;
        d[3] = (double)v.net_mbps;
        d[4] = (double)v.gpu;
        d[5] = (double)v.vram_mb;
        uint32_t g = m.group_of_vm[i];
        for (int k = 0; k < R; k++) m.gd[(size_t)g * R + k] += d[k];
        double mc = v.migration_cost > 0 ? (double)v.migration_cost : 1.0 + (double)v.storage_gb / 100.0;
        m.vm_mig[i] = mc;
        m.g_mig_cost[g] += mc;
        m.vm_current[i] = v.current_host;
    }
    m.g_volume.assign(m.ng, 0.0);
    for (uint32_t g = 0; g < m.ng; g++) {
        double vol = 0;
        for (int k = 0; k < R; k++) vol += m.gd[(size_t)g * R + k] / m.ref_cap[k];
        m.g_volume[g] = vol;
    }
    m.order.resize(m.ng);
    for (uint32_t g = 0; g < m.ng; g++) m.order[g] = g;
    std::stable_sort(m.order.begin(), m.order.end(), [&](uint32_t a, uint32_t b) {
        if (m.g_volume[a] != m.g_volume[b]) return m.g_volume[a] > m.g_volume[b];
        return a < b;
    });
    if (any_anti) {
        m.anti.assign(m.ng, {});
        for (uint32_t i = 0; i < n_vms; i++) {
            for (uint32_t k = 0; k < vms[i].anti_len; k++) {
                uint32_t j = vms[i].anti[k];
                uint32_t gi = m.group_of_vm[i];
                uint32_t gj = m.group_of_vm[j];
                if (gi == gj)
                    throw Error(ATLAS_OPT_ERR_INVALID, "anti-affinity pair inside same affinity group");
                m.anti[gi].push_back(gj);
                m.anti[gj].push_back(gi);
            }
        }
        for (uint32_t g = 0; g < m.ng; g++) {
            auto &v = m.anti[g];
            std::sort(v.begin(), v.end());
            v.erase(std::unique(v.begin(), v.end()), v.end());
            if (!v.empty()) m.has_anti = true;
        }
    }
    if (any_numa) {
        m.has_numa = true;
        m.node_cpu_req.resize(m.ng);
        m.node_ram_req.resize(m.ng);
        for (uint32_t i = 0; i < n_vms; i++) {
            const atlas_opt_vm_t &v = vms[i];
            if (!v.numa_strict || v.numa_node < 0) continue;
            uint32_t g = m.group_of_vm[i];
            uint32_t node = (uint32_t)v.numa_node;
            double ratio_c = v.overcommit == 2 ? 2.0 : (v.overcommit == 1 ? 1.25 : 1.0);
            double ratio_r = v.overcommit == 2 ? 1.5 : 1.0;
            double dc = (double)v.vcpu_max / ratio_c;
            double dr = (double)v.ram_max_mb / ratio_r;
            auto add_req = [](std::vector<std::pair<uint32_t, double>> &list, uint32_t node, double val) {
                for (auto &e : list) {
                    if (e.first == node) {
                        e.second += val;
                        return;
                    }
                }
                list.push_back({ node, val });
            };
            add_req(m.node_cpu_req[g], node, dc);
            add_req(m.node_ram_req[g], node, dr);
        }
    }
}

struct State {
    const Model *m;
    const Options *o;
    std::vector<double> used;
    std::vector<int32_t> group_host;
    std::vector<std::vector<uint32_t>> host_groups;
    std::vector<int32_t> group_pos;
    std::vector<uint32_t> active_list;
    std::vector<int32_t> active_pos;
    std::vector<double> node_cpu_used;
    std::vector<double> node_ram_used;
    std::vector<uint32_t> unplaced;
    std::vector<int32_t> unplaced_pos;
    double sum_waste = 0;
    double sum_energy_kw = 0;
    double sum_u[R] = { 0, 0, 0, 0, 0, 0 };
    double sum_u2[R] = { 0, 0, 0, 0, 0, 0 };
    double mig_cost = 0;
    uint32_t active_count = 0;
    uint32_t migrations = 0;
    uint32_t placed_vms = 0;
    std::vector<double> score_w;
    double penalty_scale = 0;
    uint32_t base = 1;
    std::vector<double> tree_mx;
    std::vector<double> tree_min;
    bool tree_built = false;

    State(const Model *mm, const Options *oo) : m(mm), o(oo) {
        uint32_t nh = m->nh;
        used.assign((size_t)nh * R, 0.0);
        group_host.assign(m->ng, -1);
        host_groups.resize(nh);
        group_pos.assign(m->ng, -1);
        active_pos.assign(nh, -1);
        unplaced_pos.assign(m->ng, -1);
        if (m->has_numa) {
            node_cpu_used.assign(m->total_nodes, 0.0);
            node_ram_used.assign(m->total_nodes, 0.0);
        }
        score_w.assign(R, 0.0);
        for (uint32_t g = 0; g < m->ng; g++) {
            unplaced.push_back(g);
            unplaced_pos[g] = (int32_t)unplaced.size() - 1;
        }
    }

    double host_free_fraction(int h, int r) const {
        double cap = m->cap[(size_t)h * R + r];
        if (cap <= 0) return 0.0;
        double rem = cap - used[(size_t)h * R + r];
        if (rem < 0) rem = 0;
        if (rem > cap) rem = cap;
        return rem / cap;
    }

    double host_waste(int h) const {
        double w = 0;
        for (int r = 0; r < R; r++) w += o->w_res[r] * host_free_fraction(h, r);
        return w;
    }

    double host_energy_kw(int h) const {
        double maxu = 0;
        for (int r = 0; r < R; r++) {
            double cap = m->cap[(size_t)h * R + r];
            if (cap <= 0) continue;
            double u = used[(size_t)h * R + r] / cap;
            if (u < 0) u = 0;
            if (u > 1) u = 1;
            if (u > maxu) maxu = u;
        }
        double e = m->idle_w[h] + (m->peak_w[h] - m->idle_w[h]) * maxu;
        return e / 1000.0;
    }

    void agg_remove_host(uint32_t h) {
        active_count--;
        sum_waste -= host_waste((int)h);
        sum_energy_kw -= host_energy_kw((int)h);
        for (int r = 0; r < R; r++) {
            double cap = m->cap[(size_t)h * R + r];
            if (cap <= 0) continue;
            double u = used[(size_t)h * R + r] / cap;
            sum_u[r] -= u;
            sum_u2[r] -= u * u;
        }
    }

    void agg_add_host(uint32_t h) {
        active_count++;
        sum_waste += host_waste((int)h);
        sum_energy_kw += host_energy_kw((int)h);
        for (int r = 0; r < R; r++) {
            double cap = m->cap[(size_t)h * R + r];
            if (cap <= 0) continue;
            double u = used[(size_t)h * R + r] / cap;
            sum_u[r] += u;
            sum_u2[r] += u * u;
        }
    }

    double compute_frag() const {
        double wsum = 0, acc = 0;
        for (int r = 0; r < R; r++) {
            if (o->w_res[r] <= 0) continue;
            wsum += o->w_res[r];
            if (sum_u[r] > EPS) {
                double fr = 1.0 - sum_u2[r] / sum_u[r];
                if (fr < 0) fr = 0;
                if (fr > 1) fr = 1;
                acc += o->w_res[r] * fr;
            }
        }
        if (wsum <= 0) return 0;
        return acc / wsum;
    }

    double compute_objective() const {
        uint32_t rejected = m->nvm - placed_vms;
        return o->w_hosts * (double)active_count
             + o->w_waste * sum_waste
             + o->w_power * sum_energy_kw
             + o->w_frag * compute_frag()
             + o->w_migration * mig_cost
             + o->w_reject * (double)rejected;
    }

    void set_score(const std::vector<double> &sw, double ps) {
        score_w = sw;
        penalty_scale = ps;
    }

    double leaf_min_score(uint32_t h) const {
        double s = 0;
        for (int r = 0; r < R; r++) {
            double rem = m->cap[(size_t)h * R + r] - used[(size_t)h * R + r];
            s += score_w[r] * rem;
        }
        if (host_groups[h].empty()) s += penalty_scale * m->idle_w[h];
        return s;
    }

    void leaf_fill(uint32_t pos, uint32_t node) {
        if (pos >= m->nh) {
            for (int r = 0; r < R; r++) tree_mx[(size_t)node * R + r] = -BIG;
            tree_min[node] = BIG;
            return;
        }
        if (!m->online[pos]) {
            for (int r = 0; r < R; r++) tree_mx[(size_t)node * R + r] = -BIG;
            tree_min[node] = BIG;
            return;
        }
        for (int r = 0; r < R; r++) {
            tree_mx[(size_t)node * R + r] =
                m->cap[(size_t)pos * R + r] - used[(size_t)pos * R + r];
        }
        tree_min[node] = leaf_min_score(pos);
    }

    void combine_node(uint32_t node) {
        uint32_t l = node * 2, r = node * 2 + 1;
        for (int k = 0; k < R; k++) {
            double a = tree_mx[(size_t)l * R + k];
            double b = tree_mx[(size_t)r * R + k];
            tree_mx[(size_t)node * R + k] = a > b ? a : b;
        }
        tree_min[node] = tree_min[l] < tree_min[r] ? tree_min[l] : tree_min[r];
    }

    void build_tree() {
        if (m->nh == 0) return;
        base = 1;
        while (base < m->nh) base <<= 1;
        tree_mx.assign((size_t)2 * base * R, -BIG);
        tree_min.assign((size_t)2 * base, BIG);
        for (uint32_t p = 0; p < base; p++) leaf_fill(p, base + p);
        for (uint32_t node = base - 1; node >= 1; node--) combine_node(node);
        tree_built = true;
    }

    void idx_update(uint32_t h) {
        if (!tree_built || h >= m->nh) return;
        uint32_t node = base + h;
        leaf_fill(h, node);
        while (node > 1) {
            node >>= 1;
            combine_node(node);
        }
    }

    bool tree_node_can_fit(uint32_t node, const double *d) const {
        for (int r = 0; r < R; r++) {
            if (tree_mx[(size_t)node * R + r] + EPS < d[r]) return false;
        }
        return true;
    }

    bool can_place_leaf(uint32_t g, uint32_t h) const {
        if (h >= m->nh || !m->online[h]) return false;
        const double *d = &m->gd[(size_t)g * R];
        for (int r = 0; r < R; r++) {
            if (used[(size_t)h * R + r] + d[r] > m->cap[(size_t)h * R + r] + EPS) return false;
        }
        if (m->has_anti && !m->anti[g].empty()) {
            for (uint32_t ag : m->anti[g]) {
                if (ag != g && group_host[ag] == (int32_t)h) return false;
            }
        }
        if (m->has_numa) {
            const auto &cr = m->node_cpu_req[g];
            if (!cr.empty()) {
                double ncap_c = m->cap[(size_t)h * R + 0] / (double)m->numa_nodes[h];
                double ncap_r = m->cap[(size_t)h * R + 1] / (double)m->numa_nodes[h];
                for (const auto &e : cr) {
                    uint32_t node = e.first;
                    if (node >= m->numa_nodes[h]) return false;
                    double cur = node_cpu_used[m->node_off[h] + node];
                    if (cur + e.second > ncap_c + EPS) return false;
                }
                const auto &rr = m->node_ram_req[g];
                for (const auto &e : rr) {
                    uint32_t node = e.first;
                    if (node >= m->numa_nodes[h]) return false;
                    double cur = node_ram_used[m->node_off[h] + node];
                    if (cur + e.second > ncap_r + EPS) return false;
                }
            }
        }
        return true;
    }

    int find_first_rec(uint32_t node, uint32_t g, int32_t exclude, const double *d) const {
        if (!tree_node_can_fit(node, d)) return -1;
        if (node >= base) {
            uint32_t pos = node - base;
            if (pos >= m->nh || (int32_t)pos == exclude) return -1;
            return can_place_leaf(g, pos) ? (int)pos : -1;
        }
        int res = find_first_rec(node * 2, g, exclude, d);
        if (res >= 0) return res;
        return find_first_rec(node * 2 + 1, g, exclude, d);
    }

    int find_first(uint32_t g, int32_t exclude) const {
        if (m->nh == 0 || !tree_built) return -1;
        const double *d = &m->gd[(size_t)g * R];
        if (!tree_node_can_fit(1, d)) return -1;
        return find_first_rec(1, g, exclude, d);
    }

    double leaf_actual_score(uint32_t, uint32_t h, const double *d) const {
        double s = 0;
        for (int r = 0; r < R; r++) {
            double rem = m->cap[(size_t)h * R + r] - used[(size_t)h * R + r] - d[r];
            s += score_w[r] * rem;
        }
        if (host_groups[h].empty()) s += penalty_scale * m->idle_w[h];
        return s;
    }

    void best_rec(uint32_t node, uint32_t g, int32_t exclude, const double *d,
                  double dotd, int32_t &best_host, double &best_score) const {
        if (!tree_node_can_fit(node, d)) return;
        double lb = tree_min[node] - dotd;
        if (best_host >= 0 && lb >= best_score - EPS) return;
        if (node >= base) {
            uint32_t pos = node - base;
            if (pos >= m->nh || (int32_t)pos == exclude) return;
            if (!can_place_leaf(g, pos)) return;
            double sc = leaf_actual_score(g, pos, d);
            if (best_host < 0 || sc < best_score - 1e-12) {
                best_host = (int32_t)pos;
                best_score = sc;
            }
            return;
        }
        uint32_t c1 = node * 2, c2 = node * 2 + 1;
        if (tree_min[c2] < tree_min[c1]) std::swap(c1, c2);
        best_rec(c1, g, exclude, d, dotd, best_host, best_score);
        best_rec(c2, g, exclude, d, dotd, best_host, best_score);
    }

    int find_best(uint32_t g, int32_t exclude) const {
        if (m->nh == 0 || !tree_built) return -1;
        const double *d = &m->gd[(size_t)g * R];
        if (!tree_node_can_fit(1, d)) return -1;
        double dotd = 0;
        for (int r = 0; r < R; r++) dotd += score_w[r] * d[r];
        int32_t best_host = -1;
        double best_score = BIG;
        best_rec(1, g, exclude, d, dotd, best_host, best_score);
        return best_host;
    }

    void node_add(uint32_t g, uint32_t h, double sign) {
        if (!m->has_numa) return;
        const auto &cr = m->node_cpu_req[g];
        const auto &rr = m->node_ram_req[g];
        if (cr.empty() && rr.empty()) return;
        for (const auto &e : cr) {
            uint32_t idx = m->node_off[h] + e.first;
            if (idx < node_cpu_used.size()) node_cpu_used[idx] += sign * e.second;
        }
        for (const auto &e : rr) {
            uint32_t idx = m->node_off[h] + e.first;
            if (idx < node_ram_used.size()) node_ram_used[idx] += sign * e.second;
        }
    }

    void unplaced_remove(uint32_t g) {
        int32_t pos = unplaced_pos[g];
        if (pos < 0) return;
        uint32_t last = unplaced.back();
        unplaced[(size_t)pos] = last;
        unplaced_pos[last] = pos;
        unplaced.pop_back();
        unplaced_pos[g] = -1;
    }

    void unplaced_add(uint32_t g) {
        if (unplaced_pos[g] >= 0) return;
        unplaced_pos[g] = (int32_t)unplaced.size();
        unplaced.push_back(g);
    }

    void raw_place(uint32_t g, uint32_t h) {
        bool was_active = !host_groups[h].empty();
        if (was_active) agg_remove_host(h);
        const double *d = &m->gd[(size_t)g * R];
        for (int r = 0; r < R; r++) used[(size_t)h * R + r] += d[r];
        node_add(g, h, 1.0);
        group_host[g] = (int32_t)h;
        group_pos[g] = (int32_t)host_groups[h].size();
        host_groups[h].push_back(g);
        if (!was_active) {
            active_pos[h] = (int32_t)active_list.size();
            active_list.push_back(h);
        }
        agg_add_host(h);
        uint32_t start = m->group_start[g];
        uint32_t end = m->group_start[g + 1];
        for (uint32_t k = start; k < end; k++) {
            uint32_t vm = m->group_list[k];
            if (m->vm_current[vm] >= 0 && m->vm_current[vm] != (int32_t)m->orig_host[h]) {
                migrations++;
                mig_cost += m->vm_mig[vm];
            }
        }
        placed_vms += end - start;
        unplaced_remove(g);
        idx_update(h);
    }

    void raw_unplace(uint32_t g) {
        int32_t hi = group_host[g];
        if (hi < 0) return;
        uint32_t h = (uint32_t)hi;
        agg_remove_host(h);
        const double *d = &m->gd[(size_t)g * R];
        for (int r = 0; r < R; r++) used[(size_t)h * R + r] -= d[r];
        node_add(g, h, -1.0);
        int32_t pos = group_pos[g];
        uint32_t last = host_groups[h].back();
        host_groups[h][(size_t)pos] = last;
        group_pos[last] = pos;
        host_groups[h].pop_back();
        group_pos[g] = -1;
        group_host[g] = -1;
        if (host_groups[h].empty()) {
            int32_t apos = active_pos[h];
            uint32_t alast = active_list.back();
            active_list[(size_t)apos] = alast;
            active_pos[alast] = apos;
            active_list.pop_back();
            active_pos[h] = -1;
        } else {
            agg_add_host(h);
        }
        uint32_t start = m->group_start[g];
        uint32_t end = m->group_start[g + 1];
        for (uint32_t k = start; k < end; k++) {
            uint32_t vm = m->group_list[k];
            if (m->vm_current[vm] >= 0 && m->vm_current[vm] != (int32_t)m->orig_host[h]) {
                migrations--;
                mig_cost -= m->vm_mig[vm];
            }
        }
        placed_vms -= end - start;
        unplaced_add(g);
        idx_update(h);
    }

    void reset_to_empty() {
        std::fill(used.begin(), used.end(), 0.0);
        std::fill(group_host.begin(), group_host.end(), -1);
        for (auto &v : host_groups) v.clear();
        std::fill(group_pos.begin(), group_pos.end(), -1);
        active_list.clear();
        std::fill(active_pos.begin(), active_pos.end(), -1);
        if (!node_cpu_used.empty()) {
            std::fill(node_cpu_used.begin(), node_cpu_used.end(), 0.0);
            std::fill(node_ram_used.begin(), node_ram_used.end(), 0.0);
        }
        unplaced.clear();
        std::fill(unplaced_pos.begin(), unplaced_pos.end(), -1);
        for (uint32_t g = 0; g < m->ng; g++) {
            unplaced_pos[g] = (int32_t)unplaced.size();
            unplaced.push_back(g);
        }
        sum_waste = 0;
        sum_energy_kw = 0;
        for (int r = 0; r < R; r++) {
            sum_u[r] = 0;
            sum_u2[r] = 0;
        }
        mig_cost = 0;
        active_count = 0;
        migrations = 0;
        placed_vms = 0;
    }

    void load_gh(const std::vector<int32_t> &gh) {
        reset_to_empty();
        for (uint32_t g = 0; g < m->ng; g++) {
            int32_t h = gh[g];
            if (h < 0 || (uint32_t)h >= m->nh) continue;
            uint32_t hu = (uint32_t)h;
            const double *d = &m->gd[(size_t)g * R];
            for (int r = 0; r < R; r++) used[(size_t)hu * R + r] += d[r];
            node_add(g, hu, 1.0);
            group_host[g] = h;
            group_pos[g] = (int32_t)host_groups[hu].size();
            host_groups[hu].push_back(g);
            uint32_t start = m->group_start[g];
            uint32_t end = m->group_start[g + 1];
            for (uint32_t k = start; k < end; k++) {
                uint32_t vm = m->group_list[k];
                if (m->vm_current[vm] >= 0 && m->vm_current[vm] != (int32_t)m->orig_host[hu]) {
                    migrations++;
                    mig_cost += m->vm_mig[vm];
                }
            }
            placed_vms += end - start;
            unplaced_remove(g);
        }
        for (uint32_t h = 0; h < m->nh; h++) {
            if (!host_groups[h].empty()) {
                active_pos[h] = (int32_t)active_list.size();
                active_list.push_back(h);
                agg_add_host(h);
            }
        }
        build_tree();
    }

    bool group_common_current_host(uint32_t g, int32_t &out_h) const {
        uint32_t start = m->group_start[g];
        uint32_t end = m->group_start[g + 1];
        int32_t h = m->vm_current[m->group_list[start]];
        if (h < 0 || (uint32_t)h >= m->nh) return false;
        for (uint32_t k = start + 1; k < end; k++) {
            if (m->vm_current[m->group_list[k]] != h) return false;
        }
        uint32_t internal = 0;
        while (internal < m->nh && m->orig_host[internal] != (uint32_t)h) internal++;
        if (internal >= m->nh) return false;
        out_h = (int32_t)internal;
        return true;
    }

    void load_from_current() {
        reset_to_empty();
        build_tree();
        for (uint32_t idx = 0; idx < m->order.size(); idx++) {
            uint32_t g = m->order[idx];
            int32_t h = -1;
            if (!group_common_current_host(g, h)) continue;
            if (can_place_leaf(g, (uint32_t)h)) raw_place(g, (uint32_t)h);
        }
    }

    bool validate_host_local(uint32_t h) const {
        if (h >= m->nh) return false;
        if (!host_groups[h].empty() && !m->online[h]) return false;
        for (int r = 0; r < R; r++) {
            if (used[(size_t)h * R + r] > m->cap[(size_t)h * R + r] + EPS) return false;
        }
        if (m->has_numa) {
            double ncap_c = m->cap[(size_t)h * R + 0] / (double)m->numa_nodes[h];
            double ncap_r = m->cap[(size_t)h * R + 1] / (double)m->numa_nodes[h];
            for (uint32_t node = 0; node < m->numa_nodes[h]; node++) {
                uint32_t idx = m->node_off[h] + node;
                if (idx < node_cpu_used.size() && node_cpu_used[idx] > ncap_c + EPS) return false;
                if (idx < node_ram_used.size() && node_ram_used[idx] > ncap_r + EPS) return false;
            }
        }
        if (m->has_anti) {
            for (uint32_t g : host_groups[h]) {
                for (uint32_t ag : m->anti[g]) {
                    if (ag != g && group_host[ag] == (int32_t)h) return false;
                }
            }
        }
        return true;
    }
};

void reset_state_empty_with_tree(State &s, const std::vector<double> &sw, double penalty) {
    s.set_score(sw, penalty);
    s.build_tree();
}

std::vector<double> weighted_score_weights(const Model &m, const Options &o) {
    std::vector<double> sw(R);
    for (int r = 0; r < R; r++) sw[r] = o.w_res[r] / m.ref_cap[r];
    return sw;
}

void run_greedy(State &s, int mode) {
    const Model &m = *s.m;
    for (uint32_t idx = 0; idx < m.order.size(); idx++) {
        uint32_t g = m.order[idx];
        int h = -1;
        if (mode == ATLAS_OPT_FFD) {
            h = s.find_first(g, -1);
        } else {
            h = s.find_best(g, -1);
        }
        if (h >= 0) s.raw_place(g, (uint32_t)h);
        if (h < 0) {
            bool fits_any = false;
            for (uint32_t oh : m.online_hosts) {
                if (s.can_place_leaf(g, oh)) {
                    fits_any = true;
                    break;
                }
            }
            (void)fits_any;
        }
    }
}

struct MetricsOut {
    atlas_opt_metrics_t *out;
};

void fill_metrics_from_state(const State &s, atlas_opt_metrics_t *out,
                             uint64_t iterations, uint64_t states_evaluated,
                             uint32_t threads_used, uint32_t exact_proven,
                             uint32_t exact_hit_limit) {
    const Model &m = *s.m;
    double sum_used[R] = { 0, 0, 0, 0, 0, 0 };
    double sum_cap[R] = { 0, 0, 0, 0, 0, 0 };
    for (uint32_t h : s.active_list) {
        for (int r = 0; r < R; r++) {
            double cap = m.cap[(size_t)h * R + r];
            if (cap <= 0) continue;
            sum_used[r] += s.used[(size_t)h * R + r];
            sum_cap[r] += cap;
        }
    }
    auto util = [&](int r) {
        return sum_cap[r] > 0 ? sum_used[r] / sum_cap[r] : 0.0;
    };
    out->active_hosts = s.active_count;
    out->placed_vms = s.placed_vms;
    out->rejected_vms = m.nvm - s.placed_vms;
    out->migrations = s.migrations;
    out->cpu_utilization = util(0);
    out->ram_utilization = util(1);
    out->storage_utilization = util(2);
    out->net_utilization = util(3);
    out->gpu_utilization = util(4);
    out->vram_utilization = util(5);
    out->waste = s.sum_waste;
    out->fragmentation = s.compute_frag();
    out->energy_watts = s.sum_energy_kw * 1000.0;
    out->migration_cost = s.mig_cost;
    out->objective = s.compute_objective();
    out->iterations = iterations;
    out->states_evaluated = states_evaluated;
    out->threads_used = threads_used;
    out->exact_proven = exact_proven;
    out->exact_hit_limit = exact_hit_limit;
    out->error_code = ATLAS_OPT_OK;
}

void write_plan(const Model &m, const std::vector<int32_t> &gh, uint32_t strategy,
                atlas_opt_plan_t *plan) {
    plan->assignment = nullptr;
    if (m.nvm > 0) {
        int32_t *arr = (int32_t *)std::malloc((size_t)m.nvm * sizeof(int32_t));
        if (!arr) throw std::bad_alloc();
        for (uint32_t i = 0; i < m.nvm; i++) {
            int32_t h = gh[m.group_of_vm[i]];
            arr[i] = h >= 0 ? (int32_t)m.orig_host[(uint32_t)h] : -1;
        }
        plan->assignment = arr;
    }
    plan->n_vms = m.nvm;
    plan->n_hosts = m.nh;
    plan->chosen_strategy = strategy;
}

uint64_t resolve_max_iters(const Options &o, uint32_t ng) {
    if (o.max_iters > 0) return o.max_iters;
    uint64_t x = (uint64_t)ng * 2ULL;
    if (x < 20000ULL) x = 20000ULL;
    if (x > 1000000ULL) x = 1000000ULL;
    return x;
}

struct SaResult {
    double objective = BIG;
    std::vector<int32_t> gh;
    uint64_t iterations = 0;
    uint64_t states = 0;
    bool ok = false;
};

SaResult run_sa_chain(const Model &m, const Options &o, uint64_t seed,
                      const std::vector<int32_t> &base_gh,
                      const std::vector<double> &sw, double penalty,
                      uint64_t max_iters, bool keep_snapshot) {
    SaResult res;
    State s(&m, &o);
    s.set_score(sw, penalty);
    s.load_gh(base_gh);
    Rng rng(seed);
    double T0 = o.sa_start_temp > 0 ? o.sa_start_temp : 2.0;
    double Tmin = o.sa_min_temp > 0 ? o.sa_min_temp : 0.01;
    if (Tmin > T0) Tmin = T0;
    double best_obj = s.compute_objective();
    std::vector<int32_t> best_gh;
    if (keep_snapshot) best_gh = s.group_host;
    Rng rng2(seed ^ 0x51ed270b3f6a4c11ULL);
    auto accept = [&](double old_obj, double new_obj, double T) -> bool {
        if (new_obj <= old_obj + 1e-9) return true;
        double d = new_obj - old_obj;
        double p = std::exp(-d / T);
        return rng2.unit() < p;
    };
    double inv_iters = max_iters > 1 ? 1.0 / (double)(max_iters - 1) : 1.0;
    double ratio = Tmin / T0;
    for (uint64_t it = 0; it < max_iters; it++) {
        double frac = (double)it * inv_iters;
        double T = T0 * std::pow(ratio, frac);
        res.iterations++;
        double old_obj = s.compute_objective();
        uint64_t roll = rng.next() % 100ULL;
        bool changed = false;
        uint32_t ng = m.ng;
        if (ng == 0) continue;
        if (roll < 5) {
            if (!s.unplaced.empty()) {
                uint32_t g = s.unplaced[(size_t)(rng.next() % s.unplaced.size())];
                int h = s.find_best(g, -1);
                if (h >= 0) {
                    uint32_t target = (uint32_t)h;
                    s.raw_place(g, target);
                    double new_obj = s.compute_objective();
                    res.states++;
                    if (accept(old_obj, new_obj, T)) {
                        changed = true;
                        if (new_obj < best_obj - 1e-9) {
                            best_obj = new_obj;
                            if (keep_snapshot) best_gh = s.group_host;
                        }
                    } else {
                        s.raw_unplace(g);
                    }
                }
            }
        } else if (roll < 45) {
            if (!s.active_list.empty()) {
                uint32_t src = s.active_list[(size_t)(rng.next() % s.active_list.size())];
                if (!s.host_groups[src].empty()) {
                    uint32_t g = s.host_groups[src][(size_t)(rng.next() % s.host_groups[src].size())];
                    int h = s.find_best(g, (int32_t)src);
                    if (h >= 0) {
                        uint32_t target = (uint32_t)h;
                        s.raw_unplace(g);
                        s.raw_place(g, target);
                        double new_obj = s.compute_objective();
                        res.states++;
                        if (accept(old_obj, new_obj, T)) {
                            changed = true;
                            if (new_obj < best_obj - 1e-9) {
                                best_obj = new_obj;
                                if (keep_snapshot) best_gh = s.group_host;
                            }
                        } else {
                            s.raw_unplace(g);
                            s.raw_place(g, src);
                        }
                    }
                }
            }
        } else if (roll < 70) {
            int32_t g = -1;
            for (int t = 0; t < 6; t++) {
                uint32_t cand = (uint32_t)(rng.next() % ng);
                if (s.group_host[cand] >= 0) {
                    g = (int32_t)cand;
                    break;
                }
            }
            if (g >= 0 && !m.online_hosts.empty()) {
                uint32_t src = (uint32_t)s.group_host[g];
                uint32_t target = m.online_hosts[(size_t)(rng.next() % m.online_hosts.size())];
                if (target != src && s.can_place_leaf((uint32_t)g, target)) {
                    s.raw_unplace((uint32_t)g);
                    s.raw_place((uint32_t)g, target);
                    double new_obj = s.compute_objective();
                    res.states++;
                    if (accept(old_obj, new_obj, T)) {
                        changed = true;
                        if (new_obj < best_obj - 1e-9) {
                            best_obj = new_obj;
                            if (keep_snapshot) best_gh = s.group_host;
                        }
                    } else {
                        s.raw_unplace((uint32_t)g);
                        s.raw_place((uint32_t)g, src);
                    }
                }
            }
        } else if (roll < 90) {
            if (s.active_list.size() >= 2) {
                uint32_t h1 = s.active_list[(size_t)(rng.next() % s.active_list.size())];
                uint32_t h2 = s.active_list[(size_t)(rng.next() % s.active_list.size())];
                if (h1 != h2 && !s.host_groups[h1].empty() && !s.host_groups[h2].empty()) {
                    uint32_t g1 = s.host_groups[h1][(size_t)(rng.next() % s.host_groups[h1].size())];
                    uint32_t g2 = s.host_groups[h2][(size_t)(rng.next() % s.host_groups[h2].size())];
                    if (g1 != g2) {
                        s.raw_unplace(g1);
                        s.raw_place(g1, h2);
                        s.raw_unplace(g2);
                        s.raw_place(g2, h1);
                        res.states++;
                        if (s.validate_host_local(h1) && s.validate_host_local(h2)) {
                            double new_obj = s.compute_objective();
                            if (accept(old_obj, new_obj, T)) {
                                changed = true;
                                if (new_obj < best_obj - 1e-9) {
                                    best_obj = new_obj;
                                    if (keep_snapshot) best_gh = s.group_host;
                                }
                            } else {
                                s.raw_unplace(g2);
                                s.raw_place(g2, h2);
                                s.raw_unplace(g1);
                                s.raw_place(g1, h1);
                            }
                        } else {
                            s.raw_unplace(g2);
                            s.raw_place(g2, h2);
                            s.raw_unplace(g1);
                            s.raw_place(g1, h1);
                        }
                    }
                }
            }
        } else {
            if (!s.active_list.empty()) {
                uint32_t h = s.active_list[(size_t)(rng.next() % s.active_list.size())];
                uint32_t gcount = (uint32_t)s.host_groups[h].size();
                if (gcount > 0 && gcount <= 64) {
                    std::vector<uint32_t> gs = s.host_groups[h];
                    std::vector<uint32_t> moved;
                    bool ok = true;
                    for (uint32_t g : gs) {
                        int target = s.find_best(g, (int32_t)h);
                        if (target < 0) {
                            ok = false;
                            break;
                        }
                        s.raw_unplace(g);
                        s.raw_place(g, (uint32_t)target);
                        moved.push_back(g);
                    }
                    res.states++;
                    if (ok) {
                        double new_obj = s.compute_objective();
                        if (accept(old_obj, new_obj, T)) {
                            changed = true;
                            if (new_obj < best_obj - 1e-9) {
                                best_obj = new_obj;
                                if (keep_snapshot) best_gh = s.group_host;
                            }
                        } else {
                            for (uint32_t i = moved.size(); i > 0; i--) {
                                uint32_t g = moved[i - 1];
                                s.raw_unplace(g);
                                s.raw_place(g, h);
                            }
                        }
                    } else {
                        for (uint32_t i = moved.size(); i > 0; i--) {
                            uint32_t g = moved[i - 1];
                            s.raw_unplace(g);
                            s.raw_place(g, h);
                        }
                    }
                }
            }
        }
        (void)changed;
    }
    res.ok = true;
    res.states = res.states;
    if (keep_snapshot) {
        res.gh = std::move(best_gh);
        res.objective = best_obj;
    } else {
        res.gh = s.group_host;
        res.objective = s.compute_objective();
    }
    return res;
}

SaResult run_sa(const Model &m, const Options &o, const std::vector<int32_t> &base_gh,
                uint32_t &threads_used) {
    std::vector<double> sw = weighted_score_weights(m, o);
    double penalty = o.w_power * 0.001;
    uint64_t max_iters = resolve_max_iters(o, m.ng);
    uint32_t restarts = o.sa_restarts == 0 ? 1 : o.sa_restarts;
    uint32_t hw = std::thread::hardware_concurrency();
    if (hw == 0) hw = 1;
    uint32_t allowed = std::min(hw, MAX_THREADS);
    uint32_t want_threads = o.threads == 0 ? allowed : std::min(o.threads, MAX_THREADS);
    if (want_threads == 0) want_threads = 1;
    if (want_threads > allowed) want_threads = allowed;
    uint32_t workers = std::min(restarts, want_threads);
    threads_used = workers;
    bool keep_snapshot = m.ng <= 250000;
    if (restarts == 1) {
        return run_sa_chain(m, o, o.seed, base_gh, sw, penalty, max_iters, keep_snapshot);
    }
    std::vector<SaResult> results(restarts);
    std::atomic<uint32_t> next_chain{ 0 };
    auto worker = [&]() {
        for (;;) {
            uint32_t cid = next_chain.fetch_add(1);
            if (cid >= restarts) break;
            uint64_t seed = o.seed + 0x9e3779b97f4a7c15ULL * (uint64_t)(cid + 1);
            results[cid] = run_sa_chain(m, o, seed, base_gh, sw, penalty, max_iters, keep_snapshot);
        }
    };
    std::vector<std::thread> pool;
    pool.reserve(workers);
    for (uint32_t i = 0; i < workers; i++) pool.emplace_back(worker);
    for (auto &t : pool) t.join();
    uint32_t best_idx = 0;
    for (uint32_t i = 1; i < restarts; i++) {
        if (results[i].ok &&
            (results[best_idx].objective > results[i].objective + 1e-9 ||
             (std::fabs(results[best_idx].objective - results[i].objective) <= 1e-9 && i < best_idx))) {
            best_idx = i;
        }
    }
    SaResult out = std::move(results[best_idx]);
    uint64_t total_iters = 0, total_states = 0;
    for (uint32_t i = 0; i < restarts; i++) {
        total_iters += results[i].iterations;
        total_states += results[i].states;
    }
    out.iterations = total_iters;
    out.states = total_states;
    return out;
}

struct ExactOut {
    int code = ATLAS_OPT_OK;
    int proven = 0;
    int hit_limit = 0;
    uint64_t states = 0;
    std::vector<int32_t> gh;
};

ExactOut run_exact(const Model &m, const Options &o) {
    ExactOut out;
    if (m.ng > o.exact_max_vms || m.nh > o.exact_max_hosts) {
        out.code = ATLAS_OPT_ERR_UNSUPPORTED;
        return out;
    }
    out.gh.assign(m.ng, -1);
    if (m.ng == 0) {
        out.proven = 1;
        return out;
    }
    State s(&m, &o);
    std::vector<double> sw(R);
    for (int r = 0; r < R; r++) sw[r] = UNIT_W[r];
    s.set_score(sw, 0.0);
    s.build_tree();
    const std::vector<uint32_t> &order = m.order;
    uint32_t ng = m.ng;
    std::vector<uint64_t> prefix(ng + 1, 0);
    for (uint32_t i = 0; i < ng; i++) prefix[i + 1] = prefix[i] + m.group_size[order[i]];
    double best_obj = BIG;
    std::vector<int32_t> best_gh(m.ng, -1);
    bool have_best = false;
    uint64_t node_limit = o.exact_node_limit > 0 ? o.exact_node_limit : 1000000;
    uint64_t states = 0;
    bool hit_limit = false;

    auto same_class = [&](uint32_t a, uint32_t b) {
        for (int r = 0; r < R; r++) {
            if (std::fabs(m.cap[(size_t)a * R + r] - m.cap[(size_t)b * R + r]) > 1e-9) return false;
        }
        if (m.numa_nodes[a] != m.numa_nodes[b]) return false;
        if (std::fabs(m.idle_w[a] - m.idle_w[b]) > 1e-9) return false;
        if (std::fabs(m.peak_w[a] - m.peak_w[b]) > 1e-9) return false;
        return m.online[a] == m.online[b];
    };

    auto rec = [&](auto &self, uint32_t idx) -> void {
        if (hit_limit) return;
        states++;
        if (states > node_limit) {
            hit_limit = true;
            return;
        }
        if (idx == ng) {
            double obj = s.compute_objective();
            if (!have_best || obj < best_obj - 1e-12) {
                best_obj = obj;
                best_gh = s.group_host;
                have_best = true;
            }
            return;
        }
        uint64_t processed = prefix[idx];
        uint32_t rejected_so_far =
            processed > s.placed_vms ? (uint32_t)(processed - s.placed_vms) : 0;
        double lb = o.w_hosts * (double)s.active_count
                  + o.w_power * s.sum_energy_kw
                  + o.w_migration * s.mig_cost
                  + o.w_reject * (double)rejected_so_far;
        if (have_best && lb >= best_obj - 1e-9) return;
        uint32_t g = order[idx];
        const double *d = &m.gd[(size_t)g * R];
        struct Cand { uint32_t h; double score; };
        std::vector<Cand> cands;
        for (uint32_t h = 0; h < m.nh; h++) {
            if (!m.online[h]) continue;
            bool fits = true;
            for (int r = 0; r < R; r++) {
                if (s.used[(size_t)h * R + r] + d[r] > m.cap[(size_t)h * R + r] + EPS) {
                    fits = false;
                    break;
                }
            }
            if (!fits) continue;
            double sc = 0;
            for (int r = 0; r < R; r++) {
                sc += sw[r] * (m.cap[(size_t)h * R + r] - s.used[(size_t)h * R + r] - d[r]);
            }
            cands.push_back({ h, sc });
        }
        std::stable_sort(cands.begin(), cands.end(), [](const Cand &a, const Cand &b) {
            if (a.score != b.score) return a.score < b.score;
            return a.h < b.h;
        });
        std::vector<uint32_t> empty_tried;
        for (const Cand &c : cands) {
            uint32_t h = c.h;
            if (s.host_groups[h].empty()) {
                bool dup = false;
                for (uint32_t e : empty_tried) {
                    if (same_class(h, e)) {
                        dup = true;
                        break;
                    }
                }
                if (dup) continue;
                empty_tried.push_back(h);
            }
            if (!s.can_place_leaf(g, h)) continue;
            s.raw_place(g, h);
            self(self, idx + 1);
            s.raw_unplace(g);
            if (hit_limit) return;
        }
        self(self, idx + 1);
    };
    rec(rec, 0);
    out.states = states;
    out.hit_limit = hit_limit ? 1 : 0;
    out.proven = hit_limit ? 0 : 1;
    out.gh = best_gh;
    return out;
}

const char *error_name(uint32_t code) {
    switch (code) {
        case ATLAS_OPT_OK: return "ok";
        case ATLAS_OPT_ERR_INVALID: return "invalid";
        case ATLAS_OPT_ERR_NULL: return "null";
        case ATLAS_OPT_ERR_NOMEM: return "nomem";
        case ATLAS_OPT_ERR_UNSUPPORTED: return "unsupported";
        case ATLAS_OPT_ERR_LIMIT: return "limit";
        case ATLAS_OPT_ERR_EXCEPTION: return "exception";
        default: return "unknown";
    }
}

void set_err_text(char *buf, uint32_t cap, const std::string &msg) {
    if (!buf || cap == 0) return;
    size_t n = msg.size();
    if (n >= cap) n = cap - 1;
    std::memcpy(buf, msg.data(), n);
    buf[n] = '\0';
}

int fail_result(int code, const std::string &msg, atlas_opt_plan_t *plan,
                atlas_opt_metrics_t *metrics, char *err_buf, uint32_t err_cap) {
    if (plan) {
        plan->assignment = nullptr;
        plan->n_vms = 0;
        plan->n_hosts = 0;
        plan->chosen_strategy = 0;
    }
    if (metrics) {
        std::memset(metrics, 0, sizeof(*metrics));
        metrics->error_code = code;
    }
    set_err_text(err_buf, err_cap, msg);
    return code;
}

Options parse_options(const atlas_opt_options_t *in) {
    Options o;
    if (!in) return o;
    o.seed = in->seed;
    o.max_iters = in->max_iters;
    o.threads = in->threads;
    o.sa_restarts = in->sa_restarts == 0 ? 1 : in->sa_restarts;
    o.sa_start_temp = in->sa_start_temp;
    o.sa_min_temp = in->sa_min_temp;
    o.w_hosts = in->w_hosts;
    o.w_waste = in->w_waste;
    o.w_power = in->w_power;
    o.w_migration = in->w_migration;
    o.w_reject = in->w_reject;
    o.w_frag = in->w_frag;
    for (int k = 0; k < R; k++) o.w_res[k] = in->w_res[k];
    o.exact_max_vms = in->exact_max_vms == 0 ? 12 : in->exact_max_vms;
    o.exact_max_hosts = in->exact_max_hosts == 0 ? 6 : in->exact_max_hosts;
    o.exact_node_limit = in->exact_node_limit == 0 ? 1000000 : in->exact_node_limit;
    if (o.sa_start_temp <= 0) o.sa_start_temp = 2.0;
    if (o.sa_min_temp <= 0) o.sa_min_temp = 0.01;
    auto nonneg = [](double x) { return !(x < 0) && std::isfinite(x); };
    if (!nonneg(o.w_hosts) || !nonneg(o.w_waste) || !nonneg(o.w_power) ||
        !nonneg(o.w_migration) || !nonneg(o.w_reject) || !nonneg(o.w_frag))
        throw Error(ATLAS_OPT_ERR_INVALID, "negative or non-finite objective weight");
    for (int k = 0; k < R; k++) {
        if (!nonneg(o.w_res[k])) throw Error(ATLAS_OPT_ERR_INVALID, "negative resource weight");
    }
    return o;
}

}  // namespace

extern "C" uint32_t atlas_opt_abi_version(void) {
    return ATLAS_OPT_ABI_VERSION;
}

extern "C" const char *atlas_opt_error_name(uint32_t code) {
    return error_name(code);
}

extern "C" void atlas_opt_default_options(atlas_opt_options_t *opts) {
    if (!opts) return;
    Options o;
    opts->seed = o.seed;
    opts->max_iters = o.max_iters;
    opts->threads = o.threads;
    opts->sa_restarts = o.sa_restarts;
    opts->sa_start_temp = o.sa_start_temp;
    opts->sa_min_temp = o.sa_min_temp;
    opts->w_hosts = o.w_hosts;
    opts->w_waste = o.w_waste;
    opts->w_power = o.w_power;
    opts->w_migration = o.w_migration;
    opts->w_reject = o.w_reject;
    opts->w_frag = o.w_frag;
    for (int k = 0; k < R; k++) opts->w_res[k] = o.w_res[k];
    opts->exact_max_vms = o.exact_max_vms;
    opts->exact_max_hosts = o.exact_max_hosts;
    opts->exact_node_limit = o.exact_node_limit;
}

extern "C" void atlas_opt_plan_free(atlas_opt_plan_t *plan) {
    if (!plan) return;
    if (plan->assignment) std::free(plan->assignment);
    plan->assignment = nullptr;
    plan->n_vms = 0;
    plan->n_hosts = 0;
    plan->chosen_strategy = 0;
}

extern "C" int atlas_opt_solve(const atlas_opt_host_t *hosts, uint32_t n_hosts,
                               const atlas_opt_vm_t *vms, uint32_t n_vms,
                               uint32_t strategy, const atlas_opt_options_t *opts,
                               atlas_opt_plan_t *out_plan, atlas_opt_metrics_t *out_metrics,
                               char *err_buf, uint32_t err_cap) {
    if (err_buf && err_cap > 0) err_buf[0] = '\0';
    if (!out_plan || !out_metrics) return fail_result(ATLAS_OPT_ERR_NULL, "null output pointer", out_plan, out_metrics, err_buf, err_cap);
    try {
        if ((n_hosts > 0 && !hosts) || (n_vms > 0 && !vms))
            return fail_result(ATLAS_OPT_ERR_NULL, "null input array", out_plan, out_metrics, err_buf, err_cap);
        if (n_hosts > ATLAS_OPT_MAX_HOSTS || n_vms > ATLAS_OPT_MAX_VMS)
            return fail_result(ATLAS_OPT_ERR_LIMIT, "input exceeds size limit", out_plan, out_metrics, err_buf, err_cap);
        if (strategy > ATLAS_OPT_EXACT)
            return fail_result(ATLAS_OPT_ERR_INVALID, "unknown strategy", out_plan, out_metrics, err_buf, err_cap);
        Options o = parse_options(opts);
        Model m;
        build_model(hosts, n_hosts, vms, n_vms, o, m);
        if (strategy == ATLAS_OPT_EXACT) {
            ExactOut ex = run_exact(m, o);
            if (ex.code != ATLAS_OPT_OK)
                return fail_result(ex.code, "exact strategy exceeds configured small-instance limits", out_plan, out_metrics, err_buf, err_cap);
            State final(&m, &o);
            final.set_score(weighted_score_weights(m, o), o.w_power * 0.001);
            final.load_gh(ex.gh);
            write_plan(m, ex.gh, strategy, out_plan);
            fill_metrics_from_state(final, out_metrics, ex.states, ex.states, 1,
                                    (uint32_t)ex.proven, (uint32_t)ex.hit_limit);
            return ATLAS_OPT_OK;
        }
        if (strategy == ATLAS_OPT_SIMULATED_ANNEALING) {
            bool has_current = false;
            for (uint32_t i = 0; i < m.nvm; i++) {
                if (m.vm_current[i] >= 0) {
                    has_current = true;
                    break;
                }
            }
            std::vector<int32_t> base_gh;
            std::vector<double> sw = weighted_score_weights(m, o);
            double penalty = o.w_power * 0.001;
            State init(&m, &o);
            if (has_current) {
                init.set_score(sw, penalty);
                init.load_from_current();
                base_gh = init.group_host;
            } else {
                std::vector<double> bfd_w(R);
                for (int r = 0; r < R; r++) bfd_w[r] = UNIT_W[r];
                reset_state_empty_with_tree(init, bfd_w, 0.0);
                run_greedy(init, ATLAS_OPT_FFD);
                base_gh = init.group_host;
            }
            uint32_t threads_used = 1;
            SaResult sa = run_sa(m, o, base_gh, threads_used);
            State final(&m, &o);
            final.set_score(sw, penalty);
            final.load_gh(sa.gh);
            write_plan(m, sa.gh, strategy, out_plan);
            fill_metrics_from_state(final, out_metrics, sa.iterations, sa.states,
                                    threads_used, 0, 0);
            return ATLAS_OPT_OK;
        }
        State s(&m, &o);
        if (strategy == ATLAS_OPT_FFD || strategy == ATLAS_OPT_BFD) {
            std::vector<double> sw(R);
            for (int r = 0; r < R; r++) sw[r] = UNIT_W[r];
            reset_state_empty_with_tree(s, sw, 0.0);
        } else {
            reset_state_empty_with_tree(s, weighted_score_weights(m, o), o.w_power * 0.001);
        }
        run_greedy(s, (int)strategy);
        write_plan(m, s.group_host, strategy, out_plan);
        fill_metrics_from_state(s, out_metrics, m.ng, m.ng, 1, 0, 0);
        return ATLAS_OPT_OK;
    } catch (const Error &e) {
        return fail_result(e.code, e.msg, out_plan, out_metrics, err_buf, err_cap);
    } catch (const std::bad_alloc &) {
        return fail_result(ATLAS_OPT_ERR_NOMEM, "out of memory", out_plan, out_metrics, err_buf, err_cap);
    } catch (...) {
        return fail_result(ATLAS_OPT_ERR_EXCEPTION, "unexpected exception across FFI boundary", out_plan, out_metrics, err_buf, err_cap);
    }
}
