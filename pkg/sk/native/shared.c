// The numbers threads of a process share. Blood has no variables that belong to the process.
#include <stdatomic.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#if defined(__APPLE__)
#include <malloc/malloc.h>
#elif defined(__GLIBC__)
#include <malloc.h>
#endif

static _Atomic uint64_t numbers[8];
static _Atomic int taken[4];

// Sets a number that is still 0; returns what it is then.
uint64_t nk_shared(int32_t slot, uint64_t value) {
    uint64_t none = 0;
    if (value && atomic_compare_exchange_strong(&numbers[slot & 7], &none, value)) return value;
    return atomic_load(&numbers[slot & 7]);
}
// 1 for the first who asks, 0 for all others.
int32_t nk_claim(int32_t slot) { return !atomic_exchange(&taken[slot & 3], 1); }
// 1, 2, 3 and so on, never 0.
uint32_t nk_count_on(void) {
    static _Atomic uint32_t last;
    uint32_t n = atomic_fetch_add(&last, 1) + 1;
    return n ? n : atomic_fetch_add(&last, 1) + 1;
}

#ifdef __GLIBC__
// glibc has a heap for every thread, up to eight per core, and what one has free no other can use: with a thread per
// connection that was most of the server's memory. With 16 shots take as long as without a limit; with 8 pages of
// photos were slower.
__attribute__((constructor)) static void few_heaps(void) {
    const char* asked = getenv("GLIBC_TUNABLES");
    if (!getenv("MALLOC_ARENA_MAX") && !(asked && strstr(asked, "arena_max"))) mallopt(M_ARENA_MAX, 16);
}
#endif
// Large blocks that were freed stay with the process until it is asked for them.
void nk_give_back(void) {
#if defined(__APPLE__)
    malloc_zone_pressure_relief(0, 0);
#elif defined(__GLIBC__)
    malloc_trim(0);
#endif
}
