// The C side of the library in `os.pithy`: what needs a macro, a variable
// such as `errno` or `stdin`, or a loop that is simpler in C. The generated
// code includes it after `runtime.h` when a program calls one of these.
// Each returns plain data, and reports a failure as an `errno` code.

#include <errno.h>
#include <time.h>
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

// Reads a whole file into a buffer from `malloc`, which the caller frees.
// On failure, returns NULL with the error in `*err`.
uint8_t *pithy_os_read(const char *path, size_t *size, int32_t *err) {
    errno = 0;
    FILE *f = fopen(path, "rb");
    if (!f) {
        *err = errno ? errno : EIO;
        return NULL;
    }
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
        fclose(f);
        free(buf);
        return NULL;
    }
    fclose(f);
    *size = len;
    return buf;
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

int64_t pithy_os_clock(bool monotonic) {
    struct timespec ts;
    clock_gettime(monotonic ? CLOCK_MONOTONIC : CLOCK_REALTIME, &ts);
    return (int64_t)ts.tv_sec * 1000000000 + ts.tv_nsec;
}

void pithy_os_sleep_ms(int64_t ms) {
    if (ms <= 0) return;
    struct timespec ts = {.tv_sec = ms / 1000, .tv_nsec = (ms % 1000) * 1000000};
    while (nanosleep(&ts, &ts) != 0 && errno == EINTR) {
    }
}
