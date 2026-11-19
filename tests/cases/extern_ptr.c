// The C side of extern_ptr.pithy: an opaque counter, and pointers that C
// hands out.
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

typedef struct Counter { int64_t total; } Counter;
typedef struct { Counter *counter; int32_t weight; } Weighted;

static int64_t freed;

Counter *counter_new(int64_t start) {
    Counter *c = malloc(sizeof *c);
    c->total = start;
    return c;
}

void counter_add(Counter *c, int64_t n) { c->total += n; }
int64_t counter_get(const Counter *c) { return c->total; }
void counter_free(Counter *c) { free(c); freed++; }
int64_t counters_freed(void) { return freed; }

// Gives a counter through an out-parameter.
int32_t counter_open(Counter **out, int64_t start) {
    *out = counter_new(start);
    return 0;
}

int64_t weighted_total(Weighted w) { return w.counter->total * w.weight; }

static int32_t primes[] = { 2, 3, 5, 7, 11 };
int32_t *prime_table(void) { return primes; }

const char *greeting(void) { return "hello from C"; }
const char *bad_text(void) { return "\xff\xfe"; }

int64_t sum_bytes(const uint8_t *p, uint64_t n) {
    int64_t s = 0;
    for (uint64_t i = 0; i < n; i++) s += p[i];
    return s;
}

void fill_bytes(uint8_t *p, uint64_t n) { memset(p, 1, n); }
