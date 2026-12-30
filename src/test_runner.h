// The C that runs the tests of a program built for `pithy test`. Each test
// runs in a process of its own, so that a trap, an assertion that fails
// included, ends only that test. Its output is shown only if it fails.
//
// Several tests run at once, and are shown in the order they are declared.
// How many is for `pithy test` to say, as it runs several of these programs
// at once: PITHY_TEST_TURNS names the socket that `src/turns.rs` listens on.
// A connection is a turn to run one test, given when a byte arrives and over
// when it closes. Without a socket, the tests run one at a time.
//
// When PITHY_TEST_RESULTS names a file, which `pithy test` does for the
// diagnostics log, each test that runs also writes a record there: `ok
// <name>\n`, or `FAIL <name> <signal or 0> <length>\n` and then that many
// bytes of the test's output. Both variables are cleared before any test
// runs, so the tests do not see them.
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <unistd.h>

struct pithy_test {
    enum { PITHY_TEST_WAITING, PITHY_TEST_RUNNING, PITHY_TEST_ENDED, PITHY_TEST_SKIPPED } state;
    pid_t pid;
    int out;  // what the test prints, read here
    int turn; // the connection that is its turn, or -1
    char *buf;
    size_t len, cap;
    int status;
};

// Asks for a turn, and returns the connection, or -1 when nobody gives any.
static int pithy_ask_turn(const char *path) {
    struct sockaddr_un addr = {.sun_family = AF_UNIX};
    if (!path || strlen(path) >= sizeof addr.sun_path) return -1;
    strcpy(addr.sun_path, path);
    int fd = socket(AF_UNIX, SOCK_STREAM, 0);
    if (fd < 0) return -1;
    // A program that a test runs must not keep the turn.
    fcntl(fd, F_SETFD, FD_CLOEXEC);
    if (connect(fd, (struct sockaddr *)&addr, sizeof addr) != 0) {
        close(fd);
        return -1;
    }
    return fd;
}

// Starts test `i`, the last of `tests` to start so far.
static bool pithy_start_test(struct pithy_test *tests, int i, void (*run)(void), int turn) {
    struct pithy_test *t = &tests[i];
    int fds[2];
    if (pipe(fds) != 0) {
        perror("pithy test: pipe");
        return false;
    }
    fcntl(fds[0], F_SETFD, FD_CLOEXEC);
    t->cap = 4096;
    t->buf = malloc(t->cap);
    if (!t->buf) pithy_out_of_memory();
    fflush(stderr);
    t->pid = fork();
    if (t->pid < 0) {
        perror("pithy test: fork");
        return false;
    }
    if (t->pid == 0) {
        // Another test's turn ends when every copy of its connection closes.
        for (int k = 0; k < i; k++) {
            if (tests[k].state != PITHY_TEST_RUNNING) continue;
            close(tests[k].out);
            if (tests[k].turn >= 0) close(tests[k].turn);
        }
        if (turn >= 0) close(turn);
        close(fds[0]);
        dup2(fds[1], STDOUT_FILENO);
        dup2(fds[1], STDERR_FILENO);
        close(fds[1]);
        run();
        fflush(stdout);
        _Exit(0);
    }
    close(fds[1]);
    t->out = fds[0];
    t->turn = turn;
    t->state = PITHY_TEST_RUNNING;
    return true;
}

// Reads some of what a running test printed, and ends its turn when there is
// no more.
static void pithy_read_test(struct pithy_test *t) {
    if (t->len == t->cap) {
        t->cap *= 2;
        t->buf = realloc(t->buf, t->cap);
        if (!t->buf) pithy_out_of_memory();
    }
    ssize_t r = read(t->out, t->buf + t->len, t->cap - t->len);
    if (r < 0 && errno == EINTR) return;
    if (r > 0) {
        t->len += (size_t)r;
        return;
    }
    close(t->out);
    while (waitpid(t->pid, &t->status, 0) < 0 && errno == EINTR) {
    }
    if (t->turn >= 0) close(t->turn);
    t->state = PITHY_TEST_ENDED;
}

// Shows how a test turned out, and returns whether it passed.
static bool pithy_show_test(const struct pithy_test *t, const char *name, FILE *results) {
    if (WIFEXITED(t->status) && WEXITSTATUS(t->status) == 0) {
        printf("ok    %s\n", name);
        if (results) fprintf(results, "ok %s\n", name);
        return true;
    }
    int sig = WIFSIGNALED(t->status) ? WTERMSIG(t->status) : 0;
    if (results) {
        fprintf(results, "FAIL %s %d %zu\n", name, sig, t->len);
        fwrite(t->buf, 1, t->len, results);
    }
    printf("FAIL  %s\n", name);
    // The output, indented, with a line break at its end.
    bool line_start = true;
    for (size_t k = 0; k < t->len; k++) {
        if (line_start) fputs("      ", stdout);
        putchar(t->buf[k]);
        line_start = t->buf[k] == '\n';
    }
    if (!line_start) putchar('\n');
    if (sig) printf("      killed by signal %d\n", sig);
    return false;
}

static int32_t pithy_run_tests(int n, const char *const *names, void (*const *runs)(void), const char *filter) {
    int passed = 0, failed = 0, skipped = 0;
    const char *results_path = getenv("PITHY_TEST_RESULTS");
    FILE *results = results_path && *results_path ? fopen(results_path, "wb") : NULL;
    unsetenv("PITHY_TEST_RESULTS");
    const char *turns_var = getenv("PITHY_TEST_TURNS");
    char *turns = turns_var ? strdup(turns_var) : NULL;
    unsetenv("PITHY_TEST_TURNS");

    // One more than there are, so that neither is empty.
    struct pithy_test *tests = calloc((size_t)n + 1, sizeof *tests);
    struct pollfd *polled = calloc((size_t)n + 1, sizeof *polled);
    if (!tests || !polled) pithy_out_of_memory();
    for (int i = 0; i < n; i++) {
        if (filter && !strstr(names[i], filter)) {
            tests[i].state = PITHY_TEST_SKIPPED;
            skipped++;
        }
    }
    // The first test not shown yet, the first not started, how many are
    // running, and the connection of a turn asked for and not given, or -1.
    int shown = 0, next = 0, running = 0, asked = -1;
    for (;;) {
        for (; shown < n && tests[shown].state >= PITHY_TEST_ENDED; shown++) {
            if (tests[shown].state == PITHY_TEST_SKIPPED) continue;
            if (pithy_show_test(&tests[shown], names[shown], results)) {
                passed++;
            } else {
                failed++;
            }
            free(tests[shown].buf);
        }
        // Empty before a fork, so that a test that exits through `exit` does
        // not write them a second time.
        fflush(stdout);
        if (results) fflush(results);
        if (shown == n) break;

        while (next < n && tests[next].state == PITHY_TEST_SKIPPED) next++;
        if (next < n && asked < 0) {
            asked = pithy_ask_turn(turns);
            if (asked < 0 && running == 0) {
                if (!pithy_start_test(tests, next, runs[next], -1)) return 2;
                next++;
                running++;
            }
        }
        nfds_t count = 0;
        for (int i = shown; i < next; i++) {
            if (tests[i].state == PITHY_TEST_RUNNING) polled[count++] = (struct pollfd){.fd = tests[i].out, .events = POLLIN};
        }
        if (asked >= 0) polled[count] = (struct pollfd){.fd = asked, .events = POLLIN};
        if (poll(polled, count + (asked >= 0), -1) < 0) {
            if (errno == EINTR) continue;
            perror("pithy test: poll");
            return 2;
        }
        bool answered = asked >= 0 && polled[count].revents;
        count = 0;
        for (int i = shown; i < next; i++) {
            if (tests[i].state != PITHY_TEST_RUNNING || !polled[count++].revents) continue;
            pithy_read_test(&tests[i]);
            if (tests[i].state == PITHY_TEST_ENDED) running--;
        }
        if (answered) {
            char byte;
            ssize_t r = read(asked, &byte, 1);
            if (r < 0 && errno == EINTR) continue;
            if (r == 1) {
                if (!pithy_start_test(tests, next, runs[next], asked)) return 2;
                next++;
                running++;
            } else {
                // Nobody gives turns any more.
                close(asked);
                free(turns);
                turns = NULL;
            }
            asked = -1;
        }
    }
    free(tests);
    free(polled);
    free(turns);
    if (results) fclose(results);
    printf("%d passed, %d failed", passed, failed);
    if (skipped) printf(", %d left out by the filter", skipped);
    printf("\n");
    return failed ? 1 : 0;
}
