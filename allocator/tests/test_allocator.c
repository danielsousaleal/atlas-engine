/* Unit tests for the ATLAS C17 buddy allocator. */
#include "atlas_alloc.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static int g_pass = 0;
static int g_fail = 0;

#define CHECK(cond) do { if (!(cond)) { g_fail++; fprintf(stderr, "FAIL %s:%d: %s\n", __FILE__, __LINE__, #cond); return 1; } } while (0)

static int t_abi(void) {
    CHECK(atlas_alloc_abi_version() == 1u);
    CHECK(strcmp(atlas_alloc_error_string(ATLAS_ALLOC_OK), "ok") == 0);
    CHECK(strcmp(atlas_alloc_error_string(ATLAS_ALLOC_ERR_DOUBLE_FREE), "double free") == 0);
    CHECK(strcmp(atlas_alloc_error_string(999), "unknown") == 0);
    return 0;
}

static int t_create_bounds(void) {
    CHECK(atlas_alloc_create(0, 4096) == NULL);
    CHECK(atlas_alloc_create(ATLAS_ALLOC_MAX_ORDER_LIMIT + 1u, 4096) == NULL);
    atlas_allocator *a = atlas_alloc_create(4, 1024);
    CHECK(a != NULL);
    CHECK(atlas_alloc_total_units(a) == 16u);
    atlas_alloc_destroy(a);
    atlas_alloc_destroy(NULL);
    return 0;
}

static int t_initial_state(void) {
    atlas_allocator *a = atlas_alloc_create(10, 4096);
    CHECK(a != NULL);
    atlas_alloc_stats s;
    CHECK(atlas_alloc_stats_get(a, &s) == ATLAS_ALLOC_OK);
    CHECK(s.total_units == 1024u);
    CHECK(s.free_units == 1024u);
    CHECK(s.largest_free_block == 1024u);
    CHECK(s.free_blocks == 1u);
    CHECK(s.fragmentation == 0.0);
    CHECK(atlas_alloc_check_invariants(a) == ATLAS_ALLOC_OK);
    atlas_alloc_destroy(a);
    return 0;
}

static int t_reserve_exact_and_alignment(void) {
    atlas_allocator *a = atlas_alloc_create(12, 4096);
    CHECK(a != NULL);
    for (int i = 0; i < 8; i++) {
        uint64_t start = 0, granted = 0;
        CHECK(atlas_alloc_reserve(a, 64, &start, &granted) == ATLAS_ALLOC_OK);
        CHECK(granted == 64u);
        CHECK((start % 64u) == 0u);
        CHECK(atlas_alloc_check_invariants(a) == ATLAS_ALLOC_OK);
    }
    atlas_alloc_stats s;
    CHECK(atlas_alloc_stats_get(a, &s) == ATLAS_ALLOC_OK);
    CHECK(s.free_units == 4096u - 512u);
    atlas_alloc_destroy(a);
    return 0;
}

static int t_reserve_rounds_up(void) {
    atlas_allocator *a = atlas_alloc_create(10, 4096);
    CHECK(a != NULL);
    uint64_t start = 0, granted = 0;
    CHECK(atlas_alloc_reserve(a, 33, &start, &granted) == ATLAS_ALLOC_OK);
    CHECK(granted == 64u);
    CHECK(atlas_alloc_release(a, start, granted) == ATLAS_ALLOC_OK);
    CHECK(atlas_alloc_reserve(a, 1, &start, &granted) == ATLAS_ALLOC_OK);
    CHECK(granted == 1u);
    CHECK(atlas_alloc_release(a, start, granted) == ATLAS_ALLOC_OK);
    atlas_alloc_destroy(a);
    return 0;
}

static int t_exhaustion(void) {
    atlas_allocator *a = atlas_alloc_create(8, 4096);
    CHECK(a != NULL);
    uint64_t starts[256];
    for (int i = 0; i < 256; i++) {
        uint64_t granted = 0;
        CHECK(atlas_alloc_reserve(a, 1, &starts[i], &granted) == ATLAS_ALLOC_OK);
        CHECK(granted == 1u);
    }
    uint64_t start = 0, granted = 0;
    CHECK(atlas_alloc_reserve(a, 1, &start, &granted) == ATLAS_ALLOC_ERR_NOMEM);
    for (int i = 0; i < 256; i++) CHECK(atlas_alloc_release(a, starts[i], 1u) == ATLAS_ALLOC_OK);
    atlas_alloc_stats s;
    CHECK(atlas_alloc_stats_get(a, &s) == ATLAS_ALLOC_OK);
    CHECK(s.free_units == 256u);
    CHECK(s.largest_free_block == 256u);
    CHECK(atlas_alloc_check_invariants(a) == ATLAS_ALLOC_OK);
    atlas_alloc_destroy(a);
    return 0;
}

static int t_coalesce_full(void) {
    atlas_allocator *a = atlas_alloc_create(12, 4096);
    CHECK(a != NULL);
    uint64_t start = 0, granted = 0;
    CHECK(atlas_alloc_reserve(a, 2048, &start, &granted) == ATLAS_ALLOC_OK);
    CHECK(granted == 2048u);
    CHECK(start == 0u);
    CHECK(atlas_alloc_reserve(a, 1024, &start, &granted) == ATLAS_ALLOC_OK);
    CHECK(start == 2048u);
    CHECK(atlas_alloc_reserve(a, 1024, &start, &granted) == ATLAS_ALLOC_OK);
    CHECK(atlas_alloc_release(a, 2048u, 1024u) == ATLAS_ALLOC_OK);
    CHECK(atlas_alloc_release(a, 3072u, 1024u) == ATLAS_ALLOC_OK);
    CHECK(atlas_alloc_release(a, 0u, 2048u) == ATLAS_ALLOC_OK);
    atlas_alloc_stats s;
    CHECK(atlas_alloc_stats_get(a, &s) == ATLAS_ALLOC_OK);
    CHECK(s.free_units == 4096u);
    CHECK(s.free_blocks == 1u);
    CHECK(s.largest_free_block == 4096u);
    CHECK(s.fragmentation == 0.0);
    CHECK(atlas_alloc_check_invariants(a) == ATLAS_ALLOC_OK);
    atlas_alloc_destroy(a);
    return 0;
}

static int t_double_free(void) {
    atlas_allocator *a = atlas_alloc_create(10, 4096);
    CHECK(a != NULL);
    uint64_t start = 0, granted = 0;
    CHECK(atlas_alloc_reserve(a, 16, &start, &granted) == ATLAS_ALLOC_OK);
    CHECK(atlas_alloc_release(a, start, granted) == ATLAS_ALLOC_OK);
    CHECK(atlas_alloc_release(a, start, granted) == ATLAS_ALLOC_ERR_DOUBLE_FREE);
    CHECK(atlas_alloc_release(a, start, granted) == ATLAS_ALLOC_ERR_DOUBLE_FREE);
    atlas_alloc_stats s;
    CHECK(atlas_alloc_stats_get(a, &s) == ATLAS_ALLOC_OK);
    CHECK(s.double_free_rejects == 2u);
    CHECK(s.free_units == 1024u);
    CHECK(atlas_alloc_check_invariants(a) == ATLAS_ALLOC_OK);
    atlas_alloc_destroy(a);
    return 0;
}

static int t_invalid_release(void) {
    atlas_allocator *a = atlas_alloc_create(10, 4096);
    CHECK(a != NULL);
    uint64_t start = 0, granted = 0;
    CHECK(atlas_alloc_reserve(a, 8, &start, &granted) == ATLAS_ALLOC_OK);
    /* wrong grant size for a live block */
    CHECK(atlas_alloc_release(a, start, 4u) == ATLAS_ALLOC_ERR_DOUBLE_FREE);
    /* unaligned start */
    CHECK(atlas_alloc_release(a, start + 1u, granted) == ATLAS_ALLOC_ERR_INVALID);
    /* non power of two */
    CHECK(atlas_alloc_release(a, start, 6u) == ATLAS_ALLOC_ERR_INVALID);
    /* out of bounds */
    CHECK(atlas_alloc_release(a, 1024u, 1u) == ATLAS_ALLOC_ERR_BOUNDS);
    CHECK(atlas_alloc_release(a, 1020u, 8u) == ATLAS_ALLOC_ERR_BOUNDS);
    /* the live block is untouched */
    CHECK(atlas_alloc_release(a, start, granted) == ATLAS_ALLOC_OK);
    CHECK(atlas_alloc_check_invariants(a) == ATLAS_ALLOC_OK);
    atlas_alloc_destroy(a);
    return 0;
}

static int t_overflow_guards(void) {
    atlas_allocator *a = atlas_alloc_create(10, 4096);
    CHECK(a != NULL);
    uint64_t start = 0, granted = 0;
    CHECK(atlas_alloc_reserve(a, 0, &start, &granted) == ATLAS_ALLOC_ERR_INVALID);
    CHECK(atlas_alloc_reserve(a, UINT64_MAX, &start, &granted) == ATLAS_ALLOC_ERR_NOMEM);
    CHECK(atlas_alloc_reserve(a, (1ull << 62), &start, &granted) == ATLAS_ALLOC_ERR_NOMEM);
    CHECK(atlas_alloc_reserve(a, 1024u, &start, &granted) == ATLAS_ALLOC_OK);
    CHECK(atlas_alloc_reserve(a, 1024u, &start, &granted) == ATLAS_ALLOC_ERR_NOMEM);
    CHECK(atlas_alloc_release(a, UINT64_MAX, 1u) == ATLAS_ALLOC_ERR_BOUNDS);
    CHECK(atlas_alloc_release(a, UINT64_MAX - 3u, 4u) == ATLAS_ALLOC_ERR_BOUNDS);
    CHECK(atlas_alloc_release(a, 0u, (1ull << 63)) == ATLAS_ALLOC_ERR_BOUNDS);
    CHECK(atlas_alloc_check_invariants(a) == ATLAS_ALLOC_OK);
    atlas_alloc_destroy(a);
    return 0;
}

static int t_null_arguments(void) {
    CHECK(atlas_alloc_reserve(NULL, 1, NULL, NULL) == ATLAS_ALLOC_ERR_INVALID);
    CHECK(atlas_alloc_release(NULL, 0, 1) == ATLAS_ALLOC_ERR_INVALID);
    CHECK(atlas_alloc_stats_get(NULL, NULL) == ATLAS_ALLOC_ERR_INVALID);
    CHECK(atlas_alloc_check_invariants(NULL) == ATLAS_ALLOC_ERR_INVALID);
    atlas_allocator *a = atlas_alloc_create(4, 1);
    CHECK(a != NULL);
    uint64_t x = 0;
    CHECK(atlas_alloc_reserve(a, 1, &x, NULL) == ATLAS_ALLOC_ERR_INVALID);
    CHECK(atlas_alloc_stats_get(a, NULL) == ATLAS_ALLOC_ERR_INVALID);
    CHECK(atlas_alloc_scatter(a, 1, NULL, 1, NULL) == 0u);
    atlas_alloc_destroy(a);
    return 0;
}

static int t_fragmentation_metric(void) {
    atlas_allocator *a = atlas_alloc_create(8, 4096);
    CHECK(a != NULL);
    /* allocate every other unit: 128 live blocks of 1 unit */
    uint64_t first = 0, granted = 0;
    CHECK(atlas_alloc_reserve(a, 64, &first, &granted) == ATLAS_ALLOC_OK); /* 64 units */
    CHECK(atlas_alloc_reserve(a, 64, &first, &granted) == ATLAS_ALLOC_OK);
    CHECK(atlas_alloc_reserve(a, 64, &first, &granted) == ATLAS_ALLOC_OK);
    CHECK(atlas_alloc_reserve(a, 64, &first, &granted) == ATLAS_ALLOC_OK); /* all 256 used */
    CHECK(atlas_alloc_release(a, 0u, 64u) == ATLAS_ALLOC_OK);
    CHECK(atlas_alloc_release(a, 128u, 64u) == ATLAS_ALLOC_OK);
    atlas_alloc_stats s;
    CHECK(atlas_alloc_stats_get(a, &s) == ATLAS_ALLOC_OK);
    CHECK(s.free_units == 128u);
    CHECK(s.largest_free_block == 64u);
    CHECK(s.fragmentation > 0.49 && s.fragmentation < 0.51);
    CHECK(atlas_alloc_check_invariants(a) == ATLAS_ALLOC_OK);
    atlas_alloc_destroy(a);
    return 0;
}

static int t_scatter_roundtrip(void) {
    atlas_allocator *a = atlas_alloc_create(8, 4096);
    CHECK(a != NULL);
    uint64_t units[100];
    int err = 0;
    uint64_t n = atlas_alloc_scatter(a, 100, units, 100, &err);
    CHECK(err == ATLAS_ALLOC_OK);
    CHECK(n == 100u);
    for (uint64_t i = 0; i < n; i++) CHECK(units[i] < 256u);
    atlas_alloc_stats s;
    CHECK(atlas_alloc_stats_get(a, &s) == ATLAS_ALLOC_OK);
    CHECK(s.free_units == 156u);
    CHECK(atlas_alloc_check_invariants(a) == ATLAS_ALLOC_OK);
    CHECK(atlas_alloc_release_scatter(a, units, n) == ATLAS_ALLOC_OK);
    CHECK(atlas_alloc_stats_get(a, &s) == ATLAS_ALLOC_OK);
    CHECK(s.free_units == 256u);
    CHECK(s.largest_free_block == 256u);
    CHECK(atlas_alloc_check_invariants(a) == ATLAS_ALLOC_OK);
    atlas_alloc_destroy(a);
    return 0;
}

static int t_scatter_expands_and_partial(void) {
    atlas_allocator *a = atlas_alloc_create(9, 4096);
    CHECK(a != NULL);
    /* consume 400 single units then request 400 more: expansion path */
    uint64_t units[512];
    int err = 0;
    uint64_t n = atlas_alloc_scatter(a, 512, units, 512, &err);
    CHECK(err == ATLAS_ALLOC_OK);
    CHECK(n == 512u);
    CHECK(atlas_alloc_release_scatter(a, units, 512) == ATLAS_ALLOC_OK);
    /* partial request beyond free */
    n = atlas_alloc_scatter(a, 1000, units, 512, &err);
    CHECK(err == ATLAS_ALLOC_ERR_NOMEM);
    CHECK(n == 512u);
    CHECK(atlas_alloc_release_scatter(a, units, 512) == ATLAS_ALLOC_OK);
    CHECK(atlas_alloc_check_invariants(a) == ATLAS_ALLOC_OK);

    atlas_alloc_destroy(a);
    return 0;
}

static int t_scatter_double_free(void) {
    atlas_allocator *a = atlas_alloc_create(6, 4096);
    CHECK(a != NULL);
    uint64_t units[4];
    int err = 0;
    uint64_t n = atlas_alloc_scatter(a, 4, units, 4, &err);
    CHECK(n == 4u);
    CHECK(atlas_alloc_release_scatter(a, units, 4) == ATLAS_ALLOC_OK);
    CHECK(atlas_alloc_release_scatter(a, units, 4) == ATLAS_ALLOC_ERR_DOUBLE_FREE);
    uint64_t bad[1] = { 9999u };
    CHECK(atlas_alloc_release_scatter(a, bad, 1) == ATLAS_ALLOC_ERR_BOUNDS);
    CHECK(atlas_alloc_check_invariants(a) == ATLAS_ALLOC_OK);
    atlas_alloc_destroy(a);
    return 0;
}

static int t_txn_commit(void) {
    atlas_allocator *a = atlas_alloc_create(10, 4096);
    CHECK(a != NULL);
    int err = 0;
    uint64_t txn = atlas_alloc_txn_begin(a, &err);
    CHECK(err == ATLAS_ALLOC_OK);
    CHECK(txn == 1u);
    CHECK(atlas_alloc_txn_active(a, txn) == 1);
    uint64_t start = 0, granted = 0;
    CHECK(atlas_alloc_reserve(a, 8, &start, &granted) == ATLAS_ALLOC_OK);
    CHECK(atlas_alloc_txn_track(a, txn, start, granted) == ATLAS_ALLOC_OK);
    atlas_alloc_stats s;
    CHECK(atlas_alloc_stats_get(a, &s) == ATLAS_ALLOC_OK);
    CHECK(s.reserved_units == 8u);
    CHECK(s.active_txns == 1u);
    CHECK(atlas_alloc_txn_commit(a, txn) == ATLAS_ALLOC_OK);
    CHECK(atlas_alloc_txn_active(a, txn) == 0);
    CHECK(atlas_alloc_stats_get(a, &s) == ATLAS_ALLOC_OK);
    CHECK(s.reserved_units == 0u);
    CHECK(s.free_units == 1016u);
    CHECK(atlas_alloc_txn_commit(a, txn) == ATLAS_ALLOC_ERR_TXN);
    CHECK(atlas_alloc_release(a, start, granted) == ATLAS_ALLOC_OK);
    CHECK(atlas_alloc_check_invariants(a) == ATLAS_ALLOC_OK);
    atlas_alloc_destroy(a);
    return 0;
}

static int t_txn_rollback(void) {
    atlas_allocator *a = atlas_alloc_create(10, 4096);
    CHECK(a != NULL);
    int err = 0;
    uint64_t txn = atlas_alloc_txn_begin(a, &err);
    uint64_t s1 = 0, g1 = 0, s2 = 0, g2 = 0;
    CHECK(atlas_alloc_reserve(a, 16, &s1, &g1) == ATLAS_ALLOC_OK);
    CHECK(atlas_alloc_reserve(a, 32, &s2, &g2) == ATLAS_ALLOC_OK);
    CHECK(atlas_alloc_txn_track(a, txn, s1, g1) == ATLAS_ALLOC_OK);
    CHECK(atlas_alloc_txn_track(a, txn, s2, g2) == ATLAS_ALLOC_OK);
    CHECK(atlas_alloc_txn_rollback(a, txn) == ATLAS_ALLOC_OK);
    atlas_alloc_stats s;
    CHECK(atlas_alloc_stats_get(a, &s) == ATLAS_ALLOC_OK);
    CHECK(s.free_units == 1024u);
    CHECK(s.reserved_units == 0u);
    CHECK(s.rollbacks == 1u);
    CHECK(s.largest_free_block == 1024u);
    CHECK(atlas_alloc_txn_rollback(a, txn) == ATLAS_ALLOC_ERR_TXN);
    CHECK(atlas_alloc_check_invariants(a) == ATLAS_ALLOC_OK);
    atlas_alloc_destroy(a);
    return 0;
}

static int t_txn_partial_failure(void) {
    atlas_allocator *a = atlas_alloc_create(8, 4096);
    CHECK(a != NULL);
    int err = 0;
    uint64_t txn = atlas_alloc_txn_begin(a, &err);
    /* second reservation fails: the first must be rolled back */
    uint64_t s1 = 0, g1 = 0, s2 = 0, g2 = 0;
    CHECK(atlas_alloc_reserve(a, 128, &s1, &g1) == ATLAS_ALLOC_OK);
    CHECK(atlas_alloc_txn_track(a, txn, s1, g1) == ATLAS_ALLOC_OK);
    CHECK(atlas_alloc_reserve(a, 256, &s2, &g2) == ATLAS_ALLOC_ERR_NOMEM);
    CHECK(atlas_alloc_txn_rollback(a, txn) == ATLAS_ALLOC_OK);
    atlas_alloc_stats s;
    CHECK(atlas_alloc_stats_get(a, &s) == ATLAS_ALLOC_OK);
    CHECK(s.free_units == 256u);
    CHECK(s.largest_free_block == 256u);
    atlas_alloc_destroy(a);
    return 0;
}

static int t_txn_scatter(void) {
    atlas_allocator *a = atlas_alloc_create(8, 4096);
    CHECK(a != NULL);
    int err = 0;
    uint64_t txn = atlas_alloc_txn_begin(a, &err);
    uint64_t units[8];
    CHECK(atlas_alloc_scatter(a, 8, units, 8, &err) == 8u);
    CHECK(atlas_alloc_txn_track_scatter(a, txn, units, 8) == ATLAS_ALLOC_OK);
    CHECK(atlas_alloc_txn_rollback(a, txn) == ATLAS_ALLOC_OK);
    atlas_alloc_stats s;
    CHECK(atlas_alloc_stats_get(a, &s) == ATLAS_ALLOC_OK);
    CHECK(s.free_units == 256u);
    CHECK(s.largest_free_block == 256u);
    CHECK(atlas_alloc_check_invariants(a) == ATLAS_ALLOC_OK);
    atlas_alloc_destroy(a);
    return 0;
}

static uint64_t rng_next(uint64_t *state) {
    uint64_t x = *state;
    x ^= x << 13; x ^= x >> 7; x ^= x << 17;
    *state = x;
    return x;
}

static int t_fuzz_vs_reference(void) {
    atlas_allocator *a = atlas_alloc_create(12, 4096);
    CHECK(a != NULL);
    enum { MAX_REC = 4096 };
    static uint64_t rec_start[MAX_REC];
    static uint64_t rec_granted[MAX_REC];
    int nrec = 0;
    uint64_t live_units = 0;
    uint64_t rng = 0x9e3779b97f4a7c15ull;
    for (int step = 0; step < 20000; step++) {
        uint64_t r = rng_next(&rng);
        int do_release = (nrec > 0) && ((r % 100) < 45 || nrec > MAX_REC - 8);
        if (do_release) {
            int idx = (int)(rng_next(&rng) % (uint64_t)nrec);
            int rc = atlas_alloc_release(a, rec_start[idx], rec_granted[idx]);
            CHECK(rc == ATLAS_ALLOC_OK);
            live_units -= rec_granted[idx];
            rec_start[idx] = rec_start[nrec - 1];
            rec_granted[idx] = rec_granted[nrec - 1];
            nrec--;
        } else {
            uint64_t want = 1ull + (rng_next(&rng) % 96u);
            uint64_t start = 0, granted = 0;
            int rc = atlas_alloc_reserve(a, want, &start, &granted);
            if (rc == ATLAS_ALLOC_OK) {
                CHECK(granted >= want);
                CHECK((granted & (granted - 1ull)) == 0ull);
                CHECK((start % granted) == 0ull);
                rec_start[nrec] = start;
                rec_granted[nrec] = granted;
                nrec++;
                live_units += granted;
            } else {
                CHECK(rc == ATLAS_ALLOC_ERR_NOMEM);
            }
        }
        if ((step % 97) == 0) {
            atlas_alloc_stats s;
            CHECK(atlas_alloc_stats_get(a, &s) == ATLAS_ALLOC_OK);
            CHECK(s.free_units == 4096u - live_units);
            CHECK(atlas_alloc_check_invariants(a) == ATLAS_ALLOC_OK);
        }
    }
    for (int i = nrec - 1; i >= 0; i--) {
        CHECK(atlas_alloc_release(a, rec_start[i], rec_granted[i]) == ATLAS_ALLOC_OK);
        live_units -= rec_granted[i];
    }
    CHECK(live_units == 0u);
    atlas_alloc_stats s;
    CHECK(atlas_alloc_stats_get(a, &s) == ATLAS_ALLOC_OK);
    CHECK(s.free_units == 4096u);
    CHECK(s.free_blocks == 1u);
    CHECK(s.largest_free_block == 4096u);
    CHECK(atlas_alloc_check_invariants(a) == ATLAS_ALLOC_OK);
    atlas_alloc_destroy(a);
    return 0;
}

static int t_mixed_scatter_and_buddy(void) {
    atlas_allocator *a = atlas_alloc_create(10, 4096);
    CHECK(a != NULL);
    uint64_t s = 0, g = 0;
    CHECK(atlas_alloc_reserve(a, 256, &s, &g) == ATLAS_ALLOC_OK);
    CHECK(s == 0u && g == 256u);
    uint64_t units[128];
    int err = 0;
    uint64_t n = atlas_alloc_scatter(a, 128, units, 128, &err);
    CHECK(n == 128u);
    CHECK(err == ATLAS_ALLOC_OK);
    for (uint64_t i = 0; i < n; i++) CHECK(units[i] >= 256u);
    CHECK(atlas_alloc_release_scatter(a, units, n) == ATLAS_ALLOC_OK);
    CHECK(atlas_alloc_release(a, s, g) == ATLAS_ALLOC_OK);
    atlas_alloc_stats st;
    CHECK(atlas_alloc_stats_get(a, &st) == ATLAS_ALLOC_OK);
    CHECK(st.free_units == 1024u);
    /* scatter splits a block, takes its left-edge unit and leaves the right siblings
     * free per level; releasing everything recovers one block through buddy coalescing. */
    CHECK(st.free_blocks == 1u);
    CHECK(st.fragmentation == 0.0);
    CHECK(atlas_alloc_check_invariants(a) == ATLAS_ALLOC_OK);
    atlas_alloc_destroy(a);
    return 0;
}

static int t_stress_many_allocs(void) {
    atlas_allocator *a = atlas_alloc_create(16, 4096); /* 65536 units */
    CHECK(a != NULL);
    enum { N = 8192 };
    uint64_t *starts = (uint64_t *)malloc(sizeof(uint64_t) * N);
    uint64_t *grants = (uint64_t *)malloc(sizeof(uint64_t) * N);
    CHECK(starts != NULL && grants != NULL);
    for (int i = 0; i < N; i++) {
        uint64_t want = 1ull + (uint64_t)(i % 8);
        CHECK(atlas_alloc_reserve(a, want, &starts[i], &grants[i]) == ATLAS_ALLOC_OK);
    }
    atlas_alloc_stats s;
    CHECK(atlas_alloc_stats_get(a, &s) == ATLAS_ALLOC_OK);
    CHECK(s.free_blocks > 1u);
    CHECK(s.fragmentation > 0.0);
    for (int i = N - 1; i >= 0; i--) CHECK(atlas_alloc_release(a, starts[i], grants[i]) == ATLAS_ALLOC_OK);
    CHECK(atlas_alloc_stats_get(a, &s) == ATLAS_ALLOC_OK);
    CHECK(s.free_units == 65536u);
    CHECK(s.free_blocks == 1u);
    CHECK(s.largest_free_block == 65536u);
    CHECK(atlas_alloc_check_invariants(a) == ATLAS_ALLOC_OK);
    free(starts);
    free(grants);
    atlas_alloc_destroy(a);
    return 0;
}

static int t_order_limits(void) {
    atlas_allocator *a = atlas_alloc_create(1, 4096);
    CHECK(a != NULL);
    uint64_t s = 0, g = 0;
    CHECK(atlas_alloc_reserve(a, 2, &s, &g) == ATLAS_ALLOC_OK);
    CHECK(g == 2u);
    CHECK(atlas_alloc_reserve(a, 1, &s, &g) == ATLAS_ALLOC_ERR_NOMEM);
    CHECK(atlas_alloc_release(a, 0u, 2u) == ATLAS_ALLOC_OK);
    CHECK(atlas_alloc_reserve(a, 1, &s, &g) == ATLAS_ALLOC_OK);
    CHECK(atlas_alloc_reserve(a, 1, &s, &g) == ATLAS_ALLOC_OK);
    CHECK(atlas_alloc_check_invariants(a) == ATLAS_ALLOC_OK);
    atlas_alloc_destroy(a);
    return 0;
}

static int t_max_order_arena(void) {
    atlas_allocator *a = atlas_alloc_create(ATLAS_ALLOC_MAX_ORDER_LIMIT, 4096);
    CHECK(a != NULL);
    uint64_t s = 0, g = 0;
    CHECK(atlas_alloc_reserve(a, 1, &s, &g) == ATLAS_ALLOC_OK);
    CHECK(atlas_alloc_release(a, s, g) == ATLAS_ALLOC_OK);
    atlas_alloc_stats st;
    CHECK(atlas_alloc_stats_get(a, &st) == ATLAS_ALLOC_OK);
    CHECK(st.total_units == (1ull << ATLAS_ALLOC_MAX_ORDER_LIMIT));
    CHECK(st.free_units == st.total_units);
    CHECK(st.free_blocks == 1u);
    atlas_alloc_destroy(a);
    return 0;
}

typedef int (*test_fn)(void);

typedef struct { const char *name; test_fn fn; } test_case;

int main(void) {
    test_case cases[] = {
        { "abi", t_abi },
        { "create_bounds", t_create_bounds },
        { "initial_state", t_initial_state },
        { "reserve_exact_and_alignment", t_reserve_exact_and_alignment },
        { "reserve_rounds_up", t_reserve_rounds_up },
        { "exhaustion", t_exhaustion },
        { "coalesce_full", t_coalesce_full },
        { "double_free", t_double_free },
        { "invalid_release", t_invalid_release },
        { "overflow_guards", t_overflow_guards },
        { "null_arguments", t_null_arguments },
        { "fragmentation_metric", t_fragmentation_metric },
        { "scatter_roundtrip", t_scatter_roundtrip },
        { "scatter_expands_and_partial", t_scatter_expands_and_partial },
        { "scatter_double_free", t_scatter_double_free },
        { "txn_commit", t_txn_commit },
        { "txn_rollback", t_txn_rollback },
        { "txn_partial_failure", t_txn_partial_failure },
        { "txn_scatter", t_txn_scatter },
        { "fuzz_vs_reference", t_fuzz_vs_reference },
        { "mixed_scatter_and_buddy", t_mixed_scatter_and_buddy },
        { "stress_many_allocs", t_stress_many_allocs },
        { "order_limits", t_order_limits },
        { "max_order_arena", t_max_order_arena },
    };
    size_t n = sizeof(cases) / sizeof(cases[0]);
    for (size_t i = 0; i < n; i++) {
        int rc = cases[i].fn();
        if (rc == 0) { g_pass++; printf("ok   allocator.%s\n", cases[i].name); }
        else { printf("FAIL allocator.%s\n", cases[i].name); }
    }
    printf("allocator tests: passed=%d failed=%d total=%d\n", g_pass, g_fail, g_pass + g_fail);
    return g_fail == 0 ? 0 : 1;
}
