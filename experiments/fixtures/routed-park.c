// Force the child to depend on a sibling of the wait4 caller. In routed
// tests only the platform can release the sibling, after saving each owner.
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <mach/mach.h>
#include <mach/mach_time.h>
#include <time.h>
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

int main(int argc, char **v) {
    alarm(50);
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
    int off_main = !strcmp(mode, "worker") || !strcmp(mode, "worker_close");
    // The disposition cases do not use the acknowledgement pipe.
    close_in_handler = !strcmp(mode, "caught_close") || !strcmp(mode, "worker_close");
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
    if (needs_ack || !strcmp(mode, "interrupt")) {
        if (!strcmp(v[1], "native")) native_owner = pthread_mach_thread_np(pthread_self());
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
    else CHECK(calls == two + (files || caught || !strcmp(mode, "change") ||
                    !strcmp(mode, "interrupt")));
    CHECK(wait_call(child, NULL, 0, NULL) == -1 && errno == ECHILD);
    fprintf(stderr, "routed: finished ECHILD\n");
    return 0;
}
