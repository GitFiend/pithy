// The C side of extern_lend.pithy.
#include <stdbool.h>
#include <stdint.h>
#include <string.h>

typedef struct { int32_t x, y; } Point;

int64_t sum_i32(const int32_t *p, uint64_t n) {
    if (!p) return -1;   // An empty Vec still lends a real pointer.
    int64_t s = 0;
    for (uint64_t i = 0; i < n; i++) s += p[i];
    return s;
}

double sum_f64(const double *p, uint64_t n) {
    double s = 0;
    for (uint64_t i = 0; i < n; i++) s += p[i];
    return s;
}

int32_t point_sum(const Point *p) { return p->x + p->y; }

void point_swap(Point *p) {
    int32_t t = p->x;
    p->x = p->y;
    p->y = t;
}

void fill(uint8_t *p, uint64_t n, uint8_t start) {
    for (uint64_t i = 0; i < n; i++) p[i] = (uint8_t)(start + i);
}

void scale_points(Point *p, uint64_t n, int32_t k) {
    for (uint64_t i = 0; i < n; i++) {
        p[i].x *= k;
        p[i].y *= k;
    }
}

// Any data, as bytes: `void *` in C.
uint32_t checksum(const void *data, uint64_t size) {
    const uint8_t *b = data;
    uint32_t s = 0;
    for (uint64_t i = 0; i < size; i++) s = s * 31 + b[i];
    return s;
}

int64_t count_byte(const uint8_t *p, uint64_t n, uint8_t c) {
    int64_t k = 0;
    for (uint64_t i = 0; i < n; i++) k += p[i] == c;
    return k;
}

// Whether the text is terminated where its length says.
bool ends_at(const char *s, uint64_t len) { return strlen(s) == len; }
