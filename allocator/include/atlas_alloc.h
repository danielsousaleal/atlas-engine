/* ATLAS resource allocator (C17) - stable C ABI, version 1.
 *
 * Buddy allocator over a power-of-two arena of "units" with dynamic bitmaps:
 *   - contiguous (buddy) reservation/release, power-of-two rounding
 *   - non-contiguous (scatter) reservation/release from the unit free pool
 *   - double-free rejection, alignment/bounds validation, integer overflow checks
 *   - per-transaction reservation tracking with LIFO rollback
 *   - fragmentation statistics
 *
 * Ownership: every pointer returned by this ABI is owned by the caller and must be
 * released with the matching atlas_alloc_* function on the same allocator handle.
 */
#ifndef ATLAS_ALLOC_H_
#define ATLAS_ALLOC_H_

#include <stdint.h>
#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

#define ATLAS_ALLOC_ABI_VERSION 1u
#define ATLAS_ALLOC_MAX_ORDER_LIMIT 24u

/* Error codes: every entry point returns ATLAS_ALLOC_OK (0) or a negative code. */
#define ATLAS_ALLOC_OK 0
#define ATLAS_ALLOC_ERR_INVALID (-1)
#define ATLAS_ALLOC_ERR_BOUNDS (-2)
#define ATLAS_ALLOC_ERR_DOUBLE_FREE (-3)
#define ATLAS_ALLOC_ERR_NOMEM (-4)
#define ATLAS_ALLOC_ERR_OVERFLOW (-5)
#define ATLAS_ALLOC_ERR_TXN (-6)
#define ATLAS_ALLOC_ERR_STATE (-7)

typedef struct atlas_allocator atlas_allocator;

typedef struct atlas_alloc_stats {
    uint64_t total_units;
    uint64_t free_units;
    uint64_t reserved_units;      /* units held inside uncommitted transactions */
    uint64_t largest_free_block;  /* in units */
    uint64_t free_blocks;         /* number of free blocks (all orders) */
    uint64_t free_blocks_by_order[ATLAS_ALLOC_MAX_ORDER_LIMIT + 1];
    uint32_t max_order;
    uint32_t largest_free_order;
    double fragmentation;         /* 1 - largest_free_block / free_units, 0 when empty */
    uint64_t active_txns;
    uint64_t ops_alloc;
    uint64_t ops_free;
    uint64_t rollbacks;
    uint64_t double_free_rejects;
} atlas_alloc_stats;

uint32_t atlas_alloc_abi_version(void);
const char *atlas_alloc_error_string(int code);

/* Creates an arena of 2^max_order units. order_size_bytes is documentation only:
 * it records the simulated page/unit size used for fragmentation reporting. */
atlas_allocator *atlas_alloc_create(uint32_t max_order, uint64_t unit_bytes);
void atlas_alloc_destroy(atlas_allocator *a);

uint64_t atlas_alloc_total_units(const atlas_allocator *a);

/* Contiguous buddy reservation. `units` is rounded up to a power of two; `out_granted`
 * receives the rounded size and `out_start` the block index (start_unit * unit_bytes). */
int atlas_alloc_reserve(atlas_allocator *a, uint64_t units, uint64_t *out_start, uint64_t *out_granted);

/* Releases a block previously obtained from atlas_alloc_reserve (same start and granted). */
int atlas_alloc_release(atlas_allocator *a, uint64_t start, uint64_t granted);

/* Non-contiguous allocation of up to `min(units, capacity)` single units. Returns the number
 * of unit indices written into out_units. Returns 0 and sets *out_err on invalid input. */
uint64_t atlas_alloc_scatter(atlas_allocator *a, uint64_t units, uint64_t *out_units, uint64_t capacity, int *out_err);

/* Releases unit indices obtained from atlas_alloc_scatter. */
int atlas_alloc_release_scatter(atlas_allocator *a, const uint64_t *units, uint64_t count);

int atlas_alloc_stats_get(const atlas_allocator *a, atlas_alloc_stats *out);

/* Transactions: reservations are tracked and can be rolled back as a unit. */
uint64_t atlas_alloc_txn_begin(atlas_allocator *a, int *out_err);
int atlas_alloc_txn_track(atlas_allocator *a, uint64_t txn, uint64_t start, uint64_t granted);
int atlas_alloc_txn_track_scatter(atlas_allocator *a, uint64_t txn, const uint64_t *units, uint64_t count);
int atlas_alloc_txn_commit(atlas_allocator *a, uint64_t txn);
int atlas_alloc_txn_rollback(atlas_allocator *a, uint64_t txn);
int atlas_alloc_txn_active(const atlas_allocator *a, uint64_t txn);

/* Full structural check (O(total units)): bitmaps, counts and antichain invariants. */
int atlas_alloc_check_invariants(const atlas_allocator *a);

#ifdef __cplusplus
}
#endif
#endif /* ATLAS_ALLOC_H_ */
