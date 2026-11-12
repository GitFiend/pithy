#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

_Static_assert(sizeof(size_t) == 8, "pithy needs a 64-bit target");

// A trap ends the program at once, without running exit handlers.
static _Noreturn void pithy_trap(const char *what, int line) {
    fflush(stdout);
    fprintf(stderr, "trap: %s at %s:%d\n", what, PITHY_FILE, line);
    fflush(stderr);
    _Exit(101);
}

static _Noreturn void pithy_out_of_memory(void) {
    fflush(stdout);
    fprintf(stderr, "trap: out of memory\n");
    fflush(stderr);
    _Exit(101);
}

// Allocates or grows a buffer of a header followed by `cap` elements.
static void *pithy_alloc(void *old, size_t header, size_t cap, size_t elem) {
    size_t bytes;
    if (__builtin_mul_overflow(cap, elem, &bytes) || __builtin_add_overflow(bytes, header, &bytes)) {
        pithy_out_of_memory();
    }
    void *p = realloc(old, bytes);
    if (!p) pithy_out_of_memory();
    return p;
}

static inline size_t pithy_double(size_t cap) {
    size_t doubled;
    if (__builtin_mul_overflow(cap, (size_t)2, &doubled)) pithy_out_of_memory();
    return doubled;
}

static inline size_t pithy_idx(uint64_t i, uint64_t len, int line) {
    if (i >= len) pithy_trap("index out of bounds", line);
    return (size_t)i;
}
