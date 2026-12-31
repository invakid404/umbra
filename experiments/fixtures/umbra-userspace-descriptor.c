/*
 * Routed descriptor cases, paired with umbra-userspace-descriptorstd.rs.
 * Public seek and positional read operate on regular files above the fence.
 * positions() checks offsets, shared and independent opens, copy-up, errors
 * and bounded transfers. It reports the first failed condition on stderr.
 * After a whiteout, the run must stop before END returns to the caller.
 * device_case() instead requires a kernel descriptor below the fence.
 * chmod_new and chmod_existing check fchmod, position and alias lifetime;
 * chmod_special must end the run before the call returns. Both type tags
 * must leave a regular file with just the requested permissions.
 *
 * F_DUPFD, ftruncate, fsync and pwrite are answered as natively (#610). Each
 * case checks what the call is for: a shared position, an exact length, bytes
 * that are stored before the close, and one changed byte. fstat is a control.
 * The Rust half reaches some of these by other calls: `File::try_clone` is
 * `fcntl(F_DUPFD_CLOEXEC)` and `File::sync_all` is `fcntl(F_FULLFSYNC)`.
 *
 * Every open is checked against 4096, where Umbra's descriptors start. A lower
 * number would mean that the open was not routed, and the case would then say
 * nothing about Umbra.
 *
 * `<path>.<case>live` is written before the call and `<path>.<case>after` after
 * it, each with the case name. The second is also read back here. The harness
 * reads both from the store, so they show that the run was routing before the
 * call and still is after it.
 *
 * With UMBRA_STORED_PORT set, fsync connects to that loopback port before it
 * closes the file and waits for one byte, so that the harness can read the
 * store first.
 *
 * EXIT CODES of these cases, apart from the other fixtures':
 *   0     the call did what it is for
 *   errno the call failed with it
 *   140   wrong argument count, or an unknown case name
 *   141   fstat succeeded, which is what the control is for
 *   142   setup failed
 *   143   the call failed without an errno
 *   144   a sentinel's own write failed
 *   145   the open returned a number below 4096
 *   147   the flags of standard error, a kernel descriptor, changed
 *   148   the write after the call did not read back
 *   149   the harness could not be reached before the close
 *   151   the call succeeded with a wrong effect; stderr names the check
 * Device checks use 149-158; returning from whiteout END gives 159.
 *
 * Build: clang -arch arm64 -O1 umbra-userspace-descriptor.c -o umbra-userspace-descriptor
 */

#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <sys/socket.h>
#include <spawn.h>
#include <stddef.h>
#include <stdio.h>
#include <stdint.h>
#include <sys/attr.h>
#include <stdlib.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/file.h>
#include <unistd.h>

/*
 * Build `<path><suffix>` into `out`, refusing to truncate.
 *
 * `umbra-userspace-edges.c`'s `derive` and the append pair's, for their reason:
 * a silently truncated path is a case that asserts against the wrong object,
 * which looks exactly like a pass when the object it should have named is
 * absent.
 */
static int derive(char *out, size_t size, const char *path, const char *suffix) {
    int written = snprintf(out, size, "%s%s", path, suffix);
    if (written <= 0 || (size_t)written >= size) {
        return 142;
    }
    return 0;
}

/*
 * Build `<dirname(path)>/<name>` into `out`, refusing to truncate.
 *
 * The harness hands every fixture one destination inside the workspace and each
 * derives the siblings it needs from it -- `derive` covers the suffix case, and
 * this covers the one `derive` cannot: naming a *different* file in the same
 * directory. `seed.txt` is that file, and it matters that it is the harness's
 * own pre-seeded nonempty object rather than anything this fixture created: the
 * routed open of it **copies the base file up**, so every case here runs
 * against a shadow object with real content, which is what makes `ftruncate`'s
 * and `pwrite`'s refusals observable as "the bytes are still there".
 */
static int sibling(char *out, size_t size, const char *path, const char *name) {
    const char *slash = strrchr(path, '/');
    if (slash == NULL) {
        return 142;
    }
    int written = snprintf(out, size, "%.*s/%s", (int)(slash - path), path, name);
    if (written <= 0 || (size_t)written >= size) {
        return 142;
    }
    return 0;
}

/* One routed create-and-write, used only by the sentinels below. */
static int routed_write(const char *path, const char *bytes, size_t n) {
    int fd = open(path, O_CREAT | O_WRONLY | O_TRUNC, 0644);
    if (fd < 0) {
        return 144;
    }
    if (write(fd, bytes, n) != (ssize_t)n) {
        (void)close(fd);
        return 144;
    }
    if (close(fd) < 0) {
        return 144;
    }
    return 0;
}

/*
 * Write one of the two liveness sentinels, at `<path>.<case><when>`.
 *
 * Collapsed to 144 rather than propagating the errno, for the reason
 * `umbra-userspace-edges.c` gives its 87: a sentinel is a known-good operation
 * that every case crosses, so its failure is a broken run rather than this
 * case's finding, and a distinct code is the diagnosis.
 */
static int sentinel(const char *path, const char *case_name, const char *when) {
    char derived[1024];
    char suffix[64];
    int written = snprintf(suffix, sizeof suffix, ".%s%s", case_name, when);
    if (written <= 0 || (size_t)written >= sizeof suffix) {
        return 142;
    }
    int failure = derive(derived, sizeof derived, path, suffix);
    if (failure) {
        return failure;
    }
    return routed_write(derived, case_name, strlen(case_name));
}

/* Write the second sentinel and read it back on a fresh descriptor: a write
 * that returned does not show that its bytes landed. */
static int survived(const char *path, const char *case_name) {
    int failure = sentinel(path, case_name, "after");
    if (failure) {
        return failure;
    }
    char derived[1024];
    char suffix[64];
    int written = snprintf(suffix, sizeof suffix, ".%safter", case_name);
    if (written <= 0 || (size_t)written >= sizeof suffix) {
        return 142;
    }
    failure = derive(derived, sizeof derived, path, suffix);
    if (failure) {
        return failure;
    }
    int fd = open(derived, O_RDONLY);
    if (fd < 0) {
        return 148;
    }
    char back[64];
    size_t n = strlen(case_name);
    ssize_t got = read(fd, back, sizeof back);
    (void)close(fd);
    if (got != (ssize_t)n || memcmp(back, case_name, n) != 0) {
        return 148;
    }
    return 0;
}

/* What the cases share: the state of an unrelated kernel descriptor, the first
 * sentinel, and a routed open of a file that has content. */
static int prepare(const char *path, const char *case_name, int *fence_before, int *fd) {
    *fence_before = fcntl(2, F_GETFD);
    if (*fence_before < 0) {
        return 142;
    }
    int failure = sentinel(path, case_name, "live");
    if (failure) {
        return failure;
    }
    char target[1024];
    failure = sibling(target, sizeof target, path, "seed.txt");
    if (failure) {
        return failure;
    }
    struct stat info;
    if (stat(target, &info) != 0 || info.st_size == 0) {
        return 142;
    }
    *fd = open(target, O_RDWR);
    if (*fd < 0) {
        return 142;
    }
    if (*fd < 4096) {
        (void)close(*fd);
        return 145;
    }
    return 0;
}

/* A check that failed is named on stderr. */
#define CHECK(expr) do {                                                       \
    errno = 0;                                                                 \
    if (!(expr)) {                                                             \
        int saved = errno;                                                     \
        dprintf(2, "routed: %s failed %s errno=%d\n", case_name, #expr, saved); \
        return saved ? saved : 151;                                            \
    }                                                                          \
} while (0)

extern ssize_t __getdirentries64(int, void *, size_t, off_t *);
extern int __close_nocancel(int);

/* The Darwin refill packs each of these short names into one 32-byte record. */
static int next_name(int fd, const char *expected) {
    char record[32] = {0};
    off_t pos = 0;
    ssize_t n = __getdirentries64(fd, record, sizeof record, &pos);
    dprintf(2, "routed: dir fd=%d bytes=%zd name=%.10s expected=%s\n",
            fd, n, record + 21, expected);
    return *expected ? n == sizeof record && !memcmp(record + 21, expected, strlen(expected) + 1)
                     : n == 0;
}

static int positions(const char *path, const char *case_name) {
    char seed[1024], b[16];
    CHECK(!sibling(seed, sizeof seed, path, "seed.txt"));
    int fence = fcntl(2, F_GETFD);
    CHECK(fence >= 0);
    CHECK(!sentinel(path, case_name, "live"));
    int base = !strcmp(case_name, "copy") || !strcmp(case_name, "whiteout") ||
               !strcmp(case_name, "chunks");
    int extra = !strncmp(case_name, "dup", 3) ? O_CLOEXEC : 0;
    int fd = open(seed, (base ? O_RDONLY : O_RDWR) | extra);
    CHECK(fd >= 4096);
    if (!strcmp(case_name, "dirseek") || !strcmp(case_name, "dirpread")) {
        int dir = open("base", O_RDONLY | O_DIRECTORY);
        CHECK(dir >= 4096);
        int child = open("base/child", O_CREAT | O_WRONLY, 0600);
        CHECK(child >= 4096 && write(child, "x", 1) == 1 && !close(child));
        dprintf(2, "routed: %s after materialization\n", case_name);
        if (!strcmp(case_name, "dirseek")) {
            CHECK(lseek(dir, 0, SEEK_CUR) == -1 && errno == EBADF);
        } else {
            CHECK(pread(dir, b, 1, 0) == -1 && errno == EISDIR);
        }
        CHECK(!close(dir) && pread(fd, b, 1, 0) == 1 && *b == 's');
    } else if (!strcmp(case_name, "devdir") || !strcmp(case_name, "devfddir")) {
        const char *path = !strcmp(case_name, "devdir") ? "/dev" : "/dev/fd";
        dprintf(2, "routed: %s before directory open\n", case_name);
        int dir = open(path, O_RDONLY | O_DIRECTORY);
        CHECK(dir >= 4096 && !close(dir));
    } else if (!strcmp(case_name, "aliasclose") || !strcmp(case_name, "aliaspublic")) {
        int slot = dup(2);
        CHECK(slot >= 0 && slot < 4096 && dup2(fd, slot) == slot);
        if (!strcmp(case_name, "aliasclose")) {
            dprintf(2, "routed: aliasclose before internal close slot=%d\n", slot);
            CHECK(__close_nocancel(slot) == 0);
        } else {
            CHECK(close(slot) == 0);
        }
        int restored = dup(2);
        int flags = fcntl(restored, F_GETFD);
        dprintf(2, "routed: %s kernel reuse=%d expected=%d flags=%d\n",
                case_name, restored, slot, flags);
        CHECK(restored == slot && flags == 0 && !close(restored));
    } else if (!strcmp(case_name, "dirdup") || !strcmp(case_name, "dirdup2")) {
        CHECK(!mkdir("list", 0700));
        CHECK(!close(open("list/a", O_CREAT | O_WRONLY, 0600)));
        CHECK(!close(open("list/b", O_CREAT | O_WRONLY, 0600)));
        int replace = !strcmp(case_name, "dirdup2");
        for (int drained = 0; drained <= 1; ++drained) {
            int a = open("list", O_RDONLY | O_DIRECTORY);
            int bfd = replace ? open("list", O_RDONLY | O_DIRECTORY) : -1;
            CHECK(a >= 4096);
            if (replace) {
                CHECK(bfd >= 4096 && next_name(bfd, "."));
                if (!drained)
                    CHECK(next_name(bfd, "..") && next_name(bfd, "a") &&
                          next_name(bfd, "b") && next_name(bfd, ""));
            }
            CHECK(next_name(a, ".") && next_name(a, "..") && next_name(a, "a"));
            if (drained) CHECK(next_name(a, "b") && next_name(a, ""));
            int alias = replace ? dup2(a, bfd) : dup(a);
            CHECK(alias >= 4096 && (!replace || alias == bfd));
            if (!drained) CHECK(next_name(alias, "b"));
            CHECK(next_name(a, "") && !close(a));
            CHECK(next_name(alias, "") && !close(alias));
        }
    } else if (!strcmp(case_name, "dup2")) {
        int target = open(seed, O_RDONLY | O_CLOEXEC);
        CHECK(target >= 4096 && target != fd);
        CHECK(lseek(fd, 3, SEEK_SET) == 3);
        CHECK(dup2(fd, target) == target);
        CHECK(dup2(fd, fd) == fd && fcntl(fd, F_GETFD) == FD_CLOEXEC);
        CHECK(fcntl(target, F_GETFD) == 0);
        CHECK(read(target, b, 1) == 1 && *b == 'd' && lseek(fd, 0, SEEK_CUR) == 4);
        CHECK(!close(fd) && dup2(fd, target) == -1 && errno == EBADF);
        CHECK(read(target, b, 1) == 1 && *b == '\n');
        fd = target;
    } else if (!strcmp(case_name, "redirect")) {
        int saved_out = fcntl(1, F_DUPFD, 10);
        CHECK(saved_out >= 10 && saved_out < 4096);
        CHECK(dup2(fd, 1) == 1);
        CHECK(fcntl(1, F_GETFD) == 0 && !close(fd));
        CHECK(write(1, "X", 1) == 1 && lseek(1, 0, SEEK_CUR) == 1);
        CHECK(dup2(saved_out, 1) == 1 && !close(saved_out));
        fd = open(seed, O_RDONLY);
        CHECK(fd >= 4096 && read(fd, b, 5) == 5 && !memcmp(b, "Xeed\n", 5));
    } else if (!strcmp(case_name, "dup")) {
        CHECK(fcntl(fd, F_GETFD) == FD_CLOEXEC);
        CHECK(lseek(fd, 1, SEEK_SET) == 1);
        int alias;
        CHECK((alias = dup(fd)) >= 4096 && alias != fd);
        CHECK(fcntl(alias, F_GETFD) == 0 && fcntl(fd, F_GETFD) == FD_CLOEXEC);
        CHECK(read(alias, b, 1) == 1 && *b == 'e');
        CHECK(lseek(fd, 0, SEEK_CUR) == 2);
        CHECK(lseek(fd, 3, SEEK_SET) == 3 && read(alias, b, 1) == 1 && *b == 'd');
        CHECK(!close(alias) && dup(alias) == -1 && errno == EBADF);
        CHECK(read(fd, b, 1) == 1 && *b == '\n');
    } else if (!strcmp(case_name, "map")) {
        CHECK(lseek(fd, 2, SEEK_SET) == 2);
        const char *map;
        CHECK((map = mmap(NULL, 5, PROT_READ, MAP_PRIVATE, fd, 0)) != MAP_FAILED);
        CHECK(!memcmp(map, "seed\n", 5));
        CHECK(lseek(fd, 0, SEEK_CUR) == 2);
        CHECK(!munmap((void *)map, 5));
    } else if (!strcmp(case_name, "mapshared") || !strcmp(case_name, "mapwrite")) {
        int shared = !strcmp(case_name, "mapshared");
        dprintf(2, "routed: %s before mmap\n", case_name);
        void *map = mmap(NULL, 5, shared ? PROT_READ : PROT_READ | PROT_WRITE,
                         shared ? MAP_SHARED : MAP_PRIVATE, fd, 0);
        dprintf(2, "routed: %s returned failed=%d\n", case_name, map == MAP_FAILED);
        CHECK(map != MAP_FAILED && !memcmp(map, "seed\n", 5));
        if (!shared) {
            *(char *)map = 'X';
            char kept = 0;
            CHECK(pread(fd, &kept, 1, 0) == 1 && kept == 's');
        }
        CHECK(!munmap(map, 5));
    } else if (!strcmp(case_name, "getpath")) {
        char name[1024];
        memset(name, 0xff, sizeof name);
        CHECK(!fcntl(fd, F_GETPATH, name));
        CHECK(!memcmp(name, seed, strlen(seed) + 1));
        CHECK(fcntl(fd, F_GETPATH, (void *)1) == -1 && errno == EFAULT);
        int dir = open(".", O_RDONLY | O_DIRECTORY);
        CHECK(dir >= 4096 && !fcntl(dir, F_GETPATH, name));
        size_t length = strrchr(seed, '/') - seed;
        CHECK(!memcmp(name, seed, length) && !name[length]);
        CHECK(!close(dir));
        CHECK(fcntl(dir, F_GETPATH, name) == -1 && errno == EBADF);
    } else if (!strcmp(case_name, "getlk")) {
        struct flock q = {.l_start = 0, .l_len = 1, .l_type = F_WRLCK, .l_whence = SEEK_SET};
        CHECK(!fcntl(fd, F_GETLK, &q));
        CHECK(q.l_type == F_UNLCK && q.l_len == 1);
        q.l_type = F_WRLCK;
        CHECK(fcntl(fd, F_SETLK, &q) == -1 && errno == EBADF);
        CHECK(!fcntl(fd, F_GETLK, &q) && q.l_type == F_UNLCK);
        CHECK(fcntl(fd, F_GETLK, (void *)1) == -1 && errno == EFAULT);
        int stale = open(seed, O_RDONLY);
        CHECK(stale >= 4096 && !close(stale));
        CHECK(fcntl(stale, F_GETLK, &q) == -1 && errno == EBADF);
    } else if (!strcmp(case_name, "whiteout")) {
        CHECK(!unlinkat(AT_FDCWD, seed, 0));
        dprintf(2, "routed: whiteout before END\n");
        off_t n = lseek(fd, 0, SEEK_END);
        dprintf(2, "routed: whiteout returned %lld errno=%d\n", (long long)n, errno);
        return 159;
    } else if (!strcmp(case_name, "copy")) {
        int writer = open(seed, O_RDWR);
        CHECK(writer >= 4096 && write(writer, "Xeed\n!", 6) == 6 && !close(writer));
        off_t end = lseek(fd, 0, SEEK_END);
        dprintf(2, "routed: copy END=%lld\n", (long long)end);
        CHECK(end == 6);
        CHECK(pread(fd, b, 1, 0) == 1 && *b == 'X');
    } else if (!strcmp(case_name, "chunks")) {
        static unsigned char data[2097152];
        CHECK(read(fd, b, 1) == 1 && *b == 0);
        size_t used = 0;
        while (used < sizeof data) {
            ssize_t n;
            CHECK((n = pread(fd, data + used, sizeof data - used, 2 + used)) > 0);
            CHECK((size_t)n <= sizeof data - used);
            if (!used) CHECK(n == 1048572);
            used += n;
        }
        for (size_t i = 0; i < used; i++) CHECK(data[i] == (i + 2) % 251);
        CHECK(lseek(fd, 0, SEEK_CUR) == 1);
        CHECK(read(fd, b, 1) == 1 && *b == 1);
    } else if (!strcmp(case_name, "badbuf")) {
        CHECK(read(fd, b, 1) == 1 && *b == 's');
        void *ro = mmap(NULL, 4096, PROT_READ, MAP_ANON | MAP_PRIVATE, -1, 0);
        CHECK(ro != MAP_FAILED);
        void *bad[] = {NULL, (void *)1, ro};
        for (size_t i = 0; i < sizeof bad / sizeof *bad; i++) {
            CHECK(pread(fd, bad[i], 1, 2) == -1 && errno == EFAULT);
            CHECK(lseek(fd, 0, SEEK_CUR) == 1);
            CHECK(pread(fd, b, 1, 3) == 1 && *b == 'd');
        }
        CHECK(*(volatile char *)ro == 0 && !munmap(ro, 4096));
        CHECK(read(fd, b, 1) == 1 && *b == 'e');
    } else if (!strcmp(case_name, "pread")) {
        CHECK(read(fd, b, 1) == 1 && *b == 's');
        CHECK(pread(fd, b, 1, 3) == 1 && *b == 'd');
        CHECK(lseek(fd, 0, SEEK_CUR) == 1);
        CHECK(pread(fd, b, 9, 3) == 2 && !memcmp(b, "d\n", 2));
        CHECK(lseek(fd, 0, SEEK_CUR) == 1);
        CHECK(pread(fd, b, 1, 5) == 0);
        CHECK(lseek(fd, 0, SEEK_CUR) == 1);
        CHECK(pread(fd, b, 1, -1) == -1 && errno == EINVAL);
        CHECK(lseek(fd, 0, SEEK_CUR) == 1);
        CHECK(read(fd, b, 1) == 1 && *b == 'e');
        int w = open(seed, O_WRONLY);
        CHECK(w >= 4096 && pread(w, b, 1, 0) == -1 && errno == EBADF);
        CHECK(lseek(w, 0, SEEK_END) == 5 && !close(w));
        int dir = open(".", O_RDONLY | O_DIRECTORY);
        CHECK(dir >= 4096 && pread(dir, b, 1, 0) == -1 && errno == EISDIR);
        CHECK(lseek(dir, 0, SEEK_CUR) == -1 && errno == EBADF);
        CHECK(!close(dir));
    } else if (!strcmp(case_name, "lseek")) {
        CHECK(lseek(fd, 0, SEEK_END) == 5);
        CHECK(read(fd, b, 1) == 0);
        CHECK(lseek(fd, 0, SEEK_SET) == 0);
        CHECK(read(fd, b, 1) == 1 && *b == 's');
        CHECK(lseek(fd, 2, SEEK_CUR) == 3);
        CHECK(lseek(fd, -4, SEEK_CUR) == -1 && errno == EINVAL);
        CHECK(lseek(fd, 0, 66) == -1 && errno == EINVAL);
        CHECK(lseek(fd, INT64_MAX, SEEK_CUR) == -1 && errno == EOVERFLOW);
        CHECK(lseek(fd, 0, SEEK_DATA) == -1 && errno == ENOTSUP);
        CHECK(lseek(fd, 0, SEEK_HOLE) == -1 && errno == ENOTSUP);
        CHECK(lseek(fd, 0, SEEK_CUR) == 3);
        CHECK(read(fd, b, 1) == 1 && *b == 'd');
        char target[1024];
        CHECK(!derive(target, sizeof target, path, ".grow"));
        int g = open(target, O_RDWR | O_CREAT | O_EXCL, 0600);
        CHECK(g >= 4096 && write(g, "abcd", 4) == 4);
        CHECK(lseek(g, -2, SEEK_END) == 2 && write(g, "XYZ", 3) == 3);
        CHECK(lseek(g, 0, SEEK_END) == 5);
        CHECK(lseek(g, 3, SEEK_END) == 8 && write(g, "!", 1) == 1);
        CHECK(lseek(g, 0, SEEK_END) == 9 && !close(g));
    } else {
        CHECK(lseek(fd, 1, SEEK_SET) == 1);
        int other = open(seed, O_RDONLY);
        CHECK(other >= 4096);
        int pipefd[2], status;
        CHECK(!pipe(pipefd));
        pid_t child = fork();
        CHECK(child >= 0);
        if (!child) {
            close(pipefd[0]);
            CHECK(lseek(fd, 3, SEEK_SET) == 3);
            CHECK(pread(fd, b, 1, 0) == 1 && *b == 's');
            CHECK(write(pipefd[1], "!", 1) == 1);
            _exit(0);
        }
        close(pipefd[1]);
        CHECK(read(pipefd[0], b, 1) == 1 && *b == '!');
        CHECK(waitpid(child, &status, 0) == child && status == 0);
        CHECK(read(fd, b, 1) == 1 && *b == 'd');
        CHECK(read(other, b, 1) == 1 && *b == 's');
        CHECK(!close(other) && !close(pipefd[0]));
    }
    CHECK(!close(fd) && fcntl(2, F_GETFD) == fence);
    CHECK(!survived(path, case_name));
    dprintf(2, "routed: %s position checked\n", case_name);
    return 0;
}

/* Lets the harness read the store before anything else happens. */
static int stored_pause(void) {
    const char *port = getenv("UMBRA_STORED_PORT");
    if (!port) {
        return 0;
    }
    struct sockaddr_in to = {.sin_family = AF_INET,
                             .sin_port = htons((unsigned short)atoi(port)),
                             .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    char c = 's';
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    if (fd < 0 || connect(fd, (struct sockaddr *)&to, sizeof to) ||
        write(fd, &c, 1) != 1 || read(fd, &c, 1) != 1) {
        return 149;
    }
    return close(fd) ? 149 : 0;
}

static int served(const char *case_name, int fd) {
    char b[8];
    struct stat info;
    if (strcmp(case_name, "dupfd") == 0) {
        int lowest = dup(2);
        CHECK(lowest >= 0 && !close(lowest));
        int copy = fcntl(fd, F_DUPFD, 0);
        CHECK(copy == lowest);
        CHECK(read(fd, b, 2) == 2 && !memcmp(b, "se", 2));
        CHECK(lseek(copy, 0, SEEK_CUR) == 2);
        CHECK(read(copy, b, 1) == 1 && *b == 'e');
        CHECK(lseek(copy, 0, SEEK_SET) == 0 && lseek(fd, 0, SEEK_CUR) == 0);
        int high = fcntl(fd, F_DUPFD, 100);
        CHECK(high == 100);
        CHECK(!close(fd));
        CHECK(read(copy, b, 1) == 1 && *b == 's');
        CHECK(!close(copy));
        CHECK(read(high, b, 1) == 1 && *b == 'e');
        CHECK(!close(high));
        return 0;
    }
    if (strcmp(case_name, "ftruncate") == 0) {
        CHECK(!ftruncate(fd, 2));
        CHECK(!fstat(fd, &info) && info.st_size == 2);
        CHECK(pread(fd, b, 8, 0) == 2 && !memcmp(b, "se", 2));
        CHECK(!ftruncate(fd, 8));
        CHECK(pread(fd, b, 8, 0) == 8 && !memcmp(b, "se\0\0\0\0\0", 8));
        CHECK(!ftruncate(fd, 2));
    } else if (strcmp(case_name, "fsync") == 0) {
        CHECK(write(fd, "S", 1) == 1);
        CHECK(!fsync(fd));
        int failure = stored_pause();
        if (failure) {
            return failure;
        }
    } else if (strcmp(case_name, "pwrite") == 0) {
        CHECK(pwrite(fd, "X", 1, 1) == 1);
        CHECK(lseek(fd, 0, SEEK_CUR) == 0);
        CHECK(read(fd, b, 5) == 5 && !memcmp(b, "sXed\n", 5));
    } else {
        return 140;
    }
    CHECK(!close(fd));
    return 0;
}

static int run_case(const char *path, const char *case_name) {
    int fence_before = -1;
    int fd = -1;
    int failure = prepare(path, case_name, &fence_before, &fd);
    if (failure) {
        return failure;
    }
    if (strcmp(case_name, "fstat") == 0) {
        struct stat info;
        errno = 0;
        int result = fstat(fd, &info), answer = errno;
        (void)close(fd);
        return result == 0 ? 141 : answer ? answer : 143;
    }
    failure = served(case_name, fd);
    if (failure) {
        return failure;
    }
    if (fcntl(2, F_GETFD) != fence_before) {
        return 147;
    }
    return survived(path, case_name);
}

/* The public open and the openat stub enter the supervisor differently. */
static int device_case(const char *path, const char *name) {
    int random = strcmp(name, "dev_random") == 0;
    const char *device = random ? "/dev/urandom" : "/dev/null";
    int access = random ? O_RDONLY : O_RDWR;
    int flags = access | O_CLOEXEC;
    char bytes[16];
    if (sentinel(path, name, "live")) return 144;
    if (!strcmp(name, "dev_missing_parent")) {
        const char *missing = "/dev/umbra-absent-directory/child";
        dprintf(2, "routed: %s opening %s\n", name, missing);
        int result = open(missing, O_RDONLY);
        int error = errno;
        dprintf(2, "routed: %s result=%d errno=%d\n", name, result, error);
        if (result != -1 || error != ENOENT) return 156;
        if (sentinel(path, name, "success") || sentinel(path, name, "failure")) return 155;
        return survived(path, name);
    }
    int lowest = dup(2);
    if (lowest < 0 || close(lowest)) return 149;
    int fd = random ? open(device, flags) : openat(AT_FDCWD, device, flags);
    if (fd < 0 || fd >= 4096 || fcntl(fd, F_GETFD) != FD_CLOEXEC ||
        (fcntl(fd, F_GETFL) & O_ACCMODE) != access) return 150;
    if (fd != lowest) return 157;
    if (read(fd, bytes, sizeof bytes) != (random ? (ssize_t)sizeof bytes : 0))
        return 151;
    if (!random && write(fd, "null", 4) != 4) return 152;
    if (close(fd) || sentinel(path, name, "success")) return 153;

    if (open(device, O_RDONLY | O_DIRECTORY) != -1 || errno != ENOTDIR)
        return 154;
    if (sentinel(path, name, "failure")) return 155;
    if (open("/dev/umbra-absent-device", O_RDONLY) != -1 || errno != ENOENT)
        return 156;
    if (!random) {
        fd = open(device, O_CREAT | O_WRONLY | O_TRUNC, 0600);
        if (fd != lowest || fcntl(fd, F_GETFD) != 0 || write(fd, "x", 1) != 1 ||
            close(fd)) return 158;
    }
    return survived(path, name);
}

static int bulk_remainder(int a, int b, int consumed_a) {
    const char *case_name = "dirbulk";
    struct attrlist attrs = {.bitmapcount = ATTR_BIT_MAP_COUNT,
        .commonattr = ATTR_CMN_RETURNED_ATTRS | ATTR_CMN_FILEID | ATTR_CMN_OBJTYPE |
                      ATTR_CMN_DEVID | ATTR_CMN_NAME, .fileattr = ATTR_FILE_LINKCOUNT};
    char buf[4096] = {0};
    int count = getattrlistbulk(b, &attrs, buf, sizeof buf, FSOPT_PACK_INVAL_ATTRS);
    dprintf(2, "routed: dirbulk count=%d\n", count);
    CHECK(count == 2 - consumed_a);
    size_t pos = 0;
    for (int i = 0; i < count; ++i) {
        uint32_t len;
        attrreference_t name;
        size_t ref = sizeof len + sizeof(attribute_set_t);
        CHECK(sizeof buf - pos >= ref + sizeof name);
        memcpy(&len, buf + pos, sizeof len);
        memcpy(&name, buf + pos + ref, sizeof name);
        CHECK(len <= sizeof buf - pos && name.attr_dataoffset > 0 &&
              ref + name.attr_dataoffset + 2 <= len && name.attr_length == 2);
        const char *text = buf + pos + ref + name.attr_dataoffset;
        dprintf(2, "routed: dirbulk name=%.2s\n", text);
        CHECK(!memcmp(text, (i || consumed_a) ? "b" : "a", 2));
        pos += len;
    }
    CHECK(next_name(a, ""));
    CHECK(getattrlistbulk(b, &attrs, buf, sizeof buf, FSOPT_PACK_INVAL_ATTRS) == 0);
    return 0;
}

static int listing_alias(const char *case_name, const char *path, const char *program) {
    CHECK(!sentinel(path, case_name, "live"));
    int seed = open("seed.txt", O_RDWR);
    CHECK(seed >= 4096 && !close(seed));
    CHECK(!mkdir("list", 0700));
    CHECK(!close(open("list/a", O_CREAT | O_WRONLY, 0600)));
    CHECK(!close(open("list/b", O_CREAT | O_WRONLY, 0600)));
    int a = open("list", O_RDONLY | O_DIRECTORY);
    CHECK(a >= 4096);
    int bulk = !strcmp(case_name, "dirbulk");
    if (bulk) CHECK(next_name(a, "."));
    int b = dup(a);
    dprintf(2, "routed: %s source=%d alias=%d\n", case_name, a, b);
    CHECK(b >= 4096);
    if (!bulk) {
        CHECK(next_name(a, "."));
        char left[16], right[16];
        snprintf(left, sizeof left, "%d", a);
        snprintf(right, sizeof right, "%d", b);
        execl(program, program, "afterexec", path, left, right, (char *)NULL);
        CHECK(0);
    }
    CHECK(!bulk_remainder(a, b, 0));
    CHECK(!close(a) && !close(b));
    a = open("list", O_RDONLY | O_DIRECTORY);
    CHECK(a >= 4096 && next_name(a, ".") && next_name(a, "..") && next_name(a, "a"));
    b = dup(a);
    CHECK(b >= 4096 && !bulk_remainder(a, b, 1));
    CHECK(!close(a) && !close(b) && !survived(path, case_name));
    dprintf(2, "routed: dirbulk position checked\n");
    return 0;
}

static int low_spawn(char *binary) {
    const char *case_name = "lowspawn";
    int fd = open("seed.txt", O_RDONLY);
    CHECK(fd >= 0 && dup2(fd, 19) == 19);
    int copy = dup(19);
    CHECK(copy >= 0);
    char byte;
    CHECK(read(fd, &byte, 1) == 1 && byte == 'a');
    pid_t pid = fork();
    CHECK(pid >= 0);
    if (!pid) {
        CHECK(read(19, &byte, 1) == 1 && byte == 'b');
        CHECK(read(copy, &byte, 1) == 1 && byte == 'c');
        _exit(0);
    }
    int status;
    CHECK(waitpid(pid, &status, 0) == pid && status == 0);
    CHECK(read(fd, &byte, 1) == 1 && byte == 'd');
    dprintf(2, "routed: lowspawn fork b c parent d\n");

    CHECK(lseek(fd, 0, SEEK_SET) == 0);
    CHECK(read(fd, &byte, 1) == 1 && byte == 'a');
    char *args[] = {binary, "read19", NULL};
    extern char **environ;
    CHECK(!posix_spawn(&pid, binary, NULL, NULL, args, environ));
    CHECK(waitpid(pid, &status, 0) == pid && status == 0);
    return 0;
}

static int chmod_case(const char *case_name, const char *path) {
    const char seed[] = "0123456789abcdefghijklmnopqrstuvwxyz";
    char buf[36];
    struct stat st;
    if (!strcmp(case_name, "chmod_new")) {
        int create_fd = open(path, O_WRONLY | O_CREAT | O_EXCL, 0600);
        CHECK(create_fd >= 4096);
        CHECK(write(create_fd, seed, 36) == 36 && !close(create_fd));
    }
    int fd = open(path, O_RDWR | O_CREAT | O_CLOEXEC, 0600);
    CHECK(fd >= 4096);
    CHECK(!flock(fd, LOCK_SH) && !fstat(fd, &st));
    CHECK(lseek(fd, 0, SEEK_CUR) == 0);
    CHECK(read(fd, buf, 36) == 36 && !memcmp(buf, seed, 36));
    CHECK(read(fd, buf, 32) == 0 && !fstat(fd, &st));
    mode_t before = st.st_mode & 07777;
    mode_t mode = !strcmp(case_name, "chmod_special") ? 04755 : 0644;
    if (!strcmp(case_name, "chmod_regular_tag")) mode = 0100600;
    if (!strcmp(case_name, "chmod_directory_tag")) mode = 040600;
    if (mode & S_IFMT) dprintf(2, "routed: fchmod request=0%o\n", mode);
    errno = 0;
    int rc = fchmod(fd, mode), saved = errno;
    CHECK(!fstat(fd, &st));
    off_t pos = lseek(fd, 0, SEEK_CUR);
    dprintf(2, "routed: fchmod fd=%d request=%04o rc=%d errno=%d mode=%04o->%04o pos=%lld\n",
            fd, mode, rc, saved, before, st.st_mode & 07777, (long long)pos);
    if (rc) return saved;
    if (mode & S_IFMT) {
        CHECK(rc == 0 && saved == 0 && pos == 36);
        CHECK(S_ISREG(st.st_mode) && (st.st_mode & 07777) == 0600);
        int alias = dup(fd);
        CHECK(alias >= 0 && !close(fd));
        CHECK(!fstat(alias, &st));
        CHECK(S_ISREG(st.st_mode) && (st.st_mode & 07777) == 0600);
        CHECK(lseek(alias, 0, SEEK_CUR) == 36 && !close(alias));
        return 0;
    }
    CHECK(pos == 36 && (st.st_mode & 07777) == mode);
    int alias = dup(fd);
    CHECK(alias >= 0 && !close(fd));
    CHECK(fchmod(fd, 0600) == -1 && errno == EBADF);
    CHECK(!fstat(alias, &st) && (st.st_mode & 07777) == mode);
    CHECK(lseek(alias, 0, SEEK_CUR) == 36 && !close(alias));
    fd = open(path, O_RDONLY);
    CHECK(fd >= 4096 && !fstat(fd, &st) && (st.st_mode & 07777) == mode);
    CHECK(!fchmod(fd, mode));
    CHECK(dup2(fd, 19) == 19);
    CHECK(!fchmod(19, 0600) && !fstat(fd, &st) && (st.st_mode & 07777) == 0600);
    CHECK(!fchmod(19, mode) && !close(19) && !close(fd));
    return 0;
}

int main(int argc, char **argv) {
    if (argc == 4 && !strcmp(argv[1], "lowspawn"))
        return low_spawn(argv[2]);
    if (argc == 2 && !strcmp(argv[1], "read19")) {
        char byte;
        ssize_t n = read(19, &byte, 1);
        dprintf(2, "routed: lowspawn read19 bytes=%zd\n", n);
        return !(n == 1 && byte == 'b');
    }
    if (argc == 4 && (!strcmp(argv[1], "dirbulk") || !strcmp(argv[1], "direxec")))
        return listing_alias(argv[1], argv[3], argv[2]);
    if (argc == 5 && !strcmp(argv[1], "afterexec")) {
        const char *case_name = "direxec";
        int a = atoi(argv[3]), b = atoi(argv[4]);
        CHECK(next_name(b, ".."));
        CHECK(next_name(a, "a") && next_name(b, "b") && next_name(a, ""));
        CHECK(!close(a) && !close(b) && !survived(argv[2], case_name));
        dprintf(2, "routed: direxec position checked\n");
        return 0;
    }
    if (argc != 3) {
        return 140;
    }
    const char *case_name = argv[1];
    if (!strncmp(case_name, "chmod_", 6))
        return chmod_case(case_name, argv[2]);
    if (!strcmp(case_name, "dev_random") || !strcmp(case_name, "dev_null") ||
        !strcmp(case_name, "dev_missing_parent"))
        return device_case(argv[2], case_name);
    if (!strcmp(case_name, "lseek") || !strcmp(case_name, "pread") ||
        !strcmp(case_name, "shared") || !strcmp(case_name, "badbuf") ||
        !strcmp(case_name, "chunks") || !strcmp(case_name, "copy") ||
        !strcmp(case_name, "getlk") || !strcmp(case_name, "getpath") ||
        !strcmp(case_name, "map") || !strcmp(case_name, "mapshared") ||
        !strcmp(case_name, "mapwrite") || !strcmp(case_name, "dup") ||
        !strcmp(case_name, "dup2") || !strcmp(case_name, "redirect") ||
        !strcmp(case_name, "dirdup") || !strcmp(case_name, "dirdup2") ||
        !strcmp(case_name, "aliasclose") || !strcmp(case_name, "aliaspublic") ||
        !strcmp(case_name, "devdir") || !strcmp(case_name, "devfddir") ||
        !strcmp(case_name, "dirseek") || !strcmp(case_name, "dirpread") ||
        !strcmp(case_name, "whiteout"))
        return positions(argv[2], case_name);
    if (strcmp(case_name, "dupfd") != 0 &&
        strcmp(case_name, "ftruncate") != 0 && strcmp(case_name, "fsync") != 0 &&
        strcmp(case_name, "pwrite") != 0 &&
        strcmp(case_name, "fstat") != 0) {
        return 140;
    }
    return run_case(argv[2], case_name);
}
