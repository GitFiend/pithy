// The C side of extern_callback.pithy: a handler kept in a struct and
// called later, and functions that call what they are given at once.
#include <stdint.h>

typedef struct { void (*f)(void *, int32_t); void *user; } Handler;
static Handler saved;

void handler_set(Handler h) { saved = h; }
void handler_fire(int32_t n) { saved.f(saved.user, n); }
int32_t handler_is(void (*f)(void *, int32_t)) { return saved.f == f; }

// `f` writes its second result through the pointer.
int64_t apply(int64_t (*f)(int64_t, int64_t *), int64_t x) {
    int64_t out = 0;
    int64_t r = f(x, &out);
    return r * 1000 + out;
}

typedef struct { double x, y; } Point;
Point map_point(Point (*f)(Point), Point p) { return f(p); }

void call_with(void (*f)(void *), void *user) { f(user); }
void touch(int64_t *n, void (*f)(void *), void *user) { (void)n; f(user); }
