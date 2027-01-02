// `-std=c11` hides POSIX functions on some C libraries; the standard
// library's C side needs a few, such as `clock_gettime`.
#if !defined(__APPLE__) && !defined(_POSIX_C_SOURCE)
#define _POSIX_C_SOURCE 200809L
#endif

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#ifdef _WIN32
#include <fcntl.h>
#include <io.h>
#include <malloc.h>
// The few functions of Windows used here are declared as `windows.h` does,
// without including it: it defines macros with names as plain as `small`.
__declspec(dllimport) void __stdcall GetCurrentThreadStackLimits(uintptr_t *low, uintptr_t *high);
__declspec(dllimport) void __stdcall Sleep(unsigned long ms);
#else
#include <sys/resource.h>
#endif

_Static_assert(sizeof(size_t) == 8, "pithy needs a 64-bit target");

// A function for what seldom runs, kept out of the code that calls it. A
// macro, since `cdecls.rs` reads a function's name from before its first `(`.
#define PITHY_SLOW __attribute__((noinline, cold))

// A small function that gains from what its caller knows, such as a length.
#define PITHY_INLINE __attribute__((always_inline))

// A program is several C files that share this header and the declarations
// after it. State the files share is defined in the one that defines
// PITHY_MAIN_PART, which has `main`, and declared in the others. Its
// functions are `static inline`, so that a file compiles only those it uses.
#ifdef PITHY_MAIN_PART
#define PITHY_SHARED
#else
#define PITHY_SHARED extern
#endif

// State that each thread has its own of. PITHY_THREADS is defined for a
// program that uses package `thread`; any other keeps plain variables, which are
// cheaper to reach on some systems.
#ifdef PITHY_THREADS
#include <pthread.h>
#include <unistd.h>
#define PITHY_TLS _Thread_local
#else
#define PITHY_TLS
#endif

// Binds a declaration to a C symbol whatever its name in the generated code,
// so an `extern fn` needs no header and cannot clash with one.
#define PITHY_STR2(x) #x
#define PITHY_STR(x) PITHY_STR2(x)
#define PITHY_SYM(name) __asm__(PITHY_STR(__USER_LABEL_PREFIX__) name)

// Functions that a package's C side registers with `pithy_on_trap`, such as
// one that gives the terminal back. A trap runs them once, the newest first,
// before it prints its message.
#define PITHY_TRAP_HOOKS 16
PITHY_SHARED void (*pithy_trap_hooks[PITHY_TRAP_HOOKS])(void);
PITHY_SHARED int pithy_trap_hook_count;
// Set while the hooks run: a hook that traps itself must not run them again.
PITHY_SHARED bool pithy_trap_hooks_running;

#ifdef PITHY_MAIN_PART
// Registers a function for traps to run. Returns 0, or -1 when there are
// too many already. Not `static`, so that a package's `.c` file can call it.
int pithy_on_trap(void (*hook)(void)) {
    if (pithy_trap_hook_count == PITHY_TRAP_HOOKS) return -1;
    pithy_trap_hooks[pithy_trap_hook_count++] = hook;
    return 0;
}
#endif

static inline void pithy_run_trap_hooks(void) {
    if (pithy_trap_hooks_running) return;
    pithy_trap_hooks_running = true;
    for (int i = pithy_trap_hook_count - 1; i >= 0; i--) pithy_trap_hooks[i]();
}

// Every trap starts here. The first thread to trap ends the program, and any
// other that traps meanwhile waits for that.
#ifdef PITHY_THREADS
PITHY_SHARED char pithy_trapped;
PITHY_SHARED PITHY_TLS bool pithy_trapping;
static inline void pithy_trap_start(void) {
    if (!pithy_trapping && __atomic_test_and_set(&pithy_trapped, __ATOMIC_SEQ_CST)) {
#ifdef _WIN32
        for (;;) Sleep(0xffffffff);
#else
        for (;;) pause();
#endif
    }
    pithy_trapping = true;
    fflush(stdout);
    pithy_run_trap_hooks();
}
// Keeps what one `print` writes together.
#ifdef _WIN32
#define PITHY_PRINT_START() _lock_file(stdout)
#define PITHY_PRINT_END() _unlock_file(stdout)
#else
#define PITHY_PRINT_START() flockfile(stdout)
#define PITHY_PRINT_END() funlockfile(stdout)
#endif
#else
static inline void pithy_trap_start(void) {
    fflush(stdout);
    pithy_run_trap_hooks();
}
#define PITHY_PRINT_START() ((void)0)
#define PITHY_PRINT_END() ((void)0)
#endif

// What the program is called, defined in the file that has `main`.
extern const char *const pithy_program;

// A trap's message. `loc` holds the index of the file in `pithy_files`, plus
// one, above its low PITHY_LINE_BITS bits, and the line in them.
static inline void pithy_trap_print(const char *what, int loc) {
    // Code the compiler wrote, such as a derived `eq`, has no line of its own.
    if (loc > 0) {
        const char *file = pithy_files[(loc >> PITHY_LINE_BITS) - 1];
        int line = loc & ((1 << PITHY_LINE_BITS) - 1);
        fprintf(stderr, "trap: %s at %s:%d\n", what, file, line);
    } else {
        fprintf(stderr, "trap: %s in %s\n", what, pithy_program);
    }
}

// A trap ends the program at once, without running exit handlers, but after
// the hooks registered with `pithy_on_trap`.
static inline _Noreturn void pithy_trap(const char *what, int loc) {
    pithy_trap_start();
    pithy_trap_print(what, loc);
    fflush(stderr);
    _Exit(101);
}

// A trap that shows the error that caused it, such as the `Err` of a
// `Result` that `unwrap` was given.
static inline _Noreturn void pithy_trap_error(const char *what, const uint8_t *e, size_t en, int loc) {
    pithy_trap_start();
    pithy_trap_print(what, loc);
    fprintf(stderr, "  error: %.*s\n", (int)en, e ? (const char *)e : "");
    fflush(stderr);
    _Exit(101);
}

// The trap of an `assert_eq` whose values differ: the message, then each
// value as its `str` gives it, quoted when it was a `String`.
static inline _Noreturn void pithy_assert_eq_fail(const uint8_t *l, size_t ln, const uint8_t *r, size_t rn, bool quote, int loc) {
    pithy_trap_start();
    pithy_trap_print("assertion failed: the values differ", loc);
    const char *q = quote ? "\"" : "";
    fprintf(stderr, "  left:  %s%.*s%s\n", q, (int)ln, l ? (const char *)l : "", q);
    fprintf(stderr, "  right: %s%.*s%s\n", q, (int)rn, r ? (const char *)r : "", q);
    fflush(stderr);
    _Exit(101);
}

// The lowest address a function's frame may start at. Below it, a call could
// run off the end of the stack, so each function checks on entry and traps
// first. The margin leaves room for the frames of C library calls and of the
// trap itself. Zero until `main`, or the start of a thread, sets it, which
// turns the check off.
PITHY_SHARED PITHY_TLS uintptr_t pithy_stack_limit;
#define PITHY_STACK_MARGIN ((uintptr_t)256 * 1024)

static inline void pithy_stack_init(void) {
    const uintptr_t margin = PITHY_STACK_MARGIN;
#ifdef _WIN32
    // Windows says where the stack ends, so there is nothing to guess.
    uintptr_t low, high;
    GetCurrentThreadStackLimits(&low, &high);
    if (high - low > 4 * margin) pithy_stack_limit = low + margin;
#else
    uintptr_t size = 8 * 1024 * 1024;
    struct rlimit rl;
    if (getrlimit(RLIMIT_STACK, &rl) == 0 && rl.rlim_cur != RLIM_INFINITY) {
        size = (uintptr_t)rl.rlim_cur;
    }
    // Room for the frames above `main`: the arguments, the environment and
    // the C start-up code.
    uintptr_t top = (uintptr_t)__builtin_frame_address(0);
    if (size > 4 * margin && top > size) pithy_stack_limit = top - size + 2 * margin;
#endif
}

// A trap that a recursion too deep for the stack ends in. Stacks grow down
// on every target the compiler supports.
#define PITHY_STACK_CHECK(line)                                                   \
    do {                                                                          \
        if (__builtin_expect((uintptr_t)__builtin_frame_address(0) < pithy_stack_limit, 0)) \
            pithy_trap("stack overflow", line);                                   \
    } while (0)

static inline _Noreturn void pithy_out_of_memory(void) {
    pithy_trap_start();
    fprintf(stderr, "trap: out of memory\n");
    fflush(stderr);
    _Exit(101);
}

// The command line, for `os.args`.
PITHY_SHARED int pithy_argc;
PITHY_SHARED char **pithy_argv;

// What `main` does before the program's own code.
static inline void pithy_start(int argc, char **argv) {
    pithy_argc = argc;
    pithy_argv = argv;
    pithy_stack_init();
#ifdef _WIN32
    // Otherwise each `\n` is written as `\r\n`, and read the other way.
    _setmode(_fileno(stdin), _O_BINARY);
    _setmode(_fileno(stdout), _O_BINARY);
    _setmode(_fileno(stderr), _O_BINARY);
#endif
}

#define PITHY_MAX(a, b) ((a) > (b) ? (a) : (b))

// What an empty `Vec` lends to C: a valid pointer, aligned for any element,
// to no data. C functions such as `memcpy` must not be given a null pointer,
// even with a length of zero.
PITHY_SHARED _Alignas(4096) unsigned char pithy_empty[1];

// The count of a view's header, which borrows part of another buffer for
// a call and lives in the caller's frame; see the C emitter.
#define PITHY_BORROWED SIZE_MAX

// The count of a buffer or a box, whose first field it is.
//
// One thread at a time uses a count, so it is a plain number, except in a
// parallel loop: there the workers read what the loop's caller lent them, and
// each can become an owner of parts of it. So a thread that is running a
// loop's body counts atomically. The caller owns all it lends until the loop
// ends, so a worker never finds itself the one owner of something lent, and
// never writes to it or frees it. PITHY_PAR is defined for a program that
// has a parallel loop.
#ifdef PITHY_PAR
PITHY_SHARED PITHY_TLS bool pithy_in_par;
#define PITHY_IN_PAR pithy_in_par
static inline size_t pithy_count_more(size_t *count) {
    return pithy_in_par ? __atomic_add_fetch(count, 1, __ATOMIC_RELAXED) : ++*count;
}
static inline size_t pithy_count_less(size_t *count) {
    return pithy_in_par ? __atomic_sub_fetch(count, 1, __ATOMIC_ACQ_REL) : --*count;
}
#define PITHY_COUNT(p) __atomic_load_n(&(p)->count, __ATOMIC_ACQUIRE)
#define PITHY_MORE(p) pithy_count_more(&(p)->count)
#define PITHY_LESS(p) pithy_count_less(&(p)->count)
#else
#define PITHY_IN_PAR false
#define PITHY_COUNT(p) ((p)->count)
#define PITHY_MORE(p) (++(p)->count)
#define PITHY_LESS(p) (--(p)->count)
#endif

// Frees what `pithy_alloc` gave for the same `align`. On Windows a block with a
// large alignment is not one that `free` takes.
#ifdef _WIN32
#define pithy_free(p, align) ((align) <= _Alignof(max_align_t) ? free(p) : _aligned_free(p))
#else
#define pithy_free(p, align) free(p)
#endif

// Allocates or grows a buffer of a header followed by `cap` elements, at an
// address that is a multiple of `align`. `old_bytes` is the size of the old
// buffer, if there is one.
static inline void *pithy_alloc(void *old, size_t old_bytes, size_t header, size_t cap, size_t elem, size_t align) {
    size_t bytes;
    if (__builtin_mul_overflow(cap, elem, &bytes) || __builtin_add_overflow(bytes, header, &bytes)) {
        pithy_out_of_memory();
    }
    if (align <= _Alignof(max_align_t)) {
        void *p = realloc(old, bytes);
        if (!p) pithy_out_of_memory();
        return p;
    }
    // Only a type with a large `@align` gets here. `realloc` keeps no more
    // than the alignment of `max_align_t`, so the buffer moves to a new
    // block. `aligned_alloc` wants a size that is a multiple of `align`.
    if (__builtin_add_overflow(bytes, align - 1, &bytes)) pithy_out_of_memory();
    bytes &= ~(align - 1);
#ifdef _WIN32
    void *p = _aligned_malloc(bytes, align);
#else
    void *p = aligned_alloc(align, bytes);
#endif
    if (!p) pithy_out_of_memory();
    if (old) {
        memcpy(p, old, old_bytes < bytes ? old_bytes : bytes);
        pithy_free(old, align);
    }
    return p;
}

// Writes the decimal digits of `v` at the end of the 24 bytes at `buf`,
// two at a time, and returns how many there are.
static inline size_t pithy_uint_text(char *buf, unsigned long long v) {
    static const char pairs[] =
        "00010203040506070809101112131415161718192021222324252627282930313233343536373839"
        "40414243444546474849505152535455565758596061626364656667686970717273747576777879"
        "8081828384858687888990919293949596979899";
    char *p = buf + 24;
    while (v >= 100) {
        unsigned i = (unsigned)(v % 100) * 2;
        v /= 100;
        *--p = pairs[i + 1];
        *--p = pairs[i];
    }
    if (v >= 10) {
        *--p = pairs[v * 2 + 1];
        *--p = pairs[v * 2];
    } else {
        *--p = (char)('0' + v);
    }
    return (size_t)(buf + 24 - p);
}

// The same for a signed number, with a `-` in front of a negative one.
static inline size_t pithy_int_text(char *buf, long long v) {
    unsigned long long u = v < 0 ? 0ULL - (unsigned long long)v : (unsigned long long)v;
    size_t len = pithy_uint_text(buf, u);
    if (v < 0) {
        buf[23 - len] = '-';
        len++;
    }
    return len;
}

static inline size_t pithy_double(size_t cap) {
    size_t doubled;
    if (__builtin_mul_overflow(cap, (size_t)2, &doubled)) pithy_out_of_memory();
    return doubled;
}

// Checks the range `start..end` of `v[start..end]`, where `v` has `len`
// elements. A negative bound, converted, is too large.
static inline void pithy_range(uint64_t start, uint64_t end, uint64_t len, int line) {
    if (start > end || end > len) pithy_trap("range out of bounds", line);
}

// Checks that neither end of a range of text falls inside a character.
static inline void pithy_text_range(const uint8_t *data, uint64_t start, uint64_t end, uint64_t len, int line) {
    if ((start < len && (data[start] & 0xC0) == 0x80) || (end < len && (data[end] & 0xC0) == 0x80)) {
        pithy_trap("range splits a character", line);
    }
}

static inline size_t pithy_idx(uint64_t i, uint64_t len, int line) {
    if (i >= len) pithy_trap("index out of bounds", line);
    return (size_t)i;
}

// The shortest text that reads back as the same float, for `print` and
// `str`: `%.{p}g` for the least precision `p` that round-trips, judged as an
// `f32` when `single`. `%g` gives an exponent once there are more places
// before the point than digits; a whole number below 1e17 is written out in
// full instead, its digits followed by zeros, so 30 is "30" and not "3e+01".
// `buf` holds at least 32 bytes; returns the length.
static inline int pithy_float_text(char *buf, double v, bool single) {
    if (v != v) return snprintf(buf, 32, "nan");
    int n = 0;
    for (int p = 1; p <= 17; p++) {
        n = snprintf(buf, 32, "%.*g", p, v);
        if (single ? strtof(buf, NULL) == (float)v : strtod(buf, NULL) == v) break;
    }
    char *e = strchr(buf, 'e');
    if (e == NULL || e[1] != '+' || atoi(e + 2) >= 17) return n;
    int places = atoi(e + 2) + 1;
    char digits[24];
    int count = 0;
    for (char *c = buf; c < e; c++) {
        if (*c >= '0' && *c <= '9') digits[count++] = *c;
    }
    n = v < 0 ? 1 : 0;
    memcpy(buf + n, digits, count);
    memset(buf + n + count, '0', places - count);
    n += places;
    buf[n] = 0;
    return n;
}

// An optional `-` and decimal digits, the whole text, as an `i64`. False
// for anything else, including a value out of range.
static inline bool pithy_parse_int(const uint8_t *p, size_t len, int64_t *out) {
    size_t i = 0;
    bool neg = len > 0 && p[0] == '-';
    if (neg) i++;
    if (i == len) return false;
    int64_t v = 0;
    for (; i < len; i++) {
        if (p[i] < '0' || p[i] > '9') return false;
        int64_t d = p[i] - '0';
        // Built downwards, so that the most negative value fits.
        if (__builtin_mul_overflow(v, 10, &v) || __builtin_sub_overflow(v, d, &v)) return false;
    }
    if (!neg && __builtin_mul_overflow(v, -1, &v)) return false;
    *out = v;
    return true;
}

// A float in C's decimal or exponent notation, the whole text, as an `f64`.
// `inf` and `nan` are accepted as C spells them; leading spaces are not.
static inline bool pithy_parse_float(const uint8_t *p, size_t len, double *out) {
    if (len == 0 || len > 1000 || p[0] == ' ' || (p[0] >= '\t' && p[0] <= '\r')) return false;
    char buf[1001];
    memcpy(buf, p, len);
    buf[len] = 0;
    if (strlen(buf) != len) return false;
    char *end;
    *out = strtod(buf, &end);
    return end == buf + len;
}

// Whether the bytes are well-formed UTF-8: no overlong forms, no surrogates,
// nothing above U+10FFFF.
// How many bytes from the start of `p` are valid UTF-8, stopping before the
// first character that is not.
static inline size_t pithy_utf8_prefix(const uint8_t *p, size_t len) {
    size_t i = 0;
    while (i < len) {
        uint8_t b = p[i];
        if (b < 0x80) {
            i++;
            continue;
        }
        // `n` continuation bytes follow; the first must lie in `lo..=hi`.
        size_t n;
        uint8_t lo = 0x80, hi = 0xBF;
        if (b >= 0xC2 && b <= 0xDF) {
            n = 1;
        } else if (b >= 0xE0 && b <= 0xEF) {
            n = 2;
            if (b == 0xE0) lo = 0xA0;
            if (b == 0xED) hi = 0x9F;
        } else if (b >= 0xF0 && b <= 0xF4) {
            n = 3;
            if (b == 0xF0) lo = 0x90;
            if (b == 0xF4) hi = 0x8F;
        } else {
            return i;
        }
        if (len - i <= n) return i;
        if (p[i + 1] < lo || p[i + 1] > hi) return i;
        for (size_t k = 2; k <= n; k++) {
            if ((p[i + k] & 0xC0) != 0x80) return i;
        }
        i += n + 1;
    }
    return len;
}

static inline bool pithy_utf8(const uint8_t *p, size_t len) {
    return pithy_utf8_prefix(p, len) == len;
}

// The hash of an integer: every bit of the input affects every bit of the
// result (the splitmix64 finalizer).
static inline uint64_t pithy_hash(uint64_t x) {
    x ^= x >> 30;
    x *= 0xBF58476D1CE4E5B9ULL;
    x ^= x >> 27;
    x *= 0x94D049BB133111EBULL;
    x ^= x >> 31;
    return x;
}

// One hash from two. The order matters, so swapping two fields of a struct
// changes its hash.
static inline uint64_t pithy_hash_mix(uint64_t seed, uint64_t h) {
    return pithy_hash(seed ^ (h + 0x9E3779B97F4A7C15ULL + (seed << 6) + (seed >> 2)));
}

// What a `Map` uses of a key's `hash`: the low bits choose the slot and the
// top bits go into the control byte. A program can write a `hash` whose
// results differ only in a few bits, so this spreads them over all bits.
static inline uint64_t pithy_map_hash(uint64_t hash) {
    hash *= 0x9E3779B97F4A7C15ULL;
    return hash ^ (hash >> 32);
}

// The control byte of a slot that holds a key with this hash: never zero,
// which marks an empty slot.
static inline uint8_t pithy_map_tag(uint64_t hash) {
    return (uint8_t)(0x80 | (hash >> 57));
}

// The hash of a run of bytes (FNV-1a, then mixed).
static inline uint64_t pithy_hash_bytes(const uint8_t *p, size_t len) {
    uint64_t h = 0xCBF29CE484222325ULL;
    for (size_t i = 0; i < len; i++) {
        h ^= p[i];
        h *= 0x100000001B3ULL;
    }
    return pithy_hash(h);
}

// What a closure that can be stored has captured: a reference-counted box
// that starts with this header. `slots` holds the address of each captured
// value, which is stored after it, and a function value points at `slots`.
// A closure that captured nothing has no box.
struct pithy_env {
    size_t count;
    // Releases the captured values and frees the box.
    void (*drop)(void *box);
    void *slots[];
};

static inline struct pithy_env *pithy_env_of(void *env) {
    return (struct pithy_env *)((char *)env - offsetof(struct pithy_env, slots));
}

static inline void pithy_fn_retain(void *env) {
    if (env) pithy_env_of(env)->count++;
}

static inline void pithy_fn_release(void *env) {
    if (!env) return;
    struct pithy_env *box = pithy_env_of(env);
    if (--box->count == 0) box->drop(box);
}

#ifdef PITHY_THREADS
// Something a thread keeps until it ends, such as its own copy of a constant
// that holds a `Vec`, and the function that releases it.
struct pithy_kept {
    struct pithy_kept *next;
    void *value;
    void (*release)(void *value);
};
PITHY_SHARED PITHY_TLS struct pithy_kept *pithy_kept_list;

static inline void pithy_keep(struct pithy_kept *k, void *value, void (*release)(void *)) {
    *k = (struct pithy_kept){pithy_kept_list, value, release};
    pithy_kept_list = k;
}

static inline void pithy_release_kept(void) {
    struct pithy_kept *k = pithy_kept_list;
    pithy_kept_list = NULL;
    for (; k; k = k->next) k->release(k->value);
}

// A box that several threads can hold handles to: the start of a channel.
// Its count is atomic, as no other is.
struct pithy_handle {
    size_t count;
    // Frees the box, and releases what is in it.
    void (*drop)(struct pithy_handle *h);
};

static inline void pithy_handle_retain(struct pithy_handle *h) {
    __atomic_fetch_add(&h->count, 1, __ATOMIC_RELAXED);
}

static inline void pithy_handle_release(struct pithy_handle *h) {
    if (__atomic_sub_fetch(&h->count, 1, __ATOMIC_ACQ_REL) == 0) h->drop(h);
}

// In `thread.c`. A channel of values of a size and alignment, which `release`
// releases, unless it is NULL.
struct pithy_handle *pithy_chan_new(size_t size, size_t align, void (*release)(void *value));
// Moves the value into the channel. If that is closed, releases the value and
// gives false.
bool pithy_chan_put(struct pithy_handle *h, void *value);

struct pithy_thread {
    // First, as in a channel's message, so that both are taken alike.
    void *result;
    size_t result_align;
    pthread_t id;
    // Calls the function and stores its result, sent, in `result`.
    void (*run)(struct pithy_thread *t);
    // The function value the thread runs. Its box is the starting thread's,
    // which alone counts it; the thread takes the captured values out.
    void (*fn)(void);
    void *env;
    bool cancelled; // atomic
    // The channel the thread is waiting on, or NULL, under the lock.
    pthread_mutex_t lock;
    struct pithy_chan *waiting;
};
// In `thread.c`. Calls `run` for all of the `n` elements, a range at a time,
// on this thread and the pool's, and returns when all are done.
void pithy_par_run(size_t n, void (*run)(void *of, size_t i, size_t end), void *of);

// In `thread.c`. `result` is room for the result, from `pithy_alloc`.
struct pithy_thread *pithy_thread_start(void (*run)(struct pithy_thread *), void (*fn)(void), void *env, void *result, size_t result_align);
#endif

// Ends the lock that a `Shared` box was under while a place in it was found.
static inline void *pithy_leave(size_t *busy, void *place) {
    *busy = 0;
    return place;
}
