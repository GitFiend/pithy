// The C side of the `os` package: what needs a macro, a variable such as
// `errno` or `stdin`, or a loop that is simpler in C. The generated code
// includes it after `runtime.h` when a program reaches one of these. Each
// returns plain data, and reports a failure as an `errno` code.

#ifdef _WIN32
#error "the package `os` does not work on Windows yet"
#endif

#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

int32_t pithy_os_argc(void) {
    return pithy_argc;
}

uint8_t *pithy_os_argv(int32_t i) {
    return (uint8_t *)pithy_argv[i];
}

uint8_t *pithy_os_strerror(int32_t code) {
    return (uint8_t *)strerror(code);
}

// Reads the rest of a stream into a buffer from `malloc`, which the caller
// frees. On failure, returns NULL with the error in `*err`.
static uint8_t *read_rest(FILE *f, size_t *size, int32_t *err) {
    errno = 0;
    // Files such as pipes have no size to ask for, so read until the end.
    size_t cap = 4096, len = 0;
    uint8_t *buf = malloc(cap);
    if (!buf) pithy_out_of_memory();
    for (;;) {
        len += fread(buf + len, 1, cap - len, f);
        if (len < cap) break;
        cap *= 2;
        uint8_t *bigger = realloc(buf, cap);
        if (!bigger) pithy_out_of_memory();
        buf = bigger;
    }
    if (ferror(f)) {
        *err = errno ? errno : EIO;
        free(buf);
        return NULL;
    }
    *size = len;
    return buf;
}

// The contents of a file, as `read_rest` gives them.
uint8_t *pithy_os_read(const char *path, size_t *size, int32_t *err) {
    errno = 0;
    FILE *f = fopen(path, "rb");
    if (!f) {
        *err = errno ? errno : EIO;
        return NULL;
    }
    uint8_t *buf = read_rest(f, size, err);
    fclose(f);
    return buf;
}

// The rest of standard input, through the buffer that
// `pithy_os_read_line` reads from.
uint8_t *pithy_os_read_stdin(size_t *size, int32_t *err) {
    return read_rest(stdin, size, err);
}

// Writes `size` bytes to a file, replacing it or adding to its end.
int32_t pithy_os_write(const char *path, const uint8_t *data, size_t size, bool append) {
    errno = 0;
    FILE *f = fopen(path, append ? "ab" : "wb");
    if (!f) return errno ? errno : EIO;
    int32_t err = 0;
    if (fwrite(data, 1, size, f) < size) err = errno ? errno : EIO;
    if (fclose(f) != 0 && err == 0) err = errno ? errno : EIO;
    return err;
}

int32_t pithy_os_remove(const char *path) {
    return remove(path) == 0 ? 0 : errno;
}

// The names in a directory, but not `.` and `..`, each followed by a zero
// byte, in a buffer from `malloc` that the caller frees. NULL with `*err`
// set when the directory cannot be read.
uint8_t *pithy_os_list_dir(const char *path, size_t *size, int32_t *err) {
    DIR *d = opendir(path);
    if (!d) {
        *err = errno;
        return NULL;
    }
    size_t cap = 256, len = 0;
    uint8_t *buf = malloc(cap);
    if (!buf) pithy_out_of_memory();
    for (;;) {
        errno = 0;
        struct dirent *e = readdir(d);
        if (!e) break;
        if (strcmp(e->d_name, ".") == 0 || strcmp(e->d_name, "..") == 0) continue;
        size_t n = strlen(e->d_name) + 1;
        while (len + n > cap) {
            cap = pithy_double(cap);
            buf = realloc(buf, cap);
            if (!buf) pithy_out_of_memory();
        }
        memcpy(buf + len, e->d_name, n);
        len += n;
    }
    if (errno) {
        *err = errno;
        closedir(d);
        free(buf);
        return NULL;
    }
    closedir(d);
    *size = len;
    return buf;
}

// Deletes `path` and, for a directory, everything in it, without following
// symbolic links. Stops at the first failure.
int32_t pithy_os_remove_all(const char *path) {
    struct stat st;
    if (lstat(path, &st) != 0) return errno;
    if (!S_ISDIR(st.st_mode)) return unlink(path) == 0 ? 0 : errno;
    DIR *d = opendir(path);
    if (!d) return errno;
    size_t base = strlen(path);
    int32_t err = 0;
    for (;;) {
        errno = 0;
        struct dirent *e = readdir(d);
        if (!e) {
            err = errno;
            break;
        }
        if (strcmp(e->d_name, ".") == 0 || strcmp(e->d_name, "..") == 0) continue;
        size_t n = strlen(e->d_name);
        char *child = malloc(base + n + 2);
        if (!child) pithy_out_of_memory();
        memcpy(child, path, base);
        child[base] = '/';
        memcpy(child + base + 1, e->d_name, n + 1);
        err = pithy_os_remove_all(child);
        free(child);
        if (err) break;
    }
    closedir(d);
    if (err) return err;
    return rmdir(path) == 0 ? 0 : errno;
}

int32_t pithy_os_mkdir(const char *path) {
    return mkdir(path, 0777) == 0 ? 0 : errno;
}

int32_t pithy_os_rename(const char *from, const char *to) {
    return rename(from, to) == 0 ? 0 : errno;
}

bool pithy_os_exists(const char *path) {
    return access(path, F_OK) == 0;
}

// `EILSEQ` when the bytes are not UTF-8, and 0 when they are.
int32_t pithy_os_check_utf8(const uint8_t *data, size_t size) {
    return pithy_utf8(data, size) ? 0 : EILSEQ;
}

// One line of standard input, without its line ending, in a buffer from
// `malloc` that the caller frees. NULL at the end of the input.
uint8_t *pithy_os_read_line(size_t *size) {
    char *line = NULL;
    size_t cap = 0;
    ssize_t n = getline(&line, &cap, stdin);
    if (n < 0) {
        free(line);
        return NULL;
    }
    if (n > 0 && line[n - 1] == '\n') n--;
    if (n > 0 && line[n - 1] == '\r') n--;
    *size = (size_t)n;
    return (uint8_t *)line;
}

// Writes to standard output, or to standard error after flushing standard
// output, so that the two appear in the order they were written.
void pithy_os_write_stream(bool to_stderr, const uint8_t *data, size_t size) {
    if (to_stderr) {
        fflush(stdout);
        fwrite(data, 1, size, stderr);
    } else {
        fwrite(data, 1, size, stdout);
    }
}

// ---- processes and file descriptors ----

int32_t pithy_os_wait(int32_t pid);

// Held from making a pipe until the program it is for has started. Another
// that a thread started in between would inherit the pipe's ends, and one
// waiting for the pipe to close would wait for that program too.
#ifdef PITHY_THREADS
static pthread_mutex_t pithy_os_starting = PTHREAD_MUTEX_INITIALIZER;
#define PITHY_OS_LOCK() pthread_mutex_lock(&pithy_os_starting)
#define PITHY_OS_UNLOCK() pthread_mutex_unlock(&pithy_os_starting)
#else
#define PITHY_OS_LOCK() ((void)0)
#define PITHY_OS_UNLOCK() ((void)0)
#endif

static int pithy_os_cloexec(int fd, bool nonblocking) {
    if (fcntl(fd, F_SETFD, FD_CLOEXEC) < 0) return errno;
    if (nonblocking) {
        int flags = fcntl(fd, F_GETFL);
        if (flags < 0 || fcntl(fd, F_SETFL, flags | O_NONBLOCK) < 0) return errno;
    }
    return 0;
}

// Starts a program. `args` holds `argc` arguments, each ending in a zero
// byte, the first naming the program, which is looked for on `PATH`. It
// runs in `dir`, or here when `dir` is empty, with standard input from
// /dev/null and its standard output and error going to pipes. The read ends
// of those, which do not block, go to `*out` and `*err`. Returns 0, or an
// `errno` code, including that of a program that could not be started.
int32_t pithy_os_spawn(const uint8_t *args, size_t len, int32_t argc, const char *dir,
                       int32_t *pid, int32_t *out, int32_t *err) {
    char **argv = malloc(((size_t)argc + 1) * sizeof *argv);
    if (!argv) pithy_out_of_memory();
    size_t at = 0;
    for (int32_t i = 0; i < argc; i++) {
        argv[i] = (char *)args + at;
        at += strlen(argv[i]) + 1;
    }
    (void)len;
    argv[argc] = NULL;
    // The child reports a failed `exec` through `report`, which closes
    // when the `exec` succeeds.
    int o[2] = {-1, -1}, e[2] = {-1, -1}, report[2] = {-1, -1};
    int code = 0;
    PITHY_OS_LOCK();
    if (pipe(o) != 0 || pipe(e) != 0 || pipe(report) != 0) {
        code = errno;
        goto fail;
    }
    if ((code = pithy_os_cloexec(report[1], false)) != 0) goto fail;
    fflush(stdout);
    fflush(stderr);
    pid_t child = fork();
    if (child < 0) {
        code = errno;
        goto fail;
    }
    if (child == 0) {
        int null = open("/dev/null", O_RDONLY);
        if (null < 0 || dup2(null, STDIN_FILENO) < 0 || dup2(o[1], STDOUT_FILENO) < 0 ||
            dup2(e[1], STDERR_FILENO) < 0 || (dir[0] && chdir(dir) != 0)) {
            int c = errno;
            (void)!write(report[1], &c, sizeof c);
            _exit(127);
        }
        execvp(argv[0], argv);
        int c = errno;
        (void)!write(report[1], &c, sizeof c);
        _exit(127);
    }
    close(o[1]);
    close(e[1]);
    close(report[1]);
    o[1] = e[1] = report[1] = -1;
    int c = 0;
    ssize_t r;
    while ((r = read(report[0], &c, sizeof c)) < 0 && errno == EINTR) {
    }
    close(report[0]);
    report[0] = -1;
    if (r == (ssize_t)sizeof c) {
        while (waitpid(child, NULL, 0) < 0 && errno == EINTR) {
        }
        code = c;
        goto fail;
    }
    if ((code = pithy_os_cloexec(o[0], true)) != 0 || (code = pithy_os_cloexec(e[0], true)) != 0) {
        kill(child, SIGKILL);
        while (waitpid(child, NULL, 0) < 0 && errno == EINTR) {
        }
        goto fail;
    }
    PITHY_OS_UNLOCK();
    free(argv);
    *pid = child;
    *out = o[0];
    *err = e[0];
    return 0;
fail:
    free(argv);
    for (int i = 0; i < 2; i++) {
        if (o[i] >= 0) close(o[i]);
        if (e[i] >= 0) close(e[i]);
        if (report[i] >= 0) close(report[i]);
    }
    PITHY_OS_UNLOCK();
    return code ? code : EIO;
}

// Runs a program as `pithy_os_spawn` starts it, but on this process's
// standard input, output and error, such as a terminal, and waits for it.
// Meanwhile this process ignores SIGINT and SIGQUIT, as `system` does, so
// that Ctrl+C reaches only the program. Sets `*status` to its exit status,
// or 128 plus the signal that ended it. Returns 0, or an `errno` code.
int32_t pithy_os_run_attached(const uint8_t *args, size_t len, int32_t argc, const char *dir, int32_t *status) {
    (void)len;
    char **argv = malloc(((size_t)argc + 1) * sizeof *argv);
    if (!argv) pithy_out_of_memory();
    size_t at = 0;
    for (int32_t i = 0; i < argc; i++) {
        argv[i] = (char *)args + at;
        at += strlen(argv[i]) + 1;
    }
    argv[argc] = NULL;
    int report[2];
    PITHY_OS_LOCK();
    if (pipe(report) != 0) {
        int e = errno;
        PITHY_OS_UNLOCK();
        free(argv);
        return e;
    }
    int code = pithy_os_cloexec(report[1], false);
    if (code != 0) {
        close(report[0]);
        close(report[1]);
        PITHY_OS_UNLOCK();
        free(argv);
        return code;
    }
    struct sigaction ignore = {0}, old_int, old_quit;
    ignore.sa_handler = SIG_IGN;
    sigemptyset(&ignore.sa_mask);
    sigaction(SIGINT, &ignore, &old_int);
    sigaction(SIGQUIT, &ignore, &old_quit);
    fflush(stdout);
    fflush(stderr);
    pid_t child = fork();
    if (child == 0) {
        sigaction(SIGINT, &old_int, NULL);
        sigaction(SIGQUIT, &old_quit, NULL);
        signal(SIGINT, SIG_DFL);
        signal(SIGQUIT, SIG_DFL);
        if (dir[0] && chdir(dir) != 0) {
            int c = errno;
            (void)!write(report[1], &c, sizeof c);
            _exit(127);
        }
        execvp(argv[0], argv);
        int c = errno;
        (void)!write(report[1], &c, sizeof c);
        _exit(127);
    }
    close(report[1]);
    if (child < 0) {
        code = errno;
        PITHY_OS_UNLOCK();
    } else {
        int c = 0;
        ssize_t r;
        while ((r = read(report[0], &c, sizeof c)) < 0 && errno == EINTR) {
        }
        PITHY_OS_UNLOCK();
        int st = pithy_os_wait(child);
        if (r == (ssize_t)sizeof c) {
            code = c;
        } else if (st < 0) {
            code = -st;
        } else {
            *status = st;
        }
    }
    close(report[0]);
    sigaction(SIGINT, &old_int, NULL);
    sigaction(SIGQUIT, &old_quit, NULL);
    free(argv);
    return code;
}

// Reads up to `cap` bytes. Returns how many, 0 at the end or when nothing
// is waiting, or minus an `errno` code; `*waiting` says which a 0 is. A flag
// rather than -EAGAIN, whose value differs between platforms (11 on Linux,
// 35 on macOS).
int64_t pithy_os_read_fd(int32_t fd, uint8_t *buf, int64_t cap, bool *waiting) {
    *waiting = false;
    for (;;) {
        ssize_t r = read(fd, buf, (size_t)cap);
        if (r >= 0) return r;
        if (errno == EAGAIN || errno == EWOULDBLOCK) {
            *waiting = true;
            return 0;
        }
        if (errno != EINTR) return -errno;
    }
}

// Writes all `n` bytes, waiting while the descriptor is full. Returns 0, or
// an `errno` code. What `print` and `write_stdout` have buffered for standard
// output or standard error goes first, so that the bytes come out in the
// order the program wrote them.
int32_t pithy_os_write_fd(int32_t fd, const uint8_t *buf, int64_t n) {
    if (fd == STDOUT_FILENO || fd == STDERR_FILENO) {
        fflush(stdout);
        fflush(stderr);
    }
    while (n > 0) {
        ssize_t r = write(fd, buf, (size_t)n);
        if (r < 0) {
            if (errno == EINTR) continue;
            if (errno == EAGAIN || errno == EWOULDBLOCK) {
                struct pollfd p = {.fd = fd, .events = POLLOUT};
                poll(&p, 1, -1);
                continue;
            }
            return errno;
        }
        buf += r;
        n -= r;
    }
    return 0;
}

int32_t pithy_os_close(int32_t fd) {
    return close(fd) == 0 ? 0 : errno;
}

// Waits for a process to end. Returns its exit status, 128 plus the signal
// that ended it, or minus an `errno` code.
int32_t pithy_os_wait(int32_t pid) {
    int status;
    while (waitpid(pid, &status, 0) < 0) {
        if (errno != EINTR) return -errno;
    }
    if (WIFEXITED(status)) return WEXITSTATUS(status);
    if (WIFSIGNALED(status)) return 128 + WTERMSIG(status);
    return -EIO;
}

int32_t pithy_os_kill(int32_t pid) {
    return kill(pid, SIGTERM) == 0 ? 0 : errno;
}

// Waits until one of the `n` descriptors in `fds` can be read or has hung
// up, or until `timeout_ms` passes, or for ever when it is negative. Sets
// `ready[i]` to whether each is ready. Returns how many are, 0 on a timeout
// or a signal, or minus an `errno` code.
int32_t pithy_os_poll(const int32_t *fds, int32_t n, bool *ready, int32_t timeout_ms) {
    struct pollfd small[16];
    struct pollfd *p = n <= 16 ? small : malloc((size_t)n * sizeof *p);
    if (!p) pithy_out_of_memory();
    for (int32_t i = 0; i < n; i++) {
        p[i].fd = fds[i];
        p[i].events = POLLIN;
        p[i].revents = 0;
    }
    int r = poll(p, (nfds_t)n, timeout_ms);
    int e = errno;
    for (int32_t i = 0; i < n; i++) ready[i] = r > 0 && (p[i].revents & (POLLIN | POLLHUP | POLLERR)) != 0;
    if (p != small) free(p);
    if (r < 0) return e == EINTR ? 0 : -e;
    return r;
}
