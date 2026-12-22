/* Answers of trivial routed calls, for `routed_call_floor_parity`.
 *
 * Makes many fstatfs and close calls on a file in the run's workspace and prints one
 * "routed: parity ..." line per case on stderr with what the program observed, so a
 * native run and a routed run can be compared line by line:
 *   1. fstatfs succeeds, and every answer is the same;
 *   2. close succeeds on fresh descriptors;
 *   3. both calls fail with EBADF on a closed descriptor;
 *   4. successes and failures alternate in the native order;
 *   5. values held in callee-saved registers survive the calls;
 *   6. a signal handler makes ordinary calls of its own.
 * The expected values are the native run's, except the fstatfs answer, which
 * describes the run's store. Exits 1 unless every check holds; `failed_mask` names
 * the failed cases.
 *
 * Usage: callparity <destination>. The file read is `seed.txt` in the
 * destination's directory. */
#include <errno.h>
#include <fcntl.h>
#include <libgen.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/mount.h>
#include <unistd.h>

#define N 200

static uint64_t fnv(const void *p, size_t n, uint64_t h) {
    const unsigned char *b = p;
    for (size_t i = 0; i < n; i++) h = (h ^ b[i]) * 1099511628211ULL;
    return h;
}

/* stable statfs fields only (no free-space counters, no mount path) */
static uint64_t statfs_digest(const struct statfs *s) {
    uint64_t h = 1469598103934665603ULL;
    h = fnv(&s->f_bsize, sizeof s->f_bsize, h);
    h = fnv(&s->f_iosize, sizeof s->f_iosize, h);
    h = fnv(&s->f_type, sizeof s->f_type, h);
    h = fnv(&s->f_flags, sizeof s->f_flags, h);
    h = fnv(s->f_fstypename, strlen(s->f_fstypename), h);
    return h;
}

static volatile sig_atomic_t handled, handler_ok;
static int handler_fd = -1;
static void on_usr1(int sig) {
    (void)sig;
    struct statfs s;
    int saved = errno;
    if (fstatfs(handler_fd, &s) == 0 && getpid() > 0) handler_ok++;
    handled++;
    errno = saved;
}

int main(int argc, char **argv) {
    if (argc < 2) {
        fprintf(stderr, "routed: parity usage: callparity <destination>\n");
        return 2;
    }
    char dest[1024], file[1100];
    snprintf(dest, sizeof dest, "%s", argv[argc - 1]);
    snprintf(file, sizeof file, "%s/seed.txt", dirname(dest));

    int fd = open(file, O_RDONLY);
    if (fd < 0) {
        fprintf(stderr, "routed: parity open-failed errno=%d\n", errno);
        return 1;
    }

    /* 1. fstatfs success: answer, and every answer the same */
    struct statfs st;
    uint64_t first = 0;
    int distinct = 0, rc_bad = 0;
    for (int i = 0; i < N; i++) {
        memset(&st, 0, sizeof st);
        int rc = fstatfs(fd, &st);
        if (rc != 0) rc_bad++;
        uint64_t d = statfs_digest(&st);
        if (i == 0) {
            first = d;
            distinct = 1;
        } else if (d != first) {
            distinct++;
        }
    }
    fprintf(stderr,
            "routed: parity fstatfs-ok n=%d nonzero_rc=%d distinct_answers=%d digest=%016llx "
            "fstypename=%s\n",
            N, rc_bad, distinct, (unsigned long long)first, st.f_fstypename);

    /* 2. close success on fresh descriptors */
    int close_bad = 0;
    for (int i = 0; i < N; i++) {
        int f = open(file, O_RDONLY);
        if (f < 0 || close(f) != 0) close_bad++;
    }
    fprintf(stderr, "routed: parity close-ok n=%d failures=%d\n", N, close_bad);

    /* 3. failures on a closed descriptor: rc -1 and EBADF (the carry flag path) */
    int closed = open(file, O_RDONLY);
    close(closed);
    int fs_ebadf = 0, cl_ebadf = 0, other = 0;
    for (int i = 0; i < N; i++) {
        errno = 0;
        int rc = fstatfs(closed, &st);
        if (rc == -1 && errno == EBADF) fs_ebadf++; else other++;
        errno = 0;
        rc = close(closed);
        if (rc == -1 && errno == EBADF) cl_ebadf++; else other++;
    }
    fprintf(stderr, "routed: parity refusals n=%d fstatfs_ebadf=%d close_ebadf=%d other=%d\n", N,
            fs_ebadf, cl_ebadf, other);

    /* 4. order: alternate success and failure; record the sequence digest */
    uint64_t seq = 1469598103934665603ULL;
    for (int i = 0; i < N; i++) {
        int a = fstatfs(fd, &st);
        int ea = a ? errno : 0;
        int b = fstatfs(closed, &st);
        int eb = b ? errno : 0;
        int r[4] = {a, ea, b, eb};
        seq = fnv(r, sizeof r, seq);
    }
    fprintf(stderr, "routed: parity order n=%d sequence=%016llx\n", N, (unsigned long long)seq);

    /* 5. values kept in callee-saved registers across routed calls */
    uint64_t a0 = 3, a1 = 5, a2 = 7, a3 = 11, a4 = 13, a5 = 17, a6 = 19, a7 = 23, a8 = 29, a9 = 31;
    for (int i = 0; i < N; i++) {
        fstatfs(fd, &st);
        a0 += 1; a1 += a0; a2 ^= a1; a3 += a2; a4 ^= a3; a5 += a4; a6 ^= a5; a7 += a6; a8 ^= a7; a9 += a8;
        int f = open(file, O_RDONLY);
        close(f);
    }
    uint64_t preserved = a0 ^ a1 ^ a2 ^ a3 ^ a4 ^ a5 ^ a6 ^ a7 ^ a8 ^ a9;
    fprintf(stderr, "routed: parity preserved n=%d value=%016llx\n", N,
            (unsigned long long)preserved);

    /* 6. a signal handler that makes ordinary routed calls of its own */
    handler_fd = fd;
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = on_usr1;
    sigaction(SIGUSR1, &sa, NULL);
    int raised = 0;
    for (int i = 0; i < 20; i++) {
        fstatfs(fd, &st);
        if (raise(SIGUSR1) == 0) raised++;
        fstatfs(fd, &st);
    }
    fprintf(stderr, "routed: parity handler raised=%d handled=%d handler_ok=%d\n", raised,
            (int)handled, (int)handler_ok);
    close(fd);

    int failed = 0;
    if (rc_bad != 0 || distinct != 1) failed |= 1;
    if (close_bad != 0) failed |= 2;
    if (fs_ebadf != N || cl_ebadf != N || other != 0) failed |= 4;
    if (seq != 0xa1489f9698f63263ULL) failed |= 8;
    if (preserved != 0x00000005840a478fULL) failed |= 16;
    if (raised != 20 || handled != 20 || handler_ok != 20) failed |= 32;
    fprintf(stderr, "routed: parity done failed_mask=%d\n", failed);
    return failed ? 1 : 0;
}
