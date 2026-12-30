/* ATLAS resource allocator - buddy allocator with dynamic bitmaps (C17). */
#include "atlas_alloc.h"

#include <stdlib.h>
#include <string.h>

#define ATLAS_LEVELS (ATLAS_ALLOC_MAX_ORDER_LIMIT + 1u)

#if defined(__GNUC__) || defined(__clang__)
#define ATLAS_CTZ(x) ((uint32_t)__builtin_ctzll(x))
#else
static uint32_t atlas_ctz_fallback(uint64_t v) {
    uint32_t c = 0;
    while ((v & 1ull) == 0) { v >>= 1; c++; }
    return c;
}
#define ATLAS_CTZ(x) atlas_ctz_fallback(x)
#endif

typedef struct atlas_txn_rec {
    uint64_t start;
    uint64_t granted;
    struct atlas_txn_rec *next;
} atlas_txn_rec;

typedef struct atlas_txn {
    uint64_t id;
    uint64_t count;
    uint64_t units;
    atlas_txn_rec *head;
    struct atlas_txn *next;
} atlas_txn;

struct atlas_allocator {
    uint32_t max_order;
    uint64_t total_units;
    uint64_t unit_bytes;
    uint64_t *free_bits[ATLAS_LEVELS];
    uint64_t *taken_bits[ATLAS_LEVELS];
    uint64_t free_blocks[ATLAS_LEVELS];
    uint64_t hint[ATLAS_LEVELS];
    uint64_t free_units;
    uint64_t reserved_units;
    uint64_t ops_alloc;
    uint64_t ops_free;
    uint64_t rollbacks;
    uint64_t double_free_rejects;
    uint64_t next_txn;
    atlas_txn *txns;
};

static uint64_t level_blocks(const atlas_allocator *a, uint32_t order) {
    return a->total_units >> order;
}

static uint64_t level_words(const atlas_allocator *a, uint32_t order) {
    return (level_blocks(a, order) + 63u) >> 6;
}

static int bit_test(const uint64_t *w, uint64_t i) {
    return (int)((w[i >> 6] >> (i & 63u)) & 1ull);
}
static void bit_set(uint64_t *w, uint64_t i) {
    w[i >> 6] |= (1ull << (i & 63u));
}
static void bit_clear(uint64_t *w, uint64_t i) {
    w[i >> 6] &= ~(1ull << (i & 63u));
}

static uint32_t log2_u64(uint64_t v) {
    uint32_t k = 0;
    while (v > 1ull) { v >>= 1; k++; }
    return k;
}

static uint32_t ceil_log2_u64(uint64_t v) {
    uint32_t k = 0;
    uint64_t p = 1ull;
    while (p < v) {
        if (k >= 62u) return 63u;
        p <<= 1;
        k++;
    }
    return k;
}

uint32_t atlas_alloc_abi_version(void) { return ATLAS_ALLOC_ABI_VERSION; }

const char *atlas_alloc_error_string(int code) {
    switch (code) {
        case ATLAS_ALLOC_OK: return "ok";
        case ATLAS_ALLOC_ERR_INVALID: return "invalid argument";
        case ATLAS_ALLOC_ERR_BOUNDS: return "out of bounds";
        case ATLAS_ALLOC_ERR_DOUBLE_FREE: return "double free";
        case ATLAS_ALLOC_ERR_NOMEM: return "out of units";
        case ATLAS_ALLOC_ERR_OVERFLOW: return "integer overflow";
        case ATLAS_ALLOC_ERR_TXN: return "transaction error";
        case ATLAS_ALLOC_ERR_STATE: return "corrupted state";
        default: return "unknown";
    }
}

atlas_allocator *atlas_alloc_create(uint32_t max_order, uint64_t unit_bytes) {
    if (max_order == 0u || max_order > ATLAS_ALLOC_MAX_ORDER_LIMIT) return NULL;
    atlas_allocator *a = (atlas_allocator *)calloc(1, sizeof(*a));
    if (!a) return NULL;
    a->max_order = max_order;
    a->total_units = 1ull << max_order;
    a->unit_bytes = unit_bytes ? unit_bytes : 1ull;
    a->next_txn = 1ull;
    for (uint32_t o = 0; o <= max_order; o++) {
        uint64_t words = level_words(a, o);
        a->free_bits[o] = (uint64_t *)calloc((size_t)words, sizeof(uint64_t));
        a->taken_bits[o] = (uint64_t *)calloc((size_t)words, sizeof(uint64_t));
        if (!a->free_bits[o] || !a->taken_bits[o]) {
            atlas_alloc_destroy(a);
            return NULL;
        }
    }
    bit_set(a->free_bits[max_order], 0);
    a->free_blocks[max_order] = 1;
    a->free_units = a->total_units;
    return a;
}

void atlas_alloc_destroy(atlas_allocator *a) {
    if (!a) return;
    for (uint32_t o = 0; o < ATLAS_LEVELS; o++) {
        free(a->free_bits[o]);
        free(a->taken_bits[o]);
    }
    atlas_txn *t = a->txns;
    while (t) {
        atlas_txn *nx = t->next;
        atlas_txn_rec *r = t->head;
        while (r) {
            atlas_txn_rec *rn = r->next;
            free(r);
            r = rn;
        }
        free(t);
        t = nx;
    }
    free(a);
}

uint64_t atlas_alloc_total_units(const atlas_allocator *a) {
    return a ? a->total_units : 0ull;
}

/* Finds a free block at `order`; returns 1 and writes its index on success. */
static int find_free_block(const atlas_allocator *a, uint32_t order, uint64_t *out_idx) {
    uint64_t blocks = level_blocks(a, order);
    const uint64_t *w = a->free_bits[order];
    uint64_t words = level_words(a, order);
    uint64_t startw = a->hint[order] >> 6;
    if (startw >= words) startw = 0;
    for (int pass = 0; pass < 2; pass++) {
        uint64_t from = (pass == 0) ? startw : 0ull;
        uint64_t to = (pass == 0) ? words : startw;
        for (uint64_t wi = from; wi < to; wi++) {
            uint64_t word = w[wi];
            while (word != 0ull) {
                uint32_t b = ATLAS_CTZ(word);
                uint64_t idx = (wi << 6) | (uint64_t)b;
                if (idx < blocks) { *out_idx = idx; return 1; }
                word &= word - 1ull;
            }
        }
    }
    return 0;
}

/* Splits a free block of `order` down to one unit at its left edge, leaving the
 * right-hand siblings free at every level. Keeps buddy coalescing recoverable. */
static uint64_t split_take_unit(atlas_allocator *a, uint32_t order, uint64_t idx) {
    uint32_t l = order;
    uint64_t i = idx;
    while (l > 0u) {
        l--;
        uint64_t right = (i << 1) | 1ull;
        bit_set(a->free_bits[l], right);
        a->free_blocks[l]++;
        if (a->hint[l] > right) a->hint[l] = right;
        i <<= 1;
    }
    bit_set(a->taken_bits[0], i);
    a->free_units--;
    a->ops_alloc++;
    return i;
}

static void coalesce(atlas_allocator *a, uint32_t k, uint64_t idx) {
    uint64_t i = idx;
    uint32_t j = k;
    while (j < a->max_order) {
        uint64_t buddy = i ^ 1ull;
        if (!bit_test(a->free_bits[j], buddy)) break;
        bit_clear(a->free_bits[j], buddy);
        a->free_blocks[j]--;
        i >>= 1;
        j++;
        if (a->hint[j] > i) a->hint[j] = i;
    }
    bit_set(a->free_bits[j], i);
    a->free_blocks[j]++;
    if (a->hint[j] > i) a->hint[j] = i;
}

int atlas_alloc_reserve(atlas_allocator *a, uint64_t units, uint64_t *out_start, uint64_t *out_granted) {
    if (!a || !out_start || !out_granted) return ATLAS_ALLOC_ERR_INVALID;
    if (units == 0ull) return ATLAS_ALLOC_ERR_INVALID;
    if (units > a->total_units) return ATLAS_ALLOC_ERR_NOMEM;
    uint32_t k = ceil_log2_u64(units);
    if (k > a->max_order) return ATLAS_ALLOC_ERR_NOMEM;
    uint64_t need = 1ull << k;
    if (a->free_units < need) return ATLAS_ALLOC_ERR_NOMEM;

    for (uint32_t j = k; j <= a->max_order; j++) {
        if (a->free_blocks[j] == 0ull) continue;
        uint64_t idx = 0;
        if (!find_free_block(a, j, &idx)) continue;
        bit_clear(a->free_bits[j], idx);
        a->free_blocks[j]--;
        if (a->hint[j] > idx) a->hint[j] = idx;
        uint32_t level = j;
        while (level > k) {
            level--;
            uint64_t left = idx << 1;
            uint64_t right = left | 1ull;
            bit_set(a->free_bits[level], right);
            a->free_blocks[level]++;
            if (a->hint[level] > right) a->hint[level] = right;
            idx = left;
        }
        bit_set(a->taken_bits[k], idx);
        a->free_units -= need;
        a->ops_alloc++;
        *out_start = idx << k;
        *out_granted = need;
        return ATLAS_ALLOC_OK;
    }
    return ATLAS_ALLOC_ERR_NOMEM;
}

int atlas_alloc_release(atlas_allocator *a, uint64_t start, uint64_t granted) {
    if (!a) return ATLAS_ALLOC_ERR_INVALID;
    if (granted == 0ull) return ATLAS_ALLOC_ERR_INVALID;
    if ((granted & (granted - 1ull)) != 0ull) return ATLAS_ALLOC_ERR_INVALID;
    if (granted > a->total_units) return ATLAS_ALLOC_ERR_BOUNDS;
    if (start > a->total_units - granted) return ATLAS_ALLOC_ERR_BOUNDS;
    if ((start & (granted - 1ull)) != 0ull) return ATLAS_ALLOC_ERR_INVALID;
    uint32_t k = log2_u64(granted);
    if (k > a->max_order) return ATLAS_ALLOC_ERR_BOUNDS;
    uint64_t idx = start >> k;
    if (!bit_test(a->taken_bits[k], idx)) {
        a->double_free_rejects++;
        return ATLAS_ALLOC_ERR_DOUBLE_FREE;
    }
    bit_clear(a->taken_bits[k], idx);
    coalesce(a, k, idx);
    a->free_units += granted;
    a->ops_free++;
    return ATLAS_ALLOC_OK;
}

uint64_t atlas_alloc_scatter(atlas_allocator *a, uint64_t units, uint64_t *out_units, uint64_t capacity, int *out_err) {
    if (out_err) *out_err = ATLAS_ALLOC_OK;
    if (!a || !out_units || units == 0ull || capacity == 0ull) {
        if (out_err) *out_err = ATLAS_ALLOC_ERR_INVALID;
        return 0ull;
    }
    uint64_t want = units < capacity ? units : capacity;
    uint64_t n = 0ull;
    for (;;) {
        while (n < want) {
            uint64_t idx = 0;
            if (!find_free_block(a, 0u, &idx)) break;
            bit_clear(a->free_bits[0], idx);
            a->free_blocks[0]--;
            bit_set(a->taken_bits[0], idx);
            a->free_units--;
            a->ops_alloc++;
            out_units[n++] = idx;
            a->hint[0] = idx;
        }
        if (n >= want) break;
        int expanded = 0;
        for (uint32_t j = 1u; j <= a->max_order; j++) {
            if (a->free_blocks[j] == 0ull) continue;
            uint64_t idx = 0;
            if (!find_free_block(a, j, &idx)) continue;
            bit_clear(a->free_bits[j], idx);
            a->free_blocks[j]--;
            uint64_t unit = split_take_unit(a, j, idx);
            out_units[n++] = unit;
            expanded = 1;
            break;
        }
        if (!expanded) break;
    }
    if (n < units && out_err) *out_err = ATLAS_ALLOC_ERR_NOMEM;
    return n;
}

int atlas_alloc_release_scatter(atlas_allocator *a, const uint64_t *units, uint64_t count) {
    if (!a || (!units && count > 0ull)) return ATLAS_ALLOC_ERR_INVALID;
    for (uint64_t i = 0; i < count; i++) {
        uint64_t idx = units[i];
        if (idx >= a->total_units) return ATLAS_ALLOC_ERR_BOUNDS;
        if (!bit_test(a->taken_bits[0], idx)) {
            a->double_free_rejects++;
            return ATLAS_ALLOC_ERR_DOUBLE_FREE;
        }
        bit_clear(a->taken_bits[0], idx);
        coalesce(a, 0u, idx);
        a->free_units++;
        a->ops_free++;
    }
    return ATLAS_ALLOC_OK;
}

int atlas_alloc_stats_get(const atlas_allocator *a, atlas_alloc_stats *out) {
    if (!a || !out) return ATLAS_ALLOC_ERR_INVALID;
    memset(out, 0, sizeof(*out));
    out->total_units = a->total_units;
    out->free_units = a->free_units;
    out->reserved_units = a->reserved_units;
    out->max_order = a->max_order;
    out->ops_alloc = a->ops_alloc;
    out->ops_free = a->ops_free;
    out->rollbacks = a->rollbacks;
    out->double_free_rejects = a->double_free_rejects;
    uint64_t blocks = 0;
    uint32_t largest = 0;
    int have_largest = 0;
    for (uint32_t j = 0; j <= a->max_order; j++) {
        out->free_blocks_by_order[j] = a->free_blocks[j];
        blocks += a->free_blocks[j];
        if (a->free_blocks[j] > 0) {
            largest = j;
            have_largest = 1;
        }
    }
    out->free_blocks = blocks;
    out->largest_free_order = have_largest ? largest : 0u;
    out->largest_free_block = have_largest ? (1ull << largest) : 0ull;
    if (a->free_units > 0ull && have_largest) {
        out->fragmentation = 1.0 - ((double)out->largest_free_block / (double)a->free_units);
    } else {
        out->fragmentation = 0.0;
    }
    uint64_t active = 0;
    for (atlas_txn *t = a->txns; t; t = t->next) active++;
    out->active_txns = active;
    return ATLAS_ALLOC_OK;
}

static atlas_txn *txn_find(atlas_allocator *a, uint64_t id) {
    for (atlas_txn *t = a->txns; t; t = t->next) {
        if (t->id == id) return t;
    }
    return NULL;
}

static void txn_unlink(atlas_allocator *a, atlas_txn *victim) {
    atlas_txn **pp = &a->txns;
    while (*pp) {
        if (*pp == victim) { *pp = victim->next; return; }
        pp = &(*pp)->next;
    }
}

static void txn_free_records(atlas_txn *t) {
    atlas_txn_rec *r = t->head;
    while (r) { atlas_txn_rec *n = r->next; free(r); r = n; }
    t->head = NULL;
    t->count = 0;
}

uint64_t atlas_alloc_txn_begin(atlas_allocator *a, int *out_err) {
    if (out_err) *out_err = ATLAS_ALLOC_OK;
    if (!a) { if (out_err) *out_err = ATLAS_ALLOC_ERR_INVALID; return 0ull; }
    atlas_txn *t = (atlas_txn *)calloc(1, sizeof(*t));
    if (!t) { if (out_err) *out_err = ATLAS_ALLOC_ERR_NOMEM; return 0ull; }
    t->id = a->next_txn++;
    t->next = a->txns;
    a->txns = t;
    return t->id;
}

static int txn_push(atlas_allocator *a, uint64_t txn, uint64_t start, uint64_t granted) {
    atlas_txn *t = txn_find(a, txn);
    if (!t) return ATLAS_ALLOC_ERR_TXN;
    atlas_txn_rec *r = (atlas_txn_rec *)calloc(1, sizeof(*r));
    if (!r) return ATLAS_ALLOC_ERR_NOMEM;
    r->start = start;
    r->granted = granted;
    r->next = t->head;
    t->head = r;
    t->count++;
    t->units += granted;
    a->reserved_units += granted;
    return ATLAS_ALLOC_OK;
}

int atlas_alloc_txn_track(atlas_allocator *a, uint64_t txn, uint64_t start, uint64_t granted) {
    if (!a) return ATLAS_ALLOC_ERR_INVALID;
    return txn_push(a, txn, start, granted);
}

int atlas_alloc_txn_track_scatter(atlas_allocator *a, uint64_t txn, const uint64_t *units, uint64_t count) {
    if (!a || (!units && count > 0ull)) return ATLAS_ALLOC_ERR_INVALID;
    for (uint64_t i = 0; i < count; i++) {
        int rc = txn_push(a, txn, units[i], 1ull);
        if (rc != ATLAS_ALLOC_OK) return rc;
    }
    return ATLAS_ALLOC_OK;
}

int atlas_alloc_txn_commit(atlas_allocator *a, uint64_t txn) {
    if (!a) return ATLAS_ALLOC_ERR_INVALID;
    atlas_txn *t = txn_find(a, txn);
    if (!t) return ATLAS_ALLOC_ERR_TXN;
    txn_unlink(a, t);
    if (a->reserved_units >= t->units) a->reserved_units -= t->units;
    else a->reserved_units = 0ull;
    txn_free_records(t);
    free(t);
    return ATLAS_ALLOC_OK;
}

int atlas_alloc_txn_rollback(atlas_allocator *a, uint64_t txn) {
    if (!a) return ATLAS_ALLOC_ERR_INVALID;
    atlas_txn *t = txn_find(a, txn);
    if (!t) return ATLAS_ALLOC_ERR_TXN;
    txn_unlink(a, t);
    int rc = ATLAS_ALLOC_OK;
    atlas_txn_rec *r = t->head;
    while (r) {
        atlas_txn_rec *n = r->next;
        int rr = atlas_alloc_release(a, r->start, r->granted);
        if (rr != ATLAS_ALLOC_OK && rc == ATLAS_ALLOC_OK) rc = rr;
        r = n;
    }
    if (a->reserved_units >= t->units) a->reserved_units -= t->units;
    else a->reserved_units = 0ull;
    txn_free_records(t);
    free(t);
    a->rollbacks++;
    return rc;
}

int atlas_alloc_txn_active(const atlas_allocator *a, uint64_t txn) {
    if (!a) return 0;
    for (const atlas_txn *t = a->txns; t; t = t->next) {
        if (t->id == txn) return 1;
    }
    return 0;
}

int atlas_alloc_check_invariants(const atlas_allocator *a) {
    if (!a) return ATLAS_ALLOC_ERR_INVALID;
    uint64_t free_units = 0ull;
    for (uint32_t j = 0; j <= a->max_order; j++) {
        uint64_t blocks = level_blocks(a, j);
        const uint64_t *fb = a->free_bits[j];
        const uint64_t *tb = a->taken_bits[j];
        uint64_t count = 0ull;
        for (uint64_t i = 0; i < blocks; i++) {
            int f = bit_test(fb, i);
            int t = bit_test(tb, i);
            if (f && t) return ATLAS_ALLOC_ERR_STATE;
            if (f) {
                count++;
                free_units += (1ull << j);
                if (j > 0u) {
                    const uint64_t *fbc = a->free_bits[j - 1u];
                    const uint64_t *tbc = a->taken_bits[j - 1u];
                    if (bit_test(fbc, i << 1) || bit_test(fbc, (i << 1) | 1ull)) return ATLAS_ALLOC_ERR_STATE;
                    if (bit_test(tbc, i << 1) || bit_test(tbc, (i << 1) | 1ull)) return ATLAS_ALLOC_ERR_STATE;
                }
                if (j < a->max_order && bit_test(a->free_bits[j + 1u], i >> 1)) return ATLAS_ALLOC_ERR_STATE;
            }
            if (t && j > 0u) {
                const uint64_t *fbc = a->free_bits[j - 1u];
                const uint64_t *tbc = a->taken_bits[j - 1u];
                if (bit_test(fbc, i << 1) || bit_test(fbc, (i << 1) | 1ull)) return ATLAS_ALLOC_ERR_STATE;
                if (bit_test(tbc, i << 1) || bit_test(tbc, (i << 1) | 1ull)) return ATLAS_ALLOC_ERR_STATE;
            }
            if (t && j < a->max_order && (bit_test(a->free_bits[j + 1u], i >> 1) || bit_test(a->taken_bits[j + 1u], i >> 1))) return ATLAS_ALLOC_ERR_STATE;
        }
        if (count != a->free_blocks[j]) return ATLAS_ALLOC_ERR_STATE;
    }
    if (free_units != a->free_units) return ATLAS_ALLOC_ERR_STATE;
    return ATLAS_ALLOC_OK;
}
