// The C side of the `thread` package, included as `os.c` is. The code that
// calls a thread's function and sends its result is written for each type of
// result by `cgen.rs`, and `struct pithy_thread` is in `runtime.h`.

bool pithy_thread_cancelled(void);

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
    pthread_mutex_init(&t->lock, NULL);
    pithy_fn_retain(env);
    pthread_attr_t attr;
    if (pthread_attr_init(&attr) != 0 || pthread_attr_setstacksize(&attr, PITHY_THREAD_STACK) != 0 ||
        pthread_create(&t->id, &attr, pithy_thread_main, t) != 0) {
        pithy_trap("the system cannot start another thread", 0);
    }
    pthread_attr_destroy(&attr);
    return t;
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

static void pithy_chan_drop(struct pithy_handle *h) {
    struct pithy_chan *c = (struct pithy_chan *)h;
    for (struct pithy_message *m = c->first, *next; m; m = next) {
        next = m->next;
        if (c->release) c->release(m->value);
        free(m);
    }
    pthread_mutex_destroy(&c->lock);
    pthread_cond_destroy(&c->changed);
    free(c);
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
    size_t align = PITHY_MAX(c->align, _Alignof(struct pithy_message));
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
        free(m);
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

void pithy_thread_taken(struct pithy_message *m) {
    free(m);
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
    if (pthread_join(t->id, NULL) != 0) pithy_trap("a thread could not be joined", 0);
}

void pithy_thread_free(struct pithy_thread *t) {
    pithy_fn_release(t->env);
    pthread_mutex_destroy(&t->lock);
    free(t->result);
    free(t);
}
