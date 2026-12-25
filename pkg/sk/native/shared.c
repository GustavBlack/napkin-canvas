// The numbers threads of a process share. Blood has no variables that belong to the process.
#include <stdatomic.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#if defined(__APPLE__)
#include <crt_externs.h>
#include <mach-o/dyld.h>
#include <mach/vm_statistics.h>
#include <malloc/malloc.h>
#include <sys/mman.h>
#include <unistd.h>
#elif defined(__GLIBC__)
#include <malloc.h>
#endif

static _Atomic uint64_t numbers[8];
static _Atomic int taken[4];

// glibc and Blood's runtime keep blocks of up to 32 MB in the heap of the thread that freed them, so every thread that ever
// drew held on to a canvas. From here on blocks of 4 MB and more go back at once: with twenty slides, eight at a time, 139 MB
// at most and 101 at rest became 117 and 65. With 1 MB instead of 4 they take a quarter longer.
void nk_large_blocks_go_back(void) {
#if defined(__GLIBC__)
    const char* asked = getenv("GLIBC_TUNABLES");
    if (getenv("MALLOC_MMAP_THRESHOLD_") || getenv("MALLOC_TRIM_THRESHOLD_") || (asked && strstr(asked, "_threshold"))) return;
    mallopt(M_MMAP_THRESHOLD, 4 << 20);
    mallopt(M_TRIM_THRESHOLD, 4 << 20);
#endif
}

// macOS's malloc keeps what was freed: a server that had taken 1,200 screenshots of heavy pages held 450 MB, of which it used 60.
// Told to spare memory it holds 72 at most, and shots take as long. It reads that once, before `main`, so the program starts
// itself again in the same process. Whoever sets the variable decides, 0 turns it off. Call it before threads and files.
void nk_start_sparing(void) {
#if defined(__APPLE__)
    const char* name = "MallocSpaceEfficient";
    char path[4096];
    uint32_t room = sizeof path;
    if (getenv(name)) {
        // Not for the programs this one starts
        unsetenv(name);
        return;
    }
    if (_NSGetExecutablePath(path, &room) != 0 || setenv(name, "1", 1) != 0) return;
    execv(path, *_NSGetArgv());
    unsetenv(name);
#endif
}

// macOS keeps every size of large block that was ever freed, with its pages, and malloc_zone_pressure_relief leaves them there:
// twenty slides in eight sizes, eight at a time, held 538 MB. A block about to be freed gets fresh pages, which take no memory
// until they are written. The block stays malloc's. Small ones are not worth the call.
void nk_empty_pages(void* block, size_t bytes) {
#if defined(__APPLE__)
    if (bytes < 1 << 20) return;
    uintptr_t page = (uintptr_t)getpagesize(), from = ((uintptr_t)block + page - 1) / page * page, to = ((uintptr_t)block + bytes) / page * page;
    if (to > from) mmap((void*)from, to - from, PROT_READ | PROT_WRITE, MAP_FIXED | MAP_ANON | MAP_PRIVATE, VM_MAKE_TAG(VM_MEMORY_MALLOC_LARGE), 0);
#else
    (void)block, (void)bytes;
#endif
}

void nk_empty_words(uint32_t* block, size_t words) { nk_empty_pages(block, words * 4); }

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
