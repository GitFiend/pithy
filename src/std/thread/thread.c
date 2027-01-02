// The C side of the `thread` package, included as `os.c` is. The code that
// calls a thread's function and sends its result is written for each type of
// result by `cgen.rs`, and `struct pithy_thread` is in `runtime.h`.

bool pithy_thread_cancelled(void);

// The thread this one is, or NULL for the main thread.
static PITHY_TLS struct pithy_thread *pithy_thread_self;

// As large as a main thread's usually is. The system gives it memory only
// as it is used.
#define PITHY_THREAD_STACK ((size_t)8 * 1024 * 1024)

// Gives a thread's attributes that stack.
static int pithy_thread_attr(pthread_attr_t *attr) {
    int err = pthread_attr_init(attr);
#ifndef _WIN32
    if (err == 0) err = pthread_attr_setstacksize(attr, PITHY_THREAD_STACK);
#endif
    // On Windows a thread's stack is as large as the program says its main
    // one is, which the compiler makes the same size. To ask for it here would
    // take all of the memory at once.
    return err;
}

// What a new thread does for `PITHY_STACK_CHECK`.
static void pithy_thread_stack_init(void) {
#ifdef _WIN32
    pithy_stack_init();
#else
    // As in `pithy_stack_init`: the C library keeps some of the stack.
    pithy_stack_limit = (uintptr_t)__builtin_frame_address(0) - PITHY_THREAD_STACK + 2 * PITHY_STACK_MARGIN;
#endif
}

static void *pithy_thread_main(void *p) {
    struct pithy_thread *t = p;
    pithy_thread_self = t;
    pithy_thread_stack_init();
    t->run(t);
    pithy_release_kept();
    return NULL;
}

struct pithy_thread *pithy_thread_start(void (*run)(struct pithy_thread *), void (*fn)(void), void *env, void *result, size_t result_align) {
    struct pithy_thread *t = pithy_alloc(NULL, 0, sizeof *t, 0, 0, _Alignof(struct pithy_thread));
    *t = (struct pithy_thread){.run = run, .fn = fn, .env = env, .result = result, .result_align = result_align};
    pthread_mutex_init(&t->lock, NULL);
    pithy_fn_retain(env);
    pthread_attr_t attr;
    if (pithy_thread_attr(&attr) != 0 || pthread_create(&t->id, &attr, pithy_thread_main, t) != 0) {
        pithy_trap("the system cannot start another thread", 0);
    }
    pthread_attr_destroy(&attr);
    return t;
}

bool pithy_thread_in_loop(void) {
    return PITHY_IN_PAR;
}

// ---- channels ----

// A value in a channel, which is stored after this.
struct pithy_message {
    void *value;
    struct pithy_message *next;
};

struct pithy_chan {
    struct pithy_handle head;
    pthread_mutex_t lock; // for all below that changes
    pthread_cond_t changed; // a value came, or it closed
    struct pithy_message *first, *last;
    bool closed;
    size_t size, align;
    void (*release)(void *value);
};

// A message has the alignment of its value, if that is larger than its own.
static size_t pithy_message_align(const struct pithy_chan *c) {
    return PITHY_MAX(c->align, _Alignof(struct pithy_message));
}

static void pithy_chan_drop(struct pithy_handle *h) {
    struct pithy_chan *c = (struct pithy_chan *)h;
    for (struct pithy_message *m = c->first, *next; m; m = next) {
        next = m->next;
        if (c->release) c->release(m->value);
        pithy_free(m, pithy_message_align(c));
    }
    pthread_mutex_destroy(&c->lock);
    pthread_cond_destroy(&c->changed);
    pithy_free(c, _Alignof(struct pithy_chan));
}

struct pithy_handle *pithy_chan_new(size_t size, size_t align, void (*release)(void *value)) {
    struct pithy_chan *c = pithy_alloc(NULL, 0, sizeof *c, 0, 0, _Alignof(struct pithy_chan));
    *c = (struct pithy_chan){.head = {1, pithy_chan_drop}, .size = size, .align = align, .release = release};
    pthread_mutex_init(&c->lock, NULL);
    pthread_cond_init(&c->changed, NULL);
    return &c->head;
}

bool pithy_chan_put(struct pithy_handle *h, void *value) {
    struct pithy_chan *c = (struct pithy_chan *)h;
    size_t align = pithy_message_align(c);
    size_t start = (sizeof(struct pithy_message) + align - 1) / align * align;
    struct pithy_message *m = pithy_alloc(NULL, 0, start, 1, c->size, align);
    m->value = (char *)m + start;
    m->next = NULL;
    memcpy(m->value, value, c->size);
    pthread_mutex_lock(&c->lock);
    bool open = !c->closed;
    if (open) {
        if (c->first) c->last->next = m;
        else c->first = m;
        c->last = m;
        pthread_cond_signal(&c->changed);
    }
    pthread_mutex_unlock(&c->lock);
    if (!open) {
        if (c->release) c->release(m->value);
        pithy_free(m, pithy_message_align(c));
    }
    return open;
}

// The next value, or NULL when there is none: at once, or with `wait`, once
// the channel is closed or this thread is cancelled.
struct pithy_message *pithy_thread_next(struct pithy_chan *c, bool wait) {
    struct pithy_thread *self = wait ? pithy_thread_self : NULL;
    // Before looking at `cancelled`: a cancel that comes after finds it here,
    // and one that came before is seen.
    if (self) {
        pthread_mutex_lock(&self->lock);
        self->waiting = c;
        pthread_mutex_unlock(&self->lock);
    }
    pthread_mutex_lock(&c->lock);
    bool stop = false;
    while (!(stop = self && pithy_thread_cancelled()) && wait && !c->first && !c->closed) {
        pthread_cond_wait(&c->changed, &c->lock);
    }
    struct pithy_message *m = stop ? NULL : c->first;
    if (m) c->first = m->next;
    // This thread may have had the signal for a value that it leaves.
    else if (stop && c->first) pthread_cond_signal(&c->changed);
    pthread_mutex_unlock(&c->lock);
    if (self) {
        pthread_mutex_lock(&self->lock);
        self->waiting = NULL;
        pthread_mutex_unlock(&self->lock);
    }
    return m;
}

void pithy_thread_taken(struct pithy_chan *c, struct pithy_message *m) {
    pithy_free(m, pithy_message_align(c));
}

void pithy_thread_close(struct pithy_chan *c) {
    pthread_mutex_lock(&c->lock);
    c->closed = true;
    pthread_cond_broadcast(&c->changed);
    pthread_mutex_unlock(&c->lock);
}

bool pithy_thread_done(struct pithy_chan *c) {
    pthread_mutex_lock(&c->lock);
    bool done = c->closed && !c->first;
    pthread_mutex_unlock(&c->lock);
    return done;
}

// ---- cancelling and joining ----

void pithy_thread_cancel(struct pithy_thread *t) {
    __atomic_store_n(&t->cancelled, true, __ATOMIC_SEQ_CST);
    pthread_mutex_lock(&t->lock);
    struct pithy_chan *c = t->waiting;
    // The thread holds a handle for as long as it waits, but no longer.
    if (c) pithy_handle_retain(&c->head);
    pthread_mutex_unlock(&t->lock);
    if (!c) return;
    pthread_mutex_lock(&c->lock);
    pthread_cond_broadcast(&c->changed);
    pthread_mutex_unlock(&c->lock);
    pithy_handle_release(&c->head);
}

bool pithy_thread_cancelled(void) {
    struct pithy_thread *t = pithy_thread_self;
    return t && __atomic_load_n(&t->cancelled, __ATOMIC_SEQ_CST);
}

void pithy_thread_wait(struct pithy_thread *t) {
    // `join` has checked this; a handle let go of in the body has not.
    if (PITHY_IN_PAR) pithy_trap("the body of a parallel loop cannot wait for another thread", 0);
    if (pthread_join(t->id, NULL) != 0) pithy_trap("a thread could not be joined", 0);
}

void pithy_thread_free(struct pithy_thread *t) {
    pithy_fn_release(t->env);
    pthread_mutex_destroy(&t->lock);
    pithy_free(t->result, t->result_align);
    pithy_free(t, _Alignof(struct pithy_thread));
}

// ---- parallel loops ----

#ifdef PITHY_PAR
// A loop that is running, in the frame of the thread that called it.
struct pithy_loop {
    void (*run)(void *of, size_t i, size_t end);
    void *of;
    size_t n, chunk;
    size_t next;    // atomic: the first element nobody has taken
    size_t workers; // of the pool that are in it, under the pool's lock
    struct pithy_thread *caller;
    int at; // the caller's `pithy_at`
    struct pithy_loop *after;
};

// One worker for each core but the caller's, started by the first loop. They
// wait here between loops, and end with the program.
static struct {
    pthread_mutex_t lock;
    pthread_cond_t called;   // there is a loop with elements left
    pthread_cond_t finished; // a loop's last worker left it
    struct pithy_loop *loops;
    bool started;
    size_t size;
} pithy_pool = {.lock = PTHREAD_MUTEX_INITIALIZER, .called = PTHREAD_COND_INITIALIZER, .finished = PTHREAD_COND_INITIALIZER};

static void pithy_loop_work(struct pithy_loop *l) {
    size_t i;
    while ((i = __atomic_fetch_add(&l->next, l->chunk, __ATOMIC_RELAXED)) < l->n) {
        l->run(l->of, i, l->n - i < l->chunk ? l->n : i + l->chunk);
    }
}

static void *pithy_pool_main(void *unused) {
    (void)unused;
    pithy_thread_stack_init();
    pithy_in_par = true;
    pthread_mutex_lock(&pithy_pool.lock);
    for (;;) {
        struct pithy_loop *l = pithy_pool.loops;
        while (l && __atomic_load_n(&l->next, __ATOMIC_RELAXED) >= l->n) l = l->after;
        if (!l) {
            pthread_cond_wait(&pithy_pool.called, &pithy_pool.lock);
            continue;
        }
        l->workers++;
        pthread_mutex_unlock(&pithy_pool.lock);
        // So that `cancelled` answers for the thread the loop is part of.
        pithy_thread_self = l->caller;
#ifdef PITHY_COPY_SLOTS
        pithy_at = l->at;
#endif
        pithy_loop_work(l);
        // Its own copies of constants, which a result may share.
        pithy_release_kept();
        pthread_mutex_lock(&pithy_pool.lock);
        if (--l->workers == 0) pthread_cond_broadcast(&pithy_pool.finished);
    }
    return NULL;
}

// Starts the pool, under its lock. With fewer threads than asked for, or
// none, the loops still run.
static void pithy_pool_start(void) {
    pithy_pool.started = true;
#ifdef _WIN32
    long cores = pthread_num_processors_np();
#else
    long cores = sysconf(_SC_NPROCESSORS_ONLN);
#endif
    pthread_attr_t attr;
    if (pithy_thread_attr(&attr) != 0) return;
    pthread_attr_setdetachstate(&attr, PTHREAD_CREATE_DETACHED);
    for (long i = 1; i < cores; i++) {
        pthread_t id;
        if (pthread_create(&id, &attr, pithy_pool_main, NULL) != 0) break;
        pithy_pool.size++;
    }
    pthread_attr_destroy(&attr);
}

void pithy_par_run(size_t n, void (*run)(void *of, size_t i, size_t end), void *of) {
    // A loop in the body of another runs on the worker that reached it.
    if (pithy_in_par) {
        run(of, 0, n);
        return;
    }
    struct pithy_loop l = {.run = run, .of = of, .n = n, .caller = pithy_thread_self};
#ifdef PITHY_COPY_SLOTS
    l.at = pithy_at;
#endif
    pthread_mutex_lock(&pithy_pool.lock);
    if (!pithy_pool.started) pithy_pool_start();
    // Small enough that elements that take longer than others even out.
    l.chunk = n / ((pithy_pool.size + 1) * 8) + 1;
    l.after = pithy_pool.loops;
    pithy_pool.loops = &l;
    size_t wanted = (n - 1) / l.chunk; // chunks beside the caller's first
    if (wanted >= pithy_pool.size) pthread_cond_broadcast(&pithy_pool.called);
    else for (size_t i = 0; i < wanted; i++) pthread_cond_signal(&pithy_pool.called);
    pthread_mutex_unlock(&pithy_pool.lock);
    pithy_in_par = true;
    pithy_loop_work(&l);
    pithy_in_par = false;
    pthread_mutex_lock(&pithy_pool.lock);
    struct pithy_loop **at = &pithy_pool.loops;
    while (*at != &l) at = &(*at)->after;
    *at = l.after;
    while (l.workers > 0) pthread_cond_wait(&pithy_pool.finished, &pithy_pool.lock);
    pthread_mutex_unlock(&pithy_pool.lock);
}
#endif
