#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

_Static_assert(sizeof(size_t) == 8, "pithy needs a 64-bit target");

static _Noreturn void pithy_trap(const char *what, int line) {
    fflush(stdout);
    fprintf(stderr, "trap: %s at %s:%d\n", what, PITHY_FILE, line);
    exit(101);
}

static inline size_t pithy_idx(uint64_t i, uint64_t len, int line) {
    if (i >= len) pithy_trap("index out of bounds", line);
    return (size_t)i;
}
