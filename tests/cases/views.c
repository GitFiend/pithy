// The C side of views.pithy.
#include <stdint.h>
#include <stdlib.h>

int64_t sum_c(int64_t *p, size_t n) {
    int64_t t = 0;
    for (size_t i = 0; i < n; i++) t += p[i];
    return t;
}

// 0, 1, 2, ... in memory C owns.
int64_t *counting(size_t n) {
    int64_t *p = malloc(n * sizeof *p);
    for (size_t i = 0; i < n; i++) p[i] = (int64_t)i;
    return p;
}

void release(int64_t *p) {
    free(p);
}
