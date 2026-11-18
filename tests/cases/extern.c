// The C side of extern.pithy. Each struct matches one declared there.
#include <stdalign.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

typedef struct { float x, y; } Vec2;
typedef struct { Vec2 min, max; } Rect;
typedef struct { uint8_t tag[4]; int32_t n; } Tagged;

typedef struct __attribute__((packed)) {
    uint8_t kind;
    uint32_t size;
    uint16_t flags;
    uint8_t magic[3];
} Header;

typedef struct {
    float v[4] __attribute__((aligned(16)));
} __attribute__((aligned(64))) Block;

int64_t ext_add(int64_t a, int64_t b) { return a + b; }

double ext_scale(double x, float k, bool negate) { return negate ? -x * k : x * k; }

Vec2 ext_center(Rect r) {
    return (Vec2){ (r.min.x + r.max.x) / 2, (r.min.y + r.max.y) / 2 };
}

void ext_grow(Rect *r, float by) {
    r->min.x -= by;
    r->min.y -= by;
    r->max.x += by;
    r->max.y += by;
}

int32_t ext_tag_sum(Tagged t) { return t.tag[0] + t.tag[1] + t.tag[2] + t.tag[3] + t.n; }

void ext_noop(void) {}

// The layout of the packed header, as C sees it.
int64_t ext_header_size(void) { return sizeof(Header); }
int64_t ext_header_flags_at(void) { return offsetof(Header, flags); }

uint32_t ext_header_check(Header h) {
    return h.kind == 7 && h.flags == 0xBEEF && h.magic[2] == 'Z' ? h.size : 0;
}

// Whether a block the Pithy side passes is where its alignment says.
bool ext_aligned(Block *b) { return (uintptr_t)b % 64 == 0 && (uintptr_t)b->v % 16 == 0; }
int64_t ext_block_align(void) { return alignof(Block); }
