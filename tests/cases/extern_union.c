// The C side of extern_union.pithy: an event union shaped like SDL's.
#include <stddef.h>
#include <stdint.h>

typedef struct { uint32_t type; uint32_t reserved; uint64_t timestamp; int32_t key; uint8_t down; } KeyEvent;
typedef struct { uint32_t type; uint32_t reserved; uint64_t timestamp; float x, y; } WheelEvent;
typedef union { uint32_t type; KeyEvent key; WheelEvent wheel; uint8_t pad[128]; } Event;

int64_t event_size(void) { return sizeof(Event); }
int64_t event_align(void) { return _Alignof(Event); }

static int n;

// Fills in the next event, as SDL_PollEvent does, and says whether there was one.
int32_t poll(Event *e) {
    n++;
    if (n == 1) {
        e->key = (KeyEvent){ .type = 0x300, .timestamp = 7, .key = 65, .down = 1 };
        return 1;
    }
    if (n == 2) {
        e->wheel = (WheelEvent){ .type = 0x403, .timestamp = 8, .x = 0.5f, .y = -2.0f };
        return 1;
    }
    return 0;
}

uint32_t type_of(Event e) { return e.type; }
float wheel_y(const Event *e) { return e->wheel.y; }
