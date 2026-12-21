// The C side of the `thread` package, included as `os.c` is. The code that
// calls a thread's function and sends its result is written for each type of
// result by `cgen.rs`, and `struct pithy_thread` is in `runtime.h`.

// The thread this one is, or NULL for the main thread.
static PITHY_TLS struct pithy_thread *pithy_thread_self;

// As large as a main thread's usually is. The system gives it memory only
// as it is used.
#define PITHY_THREAD_STACK ((size_t)8 * 1024 * 1024)

static void *pithy_thread_main(void *p) {
    struct pithy_thread *t = p;
    pithy_thread_self = t;
    // As in `pithy_stack_init`: the C library keeps some of the stack.
    pithy_stack_limit = (uintptr_t)__builtin_frame_address(0) - PITHY_THREAD_STACK + 2 * PITHY_STACK_MARGIN;
    t->run(t);
    pithy_release_kept();
    return NULL;
}

struct pithy_thread *pithy_thread_start(void (*run)(struct pithy_thread *), void (*fn)(void), void *env, void *result) {
    struct pithy_thread *t = pithy_alloc(NULL, 0, sizeof *t, 0, 0, _Alignof(struct pithy_thread));
    *t = (struct pithy_thread){.run = run, .fn = fn, .env = env, .result = result};
    pithy_fn_retain(env);
    pthread_attr_t attr;
    if (pthread_attr_init(&attr) != 0 || pthread_attr_setstacksize(&attr, PITHY_THREAD_STACK) != 0 ||
        pthread_create(&t->id, &attr, pithy_thread_main, t) != 0) {
        pithy_trap("the system cannot start another thread", 0);
    }
    pthread_attr_destroy(&attr);
    return t;
}

void pithy_thread_cancel(struct pithy_thread *t) {
    __atomic_store_n(&t->cancelled, true, __ATOMIC_SEQ_CST);
}

bool pithy_thread_cancelled(void) {
    struct pithy_thread *t = pithy_thread_self;
    return t && __atomic_load_n(&t->cancelled, __ATOMIC_SEQ_CST);
}

void pithy_thread_wait(struct pithy_thread *t) {
    if (pthread_join(t->id, NULL) != 0) pithy_trap("a thread could not be joined", 0);
}

void pithy_thread_free(struct pithy_thread *t) {
    pithy_fn_release(t->env);
    free(t->result);
    free(t);
}
