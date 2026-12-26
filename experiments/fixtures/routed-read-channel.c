/* Sequential reads by the path that answers them. Every mode prints lines that
 * are compared with a native run, or with the numbers the test names. A test
 * build of the platform can force the order a mode needs; see
 * crates/umbra-platform-macos/src/read_witness.rs. No mode waits for time. A
 * test build tells a process to go on by setting its priority to 19; "handler"
 * is told so when its read was left waiting, which is then its result. */
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <spawn.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>
extern char **environ;
enum { SIZE = 1 << 17 };
static const char *file, *self;
static unsigned char want[SIZE];
static atomic_int total, wrong, ready, start_flag, hits, handler_bad, done_flag;
static int per_reader, shared_fd, handler_fd = -1;
static off_t handler_at;
#define SAY(...) do { printf("routed: " __VA_ARGS__); fflush(stdout); } while (0)
#define CHECK(x) do { if (!(x)) { SAY("line=%d errno=%d\n", __LINE__, errno); exit(1); } } while (0)

static void one(int fd, off_t *at) {
    unsigned char b[66];
    memset(b, 0xee, sizeof b);
    ssize_t n = read(fd, b + 1, 64);
    if (n != 64 || memcmp(b + 1, want + *at, 64) || b[0] != 0xee || b[65] != 0xee) wrong++;
    if (n > 0) *at += n;
    total++;
}
static void some(int fd, int n, off_t *at) { while (n--) one(fd, at); }
static void *reader(void *x) {
    int fd = open(file, O_RDONLY);
    off_t at = 0;
    ready++;
    while (!start_flag) sched_yield();
    some(fd, per_reader, &at);
    if (lseek(fd, 0, SEEK_CUR) != at) wrong++;
    close(fd);
    return x;
}
static void *forever(void *x) {
    int fd = open(file, O_RDONLY);
    off_t at = 0;
    while (!done_flag) {
        if (at + 64 > SIZE) CHECK(!(at = lseek(fd, 0, SEEK_SET)));
        one(fd, &at);
    }
    close(fd);
    return x;
}
static void *single(void *x) {
    off_t at = 0;
    one(shared_fd, &at);
    done_flag = 1;
    return x;
}
static void on_signal(int s) {
    (void)s;
    int saved = errno;
    hits++;
    if (handler_fd >= 0) {
        unsigned char b[64];
        if (read(handler_fd, b, 64) != 64 || memcmp(b, want + handler_at, 64)) handler_bad++;
    }
    errno = saved;
}
static void on_exit_signal(int s) { (void)s; _exit(6); }
static void on_child(int s) { (void)s; hits++; }
/* Asks the other process for one read, over pipes no call Umbra traces uses, and
 * waits for its word that the read returned. */
static int ask[2], told[2];
static pthread_t held_waiter;
static int unanswered, on_waiter;
static void on_child_waits(int s) {
    (void)s;
    if (hits) return;
    int saved = errno;
    char b;
    on_waiter = pthread_equal(pthread_self(), held_waiter);
    unanswered = write(ask[1], "a", 1) != 1;
    while (!unanswered && read(told[0], &b, 1) != 1) unanswered = getpriority(PRIO_PROCESS, 0) == 19;
    hits++;
    errno = saved;
}
static void *departs(void *x) {
    (void)x;
    while (getpriority(PRIO_PROCESS, 0) < 19) sched_yield();
    _exit(9);
}
static int launch(const char *mode) {
    char *a[] = {(char *)self, (char *)mode, (char *)file, 0};
    pid_t p;
    int st = 0;
    CHECK(!posix_spawn(&p, self, 0, 0, a, environ) && waitpid(p, &st, 0) == p);
    return WIFEXITED(st) ? WEXITSTATUS(st) : -1;
}
static pid_t child;
static int wait_status;
static void *waiter(void *x) {
    int st = 0;
    CHECK(waitpid(child, &st, 0) == child);
    wait_status = WEXITSTATUS(st);
    done_flag = 1;
    return x;
}

static void until_closed(int fd) {
    char b;
    while (read(fd, &b, 1) > 0) {
    }
}

static void answers(int fd) {
    unsigned char b[300];
    int alias = dup(fd), closed = dup(fd);
    CHECK(alias >= 0 && closed >= 0 && !close(closed));
    errno = 99;
    CHECK(read(fd, b, 100) == 100 && errno == 99 && !memcmp(b, want, 100));
    CHECK(read(alias, b, 0) == 0 && errno == 99);
    CHECK(read(alias, b, 1) == 1 && b[0] == want[100]);
    CHECK(pread(fd, b, 9, 3) == 9 && !memcmp(b, want + 3, 9));
    SAY("position=%lld\n", (long long)lseek(alias, 0, SEEK_CUR));
    CHECK(lseek(fd, SIZE - 70, SEEK_SET) == SIZE - 70);
    memset(b, 0xee, sizeof b);
    ssize_t tail = read(fd, b, sizeof b), end = read(fd, b + 70, 5);
    CHECK(!memcmp(b, want + SIZE - 70, 70) && b[70] == 0xee);
    SAY("tail=%zd end=%zd position=%lld\n", tail, end, (long long)lseek(fd, 0, SEEK_CUR));
    errno = 0;
    ssize_t bad = read(closed, b, 5);
    SAY("closed=%zd errno=%d\n", bad, errno);
    CHECK(!lseek(fd, 0, SEEK_SET));
    errno = 0;
    bad = read(fd, NULL, 5);
    SAY("null=%zd errno=%d\n", bad, errno);
    CHECK(!lseek(fd, 0, SEEK_SET));
    unsigned char *big = malloc(SIZE);
    for (off_t at = 0; at < SIZE;) {
        ssize_t n = read(fd, big + at, 65536);
        CHECK(n > 0);
        at += n;
    }
    SAY("whole=%d\n", memcmp(big, want, SIZE));
}

/* A read whose buffer meets a protected page `lead` bytes in. */
static void fault(int fd, off_t at, size_t lead, size_t len, int prot) {
    size_t page = getpagesize(), room = 3 * page;
    CHECK(lead <= room);
    unsigned char *p = mmap(0, room + 2 * page, PROT_READ | PROT_WRITE, MAP_ANON | MAP_PRIVATE, -1, 0);
    CHECK(p != MAP_FAILED);
    memset(p, 0xee, room + 2 * page);
    int alias = dup(fd);
    CHECK(lseek(fd, at, SEEK_SET) == at && !mprotect(p + room, page, prot));
    errno = 0;
    ssize_t n = read(fd, p + room - lead, len);
    int e = n < 0 ? errno : 0;
    CHECK(!mprotect(p + room, page, PROT_READ | PROT_WRITE));
    size_t prefix = 0;
    while (prefix < lead && p[room - lead + prefix] == want[at + prefix]) prefix++;
    int touched = 0;
    for (size_t i = room - lead + prefix; i < room + 2 * page; i++) touched += p[i] != 0xee;
    SAY("at=%lld lead=%zu len=%zu n=%zd errno=%d position=%lld alias=%lld touched=%d prefix=%zu\n", (long long)at, lead, len,
        n, e, (long long)lseek(fd, 0, SEEK_CUR), (long long)lseek(alias, 0, SEEK_CUR), touched, prefix);
    CHECK(!munmap(p, room + 2 * page) && !close(alias));
}

int main(int c, char **v) {
    CHECK(c >= 3);
    const char *m = v[1];
    self = v[0];
    file = v[2];
    for (size_t i = 0; i < SIZE; i++) want[i] = 1 + (i * 7 + i / 251) % 200;
    int fd = open(file, O_RDONLY);
    CHECK(fd >= 0);
    off_t at = 0;
    pthread_t t[100];
    if (!strcmp(m, "answers")) {
        answers(fd);
    } else if (!strcmp(m, "readers")) {
        int n = atoi(v[3]);
        per_reader = atoi(v[4]);
        CHECK(n <= 100);
        for (int i = 0; i < n; i++) CHECK(!pthread_create(&t[i], 0, reader, 0));
        while (ready < n) sched_yield();
        start_flag = 1;
        for (int i = 0; i < n; i++) pthread_join(t[i], 0);
        SAY("readers=%d reads=%d wrong=%d\n", n, total, wrong);
    } else if (!strcmp(m, "window")) {
        /* Windows open until the sibling's one read is answered. */
        shared_fd = fd;
        CHECK(!pthread_create(&t[0], 0, single, 0));
        int failed = 0;
        while (!done_flag) failed |= dup2(0, 173) != 173 || close(173);
        pthread_join(t[0], 0);
        SAY("window failed=%d reads=%d wrong=%d position=%lld\n", failed, total, wrong, (long long)lseek(fd, 0, SEEK_CUR));
    } else if (!strcmp(m, "owner")) {
        /* The handler reads while its own thread's window is open. */
        struct sigaction a = {.sa_handler = on_signal, .sa_flags = SA_RESTART};
        CHECK(!sigaction(SIGCHLD, &a, 0));
        handler_fd = open(file, O_RDONLY);
        some(fd, 5, &at);
        SAY("before wrong=%d\n", wrong);
        CHECK(dup2(0, 173) == 173);
        int r = close(173);
        SAY("owner close=%d hits=%d wrong=%d\n", r, hits, handler_bad);
    } else if (!strcmp(m, "stat")) {
        /* One process's path stats against a fresh child image's reads. With a
         * fourth argument the child reads nothing until its priority is 19,
         * which a test build does once the parent's return window is open. */
        char *a[] = {v[0], c > 3 ? "leaf-held" : "leaf", v[2], "400", 0};
        CHECK(!posix_spawn(&child, v[0], 0, 0, a, environ));
        int st = 0, bad = 0;
        struct stat s;
        pid_t got;
        while (!(got = waitpid(child, &st, WNOHANG))) bad += fstatat(AT_FDCWD, file, &s, 0) || s.st_size != SIZE;
        SAY("stat wrong=%d child=%d status=%d\n", bad, got == child, WEXITSTATUS(st));
    } else if (!strcmp(m, "parked") || !strcmp(m, "notice")) {
        int notice = m[0] == 'n', p[2], q[2];
        CHECK(!pipe(p) && !pipe(q));
        struct sigaction a = {.sa_handler = on_child, .sa_flags = SA_RESTART};
        if (notice) CHECK(!sigaction(SIGCHLD, &a, 0));
        child = fork();
        if (!child) { close(p[1]); close(q[1]); until_closed(p[0]); _exit(7); }
        pid_t other = 0;
        if (notice && !(other = fork())) {
            close(p[1]);
            close(q[1]);
            /* With a fourth argument, a test build says when to end. */
            while (c > 3 && getpriority(PRIO_PROCESS, 0) < 19) sched_yield();
            until_closed(q[0]);
            _exit(8);
        }
        CHECK(!pthread_create(&t[0], 0, waiter, 0));
        some(fd, 100, &at);
        if (notice) {
            close(q[1]);
            /* The other child's end runs the handler on the held waiter. */
            while (!hits) { if (at + 64 > SIZE) CHECK(!(at = lseek(fd, 0, SEEK_SET))); one(fd, &at); }
        }
        int early = done_flag;
        close(p[1]);
        while (!done_flag) { if (at + 64 > SIZE) CHECK(!(at = lseek(fd, 0, SEEK_SET))); one(fd, &at); }
        pthread_join(t[0], 0);
        int st = 0;
        if (notice) CHECK(waitpid(other, &st, 0) == other);
        SAY("%s early=%d wrong=%d status=%d other=%d position=%d\n", m, early, wrong, wait_status, WEXITSTATUS(st),
            lseek(fd, 0, SEEK_CUR) == at);
    } else if (!strcmp(m, "handler")) {
        /* A child handler waits for a read of another process, a fresh image with
         * its own page. It runs on the held waiter. With "call" it runs in the window
         * of a close, where a test build sends the signal, and with "running" on the
         * first thread, which does not wait. */
        int q[2], st = 0, running = c > 3 && !strcmp(v[3], "running");
        CHECK(!pipe(ask) && !pipe(told) && !pipe(q) && !fcntl(told[0], F_SETFL, O_NONBLOCK));
        struct sigaction a = {.sa_handler = on_child_waits, .sa_flags = SA_RESTART};
        CHECK(!sigaction(SIGCHLD, &a, 0));
        int fds[] = {ask[0], told[1], ask[1], q[1]};
        char ends[4][12];
        for (int i = 0; i < 4; i++) snprintf(ends[i], sizeof ends[i], "%d", fds[i]);
        char *args[] = {v[0], "asked", v[2], ends[0], ends[1], ends[2], ends[3], 0};
        CHECK(!posix_spawn(&child, v[0], 0, 0, args, environ));
        if (c > 3 && !running) {
            some(fd, 5, &at);
            int r = dup2(0, 173) != 173 || close(173);
            if (!hits) raise(SIGCHLD);
            close(ask[1]);
            CHECK(waitpid(child, &st, 0) == child);
            SAY("handler close=%d unanswered=%d wrong=%d status=%d\n", r, unanswered, wrong, WEXITSTATUS(st));
            return 0;
        }
        pid_t other = fork();
        if (!other) { char b; close(ask[1]); close(q[1]); _exit(read(q[0], &b, 1) == 1 ? 8 : 95); }
        CHECK(!pthread_create(&held_waiter, 0, waiter, 0));
        /* The signal goes to a thread that does not block it. */
        sigset_t end;
        CHECK(!sigemptyset(&end) && !sigaddset(&end, SIGCHLD));
        if (!running) CHECK(!pthread_sigmask(SIG_BLOCK, &end, 0));
        some(fd, 100, &at);
        /* No traced call from here, so the signal meets no window but the wait's. */
        CHECK(write(q[1], "e", 1) == 1);
        while (!hits) sched_yield();
        close(ask[1]);
        pthread_join(held_waiter, 0);
        CHECK(waitpid(other, &st, 0) == other);
        SAY("handler unanswered=%d wrong=%d status=%d other=%d\n", unanswered, wrong, wait_status, WEXITSTATUS(st));
        printf("note: handler on waiter=%d\n", on_waiter);
    } else if (!strcmp(m, "asked")) {
        char b;
        close(atoi(v[5]));
        close(atoi(v[6]));
        /* Ends without the read if the asking process is gone. */
        if (read(atoi(v[3]), &b, 1) != 1) return 95;
        one(fd, &at);
        CHECK(write(atoi(v[4]), "t", 1) == 1);
        until_closed(atoi(v[3]));
        return wrong ? 96 : 11;
    } else if (!strcmp(m, "signal")) {
        /* v[3]: restart. v[4]: 1 when no test build sends the signal. A signal
         * during a native regular-file read runs its handler as it returns. */
        struct sigaction a = {.sa_handler = on_signal, .sa_flags = atoi(v[3]) ? SA_RESTART : 0};
        CHECK(!sigaction(SIGUSR1, &a, 0));
        handler_fd = fd;
        handler_at = 77;
        unsigned char b[80];
        sigset_t before, after;
        sigprocmask(SIG_BLOCK, 0, &before);
        errno = 99;
        ssize_t n = read(fd, b, 77);
        int e = errno;
        if (atoi(v[4])) raise(SIGUSR1);
        int at_return = hits;
        sigprocmask(SIG_BLOCK, 0, &after);
        SAY("signal restart=%s n=%zd errno=%d bytes=%d hits=%d handler_wrong=%d mask=%d position=%lld\n", v[3], n, e,
            memcmp(b, want, 77), at_return, handler_bad, memcmp(&before, &after, sizeof before), (long long)lseek(fd, 0, SEEK_CUR));
    } else if (!strcmp(m, "images")) {
        some(fd, 20, &at);
        pid_t k = fork();
        if (!k) {
            some(fd, 10, &at);
            if (wrong) _exit(99);
            execl(v[0], v[0], "leaf", v[2], "15", (char *)0);
            _exit(98);
        }
        int st = 0;
        CHECK(waitpid(k, &st, 0) == k);
        int spawned = launch("leaf15");
        int x = execl("/nonexistent/image", "image", (char *)0), e = errno;
        CHECK((at = lseek(fd, 0, SEEK_CUR)) == 30 * 64);
        some(fd, 20, &at);
        SAY("images forked=%d spawned=%d exec=%d errno=%d wrong=%d position=%lld\n", WEXITSTATUS(st), spawned, x, e, wrong,
            (long long)lseek(fd, 0, SEEK_CUR));
    } else if (!strcmp(m, "busy")) {
        for (int i = 0; i < 4; i++) CHECK(!pthread_create(&t[i], 0, forever, 0));
        while (total < 40) sched_yield();
        int good = 0;
        for (int i = 0; i < 4; i++) good += launch("leaf15") == 11;
        int mark = total;
        while (total < mark + 40) sched_yield();
        int x = execl("/nonexistent/image", "image", (char *)0), e = errno;
        SAY("busy spawned=%d exec=%d errno=%d wrong=%d\n", good, x, e, wrong);
        execl(v[0], v[0], "leaf", v[2], "15", (char *)0);
        return 97;
    } else if (!strncmp(m, "leaf", 4)) {
        if (!strcmp(m, "leaf-held")) while (getpriority(PRIO_PROCESS, 0) < 19) sched_yield();
        some(fd, c > 3 ? atoi(v[3]) : 15, &at);
        SAY("leaf reads=%d wrong=%d\n", total, wrong);
        return wrong ? 96 : 11;
    } else if (!strcmp(m, "exit")) {
        /* The test build sends SIGUSR1 once all four readers wait. */
        struct sigaction a = {.sa_handler = on_exit_signal};
        CHECK(!sigaction(SIGUSR1, &a, 0));
        for (int i = 0; i < 4; i++) CHECK(!pthread_create(&t[i], 0, forever, 0));
        if (c > 3) { while (total < 40) sched_yield(); _exit(6); }
        while (total < 400) sched_yield();
        _exit(95);
    } else if (!strcmp(m, "numbers")) {
        some(fd, 5, &at);
        int d = dup(0), p[2], o = open(file, O_RDONLY);
        CHECK(!pipe(p));
        SAY("numbers open=%d dup=%d pipe=%d,%d next=%d\n", fd, d, p[0], p[1], o);
        for (int i = 3; i < 64; i++) close(i);
        some(fd, 5, &at);
        int high = dup2(0, 4095);
        some(fd, 5, &at);
        d = dup(0);
        CHECK(!pipe(p));
        int again = open(file, O_RDONLY);
        SAY("numbers dup2=%d dup=%d pipe=%d,%d next=%d wrong=%d\n", high, d, p[0], p[1], again, wrong);
    } else if (!strcmp(m, "faults")) {
        size_t page = getpagesize();
        fault(fd, 1, 0, 4097, PROT_READ);
        fault(fd, 1, 2048, 4097, PROT_NONE);
        fault(fd, 1, 2050, 4097, PROT_READ);
        fault(fd, 5, 1001, 9000, PROT_READ);
        fault(fd, 1, page - 1, page + 9, PROT_READ);
        fault(fd, 1, page + 7, page + 900, PROT_READ);
        fault(fd, 3 * page - 10, 2 * page + 21, 3 * page, PROT_NONE);
        some(fd, 0, &at);
    } else if (!strcmp(m, "lost")) {
        /* The test build removes the buffer's second page once this read is accepted. */
        size_t page = getpagesize();
        unsigned char *p = mmap(0, 2 * page, PROT_READ | PROT_WRITE, MAP_ANON | MAP_PRIVATE, -1, 0);
        CHECK(p != MAP_FAILED);
        errno = 0;
        ssize_t n = read(fd, p, page + 78);
        SAY("lost n=%zd errno=%d prefix=%d position=%lld\n", n, n < 0 ? errno : 0, memcmp(p, want, page),
            (long long)lseek(fd, 0, SEEK_CUR));
    } else if (!strcmp(m, "departed")) {
        /* The test build releases the exit once this read is accepted, or once
         * its bytes are written. With a fourth argument it is at the file's end. */
        if (c > 3) CHECK(lseek(fd, 0, SEEK_END) == SIZE);
        CHECK(!pthread_create(&t[0], 0, departs, 0));
        some(fd, 1, &at);
        return 93;
    } else if (!strcmp(m, "hole")) {
        /* Two processes share the page before the hole. The parent reads across
         * it or, with a fourth argument, the forked child, which has no slot page. */
        size_t page = getpagesize();
        unsigned char *p = mmap(0, 2 * page, PROT_READ | PROT_WRITE, MAP_ANON | MAP_SHARED, -1, 0);
        CHECK(p != MAP_FAILED && !munmap(p + page, page));
        memset(p, 0xee, page);
        SAY("hole next\n");
        pid_t k = fork();
        if (!k && c == 3) for (;;) pause();
        if (k && c > 3) return waitpid(k, 0, 0) != k;
        ssize_t n = read(fd, p + page - 10, 100);
        SAY("hole n=%zd errno=%d\n", n, errno);
        if (k) CHECK(!kill(k, SIGKILL));
    } else {
        return 94;
    }
    return 0;
}
