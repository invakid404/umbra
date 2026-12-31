// Check program for appends and descriptor copies on routed files (#161).
// Usage: umbra-routed-append <case> <folder>
//
// Prints one "routed:" line per step: the call's return, errno and the
// descriptor's offset after it, then the file's final bytes. It judges nothing:
// umbra-routed-append.expected holds what each case prints natively, and names
// each case where a routed run differs. Every order between processes is forced
// by acknowledgement over pipes; there are no timers. Local files only. With
// UMBRA_STORED_PORT set, the sync cases connect to that loopback port after the
// first fsync and wait for one byte, so that a test can read the store.
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <netinet/in.h>
#include <poll.h>
#include <pthread.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/attr.h>
#include <sys/filio.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/time.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <unistd.h>

static char path[1100];
extern int fdatasync(int);
static const char *name;
extern char **environ;

static void say(const char *step, long result, int code, long offset) {
    char line[256];
    int n = snprintf(line, sizeof line, "routed: %s %s ret=%ld errno=%d off=%ld\n", name, step,
                     result, result < 0 ? code : 0, offset);
    (void)!write(1, line, (size_t)n);
}
static long at(int fd) {
    int saved = errno;
    long o = (long)lseek(fd, 0, SEEK_CUR);
    if (o < 0)
        o = -errno;
    errno = saved;
    return o;
}
static long step(const char *what, int fd, long result) {
    int code = errno;
    say(what, result, code, at(fd));
    return result;
}
#define STEP(what, fd, call) (errno = 0, step(what, fd, (long)(call)))
#define PUT(what, fd, text) STEP(what, fd, write(fd, text, strlen(text)))

static int must_open(int flags) {
    errno = 0;
    int fd = open(path, flags, 0644);
    say("open", fd < 0 ? -1 : 0, errno, fd < 0 ? -1 : at(fd));
    if (fd < 0)
        exit(3);
    return fd;
}
static void seed(const char *text) {
    int fd = open(path, O_CREAT | O_EXCL | O_WRONLY, 0644);
    if (fd < 0 || write(fd, text, strlen(text)) != (ssize_t)strlen(text) || close(fd)) {
        perror("routed: seed");
        exit(2);
    }
}
static void final_bytes(void) {
    int fd = open(path, O_RDONLY);
    if (fd < 0) {
        say("final-open", -1, errno, -1);
        return;
    }
    static char data[260 << 20];
    size_t have = 0;
    ssize_t n;
    while ((n = read(fd, data + have, sizeof data - have)) > 0)
        have += (size_t)n;
    if (n < 0)
        say("final-read", -1, errno, (long)have);
    close(fd);
    unsigned long long sum = 1469598103934665603ULL;
    for (size_t i = 0; i < have; i++)
        sum = (sum ^ (unsigned char)data[i]) * 1099511628211ULL;
    char line[1400];
    int k =
        snprintf(line, sizeof line, "routed: %s final len=%zu fnv=%016llx bytes=", name, have, sum);
    for (size_t i = 0; i < have && i < 300 && have <= 300; i++) {
        unsigned char c = (unsigned char)data[i];
        k += c == '\n'           ? snprintf(line + k, 3, "|")
             : c < 32 || c > 126 ? snprintf(line + k, 5, "\\x%02x", c)
                                 : snprintf(line + k, 2, "%c", c);
    }
    line[k++] = '\n';
    (void)!write(1, line, (size_t)k);
}
static int reap(pid_t pid) {
    int s = 0;
    if (waitpid(pid, &s, 0) < 0)
        return -1;
    return WIFEXITED(s) ? WEXITSTATUS(s) : 100 + WTERMSIG(s);
}
static void flag_line(const char *what, int fd) {
    errno = 0;
    int f = fcntl(fd, F_GETFL);
    say(what, f < 0 ? -1 : (f & (O_ACCMODE | O_APPEND | O_NONBLOCK)), errno, at(fd));
}

// ---- several writers, one command at a time ----
struct answer {
    long result;
    int code;
    long offset;
};
struct peer {
    int go, back;
    pid_t pid;
};
static void put_all(int fd, const void *p, size_t n) {
    if (write(fd, p, n) != (ssize_t)n)
        _exit(9);
}
static int get_all(int fd, void *p, size_t n) {
    size_t h = 0;
    while (h < n) {
        ssize_t r = read(fd, (char *)p + h, n - h);
        if (r <= 0)
            return 0;
        h += (size_t)r;
    }
    return 1;
}

// A peer opens its own descriptor (or uses `shared`), acknowledges, then does one
// operation per command byte and acknowledges each: w write a record, o write at
// offset 0, e write past the end, t truncate to 4, b a 1.5 MiB record.
static struct peer start_peer(int id, int flags, int shared) {
    int down[2], up[2];
    if (pipe(down) || pipe(up))
        exit(2);
    pid_t pid = fork();
    if (pid < 0)
        exit(2);
    if (pid == 0) {
        close(down[1]);
        close(up[0]);
        struct answer a = {0, 0, 0};
        int fd = shared >= 0 ? shared : open(path, flags, 0644);
        a.result = fd < 0 ? -1 : 0;
        a.code = errno;
        a.offset = fd < 0 ? -1 : at(fd);
        put_all(up[1], &a, sizeof a);
        char c;
        int turn = 0;
        while (get_all(down[0], &c, 1)) {
            char rec[32];
            snprintf(rec, sizeof rec, "p%d-%d\n", id, turn++);
            errno = 0;
            if (c == 'w')
                a.result = write(fd, rec, strlen(rec));
            else if (c == 'o') {
                lseek(fd, 0, SEEK_SET);
                a.result = write(fd, "XX", 2);
            } else if (c == 'e') {
                lseek(fd, 40, SEEK_SET);
                a.result = write(fd, "far\n", 4);
            } else if (c == 't')
                a.result = truncate(path, 4);
            else if (c == 'f')
                a.result = ftruncate(fd, 4);
            else if (c == 'b') {
                size_t n = 3 << 19;
                char *big = malloc(n);
                memset(big, 'a' + id, n);
                big[n - 1] = '\n';
                a.result = write(fd, big, n);
                int kept = errno;
                free(big);
                errno = kept;
            }
            a.code = errno;
            a.offset = at(fd);
            put_all(up[1], &a, sizeof a);
        }
        _exit(0);
    }
    close(down[0]);
    close(up[1]);
    fcntl(down[1], F_SETFD, FD_CLOEXEC);
    fcntl(up[0], F_SETFD, FD_CLOEXEC);
    struct peer p = {down[1], up[0], pid};
    struct answer a;
    if (!get_all(p.back, &a, sizeof a)) {
        printf("routed: %s peer%d gone\n", name, id);
        fflush(stdout);
        exit(4);
    }
    char what[32];
    snprintf(what, sizeof what, "peer%d-open", id);
    say(what, a.result, a.code, a.offset);
    return p;
}
static void order(struct peer *peers, int count, const char *script) { // pairs: digit, command
    for (; script[0] && script[1]; script += 2) {
        int id = script[0] - '0';
        struct answer a;
        put_all(peers[id].go, script + 1, 1);
        if (!get_all(peers[id].back, &a, sizeof a)) {
            printf("routed: %s peer%d gone\n", name, id);
            fflush(stdout);
            exit(4);
        }
        char what[32];
        snprintf(what, sizeof what, "peer%d-%c", id, script[1]);
        say(what, a.result, a.code, a.offset);
    }
    for (int i = 0; i < count; i++)
        close(peers[i].go);
    for (int i = 0; i < count; i++) {
        int s = reap(peers[i].pid);
        if (s) {
            printf("routed: %s peer%d exit=%d\n", name, i, s);
            fflush(stdout);
        }
    }
}
static void writers(int count, const char *script, int other_flags) {
    struct peer peers[8];
    seed("base\n");
    for (int i = 0; i < count; i++)
        peers[i] =
            start_peer(i, i == 1 && other_flags >= 0 ? other_flags : O_WRONLY | O_APPEND, -1);
    order(peers, count, script);
    final_bytes();
}
// Eight writers released together: the order is free, so only order-free facts print.
static void together(void) {
    int gate[2], ready[2];
    pid_t pid[8];
    seed("base\n");
    if (pipe(gate) || pipe(ready))
        exit(2);
    for (int i = 0; i < 8; i++)
        if ((pid[i] = fork()) == 0) {
            close(gate[1]);
            int fd = open(path, O_WRONLY | O_APPEND);
            char c = fd < 0 ? 'n' : 'y';
            put_all(ready[1], &c, 1);
            (void)!read(gate[0], &c, 1); // returns 0 for every child when the parent closes
            for (int k = 0; k < 10; k++) {
                char rec[16];
                snprintf(rec, sizeof rec, "w%d-%02d#\n", i, k);
                if (write(fd, rec, 7) != 7)
                    _exit(5);
            }
            _exit(0);
        }
    close(gate[0]);
    for (int i = 0; i < 8; i++) {
        char c;
        if (!get_all(ready[0], &c, 1))
            exit(4);
    }
    close(gate[1]);
    int bad = 0;
    for (int i = 0; i < 8; i++)
        bad += reap(pid[i]) != 0;
    static char data[4096];
    int fd = open(path, O_RDONLY);
    ssize_t n = read(fd, data, sizeof data);
    int whole = 0, ordered = 1, next[8] = {0};
    for (ssize_t i = 5; i + 7 <= n; i += 7) {
        int w = data[i + 1] - '0', k = (data[i + 3] - '0') * 10 + data[i + 4] - '0';
        if (data[i] == 'w' && data[i + 5] == '#' && data[i + 6] == '\n' && w >= 0 && w < 8) {
            whole++;
            if (next[w]++ != k)
                ordered = 0;
        }
    }
    printf("routed: %s bad-exits=%d len=%zd whole=%d each-in-order=%d\n", name, bad, n, whole,
           ordered);
    fflush(stdout);
}

static void raw_flags(const char *what, int fd) {
    errno = 0;
    int f = fcntl(fd, F_GETFL);
    char line[160];
    int n = snprintf(line, sizeof line, "routed: %s %s getfl=0x%x errno=%d\n", name, what, f,
                     f < 0 ? errno : 0);
    (void)!write(1, line, (size_t)n);
}
static void one_flag(const char *what, int flags) {
    errno = 0;
    int fd = open(path, flags, 0644);
    if (fd < 0) {
        say(what, -1, errno, -1);
        return;
    }
    char line[64];
    snprintf(line, sizeof line, "%s-fresh", what);
    raw_flags(line, fd);
    if (flags & (O_WRONLY | O_RDWR)) {
        snprintf(line, sizeof line, "%s-write", what);
        STEP(line, fd, write(fd, "x", 1));
        snprintf(line, sizeof line, "%s-written", what);
        raw_flags(line, fd);
    }
    close(fd);
}
static void getfl_raw(int odd) {
    seed("base\n");
    if (odd) {
        one_flag("evtonly", O_EVTONLY);
        one_flag("shlock", O_RDONLY | O_SHLOCK);
        return;
    }
    one_flag("rdonly", O_RDONLY);
    one_flag("wronly", O_WRONLY);
    one_flag("rdwr", O_RDWR);
    one_flag("append", O_WRONLY | O_APPEND);
    one_flag("trunc", O_WRONLY | O_TRUNC);
    one_flag("creat", O_WRONLY | O_CREAT | O_CLOEXEC);
    one_flag("nonblock", O_WRONLY | O_NONBLOCK);
    one_flag("sync", O_WRONLY | O_SYNC);
    one_flag("dsync", O_WRONLY | O_DSYNC);
    one_flag("rdonly-append", O_RDONLY | O_APPEND);
    int fd = open(path, O_WRONLY),
        sets[] = {O_APPEND, O_NONBLOCK,        O_SYNC,     O_DSYNC, O_ASYNC,
                  O_RDWR,   O_TRUNC | O_CREAT, 0x7fffffff, 0};
    for (unsigned i = 0; i < sizeof sets / sizeof *sets; i++) {
        char w[32];
        snprintf(w, sizeof w, "set-0x%x", sets[i]);
        STEP(w, fd, fcntl(fd, F_SETFL, sets[i]));
        raw_flags(w, fd);
    }
    STEP("zero-write", fd, write(fd, "", 0));
    raw_flags("after-zero", fd);
    STEP("pwrite", fd, pwrite(fd, "P", 1, 0));
    raw_flags("after-pwrite", fd);
    int cut = open(path, O_WRONLY);
    STEP("ftruncate", cut, ftruncate(cut, 1));
    raw_flags("after-ftruncate", cut);
}
static void copies(void) { // numbers relative to the request, so a virtual range can be compared
    seed("base\n");
    int fd = must_open(O_WRONLY | O_APPEND);
    struct rlimit lim;
    getrlimit(RLIMIT_NOFILE, &lim);
    int a = fcntl(fd, F_DUPFD, 100), b = fcntl(fd, F_DUPFD, 100),
        c = fcntl(fd, F_DUPFD_CLOEXEC, 100), d = dup(fd);
    int top = a;
    say("min100-at-least", a >= 100, 0, -1);
    say("next", b - a, 0, -1);
    say("cloexec-next", c - b, 0, -1);
    (void)top;
    if (a >= 0 && fcntl(b, F_GETFD) >= 0) {
        int e = fcntl(fd, F_DUPFD,
                      b + 5 > (int)lim.rlim_cur && b < (int)lim.rlim_cur ? 0
                      : b < (int)lim.rlim_cur                            ? b + 5
                                                                         : 0);
        say("copy-ok", e >= 0, errno, -1);
    }
    say("getfd-dupfd", fcntl(a, F_GETFD), errno, -1);
    say("getfd-cloexec", fcntl(c, F_GETFD), errno, -1);
    say("getfd-dup", fcntl(d, F_GETFD), errno, -1);
    STEP("min-negative", fd, fcntl(fd, F_DUPFD, -1));
    STEP("min-limit", fd,
         fcntl(fd, F_DUPFD, (int)(lim.rlim_cur > INT_MAX ? INT_MAX : lim.rlim_cur)));
    STEP("bad-fd", fd, fcntl(-1, F_DUPFD, 0));
    STEP("closed-fd", fd, fcntl(d + 700, F_GETFL));
}
static void edges(void) { // error order of the calls that take more than one bad argument
    seed("base\n");
    int w = must_open(O_WRONLY | O_APPEND), r = open(path, O_RDONLY);
    char *bad = mmap(0, 0x8000, PROT_READ | PROT_WRITE, MAP_ANON | MAP_PRIVATE, -1, 0);
    memset(bad, 'g', 0x4000);
    mprotect(bad + 0x4000, 0x4000, PROT_NONE);
    STEP("pwrite-rdonly-neg", w, pwrite(r, "x", 1, -1));
    STEP("pwrite-rdonly", w, pwrite(r, "x", 1, 0));
    STEP("pwrite-closed-neg", w, pwrite(9999, "x", 1, -1));
    STEP("pwrite-zero-neg", w, pwrite(w, "x", 0, -1));
    STEP("pwrite-zero", w, pwrite(w, "x", 0, 99));
    STEP("pwrite-badbuf-neg", w, pwrite(w, bad + 0x4000, 1, -1));
    STEP("write-over-intmax", w, write(w, "x", (size_t)INT_MAX + 1));
    STEP("write-rdonly-over", w, write(r, "x", (size_t)INT_MAX + 1));
    STEP("write-zero-badbuf", w, write(w, bad + 0x4000, 0));
    STEP("write-badbuf", w, write(w, bad + 0x4000, 4));
    struct iovec v[1025];
    for (int i = 0; i < 1025; i++)
        v[i] = (struct iovec){"", 0};
    STEP("writev-0", w, writev(w, v, 0));
    STEP("writev-neg", w, writev(w, v, -1));
    STEP("writev-1025", w, writev(w, v, 1025));
    STEP("writev-empty", w, writev(w, v, 3));
    STEP("writev-badlist", w, writev(w, (struct iovec *)(void *)(bad + 0x4000), 2));
    STEP("writev-rdonly-0", w, writev(r, v, 0));
    STEP("writev-rdonly", w, writev(r, v, 1));
    v[0] = (struct iovec){"aa", 2};
    v[1] = (struct iovec){bad + 0x4000, 2};
    v[2] = (struct iovec){"cc", 2};
    v[1] = (struct iovec){"b", INT_MAX};
    STEP("writev-over", w, writev(w, v, 3));
    STEP("ftruncate-rdonly", w, ftruncate(r, 1));
    STEP("ftruncate-neg", w, ftruncate(w, -1));
    STEP("ftruncate-closed-neg", w, ftruncate(9999, -1));
    STEP("setfl-closed", w, fcntl(9999, F_SETFL, O_APPEND));
}
static void faults(void) { // G good bytes, then a page that cannot be read: what lands
    size_t page = 0x4000, room = 0x400000;
    char *bad = mmap(0, room + page, PROT_READ | PROT_WRITE, MAP_ANON | MAP_PRIVATE, -1, 0);
    memset(bad, 'g', room);
    mprotect(bad + room, page, PROT_NONE);
    size_t good[] = {0, 16, 0x1000, 0x4000, 0x4010, 0x10000, 0x20000, 0x100000, 0x100010, 0x200000};
    seed("base\n");
    for (int form = 0; form < 2; form++)
        for (unsigned i = 0; i < 10; i++) {
            char w[48];
            int fd = open(path, O_WRONLY | O_APPEND);
            struct stat st;
            ftruncate(fd, 5);
            struct iovec v[2] = {{bad + room - good[i], good[i]}, {bad + room, 32}};
            errno = 0;
            long r = form ? writev(fd, v, 2) : write(fd, bad + room - good[i], good[i] + 32);
            int e = errno;
            long o = at(fd);
            fstat(fd, &st);
            snprintf(w, sizeof w, "%s-good-%zu size=%lld", form ? "writev" : "write", good[i],
                     (long long)st.st_size);
            say(w, r, e, o);
            close(fd);
        }
}
static void folder_open(const char *dir) {
    errno = 0;
    int d = open(dir, O_RDONLY | O_APPEND);
    say("dir-open", d < 0 ? -1 : 0, errno, -1);
    if (d < 0)
        return;
    long r;
    raw_flags("dir-getfl", d);
#define DIR(what, call) (errno = 0, r = (long)(call), say(what, r, errno, -1))
    DIR("dir-write", write(d, "x", 1));
    DIR("dir-pwrite", pwrite(d, "x", 1, 0));
    DIR("dir-ftruncate", ftruncate(d, 0));
    DIR("dir-setfl", fcntl(d, F_SETFL, 0));
    DIR("dir-fsync", fsync(d));
}
// An image that inherits copies: writes through each one named.
static int run_image(char *self, int count, int *fds) {
    pid_t pid = fork();
    if (pid)
        return reap(pid);
    char n[3][16];
    char *args[8] = {self, "copies-after-exec", "-", path};
    for (int i = 0; i < count; i++) {
        snprintf(n[i], 16, "%d", fds[i]);
        args[4 + i] = n[i];
    }
    execv(self, args);
    _exit(6);
}
static void exec_copies(char *self, int low, int flags) {
    seed("base\n");
    int fd = must_open(flags);
    PUT("w1", fd, "one\n");
    if (low) {
        int k = dup2(fd, 40);
        say("low-copy", k, errno, -1);
        say("image-exit", run_image(self, 1, &k), 0, -1);
    } else {
        int f[3] = {fd, fcntl(fd, F_DUPFD, 0), fcntl(fd, F_DUPFD_CLOEXEC, 0)};
        say("copies", f[1] >= 0 && f[2] >= 0, errno, -1);
        say("image-exit", run_image(self, 3, f), 0, -1);
    }
    PUT("w2", fd, "two\n");
    raw_flags("after", fd);
}
static void fork_setfl(void) { // a child sets O_APPEND through a copy; the parent writes
    seed("base\n");
    int fd = must_open(O_WRONLY), up[2], down[2];
    if (pipe(up) || pipe(down))
        exit(2);
    pid_t pid = fork();
    if (!pid) {
        int k = dup(fd);
        struct answer a;
        a.result = fcntl(k, F_SETFL, O_APPEND);
        a.code = errno;
        a.offset = at(k);
        put_all(up[1], &a, sizeof a);
        char c;
        get_all(down[0], &c, 1);
        a.result = write(k, "kid\n", 4);
        a.code = errno;
        a.offset = at(k);
        put_all(up[1], &a, sizeof a);
        _exit(0);
    }
    struct answer a;
    get_all(up[0], &a, sizeof a);
    say("child-setfl", a.result, a.code, a.offset);
    raw_flags("parent", fd);
    PUT("parent-w", fd, "one\n");
    put_all(down[1], "g", 1);
    get_all(up[0], &a, sizeof a);
    say("child-w", a.result, a.code, a.offset);
    reap(pid);
    say("parent-off", 0, 0, at(fd));
}
// Eight writers released together. Each checks every one of its own records at the
// place that its offset names, so the lines do not depend on the order.
static void each(void) {
    int gate[2], ready[2];
    pid_t pid[8];
    seed("base\n");
    if (pipe(gate) || pipe(ready))
        exit(2);
    for (int i = 0; i < 8; i++)
        if (!(pid[i] = fork())) {
            close(gate[1]);
            int fd = open(path, O_RDWR | O_APPEND);
            put_all(ready[1], "y", 1);
            char c, rec[16], back[16];
            (void)!read(gate[0], &c, 1);
            long last = 0;
            char line[900];
            int k = snprintf(line, sizeof line, "routed: each record %d", i), good = 0;
            for (int t = 0; t < 10; t++) {
                snprintf(rec, sizeof rec, "w%d-%02d#\n", i, t);
                errno = 0;
                long n = write(fd, rec, 7);
                int e = errno;
                long o = at(fd);
                long m = pread(fd, back, 7, o - 7);
                good += n == 7 && m == 7 && !memcmp(rec, back, 7) && o > last && (o - 5) % 7 == 0;
                last = o;
                k += snprintf(line + k, sizeof line - (size_t)k, " %d:%ld/%d@%ld", t, n,
                              n < 0 ? e : 0, o);
            }
            k += snprintf(line + k, sizeof line - (size_t)k, "\n");
            (void)!write(1, line, (size_t)k);
            _exit(good);
        }
    close(gate[0]);
    for (int i = 0; i < 8; i++) {
        char c;
        get_all(ready[0], &c, 1);
    }
    close(gate[1]);
    for (int i = 0; i < 8; i++) {
        char w[32];
        snprintf(w, sizeof w, "writer%d-good-records", i);
        say(w, reap(pid[i]), 0, -1);
    }
    static char data[4096];
    int fd = open(path, O_RDONLY);
    long n = read(fd, data, sizeof data), once = 0;
    for (int i = 0; i < 80; i++) {
        char rec[16];
        snprintf(rec, sizeof rec, "w%d-%02d#\n", i / 10, i % 10);
        int hits = 0;
        for (long o = 5; o + 7 <= n; o += 7)
            hits += !memcmp(data + o, rec, 7);
        once += hits == 1;
    }
    say("records-once", once, 0, n);
    data[n] = 0;
    for (long i = 0; i < n; i++)
        if (data[i] == '\n')
            data[i] = '|';
    printf("routed: each records %s\n", data);
    fflush(stdout);
}
static void stored_pause(int fd) { // a test reads the store here, before anything else
    const char *port = getenv("UMBRA_STORED_PORT");
    if (!port)
        return;
    struct sockaddr_in to = {.sin_family = AF_INET,
                             .sin_port = htons((unsigned short)atoi(port)),
                             .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    int s = socket(AF_INET, SOCK_STREAM, 0);
    char c = 's';
    if (s < 0 || connect(s, (struct sockaddr *)&to, sizeof to) || write(s, &c, 1) != 1 ||
        read(s, &c, 1) != 1) {
        perror("routed: host condition not met: pause");
        exit(7);
    }
    close(s);
    (void)fd;
}
static void synced(int flags) {
    seed("base\n");
    int fd = must_open(flags);
    PUT("w1", fd, "one\n");
    STEP("fsync", fd, fsync(fd));
    stored_pause(fd);
    STEP("fullfsync", fd, fcntl(fd, F_FULLFSYNC));
    struct timeval t[2] = {{1000000000, 0}, {1000000000, 0}};
    STEP("futimes", fd, futimes(fd, t));
}
static void
mapped(int flags,
       int set) { // hostfile only: a shared read-only mapping of a file that the run never wrote
    int fd = must_open(flags);
    if (set) {
        STEP("setfl", fd, fcntl(fd, F_SETFL, O_APPEND));
    }
    errno = 0;
    char *m = mmap(0, 5, PROT_READ, MAP_SHARED, fd, 0);
    say("map", m == MAP_FAILED ? -1 : 0, errno, -1);
    if (m != MAP_FAILED)
        say("map-first", m[0], 0, -1);
}

static void
map_then_append(void) { // hostfile only: the mapping comes first, then the read-only append open
    int fd = must_open(O_RDONLY);
    errno = 0;
    char *m = mmap(0, 5, PROT_READ, MAP_SHARED, fd, 0), b[8] = {0};
    say("map", m == MAP_FAILED ? -1 : 0, errno, -1);
    if (m == MAP_FAILED)
        return;
    errno = 0;
    int again = open(path, O_RDONLY | O_APPEND);
    say("append-open", again < 0 ? -1 : 0, errno, lseek(again, 0, SEEK_CUR));
    STEP("read", again, read(again, b, 5));
    say("same", memcmp(b, "base\n", 5) || memcmp(m, b, 5), 0, -1);
    errno = 0;
    STEP("write", again, write(again, "x", 1));
}

static void numbers(int low) { // the actual copy numbers
    seed("base\n");
    int fd = must_open(O_WRONLY | O_APPEND);
    long r;
#define NUM(what, call) (errno = 0, r = (long)(call), say(what, r, errno, -1), r)
    if (low) {
        NUM("min0", fcntl(fd, F_DUPFD, 0));
        NUM("min3", fcntl(fd, F_DUPFD, 3));
        return;
    }
    NUM("min100", fcntl(fd, F_DUPFD, 100));
    long b = NUM("min100", fcntl(fd, F_DUPFD, 100));
    NUM("min100-cloexec", fcntl(fd, F_DUPFD_CLOEXEC, 100));
    NUM("getfd", fcntl((int)r, F_GETFD));
    PUT("copy-w", (int)b, "one\n");
    NUM("close-middle", close((int)b));
    NUM("closed-w", write((int)b, "x", 1));
    NUM("min100-reuse", fcntl(fd, F_DUPFD, 100));
    int null = open("/dev/null", O_RDONLY);
    NUM("host-at-110", dup2(null, 110));
    NUM("min110", fcntl(fd, F_DUPFD, 110));
    NUM("host-min110", fcntl(null, F_DUPFD, 110));
    NUM("copy-of-copy", fcntl(111, F_DUPFD, 100));
    NUM("dup2-over-copy", dup2(null, 111));
    NUM("min111", fcntl(fd, F_DUPFD, 111));
    struct rlimit l = {120, 120};
    NUM("limit", setrlimit(RLIMIT_NOFILE, &l));
    NUM("min-negative", fcntl(fd, F_DUPFD, -1));
    NUM("min-at-limit", fcntl(fd, F_DUPFD, 120));
    NUM("bad-fd", fcntl(-1, F_DUPFD, 500));
    for (int i = 0; i < 9 && r != -1 - 100; i++)
        if (NUM("fill115", fcntl(fd, F_DUPFD, 115)) < 0)
            break;
    while (fcntl(null, F_DUPFD, 0) >= 0) {
    } // every lower number is taken now
    NUM("full", fcntl(fd, F_DUPFD, 0));
    NUM("full-at-limit", fcntl(fd, F_DUPFD, 120));
    NUM("free-117", close(117));
    NUM("last", fcntl(fd, F_DUPFD, 3));
    NUM("free-103", close(103));
    NUM("only-lower", fcntl(fd, F_DUPFD, 110));
    NUM("last-lower", fcntl(fd, F_DUPFD, 103));
    PUT("last-w", (int)r, "end\n");
    close(115);
    close(116);
}
static void stdio_case(int low) { // buffered output from the C library
    seed("base\n");
    FILE *f;
    errno = 0;
    if (low) {
        int fd = must_open(O_WRONLY | O_APPEND);
        int k = fcntl(fd, F_DUPFD, 40);
        say("copy", k, errno, -1);
        errno = 0;
        f = fdopen(k, "a");
    } else
        f = fopen(path, "a");
    say("stream", f ? 0 : -1, errno, -1);
    if (!f)
        return;
    errno = 0;
    long r = fputs("one\n", f);
    r = r < 0 ? r : 0;
    say("puts", r, errno, -1);
    errno = 0;
    r = fflush(f);
    say("flush", r, errno, -1);
    errno = 0;
    r = ftell(f);
    say("tell", r, errno, -1);
    errno = 0;
    r = fputs("two\n", f);
    r = r < 0 ? r : 0;
    say("puts", r, errno, -1);
    errno = 0;
    r = fclose(f);
    say("close", r, errno, -1);
}
static void show_times(const char *what, int fd) {
    struct stat s;
    memset(&s, 0, sizeof s);
    errno = 0;
    int r = fstat(fd, &s), e = errno;
    char line[200];
    int n = snprintf(line, sizeof line, "routed: %s %s ret=%d errno=%d m=%lld.%09ld a=%lld.%09ld\n",
                     name, what, r, r < 0 ? e : 0,
                     s.st_mtimespec.tv_sec > 1700000000 ? 0LL : (long long)s.st_mtimespec.tv_sec,
                     s.st_mtimespec.tv_sec > 1700000000 ? 0L : s.st_mtimespec.tv_nsec,
                     s.st_atimespec.tv_sec > 1700000000 ? 0LL : (long long)s.st_atimespec.tv_sec,
                     s.st_atimespec.tv_sec > 1700000000 ? 0L : s.st_atimespec.tv_nsec);
    (void)!write(1, line, (size_t)n);
} // a present time prints as 0
static void times_case(int flags, int have) {
    if (!have)
        seed("base\n");
    int fd = must_open(flags), k = fcntl(fd, F_DUPFD, 60);
    say("copy", k, errno, -1);
    struct timeval t[2] = {{1000000000, 5}, {1100000000, 7}};
    STEP("futimes", fd, futimes(fd, t));
    show_times("t1", fd);
    struct timespec u[2] = {{0, UTIME_OMIT}, {1200000000, 9}};
    STEP("futimens-m", k, futimens(k, u));
    show_times("t2", k);
    struct timespec o[2] = {{0, UTIME_OMIT}, {0, UTIME_OMIT}};
    STEP("futimens-none", fd, futimens(fd, o));
    show_times("t3", fd);
    struct timespec w[2] = {{1300000000, 1}, {0, UTIME_NOW}};
    STEP("futimens-now", fd, futimens(fd, w));
    show_times("t4", fd);
    STEP("futimes-null", fd, futimes(fd, 0));
    show_times("t5", fd);
    STEP("closed", fd, futimes(999, t));
    if (flags & O_WRONLY) {
        STEP("futimes", fd, futimes(fd, t));
        PUT("w", fd, "one\n");
        show_times("after-w", fd);
    }
}
static void fact_times(int, long, long, const char *);
static void times_odd(void) {
    seed("base\n");
    fact_times(O_WRONLY | O_APPEND, 2000, 2000000000, "over");
    fact_times(O_RDONLY, 2000, -3, "under");
    fact_times(O_RDONLY, 2000, 4294967296, "wide");
    fact_times(O_RDONLY, -5, 3, "before-1970");
    int fd = must_open(O_RDONLY);
    struct timeval t[2] = {{1000, 0}, {2000, 2500000}};
    STEP("futimes", fd, futimes(fd, t));
    struct stat st;
    fstat(fd, &st);
    say("futimes-nsec", st.st_mtimespec.tv_nsec, 0, (long)st.st_mtimespec.tv_sec);
}
static void sync_case(int flags) {
    seed("base\n");
    int fd = must_open(flags), k = fcntl(fd, F_DUPFD, 60);
    say("copy", k, errno, -1);
    if (flags & O_WRONLY)
        PUT("w1", fd, "one\n");
    int fds[2] = {fd, k};
    for (int i = 0; i < 2; i++) {
        STEP("fsync", fds[i], fsync(fds[i]));
        if (!i)
            stored_pause(fd);
        STEP("fdatasync", fds[i], fdatasync(fds[i]));
        STEP("fullfsync", fds[i], fcntl(fds[i], F_FULLFSYNC));
        STEP("barrier", fds[i], fcntl(fds[i], F_BARRIERFSYNC));
    }
    STEP("closed-fsync", fd, fsync(999));
    STEP("closed-full", fd, fcntl(999, F_FULLFSYNC));
}
extern int fdatasync(int);
// One failing write per fresh file. Prints the answer, what a copy sees, the status bits and which
// bytes are in the file.
static void fault_step(int n, const char *what, int flags, int form, long offset, size_t part,
                       size_t good) {
    static char *room;
    size_t space = 0x100000;
    if (!room) {
        room = mmap(0, space + 0x4000, PROT_READ | PROT_WRITE, MAP_ANON | MAP_PRIVATE, -1, 0);
        mprotect(room + space, 0x4000, PROT_NONE);
    }
    for (size_t i = 0; i < space; i++)
        room[i] = (char)('a' + (space - i) % 23);
    char *dot = strrchr(path, '.'), keep[8];
    snprintf(keep, sizeof keep, "%s", dot);
    snprintf(dot, 12, "-%d", n);
    seed("base\n"); // path has room for this suffix
    int fd = open(path, flags), k = dup(fd);
    STEP("seek", fd, lseek(fd, 2, SEEK_SET));
    struct iovec v[2] = {{room, part}, {room + space - good, good + 9}};
    STEP(what, fd,
         form == 2   ? pwrite(fd, v[1].iov_base, v[1].iov_len, offset)
         : form == 1 ? writev(fd, v, 2)
                     : write(fd, v[1].iov_base, v[1].iov_len));
    say("copy-sees", 0, 0, at(k));
    raw_flags("copy-flags", k);
    static char got[0x200000];
    int r = open(path, O_RDONLY);
    long len = read(r, got, sizeof got),
         start = form == 2          ? offset
                 : flags & O_APPEND ? 5
                                    : 2,
         same = 0, zero = 0, old = 0;
    for (long i = 0; i < len; i++) {
        long d = i - start;
        char want = d < 0 || d >= (long)(part + good) ? 0
                    : d < (long)part                  ? room[d]
                                     : room[(space - good) + (size_t)(d - (long)part)];
        if (i < 5 && got[i] == "base\n"[i])
            old++;
        else if (d >= 0 && d < (long)(part + good) && got[i] == want)
            same++;
        else if (!got[i])
            zero++;
    }
    say("bytes-old", old, 0, len);
    say("bytes-new", same, 0, len);
    say("bytes-zero", zero, 0, len);
    close(r);
    STEP("next-w", fd, write(fd, "Z", 1));
    close(fd);
    close(k);
    snprintf(dot, 8, "%s", keep);
}
static void fault_bytes(void) {
    int n = 0;
    for (int a = 0; a < 2; a++) {
        int f = O_WRONLY | (a ? O_APPEND : 0);
        fault_step(n++, "write-0", f, 0, 0, 0, 0);
        fault_step(n++, "write-part", f, 0, 0, 0, 0x9000);
        fault_step(n++, "writev-0", f, 1, 0, 0, 7);
        fault_step(n++, "writev-part", f, 1, 0, 7, 11);
        fault_step(n++, "writev-page", f, 1, 0, 7, 0x9000);
        fault_step(n++, "pwrite-inside", f, 2, 1, 0, 7);
        fault_step(n++, "pwrite-past", f, 2, 40, 0, 7);
        fault_step(n++, "pwrite-past-page", f, 2, 40, 0, 0x9000);
        fault_step(n++, "pwrite-past-0", f, 2, 0x4000, 0, 0);
    }
}
static void fault_none(void) { // no byte of the buffer can be read
    int n = 0;
    for (int a = 0; a < 2; a++) {
        int f = O_WRONLY | (a ? O_APPEND : 0);
        fault_step(n++, "write-0", f, 0, 0, 0, 0);
        fault_step(n++, "writev-0", f, 1, 0, 0, 0);
        fault_step(n++, "pwrite-inside-0", f, 2, 1, 0, 0);
        fault_step(n++, "pwrite-past-0", f, 2, 40, 0, 0);
        fault_step(n++, "pwrite-page-0", f, 2, 0x4000, 0, 0);
    }
}
static void plain_tail(void) { // the second half of a plain write cannot be read
    size_t space = 0x200000;
    char *b = mmap(0, space + 0x4000, PROT_READ | PROT_WRITE, MAP_ANON | MAP_PRIVATE, -1, 0);
    memset(b, 't', space);
    mprotect(b + space, 0x4000, PROT_NONE);
    seed("base\n");
    int fd = must_open(O_WRONLY);
    STEP("tail-far", fd, write(fd, b, space + 9));
    STEP("seek0", fd, lseek(fd, 0, SEEK_SET));
    STEP("tail-near", fd, write(fd, b + space - 1048574, 1048580));
    STEP("over", fd, write(fd, b, (size_t)INT_MAX + 1));
}

static void stream_line(const char *what, long r, int e) { say(what, r < 0 ? -1 : 0, e, -1); }
#define STREAM(what, call)                                                                         \
    do {                                                                                           \
        errno = 0;                                                                                 \
        long out_ = (long)(call);                                                                  \
        int code_ = errno;                                                                         \
        stream_line(what, out_, code_);                                                            \
    } while (0)
// Buffered output of the C library, by the way the stream got its descriptor.
static void streams(const char *how) {
    seed("base\n");
    FILE *f = 0;
    int fd = -1, k = -1;
    errno = 0;
    if (!strcmp(how, "w"))
        f = fopen(path, "w");
    else if (!strcmp(how, "update")) {
        f = fopen(path, "r+");
    } else if (!strcmp(how, "aplus")) {
        f = fopen(path, "a+");
    } else if (!strcmp(how, "dup")) {
        fd = must_open(O_WRONLY | O_APPEND);
        k = dup(fd);
        f = fdopen(k, "a");
    } else if (!strcmp(how, "setfl")) {
        fd = must_open(O_WRONLY);
        STEP("setfl", fd, fcntl(fd, F_SETFL, O_APPEND));
        f = fdopen(fd, "w");
    } else
        f = fopen(path, "a");
    int e = errno;
    say("stream", f ? 0 : -1, e, -1);
    if (!f)
        return;
    if (!strcmp(how, "aplus")) {
        char b[8] = {0};
        rewind(f);
        errno = 0;
        size_t n = fread(b, 1, 5, f);
        e = errno;
        say("read", (long)n, e, -1);
        say("read-ok", !memcmp(b, "base\n", 5), 0, -1);
        fseek(f, 0, SEEK_CUR);
    }
    if (!strcmp(how, "big")) {
        static char b[3 << 20];
        for (size_t i = 0; i < sizeof b; i++)
            b[i] = (char)('a' + i % 23);
        errno = 0;
        size_t n = fwrite(b, 1, sizeof b, f);
        e = errno;
        say("fwrite", (long)n, e, -1);
    }
    STREAM("puts", fputs("one\n", f));
    STREAM("flush", fflush(f));
    if (fd >= 0)
        say("fd-off", 0, 0, at(fd));
    STREAM("printf", fprintf(f, "%s\n", "two"));
    if (!strcmp(how, "exit")) {
        fflush(stdout);
        return;
    } // the library flushes it when the program ends
    STREAM("close", fclose(f));
    if (!strcmp(how, "dup"))
        PUT("w-after", fd, "end\n");
}
static void redirect(int flags) { // standard output onto a routed file, as a shell does
    seed("base\n");
    int fd = must_open(flags), old = fcntl(1, F_DUPFD_CLOEXEC, 200);
    errno = 0;
    int k = dup2(fd, 1), e = errno;
    close(fd);
    errno = 0;
    int a = printf("one\n"), ea = errno;
    errno = 0;
    int b = fflush(stdout), eb = errno;
    errno = 0;
    int c = dprintf(1, "two %d\n", 2), ec = errno;
    long o = at(1);
    int back = dup2(old, 1);
    say("dup2", k, e, -1);
    say("printf", a, ea, -1);
    say("flush", b, eb, -1);
    say("dprintf", c, ec, o);
    say("restore", back, 0, -1);
}
static void low_read(void) {
    seed("base\n");
    int fd = must_open(O_RDONLY), k = fcntl(fd, F_DUPFD, 40);
    say("copy", k, errno, -1);
    if (k < 0)
        return;
    FILE *f = fdopen(k, "r");
    char b[16] = {0};
    errno = 0;
    char *g = fgets(b, sizeof b, f);
    int e = errno;
    say("gets", g ? 0 : -1, e, -1);
    say("gets-ok", !strcmp(b, "base\n"), 0, -1);
    STREAM("close", fclose(f));
    STEP("read-end", fd, read(fd, b, 1));
}
// A spawned image runs before the parent's line about the spawn. It waits for a
// byte at the number it is given, far from every number that a case looks at.
static int gate(int *go) {
    int p[2];
    if (pipe(p))
        exit(2);
    int wait = fcntl(p[0], F_DUPFD, 120);
    *go = fcntl(p[1], F_DUPFD_CLOEXEC, 120);
    close(p[0]);
    close(p[1]);
    if (wait < 0 || *go < 0)
        exit(2);
    return wait;
}
static int spawned(int err, pid_t pid, int wait, int go) {
    say("spawn", err ? -1 : 0, err, -1);
    put_all(go, "g", 1); // before its reader closes, so also without a child
    close(go);
    close(wait);
    return err ? -1 : reap(pid);
}
// Copies over exec and spawn. The image prints what it finds at each number.
static int image(char *self, int how, int count, int *fds) {
    char n[4][16];
    char *args[9] = {self, "copies-after-exec", "-", path};
    for (int i = 0; i < count; i++) {
        snprintf(n[i], 16, "%d", fds[i]);
        args[4 + i] = n[i];
    }
    pid_t pid = 0;
    int err;
    if (how == 0) {
        pid = fork();
        if (!pid) {
            execv(self, args);
            _exit(6);
        }
        return reap(pid);
    }
    char w[16];
    int go, wait = gate(&go);
    snprintf(w, sizeof w, "%d", wait);
    args[2] = w;
    posix_spawnattr_t a;
    posix_spawnattr_init(&a);
    posix_spawn_file_actions_t f;
    posix_spawn_file_actions_init(&f);
    if (how == 2)
        posix_spawnattr_setflags(&a, POSIX_SPAWN_CLOEXEC_DEFAULT);
    int null = -1;
    if (how == 2) {
        posix_spawn_file_actions_addinherit_np(&f, 1);
        posix_spawn_file_actions_addinherit_np(&f, 2);
        posix_spawn_file_actions_addinherit_np(&f, wait);
    }
    if (how == 3) {
        null = open("/dev/null", O_WRONLY);
        posix_spawn_file_actions_adddup2(&f, null, fds[count - 1] < 0 ? 40 : fds[count - 1]);
    }
    err = posix_spawn(&pid, self, how == 1 ? 0 : &f, how == 1 ? 0 : &a, args, environ);
    return spawned(err, pid, wait, go);
}
static void copy_image(char *self, int how, int flags, int cmd) {
    seed("base\n");
    int fd = must_open(flags);
    PUT("w1", fd, "one\n");
    errno = 0;
    int k = fcntl(fd, cmd, 40);
    say("copy", k, errno, -1);
    int f[2] = {fd, k};
    if (how == 9) {
        char n[16], m[16];
        snprintf(n, 16, "%d", fd);
        snprintf(m, 16, "%d", k);
        char *args[] = {self, "copies-after-exec", "-", path, n, m, 0};
        execv(self, args);
        return;
    }
    say("image-exit", image(self, how, 2, f), 0, -1);
    PUT("w2", fd, "two\n");
}
// An image that inherits numbers of the folder `d`. `closed` is one that it must
// not have.
static int dir_run(char *self, int d, int k, int closed) {
    char n[2][16], id[40];
    snprintf(n[0], 16, "%d", k);
    snprintf(n[1], 16, "%d", closed);
    struct stat o;
    fstat(d, &o);
    snprintf(id, sizeof id, "%llu", (unsigned long long)o.st_ino);
    fflush(stdout);
    pid_t pid = fork();
    if (!pid) {
        execl(self, self, "dir-after-exec", id, strrchr(path, '/') + 1, n[0],
              closed < 0 ? (char *)0 : n[1], (char *)0);
        _exit(6);
    }
    return reap(pid);
}
static void dir_image(char *self, const char *dir) {
    errno = 0;
    int d = open(dir, O_RDONLY | O_DIRECTORY);
    say("dir-open", d < 0 ? -1 : 0, errno, -1);
    errno = 0;
    int k = fcntl(d, F_DUPFD, 40), e = errno;
    say("copy", k, e, -1);
    seed("base\n");
    say("image-exit", dir_run(self, d, k, -1), 0, -1);
    say("image-exit", dir_run(self, d, d, -1), 0, -1);
    struct stat a, b;
    int x = fstat(d, &a), y = k < 0 ? -1 : fstat(k, &b);
    say("same-dir", x == 0 && y == 0 && a.st_ino == b.st_ino, 0, -1);
}
static void setfd_case(char *self) {
    seed("base\n");
    int fd = must_open(O_WRONLY | O_APPEND), k = dup(fd), m = fcntl(fd, F_DUPFD, 40),
        all[3] = {fd, k, m};
    for (int i = 0; i < 3; i++) {
        STEP("get", fd, fcntl(all[i], F_GETFD));
        STEP("set", fd, fcntl(all[i], F_SETFD, FD_CLOEXEC));
        STEP("get-first", fd, fcntl(fd, F_GETFD));
        STEP("get-dup", fd, fcntl(k, F_GETFD));
        STEP("get-low", fd, fcntl(m, F_GETFD));
        STEP("clear", fd, fcntl(all[i], F_SETFD, 0));
        STEP("get", fd, fcntl(all[i], F_GETFD));
    }
    STEP("fioclex", fd, ioctl(fd, FIOCLEX));
    STEP("get", fd, fcntl(fd, F_GETFD));
    STEP("fionclex", fd, ioctl(fd, FIONCLEX));
    STEP("get", fd, fcntl(fd, F_GETFD));
    STEP("closed", fd, fcntl(999, F_SETFD, 1));
    raw_flags("status", fd);
    STEP("set-dup", fd, fcntl(k, F_SETFD, FD_CLOEXEC));
    say("image-exit", image(self, 0, 3, all), 0, -1);
    PUT("w", k, "two\n");
}
// One write whose buffer cannot be read to its end. form: w, v (one part), p (two parts), o
// (pwrite)
static void part_case(
    const char *spec) { // e.g. a-w-5-16: a(ppend), s(etfl) or n(one); form; offset; readable bytes
    char mode, form;
    long offset;
    size_t good;
    if (sscanf(spec, "%c-%c-%ld-%zu", &mode, &form, &offset, &good) != 4)
        exit(2);
    size_t space = 0x20000;
    char *room = mmap(0, space + 0x4000, PROT_READ | PROT_WRITE, MAP_ANON | MAP_PRIVATE, -1, 0);
    for (size_t i = 0; i < space; i++)
        room[i] = (char)('a' + i % 23);
    mprotect(room + space, 0x4000, PROT_NONE);
    seed("base\n");
    int fd = open(path, O_RDWR | (mode == 'a' ? O_APPEND : 0)), k = dup(fd);
    if (mode == 's')
        STEP("setfl", fd, fcntl(fd, F_SETFL, O_APPEND));
    STEP("seek", fd, lseek(fd, form == 'o' ? 2 : offset, SEEK_SET));
    char *src = room + space - good;
    struct iovec v[2] = {{src, good + 9}, {0, 0}}, two[2] = {{room, 7}, {src, good + 9}};
    STEP("faulted", fd,
         form == 'o'   ? pwrite(fd, src, good + 9, offset)
         : form == 'v' ? writev(fd, v, 1)
         : form == 'p' ? writev(fd, two, 2)
         : form == 'q' ? pwritev(fd, two, 2, offset)
         : form == 'r' ? pwritev(fd, v, 1, offset)
                       : write(fd, src, good + 9));
    say("copy-sees", 0, 0, at(k));
    raw_flags("copy-flags", k);
    struct stat st;
    fstat(fd, &st);
    say("size", (long)st.st_size, 0, -1);
    STEP("grow", fd, ftruncate(fd, 100));
    static char got[128];
    long n = pread(fd, got, 100, 0), odd = 0;
    for (long i = 5; i < n; i++)
        odd += got[i] != 0;
    say("later-bytes", odd, 0, n);
    STEP("next-w", fd, write(fd, "Z", 1));
    if (st.st_size == 40)
        return;
}
static void fact_times(int flags, long s, long ns, const char *what) {
    char w[40];
    int fd = must_open(flags);
    struct timespec t[2] = {{1000, 7}, {s, ns}};
    snprintf(w, sizeof w, "futimens-%s", what);
    STEP(w, fd, futimens(fd, t));
    struct stat st;
    fstat(fd, &st);
    snprintf(w, sizeof w, "%s-nsec", what);
    say(w, st.st_mtimespec.tv_nsec, 0, (long)st.st_mtimespec.tv_sec);
    close(fd);
}

#include <sys/syscall.h>
#include <time.h>
#ifndef FD_CLOFORK /* private in older SDKs, and ignored by their kernels */
#define FD_CLOFORK 2
#endif
extern int nc_fcntl(int, int, ...) __asm__("_fcntl$NOCANCEL");
static int host_at(int least) {
    int n = open("/dev/null", O_RDWR), k = fcntl(n, F_DUPFD, least);
    close(n);
    return k;
}
static int copy_or_host(int fd, int cmd) {
    errno = 0;
    int k = fcntl(fd, cmd, 40), e = errno;
    say("copy", k, e, -1);
    return k < 0 ? host_at(40) : k;
} // a program with a fallback
struct act {
    char op;
    int a, b;
};
static int spawn_acts(char *self, short flags, const struct act *acts, int count, const int *fds) {
    posix_spawnattr_t a;
    posix_spawnattr_init(&a);
    posix_spawnattr_setflags(&a, flags);
    posix_spawn_file_actions_t f;
    posix_spawn_file_actions_init(&f);
    for (; acts->op; acts++) {
        if (acts->op == 'd')
            posix_spawn_file_actions_adddup2(&f, acts->a, acts->b);
        if (acts->op == 'c')
            posix_spawn_file_actions_addclose(&f, acts->a);
        if (acts->op == 'i')
            posix_spawn_file_actions_addinherit_np(&f, acts->a);
    }
    char n[4][16], w[16];
    int go, wait = gate(&go);
    snprintf(w, sizeof w, "%d", wait);
    if (flags & POSIX_SPAWN_CLOEXEC_DEFAULT)
        posix_spawn_file_actions_addinherit_np(&f, wait);
    char *args[9] = {self, "copies-after-exec", w, path};
    for (int i = 0; i < count; i++) {
        snprintf(n[i], 16, "%d", fds[i]);
        args[4 + i] = n[i];
    }
    pid_t pid = 0;
    fflush(stdout);
    int err = posix_spawn(&pid, self, &f, &a, args, environ);
    return spawned(err, pid, wait, go);
}
static void spawn_case(char *self, const char *how) {
    seed("base\n");
    int fd = must_open(O_WRONLY),
        k = copy_or_host(fd, !strncmp(how, "cloexec", 7) ? F_DUPFD_CLOEXEC : F_DUPFD), r;
    if (!strcmp(how, "source"))
        r = spawn_acts(self, 0, (struct act[]){{'d', k, 50}, {0, 0, 0}}, 2, (int[]){50, k});
    else if (!strcmp(how, "stdout"))
        r = spawn_acts(self, 0, (struct act[]){{'d', k, 1}, {0, 0, 0}}, 1, (int[]){k});
    else if (!strcmp(how, "inherit"))
        r = spawn_acts(self, POSIX_SPAWN_CLOEXEC_DEFAULT,
                       (struct act[]){{'i', k, 0}, {'i', 1, 0}, {'i', 2, 0}, {0, 0, 0}}, 1,
                       (int[]){k});
    else if (!strcmp(how, "chain"))
        r = spawn_acts(self, 0, (struct act[]){{'d', k, 41}, {'c', k, 0}, {'d', 41, 42}, {0, 0, 0}},
                       3, (int[]){k, 41, 42});
    else if (!strcmp(how, "cloexec"))
        r = spawn_acts(self, 0, (struct act[]){{'d', k, 50}, {0, 0, 0}}, 2, (int[]){50, k});
    else
        r = spawn_acts(self, 0, (struct act[]){{'d', k, k}, {0, 0, 0}}, 1,
                       (int[]){k}); // cloexec-self
    say("image-exit", r, 0, -1);
    PUT("w", k, "end\n");
}
static void nest_image(char *self, int k) { // a new image that starts others itself
    raw_flags("nest", k);
    PUT("nest-w", k, "n1\n");
    int f[1] = {k};
    say("nest-child", image(self, 1, 1, f), 0, -1);
    STEP("nest-close", -1, close(k));
    int h = host_at(k);
    say("nest-host", h, 0, -1);
    PUT("nest-host-w", k, "no\n");
    say("nest-child2", image(self, 1, 1, f), 0, -1);
    say("nest-child3", image(self, 0, 1, f), 0, -1);
}
static void reuse_case(
    char *self) { // the number goes back to the kernel, then to a host file, then to a routed copy
    seed("base\n");
    int fd = must_open(O_WRONLY), k = copy_or_host(fd, F_DUPFD), f[1] = {k};
    fflush(stdout);
    for (int i = 0; i < 2; i++)
        say("child", image(self, i, 1, f), 0, -1);
    STEP("close", fd, close(k));
    int h = host_at(40);
    say("host", h, 0, -1);
    PUT("host-w", h, "no\n");
    for (int i = 0; i < 2; i++)
        say("host-child", image(self, i, 1, f), 0, -1);
    close(h);
    k = copy_or_host(fd, F_DUPFD_CLOEXEC);
    say("cloexec-child", image(self, 0, 1, f), 0, -1);
    close(k);
    k = copy_or_host(fd, F_DUPFD);
    fflush(stdout);
    pid_t pid = fork();
    if (!pid) {
        char n[16];
        snprintf(n, 16, "%d", k);
        execl(self, self, "nest", path, n, (char *)0);
        _exit(6);
    }
    say("nest-exit", reap(pid), 0, -1);
    PUT("w", k, "end\n");
}
static void raw_close(char *self) {
    seed("base\n");
    int fd = must_open(O_WRONLY), k = copy_or_host(fd, F_DUPFD), f[1] = {k};
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
    STEP("raw-close", fd, syscall(SYS_close, k));
#pragma clang diagnostic pop
    say("child", image(self, 0, 1, f), 0, -1);
}
static void flag_bits(char *self, const char *how) {
    static const int bits[] = {2, 3, 4, 5, 8, 0x100, 0x10001, -1, 0};
    seed("base\n");
    int fd = must_open(O_WRONLY), k = !strcmp(how, "high")   ? fd
                                      : !strcmp(how, "dup2") ? dup2(fd, 40)
                                                             : copy_or_host(fd, F_DUPFD);
    for (size_t i = 0; i < sizeof bits / sizeof *bits; i++) {
        char w[32];
        snprintf(w, sizeof w, "set-%x", (unsigned)bits[i]);
        STEP(w, -1, fcntl(k, F_SETFD, bits[i]));
        STEP("get", -1, fcntl(k, F_GETFD));
        int d = dup(k);
        STEP("dup-get", -1, fcntl(d, F_GETFD));
        close(d);
        fflush(stdout);
        pid_t pid = fork();
        if (!pid) {
            STEP("fork-get", -1, fcntl(k, F_GETFD));
            PUT("fork-w", k, "f\n");
            if (strcmp(how, "high")) {
                int h = host_at(40);
                say("fork-host", h, 0, -1);
                PUT("fork-host-w", h, "no\n");
            }
            fflush(stdout);
            _exit(0);
        }
        reap(pid);
        if (strcmp(how, "dup2"))
            say("image-exit", image(self, (int)(i & 1), 1, &k), 0, -1);
    }
    PUT("w", k, "end\n");
}
static int copy_kind(int fd, const char *how) {
    return !strcmp(how, "high")   ? fd
           : !strcmp(how, "dup2") ? dup2(fd, 40)
                                  : copy_or_host(fd, F_DUPFD);
}
static void full_table(const char *how) { // close-on-fork set while no number is free
    seed("base\n");
    int fd = must_open(O_WRONLY), k = copy_kind(fd, how), null = open("/dev/null", O_RDONLY),
        last = -1, before = -1;
    struct rlimit l = {64, 64};
    if (null < 0 || setrlimit(RLIMIT_NOFILE, &l)) {
        perror("routed: host condition not met: descriptor limit");
        exit(7);
    }
    for (int n; (n = fcntl(null, F_DUPFD, 0)) >= 0;) {
        before = last;
        last = n;
    }
    say("full", -1, errno, -1);
    STEP("set-2", -1, fcntl(k, F_SETFD, FD_CLOFORK));
    STEP("get", -1, fcntl(k, F_GETFD));
    say("still-full", fcntl(null, F_DUPFD, 0), errno, -1);
    close(last);
    close(before);
    fflush(stdout);
    pid_t pid = fork();
    if (!pid) {
        STEP("fork-get", -1, fcntl(k, F_GETFD));
        PUT("fork-w", k, "f\n");
        _exit(0);
    }
    say("child-exit", reap(pid), 0, -1);
    PUT("w", k, "end\n");
}
static void ioctl_bits(const char *how) { // FIOCLEX and FIONCLEX change close-on-exec only
    seed("base\n");
    int fd = must_open(O_WRONLY), k = copy_kind(fd, how),
        fork_bit = strcmp(how, "dup2") ? FD_CLOFORK : 0;
    for (int i = 0; i < 2; i++) {
        if (!i && !fork_bit)
            continue;
        STEP("set", -1, fcntl(k, F_SETFD, i ? 0 : fork_bit));
        STEP("fioclex", -1, ioctl(k, FIOCLEX));
        STEP("get", -1, fcntl(k, F_GETFD));
        STEP("fionclex", -1, ioctl(k, FIONCLEX));
        STEP("get", -1, fcntl(k, F_GETFD));
        fflush(stdout);
        pid_t pid = fork();
        if (!pid) {
            STEP("fork-get", -1, fcntl(k, F_GETFD));
            PUT("fork-w", k, "f\n");
            _exit(0);
        }
        say("child-exit", reap(pid), 0, -1);
    }
    PUT("w", k, "end\n");
}
static void vector_write(int flags, int low) {
    struct iovec v[3] = {{"aa", 2}, {"", 0}, {"b", 1}}, many[1025];
    for (int i = 0; i < 1025; i++)
        many[i] = v[1];
    seed("base\n");
    int fd = must_open(flags), k = low ? dup2(fd, 40) : fd;
    STEP("pwritev-1", fd, pwritev(k, v, 3, 1));
    STEP("pwritev-past", fd, pwritev(k, v, 3, 9));
    STEP("neg", fd, pwritev(k, v, 3, -1));
    STEP("parts-0", fd, pwritev(k, v, 0, 0));
    STEP("parts-1025", fd, pwritev(k, many, 1025, 0));
    STEP("empty", fd, pwritev(k, v + 1, 1, 30));
    PUT("w1", k, "one\n");
}
static void vector_read(int flags, int low) {
    char a[2], b[30];
    struct iovec v[2] = {{a, 2}, {b, 30}};
    seed("base\n");
    int fd = must_open(flags), k = low == 2 ? copy_or_host(fd, F_DUPFD) : low ? dup2(fd, 40) : fd;
    STEP("readv", fd, readv(k, v, 2));
    STEP("preadv", fd, preadv(k, v, 2, 1));
    STEP("readv-end", fd, readv(k, v, 2));
    STEP("seek0", fd, lseek(fd, 0, SEEK_SET));
    memset(a, 0, 2);
    memset(b, 0, 30);
    STEP("again", fd, readv(k, v, 2));
    say("bytes-ok", !memcmp(a, "ba", 2) && !memcmp(b, "se\n", 4), 0, -1);
}
static void vector_edges(void) {
    char a[2], b[30], *hole = mmap(0, 0x4000, PROT_NONE, MAP_ANON | MAP_PRIVATE, -1, 0);
    struct iovec v[2] = {{a, 2}, {b, 30}}, bad[2] = {{a, 2}, {hole, 8}},
                 first[2] = {{hole, 8}, {a, 2}}, big[2] = {{a, 2}, {b, INT_MAX}}, many[1025];
    for (int i = 0; i < 1025; i++)
        many[i] = (struct iovec){b, 0};
    seed("base\n");
    int fd = must_open(O_RDWR | O_APPEND), w = must_open(O_WRONLY | O_APPEND);
    STEP("parts-0", fd, readv(fd, v, 0));
    STEP("parts-1025", fd, readv(fd, many, 1025));
    STEP("neg", fd, preadv(fd, v, 2, -1));
    STEP("empty", fd, readv(fd, many, 3));
    STEP("over", fd, readv(fd, big, 2));
    STEP("list-bad", fd, readv(fd, (struct iovec *)(void *)hole, 2));
    STEP("wronly", w, readv(w, v, 2));
    STEP("bad-second", fd, readv(fd, bad, 2));
    STEP("seek0", fd, lseek(fd, 0, SEEK_SET));
    STEP("bad-first", fd, readv(fd, first, 2));
    STEP("seek0", fd, lseek(fd, 0, SEEK_SET));
    STEP("p-bad-second", fd, preadv(fd, bad, 2, 0));
    STEP("past", fd, preadv(fd, v, 2, 50));
    STEP("good", fd, readv(fd, v, 2));
    say("good-ok", !memcmp(a, "ba", 2) && !memcmp(b, "se\n", 3), 0, -1);
}
static void last_address(void) { // ranges that end past the last address, and bad attribute lists
    char *top = (char *)(UINTPTR_MAX - 7), a[4] = "abc",
         *hole = mmap(0, 0x4000, PROT_NONE, MAP_ANON | MAP_PRIVATE, -1, 0);
    struct iovec one = {top, 8}, two[2] = {{a, 3}, {top, 8}}, *end = (struct iovec *)(void *)top,
                 *near = (struct iovec *)(void *)(top - 8);
    struct attrlist list = {ATTR_BIT_MAP_COUNT, 0, ATTR_CMN_MODTIME, 0, 0, 0, 0};
    struct timespec t = {1000, 0};
    seed("base\n0123456789\n");
    int fd = must_open(O_RDWR | O_APPEND), p = must_open(O_RDWR);
    STEP("write-4", fd, write(fd, top, 4));
    STEP("write-8", fd, write(fd, top, 8));
    STEP("plain-write", p, write(p, top, 8));
    STEP("pwrite", p, pwrite(p, top, 8, 2));
    STEP("writev", fd, writev(fd, &one, 1));
    STEP("read", p, read(p, top, 8));
    STEP("readv", p, readv(p, &one, 1));
    STEP("readv-later", p, readv(p, two, 2));
    STEP("preadv", p, preadv(p, &one, 1, 0));
    say("filled", memcmp(a, "abc", 3) != 0, 0, a[0]);
    STEP("writev-list", fd, writev(fd, near, 1));
    STEP("pwritev-list", p, pwritev(p, end, 1, 0));
    STEP("readv-list", p, readv(p, near, 1));
    STEP("preadv-list", p, preadv(p, end, 1, 0));
    STEP("times-list-end", fd, fsetattrlist(fd, top, &t, sizeof t, 0));
    STEP("times-list-hole", fd, fsetattrlist(fd, hole, &t, sizeof t, 0));
    STEP("times-end", fd, fsetattrlist(fd, &list, top - 8, sizeof t, 0));
    STEP("times-hole", fd, fsetattrlist(fd, &list, hole, sizeof t, 0));
    STEP("times-closed", fd, fsetattrlist(9999, hole, &t, sizeof t, 0));
    char dir[1100], out[64];
    snprintf(dir, sizeof dir, "%s", path);
    *strrchr(dir, '/') = 0;
    int d = open(dir, O_RDONLY | O_DIRECTORY);
    errno = 0;
    long r = getattrlistbulk(d, hole, out, sizeof out, FSOPT_PACK_INVAL_ATTRS);
    say("entries-list-hole", r, errno, -1);
    PUT("goes-on", fd, "end\n");
}
static void last_address_part(void) { // a readable part, then one that ends past the last address
    char a[4] = "abc";
    struct iovec two[2] = {{a, 3}, {(char *)(UINTPTR_MAX - 7), 8}};
    seed("base\n");
    int fd = must_open(O_RDWR | O_APPEND);
    STEP("writev", fd, writev(fd, two, 2));
    PUT("goes-on", fd, "end\n");
}
static int raw_close_of(int k) {
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
    return syscall(SYS_close, k);
#pragma clang diagnostic pop
}
static int copy_any(const char *what, int fd, int cmd) {
    errno = 0;
    int k = fcntl(fd, cmd, 40), e = errno;
    say(what, k, e, -1);
    return k < 0 ? host_at(40) : k;
}
static void drain(const char *what, int fd) { // what the pipe holds, with its bytes
    char b[64], line[160];
    struct pollfd p = {fd, POLLIN, 0};
    long n = poll(&p, 1, 0) > 0 ? read(fd, b, sizeof b) : 0;
    for (long i = 0; i < n; i++)
        if (b[i] == '\n')
            b[i] = '|';
    int k = snprintf(line, sizeof line, "routed: %s %s ret=%ld bytes=%.*s\n", name, what, n,
                     n > 0 ? (int)n : 0, b);
    (void)!write(1, line, (size_t)k);
}
static void stale_fork(
    int host_first) { // the only low copy is closed on fork; the child copies the original at once
    seed("base\n");
    int fd = must_open(O_WRONLY);
    for (int i = 0; i < 2; i++) {
        int up[2], down[2], k = copy_any("copy", fd, F_DUPFD);
        if (pipe(up) || pipe(down))
            exit(2);
        STEP("clofork", -1, fcntl(k, F_SETFD, FD_CLOFORK));
        fflush(stdout);
        pid_t pid = fork();
        if (!pid) {
            int p[2] = {-1, -1}, h = -1;
            if (host_first) {
                if (pipe(p))
                    _exit(9);
                h = fcntl(p[1], F_DUPFD, 40);
            }
            int c = copy_any("child-copy", fd, i ? F_DUPFD_CLOEXEC : F_DUPFD);
            PUT("child-w", c, "c1\n");
            STEP("child-orig", fd, 0);
            say("child-getfd", fcntl(c, F_GETFD), 0, -1);
            if (host_first) {
                say("child-host", h, 0, -1);
                PUT("child-host-w", h, "hh\n");
                drain("child-pipe", p[0]);
            }
            close(c);
            PUT("child-w2", fd, "c2\n");
            put_all(up[1], "x", 1);
            char g;
            get_all(down[0], &g, 1);
            _exit(0);
        }
        char c;
        get_all(up[0], &c, 1);
        PUT("parent-copy", k, "p1\n");
        PUT("parent", fd, "p2\n");
        put_all(down[1], "g", 1);
        say("child-exit", reap(pid), 0, -1);
        STEP("close", -1, close(k));
        for (int j = 0; j < 2; j++) {
            close(up[j]);
            close(down[j]);
        }
    }
}
static void stale_close(void) { // closed past the library, then copied again
    seed("base\n");
    int fd = must_open(O_WRONLY);
    for (int i = 0; i < 2; i++) {
        int k = copy_any("copy", fd, F_DUPFD);
        say("raw-close", raw_close_of(k), 0, -1);
        errno = 0;
        long n = write(k, "xx\n", 3);
        say("closed-w", n, errno, -1);
        k = copy_any("again", fd, i ? F_DUPFD_CLOEXEC : F_DUPFD);
        PUT("w", k, "one\n");
        PUT("orig", fd, "two\n");
        say("getfd", fcntl(k, F_GETFD), 0, -1);
        STEP("close", -1, close(k));
    }
}
static int thread_copy, thread_go[2], thread_back[2];
static void *closer(void *a) {
    (void)a;
    char c;
    get_all(thread_go[0], &c, 1);
    close(thread_copy);
    put_all(thread_back[1], "x", 1);
    return 0;
}
static void stale_thread(void) { // another thread closes the only copy between two copies
    seed("base\n");
    int fd = must_open(O_WRONLY);
    pthread_t t;
    if (pipe(thread_go) || pipe(thread_back))
        exit(2);
    thread_copy = copy_any("copy", fd, F_DUPFD);
    pthread_create(&t, 0, closer, 0);
    put_all(thread_go[1], "g", 1);
    char c;
    get_all(thread_back[0], &c, 1);
    int k = copy_any("again", fd, F_DUPFD);
    PUT("w", k, "one\n");
    PUT("orig", fd, "two\n");
    pthread_join(t, 0);
}
static void raw_reuse(char *self,
                      int how) { // the number is closed past the library, then a pipe takes it
    seed("base\n");
    int fd = must_open(O_WRONLY), p[2];
    if (pipe(p))
        exit(2);
    for (int i = 0; i < 2; i++) {
        int k = copy_any("copy", fd, F_DUPFD);
        PUT("w", k, "copy\n");
        say("raw-close", raw_close_of(k), 0, -1);
        int h = fcntl(p[1], F_DUPFD, 40);
        say("host", h, 0, -1);
        if (i) {
            struct stat st;
            int r = fstat(h, &st);
            say("host-fifo", r ? -1 : S_ISFIFO(st.st_mode) != 0, 0, -1);
        }
        PUT("host-w", h, "pipe\n");
        drain("pipe", p[0]);
        say("image-exit", image(self, how, 1, &h), 0, -1);
        drain("image-pipe", p[0]);
        int n = copy_any("next", fd, F_DUPFD);
        PUT("next-w", n, "next\n");
        close(n);
        close(h);
        PUT("orig", fd, "o\n");
    }
}
static char pattern(size_t i) { return (char)(i * 7 + i / 251 + i / 65537); }
static void fill_file(size_t size) {
    char *b = malloc(size);
    for (size_t i = 0; i < size; i++)
        b[i] = pattern(i);
    int fd = open(path, O_CREAT | O_EXCL | O_WRONLY, 0644);
    for (size_t d = 0; d < size;) {
        ssize_t n = write(fd, b + d, size - d);
        if (n <= 0) {
            perror("routed: fill");
            exit(2);
        }
        d += (size_t)n;
    }
    close(fd);
    free(b);
}
static long wrong(const struct iovec *v, int count, size_t from, long n) {
    long bad = 0;
    size_t done = 0;
    for (int i = 0; i < count && n > 0; i++)
        for (size_t j = 0; j < v[i].iov_len && done < (size_t)n; j++, done++)
            bad += ((char *)v[i].iov_base)[j] != pattern(from + done);
    return bad;
}
static void readv_big(int flags, int low) {
    size_t size = 5u << 20;
    fill_file(size);
    char *b = malloc(6u << 20);
    struct iovec v[4] = {
        {b, 700001}, {b, 0}, {b + 700001, 1u << 20}, {b + 700001 + (1u << 20), 2u << 20}};
    int fd = must_open(flags), k = low ? copy_or_host(fd, F_DUPFD) : fd;
    long n = STEP("readv", fd, readv(k, v, 4));
    say("wrong", wrong(v, 4, 0, n), 0, -1);
    memset(b, 0, 6u << 20);
    size_t from = n > 0 ? (size_t)n : 0;
    n = STEP("readv-end", fd, readv(k, v, 4));
    say("wrong", wrong(v, 4, from, n), 0, -1);
    memset(b, 0, 6u << 20);
    n = STEP("preadv", fd, preadv(k, v, 4, 123));
    say("wrong", wrong(v, 4, 123, n), 0, -1);
    struct iovec one = {b, 1u << 20}, over = {b, (1u << 20) + 1};
    STEP("preadv-at", fd, preadv(k, &one, 1, 0));
    n = STEP("preadv-over", fd, preadv(k, &over, 1, 0));
    say("wrong", wrong(&over, 1, 0, n), 0, -1);
    STEP("eof", fd, readv(k, v, 4));
}
static void readv_bad(void) { // a part that cannot be filled, before and after one transfer
    fill_file(5u << 20);
    size_t good = 0x8000;
    char *room = mmap(0, good + 0x4000, PROT_READ | PROT_WRITE, MAP_ANON | MAP_PRIVATE, -1, 0),
         *b = malloc(3u << 20);
    mprotect(room + good, 0x4000, PROT_NONE);
    int fd = must_open(O_RDWR | O_APPEND), d = dup(fd);
    struct {
        const char *what;
        struct iovec v[2];
    } t[] = {{"whole-then-bad", {{b, 1500000}, {room + good, 64}}},
             {"small-then-bad", {{b, 2}, {room + good, 64}}},
             {"part-bad", {{b, 1500000}, {room + good - 5000, 9000}}},
             {"block-bad", {{b, 0x4000}, {room, good + 64}}}};
    for (size_t i = 0; i < 4; i++) {
        STEP("seek", fd, lseek(fd, 0, SEEK_SET));
        STEP(t[i].what, fd, readv(fd, t[i].v, 2));
        say("copy-sees", 0, 0, at(d));
        STEP("p", fd, preadv(fd, t[i].v, 2, 0));
    }
}
static void readv_shared(void) { // a copy in another process moves the position after a failed call
    seed("0123456789\n");
    int fd = must_open(O_RDWR | O_APPEND), up[2], down[2];
    if (pipe(up) || pipe(down))
        exit(2);
    fflush(stdout);
    pid_t pid = fork();
    if (!pid) {
        char g;
        get_all(down[0], &g, 1);
        STEP("child-sees", fd, 0);
        PUT("child-append", fd, "cc\n");
        put_all(up[1], "x", 1);
        get_all(down[0], &g, 1);
        STEP("child-seek", fd, lseek(fd, 1, SEEK_SET));
        put_all(up[1], "x", 1);
        _exit(0);
    }
    char a[2], c, *hole = mmap(0, 0x4000, PROT_NONE, MAP_ANON | MAP_PRIVATE, -1, 0);
    struct iovec bad[2] = {{a, 2}, {hole, 8}};
    for (int i = 0; i < 2; i++) {
        STEP("bad", fd, readv(fd, bad, 2));
        put_all(down[1], "g", 1);
        get_all(up[0], &c, 1);
        STEP("after", fd, 0);
    }
    reap(pid);
}
static void times_far(void) {
    static const long long s[] = {4294967296LL,  9223372036LL,  9223372037LL, INT64_MAX,
                                  -9223372036LL, -9223372037LL, INT64_MIN};
    seed("base\n");
    for (int i = 0; i < 7; i++)
        for (int j = 0; j < 2; j++) {
            char w[32];
            snprintf(w, sizeof w, "far%d-%d", i, j);
            fact_times(O_WRONLY | O_APPEND, (long)s[i], j ? 2000000000L : 0, w);
        }
}
static void times_now(void) { // now and omit, for a descriptor
    seed("base\n");
    int fd = must_open(O_WRONLY | O_APPEND);
    struct stat st;
    struct timespec set[2] = {{1000, 7}, {2000, 9}}, now[2] = {{5, UTIME_OMIT}, {5, UTIME_NOW}},
                    omit[2] = {{5, UTIME_NOW}, {5, UTIME_OMIT}},
                    none[2] = {{0, UTIME_OMIT}, {0, UTIME_OMIT}};
    STEP("set", fd, futimens(fd, set));
    STEP("omit-m", fd, futimens(fd, omit));
    fstat(fd, &st);
    say("m-kept", (long)st.st_mtimespec.tv_sec, 0, st.st_mtimespec.tv_nsec);
    STEP("none", fd, futimens(fd, none));
    fstat(fd, &st);
    say("m-kept", (long)st.st_mtimespec.tv_sec, 0, st.st_mtimespec.tv_nsec);
    STEP("now-m", fd, futimens(fd, now));
    fstat(fd, &st);
    say("m-changed", st.st_mtimespec.tv_sec != 2000, 0, -1);
    STEP("set", fd, futimens(fd, set));
    STEP("null", fd, futimens(fd, 0));
    fstat(fd, &st);
    say("m-changed", st.st_mtimespec.tv_sec != 2000, 0, -1);
}
static void nc_case(void) { // the library's own name for fcntl, called without an argument where
                            // the command takes none
    seed("base\n");
    int all[2] = {open("/dev/null", O_RDWR), must_open(O_RDWR)};
    char where[1024];
    for (int i = 0; i < 2; i++) {
        int f = all[i];
        STEP("nc-getfl", -1, nc_fcntl(f, F_GETFL));
        STEP("nc-getfd", -1, nc_fcntl(f, F_GETFD));
        STEP("nc-setfd", -1, nc_fcntl(f, F_SETFD, 1));
        STEP("nc-getfd", -1, nc_fcntl(f, F_GETFD));
        STEP("nc-setfl", -1, nc_fcntl(f, F_SETFL, O_NONBLOCK));
        STEP("nc-getfl", -1, nc_fcntl(f, F_GETFL));
        *where = 0;
        STEP("nc-path", -1, nc_fcntl(f, F_GETPATH, where));
        say("nc-path-ok",
            !strcmp(strrchr(where, '/') ? strrchr(where, '/') : "",
                    i ? strrchr(path, '/') : "/null"),
            0, -1);
        STEP("nc-closed", -1, nc_fcntl(999, F_GETFL));
    }
}
static void dot_times(const char *dir, int folder) { // the path "." relative to a descriptor
    seed("base\n");
    char d[1100];
    snprintf(d, sizeof d, "%s/%s.d", dir, name);
    if (folder) {
        errno = 0;
        int m = mkdir(d, 0755);
        say("mkdir", m, errno, -1);
    }
    int fd = folder ? open(d, O_RDONLY | O_DIRECTORY) : must_open(O_RDWR);
    struct timespec first[2] = {{900000000, 1}, {950000000, 2}},
                    t[2] = {{1000000000, 5}, {1100000000, 7}};
    struct stat st;
    STEP("futimens", -1, futimens(fd, first));
    errno = 0;
    int r = utimensat(fd, ".", t, 0);
    say("dot", r, errno, -1);
    fstat(fd, &st);
    say("mtime", (long)st.st_mtimespec.tv_sec, 0, st.st_mtimespec.tv_nsec);
}
static void dir_child(char *self, const char *dir) { // the child itself uses the copies of a folder
    int d = open(dir, O_RDONLY | O_DIRECTORY), k = copy_or_host(d, F_DUPFD),
        c = fcntl(d, F_DUPFD_CLOEXEC, 60);
    say("copy2", c, 0, -1);
    seed("base\n");
    say("image-exit", dir_run(self, d, k, c), 0, -1);
}
static int dir_after(char **argv) {
    name = "image";
    int k = atoi(argv[4]);
    struct stat a;
    errno = 0;
    int x = fstat(k, &a), e = errno;
    say("dir-fstat", x, e, -1);
    int same = !x && S_ISDIR(a.st_mode) && a.st_ino == strtoull(argv[2], 0, 10);
    say("dir-same", same, 0, -1);
    errno = 0;
    int w = fchdir(k);
    say("dir-fchdir", w, errno, -1);
    errno = 0;
    int f = open(argv[3], O_RDONLY);
    say("dir-open", f < 0 ? -1 : 0, errno, -1);
    int g = -1;
    if (argv[5]) {
        errno = 0;
        g = fcntl(atoi(argv[5]), F_GETFD);
        say("dir-cloexec", g, errno, -1);
    }
    return same && !w && f >= 0 && g < 0 ? 0 : 1;
}

int main(int argc, char **argv) {
    if (argc >= 5 && !strcmp(argv[1], "dir-after-exec"))
        return dir_after(argv);
    if (argc == 4 && !strcmp(argv[1], "nest")) {
        name = "nest";
        snprintf(path, sizeof path, "%s", argv[2]);
        nest_image(argv[0], atoi(argv[3]));
        return 0;
    }
    if (argc >= 5 && !strcmp(argv[1], "copies-after-exec")) {
        name = "image";
        snprintf(path, sizeof path, "%s", argv[3]);
        if (strcmp(argv[2], "-")) {
            char c;
            int wait = atoi(argv[2]);
            if (!get_all(wait, &c, 1)) { // without the byte the order of the lines is open
                printf("routed: image no wait byte\n");
                return 8;
            }
            close(wait);
        }
        for (int i = 4; i < argc; i++) {
            int fd = atoi(argv[i]);
            char w[32];
            snprintf(w, sizeof w, "copy%d", i - 4);
            raw_flags(w, fd);
            PUT(w, fd, "img\n");
        }
        return 0;
    }
    if (argc == 5 && !strcmp(argv[1], "after-exec")) {
        name = "exec";
        snprintf(path, sizeof path, "%s", argv[3]);
        int fd = atoi(argv[4]);
        flag_line("exec-getfl", fd);
        PUT("exec-write", fd, "after\n");
        return 0;
    }
    if (argc != 3)
        return 2;
    name = argv[1];
    snprintf(path, sizeof path, "%s/%s.txt", argv[2], name);
#define IS(x) (!strcmp(name, x))
    int fd, fd2;
    pid_t pid;
    fprintf(stderr, "folder: %s\n", argv[2]); // the folder in use; the program never reads HOME
    if (IS("bare")) {
        seed("base\n");
        fd = must_open(O_WRONLY | O_APPEND);
        PUT("w1", fd, "one\n");
        PUT("w2", fd, "two\n");
    } else if (IS("creat")) {
        fd = must_open(O_WRONLY | O_CREAT | O_APPEND);
        PUT("w1", fd, "one\n");
        PUT("w2", fd, "two\n");
    } else if (IS("creat-old")) {
        seed("base\n");
        fd = must_open(O_WRONLY | O_CREAT | O_APPEND);
        PUT("w1", fd, "one\n");
    } else if (IS("excl")) {
        fd = must_open(O_WRONLY | O_CREAT | O_EXCL | O_APPEND);
        PUT("w1", fd, "one\n");
    } else if (IS("excl-old")) {
        seed("base\n");
        errno = 0;
        fd = open(path, O_WRONLY | O_CREAT | O_EXCL | O_APPEND, 0644);
        say("open", fd < 0 ? -1 : 0, errno, -1);
    } else if (IS("open-only")) {
        seed("base\n");
        fd = must_open(O_WRONLY | O_APPEND);
    } else if (IS("getfl-raw") || IS("getfl-odd")) {
        getfl_raw(IS("getfl-odd"));
    } else if (IS("copies")) {
        copies();
        return 0;
    } else if (IS("edges"))
        edges();
    else if (IS("faults")) {
        faults();
        return 0;
    } else if (IS("dupfd-num") || IS("dupfd-low"))
        numbers(IS("dupfd-low"));
    else if (IS("stdio") || IS("low-stdio"))
        stdio_case(IS("low-stdio"));
    else if (IS("times") || IS("rdonly-times"))
        times_case(IS("times") ? O_WRONLY | O_APPEND : O_RDONLY, 0);
    else if (IS("times-odd"))
        times_odd();
    else if (IS("times-kept") || IS("times-kept-rdonly") ||
             IS("times-kept-host")) { // the test reads the stored times
        if (IS("times-kept-host"))
            snprintf(path, sizeof path, "%s/hostfile.txt", argv[2]);
        else
            seed("base\n");
        fd = must_open(IS("times-kept") ? O_WRONLY | O_APPEND : O_RDONLY);
        struct timespec t[2] = {{1000000000, 5}, {1100000000, 7}};
        STEP("futimens", fd, futimens(fd, t));
        STEP("fsync", fd, fsync(fd));
        return 0;
    } else if (IS("times-omit-m-host") || IS("times-omit-a-host")) {
        // The host's file has old times, and the call leaves one of the two out.
        snprintf(path, sizeof path, "%s/hostfile.txt", argv[2]);
        fd = must_open(O_RDONLY);
        struct timespec t[2] = {{1000000000, 5}, {1100000000, 7}};
        t[IS("times-omit-m-host")].tv_nsec = UTIME_OMIT;
        struct stat st;
        fstat(fd, &st);
        say("mtime", (long)st.st_mtimespec.tv_sec, 0, st.st_mtimespec.tv_nsec);
        STEP("futimens", fd, futimens(fd, t));
        fstat(fd, &st);
        say("mtime", (long)st.st_mtimespec.tv_sec, 0, st.st_mtimespec.tv_nsec);
        STEP("fsync", fd, fsync(fd));
        return 0;
    } else if (!strncmp(name, "spawn-", 6))
        spawn_case(argv[0], name + 6);
    else if (IS("copy-reuse"))
        reuse_case(argv[0]);
    else if (IS("raw-close"))
        raw_close(argv[0]);
    else if (!strncmp(name, "flags-", 6))
        flag_bits(argv[0], name + 6);
    else if (!strncmp(name, "full-", 5))
        full_table(name + 5);
    else if (!strncmp(name, "ioctl-", 6))
        ioctl_bits(name + 6);
    else if (IS("pwritev") || IS("plain-pwritev") || IS("low-pwritev"))
        vector_write(IS("plain-pwritev") ? O_WRONLY : O_WRONLY | O_APPEND, IS("low-pwritev"));
    else if (IS("readv") || IS("plain-readv") || IS("low-readv"))
        vector_read(IS("plain-readv") ? O_RDWR : O_RDWR | O_APPEND, IS("low-readv"));
    else if (IS("plain-low-readv"))
        vector_read(O_RDWR, 1);
    else if (IS("copy-readv") || IS("plain-copy-readv"))
        vector_read(IS("copy-readv") ? O_RDWR | O_APPEND : O_RDWR, 2);
    else if (IS("readv-edges"))
        vector_edges();
    else if (IS("last-address"))
        last_address();
    else if (IS("last-address-part"))
        last_address_part();
    else if (IS("stale-fork"))
        stale_fork(0);
    else if (IS("stale-fork-host"))
        stale_fork(1);
    else if (IS("stale-close"))
        stale_close();
    else if (IS("stale-thread"))
        stale_thread();
    else if (IS("raw-reuse"))
        raw_reuse(argv[0], 0);
    else if (IS("raw-reuse-exec"))
        raw_reuse(argv[0], 1);
    else if (IS("readv-big"))
        readv_big(O_RDWR | O_APPEND, 0);
    else if (IS("plain-readv-big"))
        readv_big(O_RDONLY, 0);
    else if (IS("copy-readv-big"))
        readv_big(O_RDWR | O_APPEND, 1);
    else if (IS("readv-bad"))
        readv_bad();
    else if (IS("readv-shared"))
        readv_shared();
    else if (IS("times-far"))
        times_far();
    else if (IS("times-now"))
        times_now();
    else if (IS("fcntl-nc"))
        nc_case();
    else if (IS("times-dot-file") || IS("times-dot-dir"))
        dot_times(argv[2], IS("times-dot-dir"));
    else if (IS("dir-inode")) {
        struct stat a, b;
        int d = open(argv[2], O_RDONLY | O_DIRECTORY);
        say("fstat", fstat(d, &a), 0, -1);
        say("stat", stat(argv[2], &b), 0, -1);
        say("ino-same", a.st_ino == b.st_ino, 0, -1);
        say("dev-same", a.st_dev == b.st_dev, 0, -1);
        return 0;
    } else if (IS("dir-dupfd-child")) {
        dir_child(argv[0], argv[2]);
        return 0;
    } else if (IS("stream-exit")) {
        fflush(stdout);
        pid = fork();
        if (!pid) {
            streams("exit");
            exit(0);
        }
        say("child-exit", reap(pid), 0, -1);
    } else if (!strncmp(name, "stream-", 7))
        streams(name + 7);
    else if (IS("redirect") || IS("plain-redirect"))
        redirect(IS("redirect") ? O_WRONLY | O_APPEND : O_WRONLY);
    else if (IS("low-read"))
        low_read();
    else if (IS("setfd"))
        setfd_case(argv[0]);
    else if (!strncmp(name, "part-", 5))
        part_case(name + 5);
    else if (IS("plain-dupfd-exec"))
        copy_image(argv[0], 0, O_WRONLY, F_DUPFD);
    else if (IS("plain-dupfd-self")) {
        copy_image(argv[0], 9, O_WRONLY, F_DUPFD);
        return 5;
    } else if (IS("plain-dupfd-spawn"))
        copy_image(argv[0], 1, O_WRONLY, F_DUPFD);
    else if (IS("plain-dupfd-spawn-none"))
        copy_image(argv[0], 2, O_WRONLY, F_DUPFD);
    else if (IS("plain-dupfd-spawn-over"))
        copy_image(argv[0], 3, O_WRONLY, F_DUPFD);
    else if (IS("dupfd-exec"))
        copy_image(argv[0], 0, O_WRONLY | O_APPEND, F_DUPFD);
    else if (IS("dupfd-spawn"))
        copy_image(argv[0], 1, O_WRONLY | O_APPEND, F_DUPFD);
    else if (IS("dir-dupfd-exec")) {
        dir_image(argv[0], argv[2]);
        return 0;
    } else if (IS("host-times")) {
        snprintf(path, sizeof path, "%s/hostfile.txt", argv[2]);
        times_case(O_RDONLY, 1);
    } else if (IS("sync") || IS("rdonly-sync"))
        sync_case(IS("sync") ? O_WRONLY | O_APPEND : O_RDONLY);
    else if (IS("fault-bytes")) {
        fault_bytes();
        return 0;
    } else if (IS("fault-none")) {
        fault_none();
        return 0;
    } else if (IS("plain-tail"))
        plain_tail();
    else if (IS("exec-cloexec")) {
        seed("base\n");
        fd = must_open(O_WRONLY | O_APPEND);
        PUT("w1", fd, "one\n");
        int f[2] = {fd, fcntl(fd, F_DUPFD_CLOEXEC, 40)};
        say("copy", f[1], errno, -1);
        say("image-exit", run_image(argv[0], 2, f), 0, -1);
        PUT("w2", f[1], "two\n");
        raw_flags("after", f[1]);
    } else if (IS("folder")) {
        folder_open(argv[2]);
        return 0;
    } else if (IS("exec-copies") || IS("exec-low") || IS("plain-exec-low"))
        exec_copies(argv[0], !IS("exec-copies"),
                    IS("plain-exec-low") ? O_WRONLY : O_WRONLY | O_APPEND);
    else if (IS("fork-setfl"))
        fork_setfl();
    else if (IS("each")) {
        each();
        return 0;
    } else if (IS("synced") || IS("plain-synced"))
        synced(IS("synced") ? O_WRONLY | O_APPEND : O_WRONLY);
    else if (IS("map-plain") || IS("map-setfl") || IS("map-append")) {
        snprintf(path, sizeof path, "%s/hostfile.txt", argv[2]);
        mapped(IS("map-append") ? O_RDONLY | O_APPEND : O_RDONLY, IS("map-setfl"));
        return 0;
    } else if (IS("map-then-append")) {
        snprintf(path, sizeof path, "%s/hostfile.txt", argv[2]);
        map_then_append();
        return 0;
    } else if (IS("absent")) {
        errno = 0;
        fd = open(path, O_WRONLY | O_APPEND);
        say("open", fd < 0 ? -1 : 0, errno, -1);
        return 0;
    } else if (IS("rdonly")) {
        seed("base\n");
        fd = must_open(O_RDONLY | O_APPEND);
        flag_line("getfl", fd);
        PUT("w1", fd, "one\n");
    } else if (IS("rdwr")) {
        char b[16];
        seed("base\n");
        fd = must_open(O_RDWR | O_APPEND);
        STEP("read2", fd, read(fd, b, 2));
        PUT("w1", fd, "one\n");
        STEP("read-end", fd, read(fd, b, 9));
        STEP("pread", fd, pread(fd, b, 9, 0));
    } else if (IS("trunc")) {
        seed("base\n");
        fd = must_open(O_WRONLY | O_APPEND | O_TRUNC);
        PUT("w1", fd, "one\n");
        PUT("w2", fd, "two\n");
    } else if (IS("setfl-add")) {
        seed("base\n");
        fd = must_open(O_RDWR);
        flag_line("getfl0", fd);
        PUT("w0", fd, "B");
        STEP("setfl", fd, fcntl(fd, F_SETFL, O_APPEND));
        flag_line("getfl1", fd);
        PUT("w1", fd, "one\n");
    } else if (IS("setfl-remove")) {
        seed("base\n");
        fd = must_open(O_WRONLY | O_APPEND);
        flag_line("getfl0", fd);
        PUT("w0", fd, "zero\n");
        STEP("setfl", fd, fcntl(fd, F_SETFL, 0));
        flag_line("getfl1", fd);
        STEP("seek0", fd, lseek(fd, 0, SEEK_SET));
        PUT("w1", fd, "ONE");
    } else if (IS("setfl-shared")) {
        seed("base\n");
        fd = must_open(O_WRONLY);
        fd2 = dup(fd);
        STEP("setfl", fd, fcntl(fd, F_SETFL, O_APPEND));
        flag_line("getfl-copy", fd2);
        PUT("copy-w", fd2, "one\n");
        PUT("w", fd, "two\n");
    } else if (IS("getfl")) {
        seed("base\n");
        fd = must_open(O_RDWR);
        flag_line("getfl", fd);
    } else if (IS("plain-dupfd")) {
        seed("base\n");
        fd = must_open(O_WRONLY);
        errno = 0;
        fd2 = fcntl(fd, F_DUPFD, 0);
        say("dupfd", fd2, errno, at(fd));
        if (fd2 >= 0)
            PUT("copy-w", fd2, "ONE");
    } else if (IS("writev") || IS("plain-writev")) {
        struct iovec v[3] = {{"aa", 2}, {"", 0}, {"bbb\n", 4}};
        seed("base\n");
        fd = must_open(IS("writev") ? O_WRONLY | O_APPEND : O_WRONLY);
        STEP("writev", fd, writev(fd, v, 3));
        PUT("w1", fd, "one\n");
    } else if (IS("pwrite") || IS("plain-pwrite")) {
        seed("base\n");
        fd = must_open(IS("pwrite") ? O_WRONLY | O_APPEND : O_WRONLY);
        STEP("pwrite1", fd, pwrite(fd, "PP", 2, 1));
        STEP("pwrite-neg", fd, pwrite(fd, "PP", 2, -1));
        PUT("w1", fd, "one\n");
    } else if (IS("seek")) {
        seed("base\n");
        fd = must_open(O_WRONLY | O_APPEND);
        STEP("seek1", fd, lseek(fd, 1, SEEK_SET));
        PUT("w1", fd, "one\n");
        STEP("seek99", fd, lseek(fd, 99, SEEK_SET));
        PUT("w2", fd, "two\n");
    } else if (IS("dup") || IS("dup2") || IS("dupfd") || IS("dupfd-cloexec")) {
        seed("base\n");
        fd = must_open(O_WRONLY | O_APPEND);
        errno = 0;
        fd2 = IS("dup")    ? dup(fd)
              : IS("dup2") ? dup2(fd, 40)
                           : fcntl(fd, IS("dupfd") ? F_DUPFD : F_DUPFD_CLOEXEC, 0);
        say("copy", fd2, errno, at(fd));
        if (fd2 < 0)
            return 3;
        flag_line("copy-getfl", fd2);
        PUT("w1", fd, "one\n");
        PUT("copy-w", fd2, "two\n");
        STEP("seek0", fd, lseek(fd, 0, SEEK_SET));
        PUT("copy-w2", fd2, "three\n");
        say("first-off", 0, 0, at(fd));
    } else if (IS("fork")) {
        seed("base\n");
        fd = must_open(O_WRONLY | O_APPEND);
        struct peer p = start_peer(1, 0, fd);
        PUT("parent-w", fd, "one\n");
        struct peer ps[2] = {{0}, p};
        put_all(p.go, "w", 1);
        struct answer a;
        if (!get_all(p.back, &a, sizeof a))
            return 4;
        say("child-w", a.result, a.code, a.offset);
        say("parent-off", 0, 0, at(fd));
        PUT("parent-w2", fd, "two\n");
        close(ps[1].go);
        reap(p.pid);
    } else if (IS("exec")) {
        char n[16];
        seed("base\n");
        fd = must_open(O_WRONLY | O_APPEND);
        PUT("w1", fd, "one\n");
        snprintf(n, sizeof n, "%d", fd);
        if ((pid = fork()) == 0) {
            execl(argv[0], argv[0], "after-exec", "-", path, n, (char *)0);
            _exit(6);
        }
        say("child-exit", reap(pid), 0, at(fd));
        PUT("w2", fd, "two\n");
    } else if (IS("two-fds")) {
        seed("base\n");
        fd = must_open(O_WRONLY | O_APPEND);
        fd2 = must_open(O_WRONLY | O_APPEND);
        PUT("a", fd, "a1\n");
        PUT("b", fd2, "b1\n");
        PUT("a", fd, "a2\n");
        PUT("b", fd2, "b2\n");
        say("a-off", 0, 0, at(fd));
    } else if (IS("ftruncate") || IS("plain-ftruncate")) {
        seed("base\n");
        fd = must_open(IS("ftruncate") ? O_WRONLY | O_APPEND : O_WRONLY);
        PUT("w1", fd, "one\n");
        STEP("ftruncate2", fd, ftruncate(fd, 2));
        PUT("w2", fd, "two\n");
        STEP("ftruncate12", fd, ftruncate(fd, 12));
        PUT("w3", fd, "three\n");
    } else if (IS("truncate")) {
        seed("base\n");
        fd = must_open(O_WRONLY | O_APPEND);
        PUT("w1", fd, "one\n");
        STEP("truncate2", fd, truncate(path, 2));
        PUT("w2", fd, "two\n");
    } else if (IS("unlinked")) {
        seed("base\n");
        fd = must_open(O_WRONLY | O_APPEND);
        STEP("unlink", fd, unlink(path));
        PUT("w1", fd, "one\n");
        return 0;
    } else if (IS("zero")) {
        seed("base\n");
        fd = must_open(O_WRONLY | O_APPEND);
        STEP("zero", fd, write(fd, "", 0));
        PUT("w1", fd, "one\n");
        STEP("seek1", fd, lseek(fd, 1, SEEK_SET));
        STEP("zero", fd, write(fd, "", 0));
    } else if (IS("hostfile")) {
        fd = must_open(O_WRONLY | O_APPEND);
        PUT("w1", fd, "one\n");
        PUT("w2", fd, "two\n");
    } else if (IS("plain-truncate")) {
        seed("base\n");
        errno = 0;
        int cut = truncate(path, 2);
        say("truncate2", cut, errno, -1);
    } else if (IS("plain-unlink")) {
        seed("base\n");
        errno = 0;
        int gone = unlink(path);
        say("unlink", gone, errno, -1);
        return 0;
    } else if (IS("big") || IS("plain-big") || IS("big16") || IS("big64") || IS("big256") ||
               IS("plain-writev-big")) {
        size_t n = IS("big16")    ? 16 << 20
                   : IS("big64")  ? 64 << 20
                   : IS("big256") ? 256 << 20
                                  : 3 << 20;
        char *b = malloc(n);
        for (size_t i = 0; i < n; i++)
            b[i] = (char)('a' + i % 23);
        seed("base\n");
        fd = must_open(IS("plain-big") || IS("plain-writev-big") ? O_WRONLY : O_WRONLY | O_APPEND);
        struct iovec half[2] = {{b, n / 2}, {b + n / 2, n - n / 2}};
        STEP("big", fd, IS("plain-writev-big") ? writev(fd, half, 2) : write(fd, b, n));
        PUT("w1", fd, "one\n");
    } else if (IS("control")) {
        seed("base\n");
        fd = must_open(O_WRONLY);
        PUT("w1", fd, "one\n");
        PUT("w2", fd, "two\n");
        STEP("seek1", fd, lseek(fd, 1, SEEK_SET));
        PUT("w3", fd, "X");
    } else if (IS("two-ab")) {
        writers(2, "0w1w0w1w", -1);
        return 0;
    } else if (IS("two-ba")) {
        writers(2, "1w0w0w1w", -1);
        return 0;
    } else if (IS("two-big")) {
        writers(2, "0b1w1b0w", -1);
        return 0;
    } else if (IS("three")) {
        writers(3, "2w0w1w1w0w2w", -1);
        return 0;
    } else if (IS("eight")) {
        writers(8, "0w1w2w3w4w5w6w7w7w6w5w4w3w2w1w0w", -1);
        return 0;
    } else if (IS("other")) {
        writers(2, "0w1o0w1e0w", O_WRONLY);
        return 0;
    } else if (IS("other-trunc")) {
        writers(2, "0w1f0w", O_WRONLY);
        return 0;
    } else if (IS("together")) {
        together();
        return 0;
    } else
        return 2;
    final_bytes();
    return 0;
}
