// Force the child to depend on a sibling of the wait4 caller. In routed
// tests only the platform can release the sibling, after saving each owner.
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <spawn.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

#define CHECK(x) do { if (!(x)) { \
    fprintf(stderr, "routed: failure line=%d errno=%d\n", __LINE__, errno); \
    _exit(42); } } while (0)

extern char **environ;
static int gate[2], ack[2], fd;
static const char *path, *mode;
static volatile sig_atomic_t calls;
static _Thread_local volatile sig_atomic_t sibling, seen;
static pid_t child, (*wait_call)(pid_t, int *, int, struct rusage *);
static atomic_int wins, losses;
// The status and release words are distinct, including for competing waits.
struct slot { int status; atomic_int release; int pipe_fd; };
static struct slot slots[2];
static int owners, files;

static void handler(int sig) {
    calls++;
    if (sig == SIGUSR1) seen = sibling;
}

static void *worker(void *arg) {
    sibling = 1;
    for (int i = 0; i < owners; i++)
        while (!atomic_load(&slots[i].release)) {}
    if (!strcmp(mode, "change")) {
        CHECK(signal(SIGCHLD, handler) != SIG_ERR);
        fprintf(stderr, "routed: sibling changed\n");
    }
    if (files) {
        CHECK(!pthread_kill(pthread_self(), SIGUSR1));
        CHECK(calls == 1 && seen == 1);
        fprintf(stderr, "routed: handler sibling=1 count=1\n");
        CHECK(write(fd, "AB", 2) == 2);
        CHECK(!close(gate[0]));
        fprintf(stderr, "routed: pipe read end closed after AB\n");
    }
    CHECK(write(gate[1], "!", 1) == 1);
    if (files) {
        char b[4];
        CHECK(read(ack[0], b, 1) == 1);
        CHECK(write(fd, "D", 1) == 1);
        CHECK(!close(fd));
        CHECK(read(fd, b, 1) == -1 && errno == EBADF);
        int f = open(path, O_RDONLY);
        CHECK(f >= 0 && read(f, b, 4) == 4 && !memcmp(b, "ABCD", 4));
        CHECK(!close(f));
        fprintf(stderr, "routed: sibling AB D close EBADF reopen ABCD fd=%d\n", fd);
        CHECK(write(gate[1], "!", 1) == 1);
    }
    return arg;
}

static void *waiter(void *arg) {
    struct slot *slot = arg;
    errno = 0;
    pid_t got = wait_call(child, &slot->status, 0, NULL);
    int err = errno;
    fprintf(stderr, "routed: wanted=%d wait=%d status=%d errno=%d\n",
            child, got, slot->status, err);
    if (got == child && slot->status == 9472) wins++;
    else if (got == -1 && err == ECHILD) losses++;
    else CHECK(0);
    return NULL;
}

int main(int argc, char **v) {
    alarm(50);
    path = v[argc - 1];
    sigset_t set;
    sigemptyset(&set);
    sigaddset(&set, SIGUSR2);
    if (argc == 7) {
        char b[4];
        int r = atoi(v[2]), a = atoi(v[3]), f = atoi(v[4]);
        if (!strcmp(v[1], "single")) {
            int sig;
            CHECK(!sigwait(&set, &sig) && sig == SIGUSR2);
            return 37;
        }
        if (!strcmp(v[1], "spawn")) {
            CHECK(read(r, b, 1) == 1);
            if (f < 0) return 37;
            v[1] = "exec";
            execve(v[0], v, environ);
            CHECK(0);
        }
        CHECK(write(f, "C", 1) == 1 && !close(f));
        CHECK(write(a, "!", 1) == 1 && read(r, b, 1) == 1);
        int g = open(path, O_RDONLY);
        CHECK(g >= 0 && read(g, b, 4) == 4 && !memcmp(b, "ABCD", 4));
        CHECK(!close(g));
        fprintf(stderr, "routed: exec inherited C reopen ABCD\n");
        return 37;
    }
    mode = v[2];
    int single = !strcmp(mode, "single");
    int ignored = !strcmp(mode, "ignored"), no_wait = !strcmp(mode, "nocldwait");
    owners = !strcmp(mode, "competing") ? 2 : 1;
    files = owners == 2 || !strcmp(mode, "exec_reply");
    if (single) CHECK(!pthread_sigmask(SIG_BLOCK, &set, NULL));
    CHECK(signal(SIGUSR1, handler) != SIG_ERR);
    CHECK(signal(SIGCHLD, ignored ? SIG_IGN : !strcmp(mode, "caught") ? handler : SIG_DFL) != SIG_ERR);
    if (no_wait) {
        struct sigaction action = {0};
        action.sa_flags = SA_NOCLDWAIT;
        CHECK(!sigaction(SIGCHLD, &action, NULL));
    }
    CHECK(!pipe(gate) && !pipe(ack));
    fd = files ? open(path, O_CREAT | O_EXCL | O_RDWR, 0600) : -1;
    CHECK(!files || fd >= 0);
    pthread_t t, other;
    for (int i = 0; i < owners; i++) slots[i].pipe_fd = gate[0];
    if (!single) CHECK(!pthread_create(&t, NULL, worker, NULL));
    char r[16], a[16], f[16];
    sprintf(r, "%d", gate[0]); sprintf(a, "%d", ack[1]); sprintf(f, "%d", fd);
    char *args[] = {v[0], single ? "single" : "spawn", r, a, f, "child", (char *)path, NULL};
    CHECK(!posix_spawn(&child, v[0], NULL, NULL, args, environ));
    wait_call = dlsym(RTLD_DEFAULT, "__wait4");
    CHECK(wait_call);
    if (owners == 2) CHECK(!pthread_create(&other, NULL, waiter, &slots[1]));
    fprintf(stderr, "routed: waiting child=%d fd=%d\n", child, fd);
    if (!strcmp(v[1], "native")) {
        if (single) CHECK(!kill(child, SIGUSR2));
        for (int i = 0; i < owners; i++) atomic_store(&slots[i].release, 1);
    }
    waiter(&slots[0]);
    if (owners == 2) CHECK(!pthread_join(other, NULL));
    if (!single) CHECK(!pthread_join(t, NULL));
    fprintf(stderr, "routed: wins=%d losses=%d handler=%d\n", wins, losses, calls);
    CHECK(wins == !(ignored || no_wait) && losses == owners - wins);
    CHECK(calls == (files || !strcmp(mode, "caught") || !strcmp(mode, "change")));
    CHECK(wait_call(child, NULL, 0, NULL) == -1 && errno == ECHILD);
    fprintf(stderr, "routed: finished ECHILD\n");
    return 0;
}
