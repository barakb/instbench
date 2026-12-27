/*
 * instbench's allocation counter, preloaded into the benchmark with
 * LD_PRELOAD (glibc only).
 *
 * It wraps glibc's malloc family and counts each allocation and the bytes it
 * asked for into a page of shared memory that instbench created: the
 * environment variable INSTBENCH_ALLOC names its file descriptor. Children
 * the benchmark forks share the page; children it execs map it again, so the
 * whole process tree adds up. instbench reads the page while the benchmark
 * runs (to count a region) and after it exits.
 *
 * Counting is relaxed atomic adds into per-thread stripes, one cache line
 * each, so threads don't contend on one line. The real work is glibc's own
 * allocator, reached through its __libc_* entry points, which needs no
 * dlsym and so can't recurse into this file.
 *
 * Without INSTBENCH_ALLOC (or before this library's constructor ran) the
 * wrappers only forward. The layout below must match src/memory.rs.
 */

#define _GNU_SOURCE
#include <errno.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <sys/mman.h>
#include <unistd.h>

#define INSTBENCH_MAGIC 0x31434f4c4c41424bULL /* "KBALLOC1", little-endian */
#define STRIPES 64

struct stripe {
    uint64_t allocs;
    uint64_t alloc_bytes;
    uint64_t frees;
    uint64_t pad[5];
} __attribute__((aligned(64)));

struct page {
    uint64_t magic;
    uint64_t next_stripe;
    uint64_t attached; /* processes that mapped the page: 0 means the shim never loaded */
    uint64_t pad[5];
    struct stripe stripes[STRIPES];
};

extern void *__libc_malloc(size_t);
extern void *__libc_calloc(size_t, size_t);
extern void *__libc_realloc(void *, size_t);
extern void __libc_free(void *);
extern void *__libc_memalign(size_t, size_t);
extern void *__libc_valloc(size_t);
extern void *__libc_pvalloc(size_t);

static struct page *shared;
static __thread struct stripe *mine __attribute__((tls_model("initial-exec")));

__attribute__((constructor)) static void instbench_alloc_init(void)
{
    const char *fd_text = getenv("INSTBENCH_ALLOC");
    if (!fd_text)
        return;
    char *end;
    long fd = strtol(fd_text, &end, 10);
    if (*end || fd < 0)
        return;
    void *p = mmap(NULL, sizeof(struct page), PROT_READ | PROT_WRITE, MAP_SHARED, (int)fd, 0);
    if (p == MAP_FAILED)
        return;
    if (((struct page *)p)->magic != INSTBENCH_MAGIC) {
        munmap(p, sizeof(struct page));
        return;
    }
    shared = p;
    __atomic_fetch_add(&shared->attached, 1, __ATOMIC_RELAXED);
}

static struct stripe *stripe(void)
{
    struct page *page = shared;
    if (!page)
        return NULL;
    if (!mine) {
        uint64_t i = __atomic_fetch_add(&page->next_stripe, 1, __ATOMIC_RELAXED);
        mine = &page->stripes[i % STRIPES];
    }
    return mine;
}

static void counted(void *p, size_t size)
{
    struct stripe *s;
    if (p && (s = stripe())) {
        __atomic_fetch_add(&s->allocs, 1, __ATOMIC_RELAXED);
        __atomic_fetch_add(&s->alloc_bytes, size, __ATOMIC_RELAXED);
    }
}

static void freed(void *p)
{
    struct stripe *s;
    if (p && (s = stripe()))
        __atomic_fetch_add(&s->frees, 1, __ATOMIC_RELAXED);
}

void *malloc(size_t size)
{
    void *p = __libc_malloc(size);
    counted(p, size);
    return p;
}

void *calloc(size_t n, size_t size)
{
    void *p = __libc_calloc(n, size);
    counted(p, n * size); /* glibc fails the call when n * size overflows */
    return p;
}

/* realloc counts as an allocation of the new size: the bytes the allocator
 * handed out, as a growing buffer costs. Freeing the old block is a free. */
void *realloc(void *old, size_t size)
{
    void *p = __libc_realloc(old, size);
    if (old && size == 0) {
        freed(old);
        return p;
    }
    if (p) {
        if (old)
            freed(old);
        counted(p, size);
    }
    return p;
}

void *reallocarray(void *old, size_t n, size_t size)
{
    size_t total;
    if (__builtin_mul_overflow(n, size, &total)) {
        errno = ENOMEM;
        return NULL;
    }
    return realloc(old, total);
}

void free(void *p)
{
    freed(p);
    __libc_free(p);
}

void *memalign(size_t align, size_t size)
{
    void *p = __libc_memalign(align, size);
    counted(p, size);
    return p;
}

void *aligned_alloc(size_t align, size_t size)
{
    return memalign(align, size);
}

int posix_memalign(void **out, size_t align, size_t size)
{
    if (align < sizeof(void *) || (align & (align - 1)))
        return EINVAL;
    void *p = __libc_memalign(align, size);
    if (!p)
        return ENOMEM;
    counted(p, size);
    *out = p;
    return 0;
}

void *valloc(size_t size)
{
    void *p = __libc_valloc(size);
    counted(p, size);
    return p;
}

void *pvalloc(size_t size)
{
    void *p = __libc_pvalloc(size);
    counted(p, size);
    return p;
}
