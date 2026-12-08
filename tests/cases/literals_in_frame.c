// The C side of literals_in_frame.pithy.
#include <stdint.h>
#include <stddef.h>
#include <string.h>

typedef struct { const char *name; uint64_t size; } Entry;
typedef struct { size_t count; Entry *entries; } Desc;

int64_t total(Desc *d) {
    int64_t t = 0;
    for (size_t i = 0; i < d->count; i++) t += (int64_t)d->entries[i].size;
    return t;
}

int64_t sum(int32_t *xs, size_t n) {
    int64_t t = 0;
    for (size_t i = 0; i < n; i++) t += xs[i];
    return t;
}

// The first byte of each name.
int64_t first_bytes(Desc *d) {
    int64_t t = 0;
    for (size_t i = 0; i < d->count; i++) t += (unsigned char)d->entries[i].name[0];
    return t;
}
