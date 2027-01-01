// Counts the heap allocations a program makes, for bench/run.py. Loaded
// into the program before it starts (DYLD_INSERT_LIBRARIES on macOS,
// LD_PRELOAD on Linux), it counts each call to malloc, calloc, realloc,
// posix_memalign and aligned_alloc, and writes the total to the file that
// BENCH_ALLOCS names when the program exits. The same count works for
// Pithy's runtime and Rust's allocator, which both go through these.

#include <stdio.h>
#include <stdlib.h>

static unsigned long long allocations;

// Atomic, since a program's threads allocate at the same time.
#define COUNT() __atomic_fetch_add(&allocations, 1, __ATOMIC_RELAXED)

#if defined(__APPLE__)

static void *count_malloc(size_t n) { COUNT(); return malloc(n); }
static void *count_calloc(size_t k, size_t n) { COUNT(); return calloc(k, n); }
static void *count_realloc(void *p, size_t n) { COUNT(); return realloc(p, n); }
static int count_posix_memalign(void **p, size_t a, size_t n) {
  COUNT();
  return posix_memalign(p, a, n);
}
static void *count_aligned_alloc(size_t a, size_t n) {
  COUNT();
  return aligned_alloc(a, n);
}

__attribute__((used, section("__DATA,__interpose"))) static struct {
  const void *replacement, *replacee;
} interposers[] = {
  {(const void *)count_malloc, (const void *)malloc},
  {(const void *)count_calloc, (const void *)calloc},
  {(const void *)count_realloc, (const void *)realloc},
  {(const void *)count_posix_memalign, (const void *)posix_memalign},
  {(const void *)count_aligned_alloc, (const void *)aligned_alloc},
};

#else // glibc

extern void *__libc_malloc(size_t);
extern void *__libc_calloc(size_t, size_t);
extern void *__libc_realloc(void *, size_t);
extern void *__libc_memalign(size_t, size_t);

void *malloc(size_t n) { COUNT(); return __libc_malloc(n); }
void *calloc(size_t k, size_t n) { COUNT(); return __libc_calloc(k, n); }
void *realloc(void *p, size_t n) { COUNT(); return __libc_realloc(p, n); }
int posix_memalign(void **p, size_t a, size_t n) {
  COUNT();
  *p = __libc_memalign(a, n);
  return *p ? 0 : 12; // ENOMEM
}
void *aligned_alloc(size_t a, size_t n) { COUNT(); return __libc_memalign(a, n); }

#endif

__attribute__((destructor)) static void report(void) {
  unsigned long long total = __atomic_load_n(&allocations, __ATOMIC_RELAXED);
  const char *path = getenv("BENCH_ALLOCS");
  if (!path) return;
  FILE *f = fopen(path, "w");
  if (!f) return;
  fprintf(f, "%llu\n", total);
  fclose(f);
}
