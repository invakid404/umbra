// Force the child to depend on a sibling of the wait4 caller. In routed
// tests only the platform can release the sibling, after saving each owner.
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <mach/mach.h>
#include <mach/mach_time.h>
#include <mach-o/loader.h>
#include <time.h>
#include <pthread.h>
#include <setjmp.h>
#include <signal.h>
#include <spawn.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

#define CHECK(x) do { if (!(x)) { \
    fprintf(stderr, "routed: failure line=%d errno=%d\n", __LINE__, errno); \
    _exit(42); } } while (0)

extern char **environ;
static int gate[2], ack[2], fd;
static const char *path, *mode;
static atomic_int calls, needs_ack, request, response, observed, collected, collected_status;
_Static_assert(ATOMIC_INT_LOCK_FREE == 2, "handler needs lock-free atomics");
static pid_t second;
static int all_parked, overlap;
static uint64_t ticks;
static atomic_ullong first, finished, last;
static void *waiter(void *);
static volatile sig_atomic_t close_in_handler;
static _Thread_local volatile sig_atomic_t sibling, seen;
static pid_t child, (*wait_call)(pid_t, int *, int, struct rusage *);
static atomic_int wins, losses;
// The status and release words are distinct, including for competing waits.
struct slot { int status; atomic_int release; int pipe_fd; };
static struct slot slots[2];
static int owners, files;
static mach_port_t native_owner;

static volatile sig_atomic_t sender, event, exit_status;

static void record_child(int sig, siginfo_t *info, void *context) {
    (void)context;
    sender = info->si_pid;
    event = info->si_code;
    exit_status = info->si_status;
    calls += sig == SIGCHLD;
}

static void handler(int sig) {
    if (sig == SIGCHLD && needs_ack) {
        request = 1;
        // Routed siblings cannot respond until we return. Never spin indefinitely.
        uint64_t start = mach_absolute_time();
        while (!response && mach_absolute_time() - start < ticks * 500) {}
        observed = response;
        if (observed) {
            int status = 0;
            collected = waitpid(-1, &status, WNOHANG);
            collected_status = status;
        }
    }
    if (sig == SIGCHLD && close_in_handler && close(ack[1])) _exit(43);
    if (all_parked || overlap) {
        if (!atomic_fetch_add(&calls, 1)) {
            first = mach_absolute_time();
            // Keep the first handler active across the later exit without a syscall.
            if (overlap) while (mach_absolute_time() - first < ticks * 2500) {}
            finished = mach_absolute_time();
        } else last = mach_absolute_time();
        return;
    }
    calls++;
    if (sig == SIGUSR1) seen = sibling;
}

static void *worker(void *arg) {
    sibling = 1;
    for (int i = 0; i < (all_parked ? 1 : owners); i++)
        while (!atomic_load(&slots[i].release)) {}
    if (!strcmp(mode, "owner")) {
        int st = 123;
        pid_t r = wait4(-1, &st, 19, NULL);
        fprintf(stderr, "routed: answer owner=%d status=%d\n", r, st);
        CHECK(!r && st == 123);
    }
    if (native_owner) {
        uint64_t start = clock_gettime_nsec_np(CLOCK_MONOTONIC);
        for (;;) {
            thread_basic_info_data_t info;
            mach_msg_type_number_t count = THREAD_BASIC_INFO_COUNT;
            CHECK(thread_info(native_owner, THREAD_BASIC_INFO,
                              (thread_info_t)&info, &count) == KERN_SUCCESS);
            if (info.run_state == TH_STATE_WAITING) break;
            CHECK(clock_gettime_nsec_np(CLOCK_MONOTONIC) - start < 1000000000);
        }
    }
    if (all_parked || overlap) {
        CHECK(write(gate[1], "A", 1) == 1 && write(ack[1], "B", 1) == 1);
        if (all_parked) return waiter(&slots[1]);
        while (!finished) {}
        return NULL;
    }
    if (second) {
        CHECK(write(ack[1], "!", 1) == 1);
        uint64_t start = clock_gettime_nsec_np(CLOCK_MONOTONIC);
        while (!calls && clock_gettime_nsec_np(CLOCK_MONOTONIC) - start < 2000000000ULL) {}
        int status = 0;
        pid_t got = wait_call(second, &status, WNOHANG, NULL);
        fprintf(stderr, "routed: before A release B=%d got=%d status=%d calls=%d\n",
                second, got, status, calls);
        CHECK(got == second && status == 9472 && calls == 1);
    }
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
    if (needs_ack) {
        uint64_t start = mach_absolute_time();
        while (!request && mach_absolute_time() - start < ticks * 30000) {}
        CHECK(request);
        response = 1;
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
    if (!strcmp(mode, "interrupt")) {
        CHECK(got == -1 && err == EINTR && slot->status == 0 && calls == 1);
        fprintf(stderr, "routed: first=-1 errno=EINTR status=0 handler=1\n");
        got = wait_call(child, &slot->status, WNOHANG, NULL);
    }
    if (got == child && slot->status == 9472) wins++;
    else if (got == -1 && err == ECHILD) losses++;
    else CHECK(0);
    return NULL;
}

static void release_single(int sig) {
    if (sig == SIGUSR2) _exit(37);
}

static volatile sig_atomic_t notices, expired;
static volatile sig_atomic_t expected_pid, handler_fd, handler_pid, handler_status, handler_close;
static void count_nested(int sig) {
    if (sig != SIGCHLD) { expired = 1; return; }
    int saved = errno;
    notices++;
    // A second notification must not hide a zero from the first poll.
    if (expected_pid && notices == 1) {
        int status = 0;
        handler_pid = waitpid(expected_pid, &status, WNOHANG);
        handler_status = status;
        handler_close = close(handler_fd);
    }
    errno = saved;
}
// A SIGCHLD handler that makes its own calls while a passthrough close (or a
// wait4) is interrupted (#508). Case names are nest_<action>_<position>.
// Positions: entry and gate (an open descriptor, the notice before the close
// runs or while it returns), entry_err and gate_err (a descriptor that is not
// open, so the close answers EBADF), free (no call in flight). Natively the
// fixture raises SIGCHLD just before or just after the close; routed, a test
// check point sends it at that stop. Readiness is sigwait and pipe bytes: no
// sleep and no retry.
#define H_PREFIX "nest_"
static const char *h_action;
static char h_before[96], h_after[96], h_repeat[96], h_helper_mark[96];
static int h_native, h_target = -1, h_file = -1, h_victim[2], h_pipe[2], h_feed[2] = {-1, -1}, h_ready[2];
static volatile sig_atomic_t h_ran, h_status, h_seen = -1, h_same = 99, h_same_errno;
static volatile ssize_t h_w1, h_w2;
static volatile off_t h_off = -1;
static volatile pid_t h_reaped = -9, h_polled = -9, h_spawned = -1;
static volatile int h_rstatus = -1, h_rerrno;
static pid_t h_child, h_live = -1;
static sigjmp_buf h_jump;
static _Atomic unsigned long h_spins;
static volatile long h_advanced = -1;
static char h_open_path[1024];

static int h_is(const char *a) { return !strcmp(h_action, a); }
static void h_mark(const char *s) { (void)write(2, s, strlen(s)); }
static void *h_spin(void *x) {
    (void)x;
    (void)write(h_ready[1], "r", 1);
    for (;;) atomic_fetch_add(&h_spins, 1);
    return NULL;
}
static volatile int h_helper_calls;
// Not a tail call: the close runs one frame below the interrupted frame.
static __attribute__((noinline)) int h_helper_close(int fd) {
    int r = close(fd);
    h_helper_calls++;
    h_mark(h_helper_mark);  // the helper's own close returned
    return r;
}

static void h_usr1(int sig) { (void)sig; }

static void h_handler(int sig, siginfo_t *info, void *ctx) {
    (void)info; (void)ctx;
    int saved = errno;
    if (sig != SIGCHLD) _exit(40);
    if (h_ran++) { h_mark(h_repeat); errno = saved; return; }
    if (h_target >= 0) h_seen = fcntl(h_target, F_GETFD) != -1;
    h_mark(h_before);
    if ((h_is("wrong_return") || h_is("helper")) && h_target >= 0) siglongjmp(h_jump, 1);
    if (h_is("write")) {
        if (write(h_pipe[1], "!", 1) != 1) h_status = 41;
    } else if (h_is("close") || h_is("socket") || h_is("wait_owner")) {
        if (close(h_victim[1])) h_status = 42;
    } else if (h_is("wait_owner_write")) {
        // The program's first calls on these numbers, all on host files.
        if (write(h_pipe[1], "!", 1) != 1 || fcntl(h_pipe[1], F_GETFL) < 0) h_status = 50;
    } else if (h_is("wait_owner_wait")) {
        h_polled = waitpid(h_live, NULL, WNOHANG);
    } else if (h_is("wait")) {
        int st = -1;
        h_reaped = waitpid(-1, &st, WNOHANG);
        h_rstatus = st;
    } else if (h_is("closewait") || h_is("extended")) {
        int st = -1;
        if (close(h_victim[1]))
            _exit(42);
        h_mark("routed: handler close ok\n");
        h_reaped = waitpid(-1, &st, h_is("extended") ? 19 : WNOHANG);
        h_rstatus = st;
    } else if (h_is("poll")) {
        h_polled = waitpid(h_live, NULL, WNOHANG);
    } else if (h_is("nochild")) {
        h_reaped = waitpid(-1, NULL, WNOHANG);
        h_rerrno = errno;
    } else if (h_is("same")) {
        h_same = close(h_target);
        h_same_errno = errno;
    } else if (h_is("io")) {
        h_w1 = write(h_file, "A", 1);
        h_w2 = write(20, "B", 1);
        h_off = lseek(h_file, 0, SEEK_CUR);
        if (write(h_pipe[1], "!", 1) != 1) h_status = 43;
    } else if (h_is("sibling")) {
        unsigned long before = atomic_load(&h_spins);
        if (close(h_victim[1])) h_status = 45;
        int st = -1;
        h_reaped = waitpid(-1, &st, WNOHANG);
        h_rstatus = st;
        h_advanced = (long)(atomic_load(&h_spins) - before);
    } else if (h_is("repeat") || h_is("nested")) {
        if (h_native) raise(SIGCHLD);  // repeat: masked, so it queues; nested: SA_NODEFER
        if (close(178) != -1 || errno != EBADF) h_status = 46;
    } else if (h_is("open")) {
        int f = open(h_open_path, O_CREAT | O_RDWR, 0600);
        if (f < 0 || close(f)) h_status = 47;
    } else if (h_is("dup2")) {
        h_same = dup2(h_file, h_target);
    } else if (h_is("spawn")) {
        pid_t q = -1;
        char *argv[] = {"/usr/bin/true", NULL};
        if (posix_spawn(&q, "/usr/bin/true", NULL, NULL, argv, environ)) h_status = 48;
        h_spawned = q;
    } else if (h_is("park")) {
        // The poll answers 0. Natively the live child then exits once its
        // input closes, and the blocking wait collects it. Routed, the input
        // stays open, so the blocking wait meets a live child: a parked wait.
        h_polled = waitpid(h_live, NULL, WNOHANG);
        if (h_native && close(h_feed[1])) h_status = 49;
        int st = -1;
        h_reaped = waitpid(h_live, &st, 0);
        h_rstatus = st;
    }
    h_mark(h_after);
    errno = saved;
}

static void handler_case(const char *mode, const char *name, const char *file) {
    static const char *positions[] = {"_entry_err", "_gate_err", "_gate_sig", "_entry", "_gate", "_free"};
    const char *position = NULL;
    size_t length = strlen(name);
    for (unsigned i = 0; i < 6 && !position; i++) {
        size_t n = strlen(positions[i]);
        if (length > n && !strcmp(name + length - n, positions[i])) position = positions[i] + 1;
    }
    CHECK(position && !strncmp(name, H_PREFIX, strlen(H_PREFIX)));
    static char action[64];
    size_t n = length - strlen(H_PREFIX) - strlen(position) - 1;
    CHECK(n < sizeof action);
    memcpy(action, name + strlen(H_PREFIX), n);
    action[n] = 0;
    h_action = action;
    h_native = !strcmp(mode, "native");
    int gate = !strncmp(position, "gate", 4), err = strstr(position, "_err") != NULL;
    int free_ = !strcmp(position, "free"), wait_owner = !strncmp(h_action, "wait_owner", 10);
    snprintf(h_before, sizeof h_before, "routed: handler case=%s before\n", name);
    snprintf(h_after, sizeof h_after, "routed: handler case=%s after\n", name);
    snprintf(h_repeat, sizeof h_repeat, "routed: handler case=%s repeat\n", name);
    snprintf(h_helper_mark, sizeof h_helper_mark, "routed: handler case=%s helper closed\n", name);
    const char *slash = strrchr(file, '/');
    CHECK(slash && (size_t)(slash - file) + 20 < sizeof h_open_path);
    snprintf(h_open_path, sizeof h_open_path, "%.*s/handler-open.txt", (int)(slash - file), file);
    CHECK(!pipe(h_pipe) && !pipe(h_victim) && !pipe(h_ready));
    sigset_t chld, none;
    sigemptyset(&chld); sigaddset(&chld, SIGCHLD); sigemptyset(&none);
    CHECK(!sigprocmask(SIG_BLOCK, &chld, NULL));
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_sigaction = h_handler;
    // Codex's flags: SA_SIGINFO|SA_RESTART.
    sa.sa_flags = SA_SIGINFO | SA_RESTART | (h_is("nested") ? SA_NODEFER : 0) | (h_is("park") ? SA_NOCLDSTOP : 0);
    sigemptyset(&sa.sa_mask);
    CHECK(!sigaction(SIGCHLD, &sa, NULL));
    // gate_sig: routed, the platform's check point sends SIGUSR1 at the
    // step off the owner's gate; natively nothing sends it.
    if (!strcmp(position, "gate_sig")) CHECK(signal(SIGUSR1, h_usr1) != SIG_ERR);
    char *argv[] = {"/usr/bin/true", NULL};
    CHECK(!posix_spawn(&h_child, "/usr/bin/true", NULL, NULL, argv, environ));
    int got = 0;
    CHECK(!sigwait(&chld, &got) && got == SIGCHLD);  // the child has exited
    if (h_is("nochild")) {
        int st = -1;
        CHECK(waitpid(h_child, &st, 0) == h_child && WIFEXITED(st) && !WEXITSTATUS(st));
        h_child = -1;
    }
    if (h_is("poll") || h_is("park") || h_is("live") || h_is("wait_owner_wait")) {
        CHECK(!pipe(h_feed));
        posix_spawn_file_actions_t fa;
        CHECK(!posix_spawn_file_actions_init(&fa) && !posix_spawn_file_actions_adddup2(&fa, h_feed[0], 0)
              && !posix_spawn_file_actions_addclose(&fa, h_feed[1]));
        char *cat[] = {"/bin/cat", NULL};
        CHECK(!posix_spawn(&h_live, "/bin/cat", &fa, NULL, cat, environ));
        CHECK(!close(h_feed[0]));
    }
    if (h_is("sibling")) {
        pthread_t thread;
        char r;
        CHECK(!pthread_create(&thread, NULL, h_spin, NULL));  // inherits the blocked mask
        CHECK(read(h_ready[0], &r, 1) == 1);
    }
    if (h_is("io") || h_is("dup2")) {
        h_file = open(file, O_CREAT | O_EXCL | O_RDWR, 0600);
        CHECK(h_file >= 0);
        if (h_is("io")) CHECK(dup2(h_file, 20) == 20);
    }
    int sv[2] = {-1, -1};
    if (h_is("socket")) CHECK(!socketpair(AF_UNIX, SOCK_STREAM, 0, sv));
    CHECK(!sigprocmask(SIG_SETMASK, &none, NULL));
    int r = 0, e = 0;
    if (free_) {
        CHECK(!raise(SIGCHLD));
    } else if (wait_owner) {
        // The interrupted call is a wait4 given a rusage pointer.
        struct rusage ru;
        int st = -1;
        if (h_native) CHECK(!raise(SIGCHLD));
        r = wait4(h_child, &st, WNOHANG, &ru);
        e = errno;
        CHECK(r == h_child && WIFEXITED(st));
        r = 1;  // checked above; the child's own ID differs in every run
        h_child = -1;
    } else {
        h_target = err ? (gate ? 176 : 175) : (gate ? 174 : 173);
        if (!err) CHECK(dup2(h_is("socket") ? sv[0] : h_pipe[0], h_target) == h_target);
        if ((h_is("wrong_return") || h_is("helper")) && sigsetjmp(h_jump, 1)) {
            // The handler left by a long jump; the same stub is called again.
            if (h_is("wrong_return")) CHECK(close(177) == -1 && errno == EBADF);
            else CHECK(!h_helper_close(h_victim[1]));
            if (!err) CHECK((close(h_target) == 0) == !gate);
            int st = -1;
            CHECK(waitpid(h_child, &st, 0) == h_child && WIFEXITED(st) && !WEXITSTATUS(st));
            CHECK(waitpid(-1, &st, WNOHANG) == -1 && errno == ECHILD);
            fprintf(stderr, "routed: handler case=%s ok left the handler seen=%d\n", name, (int)h_seen);
            return;
        }
        if (h_native && !gate) CHECK(!raise(SIGCHLD));
        errno = 0;
        r = close(h_target);  // the interrupted call
        e = errno;
        if (h_native && gate) CHECK(!raise(SIGCHLD));
        CHECK(errno == e);
    }
    int expect = h_is("repeat") || h_is("nested") || h_is("park") ? 2 : 1;
    CHECK(h_ran == expect && !h_status);
    if (!free_ && !wait_owner) {
        // Order is claimed only where the descriptor was open before the call.
        if (!err) CHECK(h_seen == !gate);
        int first = (h_is("same") || h_is("dup2")) && !gate && !err;
        if (h_is("dup2") && !gate) CHECK(r == 0);
        else if (err || first) CHECK(r == -1 && e == EBADF);
        else CHECK(r == 0);
        if (h_is("same")) CHECK(h_same == -1 ? h_same_errno == EBADF && (gate || err) : (!gate && !err));
        if (h_is("dup2")) CHECK(h_same == h_target);
        if (h_is("dup2") && gate) CHECK(!close(h_target));
        CHECK(fcntl(h_target, F_GETFD) == -1 && errno == EBADF);
    }
    char b[4] = {0};
    if (h_is("write") || h_is("wait_owner_write")) CHECK(read(h_pipe[0], b, 2) == 1 && b[0] == '!');
    if (h_is("close") || h_is("socket") || h_is("wait_owner")) CHECK(close(h_victim[1]) == -1 && errno == EBADF);
    if (h_is("socket")) CHECK(!close(sv[0]) && !close(sv[1]));
    if (h_is("io")) {
        CHECK(h_w1 == 1 && h_w2 == 1 && h_off == 2);
        CHECK(read(h_pipe[0], b, 2) == 1 && b[0] == '!');
        CHECK(lseek(h_file, 0, SEEK_CUR) == 2);
        CHECK(!close(20) && !close(h_file));
        CHECK(fcntl(20, F_GETFD) == -1 && errno == EBADF);
        CHECK(dup2(h_pipe[0], 20) == 20 && !close(20));  // the number can be used again
        int again = open(file, O_RDONLY);
        CHECK(again >= 0 && read(again, b, 4) == 2 && !memcmp(b, "AB", 2) && !close(again));
    }
    if (h_is("dup2")) CHECK(!close(h_file));
    int st = -1;
    if (h_is("nochild")) CHECK(h_reaped == -1 && h_rerrno == ECHILD);
    if (h_is("poll") || h_is("live") || h_is("wait_owner_wait")) {
        if (h_is("poll") || h_is("wait_owner_wait")) CHECK(h_polled == 0);
        CHECK(!sigprocmask(SIG_BLOCK, &chld, NULL) && !close(h_feed[1]));
        CHECK(waitpid(h_live, &st, 0) == h_live && WIFEXITED(st) && !WEXITSTATUS(st));
    }
    if (h_is("park")) CHECK(h_polled == 0 && h_reaped == h_live && WIFEXITED(h_rstatus) && !WEXITSTATUS(h_rstatus));
    if (h_is("spawn")) CHECK(h_spawned > 0 && waitpid(h_spawned, &st, 0) == h_spawned && WIFEXITED(st) && !WEXITSTATUS(st));
    if (h_is("sibling")) {
        CHECK(close(h_victim[1]) == -1 && errno == EBADF);
        fprintf(stderr, "routed: handler case=%s sibling advanced=%ld\n", name, h_advanced);
    }
    if (h_is("wait") || h_is("sibling") || h_is("closewait") || h_is("extended")) {
        CHECK(h_reaped == h_child && WIFEXITED(h_rstatus) && !WEXITSTATUS(h_rstatus));
    } else if (h_child > 0) {
        CHECK(waitpid(h_child, &st, 0) == h_child && WIFEXITED(st) && !WEXITSTATUS(st));
    }
    CHECK(waitpid(-1, &st, WNOHANG) == -1 && errno == ECHILD);
    fprintf(stderr, "routed: handler case=%s ok seen=%d answer=%d errno=%d ran=%d\n", name, (int)h_seen, r, e, (int)h_ran);
}

static void ordinary_handler(int seek, int forced, const char *file) {
    int f = seek ? open(file, O_CREAT|O_EXCL|O_RDWR,0600) : -1;
    CHECK(!seek || f>=0);
    struct sigaction action = {0};
    action.sa_handler = count_nested;
    sigset_t mask, before, after;
    sigemptyset(&mask); sigaddset(&mask, SIGCHLD);
    CHECK(!sigprocmask(SIG_BLOCK, &mask, NULL));
    CHECK(!sigprocmask(SIG_BLOCK, NULL, &before));
    CHECK(!sigaction(SIGCHLD, &action, NULL));
    int ends[2]; char byte;
    CHECK(!pipe(ends));
    pid_t pid = fork(); CHECK(pid >= 0);
    if (!pid) _exit(37);
    CHECK(!close(ends[1]) && read(ends[0], &byte, 1)==0);
    if (forced) {
        siginfo_t info = {0};
        CHECK(!waitid(P_PID,pid,&info,WEXITED|WNOWAIT));
        CHECK(info.si_pid==pid && info.si_status==37 && info.si_code==CLD_EXITED);
        CHECK(!close(dup(ends[0])));
        fprintf(stderr,"routed: WNOWAIT pid matched exit=37\n");
    }
    if (seek) CHECK(lseek(f,1LL<<32,SEEK_SET)==(1LL<<32));
    expected_pid=pid; handler_fd=ends[0]; handler_close=-1;
    mask=before; sigdelset(&mask,SIGCHLD);
    CHECK(sigsuspend(&mask)==-1 && errno==EINTR);
    CHECK(!sigprocmask(SIG_BLOCK,NULL,&after));
    fprintf(stderr,"routed: seek=%d calls=%d restored=%d poll=%d matched=%d status=%d close=%d\n",seek,notices,before==after,handler_pid,handler_pid==pid,handler_status,handler_close);
    CHECK(before==after);
    if (forced) {
        int status=0;
        pid_t next=waitpid(pid,&status,WNOHANG);
        int err=errno;
        fprintf(stderr,"routed: subsequent matched=%d status=%d ECHILD=%d\n",next==pid,status,next==-1 && err==ECHILD);
        CHECK(next==-1 && err==ECHILD);
    }
    CHECK(notices>=1 && handler_pid==pid && handler_status==9472 && handler_close==0);
    CHECK(read(ends[0],&byte,1)==-1 && errno==EBADF);
    if (!forced) CHECK(waitpid(pid,NULL,WNOHANG)==-1 && errno==ECHILD);
    if (seek) CHECK(!close(f));
    fprintf(stderr,"routed: handler WNOHANG matched status=37 close=0 EBADF ECHILD mask restored\n");
}
static void ordinary_pair(int disposition) {
    struct sigaction action = {0};
    action.sa_flags = SA_RESTART;
    action.sa_handler = disposition == 0 ? SIG_DFL : count_nested;
    CHECK(!sigaction(SIGCHLD, &action, NULL));
    int gate[2]; char byte;
    CHECK(!pipe(gate));
    pid_t second = fork(); CHECK(second >= 0);
    if (!second) _exit(read(gate[0], &byte, 1) == 1 ? 39 : 40);
    notices = 0;
    pid_t first = fork(); CHECK(first >= 0);
    if (!first) _exit(38);
    for (int i=0; i<2; ++i) {
        int status=0;
        pid_t wanted = i ? second : first;
        if (i == 1) CHECK(write(gate[1], "!", 1)==1);
        pid_t got = waitpid(wanted, &status, 0);
        int err = errno;
        fprintf(stderr,"routed: ordinary disposition=%d child=%d matched=%d status=%d ECHILD=%d calls=%d\n",disposition,i,got==wanted,status,got==-1 && err==ECHILD,notices);
        CHECK(got==wanted && status==(38+i)*256);
        if (disposition==1) CHECK(notices>=1);
        CHECK(waitpid(wanted,NULL,WNOHANG)==-1 && errno==ECHILD);
        notices=0;
    }
    CHECK(!close(gate[0]) && !close(gate[1]));
}
static void nested(int f, int a, int r) {
    struct sigaction action = {0};
    action.sa_handler = count_nested;
    sigset_t mask, before, after;
    sigemptyset(&mask); sigaddset(&mask, SIGCHLD);
    CHECK(!sigprocmask(SIG_BLOCK, &mask, NULL));
    CHECK(!sigprocmask(SIG_BLOCK, NULL, &before));
    CHECK(!sigaction(SIGCHLD, &action, NULL));
    CHECK(!sigaction(SIGALRM, &action, NULL));
    int ends[2]; char b[4];
    CHECK(!pipe(ends));
    pid_t pid = fork(); CHECK(pid >= 0);
    if (!pid) {
        CHECK(write(f,"C",1)==1 && !close(f));
        CHECK(read(f,b,1)==-1 && errno==EBADF);
        int g = open(path,O_RDONLY);
        CHECK(g>=0 && read(g,b,3)==3 && !memcmp(b,"ABC",3) && !close(g));
        fprintf(stderr,"routed: inner inherited C closed EBADF reopened ABC fd=%d\n", f);
        _exit(37);
    }
    CHECK(!close(ends[1]) && read(ends[0],b,1)==0 && !close(ends[0]));
    CHECK(!close(f) && read(f,b,1)==-1 && errno==EBADF);
    CHECK(write(a,"!",1)==1 && read(r,b,1)==1);
    int g = open(path,O_RDONLY);
    CHECK(g>=0 && read(g,b,4)==4 && !memcmp(b,"ABCD",4));
    expected_pid=pid; handler_fd=g; handler_close=-1;
    fprintf(stderr,"routed: middle inherited closed EBADF reopened ABCD fd=%d\n", f);
    mask=before; sigdelset(&mask,SIGCHLD); sigdelset(&mask,SIGALRM);
    alarm(5);
    int rc=sigsuspend(&mask), err=errno;
    alarm(0);
    CHECK(!sigprocmask(SIG_BLOCK,NULL,&after));
    int n=notices, status=handler_status;
    pid_t got=handler_pid;
    int again=waitpid(pid,NULL,WNOHANG), last_err=errno;
    fprintf(stderr,"routed: nested calls=%d alarm=%d rc=%d errno=%d restored=%d child=%d got=%d status=%d again=%d err=%d\n",n,expired,rc,err,before==after,pid,got,status,again,last_err);
    CHECK(n>=1 && !expired && rc==-1 && err==EINTR && before==after);
    CHECK(got==pid && status==9472 && again==-1 && last_err==ECHILD && handler_close==0);
    CHECK(read(g,b,1)==-1 && errno==EBADF);
    expected_pid=0;
    CHECK(!sigprocmask(SIG_SETMASK,&mask,NULL));
    for(int disposition=0; disposition<2; ++disposition) ordinary_pair(disposition);
}

static void sel_notice(int sig) { (void)sig; }
static void selection(const char *name, const char *file, int native) {
    int nullstatus = !strcmp(name, "sel_null"),
        nested = !strcmp(name, "sel_queued") || !strcmp(name, "sel_nested") || !strcmp(name, "sel_recorded") || nullstatus,
        st = 123;
    int ignore = !strcmp(name, "sel_ignore"), nowait = !strcmp(name, "sel_nowait"),
        sig = !strcmp(name, "sel_signal") ? SIGKILL : !strcmp(name, "sel_term") ? SIGTERM :
              (!strcmp(name, "sel_pipe") || !strcmp(name, "sel_queued") || !strcmp(name, "sel_x_report")) ? SIGPIPE : 0;
    if (ignore || nowait) {
        struct sigaction sa = {0};
        sa.sa_handler = ignore ? SIG_IGN : SIG_DFL;
        sa.sa_flags = nowait ? SA_NOCLDWAIT : 0;
        CHECK(!sigaction(SIGCHLD, &sa, NULL));
        fprintf(stderr, "routed: action ignore=%d nowait=%d\n", ignore, nowait);
    }
    if (nested) {
        pid_t mid = fork();
        CHECK(mid >= 0);
        if (mid) {
            CHECK(waitpid(mid, &st, 0) == mid && st == 0);
            fprintf(stderr, "routed: outer reaped\n");
            return;
        }
        CHECK(signal(SIGCHLD, sel_notice) != SIG_ERR);
    }
    int live = !strcmp(name, "sel_stop") || !strcmp(name, "sel_wake") || !strcmp(name, "sel_empty"),
        mixed = !strcmp(name, "sel_mixed"), multi = !strcmp(name, "sel_multi");
    int ends[2], held[2], start[2];
    char byte;
    CHECK(!pipe(ends) && !pipe(held) && !pipe(start));
    pid_t extra = 0;
    if (mixed || multi) {
        extra = fork();
        CHECK(extra >= 0);
        if (!extra) {
            CHECK(!close(ends[1]));
            if (mixed) {
                CHECK(!close(held[1]));
                CHECK(read(held[0], &byte, 1) == 1);
            }
            _exit(38);
        }
    }
    pid_t pid = fork();
    CHECK(pid >= 0);
    if (!pid) {
        if (live) {
            CHECK(!close(held[1]));
            CHECK(write(start[1], "!", 1) == 1 && read(held[0], &byte, 1) == 1);
        }
        if (nested) {
            int f = open(file, O_WRONLY | O_CREAT | O_EXCL, 0600);
            CHECK(f >= 0 && write(f, "ABCD", 4) == 4 && !close(f));
        }
        if (sig) {
            raise(sig);
            _exit(41);
        }
        _exit(37);
    }
    if (live) {
        CHECK(read(start[0], &byte, 1) == 1);
    } else
        CHECK(!close(ends[1]) && read(ends[0], &byte, 1) == 0);
    siginfo_t info = {0};
    if (native && !live && !ignore && !nowait)
        CHECK(!waitid(P_PID, pid, &info, WEXITED | WNOWAIT) && info.si_pid == pid &&
              info.si_status == (sig ? sig : 37));
    if (native && (ignore || nowait)) {
        CHECK(waitid(P_PID, pid, &info, WEXITED | WNOWAIT) == -1 && errno == ECHILD);
        fprintf(stderr, "routed: no waitable child confirmed\n");
    }
    if (multi && native)
        CHECK(!waitid(P_PID, extra, &info, WEXITED | WNOWAIT));
    if (!strcmp(name, "sel_miss")) {
        CHECK(wait4(getpid(), &st, 19, NULL) == -1 && errno == ECHILD && st == 123);
        fprintf(stderr, "routed: positive miss ECHILD unchanged\n");
        CHECK(waitpid(pid, &st, 0) == pid && st == 9472);
        return;
    }
    if (sig) {
        int opts = WNOHANG | WUNTRACED | WCONTINUED;
        fprintf(stderr, "routed: %s terminal entry signal=%d\n", name, sig);
        pid_t got = wait4(-1, &st, opts, NULL);
        fprintf(stderr, "routed: answer matched=%d status=%d\n", got == pid, st);
        CHECK(got == pid && st == sig && WIFSIGNALED(st) && WTERMSIG(st) == sig);
        st = 123;
        got = wait4(-1, &st, opts, NULL);
        int err = errno;
        fprintf(stderr, "routed: repeat result=%d errno=%d status=%d\n", got, err, st);
        CHECK(got == -1 && err == ECHILD && st == 123);
        return;
    }
    if (strncmp(name, "sel_any", 7) && !nested && strcmp(name, "sel_stub")) {
        int who = !strcmp(name, "sel_group") ? 0 : !strcmp(name, "sel_positive") ? pid : -1;
        int flags = !strcmp(name, "sel_two")       ? 2
                    : !strcmp(name, "sel_sixteen") ? 16
                    : !strcmp(name, "sel_bits")    ? 0x41
                                                   : 19;
        fprintf(stderr, "routed: %s entering flags=%d\n", name, flags);
        pid_t r = wait4(who, &st, flags, NULL);
        int err = errno;
        fprintf(stderr, "routed: answer got=%d status=%d err=%d\n", r, st, err);
        if (live) {
            CHECK(!r && st == 123 && write(held[1], "!", 1) == 1 && waitpid(pid, &st, 0) == pid &&
                  st == 9472);
            fprintf(stderr, "routed: released and reaped expected child status=%d\n", st);
            return;
        }
        if (ignore || nowait) {
            CHECK(r == -1 && err == ECHILD && st == 123);
            return;
        }
        // With two exited children either can be selected first.
        if (multi && r == extra) {
            CHECK(WIFEXITED(st) && WEXITSTATUS(st) == 38);
            CHECK(waitpid(pid, &st, 0) == pid && WIFEXITED(st) && WEXITSTATUS(st) == 37);
            return;
        }
        CHECK(r == pid && WIFEXITED(st) && WEXITSTATUS(st) == 37);
        if (mixed)
            CHECK(write(held[1], "!", 1) == 1);
        if (mixed || multi)
            CHECK(waitpid(extra, &st, 0) == extra && WIFEXITED(st) && WEXITSTATUS(st) == 38);
        return;
    }
    fprintf(stderr, "routed: %s terminal entry\n", name);
    int opts = WNOHANG | WUNTRACED | WCONTINUED;
    struct rusage ru;
    memset(&ru, 0xff, sizeof ru);
    wait_call =
        !strcmp(name, "sel_stub") ? (__typeof__(wait_call))dlsym(RTLD_DEFAULT, "__wait4") : wait4;
    CHECK(wait_call);
    pid_t got = wait_call(-1, nullstatus ? NULL : &st, opts, nested ? &ru : NULL);
    if (nested) {
        CHECK(ru.ru_utime.tv_sec >= 0 && ru.ru_stime.tv_sec >= 0 && ru.ru_maxrss >= 0);
        fprintf(stderr, "routed: usage filled\n");
    }
    fprintf(stderr, "routed: answer matched=%d status=%d\n", got == pid, st);
    CHECK(got == pid && st == (nullstatus ? 123 : 9472));
    st = 123;
    got = wait_call(-1, &st, opts, NULL);
    int err = errno;
    fprintf(stderr, "routed: repeat result=%d errno=%d status=%d\n", got, err, st);
    CHECK(got == -1 && err == ECHILD && st == 123);
}
// #520: a child's path stat and its parent's own call overlap. The child
// stats `seed.txt` beside the destination (or that directory, or with a bad
// buffer, or without following links, or with `_atfd` relative to an open
// descriptor for that directory), or with `_access` checks it with
// faccessat instead (for reading, or with `_existence_access` for existence
// with flags 0x30, #597); the parent then stats the same file
// (without following links for `_parent_nofollow`), or with `_free` only asks
// an open descriptor for its path, or with `_close` closes that descriptor
// through the close stub (6) directly, or with `_close_nocancel` through
// `__close_nocancel`. Umbra's library replaces that name, and passes the high
// number used here on to the traced stub (399). So both cases still show a
// parent stopped at a close stub's entry before the child gets its answer; with
// `_getdirentries` reads the open directory through the traced
// `__getdirentries64` (344); with `_read` reads the open file through the
// interposer's read; with `_release` closes it through the interposer's
// close; with `_getcwd` asks for the working directory through
// the interposer; with `_fstatfs` (after the child's no-follow stat) asks
// for the open file's filesystem through libc's fstatfs (346). Each answer is printed the moment its call
// returns; then one reap and the ECHILD after it, for comparison with native.
// libsystem_kernel's own `close`: the stub (`movz x16, #6; svc #0x80`) that
// dladdr, which is not interposed, names `close`. Under the tracer either
// word may hold a breakpoint (`brk`) instead. The search needs the library's
// base, so it looks up `__getdirentries64`, a name there that Umbra does not
// replace: dlsym answers a replaced name, such as `__close_nocancel`, with
// Umbra's own library, which has no such stub.
static int (*close_stub(void))(int) {
    Dl_info info;
    CHECK(dladdr(dlsym(RTLD_DEFAULT, "__getdirentries64"), &info));
    const struct mach_header_64 *header = info.dli_fbase;
    const struct load_command *command = (const void *)(header + 1);
    uint64_t text = 0;
    for (uint32_t i = 0; i < header->ncmds; i++) {
        const struct segment_command_64 *segment = (const void *)command;
        if (command->cmd == LC_SEGMENT_64 && !strcmp(segment->segname, "__TEXT")) text = segment->vmsize;
        command = (const void *)((const char *)command + command->cmdsize);
    }
    const uint32_t *code = (const void *)header;
    for (uint64_t i = 0; i + 1 < text / 4; i++) {
        int brk0 = (code[i] & 0xffe0001f) == 0xd4200000, brk1 = (code[i + 1] & 0xffe0001f) == 0xd4200000;
        if (!((code[i] == 0xd28000d0 || brk0) && (code[i + 1] == 0xd4001001 || brk1))) continue;
        Dl_info at;
        if (dladdr(&code[i], &at) && at.dli_saddr == &code[i] && at.dli_sname &&
            !strcmp(at.dli_sname, "close"))
            return (int (*)(int))(void *)&code[i];
    }
    return NULL;
}

static void stat_order(const char *c, const char *dest) {
    char dir[1024], file[1100], name[1024];
    CHECK(strlcpy(dir, dest, sizeof dir) < sizeof dir);
    char *slash = strrchr(dir, '/');
    CHECK(slash);
    *slash = 0;
    snprintf(file, sizeof file, "%s/seed.txt", dir);
    int isdir = !!strstr(c, "_dir"), fault = !!strstr(c, "_fault");
    int nofollow = !strncmp(c, "stat_order_nofollow", 19), free_case = !!strstr(c, "_free");
    int parent_nofollow = !strcmp(c, "stat_order_parent_nofollow");
    int close_case = !!strstr(c, "_close"), nocancel = !!strstr(c, "_nocancel");
    int entries = !!strstr(c, "_getdirentries"), read_case = !!strstr(c, "_read");
    int atfd = !!strstr(c, "_atfd"), access_case = !!strstr(c, "_access");
    int cwd_case = !!strstr(c, "_getcwd"), fstatfs_case = !!strstr(c, "_fstatfs");
    int release_case = !!strstr(c, "_release");
    if (cwd_case) alarm(50);
    int g = -1, d = -1, p[2], status = -1;
    if (atfd) CHECK((d = open(dir, O_RDONLY | O_DIRECTORY)) >= 0);
    if (close_case || entries || read_case || fstatfs_case) alarm(50);
    if (free_case || close_case || release_case || read_case || fstatfs_case) CHECK((g = open(file, O_RDONLY)) >= 0);
    if (entries) CHECK((g = open(dir, O_RDONLY | O_DIRECTORY)) >= 0);
    CHECK(!pipe(p));
    pid_t k = fork();
    CHECK(k >= 0);
    if (!k) {
        struct stat st;
        CHECK(write(p[1], "!", 1) == 1);
        if (access_case) {
            int exists = !!strstr(c, "_existence");
            int rc = faccessat(AT_FDCWD, file, exists ? F_OK : R_OK,
                               exists ? AT_EACCESS | AT_SYMLINK_NOFOLLOW : 0),
                e = rc ? errno : 0;
            fprintf(stderr, "routed: stat_order child access rc=%d errno=%d\n", rc, e);
            _exit(0);
        }
        int rc = fstatat(atfd ? d : AT_FDCWD, atfd ? "seed.txt" : isdir ? dir : file,
                         fault ? (struct stat *)1 : &st, nofollow ? AT_SYMLINK_NOFOLLOW : 0);
        int e = rc ? errno : 0;
        fprintf(stderr, "routed: stat_order child rc=%d errno=%d type=%o size=%lld\n", rc, e,
                rc ? 0 : st.st_mode & S_IFMT, rc || isdir ? 0LL : (long long)st.st_size);
        _exit(0);
    }
    char b;
    CHECK(read(p[0], &b, 1) == 1);
    if (cwd_case) {
        char where[1024];
        char *rc = getcwd(where, sizeof where);
        int e = rc ? 0 : errno;
        fprintf(stderr, "routed: stat_order parent getcwd ok=%d errno=%d\n", !!rc, e);
        CHECK(rc);
    } else if (entries) {
        ssize_t (*stub)(int, void *, size_t, off_t *) =
            (ssize_t (*)(int, void *, size_t, off_t *))dlsym(RTLD_DEFAULT, "__getdirentries64");
        CHECK(stub);
        char buf[8192];
        off_t base = 0;
        ssize_t rc = stub(g, buf, sizeof buf, &base);
        int e = rc < 0 ? errno : 0;
        fprintf(stderr, "routed: stat_order parent getdirentries positive=%d errno=%d\n", rc > 0, e);
        CHECK(rc > 0);
    } else if (read_case) {
        char buf[8];
        ssize_t rc = read(g, buf, sizeof buf);
        int e = rc < 0 ? errno : 0;
        fprintf(stderr, "routed: stat_order parent read rc=%zd errno=%d seed=%d\n", rc, e,
                rc == 5 && !memcmp(buf, "seed\n", 5));
        CHECK(rc == 5);
    } else if (close_case) {
        // `close` goes straight to the stub the platform traces: dlsym answers
        // `close` with the interposer's. It does so for `__close_nocancel` too,
        // which passes this high number on to its traced stub.
        int (*stub)(int) = nocancel ? (int (*)(int))dlsym(RTLD_DEFAULT, "__close_nocancel")
                                    : close_stub();
        CHECK(stub);
        int rc = stub(g), e = rc ? errno : 0;
        fprintf(stderr, "routed: stat_order parent close rc=%d errno=%d\n", rc, e);
        CHECK(!rc);
    } else if (release_case) {
        // The interposer's `close` (operation 4 of its trap), as a program's
        // own call to close reaches it.
        int rc = close(g), e = rc ? errno : 0;
        fprintf(stderr, "routed: stat_order parent close rc=%d errno=%d\n", rc, e);
        CHECK(!rc);
    } else if (fstatfs_case) {
        // The libc stub the platform traces (fstatfs64, 346). On success the
        // fixture prints 0 for errno itself, so only the return code is
        // compared independently, not errno or the filesystem's fields.
        struct statfs sf;
        int rc = fstatfs(g, &sf), e = rc ? errno : 0;
        fprintf(stderr, "routed: stat_order parent fstatfs rc=%d errno=%d\n", rc, e);
        CHECK(!rc);
    } else if (free_case) {
        int rc = fcntl(g, F_GETPATH, name), e = rc ? errno : 0;
        fprintf(stderr, "routed: stat_order parent getpath rc=%d errno=%d\n", rc, e);
        CHECK(!rc && strstr(name, "seed.txt"));
    } else {
        struct stat st;
        int rc = fstatat(AT_FDCWD, file, &st, parent_nofollow ? AT_SYMLINK_NOFOLLOW : 0);
        int e = rc ? errno : 0;
        fprintf(stderr, "routed: stat_order parent rc=%d errno=%d type=%o size=%lld\n", rc, e,
                rc ? 0 : st.st_mode & S_IFMT, rc ? 0LL : (long long)st.st_size);
        CHECK(!rc && S_ISREG(st.st_mode) && st.st_size == 5);
    }
    CHECK(waitpid(k, &status, 0) == k);
    int again = waitpid(-1, NULL, WNOHANG), again_errno = errno;
    fprintf(stderr, "routed: stat_order case=%s ok status=%d again=%d errno=%d\n", c, status,
            again, again_errno);
    // Matching logs alone would also accept a child that failed in both runs.
    CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 0);
    CHECK(again == -1 && again_errno == ECHILD);
}

// The root process checks an object no process has opened, child A closes a
// descriptor of the run through the interposer, and child B reads the type of
// the run's file or of a pipe. Each target call is the first of its kind, and
// no child starts before both exist (#601).
static void root_third(const char *c, const char *dest) {
    char dir[1024], file[1100], object[1100], b;
    CHECK(strlcpy(dir, dest, sizeof dir) < sizeof dir);
    char *slash = strrchr(dir, '/');
    CHECK(slash);
    *slash = 0;
    snprintf(file, sizeof file, "%s/seed.txt", dir);
    snprintf(object, sizeof object, "%s/check.txt", dir);
    int g = open(file, O_RDONLY), p[2], start[2], status = -1;
    CHECK(g >= 0 && !pipe(p) && !pipe(start));
    int fds = strstr(c, "_pipe") ? p[0] : g;
    pid_t k[2];
    for (int i = 0; i < 2; i++) {
        CHECK((k[i] = fork()) >= 0);
        if (k[i]) continue;
        CHECK(read(start[0], &b, 1) == 1);
        errno = 0;
        if (!i) {
            int rc = close(g), e = errno;
            errno = 0;
            int gone = fcntl(g, F_GETFD), gone_errno = errno;
            fprintf(stderr, "routed: root_third close rc=%d errno=%d gone=%d errno=%d\n", rc, e,
                    gone, gone_errno);
        } else {
            struct stat st;
            memset(&st, 0, sizeof st);
            int rc = fstat(fds, &st), e = errno;
            fprintf(stderr, "routed: root_third fstat rc=%d errno=%d type=%o size=%lld\n", rc, e,
                    st.st_mode & S_IFMT, (long long)st.st_size);
        }
        _exit(0);
    }
    CHECK(write(start[1], "!!", 2) == 2);
    errno = 0;
    int rc = faccessat(AT_FDCWD, object, F_OK, AT_EACCESS | AT_SYMLINK_NOFOLLOW), e = errno;
    fprintf(stderr, "routed: root_third check rc=%d errno=%d\n", rc, e);
    for (int i = 0; i < 2; i++) {
        CHECK(waitpid(k[i], &status, 0) == k[i]);
        CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 0);
    }
    CHECK(waitpid(-1, NULL, WNOHANG) == -1 && errno == ECHILD);
    fprintf(stderr, "routed: root_third done\n");
}

int main(int argc, char **v) {
    if (!strncmp(v[2], "sel_", 4)) {
        alarm(50);
        selection(v[2], v[argc - 1], !strcmp(v[1], "native"));
        return 0;
    }
    alarm(50);
    if (!strncmp(v[2], "root_third", 10)) { root_third(v[2], v[argc - 1]); return 0; }
    if (!strncmp(v[2], "stat_order", 10)) { stat_order(v[2], v[argc - 1]); return 0; }
    if (!strncmp(v[2], H_PREFIX, strlen(H_PREFIX))) { handler_case(v[1], v[2], v[argc - 1]); return 0; }
    if (!strcmp(v[2],"ordinary_handler") || !strcmp(v[2],"seek") || !strcmp(v[2],"poll")) { ordinary_handler(!strcmp(v[2],"seek"),!strcmp(v[2],"poll"),v[argc-1]); return 0; }
    mach_timebase_info_data_t tb;
    mach_timebase_info(&tb);
    ticks = 1000000ULL * tb.denom / tb.numer;
    path = v[argc - 1];
    sigset_t set;
    sigemptyset(&set);
    sigaddset(&set, SIGUSR2);
    if (argc == 7) {
        char b[4];
        int r = atoi(v[2]), a = atoi(v[3]), f = atoi(v[4]);
        if (!strcmp(v[1], "single")) {
            // SIGUSR2 was blocked before spawn. Only its handler can release
            // us, even if a debugger stop interrupts the suspension first.
            struct sigaction action = {0};
            action.sa_handler = release_single;
            CHECK(!sigaction(SIGUSR2, &action, NULL));
            sigset_t mask;
            CHECK(!pthread_sigmask(SIG_BLOCK, NULL, &mask));
            sigdelset(&mask, SIGUSR2);
            for (;;) CHECK(sigsuspend(&mask) == -1 && errno == EINTR);
        }
        if (!strcmp(v[1], "spawn")) {
            CHECK(read(r, b, 1) == 1);
            if (b[0] == 'A' || b[0] == 'B') {
                // The pair checks the actual order against the handler clock.
                int reverse = !strcmp(v[5], "reverse");
                int race = reverse || !strcmp(v[5], "overlap");
                unsigned ms = (b[0] == 'A') != reverse ? (race ? 1200 : 3500) : (race ? 0 : 700);
                uint64_t start = mach_absolute_time();
                while (mach_absolute_time() - start < ticks * ms) {}
                fprintf(stderr, "routed: leaving %c %llu\n", b[0], mach_absolute_time());
                return 37;
            }
            if (!strcmp(v[5], "nested")) { nested(f,a,r); return 37; }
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
    all_parked = !strcmp(mode, "all_parked");
    overlap = !strcmp(mode, "overlap") || !strcmp(mode, "reverse");
    owners = (all_parked || !strcmp(mode, "competing")) ? 2 : 1;
    files = (owners == 2 && !all_parked) || !strcmp(mode, "exec_reply") || !strcmp(mode, "nested");
    if (single) CHECK(!pthread_sigmask(SIG_BLOCK, &set, NULL));
    CHECK(signal(SIGUSR1, handler) != SIG_ERR);
    int blocked = !strcmp(mode, "worker_close_blocked");  // no thread can take SIGCHLD
    int off_main = !strcmp(mode, "worker") || !strcmp(mode, "worker_close") || blocked;
    // The disposition cases do not use the acknowledgement pipe.
    close_in_handler = !strcmp(mode, "caught_close") || !strcmp(mode, "worker_close") || blocked;
    int two = all_parked || overlap || !strcmp(mode, "two");
    needs_ack = !strcmp(mode, "handler_ack");
    int caught = needs_ack || two || off_main || !strcmp(mode, "caught") || close_in_handler;
    CHECK(signal(SIGCHLD, ignored ? SIG_IGN : caught ? handler : SIG_DFL) != SIG_ERR);
    if (!strcmp(mode, "siginfo")) {
        struct sigaction action = {0};
        action.sa_flags = SA_SIGINFO | SA_RESTART;
        action.sa_sigaction = record_child;
        CHECK(!sigaction(SIGCHLD, &action, NULL));
        caught = 1;
    }
    if (!strcmp(mode, "interrupt")) {
        struct sigaction action = {0};
        action.sa_handler = handler;
        CHECK(!sigaction(SIGCHLD, &action, NULL));
    }
    if (needs_ack || !strcmp(mode, "interrupt") || blocked) {
        if (needs_ack && !strcmp(v[1], "native")) native_owner = pthread_mach_thread_np(pthread_self());
        sigset_t mask;
        sigemptyset(&mask);
        sigaddset(&mask, SIGCHLD);
        CHECK(!pthread_sigmask(SIG_BLOCK, &mask, NULL));
    }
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
    if (!single && !two) CHECK(!pthread_create(&t, NULL, worker, NULL));
    if (needs_ack || !strcmp(mode, "interrupt")) {
        sigset_t mask;
        sigemptyset(&mask);
        sigaddset(&mask, SIGCHLD);
        CHECK(!pthread_sigmask(SIG_UNBLOCK, &mask, NULL));
    }
    char r[16], a[16], f[16];
    sprintf(r, "%d", gate[0]); sprintf(a, "%d", ack[1]); sprintf(f, "%d", fd);
    char *args[] = {v[0], single ? "single" : "spawn", r, a, f, (char *)mode, (char *)path, NULL};
    if (!strcmp(mode, "spawn_entry") || !strcmp(mode, "spawn_gate")) {
        posix_spawnattr_t attr;
        CHECK(!posix_spawnattr_init(&attr));
        CHECK(!posix_spawnattr_setflags(&attr, POSIX_SPAWN_SETSIGDEF));
        CHECK(!posix_spawn(&child, v[0], NULL, &attr, args, environ));
        CHECK(!posix_spawnattr_destroy(&attr));
    } else {
        CHECK(!posix_spawn(&child, v[0], NULL, NULL, args, environ));
    }
    wait_call = dlsym(RTLD_DEFAULT, "__wait4");
    CHECK(wait_call);
    if (two) {
        // B waits on the unused acknowledgement pipe, independently of A.
        sprintf(r, "%d", ack[0]);
        CHECK(!posix_spawn(&second, v[0], NULL, NULL, args, environ));
        sigemptyset(&set);
        sigaddset(&set, SIGCHLD);
        if (overlap) CHECK(!pthread_sigmask(SIG_BLOCK, &set, NULL));
        CHECK(!pthread_create(&t, NULL, worker, NULL));
        if (overlap) CHECK(!pthread_sigmask(SIG_UNBLOCK, &set, NULL));
    }
    if (owners == 2 && !all_parked) CHECK(!pthread_create(&other, NULL, waiter, &slots[1]));
    fprintf(stderr, "routed: waiting child=%d fd=%d\n", child, fd);
    if (!strcmp(v[1], "native")) {
        if (single) CHECK(!kill(child, SIGUSR2));
        for (int i = 0; i < owners; i++) atomic_store(&slots[i].release, 1);
    }
    if (off_main) {
        CHECK(!pthread_create(&other, NULL, waiter, &slots[0]));
        CHECK(!pthread_join(other, NULL));
    } else {
        waiter(&slots[0]);
    }
    if (owners == 2 && !all_parked) CHECK(!pthread_join(other, NULL));
    if (!single) CHECK(!pthread_join(t, NULL));
    fprintf(stderr, "routed: wins=%d losses=%d handler=%d\n", wins, losses, calls);
    if (!strcmp(mode, "siginfo")) {
        fprintf(stderr, "routed: info child=%d pid=%d code=%d status=%d\n",
                child, sender, event, exit_status);
        CHECK(calls >= 1);
        if (!strcmp(v[1], "native")) CHECK(sender == child && event == CLD_EXITED && exit_status == 37);
    }
    if (needs_ack) {
        fprintf(stderr, "routed: observed=%d response=%d collected=%d status=%d\n",
                observed, response, collected, collected_status);
        CHECK(response && calls == 1);
        if (native_owner) CHECK(observed && collected == child && collected_status == 9472 && losses == 1);
        else CHECK(!observed && !collected && wins == 1);
    } else CHECK(wins == !(ignored || no_wait) && losses == owners - wins);
    if (all_parked || overlap) {
        int status = 0;
        CHECK(wait_call(second, &status, 0, NULL) == second && status == 9472);
        CHECK(first && finished && calls >= 2);
        fprintf(stderr, "routed: handler start %llu end %llu last %llu\n", first, finished, last);
    } else if (!strcmp(mode,"siginfo")) CHECK(calls>=1);
    else CHECK(calls == two + (files || (caught && !blocked) || !strcmp(mode, "change") ||
                    !strcmp(mode, "interrupt")));
    CHECK(wait_call(child, NULL, 0, NULL) == -1 && errno == ECHILD);
    fprintf(stderr, "routed: finished ECHILD\n");
    return 0;
}
