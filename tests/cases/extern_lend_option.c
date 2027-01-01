// The C side of extern_lend_option.pithy: pointers that can be null.
#include <stdint.h>
#include <stdio.h>

typedef struct { int32_t a, b; } Pair;
typedef struct { const Pair *pair; const int32_t *numbers; size_t count; const char *text; } Parts;
typedef struct { size_t count; const Parts *parts; } Outer;

void show(const Parts *p) {
    if (!p) {
        printf("no parts\n");
        return;
    }
    if (p->pair) printf("pair %d %d", p->pair->a, p->pair->b);
    else printf("no pair");
    if (p->numbers) {
        printf(", numbers");
        for (size_t i = 0; i < p->count; i++) printf(" %d", p->numbers[i]);
    } else printf(", no numbers");
    if (p->text) printf(", text %.2s\n", p->text);
    else printf(", no text\n");
}

void show_outer(const Outer *o) {
    for (size_t i = 0; i < o->count; i++) show(&o->parts[i]);
}

void show_pair(const Pair *p) {
    if (p) printf("%d %d\n", p->a, p->b);
    else printf("null\n");
}

int32_t first_byte(const void *p) { return p ? *(const uint8_t *)p : -1; }

int32_t first(const int32_t *p) { return p ? *p : -1; }
