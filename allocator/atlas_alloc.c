#include "../bindings/atlas_alloc.h"

#include <limits.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#define ATLAS_MAX_ORDER 30u
#define ATLAS_DEFAULT_HCAP 64u

typedef struct atlas_entry {
    uint64_t id;
    uint64_t start;
    uint64_t pages;
    uint64_t block_pages;
    uint32_t order;
    uint32_t kind;
    uint32_t flags;
    uint32_t txn_id;
    uint32_t active;
    uint64_t *scatter;
} atlas_entry;

struct atlas_allocator {
    uint64_t usable;
    uint64_t cap;
    uint32_t max_order;
    uint64_t *bm[ATLAS_MAX_ORDER + 1];
    uint64_t bits_len[ATLAS_MAX_ORDER + 1];
    uint64_t used_pages;
    uint64_t internal_waste;
    uint32_t reserved_count;
    uint64_t next_id;
    uint64_t next_txn;
    uint64_t active_txn;
    uint32_t txns_started;
    uint32_t txns_rolled_back;
    atlas_entry *entries;
    uint32_t entry_len;
    uint32_t entry_cap;
    uint32_t *free_slots;
    uint32_t free_len;
    uint32_t free_cap;
    uint64_t *hkeys;
    uint32_t *hvals;
    uint32_t hcap;
    uint32_t hused;
    uint32_t htombs;
    uint64_t *txn_log;
    uint32_t txn_len;
    uint32_t txn_cap;
    uint64_t scatter_cursor;
};

static int set_err(uint32_t *err, int code) {
    if (err) *err = (uint32_t)code;
    return code;
}

static inline int bit_get(const uint64_t *w, uint64_t idx) {
    return (int)((w[idx >> 6] >> (idx & 63u)) & 1ULL);
}

static inline void bit_set(uint64_t *w, uint64_t idx) {
    w[idx >> 6] |= 1ULL << (idx & 63u);
}

static inline void bit_clr(uint64_t *w, uint64_t idx) {
    w[idx >> 6] &= ~(1ULL << (idx & 63u));
}

static uint64_t mix64(uint64_t x) {
    x ^= x >> 30;
    x *= 0xbf58476d1ce4e5b9ULL;
    x ^= x >> 27;
    x *= 0x94d049bb133111ebULL;
    x ^= x >> 31;
    return x;
}

static int hash_resize(atlas_allocator *a, uint32_t new_cap) {
    uint64_t *nk = (uint64_t *)calloc(new_cap, sizeof(uint64_t));
    uint32_t *nv = (uint32_t *)calloc(new_cap, sizeof(uint32_t));
    if (!nk || !nv) {
        free(nk);
        free(nv);
        return 0;
    }
    uint32_t mask = new_cap - 1u;
    uint32_t used = 0;
    for (uint32_t i = 0; i < a->hcap; i++) {
        uint64_t k = a->hkeys[i];
        if (k == 0ULL || k == UINT64_MAX) continue;
        uint32_t pos = (uint32_t)mix64(k) & mask;
        while (nk[pos] != 0ULL) pos = (pos + 1u) & mask;
        nk[pos] = k;
        nv[pos] = a->hvals[i];
        used++;
    }
    free(a->hkeys);
    free(a->hvals);
    a->hkeys = nk;
    a->hvals = nv;
    a->hcap = new_cap;
    a->hused = used;
    a->htombs = 0;
    return 1;
}

static int hash_find(const atlas_allocator *a, uint64_t key, uint32_t *out_idx) {
    if (!a->hkeys || a->hcap == 0) return 0;
    uint32_t mask = a->hcap - 1u;
    uint32_t pos = (uint32_t)mix64(key) & mask;
    for (uint32_t probe = 0; probe < a->hcap; probe++) {
        uint64_t k = a->hkeys[pos];
        if (k == key) {
            *out_idx = a->hvals[pos];
            return 1;
        }
        if (k == 0ULL) return 0;
        pos = (pos + 1u) & mask;
    }
    return 0;
}

static int hash_insert(atlas_allocator *a, uint64_t key, uint32_t val) {
    if ((a->hused + a->htombs + 1u) * 10u > a->hcap * 7u) {
        uint32_t new_cap = a->hcap ? a->hcap * 2u : ATLAS_DEFAULT_HCAP;
        if (new_cap < a->hcap || !hash_resize(a, new_cap)) return 0;
    }
    uint32_t mask = a->hcap - 1u;
    uint32_t pos = (uint32_t)mix64(key) & mask;
    uint32_t first_tomb = UINT32_MAX;
    for (;;) {
        uint64_t k = a->hkeys[pos];
        if (k == 0ULL) {
            if (first_tomb != UINT32_MAX) {
                pos = first_tomb;
                a->htombs--;
            }
            a->hkeys[pos] = key;
            a->hvals[pos] = val;
            a->hused++;
            return 1;
        }
        if (k == UINT64_MAX && first_tomb == UINT32_MAX) first_tomb = pos;
        if (k == key) {
            a->hvals[pos] = val;
            return 1;
        }
        pos = (pos + 1u) & mask;
    }
}

static int hash_delete(atlas_allocator *a, uint64_t key) {
    uint32_t mask = a->hcap - 1u;
    uint32_t pos = (uint32_t)mix64(key) & mask;
    for (uint32_t probe = 0; probe < a->hcap; probe++) {
        uint64_t k = a->hkeys[pos];
        if (k == key) {
            a->hkeys[pos] = UINT64_MAX;
            a->hvals[pos] = 0;
            a->hused--;
            a->htombs++;
            return 1;
        }
        if (k == 0ULL) return 0;
        pos = (pos + 1u) & mask;
    }
    return 0;
}

static int order_for_pages(uint64_t pages, uint32_t *out_order) {
    if (pages == 0 || pages > ATLAS_ALLOC_MAX_PAGES) return 0;
    uint64_t p = 1ULL;
    uint32_t o = 0;
    while (p < pages) {
        p <<= 1;
        o++;
        if (o > ATLAS_MAX_ORDER) return 0;
    }
    *out_order = o;
    return 1;
}

static int find_free_block(const atlas_allocator *a, uint32_t order, uint64_t *out_idx) {
    uint64_t nbits = a->bits_len[order];
    uint64_t words = (nbits + 63u) / 64u;
    const uint64_t *w = a->bm[order];
    for (uint64_t i = 0; i < words; i++) {
        uint64_t v = w[i];
        if (v != 0ULL) {
            uint32_t b = (uint32_t)__builtin_ctzll(v);
            uint64_t idx = i * 64u + b;
            if (idx < nbits) {
                *out_idx = idx;
                return 1;
            }
        }
    }
    return 0;
}

static int buddy_take_order(atlas_allocator *a, uint32_t want_order,
                            uint64_t *out_start, uint64_t *out_block_pages) {
    uint32_t found_order = UINT32_MAX;
    uint64_t idx = 0;
    for (uint32_t k = want_order; k <= a->max_order; k++) {
        if (find_free_block(a, k, &idx)) {
            found_order = k;
            break;
        }
    }
    if (found_order == UINT32_MAX) return ATLAS_ERR_FULL;
    while (found_order > want_order) {
        bit_clr(a->bm[found_order], idx);
        uint64_t left = idx << 1;
        bit_set(a->bm[found_order - 1u], left);
        bit_set(a->bm[found_order - 1u], left + 1u);
        idx = left;
        found_order--;
    }
    bit_clr(a->bm[want_order], idx);
    uint64_t start = idx << want_order;
    uint64_t block_pages = 1ULL << want_order;
    if (start >= a->usable || block_pages > a->usable - start) return ATLAS_ERR_BOUNDS;
    *out_start = start;
    *out_block_pages = block_pages;
    return ATLAS_OK;
}

static void buddy_free_block(atlas_allocator *a, uint64_t start, uint32_t order) {
    uint64_t idx = start >> order;
    bit_set(a->bm[order], idx);
    uint32_t k = order;
    while (k < a->max_order) {
        uint64_t sib = idx ^ 1ULL;
        if (!bit_get(a->bm[k], sib)) break;
        bit_clr(a->bm[k], idx);
        bit_clr(a->bm[k], sib);
        idx >>= 1;
        k++;
        bit_set(a->bm[k], idx);
    }
}

static int page_is_free(const atlas_allocator *a, uint64_t page) {
    for (uint32_t k = 0; k <= a->max_order; k++) {
        if (bit_get(a->bm[k], page >> k)) return 1;
    }
    return 0;
}

static int take_free_page(atlas_allocator *a, uint64_t page) {
    for (uint32_t k = 0; k <= a->max_order; k++) {
        uint64_t idx = page >> k;
        if (bit_get(a->bm[k], idx)) {
            for (uint32_t l = k; l >= 1u; l--) {
                uint64_t cur = page >> l;
                bit_clr(a->bm[l], cur);
                uint64_t left = cur << 1;
                bit_set(a->bm[l - 1u], left);
                bit_set(a->bm[l - 1u], left + 1u);
            }
            bit_clr(a->bm[0], page);
            return 1;
        }
    }
    return 0;
}

static void free_single_page(atlas_allocator *a, uint64_t page) {
    uint64_t idx = page;
    bit_set(a->bm[0], idx);
    for (uint32_t k = 1u; k <= a->max_order; k++) {
        uint64_t sib = idx ^ 1ULL;
        if (!bit_get(a->bm[k - 1u], sib)) break;
        bit_clr(a->bm[k - 1u], idx);
        bit_clr(a->bm[k - 1u], sib);
        idx >>= 1;
        bit_set(a->bm[k], idx);
    }
}

static atlas_entry *entry_alloc(atlas_allocator *a, uint32_t *out_index) {
    if (a->free_len > 0) {
        uint32_t idx = a->free_slots[--a->free_len];
        *out_index = idx;
        return &a->entries[idx];
    }
    if (a->entry_len == a->entry_cap) {
        uint32_t new_cap = a->entry_cap ? a->entry_cap * 2u : 64u;
        if (new_cap < a->entry_cap) return NULL;
        atlas_entry *ne = (atlas_entry *)realloc(a->entries, (size_t)new_cap * sizeof(atlas_entry));
        if (!ne) return NULL;
        a->entries = ne;
        a->entry_cap = new_cap;
    }
    uint32_t idx = a->entry_len++;
    *out_index = idx;
    memset(&a->entries[idx], 0, sizeof(atlas_entry));
    return &a->entries[idx];
}

static void entry_release_slot(atlas_allocator *a, uint32_t idx) {
    if (a->free_len == a->free_cap) {
        uint32_t new_cap = a->free_cap ? a->free_cap * 2u : 64u;
        if (new_cap < a->free_cap) return;
        uint32_t *nf = (uint32_t *)realloc(a->free_slots, (size_t)new_cap * sizeof(uint32_t));
        if (!nf) return;
        a->free_slots = nf;
        a->free_cap = new_cap;
    }
    a->free_slots[a->free_len++] = idx;
}

static int txn_log_push(atlas_allocator *a, uint64_t id) {
    if (a->txn_len == a->txn_cap) {
        uint32_t new_cap = a->txn_cap ? a->txn_cap * 2u : 64u;
        if (new_cap < a->txn_cap) return 0;
        uint64_t *nl = (uint64_t *)realloc(a->txn_log, (size_t)new_cap * sizeof(uint64_t));
        if (!nl) return 0;
        a->txn_log = nl;
        a->txn_cap = new_cap;
    }
    a->txn_log[a->txn_len++] = id;
    return 1;
}

static void free_entry_at(atlas_allocator *a, uint32_t idx) {
    atlas_entry *e = &a->entries[idx];
    if (e->flags & ATLAS_FLAG_SCATTERED) {
        if (e->scatter) {
            for (uint64_t i = 0; i < e->pages; i++) {
                uint64_t p = e->scatter[i];
                if (p < a->usable) free_single_page(a, p);
            }
            free(e->scatter);
            e->scatter = NULL;
        }
        if (e->pages <= a->used_pages) a->used_pages -= e->pages;
        if (a->scatter_cursor > 0) a->scatter_cursor = 0;
    } else {
        buddy_free_block(a, e->start, e->order);
        if (e->block_pages <= a->used_pages) a->used_pages -= e->block_pages;
        if (e->block_pages >= e->pages) {
            uint64_t waste = e->block_pages - e->pages;
            if (waste <= a->internal_waste) a->internal_waste -= waste;
        }
    }
    if (e->kind == ATLAS_KIND_RESERVED && a->reserved_count > 0) a->reserved_count--;
    hash_delete(a, e->id);
    e->id = 0;
    e->active = 0;
    entry_release_slot(a, idx);
}

uint32_t atlas_alloc_abi_version(void) {
    return ATLAS_ALLOC_ABI_VERSION;
}

const char *atlas_alloc_error_name(uint32_t err) {
    switch (err) {
        case ATLAS_OK: return "ok";
        case ATLAS_ERR_NULL: return "null";
        case ATLAS_ERR_INVALID: return "invalid";
        case ATLAS_ERR_NOMEM: return "nomem";
        case ATLAS_ERR_OVERFLOW: return "overflow";
        case ATLAS_ERR_DOUBLE_FREE: return "double_free";
        case ATLAS_ERR_NOT_FOUND: return "not_found";
        case ATLAS_ERR_TXN_ACTIVE: return "txn_active";
        case ATLAS_ERR_NO_TXN: return "no_txn";
        case ATLAS_ERR_BOUNDS: return "bounds";
        case ATLAS_ERR_FULL: return "full";
        case ATLAS_ERR_TOO_LARGE: return "too_large";
        case ATLAS_ERR_NOT_RESERVED: return "not_reserved";
        default: return "unknown";
    }
}

atlas_allocator *atlas_alloc_create(uint64_t pages, uint32_t *err) {
    if (err) *err = ATLAS_OK;
    if (pages == 0 || pages > ATLAS_ALLOC_MAX_PAGES) {
        set_err(err, ATLAS_ERR_INVALID);
        return NULL;
    }
    uint64_t cap = 1ULL;
    uint32_t max_order = 0;
    while (cap < pages) {
        cap <<= 1;
        max_order++;
        if (max_order > ATLAS_MAX_ORDER) {
            set_err(err, ATLAS_ERR_TOO_LARGE);
            return NULL;
        }
    }
    atlas_allocator *a = (atlas_allocator *)calloc(1, sizeof(atlas_allocator));
    if (!a) {
        set_err(err, ATLAS_ERR_NOMEM);
        return NULL;
    }
    a->usable = pages;
    a->cap = cap;
    a->max_order = max_order;
    for (uint32_t k = 0; k <= max_order; k++) {
        uint64_t bits = cap >> k;
        a->bits_len[k] = bits;
        uint64_t words = (bits + 63u) / 64u;
        a->bm[k] = (uint64_t *)calloc((size_t)words, sizeof(uint64_t));
        if (!a->bm[k]) {
            atlas_alloc_destroy(a);
            set_err(err, ATLAS_ERR_NOMEM);
            return NULL;
        }
    }
    uint64_t full_words = (pages + 63u) / 64u;
    for (uint64_t w = 0; w < full_words; w++) {
        uint64_t remaining = pages - w * 64u;
        if (remaining >= 64u) {
            a->bm[0][w] = UINT64_MAX;
        } else {
            a->bm[0][w] = (1ULL << remaining) - 1ULL;
        }
    }
    for (uint32_t k = 1u; k <= max_order; k++) {
        uint64_t nbits = cap >> k;
        for (uint64_t i = 0; i < nbits; i++) {
            if (bit_get(a->bm[k - 1u], i * 2u) && bit_get(a->bm[k - 1u], i * 2u + 1u)) {
                bit_clr(a->bm[k - 1u], i * 2u);
                bit_clr(a->bm[k - 1u], i * 2u + 1u);
                bit_set(a->bm[k], i);
            }
        }
    }
    a->next_id = 1ULL;
    a->next_txn = 1ULL;
    if (!hash_resize(a, ATLAS_DEFAULT_HCAP)) {
        atlas_alloc_destroy(a);
        set_err(err, ATLAS_ERR_NOMEM);
        return NULL;
    }
    return a;
}

void atlas_alloc_destroy(atlas_allocator *a) {
    if (!a) return;
    for (uint32_t k = 0; k <= a->max_order; k++) free(a->bm[k]);
    if (a->entries) {
        for (uint32_t i = 0; i < a->entry_len; i++) {
            if (a->entries[i].active && a->entries[i].scatter) free(a->entries[i].scatter);
        }
        free(a->entries);
    }
    free(a->free_slots);
    free(a->hkeys);
    free(a->hvals);
    free(a->txn_log);
    free(a);
}

static int alloc_contiguous_common(atlas_allocator *a, uint64_t pages,
                                   uint32_t kind, uint64_t *out_id,
                                   uint64_t *out_start, uint32_t *err) {
    if (err) *err = ATLAS_OK;
    if (!a || !out_id || !out_start) return set_err(err, ATLAS_ERR_NULL);
    if (pages == 0 || pages > ATLAS_ALLOC_MAX_PAGES) return set_err(err, ATLAS_ERR_INVALID);
    if (pages > a->usable) return set_err(err, ATLAS_ERR_TOO_LARGE);
    if (a->next_id == 0ULL) return set_err(err, ATLAS_ERR_OVERFLOW);
    uint32_t order = 0;
    if (!order_for_pages(pages, &order)) return set_err(err, ATLAS_ERR_OVERFLOW);
    if (order > a->max_order) return set_err(err, ATLAS_ERR_TOO_LARGE);
    uint64_t block_pages = 1ULL << order;
    if (block_pages > a->usable || a->used_pages > a->usable - block_pages)
        return set_err(err, ATLAS_ERR_FULL);
    uint64_t start = 0;
    uint64_t got_block = 0;
    int rc = buddy_take_order(a, order, &start, &got_block);
    if (rc != ATLAS_OK) return set_err(err, rc);
    uint32_t idx = 0;
    atlas_entry *e = entry_alloc(a, &idx);
    if (!e) {
        buddy_free_block(a, start, order);
        return set_err(err, ATLAS_ERR_NOMEM);
    }
    uint64_t id = a->next_id;
    a->next_id++;
    memset(e, 0, sizeof(atlas_entry));
    e->id = id;
    e->start = start;
    e->pages = pages;
    e->block_pages = got_block;
    e->order = order;
    e->kind = kind;
    e->flags = ATLAS_FLAG_CONTIGUOUS;
    e->active = 1;
    if (a->active_txn != 0ULL) {
        e->flags |= ATLAS_FLAG_TXN;
        e->txn_id = (uint32_t)a->active_txn;
        if (!txn_log_push(a, id)) {
            buddy_free_block(a, start, order);
            e->id = 0;
            e->active = 0;
            entry_release_slot(a, idx);
            return set_err(err, ATLAS_ERR_NOMEM);
        }
    }
    if (!hash_insert(a, id, idx)) {
        buddy_free_block(a, start, order);
        e->id = 0;
        e->active = 0;
        entry_release_slot(a, idx);
        return set_err(err, ATLAS_ERR_NOMEM);
    }
    a->used_pages += got_block;
    a->internal_waste += got_block - pages;
    if (kind == ATLAS_KIND_RESERVED) a->reserved_count++;
    *out_id = id;
    *out_start = start;
    return ATLAS_OK;
}

int atlas_alloc_alloc_contiguous(atlas_allocator *a, uint64_t pages,
                                 uint64_t *out_id, uint64_t *out_start,
                                 uint32_t *err) {
    return alloc_contiguous_common(a, pages, ATLAS_KIND_NORMAL, out_id, out_start, err);
}

int atlas_alloc_reserve_contiguous(atlas_allocator *a, uint64_t pages,
                                   uint64_t *out_id, uint64_t *out_start,
                                   uint32_t *err) {
    return alloc_contiguous_common(a, pages, ATLAS_KIND_RESERVED, out_id, out_start, err);
}

int atlas_alloc_alloc_scattered(atlas_allocator *a, uint64_t pages,
                                uint64_t *out_pages, uint32_t out_cap,
                                uint32_t *out_count, uint64_t *out_id,
                                uint32_t *err) {
    if (err) *err = ATLAS_OK;
    if (!a || !out_pages || !out_count || !out_id) return set_err(err, ATLAS_ERR_NULL);
    if (pages == 0 || pages > ATLAS_ALLOC_MAX_PAGES || pages > (uint64_t)UINT32_MAX)
        return set_err(err, ATLAS_ERR_INVALID);
    if ((uint64_t)out_cap < pages) return set_err(err, ATLAS_ERR_BOUNDS);
    if (a->next_id == 0ULL) return set_err(err, ATLAS_ERR_OVERFLOW);
    if (pages > a->usable - a->used_pages) return set_err(err, ATLAS_ERR_FULL);
    uint64_t *list = (uint64_t *)malloc((size_t)pages * sizeof(uint64_t));
    if (!list) return set_err(err, ATLAS_ERR_NOMEM);
    uint64_t count = 0;
    uint64_t cur = a->scatter_cursor;
    uint64_t scanned = 0;
    while (count < pages && scanned < a->usable) {
        if (cur >= a->usable) cur = 0;
        if (page_is_free(a, cur)) {
            if (!take_free_page(a, cur)) break;
            list[count++] = cur;
            scanned = 0;
            cur++;
        } else {
            cur++;
            scanned++;
        }
    }
    if (count < pages) {
        for (uint64_t i = 0; i < count; i++) free_single_page(a, list[i]);
        free(list);
        return set_err(err, ATLAS_ERR_FULL);
    }
    a->scatter_cursor = cur;
    uint32_t idx = 0;
    atlas_entry *e = entry_alloc(a, &idx);
    if (!e) {
        for (uint64_t i = 0; i < count; i++) free_single_page(a, list[i]);
        free(list);
        return set_err(err, ATLAS_ERR_NOMEM);
    }
    uint64_t id = a->next_id;
    a->next_id++;
    memset(e, 0, sizeof(atlas_entry));
    e->id = id;
    e->start = 0;
    e->pages = count;
    e->block_pages = count;
    e->order = 0;
    e->kind = ATLAS_KIND_NORMAL;
    e->flags = ATLAS_FLAG_SCATTERED;
    e->active = 1;
    e->scatter = list;
    if (a->active_txn != 0ULL) {
        e->flags |= ATLAS_FLAG_TXN;
        e->txn_id = (uint32_t)a->active_txn;
        if (!txn_log_push(a, id)) {
            for (uint64_t i = 0; i < count; i++) free_single_page(a, list[i]);
            free(list);
            e->id = 0;
            e->active = 0;
            entry_release_slot(a, idx);
            return set_err(err, ATLAS_ERR_NOMEM);
        }
    }
    if (!hash_insert(a, id, idx)) {
        for (uint64_t i = 0; i < count; i++) free_single_page(a, list[i]);
        free(list);
        e->id = 0;
        e->active = 0;
        entry_release_slot(a, idx);
        return set_err(err, ATLAS_ERR_NOMEM);
    }
    for (uint64_t i = 0; i < count; i++) out_pages[i] = list[i];
    a->used_pages += count;
    *out_count = (uint32_t)count;
    *out_id = id;
    return ATLAS_OK;
}

int atlas_alloc_commit_reserved(atlas_allocator *a, uint64_t id, uint32_t *err) {
    if (err) *err = ATLAS_OK;
    if (!a) return set_err(err, ATLAS_ERR_NULL);
    if (id == 0ULL) return set_err(err, ATLAS_ERR_INVALID);
    uint32_t idx = 0;
    if (!hash_find(a, id, &idx)) {
        return set_err(err, id < a->next_id ? ATLAS_ERR_DOUBLE_FREE : ATLAS_ERR_NOT_FOUND);
    }
    atlas_entry *e = &a->entries[idx];
    if (e->kind != ATLAS_KIND_RESERVED) return set_err(err, ATLAS_ERR_NOT_RESERVED);
    e->kind = ATLAS_KIND_NORMAL;
    if (a->reserved_count > 0) a->reserved_count--;
    return ATLAS_OK;
}

int atlas_alloc_release(atlas_allocator *a, uint64_t id, uint32_t *err) {
    if (err) *err = ATLAS_OK;
    if (!a) return set_err(err, ATLAS_ERR_NULL);
    if (id == 0ULL) return set_err(err, ATLAS_ERR_INVALID);
    uint32_t idx = 0;
    if (!hash_find(a, id, &idx)) {
        return set_err(err, id < a->next_id ? ATLAS_ERR_DOUBLE_FREE : ATLAS_ERR_NOT_FOUND);
    }
    free_entry_at(a, idx);
    return ATLAS_OK;
}

int atlas_alloc_get_info(const atlas_allocator *a, uint64_t id, atlas_alloc_info *out) {
    if (!a || !out) return ATLAS_ERR_NULL;
    if (id == 0ULL) return ATLAS_ERR_INVALID;
    uint32_t idx = 0;
    if (!hash_find(a, id, &idx)) {
        return id < a->next_id ? ATLAS_ERR_DOUBLE_FREE : ATLAS_ERR_NOT_FOUND;
    }
    const atlas_entry *e = &a->entries[idx];
    out->id = e->id;
    out->start = e->start;
    out->pages = e->pages;
    out->block_pages = e->block_pages;
    out->order = e->order;
    out->kind = e->kind;
    out->flags = e->flags;
    out->txn_id = e->txn_id;
    return ATLAS_OK;
}

int atlas_alloc_get_stats(const atlas_allocator *a, atlas_alloc_stats *out) {
    if (!a || !out) return ATLAS_ERR_NULL;
    memset(out, 0, sizeof(*out));
    out->total_pages = a->usable;
    out->usable_pages = a->usable;
    out->used_pages = a->used_pages;
    out->free_pages = a->used_pages <= a->usable ? a->usable - a->used_pages : 0;
    out->active_allocations = a->hused;
    out->active_reservations = a->reserved_count;
    out->txns_started = a->txns_started;
    out->txns_rolled_back = a->txns_rolled_back;
    out->internal_waste = (double)a->internal_waste;
    uint64_t blocks = 0;
    uint64_t largest = 0;
    for (uint32_t k = 0; k <= a->max_order; k++) {
        uint64_t bits = a->bits_len[k];
        uint64_t words = (bits + 63u) / 64u;
        for (uint64_t i = 0; i < words; i++) {
            uint64_t v = a->bm[k][i];
            while (v != 0ULL) {
                uint32_t b = (uint32_t)__builtin_ctzll(v);
                uint64_t idx = i * 64u + b;
                if (idx < bits) {
                    blocks++;
                    uint64_t size = 1ULL << k;
                    if (size > largest) largest = size;
                }
                v &= v - 1u;
            }
        }
    }
    out->free_blocks = blocks;
    out->largest_free_block = largest;
    if (out->free_pages == 0u) {
        out->fragmentation = 0.0;
    } else {
        out->fragmentation = 1.0 - ((double)largest / (double)out->free_pages);
        if (out->fragmentation < 0.0) out->fragmentation = 0.0;
        if (out->fragmentation > 1.0) out->fragmentation = 1.0;
    }
    return ATLAS_OK;
}

int atlas_alloc_find_free_run(const atlas_allocator *a, uint64_t pages,
                              uint64_t *out_start, uint32_t *err) {
    if (err) *err = ATLAS_OK;
    if (!a || !out_start) return set_err(err, ATLAS_ERR_NULL);
    if (pages == 0 || pages > ATLAS_ALLOC_MAX_PAGES) return set_err(err, ATLAS_ERR_INVALID);
    uint32_t order = 0;
    if (!order_for_pages(pages, &order)) return set_err(err, ATLAS_ERR_OVERFLOW);
    if (order > a->max_order) return set_err(err, ATLAS_ERR_TOO_LARGE);
    uint64_t idx = 0;
    for (uint32_t k = order; k <= a->max_order; k++) {
        if (find_free_block(a, k, &idx)) {
            uint64_t start = idx << k;
            if (start >= a->usable || ((1ULL << k) > a->usable - start)) {
                return set_err(err, ATLAS_ERR_BOUNDS);
            }
            *out_start = start;
            return ATLAS_OK;
        }
    }
    return set_err(err, ATLAS_ERR_FULL);
}

int atlas_alloc_txn_begin(atlas_allocator *a, uint64_t *out_txn_id, uint32_t *err) {
    if (err) *err = ATLAS_OK;
    if (!a || !out_txn_id) return set_err(err, ATLAS_ERR_NULL);
    if (a->active_txn != 0ULL) return set_err(err, ATLAS_ERR_TXN_ACTIVE);
    if (a->next_txn == 0ULL) return set_err(err, ATLAS_ERR_OVERFLOW);
    uint64_t id = a->next_txn++;
    a->active_txn = id;
    a->txn_len = 0;
    a->txns_started++;
    *out_txn_id = id;
    return ATLAS_OK;
}

int atlas_alloc_txn_commit(atlas_allocator *a, uint64_t txn_id, uint32_t *err) {
    if (err) *err = ATLAS_OK;
    if (!a) return set_err(err, ATLAS_ERR_NULL);
    if (a->active_txn == 0ULL || a->active_txn != txn_id) return set_err(err, ATLAS_ERR_NO_TXN);
    for (uint32_t i = 0; i < a->txn_len; i++) {
        uint32_t idx = 0;
        if (hash_find(a, a->txn_log[i], &idx)) {
            a->entries[idx].flags &= ~ATLAS_FLAG_TXN;
            a->entries[idx].txn_id = 0;
        }
    }
    a->txn_len = 0;
    a->active_txn = 0;
    return ATLAS_OK;
}

int atlas_alloc_txn_rollback(atlas_allocator *a, uint64_t txn_id, uint32_t *err) {
    if (err) *err = ATLAS_OK;
    if (!a) return set_err(err, ATLAS_ERR_NULL);
    if (a->active_txn == 0ULL || a->active_txn != txn_id) return set_err(err, ATLAS_ERR_NO_TXN);
    for (uint32_t i = a->txn_len; i > 0; i--) {
        uint64_t id = a->txn_log[i - 1u];
        uint32_t idx = 0;
        if (hash_find(a, id, &idx)) {
            if (a->entries[idx].active && a->entries[idx].txn_id == (uint32_t)txn_id) {
                free_entry_at(a, idx);
            }
        }
    }
    a->txn_len = 0;
    a->active_txn = 0;
    a->txns_rolled_back++;
    return ATLAS_OK;
}

int atlas_alloc_validate(const atlas_allocator *a, uint32_t *err) {
    if (err) *err = ATLAS_OK;
    if (!a) {
        set_err(err, ATLAS_ERR_NULL);
        return 0;
    }
    uint8_t *occ = (uint8_t *)calloc((size_t)a->usable, 1);
    if (!occ) {
        set_err(err, ATLAS_ERR_NOMEM);
        return 0;
    }
    int ok = 1;
    uint64_t free_count = 0;
    for (uint32_t k = 0; k <= a->max_order && ok; k++) {
        uint64_t bits = a->bits_len[k];
        for (uint64_t i = 0; i < bits && ok; i++) {
            if (!bit_get(a->bm[k], i)) continue;
            uint64_t start = i << k;
            uint64_t len = 1ULL << k;
            if (start >= a->usable || len > a->usable - start) {
                ok = 0;
                break;
            }
            if (k > 0u) {
                if (bit_get(a->bm[k - 1u], i * 2u) || bit_get(a->bm[k - 1u], i * 2u + 1u)) {
                    ok = 0;
                    break;
                }
            }
            if (k < a->max_order && bit_get(a->bm[k + 1u], i >> 1)) {
                ok = 0;
                break;
            }
            for (uint64_t p = start; p < start + len; p++) {
                if (occ[p] != 0) {
                    ok = 0;
                    break;
                }
                occ[p] = 1;
                free_count++;
            }
        }
    }
    uint64_t used_count = 0;
    uint32_t active_entries = 0;
    if (ok) {
        for (uint32_t idx = 0; idx < a->entry_len && ok; idx++) {
            const atlas_entry *e = &a->entries[idx];
            if (!e->active) continue;
            active_entries++;
            uint32_t hidx = 0;
            if (!hash_find(a, e->id, &hidx) || hidx != idx) {
                ok = 0;
                break;
            }
            if (e->flags & ATLAS_FLAG_SCATTERED) {
                if (!e->scatter || e->pages == 0) {
                    ok = 0;
                    break;
                }
                for (uint64_t i = 0; i < e->pages; i++) {
                    uint64_t p = e->scatter[i];
                    if (p >= a->usable || occ[p] != 0) {
                        ok = 0;
                        break;
                    }
                    occ[p] = 2;
                    used_count++;
                }
            } else {
                if (e->order > a->max_order || e->block_pages != (1ULL << e->order)) {
                    ok = 0;
                    break;
                }
                if (e->start != ((e->start >> e->order) << e->order)) {
                    ok = 0;
                    break;
                }
                if (e->start >= a->usable || e->block_pages > a->usable - e->start) {
                    ok = 0;
                    break;
                }
                if (e->pages > e->block_pages) {
                    ok = 0;
                    break;
                }
                for (uint64_t p = e->start; p < e->start + e->block_pages; p++) {
                    if (occ[p] != 0) {
                        ok = 0;
                        break;
                    }
                    occ[p] = 2;
                    used_count++;
                }
            }
            if (e->kind == ATLAS_KIND_RESERVED && e->flags & ATLAS_FLAG_SCATTERED) {
                ok = 0;
            }
        }
        for (uint64_t p = 0; p < a->usable && ok; p++) {
            if (occ[p] == 0) ok = 0;
        }
        if (ok) {
            if (used_count != a->used_pages) ok = 0;
            if (free_count + used_count != a->usable) ok = 0;
            if (active_entries != a->hused) ok = 0;
        }
    }
    free(occ);
    if (!ok) {
        set_err(err, ATLAS_ERR_INVALID);
        return 0;
    }
    return 1;
}
