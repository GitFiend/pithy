// The layouts C gives the structs that layout.pithy declares, in the order
// it asks for them.
#include <stdalign.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

typedef struct {
    float pos[2];
    float uv[2];
    float normal[2];
    float brightness;
} Vertex;

typedef struct {
    uint8_t a;
    double b;
    uint16_t c;
} Padded;

typedef struct {
    bool on;
    void *p;
    int32_t n;
} Mixed;

typedef struct __attribute__((packed)) {
    uint8_t kind;
    uint32_t size;
    uint16_t flags;
} Header;

typedef struct {
    uint8_t tag;
    float v[4] __attribute__((aligned(16)));
} __attribute__((aligned(64))) Block;

typedef struct { float x, y; } Vec2;
typedef struct { Vec2 min, max; } Rect;
typedef struct { uint8_t id; Rect bounds; } Shape;

typedef struct { uint8_t item; } BoxU8;

static const int64_t layouts[] = {
    sizeof(Vertex), alignof(Vertex), offsetof(Vertex, uv), offsetof(Vertex, brightness),
    sizeof(Padded), alignof(Padded), offsetof(Padded, b), offsetof(Padded, c),
    sizeof(Mixed), alignof(Mixed), offsetof(Mixed, p), offsetof(Mixed, n),
    sizeof(Header), alignof(Header), offsetof(Header, size), offsetof(Header, flags),
    sizeof(Block), alignof(Block), offsetof(Block, v),
    sizeof(Shape), offsetof(Shape, bounds), offsetof(Shape, bounds.max.y),
    sizeof(BoxU8), sizeof(float[3][2]), alignof(double[2]), sizeof(void *), sizeof(bool),
};

int64_t layout_count(void) { return sizeof layouts / sizeof layouts[0]; }
int64_t layout_at(int64_t i) { return layouts[i]; }
