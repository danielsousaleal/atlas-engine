#include "../bindings/atlas_alloc.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static int failures = 0;
static int passes = 0;

#define CHECK(cond, name) do { if (!(cond)) { printf("FAIL %s\n", name); failures++; } else { passes++; } } while (0)

static void test_abi_version(void) {
    CHECK(atlas_alloc_abi_version() == ATLAS_ALLOC_ABI_VERSION, "abi_version");
    CHECK(strcmp(atlas_alloc_error_name(ATLAS_ERR_DOUBLE_FREE), "double_free") == 0, "error_name");
    CHECK(strcmp(atlas_alloc_error_name(ATLAS_OK), "ok") == 0, "error_name_ok");
}

static void test_create_invalid(void) {
    uint32_t err = 0;
    CHECK(atlas_alloc_create(0, &err) == NULL && err == ATLAS_ERR_INVALID, "create_zero");
    err = 0;
    CHECK(atlas_alloc_create(ATLAS_ALLOC_MAX_PAGES + 1, &err) == NULL && err == ATLAS_ERR_INVALID, "create_too_many");
    atlas_allocator *a = atlas_alloc_create(8, NULL);
    CHECK(a != NULL, "create_null_err_ok");
    atlas_alloc_destroy(a);
    atlas_alloc_destroy(NULL);
}

static void test_initial_stats(void) {
    uint32_t err = 0;
    atlas_allocator *a = atlas_alloc_create(3, &err);
    CHECK(a != NULL && err == ATLAS_OK, "create3");
    atlas_alloc_stats st;
    CHECK(atlas_alloc_get_stats(a, &st) == ATLAS_OK, "stats_ok");
    CHECK(st.usable_pages == 3 && st.used_pages == 0 && st.free_pages == 3, "stats_initial_counts");
    CHECK(st.free_blocks == 2 && st.largest_free_block == 2, "stats_initial_blocks");
    CHECK(st.fragmentation > 0.33 && st.fragmentation < 0.34, "stats_initial_frag");
    CHECK(atlas_alloc_validate(a, &err) == 1 && err == ATLAS_OK, "validate_initial");
    atlas_alloc_destroy(a);
}

static void test_contiguous_basic(void) {
    uint32_t err = 0;
    atlas_allocator *a = atlas_alloc_create(16, &err);
    uint64_t id = 0, start = 0;
    CHECK(atlas_alloc_alloc_contiguous(a, 3, &id, &start, &err) == ATLAS_OK, "alloc3_ok");
    CHECK(id == 1 && start == 0, "alloc3_start");
    atlas_alloc_info info;
    CHECK(atlas_alloc_get_info(a, id, &info) == ATLAS_OK, "info_ok");
    CHECK(info.pages == 3 && info.block_pages == 4 && info.order == 2, "info_block");
    CHECK(info.kind == ATLAS_KIND_NORMAL && (info.flags & ATLAS_FLAG_CONTIGUOUS), "info_flags");
    atlas_alloc_stats st;
    atlas_alloc_get_stats(a, &st);
    CHECK(st.used_pages == 4 && st.free_pages == 12, "used_block_pages");
    CHECK(st.internal_waste == 1.0, "internal_waste");
    CHECK(st.active_allocations == 1, "active_count");
    CHECK(atlas_alloc_validate(a, &err) == 1, "validate_after_contig");
    atlas_alloc_destroy(a);
}

static void test_contiguous_alignment(void) {
    uint32_t err = 0;
    atlas_allocator *a = atlas_alloc_create(64, &err);
    uint64_t ids[6], starts[6];
    uint64_t sizes[6] = { 1, 2, 4, 8, 1, 3 };
    for (int i = 0; i < 6; i++) {
        CHECK(atlas_alloc_alloc_contiguous(a, sizes[i], &ids[i], &starts[i], &err) == ATLAS_OK, "seq_alloc");
        atlas_alloc_info info;
        atlas_alloc_get_info(a, ids[i], &info);
        CHECK((starts[i] % info.block_pages) == 0, "alignment");
        CHECK(starts[i] + info.block_pages <= 64, "within_bounds");
    }
    for (int i = 0; i < 6; i++) {
        for (int j = i + 1; j < 6; j++) {
            atlas_alloc_info ainfo, binfo;
            atlas_alloc_get_info(a, ids[i], &ainfo);
            atlas_alloc_get_info(a, ids[j], &binfo);
            int overlap = !(ainfo.start + ainfo.block_pages <= binfo.start || binfo.start + binfo.block_pages <= ainfo.start);
            CHECK(!overlap, "no_overlap");
        }
    }
    CHECK(atlas_alloc_validate(a, &err) == 1, "validate_multi");
    atlas_alloc_destroy(a);
}

static void test_find_free_run(void) {
    uint32_t err = 0;
    atlas_allocator *a = atlas_alloc_create(16, &err);
    uint64_t start = 999;
    CHECK(atlas_alloc_find_free_run(a, 5, &start, &err) == ATLAS_OK && start == 0, "find_run_empty");
    uint64_t id = 0, astart = 0;
    atlas_alloc_alloc_contiguous(a, 8, &id, &astart, &err);
    CHECK(atlas_alloc_find_free_run(a, 5, &start, &err) == ATLAS_OK && start == 8, "find_run_after8");
    CHECK(atlas_alloc_find_free_run(a, 9, &start, &err) == ATLAS_ERR_FULL, "find_run_too_big");
    atlas_alloc_destroy(a);
}

static void test_fragmentation(void) {
    uint32_t err = 0;
    atlas_allocator *a = atlas_alloc_create(16, &err);
    uint64_t ids[8];
    for (int i = 0; i < 8; i++) {
        uint64_t start = 0;
        CHECK(atlas_alloc_alloc_contiguous(a, 2, &ids[i], &start, &err) == ATLAS_OK, "frag_alloc");
    }
    for (int i = 0; i < 8; i += 2) {
        CHECK(atlas_alloc_release(a, ids[i], &err) == ATLAS_OK, "frag_free");
    }
    atlas_alloc_stats st;
    atlas_alloc_get_stats(a, &st);
    CHECK(st.free_pages == 8, "frag_free_pages");
    CHECK(st.free_blocks == 4, "frag_free_blocks");
    CHECK(st.largest_free_block == 2, "frag_largest");
    CHECK(st.fragmentation > 0.74 && st.fragmentation < 0.76, "frag_ratio");
    CHECK(atlas_alloc_validate(a, &err) == 1, "validate_frag");
    atlas_alloc_destroy(a);
}

static void test_scattered(void) {
    uint32_t err = 0;
    atlas_allocator *a = atlas_alloc_create(16, &err);
    uint64_t ids[3];
    for (int i = 0; i < 3; i++) {
        uint64_t st = 0;
        atlas_alloc_alloc_contiguous(a, 2, &ids[i], &st, &err);
    }
    atlas_alloc_release(a, ids[1], &err);
    uint64_t id = 0, pages[4];
    uint32_t count = 0;
    CHECK(atlas_alloc_alloc_scattered(a, 3, pages, 4, &count, &id, &err) == ATLAS_OK, "scatter_ok");
    CHECK(count == 3 && pages[0] == 2 && pages[1] == 3 && pages[2] == 6, "scatter_pages");
    atlas_alloc_info info;
    CHECK(atlas_alloc_get_info(a, id, &info) == ATLAS_OK && (info.flags & ATLAS_FLAG_SCATTERED), "scatter_info");
    CHECK(atlas_alloc_validate(a, &err) == 1, "validate_scatter");
    CHECK(atlas_alloc_release(a, id, &err) == ATLAS_OK, "scatter_release");
    CHECK(atlas_alloc_validate(a, &err) == 1, "validate_after_scatter_release");
    atlas_alloc_destroy(a);
}

static void test_full_and_errors(void) {
    uint32_t err = 0;
    atlas_allocator *a = atlas_alloc_create(8, &err);
    uint64_t ids[2], starts[2];
    CHECK(atlas_alloc_alloc_contiguous(a, 4, &ids[0], &starts[0], &err) == ATLAS_OK, "full_a");
    CHECK(atlas_alloc_alloc_contiguous(a, 4, &ids[1], &starts[1], &err) == ATLAS_OK, "full_b");
    uint64_t id = 0, start = 0;
    err = 0;
    CHECK(atlas_alloc_alloc_contiguous(a, 1, &id, &start, &err) == ATLAS_ERR_FULL && err == ATLAS_ERR_FULL, "full_reject");
    uint64_t pages[2];
    uint32_t count = 0;
    err = 0;
    CHECK(atlas_alloc_alloc_scattered(a, 1, pages, 2, &count, &id, &err) == ATLAS_ERR_FULL, "full_scatter");
    err = 0;
    CHECK(atlas_alloc_release(a, ids[0], &err) == ATLAS_OK, "free_a");
    err = 0;
    CHECK(atlas_alloc_alloc_contiguous(a, 9, &id, &start, &err) == ATLAS_ERR_TOO_LARGE, "too_many_pages");
    err = 0;
    CHECK(atlas_alloc_alloc_contiguous(a, ATLAS_ALLOC_MAX_PAGES + 1, &id, &start, &err) == ATLAS_ERR_INVALID, "over_limit");
    atlas_alloc_destroy(a);
}

static void test_double_free(void) {
    uint32_t err = 0;
    atlas_allocator *a = atlas_alloc_create(16, &err);
    uint64_t id = 0, start = 0;
    atlas_alloc_alloc_contiguous(a, 2, &id, &start, &err);
    CHECK(atlas_alloc_release(a, id, &err) == ATLAS_OK, "df_first");
    err = 0;
    CHECK(atlas_alloc_release(a, id, &err) == ATLAS_ERR_DOUBLE_FREE && err == ATLAS_ERR_DOUBLE_FREE, "df_second");
    err = 0;
    CHECK(atlas_alloc_release(a, 999, &err) == ATLAS_ERR_NOT_FOUND, "not_found");
    err = 0;
    CHECK(atlas_alloc_release(a, 0, &err) == ATLAS_ERR_INVALID, "id_zero");
    atlas_alloc_destroy(a);
}

static void test_null_and_bounds(void) {
    uint32_t err = 0;
    uint64_t id = 0, start = 0, pages[1];
    uint32_t count = 0;
    CHECK(atlas_alloc_alloc_contiguous(NULL, 1, &id, &start, &err) == ATLAS_ERR_NULL, "null_allocator");
    atlas_allocator *a = atlas_alloc_create(8, &err);
    CHECK(atlas_alloc_alloc_contiguous(a, 1, NULL, &start, &err) == ATLAS_ERR_NULL, "null_out_id");
    CHECK(atlas_alloc_alloc_scattered(a, 2, pages, 1, &count, &id, &err) == ATLAS_ERR_BOUNDS, "buffer_cap_bounds");
    CHECK(atlas_alloc_alloc_scattered(a, 0, pages, 1, &count, &id, &err) == ATLAS_ERR_INVALID, "zero_pages");
    CHECK(atlas_alloc_get_stats(a, NULL) == ATLAS_ERR_NULL, "stats_null");
    CHECK(atlas_alloc_get_stats(NULL, NULL) == ATLAS_ERR_NULL, "stats_null2");
    CHECK(atlas_alloc_validate(NULL, &err) == 0 && err == ATLAS_ERR_NULL, "validate_null");
    atlas_alloc_destroy(a);
}

static void test_reserve_commit(void) {
    uint32_t err = 0;
    atlas_allocator *a = atlas_alloc_create(16, &err);
    uint64_t id = 0, start = 0;
    CHECK(atlas_alloc_reserve_contiguous(a, 2, &id, &start, &err) == ATLAS_OK, "reserve_ok");
    atlas_alloc_info info;
    atlas_alloc_get_info(a, id, &info);
    CHECK(info.kind == ATLAS_KIND_RESERVED, "reserve_kind");
    atlas_alloc_stats st;
    atlas_alloc_get_stats(a, &st);
    CHECK(st.active_reservations == 1 && st.active_allocations == 1, "reserve_stats");
    CHECK(atlas_alloc_commit_reserved(a, id, &err) == ATLAS_OK, "commit_ok");
    atlas_alloc_get_stats(a, &st);
    CHECK(st.active_reservations == 0, "commit_stats");
    CHECK(atlas_alloc_commit_reserved(a, id, &err) == ATLAS_ERR_NOT_RESERVED, "commit_twice");
    CHECK(atlas_alloc_release(a, id, &err) == ATLAS_OK, "reserve_release");
    CHECK(atlas_alloc_get_stats(a, &st) == ATLAS_OK && st.used_pages == 0, "reserve_release_stats");
    atlas_alloc_destroy(a);
}

static void test_transactions(void) {
    uint32_t err = 0;
    atlas_allocator *a = atlas_alloc_create(32, &err);
    uint64_t txn = 0;
    CHECK(atlas_alloc_txn_begin(a, &txn, &err) == ATLAS_OK, "txn_begin");
    uint64_t txn2 = 0;
    CHECK(atlas_alloc_txn_begin(a, &txn2, &err) == ATLAS_ERR_TXN_ACTIVE, "txn_nested_reject");
    uint64_t id1 = 0, id2 = 0, s1 = 0, s2 = 0;
    atlas_alloc_alloc_contiguous(a, 2, &id1, &s1, &err);
    atlas_alloc_alloc_contiguous(a, 4, &id2, &s2, &err);
    atlas_alloc_info info;
    atlas_alloc_get_info(a, id1, &info);
    CHECK((info.flags & ATLAS_FLAG_TXN) != 0 && info.txn_id == (uint32_t)txn, "txn_tag");
    CHECK(atlas_alloc_txn_rollback(a, txn, &err) == ATLAS_OK, "txn_rollback");
    atlas_alloc_stats st;
    atlas_alloc_get_stats(a, &st);
    CHECK(st.used_pages == 0 && st.active_allocations == 0, "txn_rollback_clean");
    CHECK(st.txns_started == 1 && st.txns_rolled_back == 1, "txn_counters");
    CHECK(atlas_alloc_validate(a, &err) == 1, "validate_after_rollback");
    CHECK(atlas_alloc_txn_begin(a, &txn, &err) == ATLAS_OK, "txn_begin2");
    atlas_alloc_alloc_contiguous(a, 2, &id1, &s1, &err);
    CHECK(atlas_alloc_txn_commit(a, txn + 99, &err) == ATLAS_ERR_NO_TXN, "txn_wrong_id");
    CHECK(atlas_alloc_txn_commit(a, txn, &err) == ATLAS_OK, "txn_commit");
    atlas_alloc_get_info(a, id1, &info);
    CHECK((info.flags & ATLAS_FLAG_TXN) == 0, "txn_commit_clears_flag");
    atlas_alloc_get_stats(a, &st);
    CHECK(st.used_pages == 2, "txn_commit_keeps");
    atlas_alloc_destroy(a);
}

static void test_validate_mixed(void) {
    uint32_t err = 0;
    atlas_allocator *a = atlas_alloc_create(128, &err);
    uint64_t ids[20];
    for (int i = 0; i < 20; i++) {
        uint64_t start = 0;
        uint64_t sz = (uint64_t)((i % 5) + 1);
        CHECK(atlas_alloc_alloc_contiguous(a, sz, &ids[i], &start, &err) == ATLAS_OK, "mixed_alloc");
    }
    for (int i = 0; i < 20; i += 3) atlas_alloc_release(a, ids[i], &err);
    uint64_t sp[5];
    uint32_t cnt = 0;
    uint64_t sid = 0;
    CHECK(atlas_alloc_alloc_scattered(a, 5, sp, 5, &cnt, &sid, &err) == ATLAS_OK, "mixed_scatter");
    uint64_t rid = 0, rstart = 0;
    CHECK(atlas_alloc_reserve_contiguous(a, 6, &rid, &rstart, &err) == ATLAS_OK, "mixed_reserve");
    CHECK(atlas_alloc_validate(a, &err) == 1 && err == ATLAS_OK, "mixed_validate");
    atlas_alloc_destroy(a);
}

static uint64_t next_rand(uint64_t *s) {
    uint64_t x = *s;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *s = x;
    return x;
}

static void test_random_stress(void) {
    uint32_t err = 0;
    atlas_allocator *a = atlas_alloc_create(512, &err);
    uint64_t seed = 0x123456789abcdefULL;
    uint64_t active[256];
    int nactive = 0;
    int released = 0;
    for (int step = 0; step < 2000; step++) {
        uint64_t r = next_rand(&seed);
        int action = (int)(r % 10);
        if (action < 6 || nactive == 0) {
            uint64_t sz = 1 + (next_rand(&seed) % 12);
            uint64_t id = 0, start = 0;
            int rc = atlas_alloc_alloc_contiguous(a, sz, &id, &start, &err);
            if (rc == ATLAS_OK && nactive < 256) {
                active[nactive++] = id;
                released = 0;
            } else if (rc == ATLAS_ERR_FULL && released < 20) {
                released++;
            }
        } else {
            int pos = (int)(next_rand(&seed) % (uint64_t)nactive);
            uint64_t id = active[pos];
            active[pos] = active[--nactive];
            if (atlas_alloc_release(a, id, &err) != ATLAS_OK) {
                failures++;
            }
            if (atlas_alloc_release(a, id, &err) != ATLAS_ERR_DOUBLE_FREE) {
                failures++;
            }
        }
        if ((step % 7) == 0) {
            if (atlas_alloc_validate(a, &err) != 1) {
                printf("FAIL random_validate step=%d\n", step);
                failures++;
            }
        }
    }
    for (int i = 0; i < nactive; i++) atlas_alloc_release(a, active[i], &err);
    atlas_alloc_stats st;
    atlas_alloc_get_stats(a, &st);
    CHECK(st.used_pages == 0 && st.active_allocations == 0, "stress_drained");
    CHECK(atlas_alloc_validate(a, &err) == 1, "stress_final_validate");
    atlas_alloc_destroy(a);
}

static void test_scattered_double_free(void) {
    uint32_t err = 0;
    atlas_allocator *a = atlas_alloc_create(16, &err);
    uint64_t pages[2], id = 0;
    uint32_t count = 0;
    CHECK(atlas_alloc_alloc_scattered(a, 2, pages, 2, &count, &id, &err) == ATLAS_OK, "scatter2");
    CHECK(atlas_alloc_release(a, id, &err) == ATLAS_OK, "scatter2_release");
    CHECK(atlas_alloc_release(a, id, &err) == ATLAS_ERR_DOUBLE_FREE, "scatter2_double");
    atlas_alloc_destroy(a);
}

static void test_reuse_after_free(void) {
    uint32_t err = 0;
    atlas_allocator *a = atlas_alloc_create(16, &err);
    uint64_t id1 = 0, s1 = 0;
    atlas_alloc_alloc_contiguous(a, 8, &id1, &s1, &err);
    atlas_alloc_release(a, id1, &err);
    uint64_t id2 = 0, s2 = 0;
    CHECK(atlas_alloc_alloc_contiguous(a, 8, &id2, &s2, &err) == ATLAS_OK && s2 == 0, "reuse_space");
    CHECK(id2 == id1 + 1, "monotonic_id");
    atlas_alloc_stats st;
    atlas_alloc_get_stats(a, &st);
    CHECK(st.free_blocks == 1 && st.largest_free_block == 8, "reuse_coalesced");
    atlas_alloc_destroy(a);
}

int main(void) {
    test_abi_version();
    test_create_invalid();
    test_initial_stats();
    test_contiguous_basic();
    test_contiguous_alignment();
    test_find_free_run();
    test_fragmentation();
    test_scattered();
    test_full_and_errors();
    test_double_free();
    test_null_and_bounds();
    test_reserve_commit();
    test_transactions();
    test_validate_mixed();
    test_random_stress();
    test_scattered_double_free();
    test_reuse_after_free();
    printf("atlas_alloc_tests: %d passed, %d failed\n", passes, failures);
    return failures == 0 ? 0 : 1;
}
