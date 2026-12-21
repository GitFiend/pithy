// Counting copies, for `--copies`. Included after `runtime.h`, only in a
// program built with it.
//
// The counts are in a file the program shares with `pithy`, mapped into
// memory. So they are there however the program ends, by a trap or a signal
// included, and those of a process it forks, as each test is, add to them.
#include <fcntl.h>
#include <sys/mman.h>
#include <unistd.h>

// `src/copies.rs` reads these: keep the two alike.
struct pithy_copy {
    uint64_t copies; // 0 in a slot not used yet
    uint64_t bytes;
    uint32_t loc; // as a trap has it, or 0 for none
    char type[108];
};
_Static_assert(sizeof(struct pithy_copy) == 128, "src/copies.rs reads slots of 128 bytes");

// Set while a thread is counting.
PITHY_SHARED char pithy_copies_busy;
// NULL when nobody is counting.
PITHY_SHARED struct pithy_copy *pithy_copies;
// The line of the program that is running, packed as a trap's is. A function
// of the standard library leaves it as its caller's. PITHY_NOT_COUNTED
// while a copy is what the line asks for.
PITHY_SHARED PITHY_TLS int pithy_at;
#define PITHY_NOT_COUNTED (-1)

// Gives the caller its line back, when a function returns.
static inline void pithy_at_restore(const int *at) {
    pithy_at = *at;
}
#define PITHY_KEEP_AT int at_ __attribute__((cleanup(pithy_at_restore))) = pithy_at

static inline void pithy_copies_start(void) {
    const char *path = getenv("PITHY_COPIES");
    int fd = path ? open(path, O_RDWR) : -1;
    // A program this one runs is not counted.
    unsetenv("PITHY_COPIES");
    if (fd < 0) return;
    void *p = mmap(NULL, PITHY_COPY_SLOTS * sizeof(struct pithy_copy), PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    close(fd);
    if (p != MAP_FAILED) pithy_copies = p;
}

// Counts a copy of a shared buffer. The last slot takes what does not fit.
static inline void pithy_copied(const char *type, size_t bytes) {
    if (!pithy_copies || pithy_at == PITHY_NOT_COUNTED) return;
    while (__atomic_test_and_set(&pithy_copies_busy, __ATOMIC_ACQUIRE)) {
    }
    const size_t last = PITHY_COPY_SLOTS - 1;
    size_t i = (uint32_t)pithy_at * 2654435761u % last;
    for (size_t tried = 0;; tried++) {
        struct pithy_copy *c = &pithy_copies[tried == last ? last : i];
        if (c->copies == 0 && tried < last) {
            c->loc = (uint32_t)pithy_at;
            strncpy(c->type, type, sizeof c->type - 1);
        }
        bool same = c->loc == (uint32_t)pithy_at && strncmp(c->type, type, sizeof c->type - 1) == 0;
        if (same || tried == last) {
            c->copies++;
            c->bytes += bytes;
            break;
        }
        i = (i + 1) % last;
    }
    __atomic_clear(&pithy_copies_busy, __ATOMIC_RELEASE);
}
