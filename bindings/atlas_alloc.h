#ifndef ATLAS_ALLOC_H
#define ATLAS_ALLOC_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define ATLAS_ALLOC_ABI_VERSION 1u
#define ATLAS_ALLOC_MAX_PAGES (1ULL << 22)

enum atlas_alloc_error {
    ATLAS_OK = 0,
    ATLAS_ERR_NULL = 1,
    ATLAS_ERR_INVALID = 2,
    ATLAS_ERR_NOMEM = 3,
    ATLAS_ERR_OVERFLOW = 4,
    ATLAS_ERR_DOUBLE_FREE = 5,
    ATLAS_ERR_NOT_FOUND = 6,
    ATLAS_ERR_TXN_ACTIVE = 7,
    ATLAS_ERR_NO_TXN = 8,
    ATLAS_ERR_BOUNDS = 9,
    ATLAS_ERR_FULL = 10,
    ATLAS_ERR_TOO_LARGE = 11,
    ATLAS_ERR_NOT_RESERVED = 12
};

enum atlas_alloc_kind {
    ATLAS_KIND_NORMAL = 0,
    ATLAS_KIND_RESERVED = 1
};

enum atlas_alloc_flags {
    ATLAS_FLAG_CONTIGUOUS = 1u,
    ATLAS_FLAG_SCATTERED = 2u,
    ATLAS_FLAG_TXN = 4u
};

typedef struct atlas_allocator atlas_allocator;

typedef struct atlas_alloc_info {
    uint64_t id;
    uint64_t start;
    uint64_t pages;
    uint64_t block_pages;
    uint32_t order;
    uint32_t kind;
    uint32_t flags;
    uint32_t txn_id;
} atlas_alloc_info;

typedef struct atlas_alloc_stats {
    uint64_t total_pages;
    uint64_t usable_pages;
    uint64_t used_pages;
    uint64_t free_pages;
    uint64_t free_blocks;
    uint64_t largest_free_block;
    uint32_t active_allocations;
    uint32_t active_reservations;
    uint32_t txns_started;
    uint32_t txns_rolled_back;
    double fragmentation;
    double internal_waste;
} atlas_alloc_stats;

uint32_t atlas_alloc_abi_version(void);
const char *atlas_alloc_error_name(uint32_t err);

atlas_allocator *atlas_alloc_create(uint64_t pages, uint32_t *err);
void atlas_alloc_destroy(atlas_allocator *alloc);

int atlas_alloc_alloc_contiguous(atlas_allocator *alloc, uint64_t pages,
                                 uint64_t *out_id, uint64_t *out_start,
                                 uint32_t *err);
int atlas_alloc_alloc_scattered(atlas_allocator *alloc, uint64_t pages,
                                uint64_t *out_pages, uint32_t out_cap,
                                uint32_t *out_count, uint64_t *out_id,
                                uint32_t *err);
int atlas_alloc_reserve_contiguous(atlas_allocator *alloc, uint64_t pages,
                                   uint64_t *out_id, uint64_t *out_start,
                                   uint32_t *err);
int atlas_alloc_commit_reserved(atlas_allocator *alloc, uint64_t id, uint32_t *err);
int atlas_alloc_release(atlas_allocator *alloc, uint64_t id, uint32_t *err);
int atlas_alloc_get_info(const atlas_allocator *alloc, uint64_t id, atlas_alloc_info *out);
int atlas_alloc_get_stats(const atlas_allocator *alloc, atlas_alloc_stats *out);
int atlas_alloc_validate(const atlas_allocator *alloc, uint32_t *err);
int atlas_alloc_find_free_run(const atlas_allocator *alloc, uint64_t pages,
                              uint64_t *out_start, uint32_t *err);

int atlas_alloc_txn_begin(atlas_allocator *alloc, uint64_t *out_txn_id, uint32_t *err);
int atlas_alloc_txn_commit(atlas_allocator *alloc, uint64_t txn_id, uint32_t *err);
int atlas_alloc_txn_rollback(atlas_allocator *alloc, uint64_t txn_id, uint32_t *err);

#ifdef __cplusplus
}
#endif

#endif
