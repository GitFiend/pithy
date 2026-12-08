// Two opaque C objects, each with a `get` and a `release` of its own.
#include <stdint.h>
#include <stdlib.h>

typedef struct Counter { int64_t total; } Counter;
typedef struct Gauge { int64_t level; } Gauge;

Counter *counter_new(int64_t start) {
    Counter *c = malloc(sizeof *c);
    c->total = start;
    return c;
}
void counter_bump(Counter *c, int64_t n) { c->total += n; }
int64_t counter_get(const Counter *c) { return c->total; }
void counter_release(Counter *c) { free(c); }

Gauge *gauge_new(int64_t level) {
    Gauge *g = malloc(sizeof *g);
    g->level = level;
    return g;
}
int64_t gauge_get(const Gauge *g) { return g->level; }
void gauge_release(Gauge *g) { free(g); }
