// The C side of extern_lend_fields.pithy: descriptors that point at other
// descriptors and at arrays, as WebGPU's do.
#include <stdint.h>
#include <stdio.h>
#include <string.h>

typedef struct { uint32_t format; uint64_t offset; uint32_t location; } Attribute;
typedef struct { uint64_t stride; size_t count; const Attribute *attributes; } Layout;
typedef struct { const char *data; size_t length; } View;
typedef struct { View label; size_t count; const Layout *layouts; } VertexState;
typedef struct { int32_t a, b; } Pair;
typedef struct { View label; VertexState vertex; const Pair *pair; const VertexState *extra; } Pipeline;

static void view(const char *what, View v) {
    if (!v.data) {
        printf("%s: (null)\n", what);
        return;
    }
    printf("%s: [%.*s]\n", what, (int)v.length, v.data);
}

static void state(VertexState s) {
    view("vertex", s.label);
    for (size_t i = 0; i < s.count; i++) {
        const Layout *l = &s.layouts[i];
        printf("layout %zu: stride %llu,", i, (unsigned long long)l->stride);
        for (size_t j = 0; j < l->count; j++) {
            printf(" (%u %llu %u)", l->attributes[j].format, (unsigned long long)l->attributes[j].offset, l->attributes[j].location);
        }
        printf("\n");
    }
}

void create(const Pipeline *p) {
    view("label", p->label);
    state(p->vertex);
    if (p->pair) printf("pair: %d %d\n", p->pair->a, p->pair->b);
    if (p->extra) state(*p->extra);
}

int64_t sum_view(View v) {
    int64_t total = 0;
    for (size_t i = 0; i < v.length; i++) total += (unsigned char)v.data[i];
    return total;
}
