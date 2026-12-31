// Several waits of one process and the SIGCHLD calls around them (#603, #609).
// usage: routed-waits native|routed <case> <unused output path>
//
// The native run and the routed run must print the same lines. Every order is
// acknowledged. A child ends when its pipe is written or when a check point of the
// platform sets `held`. A wait is parked when the platform has written its slot
// (routed) or when the kernel shows its thread asleep (native). A handler uses
// memory only. An acknowledgement has no time limit here: whoever started the run
// bounds it. A failed precondition exits 91, so it cannot pass as an answer.
#include <dlfcn.h>
#include <errno.h>
#include <arpa/inet.h>
#include <fcntl.h>
#include <libproc.h>
#include <mach/mach.h>
#include <netinet/in.h>
#include <pthread.h>
#include <setjmp.h>
#include <signal.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <sys/sysctl.h>
#include <sys/wait.h>
#include <unistd.h>

// The page sits at a fixed address, so the platform's check points can find it.
#define PAGE ((struct shared *)0x7100000000)
#define MARK 199    // closing this descriptor marks a check point
#define SETTLE 197  // here the platform says what it still owes, and what it sent
#define REPORT 196  // here it says whether an exit report has been read
#define QUEUES 195  // here it counts its own kernel event queues
struct slot { int status; atomic_int saved; pid_t want, got; int err; atomic_int port, done; };
// The platform writes the words up to `looked`, and reads `asleep`.
struct shared { atomic_int held, settled, unshown, sends, idle, report, looked, asleep, called, before, answered, queues; struct slot slot[4]; };

static const char *mode;
static int routed, made, gates[5][2];
static pid_t kid[5];
static char out[4096]; static size_t used;
static struct call { pid_t pid; int code, status; } call_[32];
static atomic_int calls, ordinary, order;
static pid_t (*wait_call)(pid_t, int *, int, struct rusage *);  // a named stub: libc's own wait4 can be call 400
static char order_[32];

static void say(const char *f, ...) {
    va_list a; va_start(a, f); used += (size_t)vsnprintf(out + used, sizeof out - used, f, a); va_end(a);
}
static void leave(int code) { if (write(2, out, used) != (ssize_t)used) _exit(90); _exit(code); }
#define CHECK(x) do { if (!(x)) { say("routed: waits setup line=%d errno=%d\n", __LINE__, errno); leave(91); } } while (0)
#define UNTIL(x) do { while (!(x)) ; } while (0)
// The same in a child process, which does not outlive a native parent that failed.
#define CHILD_UNTIL(x) do { while (!(x)) if (!routed && getppid() == 1) _exit(92); } while (0)

static const char *who(pid_t p) {
    static const char *n[] = {"child1", "child2", "child3", "child4", "child5"};
    for (int i = 0; i < made; i++) if (kid[i] == p) return n[i];
    return p == -1 ? "error" : p ? "other" : "zero";
}
static const char *ended_as(int st) {
    static _Thread_local char b[24];
    if (st == -1) return "untouched";
    snprintf(b, sizeof b, WIFEXITED(st) ? "exit:%d" : "signal:%d", WIFEXITED(st) ? WEXITSTATUS(st) : WTERMSIG(st));
    return b;
}
static void note(siginfo_t *i) {
    // Two threads can be in their handlers at once, so each call takes a place of its own and is counted when it is written.
    static atomic_int place; int n = atomic_fetch_add(&place, 1);
    if (n < 32) call_[n] = (struct call){i->si_pid, i->si_code, i->si_status};
    atomic_fetch_add(&calls, 1); atomic_fetch_add(&PAGE->called, 1);
}
static void on_child(int s, siginfo_t *i, void *c) { (void)s; (void)c; note(i); }
static void traced(int n);
static void on_ordinary(int s) { (void)s; atomic_fetch_add(&ordinary, 1); }
static void on_release(int s) { on_ordinary(s); atomic_store(&PAGE->held, 1); }
// The same after a call that the platform handles.
static void on_call(int s) { int e = errno; traced(1); on_release(s); errno = e; }
// A handler that never returns to the wait it interrupted.
static sigjmp_buf back; static atomic_int left_, clear_;
static void on_leave(int s) { on_ordinary(s); siglongjmp(back, 1); }
// A handler that makes a wait of its own, with SIGCHLD blocked.
static pid_t inner; static int inner_status = -1;
static void on_inner(int s) { int e = errno; inner = waitpid(kid[1], &inner_status, 0); on_ordinary(s); errno = e; }
// A handler that blocks SIGCHLD and stays open until the platform has looked at the running program.
static void on_open(int s) { if (routed) { atomic_store(&PAGE->idle, 1); UNTIL(atomic_load(&PAGE->looked)); } on_ordinary(s); }
static void act(int number, void (*f)(int), int flags) {
    struct sigaction a; memset(&a, 0, sizeof a); a.sa_handler = f; a.sa_flags = flags; sigaddset(&a.sa_mask, SIGCHLD);
    if (sigaction(number, &a, NULL)) _exit(91);
}
static void put(char k) { int n = atomic_fetch_add(&order, 1); if (n < 31) order_[n] = k; }
static int nested;  // 'u' unblocks SIGCHLD in the handler, 'n' never blocked it, 'b' keeps it blocked, 'r' as 'b' once the wait is ready
static void mask_child(int how) {
    sigset_t m; sigemptyset(&m); sigaddset(&m, SIGCHLD); if (pthread_sigmask(how, &m, NULL)) _exit(91);
}
static void on_nested(int s, siginfo_t *i, void *c) {
    (void)s; (void)c;
    int n = atomic_load(&calls), e = errno;
    note(i); put((char)('1' + n)); put('<');
    if (!n && nested == 'r' && routed) UNTIL(atomic_load(&PAGE->held));
    if (!n) { if (nested == 'u') mask_child(SIG_UNBLOCK); if (kill(getpid(), SIGCHLD)) _exit(91); }
    put((char)('1' + n)); put('>'); errno = e;
}
// The first call lets the next child end and stays until the kernel shows its end.
static int ended(pid_t p) {
    int mib[4] = {CTL_KERN, KERN_PROC, KERN_PROC_PID, p}; struct kinfo_proc k; size_t n = sizeof k;
    return !sysctl(mib, 4, &k, &n, NULL, 0) && n == sizeof k && k.kp_proc.p_stat == SZOMB && k.kp_eproc.e_ppid == getpid();
}
static void on_near(int s, siginfo_t *i, void *c) {
    int e = errno, n = atomic_load(&calls); on_child(s, i, c);
    if (!n) { atomic_store(&PAGE->held, 1); UNTIL(ended(kid[1])); }
    errno = e;
}
// The same, and SIGUSR1 comes to the second waiting thread before child 2 ends. In the routed run a check point does both.
static pthread_t second_;
static void on_near_usr1(int s, siginfo_t *i, void *c) {
    int e = errno, n = atomic_load(&calls); on_child(s, i, c);
    if (!n && !routed) { if (pthread_kill(second_, SIGUSR1)) _exit(91); UNTIL(atomic_load(&ordinary)); atomic_store(&PAGE->held, 1); UNTIL(ended(kid[1])); }
    errno = e;
}
// The same as `on_near`, but the first call leaves its wait for good. SIGCHLD stays blocked until the thread unblocks it.
static sigjmp_buf near_;
static void on_near_leave(int s, siginfo_t *i, void *c) {
    int n = atomic_load(&calls); on_near(s, i, c); if (!n) siglongjmp(near_, 1);
}
// Whether a process has ended, collected or not.
static int over(pid_t p) {
    int mib[4] = {CTL_KERN, KERN_PROC, KERN_PROC_PID, p}; struct kinfo_proc k; size_t n = sizeof k;
    return !sysctl(mib, 4, &k, &n, NULL, 0) && (!n || k.kp_proc.p_stat == SZOMB);
}
static atomic_int after;  // a call began when both children had ended
static int both[2];
static void on_over(int s, siginfo_t *i, void *c) {
    int e = errno; if (over(kid[both[0]]) && over(kid[both[1]])) atomic_store(&after, 1);
    on_child(s, i, c); errno = e;
}
static volatile pid_t picked; static volatile int picked_status;
// This call ends only after the ordinary handler of another waiting thread.
static void on_cross(int s, siginfo_t *i, void *c) { on_child(s, i, c); atomic_store(&PAGE->idle, 1); UNTIL(atomic_load(&ordinary)); }
// The same with SA_NODEFER. The ordinary handler needs the second call, which comes inside the first.
static atomic_int begun;
static void on_twice(int s, siginfo_t *i, void *c) {
    int n = atomic_load(&calls); on_child(s, i, c); if (n) return;
    atomic_store(&PAGE->idle, 1); UNTIL(atomic_load(&begun)); if (kill(getpid(), SIGCHLD)) _exit(91); UNTIL(atomic_load(&ordinary));
}
static void on_second(int s) { atomic_store(&begun, 1); UNTIL(atomic_load(&calls) >= 2); on_release(s); }
// Here the ordinary handler is the first one, and ends only after the other thread's SIGCHLD call has begun.
__attribute__((used)) static void on_first(int s) { atomic_store(&PAGE->answered, 1); UNTIL(atomic_load(&calls)); on_release(s); }
// Here it makes a wait of its own for child 4, which ends before or after that wait begins.
static int before_;
static void on_own(int s) {
    int e = errno; struct slot *w = &PAGE->slot[2]; w->status = -1;
    if (before_) { atomic_store(&PAGE->answered, 1); UNTIL(ended(kid[3])); }
    atomic_store(&w->port, (int)pthread_mach_thread_np(pthread_self())); w->got = wait_call(kid[3], &w->status, 0, NULL); on_release(s); errno = e;
}
// The same handler, whose return address is not in the chain of frame records: that chain ends in the handler.
__attribute__((naked)) static void on_hidden(int s) {
    __asm__("sub sp, sp, #32\n stp x29, x30, [sp, #16]\n mov x29, #0\n bl _on_first\n ldp x29, x30, [sp, #16]\n add sp, sp, #32\n ret");
}
// The first call ends only after the second one, on another waiting thread, has begun.
static pthread_t first, initial;
static atomic_int turn; static int by[2];
static void on_both(int s, siginfo_t *i, void *c) {
    int n = atomic_fetch_add(&turn, 1); if (n < 2) by[n] = pthread_equal(pthread_self(), initial) ? 1 : 2;
    on_child(s, i, c); if (!n) { atomic_store(&PAGE->idle, 1); UNTIL(atomic_load(&turn) >= 2); }
}
// The SIGCHLD call of the only waiting thread, beside the first thread. It lets that one's close end once that one is
// held, or natively once it sleeps in the close. "needs": it ends only after that one's handler.
static int line[2], needs; static size_t sent; static atomic_int entering; static mach_port_t other_;
static void on_beside(int s, siginfo_t *i, void *c) {
    int n = atomic_load(&calls), same = 0; on_child(s, i, c); if (n) return;
    atomic_store(&PAGE->idle, 1); if (needs) { UNTIL(atomic_load(&ordinary)); return; }
    // Under the platform a thread also sleeps for a moment while its stop is reported. Only a held one counts there.
    UNTIL(({ thread_basic_info_data_t b; mach_msg_type_number_t k = THREAD_BASIC_INFO_COUNT;
        if (thread_info(other_, THREAD_BASIC_INFO, (thread_info_t)&b, &k)) _exit(91);
        same = atomic_load(&entering) && b.run_state == TH_STATE_WAITING ? same + 1 : 0; routed ? b.suspend_count : same > 200; }));
    static char data[65536]; ssize_t got;
    while (sent) { if ((got = read(line[1], data, sent < sizeof data ? sent : sizeof data)) <= 0) _exit(91); sent -= (size_t)got; }
}
// The platform handles a close, and this one blocks in the kernel until the SIGCHLD call has read all that the connection
// holds. Unlike a file, it needs no path.
static void blocks(void) { UNTIL(atomic_load(&PAGE->idle)); atomic_store(&entering, 1); if (close(line[0])) _exit(91); }
static void connection(void) {
    struct sockaddr_in at = {.sin_len = sizeof at, .sin_family = AF_INET, .sin_addr = {htonl(INADDR_LOOPBACK)}}; socklen_t n = sizeof at;
    int l = socket(AF_INET, SOCK_STREAM, 0); CHECK(l >= 0 && !bind(l, (void *)&at, n) && !listen(l, 1) && !getsockname(l, (void *)&at, &n));
    line[0] = socket(AF_INET, SOCK_STREAM, 0); CHECK(line[0] >= 0 && !connect(line[0], (void *)&at, sizeof at));
    CHECK((line[1] = accept(l, NULL, NULL)) >= 0); struct linger on = {1, 300}; CHECK(!setsockopt(line[0], SOL_SOCKET, SO_LINGER_SEC, &on, sizeof on));
    static char data[65536]; ssize_t put_; CHECK(!fcntl(line[0], F_SETFL, O_NONBLOCK));
    while ((put_ = write(line[0], data, sizeof data)) > 0) sent += (size_t)put_;
    CHECK(errno == EAGAIN && !fcntl(line[0], F_SETFL, 0));
}
// The same from far below the place where the ordinary signal came.
static __attribute__((noinline)) void deep(void) {
    char far_[65536]; __asm__ volatile("" :: "r"(far_) : "memory");  // the whole array is on the stack
    atomic_store(&PAGE->held, 1); blocks(); __asm__ volatile("" :: "r"(far_) : "memory");
}
static void on_blocks(int s) { atomic_store(&PAGE->held, 1); blocks(); on_ordinary(s); }
static void on_plain(int s) { (void)s; }
// The wait that this one interrupts starts again after it. The mark shows when it is parked again.
static atomic_int again_; static void on_again(int s) { (void)s; atomic_store(&PAGE->slot[0].saved, 0); atomic_store(&again_, 1); }
// Both handlers need this flag for a moment, and the ordinary one makes a call while it has it. The SIGCHLD handler asks
// for it once the other thread is held, or natively once that one has had it.
static atomic_int flag_;
static void on_wants(int s, siginfo_t *i, void *c) {
    int n = atomic_load(&calls); on_child(s, i, c); if (n) return;
    atomic_store(&PAGE->idle, 1);
    UNTIL(({ thread_basic_info_data_t b; mach_msg_type_number_t k = THREAD_BASIC_INFO_COUNT;
        if (thread_info(other_, THREAD_BASIC_INFO, (thread_info_t)&b, &k)) _exit(91);
        routed ? b.suspend_count : atomic_load(&entering); }));
    UNTIL(!atomic_exchange(&flag_, 1)); atomic_store(&flag_, 0);
}
static void on_takes(int s) {
    atomic_store(&PAGE->held, 1); UNTIL(atomic_load(&PAGE->idle)); UNTIL(!atomic_exchange(&flag_, 1));
    atomic_store(&entering, 1); traced(1); atomic_store(&flag_, 0); on_ordinary(s);
}
// The SIGCHLD handler needs this one to end. "alt": another handler ran inside it and has returned.
static void on_needed(int s) {
    if (needs > 1 && kill(getpid(), SIGUSR2)) _exit(91);
    atomic_store(&PAGE->held, 1); UNTIL(atomic_load(&calls)); on_ordinary(s);
}
// The SIGCHLD handler leaves its thread's wait for good. SIGCHLD stays blocked.
static void on_child_leave(int s, siginfo_t *i, void *c) { on_child(s, i, c); siglongjmp(back, 1); }
// The same, but routed not before the platform has seen the handler open at its limit.
static void on_late_leave(int s, siginfo_t *i, void *c) {
    on_child(s, i, c); if (routed) UNTIL(atomic_load(&PAGE->looked)); siglongjmp(back, 1);
}
static void on_pick(int s, siginfo_t *i, void *c) {
    int e = errno, st = -1; pid_t r = waitpid(i->si_pid, &st, WNOHANG);
    if (r > 0) { picked = r; picked_status = st; } on_child(s, i, c); errno = e;
}
// The first SIGCHLD call stays open until a second thread has made a wait inside its own handler. Child 2 ends while every
// thread blocks SIGCHLD, so the kernel keeps its signal on the first thread. Then the second one unblocks it and waits.
static void on_near_open(int s, siginfo_t *i, void *c) {
    int e = errno, n = atomic_load(&calls); on_child(s, i, c);
    if (!n) { if (kill(getpid(), SIGUSR1)) _exit(91); UNTIL(atomic_load(&PAGE->slot[2].done)); }
    errno = e;
}
static void on_near_inner(int s) {
    int e = errno; struct slot *w = &PAGE->slot[2]; w->status = -1; atomic_store(&PAGE->held, 1); UNTIL(ended(kid[1]));
    if (routed) while (!atomic_load(&PAGE->report)) if (close(REPORT) != -1 || errno != EBADF) _exit(91);
    mask_child(SIG_UNBLOCK); w->got = wait_call(kid[1], &w->status, 0, NULL); atomic_store(&w->done, 1); on_ordinary(s); errno = e;
}
static int no_restart_;  // the handler interrupts calls
static void install(void (*f)(int, siginfo_t *, void *), int flags) {
    struct sigaction a; memset(&a, 0, sizeof a); a.sa_sigaction = f; a.sa_flags = SA_SIGINFO | (no_restart_ ? 0 : SA_RESTART) | flags;
    CHECK(!sigaction(SIGCHLD, &a, NULL));
}
static int named_signal(const char *c) {
    return strstr(c, "vtalrm") ? SIGVTALRM : strstr(c, "prof") ? SIGPROF : strstr(c, "alrm") ? SIGALRM : strstr(c, "hup") ? SIGHUP : SIGUSR1;
}
static atomic_int stop_;
static void *spins(void *a) { UNTIL(atomic_load(&stop_)); return a; }
static int pending(void) { sigset_t m; CHECK(!sigpending(&m)); return sigismember(&m, SIGCHLD); }

// A child ends with `code`, or by `sig`, once its pipe is written; `held`: once a check point holds, or if it is 2, once
// child 2 has ended, the second wait has begun and the platform has decided about that end; if it is 3, at the second hold.
// `code` -1: with the number of handler calls up to then.
static const char *case_; static void wakes(void);
static int told_[2], line_[2] = {-1, -1};
// A connection whose close blocks until the other end has read everything, or for two minutes.
static void lingers(void) {
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)}; socklen_t n = sizeof a; int l = socket(AF_INET, SOCK_STREAM, 0);
    CHECK(l >= 0 && !bind(l, (void *)&a, n) && !listen(l, 1) && !getsockname(l, (void *)&a, &n));
    line_[0] = socket(AF_INET, SOCK_STREAM, 0); CHECK(line_[0] >= 0 && !connect(line_[0], (void *)&a, n)); line_[1] = accept(l, NULL, NULL); CHECK(line_[1] >= 0);
    struct linger on = {1, 120}; CHECK(!setsockopt(line_[0], SOL_SOCKET, SO_LINGER_SEC, &on, sizeof on)); CHECK(!fcntl(line_[0], F_SETFL, O_NONBLOCK));
    static char full[65536]; for (int none = 0; none < 50;) { if (write(line_[0], full, sizeof full) > 0) none = 0; else { CHECK(errno == EAGAIN); none++; usleep(1000); } }
    CHECK(!fcntl(line_[0], F_SETFL, 0));
}
static void start(int code, int sig, int held) {
    int i = made; CHECK(!pipe(gates[i])); kid[i] = fork(); CHECK(kid[i] >= 0);
    if (!kid[i]) {
        char b;
        if (told_[1]) {  // the connection closes with its last copy
            if (line_[0] >= 0) CHECK(!close(line_[0]));
            atomic_fetch_add(&PAGE->idle, 1);
        }
        if (held == 5) { CHILD_UNTIL(atomic_load(&PAGE->looked));  // the waiting thread has taken its signal
        } else if (held == 6) {  // "woken": natively it sends that signal. It ends the close once the handler has been replaced, and then at its gate
            CHILD_UNTIL(atomic_load(&PAGE->held)); if (!routed && strstr(case_, "_woken")) CHECK(!kill(getppid(), SIGUSR1)); CHILD_UNTIL(atomic_load(&PAGE->answered));
            static char some[65536]; while (read(line_[1], some, sizeof some) > 0) {} CHECK(read(gates[i][0], &b, 1) == 1);
        } else if (held == 4) {  // it answers a read of its parent when a SIGCHLD call has come, and then ends at its gate
            if (!strcmp(case_, "lost_twice_behind")) CHILD_UNTIL(routed ? atomic_load(&PAGE->looked) : atomic_load(&PAGE->called) > 1);
            else CHILD_UNTIL(atomic_load(!strcmp(case_, "open_call_two") ? &PAGE->slot[0].done : routed && strncmp(case_, "lost_", 5) && strcmp(case_, "open_call") ? &PAGE->looked : &PAGE->called)); CHECK(write(told_[1], "t", 1) == 1);
            if (line_[1] >= 0) { static char some[65536]; while (read(line_[1], some, sizeof some) > 0) ; } CHECK(read(gates[i][0], &b, 1) == 1);
        } else if (held == 3) CHILD_UNTIL(atomic_load(&PAGE->held) > 1);
        else if (held > 1) { CHILD_UNTIL(over(kid[1]) && atomic_load(&PAGE->slot[1].port) && (!routed || atomic_load(&PAGE->looked))); }
        else if (held) { CHILD_UNTIL(atomic_load(&PAGE->held)); } else CHECK(read(gates[i][0], &b, 1) == 1);
        if (sig) { signal(sig, SIG_DFL); raise(sig); }
        _exit(code < 0 ? atomic_load(&PAGE->called) : code);
    }
    made++;
}
static void go(int i) { CHECK(write(gates[i][1], "g", 1) == 1); }
// Another thread can collect the child first. Under a helper a child that has ended is handed back, and its signal sent, a
// little later: before that it is not over for this process.
static int collected(pid_t p) {
    int mib[4] = {CTL_KERN, KERN_PROC, KERN_PROC_PID, p}; struct kinfo_proc k; size_t n = sizeof k;
    return !sysctl(mib, 4, &k, &n, NULL, 0) && !n;
}
static void end(int i) { go(i); UNTIL(ended(kid[i]) || collected(kid[i])); }
// The program's calls are complete: the platform owes none, and each one that began was counted.
// A run that owes a call and does not know it gets here too, and then shows its count.
static void settled(int natively) {
    if (!routed) { UNTIL(atomic_load(&calls) >= natively); return; }
    int n; atomic_store(&PAGE->settled, 0);
    do CHECK(close(SETTLE) == -1 && errno == EBADF); while (!(n = atomic_load(&PAGE->settled)));
    UNTIL(atomic_load(&calls) >= n - 1);
}
static void traced(int n) { while (n--) CHECK(close(198) == -1 && errno == EBADF); }

static int stays;
static void *waiter(void *arg) {
    struct slot *s = arg; s->status = -1;
    atomic_store(&s->port, (int)pthread_mach_thread_np(pthread_self())); errno = 0;
    s->got = wait_call(s->want, &s->status, 0, NULL);
    s->err = errno; atomic_store(&s->done, 1);
    if (stays) UNTIL(atomic_load(&calls));  // no other thread can take the call
    return NULL;
}
static void *leaver(void *p) {
    if (!sigsetjmp(back, 0)) { waiter(&PAGE->slot[0]); CHECK(0); }
    traced(3); waiter(&PAGE->slot[1]); return p;
}
static void *near_leaver(void *p) {
    if (!sigsetjmp(near_, 0)) { waiter(&PAGE->slot[0]); CHECK(0); }
    traced(3); mask_child(SIG_UNBLOCK); waiter(&PAGE->slot[1]); return p;
}
// Its SIGCHLD handler is left at once. The thread then makes no call until the other thread's handler has ended.
static void *jumper(void *p) {
    if (!sigsetjmp(back, 0)) { waiter(&PAGE->slot[0]); CHECK(0); }
    UNTIL(atomic_load(&ordinary)); waiter(&PAGE->slot[1]); return p;
}
static void asleep(struct slot *s) {
    UNTIL(atomic_load(&s->port));
    if (routed) { UNTIL(atomic_load(&s->saved)); return; }
    int same = 0;
    UNTIL(({ thread_basic_info_data_t i; mach_msg_type_number_t n = THREAD_BASIC_INFO_COUNT;
        CHECK(!thread_info((mach_port_t)s->port, THREAD_BASIC_INFO, (thread_info_t)&i, &n));
        same = i.run_state == TH_STATE_WAITING ? same + 1 : 0; same > 200; }));
}
static pthread_t park(int n, pid_t want) {
    pthread_t t; PAGE->slot[n].want = want; CHECK(!pthread_create(&t, NULL, waiter, &PAGE->slot[n])); asleep(&PAGE->slot[n]); return t;
}
static void shown(struct slot *s) {
    say("routed: waits answer=%s status=%s errno=%d\n", who(s->got), ended_as(s->status), s->got == -1 ? s->err : 0);
}
static void answer(pthread_t t, int n) { CHECK(!pthread_join(t, NULL)); shown(&PAGE->slot[n]); }
static void collect(int i) {
    int st = -1; errno = 0; pid_t r = waitpid(kid[i], &st, 0);
    say("routed: waits collect=%s status=%s errno=%d\n", who(r), ended_as(st), r == -1 ? errno : 0);
}
static void show_calls(void) {
    int n = atomic_load(&calls); say("routed: waits calls=%d\n", n);
    for (int i = 0; i < n && i < 32; i++)
        say("routed: waits call%d=%s code=%d status=%d\n", i + 1, who(call_[i].pid), call_[i].code, call_[i].status);
}
static void show_first(void) {
    CHECK(atomic_load(&calls)); say("routed: waits first call=%s code=%d status=%d\n", who(call_[0].pid), call_[0].code, call_[0].status);
}
// A thread that makes no traced call.
static semaphore_t rest; static void *idle(void *p) { mask_child(SIG_BLOCK); semaphore_wait(rest); return p; }
static void kernel_sleep(int port) {
    int same = 0;
    UNTIL(({ thread_basic_info_data_t i; mach_msg_type_number_t n = THREAD_BASIC_INFO_COUNT;
        CHECK(!thread_info((mach_port_t)port, THREAD_BASIC_INFO, (thread_info_t)&i, &n));
        same = i.run_state == TH_STATE_WAITING ? same + 1 : 0; same > 200; }));
}
// The kernel offers SIGCHLD to the first thread first. That one sleeps, and this one makes the
// call at which child 1 ends, so the signal goes to a thread that nothing reports then.
static void *sleeper(void *p) { for (;;) pause(); return p; }
static atomic_int taken; static sigset_t *set_;
static void *taker(void *p) {
    atomic_store(&PAGE->slot[3].port, (int)pthread_mach_thread_np(pthread_self()));
    for (;;) { int g = 0; if (sigwait(set_, &g)) return p; if (g == SIGCHLD) atomic_fetch_add(&taken, 1); }
}
static void take_set(void) {
    set_ = mmap(NULL, 16384, PROT_READ | PROT_WRITE, MAP_ANON | MAP_PRIVATE, -1, 0); CHECK(set_ != MAP_FAILED);
    sigemptyset(set_); sigaddset(set_, SIGCHLD);
}
static void *notice_call(void *c) {
    kernel_sleep((int)pthread_mach_thread_np(first)); if (!routed) atomic_store(&PAGE->held, 1);
    CHECK(close(MARK) == -1 && errno == EBADF); for (int i = 0; i < made; i++) UNTIL(ended(kid[i])); traced(3);
    if (!strncmp(c, "sigwait_late", 12)) {  // the program's first thread enters sigwait after the loss and before the replacement
        if (!routed) UNTIL(atomic_load(&calls));
        CHECK(!semaphore_signal(rest));
        asleep(&PAGE->slot[3]);  // routed: the platform holds that thread before the call
        if (!strcmp(c, "sigwait_late_changed")) {  // native has copied the old set; routed is held before the copy
            CHECK(mmap(set_, 16384, PROT_READ | PROT_WRITE, MAP_ANON | MAP_PRIVATE | MAP_FIXED, -1, 0) == (void *)set_); sigaddset(set_, SIGUSR2);
        }
        atomic_store(&PAGE->asleep, 1);
        if (routed) while (!atomic_load(&PAGE->looked)) traced(1);
        traced(20); kernel_sleep(PAGE->slot[3].port); say("routed: waits returns=%d\n", atomic_load(&taken));
        CHECK(!pthread_cancel(initial)); CHECK(!pthread_join(initial, NULL));
    }
    // A replacement that sigwait returned has no call to wait for.
    if (!atomic_load(&taken)) settled(1);
    for (int i = 0; i < made; i++) collect(i);
    if (!strcmp(c, "notice_merged")) {
        if (!routed) UNTIL(atomic_load(&after)); else settled(1);
        say("routed: waits a call after both ends=%d sends with no loss=%d\n", atomic_load(&after), atomic_load(&PAGE->unshown));
    } else show_calls();
    say("routed: waits case=%s left=none\n", (char *)c); leave(0); return c;
}
// The native side of the `idle_*` cases: both waits sleep in the kernel when the signal comes.
static int number, all_block, leaves;
static void block(int how, int n);
static void *sender(void *p) {
    sigset_t m; sigfillset(&m); if (pthread_sigmask(SIG_BLOCK, &m, NULL)) _exit(91);
    asleep(&PAGE->slot[0]); asleep(&PAGE->slot[1]); CHECK(!kill(getpid(), number)); if (leaves) { CHECK(!kill(getpid(), SIGUSR2)); UNTIL(atomic_load(&PAGE->slot[1].done)); } if (all_block) atomic_store(&PAGE->held, 1); for (;;) pause(); return p;
}
// A third thread for the whole run, asleep in the kernel or busy with calls. It blocks the signal.
static int ends_child, takes_child; static atomic_int quiet;
static void *aside(void *busy) {
    sigset_t m; sigfillset(&m); if (pthread_sigmask(SIG_BLOCK, &m, NULL)) _exit(91);
    atomic_store(&PAGE->slot[3].port, (int)pthread_mach_thread_np(pthread_self()));
    // In the "_wake_" case child 2 ends between two of these calls.
    if (busy && ends_child) { UNTIL(atomic_load(&PAGE->slot[1].saved)); go(1); atomic_store(&PAGE->asleep, 1); }
    if (takes_child) block(SIG_UNBLOCK, SIGCHLD);
    if (busy) while (!takes_child || !atomic_load(&PAGE->slot[0].done)) traced(1);
    atomic_store(&quiet, 1);
    semaphore_wait(rest); return NULL;
}
// The native side of `blocked_two_alrm`: children 3 and 4 end one after the other, then the alarm comes.
static void *two_ends(void *p) {
    sigset_t m; sigfillset(&m); if (pthread_sigmask(SIG_BLOCK, &m, NULL)) _exit(91);
    asleep(&PAGE->slot[0]); asleep(&PAGE->slot[1]); atomic_store(&PAGE->called, 1); UNTIL(ended(kid[2])); atomic_store(&PAGE->idle, 1); UNTIL(ended(kid[3]));
    CHECK(!kill(getpid(), SIGALRM)); for (;;) pause(); return p;
}
static int queues(void) {
    if (!routed) return 1;
    int n; atomic_store(&PAGE->queues, 0); do CHECK(close(QUEUES) == -1 && errno == EBADF); while (!(n = atomic_load(&PAGE->queues))); return n;
}
// Ends once the first thread waits. That one is then the process's only thread.
static void *goes(void *p) { block(SIG_BLOCK, SIGALRM); mask_child(SIG_BLOCK); asleep(&PAGE->slot[0]); return p; }
static int alone(pid_t p) { struct proc_taskinfo i; return proc_pidinfo(p, PROC_PIDTASKINFO, 0, &i, sizeof i) == sizeof i && i.pti_threadnum == 1; }
static void block(int how, int n) { sigset_t m; sigemptyset(&m); sigaddset(&m, n); if (pthread_sigmask(how, &m, NULL)) _exit(91); }
// Beside a first thread that waits for child 1: child 2 ends, and SIGUSR1 comes at the platform's question.
static pthread_t first_;
static void *beside(void *p) {
    block(SIG_BLOCK, SIGUSR1); block(SIG_BLOCK, SIGALRM); mask_child(SIG_BLOCK); asleep(&PAGE->slot[0]);
    if (!routed) { CHECK(!pthread_kill(first_, SIGUSR1)); UNTIL(atomic_load(&left_)); }
    end(1); UNTIL(atomic_load(&left_)); UNTIL(atomic_load(&calls)); int st; CHECK(waitpid(kid[1], &st, 0) == kid[1]); atomic_store(&clear_, 1); return p;
}
// Beside a first thread that waits for the only child: this one makes calls until that wait is answered, and runs on.
static void *calls_on(void *p) {
    asleep(&PAGE->slot[0]); if (!routed) atomic_store(&PAGE->held, 1);
    while (!atomic_load(&PAGE->slot[0].done)) traced(1);
    UNTIL(atomic_load(&stop_)); return p;
}
static void *then_next(void *p) { waiter(p); UNTIL(atomic_load(&calls)); go(1); return p; }
// Natively the children end now. In the routed run a check point let them end already.
static void end_all(void) { if (!routed) atomic_store(&PAGE->held, 1); for (int i = 0; i < made; i++) UNTIL(ended(kid[i])); }
static void *two_waits(void *arg) {
    mask_child(SIG_BLOCK); waiter(arg); atomic_store(&PAGE->answered, 1); return waiter((struct slot *)arg + 1);
}

// The `lost_*` cases: a stop is answered with no signal, and that drops the SIGCHLD which one thread took. Its call then comes
// again. That thread blocks SIGCHLD before the platform sends it, as every other thread does, and unblocks it later.
static pthread_t loser_; static atomic_int on_it, elsewhere, woken_;
static struct call first_call[2];  // the first call on that thread, and on any other
static void on_lost(int s, siginfo_t *i, void *c) {
    int other = !pthread_equal(pthread_self(), loser_); atomic_int *n = other ? &elsewhere : &on_it;
    if (!atomic_load(n)) first_call[other] = (struct call){i->si_pid, i->si_code, i->si_status};
    atomic_fetch_add(n, 1); on_child(s, i, c);
}
static void on_wake(int s) { (void)s; atomic_fetch_add(&woken_, 1); }
static void say_lost(void) {
    int n[2] = {atomic_load(&on_it), atomic_load(&elsewhere)}; say("routed: waits calls on its thread=%d on others=%d\n", n[0], n[1]);
    for (int i = 0; i < 2; i++)
        if (n[i]) say("routed: waits first call on %s=%s code=%d status=%d\n", i ? "others" : "its thread", who(first_call[i].pid), first_call[i].code, first_call[i].status);
}
// Its call natively came at the end of child 1. Routed it may come only now.
static void blocks_late(void) {
    if (!routed) UNTIL(atomic_load(&on_it));
    mask_child(SIG_BLOCK); atomic_store(&PAGE->asleep, 1); if (routed) UNTIL(atomic_load(&PAGE->looked)); mask_child(SIG_UNBLOCK); say_lost();
}
// The thread sleeps while another thread's call loses its signal, so nothing reports it.
static void *sleeps_lost(void *c) {
    sigset_t m, open; sigemptyset(&m); sigaddset(&m, SIGUSR2); CHECK(!pthread_sigmask(SIG_BLOCK, &m, NULL)); mask_child(SIG_UNBLOCK);
    CHECK(!pthread_sigmask(SIG_BLOCK, NULL, &open)); sigdelset(&open, SIGUSR2);
    atomic_store(&PAGE->slot[3].port, (int)pthread_mach_thread_np(pthread_self()));
    while (!atomic_load(&woken_)) sigsuspend(&open);
    if (!strcmp(c, "lost_ended")) return c;
    if (!strncmp(c, "unseen_", 7)) {
        // The call came before this thread ran on. A later end meets it in sigwait, which returns the signal.
        say_lost(); if (!strcmp(c, "unseen_sigwait")) { int g = 0; atomic_store(&woken_, 2); CHECK(!sigwait(set_, &g)); say("routed: waits returned=%d\n", g == SIGCHLD); say_lost(); } else go(1);
        collect(0); collect(1); say("routed: waits case=%s left=none\n", (char *)c); leave(0);
    }
    if (!strcmp(c, "lost_sigwait")) {  // the call that it is owed comes first, and then a later end meets it in sigwait
        int g = 0; atomic_store(&woken_, 2); CHECK(!sigwait(set_, &g)); say("routed: waits returned=%d\n", g == SIGCHLD); say_lost();
        collect(0); collect(1); say("routed: waits case=%s left=none\n", (char *)c); leave(0);
    }
    blocks_late(); go(1); collect(0); collect(1); say("routed: waits case=%s left=none\n", (char *)c); leave(0); return c;
}
static void *call_loses(void *c) {
    UNTIL(atomic_load(&PAGE->slot[3].port)); kernel_sleep(PAGE->slot[3].port); if (!routed) atomic_store(&PAGE->held, 1);
    CHECK(close(MARK) == -1 && errno == EBADF); UNTIL(ended(kid[0]));
    if (!strcmp(c, "lost_exit")) _exit(0);
    if (!routed) UNTIL(atomic_load(&on_it));
    CHECK(!pthread_kill(loser_, SIGUSR2));
    if (!strcmp(c, "lost_ended")) { CHECK(!pthread_join(loser_, NULL)); atomic_store(&PAGE->asleep, 1); }
    if (!strcmp(c, "unseen_sigwait")) { UNTIL(atomic_load(&woken_) == 2); kernel_sleep(PAGE->slot[3].port); go(1); }
    if (!strcmp(c, "lost_sigwait")) { UNTIL(atomic_load(&woken_) == 2 && atomic_load(&on_it)); kernel_sleep(PAGE->slot[3].port); go(1); }
    for (;;) pause();
}
// The thread loses its signal in its own call.
static atomic_int open_;
static void *loses_own(void *c) {
    mask_child(SIG_UNBLOCK); UNTIL(atomic_load(&open_)); if (!routed) { atomic_store(&PAGE->held, 1); UNTIL(atomic_load(&on_it)); }
    CHECK(close(MARK) == -1 && errno == EBADF); UNTIL(ended(kid[0]));
    if (!strcmp(c, "lost_beside_wait")) { traced(3); UNTIL(atomic_load(&calls)); say_lost(); mask_child(SIG_BLOCK); return c; }
    if (strcmp(c, "lost_all_parked")) { blocks_late(); return c; }
    mask_child(SIG_BLOCK); waiter(&PAGE->slot[1]); mask_child(SIG_UNBLOCK); traced(3); say_lost(); shown(&PAGE->slot[1]); go(2); return c;
}
static void *collects_pending(void *p) {
    CHECK(!pthread_kill(pthread_self(), SIGCHLD)); end(0); collect(0); say("routed: waits pending=%d\n", pending()); mask_child(SIG_UNBLOCK); traced(3); say_lost(); return p;
}
// What can come between a loss and its call. The first thread below loses its signal while it sleeps; the second one makes the
// calls that a check point holds. Natively the call comes at the loss, and the second thread waits for it.
static char **args; static const char *case_;
static atomic_int by_other, at_wake;
static void on_other(int s, siginfo_t *i, void *c) { atomic_fetch_add(&by_other, 1); on_child(s, i, c); }
static void opens(void) {
    block(SIG_BLOCK, SIGUSR2); mask_child(SIG_UNBLOCK);
}
static void sleeps(int n) {
    sigset_t open; CHECK(!pthread_sigmask(SIG_BLOCK, NULL, &open)); sigdelset(&open, SIGUSR2);
    while (atomic_load(&woken_) < n) sigsuspend(&open);
}
static void ends_case(void) { say("routed: waits case=%s left=%s\n", case_, waitpid(-1, NULL, WNOHANG) == -1 && errno == ECHILD ? "none" : "some"); leave(0); }
static void rests(void) { for (;;) semaphore_wait(rest); }  // a debugger can end one wait
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
static void takes_direct(void) { int g = 0; CHECK(!syscall(SYS___sigwait, set_, &g) && g == SIGCHLD); }
#pragma clang diagnostic pop
static void takes_it(int n) { int g = 0, r; sigset_t m; sigemptyset(&m); sigaddset(&m, n); r = sigwait(&m, &g); say("routed: waits sigwait=%d signal=%d\n", r, g); }
// Umbra looks at the set and sees no SIGCHLD in it. Then, before the kernel has the set, one with SIGCHLD is there. "unreadable": at the
// look the page cannot be read. Natively nothing changes: the call begins with the set as it was.
static void takes_shown(void) {
    int g = 0, r;
    if (!strcmp(case_, "lost_taken_set")) { sigemptyset(set_); sigaddset(set_, SIGUSR1); } else CHECK(!mprotect(set_, 16384, PROT_NONE));
    r = sigwait(set_, &g); say("routed: waits sigwait=%d signal=%d\n", r, g);
}
// "inside": a handler returns to the library's own system call, with the registers of a thread that it interrupted right before that call.
// The place of that call is looked up at the start: an armed check point hides the instruction.
static int inside_; static const uint32_t *svc_;
__attribute__((constructor)) static void finds_svc(void) { svc_ = dlsym(RTLD_DEFAULT, "__sigwait"); while (svc_ && *svc_ != 0xd4001001) svc_++; }
static void on_inside(int s, siginfo_t *i, void *c) {
    (void)s; (void)i; if (!svc_) _exit(93);
    __typeof__(((ucontext_t *)c)->uc_mcontext->__ss) *r = &((ucontext_t *)c)->uc_mcontext->__ss;
    r->__x[16] = SYS___sigwait; r->__x[0] = (uint64_t)set_; r->__x[1] = (uint64_t)&inside_; r->__pc = (uint64_t)svc_;
}
static void takes_inside(void) {
    struct sigaction a = {.sa_sigaction = on_inside, .sa_flags = SA_SIGINFO}; CHECK(!sigaction(SIGUSR1, &a, NULL));
    int r = pthread_kill(pthread_self(), SIGUSR1); say("routed: waits sigwait=%d signal=%d\n", r, inside_);
}
// "kept", "early": a real signal interrupts a sigwait for SIGUSR1 right before its system call. The handler keeps the pointer in register 0,
// which is the argument. "early": it writes a set with SIGUSR2 there, and the call begins with that one. "kept": the call ends, then that set
// is written through the kept pointer, and a call with another set for SIGUSR1 comes. "asleep": a thread
// makes a traced call while another one sleeps in sigwait, and then reads that one's registers. The native run cannot be interrupted at that place on demand: it uses the argument itself.
static sigset_t *seen_; static int place_;
static void only(sigset_t *m, int n) { sigemptyset(m); sigaddset(m, n); }
static void on_sees(int s, siginfo_t *i, void *c) {
    (void)s; (void)i; __typeof__(((ucontext_t *)c)->uc_mcontext->__ss) *r = &((ucontext_t *)c)->uc_mcontext->__ss;
    seen_ = (sigset_t *)r->__x[0]; place_ = r->__pc == (uint64_t)svc_; if (!strcmp(case_, "lost_taken_early")) only(seen_, SIGUSR2);
}
static void takes_seen(void) {
    int early = !strcmp(case_, "lost_taken_early"), g = 0, r; sigset_t b; struct sigaction a = {.sa_sigaction = on_sees, .sa_flags = SA_SIGINFO | SA_RESTART};
    CHECK(!sigaction(SIGALRM, &a, NULL)); block(SIG_BLOCK, SIGUSR2); only(set_, SIGUSR1);
    if (early) CHECK(!pthread_kill(pthread_self(), SIGUSR2));
    if (!routed) { seen_ = set_; place_ = 1; if (early) only(seen_, SIGUSR2); }
    r = sigwait(set_, &g); say("routed: waits sigwait=%d signal=%d place=%d\n", r, g, place_); CHECK(seen_);
    if (!early) only(seen_, SIGUSR2);
    say("routed: waits set changed=%d\n", sigismember(set_, SIGUSR2)); if (early) return;
    CHECK(!pthread_kill(pthread_self(), SIGUSR1)); CHECK(!pthread_kill(pthread_self(), SIGUSR2)); only(&b, SIGUSR1); g = 0;
    r = sigwait(&b, &g); say("routed: waits sigwait=%d signal=%d\n", r, g);
}
// "waits_seen": the signal comes while the thread is held at the check point, and its handler lets the thread that is owed the call go on.
static atomic_int freed_; static semaphore_t frees_;
static void on_held(int s, siginfo_t *i, void *c) { on_sees(s, i, c); atomic_store(&freed_, 1); semaphore_signal(frees_); }
static void takes_held(void) {
    int g = 0, r; struct sigaction a = {.sa_sigaction = on_held, .sa_flags = SA_SIGINFO | SA_RESTART}; CHECK(!sigaction(SIGALRM, &a, NULL)); only(set_, SIGCHLD);
    if (!routed) { seen_ = set_; place_ = 1; atomic_store(&freed_, 1); semaphore_signal(frees_); }
    r = sigwait(set_, &g); say("routed: waits sigwait=%d signal=%d own=%d place=%d\n", r, g, seen_ == set_, place_);
}
// "later": a sigwait returns, and the same call instruction then makes a sigsuspend. A signal interrupts that one, and its handler looks
// at the place: it is in sigsuspend.
static const uint32_t *stub_svc(const char *name) { const uint32_t *p = dlsym(RTLD_DEFAULT, name); CHECK(p); while (*p != 0xd4001001) p++; return p; }
static const uint32_t *suspends_; static int later_;
static void on_later(int s, siginfo_t *i, void *c) { (void)s; (void)i; later_ = ((ucontext_t *)c)->uc_mcontext->__ss.__pc == (uint64_t)(suspends_ + 1); }
__attribute__((noinline)) static void takes_later(void) {
    struct sigaction a = {.sa_sigaction = on_later, .sa_flags = SA_SIGINFO}; CHECK(!sigaction(SIGALRM, &a, NULL)); suspends_ = stub_svc("__sigsuspend");
    block(SIG_BLOCK, SIGALRM); sigset_t open; CHECK(!pthread_sigmask(SIG_BLOCK, NULL, &open)); sigdelset(&open, SIGALRM); only(set_, SIGUSR1);
    CHECK(!pthread_kill(pthread_self(), SIGUSR1)); CHECK(!pthread_kill(pthread_self(), SIGALRM));
    typedef int (*call)(uint64_t, void *); volatile call f[2] = {(call)dlsym(RTLD_DEFAULT, "__sigwait"), (call)dlsym(RTLD_DEFAULT, "__sigsuspend")};
    volatile uint64_t first_[2] = {(uint64_t)set_, open}; volatile int r[2]; int g = 0;
#pragma clang loop unroll(disable)
    for (int i = 0; i < 2; i++) r[i] = f[i](first_[i], &g);
    say("routed: waits sigwait=%d signal=%d sigsuspend=%d errno=%d place=%d\n", r[0], g, r[1], errno, later_);
}
// "cancel": the thread has an open cancel request when it calls sigwait. "leaves": the library runs a cleanup
// handler on the way out, whose last act is a close. So that thread stops there with the frames of the sigwait call still above it.
static void *cancelled_[2]; static atomic_int cleaned_;
static void on_cleanup(void *p) { (void)p; atomic_fetch_add(&cleaned_, 1); }
__attribute__((naked)) static void closes_last(__attribute__((unused)) void *p) { __asm__("mov w0, #198\n b _close"); }
static void does_nothing(void *p) { (void)p; }
static void *asks(void *p) {
    int (*f)(void *, int *) = (int (*)(void *, int *))cancelled_[0]; int g = 0; static _Thread_local int r;
    if (p == (void *)set_ && sigismember(set_, SIGUSR1)) { block(SIG_BLOCK, SIGUSR1); CHECK(!pthread_kill(pthread_self(), SIGUSR1)); }
    CHECK(!pthread_cancel(pthread_self())); pthread_cleanup_push(on_cleanup, NULL); pthread_cleanup_push(strstr(case_, "leaves") ? closes_last : does_nothing, NULL);
    errno = 0; r = f(p, &g); pthread_cleanup_pop(0); pthread_cleanup_pop(0);
    say("routed: waits sigwait=%d errno=%d signal=%d\n", r, errno, g); return NULL;
}
static void cancel_one(const char *what, void *set) {
    pthread_t t; void *v; CHECK(!pthread_create(&t, NULL, asks, set)); CHECK(!pthread_join(t, &v));
    say("routed: waits %s ended=%s cleanup=%d\n", what, v == PTHREAD_CANCELED ? "cancelled" : "returned", atomic_exchange(&cleaned_, 0));
}
static void takes_cancelled(void) {
    cancelled_[0] = dlsym(RTLD_DEFAULT, "__sigwait"); cancelled_[1] = dlsym(RTLD_DEFAULT, "____sigwait_nocancel");
    if (!cancelled_[1]) cancelled_[1] = dlsym(RTLD_DEFAULT, "__sigwait_nocancel");
    CHECK(cancelled_[0] && cancelled_[1]);
    if (strcmp(case_, "lost_taken_cancel_sets")) { if (strstr(case_, "leaves")) only(set_, SIGUSR1); cancel_one("set", set_); return; }
    void *none = mmap(NULL, 16384, PROT_NONE, MAP_ANON | MAP_PRIVATE, -1, 0); static sigset_t empty; CHECK(none != MAP_FAILED); only(set_, SIGUSR1);
    for (int i = 0; i < 2; i++) { cancel_one("null", NULL); cancel_one("unreadable", none); cancel_one("empty", &empty); cancel_one("set", set_); cancelled_[0] = cancelled_[1]; }
}
// "ends": the thread that is held at the check point takes its other signal when the owed call has begun, and it ends with no stop in
// between. Then another thread calls sigwait.
static void *takes_and_ends(void *p) {
    int g = 0, r; block(SIG_BLOCK, SIGUSR1); CHECK(!pthread_kill(pthread_self(), SIGUSR1)); sigaddset(set_, SIGUSR1); atomic_store(&PAGE->asleep, 1);
    r = sigwait(set_, &g); say("routed: waits sigwait=%d signal=%d\n", r, g); return p;
}
static void looks(void) {
    UNTIL(atomic_load(&PAGE->slot[2].port)); arm_thread_state64_t r; uint64_t pc;
    for (;;) {  // until it is inside the call
        mach_msg_type_number_t n = ARM_THREAD_STATE64_COUNT; CHECK(!thread_get_state(PAGE->slot[2].port, ARM_THREAD_STATE64, (thread_state_t)&r, &n));
        pc = arm_thread_state64_get_pc(r); if (r.__x[16] == SYS___sigwait && r.__x[0] > 4095 && (pc == (uint64_t)(svc_ + 1) || (pc > 4095 && ((uint32_t *)pc)[-1] == 0xd4001001))) break;
        usleep(100);
    }
    kernel_sleep(PAGE->slot[2].port); traced(1); CHECK(!thread_get_state(PAGE->slot[2].port, ARM_THREAD_STATE64, (thread_state_t)&r, &(mach_msg_type_number_t){ARM_THREAD_STATE64_COUNT})); pc = arm_thread_state64_get_pc(r); say("routed: waits register own=%d place=%d\n", r.__x[0] == (uint64_t)set_, pc == (uint64_t)(svc_ + 1));
    CHECK(!pthread_kill(pthread_from_mach_thread_np(PAGE->slot[2].port), SIGUSR1));
}
// Here sigwait has the signal natively too: the child ends after its thread blocked the signal, and no handler runs.
static int settles(void) { return !strcmp(case_, "lost_taken_own") || !strcmp(case_, "lost_taken_blocked") || !strcmp(case_, "lost_taken_inside"); }
static void *loses_first(void *p) {
    opens(); atomic_store(&PAGE->slot[3].port, (int)pthread_mach_thread_np(pthread_self()));
    if (!strcmp(case_, "two_signals_usr1")) {  // its call comes before it goes on
        sigset_t open; CHECK(!pthread_sigmask(SIG_BLOCK, NULL, &open)); sigsuspend(&open); atomic_store(&at_wake, 1 + atomic_load(&on_it)); rests();
    }
    if (!strcmp(case_, "lost_taken_waits")) {  // it does not block the signal when the other thread comes to sigwait
        sigset_t open; CHECK(!pthread_sigmask(SIG_BLOCK, NULL, &open)); while (!atomic_load(&on_it)) sigsuspend(&open);
        mask_child(SIG_BLOCK); UNTIL(atomic_load(&PAGE->slot[2].port)); kernel_sleep(PAGE->slot[2].port); go(1); rests();
    }
    if (!strcmp(case_, "lost_taken_ends")) {
        sigset_t open; CHECK(!pthread_sigmask(SIG_BLOCK, NULL, &open)); while (!atomic_load(&on_it)) sigsuspend(&open);
        mask_child(SIG_BLOCK); rests();
    }
    if (!strcmp(case_, "lost_taken_waits_seen")) {  // it blocks the signal and sleeps until the other thread's handler has run
        sleeps(1); if (!routed) UNTIL(atomic_load(&on_it)); mask_child(SIG_BLOCK); CHECK(!semaphore_create(mach_task_self(), &frees_, SYNC_POLICY_FIFO, 0)); atomic_store(&open_, 1);
        while (!atomic_load(&freed_)) semaphore_wait(frees_);
        mask_child(SIG_UNBLOCK); UNTIL(atomic_load(&on_it)); mask_child(SIG_BLOCK); kernel_sleep(PAGE->slot[2].port); go(1); rests();
    }
    if (!strncmp(case_, "lost_inside_wait", 16)) {  // it runs on without its call, and its own wait is the next stop. The signal is sent again there, so the handler begins at the entry of that call
        sigset_t open; CHECK(!pthread_sigmask(SIG_BLOCK, NULL, &open)); sigsuspend(&open); UNTIL(ended(kid[0])); collect(0); say_lost(); show_calls(); ends_case();
    }
    sleeps(1);
    // From here on the call can be sent. This thread blocks it.
    if (!strncmp(case_, "lost_twice", 10)) sleeps(99);
    if (!routed && !settles()) UNTIL(atomic_load(&on_it));
    mask_child(SIG_BLOCK); if (!routed && settles()) { atomic_store(&PAGE->held, 1); UNTIL(ended(kid[0])); } atomic_store(&open_, 1);
    if (!strcmp(case_, "lost_exec_blocked")) rests();
    if (strcmp(case_, "lost_two")) atomic_store(&PAGE->asleep, 1);
    if (routed) UNTIL(atomic_load(&PAGE->looked));
    if (!strcmp(case_, "lost_exit_blocked")) { atomic_store(&open_, 2); rests(); }
    if (!strncmp(case_, "lost_taken_", 11)) {  // sigwait takes the signal that was sent again, and the program goes on
        int early = !!strstr(case_, "collected"); if (early) collect(0);
        if (strstr(case_, "_more")) end(1);
        if (!strncmp(case_, "lost_taken_own", 14)) takes_it(SIGCHLD); else { atomic_store(&open_, 2); if (!strcmp(case_, "lost_taken_asleep")) looks(); UNTIL(atomic_load(&open_) == 3); }
        traced(3); mask_child(SIG_UNBLOCK); traced(3); say_lost(); if (!early) collect(0); ends_case();
    }
    if (!strcmp(case_, "lost_sent_sigwait")) { takes_direct(); leave(0); }  // the library's own call would stop
    if (!strcmp(case_, "lost_two")) UNTIL(atomic_load(&elsewhere)); else collect(0);
    mask_child(SIG_UNBLOCK); traced(3); say_lost();
    if (!strcmp(case_, "lost_two")) { collect(0); go(1); collect(1); }
    if (!strcmp(case_, "lost_again_reads") || !strcmp(case_, "lost_again_closes")) { go(1); collect(1); }
    ends_case(); return p;
}
// A child ends while the second thread's close is in the kernel. The first thread takes the signal, and its handler comes beside the
// close. In `open_call_parked` that thread waits for a child: routed the call comes after the close. In `open_call_calls` the handler
// makes a call, which waits. Routed the close ends in both once the platform has said so. In `open_call_two` child 2 ends during that
// handler, which goes on only when a third thread's handler has run too. The close ends after both.
static atomic_int made_;
static void on_calls(int s, siginfo_t *i, void *c) { int e = errno; on_lost(s, i, c); traced(1); atomic_store(&made_, 1); errno = e; }
// "returns", "again": the handler calls sigwait while the close is open. In "returns" its signal is pending. In "again" the call sleeps,
// and the signal comes after the close. A traced thread can wake from that with success and no signal, so it asks once more.
static void on_waits(int s, siginfo_t *i, void *c) {
    int e = errno, g = 0, r, again = !strcmp(case_, "open_call_again"); on_lost(s, i, c); sigset_t m; only(&m, SIGUSR1);
    if (pthread_sigmask(SIG_BLOCK, &m, NULL) || (!again && pthread_kill(pthread_self(), SIGUSR1))) _exit(91);
    if (again) atomic_store(&PAGE->looked, 1);
    r = sigwait(&m, &g); if (again && !r && !g) r = sigwait(&m, &g);
    atomic_store(&PAGE->looked, 1); say("routed: waits inside=%d signal=%d\n", r, g); atomic_store(&made_, 1); errno = e;
}
static void on_two(int s, siginfo_t *i, void *c) {
    int e = errno; on_lost(s, i, c);
    if (pthread_equal(pthread_self(), loser_)) { atomic_store(&PAGE->held, 2); UNTIL(atomic_load(&elsewhere)); atomic_store(&PAGE->slot[0].done, 1); }
    errno = e;
}
static void *takes_second(void *p) { opens(); atomic_store(&PAGE->slot[1].port, (int)pthread_mach_thread_np(pthread_self())); sleeps(99); return p; }
static void *takes_first(void *p) {
    opens(); atomic_store(&PAGE->slot[3].port, (int)pthread_mach_thread_np(pthread_self())); sleeps(1);
    mask_child(SIG_BLOCK); collect(0); say_lost(); go(1); collect(1); if (made > 2) { go(2); collect(2); } ends_case(); return p;
}
static void *closes(void *p) {
    int parked = !strcmp(case_, "open_call_parked"); UNTIL(atomic_load(&PAGE->idle) == made);
    atomic_store(&PAGE->slot[2].port, (int)pthread_mach_thread_np(pthread_self())); atomic_store(&PAGE->asleep, 1);
    int r = close(line_[0]), e = r ? errno : 0, again = !strcmp(case_, "open_call_again"), waits = again || !strcmp(case_, "open_call_returns");
    if (again) CHECK(!pthread_kill(loser_, SIGUSR1));
    if (waits) UNTIL(atomic_load(&made_));
    say("routed: waits close=%d errno=%d\n", r, e);
    if (!parked) { say("routed: waits calls at its return=%d\n", atomic_load(&calls)); if (!strcmp(case_, "open_call_calls")) UNTIL(atomic_load(&made_)); wakes(); rests(); }
    UNTIL(atomic_load(&on_it)); go(1); answer(loser_, 0); collect(0); say_lost(); ends_case(); return p;
}
// `open_flag_*`: beside the open close a waiting thread takes SIGUSR1. Then the first thread's SIGCHLD call replaces that handler by one
// with the other SA_RESTART flag. Natively the flag of the handler that interrupted the wait decides. "ends": that one has no
// SA_RESTART. "woken": the signal comes before the SIGCHLD call, otherwise during it.
static pthread_t waits_; static atomic_int by_old, by_new;
static void on_old(int s) { (void)s; atomic_fetch_add(&by_old, 1); if (!routed) atomic_store(&PAGE->looked, 1); }
static void on_new(int s) { (void)s; atomic_fetch_add(&by_new, 1); }
static void on_replaces(int s, siginfo_t *i, void *c) {
    int e = errno; on_lost(s, i, c); if (atomic_load(&PAGE->answered)) { errno = e; return; }
    if (!strstr(case_, "_woken") && pthread_kill(waits_, SIGUSR1)) _exit(91);
    UNTIL(atomic_load(&PAGE->looked)); act(SIGUSR1, on_new, strstr(case_, "_ends") ? SA_RESTART : 0); atomic_store(&PAGE->answered, 1); errno = e;
}
static void *closes_beside(void *p) {
    UNTIL(atomic_load(&PAGE->idle) == made); atomic_store(&PAGE->slot[2].port, (int)pthread_mach_thread_np(pthread_self())); atomic_store(&PAGE->asleep, 1);
    int r = close(line_[0]), e = r ? errno : 0; say("routed: waits close=%d errno=%d\n", r, e); UNTIL(atomic_load(&by_old) + atomic_load(&by_new));
    int ends = !!strstr(case_, "_ends"); if (!ends) go(1); answer(waits_, 0); say("routed: waits handler before=%d after=%d\n", atomic_load(&by_old), atomic_load(&by_new));
    say("routed: waits first call on its thread=%s code=%d status=%d\n", who(first_call[0].pid), first_call[0].code, first_call[0].status);
    collect(0); if (ends) { go(1); collect(1); } go(2); collect(2); ends_case(); return p;
}
static void *loses_too(void *p) { opens(); atomic_store(&PAGE->slot[2].port, (int)pthread_mach_thread_np(pthread_self())); sleeps(99); return p; }
static void at_mark(int hold, int calls_) {  // natively `hold` ends a child, or 0: the program sends the signal
    if (!routed) { if (hold) atomic_store(&PAGE->held, hold); else CHECK(!kill(getpid(), SIGCHLD)); UNTIL(atomic_load(&calls) >= calls_); }
    CHECK(close(MARK) == -1 && errno == EBADF);
}
static void wakes(void) { CHECK(!pthread_kill(loser_, SIGUSR2)); }
static void *makes_calls(void *p) {
    UNTIL(atomic_load(&PAGE->slot[3].port)); int port = PAGE->slot[3].port; kernel_sleep(port);
    if (!strcmp(case_, "two_signals_usr1")) {  // the child ends while this thread's own signal is on its way to it
        CHECK(!pthread_kill(pthread_self(), SIGUSR1)); int own = atomic_load(&ordinary); if (!routed) atomic_store(&PAGE->held, 1); UNTIL(atomic_load(&at_wake));
        say("routed: waits calls before each thread went on: ordinary=%d child=%d\n", own, atomic_load(&at_wake) - 1); say_lost(); collect(0); go(1); collect(1); ends_case();
    }
    if (!strcmp(case_, "lost_replaced")) { CHECK(!pthread_kill(loser_, SIGCHLD)); UNTIL(atomic_load(&on_it)); kernel_sleep(port); }
    if (!strcmp(case_, "lost_own_sent")) { go(0); UNTIL(atomic_load(&on_it)); kernel_sleep(port); at_mark(0, 2); }
    else if (!strncmp(case_, "lost_inside_wait", 16)) { at_mark(1, 1); rests(); }
    else if (settles() && !routed) ;
    else if (strcmp(case_, "exec_loses")) { at_mark(1, 1); UNTIL(ended(kid[0])); }
    else if (!routed) { atomic_store(&PAGE->held, 1); UNTIL(atomic_load(&calls)); }
    if (!strcmp(case_, "lost_exec") || !strcmp(case_, "exec_loses")) {  // child 2 tells the next program how many calls there were
        if (!routed) UNTIL(atomic_load(&PAGE->called));  // the handler counts there last, and the exec ends its thread
        char a[3][16]; snprintf(a[0], 16, "%d", gates[1][1]); snprintf(a[1], 16, "%d", kid[0]); snprintf(a[2], 16, "%d", kid[1]);
        execl(args[0], args[0], mode, case_, args[3], "after", a[0], a[1], a[2], NULL); CHECK(0);
    }
    if (!strcmp(case_, "lost_exec_fails")) {
        CHECK(execl("/umbra-no-such-program", "none", NULL) == -1); int e = errno; say("routed: waits exec errno=%d\n", e); say_lost(); collect(0); go(1); collect(1); ends_case();
    }
    if (!strcmp(case_, "lost_then_replaced")) {  // the first call is for the handler before, the second one for the one after
        install(on_other, 0); UNTIL(atomic_load(&calls)); traced(3); say("routed: waits calls=%d of the new handler=%d\n", atomic_load(&calls), atomic_load(&by_other));
        collect(0); go(1); UNTIL(atomic_load(&calls) > 1); say("routed: waits of the new handler=%d\n", atomic_load(&by_other)); show_calls(); collect(1); ends_case();
    }
    if (!strcmp(case_, "lost_removed")) { signal(SIGCHLD, SIG_DFL); atomic_store(&PAGE->asleep, 1); traced(3); collect(0); go(1); collect(1); leave(0); }
    if (!strcmp(case_, "lost_replaced")) { install(on_other, 0); atomic_store(&PAGE->asleep, 1); UNTIL(atomic_load(&calls) > 1); traced(3); leave(0); }
    if (!strcmp(case_, "lost_again_runs")) { atomic_store(&PAGE->asleep, 1); traced(1); UNTIL(atomic_load(&on_it)); }  // after this one call no thread makes a call of its own
    if (!strcmp(case_, "lost_again_reads")) {  // the same, but this thread is in a call that ends only after the handler call
        char b; UNTIL(atomic_load(&PAGE->idle)); atomic_store(&PAGE->asleep, 1); traced(1); ssize_t n = read(told_[0], &b, 1); say("routed: waits read=%zd errno=%d calls=%d\n", n, n < 0 ? errno : 0, atomic_load(&calls));
    }
    if (!strcmp(case_, "lost_again_closes")) {
        UNTIL(atomic_load(&PAGE->idle)); atomic_store(&PAGE->asleep, 1); traced(1); int r = close(line_[0]); say("routed: waits close=%d errno=%d calls=%d\n", r, r ? errno : 0, atomic_load(&calls));
    }
    if (!strcmp(case_, "lost_again_alone")) { UNTIL(atomic_load(&on_it)); atomic_store(&PAGE->asleep, 1); }  // only the first thread runs when the signal is lost again
    if (!strcmp(case_, "lost_again")) { atomic_store(&PAGE->asleep, 1); traced(3); UNTIL(atomic_load(&on_it)); }  // the signal that is sent again is lost too: this call is the next stop
    if (!strcmp(case_, "lost_taken_waits_seen")) { wakes(); UNTIL(atomic_load(&open_)); kernel_sleep(port); }
    if (!strncmp(case_, "lost_taken_waits", 16)) {
        if (!routed) UNTIL(atomic_load(&on_it));
        atomic_store(&PAGE->slot[2].port, (int)pthread_mach_thread_np(pthread_self())); atomic_store(&PAGE->asleep, 1);
        if (strstr(case_, "seen")) takes_held(); else takes_it(SIGCHLD); say_lost(); show_calls(); collect(0); collect(1); ends_case();
    }
    if (!strcmp(case_, "lost_taken_ends")) {
        pthread_t u; mach_port_t port_; thread_basic_info_data_t i; mach_msg_type_number_t n = THREAD_BASIC_INFO_COUNT; block(SIG_BLOCK, SIGUSR2); CHECK(!pthread_kill(pthread_self(), SIGUSR2));
        CHECK(!pthread_create(&u, NULL, takes_and_ends, NULL)); port_ = pthread_mach_thread_np(u); CHECK(!pthread_join(u, NULL)); UNTIL(thread_info(port_, THREAD_BASIC_INFO, (thread_info_t)&i, &n));
        takes_it(SIGUSR2); say_lost(); collect(0); ends_case();
    }
    if (strcmp(case_, "lost_own_sent")) wakes();
    if (!strncmp(case_, "lost_taken_", 11) && strncmp(case_, "lost_taken_own", 14)) {
        UNTIL(atomic_load(&open_) == 2); int set = !strcmp(case_, "lost_taken_set"), seen = strstr(case_, "kept") || strstr(case_, "early"), look = !!strstr(case_, "asleep"), n = set || seen || look || strstr(case_, "usr1") || strstr(case_, "later") ? SIGUSR1 : SIGCHLD;
        if (n == SIGUSR1) { block(SIG_BLOCK, n); if (!look && !strstr(case_, "later")) CHECK(!pthread_kill(pthread_self(), n)); }  // only the set without SIGCHLD takes this one
        if (set || strstr(case_, "unreadable")) takes_shown(); else if (strstr(case_, "later")) takes_later(); else if (strstr(case_, "cancel")) takes_cancelled(); else if (strstr(case_, "inside")) takes_inside(); else if (seen) takes_seen();
        else if (look) { int g = 0, r; only(set_, n); atomic_store(&PAGE->slot[2].port, (int)pthread_mach_thread_np(pthread_self())); r = sigwait(set_, &g); say("routed: waits sigwait=%d\n", r); (void)g; }
        else takes_it(n);
        atomic_store(&open_, 3);
    }
    if (!strcmp(case_, "lost_exec_blocked")) { UNTIL(atomic_load(&open_)); execl("/usr/bin/true", "true", NULL); CHECK(0); }
    if (!strcmp(case_, "lost_exit_blocked")) { UNTIL(atomic_load(&open_) == 2); _exit(0); }
    if (!strcmp(case_, "lost_two")) { UNTIL(atomic_load(&open_)); at_mark(0, 2); atomic_store(&PAGE->asleep, 1); }
    if (!strncmp(case_, "lost_twice", 10)) { UNTIL(atomic_load(&woken_)); kernel_sleep(port); at_mark(2, 2); UNTIL(ended(kid[1])); }
    if (!strncmp(case_, "lost_twice", 10) || !strcmp(case_, "lost_own_sent")) {
        int behind = !strcmp(case_, "lost_twice_behind"); if (behind) UNTIL(atomic_load(&PAGE->idle));
        if (behind) { int r = close(line_[0]); say("routed: waits close=%d errno=%d\n", r, r ? errno : 0); }  // both calls wait behind this one
        atomic_store(&PAGE->asleep, 1);
        settled(2); say_lost(); show_calls(); collect(0); go(1); collect(1); if (behind) { go(2); collect(2); } ends_case();
    }
    rests(); return p;
}
// The call interrupts a close. It lets child 2 end and collects both, while child 3 runs. SIGCHLD is blocked and pending meanwhile.
static void on_keeps(int s, siginfo_t *i, void *c) {
    int e = errno, n = atomic_load(&calls), st; on_child(s, i, c);
    if (!n) { atomic_store(&PAGE->held, 2); UNTIL(ended(kid[1])); for (int k = 0; k < 2; k++) if (wait_call(kid[k], &st, 0, NULL) != kid[k]) _exit(91); }
    errno = e;
}
int main(int argc, char **argv) {
    if (argc < 3) return 2;
    mode = argv[1]; routed = !strcmp(mode, "routed"); const char *c = argv[2];
#define IS(x) (!strcmp(c, x))
    CHECK(mmap(PAGE, 16384, PROT_READ | PROT_WRITE, MAP_ANON | MAP_SHARED | MAP_FIXED, -1, 0) == (void *)PAGE);
    CHECK(!semaphore_create(mach_task_self(), &rest, SYNC_POLICY_FIFO, 0));
    CHECK((wait_call = (pid_t (*)(pid_t, int *, int, struct rusage *))dlsym(RTLD_DEFAULT, strstr(c, "nocancel") ? "__wait4_nocancel" : "__wait4")));
    pthread_t t[3], z; args = argv; case_ = c; no_restart_ = !!strstr(c, "inside_wait_ends");

    if (argc > 7) {  // after `lost_exec` and `exec_loses`
        kid[0] = atoi(argv[6]); kid[1] = atoi(argv[7]); made = 2; CHECK(write(atoi(argv[5]), "g", 1) == 1); collect(0); collect(1); ends_case();
    }
    int caught = !strncmp(c, "two_owners", 10);  // the measured form of #603
    if (caught || IS("three_owners") || IS("signalled_children")) {
        int n = IS("three_owners") ? 3 : 2, back = IS("two_owners_reverse");
        for (int i = 0; i < n; i++) start(11 + i, IS("signalled_children") ? (i ? SIGPIPE : SIGTERM) : 0, 0);
        if (caught) install(on_child, 0);
        for (int i = 0; i < n; i++) t[i] = park(i, kid[i]);
        for (int k = 0; k < n; k++) { int i = back ? n - 1 - k : k; go(i); answer(t[i], i); if (caught) UNTIL(atomic_load(&calls) > k); }
        if (caught) show_calls();
    } else if (IS("all_owners")) {  // no thread of this process runs; another process sees both saves
        start(11, 0, 0); start(12, 0, 0);
        pid_t releaser = fork(); CHECK(releaser >= 0);
        if (!releaser) {
            for (int i = 0; i < 2; i++) CHILD_UNTIL(atomic_load(routed ? &PAGE->slot[i].saved : &PAGE->slot[i].port));
            go(0); CHILD_UNTIL(atomic_load(&PAGE->slot[0].done)); go(1); _exit(0);
        }
        t[0] = park(0, kid[0]); PAGE->slot[1].want = kid[1]; waiter(&PAGE->slot[1]); answer(t[0], 0); shown(&PAGE->slot[1]);
        int st; CHECK(waitpid(releaser, &st, 0) == releaser && !st);
    } else if (IS("two_signals_held_usr1")) {  // SIGUSR2 for the waiter comes while this thread's own signal has no answer yet
        start(11, 0, 0); install(on_child, 0); act(SIGUSR1, on_ordinary, 0); act(SIGUSR2, on_wake, SA_RESTART);
        t[0] = park(0, kid[0]); block(SIG_BLOCK, SIGUSR2); CHECK(!pthread_kill(pthread_self(), SIGUSR1)); int own = atomic_load(&ordinary);
        if (!routed) CHECK(!kill(getpid(), SIGUSR2));
        UNTIL(atomic_load(&woken_)); say("routed: waits own=%d of the waiter=%d\n", own, atomic_load(&woken_)); go(0); answer(t[0], 0);
    } else if (IS("two_signals_held_child")) {  // the same behind this thread's own SIGCHLD
        start(11, 0, 0); install(on_child, 0); act(SIGUSR2, on_wake, SA_RESTART);
        t[0] = park(0, kid[0]); block(SIG_BLOCK, SIGUSR2); CHECK(!pthread_kill(pthread_self(), SIGCHLD)); int own = atomic_load(&calls);
        if (!routed) CHECK(!kill(getpid(), SIGUSR2));
        UNTIL(atomic_load(&woken_)); say("routed: waits own=%d of the waiter=%d\n", own, atomic_load(&woken_)); go(0); answer(t[0], 0);
    } else if (IS("mixed_changed")) {  // the waiter takes the signal unseen, and this thread installs another handler right after
        start(11, 0, 1); start(12, 0, 0); install(on_child, 0); t[0] = park(0, kid[1]); mask_child(SIG_BLOCK);
        CHECK(close(MARK) == -1 && errno == EBADF); install(on_other, 0); traced(3); UNTIL(atomic_load(&calls)); go(1); answer(t[0], 0); collect(0);
    } else if (!strncmp(c, "mixed_", 6)) {
        // Every thread waits, and one of them does not block SIGCHLD. The last child ends once all waits are
        // saved, and no other child ends before the call for it. This thread has the lowest thread ID.
        // In mixed_late the call for it can also come before its exit report is read, and then before this wait.
        int late = IS("mixed_late"), n = IS("mixed_three") ? 3 : 2, open = IS("mixed_last") ? n - 1 : n - 2;
        for (int i = 0; i <= n; i++) start(11 + i, 0, 0);
        install(on_child, 0); pid_t releaser = fork(); CHECK(releaser >= 0);
        if (!releaser) {
            for (int i = 0; i < n; i++) CHILD_UNTIL(atomic_load(routed ? &PAGE->slot[i].saved : &PAGE->slot[i].port));
            if (!late) go(n);
            CHILD_UNTIL(atomic_load(&PAGE->called) || atomic_load(&PAGE->idle)); atomic_store(&PAGE->before, atomic_load(&PAGE->called) > 0);
            for (int i = 0; i < n; i++) { go(i); CHILD_UNTIL(atomic_load(&PAGE->slot[i].done)); }
            _exit(0);
        }
        for (int i = 0; i < n - 1; i++) { mask_child(i == open ? SIG_UNBLOCK : SIG_BLOCK); t[i] = park(i, kid[i]); }
        mask_child(open == n - 1 ? SIG_UNBLOCK : SIG_BLOCK);
        if (late) { go(n); UNTIL(ended(kid[n])); if (routed) while (!atomic_load(&PAGE->report) && !atomic_load(&PAGE->called)) CHECK(close(REPORT) == -1 && errno == EBADF); }
        PAGE->slot[n - 1].want = kid[n - 1]; waiter(&PAGE->slot[n - 1]);
        for (int i = 0; i < n - 1; i++) answer(t[i], i);
        shown(&PAGE->slot[n - 1]); collect(n); int st; CHECK(waitpid(releaser, &st, 0) == releaser && !st);
        say("routed: waits a call before the other ends=%d\n", atomic_load(&PAGE->before));
    } else if (IS("any") || IS("nocancel")) {
        start(11, 0, 0); start(12, 0, 0);
        t[0] = park(0, IS("any") ? -1 : kid[1]); go(1); answer(t[0], 0); go(0); collect(0);
    } else if (IS("running_child") || IS("late_child")) {  // child 2 runs, or ends at the first wait's return
        start(11, 0, 0); start(12, 0, IS("late_child")); install(on_child, 0);
        t[0] = park(0, kid[0]); mask_child(SIG_BLOCK); go(0); if (!routed) { UNTIL(atomic_load(&PAGE->slot[0].done)); atomic_store(&PAGE->held, 1); }
        answer(t[0], 0); mask_child(SIG_UNBLOCK);
        if (IS("running_child")) go(1);
        UNTIL(atomic_load(&calls) >= 2); collect(1); show_calls();
    } else if (IS("near_other") || IS("near_left")) {  // the same, and the wait that stays open is for a third child
        // "left": the first call leaves its wait by a long jump, and that thread waits again.
        int left = IS("near_left"); start(11, 0, 0); start(12, 0, 1); start(13, 0, 0); install(left ? on_near_leave : on_near, 0);
        if (left) { PAGE->slot[0].want = PAGE->slot[1].want = kid[2]; CHECK(!pthread_create(&t[0], NULL, near_leaver, NULL)); asleep(&PAGE->slot[0]); } else t[0] = park(0, kid[2]);
        mask_child(SIG_BLOCK); go(0); UNTIL(atomic_load(&calls)); if (left) asleep(&PAGE->slot[1]);
        if (routed) UNTIL(atomic_load(&PAGE->looked)); mask_child(SIG_UNBLOCK);
        UNTIL(atomic_load(&calls) >= 2); go(2); answer(t[0], left); UNTIL(atomic_load(&calls) >= 3); collect(0); collect(1); settled(3); show_calls();
    } else if (IS("near_inner")) {  // a wait begins while another one is ready and its thread's SIGCHLD handler is open
        for (int i = 0; i < 3; i++) start(11 + i, 0, i == 1);
        struct sigaction a; memset(&a, 0, sizeof a); a.sa_handler = on_near_inner; a.sa_flags = SA_RESTART; sigaddset(&a.sa_mask, SIGCHLD);
        CHECK(!sigaction(SIGUSR1, &a, NULL)); install(on_near_open, 0);
        block(SIG_BLOCK, SIGUSR1); t[0] = park(0, kid[0]); block(SIG_UNBLOCK, SIGUSR1); t[1] = park(1, kid[2]); block(SIG_BLOCK, SIGUSR1);
        mask_child(SIG_BLOCK); go(0); answer(t[0], 0); mask_child(SIG_UNBLOCK); UNTIL(atomic_load(&calls) >= 2);
        go(2); answer(t[1], 1); UNTIL(atomic_load(&calls) >= 3); settled(3);
        say("routed: waits inner=%s status=%s ordinary=%d\n", who(PAGE->slot[2].got), ended_as(PAGE->slot[2].status), atomic_load(&ordinary)); show_calls();
    } else if (!strncmp(c, "near_two", 8)) {  // two threads wait, and the second one can take the signal of child 2
        // "shown": child 2 ends, and the second thread takes its signal, at the first thread's step to its handler. "usr1": SIGUSR1
        // comes to it before that, at that step or at the handler's return. "two": child 5 ends with child 2.
        int both_ = !!strstr(c, "_usr1"); for (int i = 0; i < (strstr(c, "_two_usr1") ? 5 : 4); i++) start(11 + i, 0, i == 1 || i == 4);
        signal(SIGUSR1, on_ordinary); install(both_ ? on_near_usr1 : on_near, 0);
        block(SIG_BLOCK, SIGUSR1); t[0] = park(0, kid[2]); block(SIG_UNBLOCK, SIGUSR1); second_ = t[1] = park(1, kid[3]); block(SIG_BLOCK, SIGUSR1);
        mask_child(SIG_BLOCK); go(0); UNTIL(atomic_load(&calls) >= 2); mask_child(SIG_UNBLOCK); traced(3);
        for (int i = 0; i < 2; i++) { go(2 + i); answer(t[i], i); UNTIL(atomic_load(&calls) >= 3 + i); }
        collect(0); collect(1); if (made > 4) collect(4); settled(4); if (both_) say("routed: waits ordinary=%d\n", atomic_load(&ordinary));
        // Child 2 ends as the first call begins, so that call can name either child.
        if (IS("near_two_shown") || IS("near_two_step_usr1")) say("routed: waits calls=%d\n", atomic_load(&calls)); else show_calls();
    } else if (IS("used_blocked")) {
        // The first thread waits for the only child, and both threads block SIGCHLD. The kernel keeps the signal on the first one
        // and drops it with the wait's answer, so no call follows.
        start(11, 0, 1); install(on_child, 0); mask_child(SIG_BLOCK); CHECK(!pthread_create(&z, NULL, calls_on, NULL));
        PAGE->slot[0].want = kid[0]; waiter(&PAGE->slot[0]); shown(&PAGE->slot[0]);
        if (routed) UNTIL(atomic_load(&PAGE->looked));  // the platform has looked at the running program since
        say("routed: waits pending=%d\n", pending()); mask_child(SIG_UNBLOCK); traced(3);
        atomic_store(&stop_, 1); CHECK(!pthread_join(z, NULL)); show_calls();
    } else if (IS("used_other_usr1")) {
        // Both threads can take SIGCHLD, and the kernel gives it to this one, the first. The other one waits. It blocks SIGUSR1, which
        // is sent to it right before its child ends.
        signal(SIGUSR1, on_ordinary); start(11, 0, 1); start(12, 0, 0); install(on_child, 0); block(SIG_BLOCK, SIGUSR1);
        PAGE->slot[0].want = kid[0]; CHECK(!pthread_create(&t[0], NULL, then_next, &PAGE->slot[0])); asleep(&PAGE->slot[0]);
        traced(3);  // the platform knows the CPU time of the waiting thread now
        atomic_store(&PAGE->idle, 1); CHECK(!pthread_kill(t[0], SIGUSR1)); if (!routed) atomic_store(&PAGE->held, 1);
        while (!atomic_load(&PAGE->held)) traced(1);  // the child ends at one of these stops
        PAGE->slot[1].want = kid[1]; waiter(&PAGE->slot[1]); answer(t[0], 0); shown(&PAGE->slot[1]); UNTIL(atomic_load(&calls) >= 2); traced(3); show_calls();
    } else if (IS("self_sent")) {  // the program sends itself SIGCHLD with no child, with a running one, and after the last one was collected
        install(on_child, 0); CHECK(!kill(getpid(), SIGCHLD)); UNTIL(atomic_load(&calls) == 1);
        start(11, 0, 0); CHECK(!kill(getpid(), SIGCHLD)); UNTIL(atomic_load(&calls) == 2);
        go(0); UNTIL(atomic_load(&calls) == 3); collect(0); CHECK(!kill(getpid(), SIGCHLD)); UNTIL(atomic_load(&calls) == 4); show_calls();
    } else if (!strncmp(c, "held_exec_", 10) && argc > 4) {  // the program that follows: child 1's signal is pending, and child 2 is its own
        install(on_child, 0); traced(3); say("routed: waits calls before=%d pending=%d\n", atomic_load(&calls), pending());
        mask_child(SIG_UNBLOCK); UNTIL(atomic_load(&calls)); int st = -1; kid[made++] = waitpid(-1, &st, 0); say("routed: waits collect status=%s\n", ended_as(st));
        start(12, 0, 0); go(1); UNTIL(atomic_load(&calls) >= 2); collect(1); show_calls();
    } else if (!strncmp(c, "held_sent_", 10) || !strncmp(c, "held_again_", 11) || !strncmp(c, "held_exec_", 10)) {
        // As held_blocked_usr1: the children end while the platform holds this program at SIGUSR1's stop, and SIGCHLD is blocked.
        // "sent": the kernel drops the signal when the last child is collected, and the program then sends SIGCHLD itself. That call has
        // the details of the last end if the children end after SIGUSR1's call, also natively: the collection does not take them. In the
        // "early" case the children end before SIGUSR1 is sent, in both runs. Its call takes the details, and the later one has none.
        // "again": SIGUSR2's call follows. Natively child 1 ends after both calls, or in the "late" case between them, and then the
        // second one takes the details. "exec": another program replaces this one while SIGCHLD is pending.
        int sent_ = c[5] == 's', late = !!strstr(c, "_late_"), early = !!strstr(c, "_early_"); for (int i = 0; i < (strstr(c, "_two_") ? 2 : 1); i++) start(11 + i, 0, !early);
        signal(SIGUSR1, on_ordinary); signal(SIGUSR2, on_ordinary); install(on_child, 0); mask_child(SIG_BLOCK);
        if (early) { go(0); UNTIL(ended(kid[0])); UNTIL(pending()); }
        CHECK(!raise(SIGUSR1)); if (c[5] != 'a' || late) end_all();
        if (c[5] == 'a') CHECK(!raise(SIGUSR2));
        end_all(); UNTIL(pending());
        if (c[5] == 'e') { execl(argv[0], argv[0], mode, c, argv[3], "after", NULL); CHECK(0); }
        if (sent_) { for (int i = 0; i < made; i++) collect(i); say("routed: waits pending=%d\n", pending()); CHECK(!kill(getpid(), SIGCHLD)); UNTIL(pending()); }
        mask_child(SIG_UNBLOCK); UNTIL(atomic_load(&calls)); if (!sent_) collect(0);
        say("routed: waits ordinary=%d\n", atomic_load(&ordinary)); show_calls();
    } else if (!strncmp(c, "held_", 5)) {
        // Child 1 ends while the platform holds this running program at SIGUSR1's stop, natively after SIGUSR1's call. This thread blocks
        // SIGCHLD. Another running thread takes it, or in the "blocked" case nobody until this one unblocks it. "two": child 2 ends too.
        int all = IS("held_blocked_usr1"); for (int i = 0; i < (IS("held_two_usr1") ? 2 : 1); i++) start(11 + i, 0, 1);
        signal(SIGUSR1, on_ordinary); install(on_child, 0); if (!all) CHECK(!pthread_create(&t[0], NULL, spins, NULL));
        mask_child(SIG_BLOCK); CHECK(!raise(SIGUSR1)); UNTIL(atomic_load(&ordinary)); if (!routed) atomic_store(&PAGE->held, 1);
        if (all) { UNTIL(ended(kid[0]) && pending()); mask_child(SIG_UNBLOCK); }
        UNTIL(atomic_load(&calls)); atomic_store(&stop_, 1); if (!all) CHECK(!pthread_join(t[0], NULL));
        for (int i = 0; i < made; i++) collect(i);
        say("routed: waits ordinary=%d\n", atomic_load(&ordinary)); show_calls();
    } else if (IS("ended_one_child")) {  // the second waiting thread takes the signal of another child's end. SIGCHLD has no handler
        for (int i = 0; i < 3; i++) start(11 + i, 0, i > 1);
        mask_child(SIG_BLOCK); t[0] = park(0, kid[0]); mask_child(SIG_UNBLOCK); t[1] = park(1, kid[1]); mask_child(SIG_BLOCK);
        if (routed) while (!atomic_load(&PAGE->held)) traced(1);
        else { atomic_store(&PAGE->held, 1); UNTIL(ended(kid[2])); }
        traced(5); for (int i = 0; i < 2; i++) { go(i); answer(t[i], i); }
        collect(2);
    } else if (IS("ended_one_usr1") || IS("ended_two_usr1")) {
        // SIGUSR1 comes to the second waiting thread when one or two other children have just ended. SIGCHLD has no handler.
        int n = IS("ended_two_usr1") ? 4 : 3; for (int i = 0; i < n; i++) start(11 + i, 0, i > 1);
        signal(SIGUSR1, on_ordinary); block(SIG_BLOCK, SIGUSR1); t[0] = park(0, kid[0]); block(SIG_UNBLOCK, SIGUSR1); t[1] = park(1, kid[1]); block(SIG_BLOCK, SIGUSR1);
        if (routed) while (!atomic_load(&PAGE->held)) traced(1);
        else { atomic_store(&PAGE->held, 1); for (int i = 2; i < n; i++) UNTIL(ended(kid[i])); CHECK(!pthread_kill(t[1], SIGUSR1)); UNTIL(atomic_load(&ordinary)); }
        traced(5); for (int i = 0; i < 2; i++) { go(i); answer(t[i], i); }
        for (int i = 2; i < n; i++) collect(i);
        say("routed: waits ordinary=%d\n", atomic_load(&ordinary));
    } else if (IS("near_all")) {  // every thread waits when child 2 ends. The first thread blocks the signal
        start(11, 0, 0); start(12, 0, 1); start(13, 0, 2); start(14, 0, 0); install(on_near, 0);
        t[0] = park(0, kid[3]); mask_child(SIG_BLOCK); go(0); PAGE->slot[1].want = kid[2]; waiter(&PAGE->slot[1]); shown(&PAGE->slot[1]);
        UNTIL(atomic_load(&calls) >= 2); mask_child(SIG_UNBLOCK); UNTIL(atomic_load(&calls) >= 3);
        go(3); answer(t[0], 0); UNTIL(atomic_load(&calls) >= 4); collect(0); collect(1); settled(4); show_calls();
    } else if (IS("near_exec")) {  // the signal of child 2 is still pending when the program is replaced
        if (argc > 5) {
            install(on_child, 0); traced(3); int none = atomic_load(&calls); mask_child(SIG_UNBLOCK); UNTIL(atomic_load(&calls)); traced(3);
            int st = -1; pid_t r = waitpid(-1, &st, 0);
            say("routed: waits calls before=%s blocked=%d after=%d\nrouted: waits collect=%s status=%s\n", argv[5], none, atomic_load(&calls), r > 0 ? "child2" : "none", ended_as(st));
        } else {
            start(11, 0, 0); start(12, 0, 1); install(on_near, 0); t[0] = park(0, kid[0]); mask_child(SIG_BLOCK); go(0);
            CHECK(!pthread_join(t[0], NULL) && PAGE->slot[0].got == kid[0]); traced(3);
            char n[4]; snprintf(n, sizeof n, "%d", atomic_load(&calls)); execl(argv[0], argv[0], mode, c, argv[3], "after", n, NULL); CHECK(0);
        }
    } else if (IS("near_child") || IS("near_child_first")) {  // child 2 ends while the first call runs
        start(11, 0, 0); start(12, 0, 1); install(on_near, 0);
        t[0] = park(0, kid[0]); mask_child(SIG_BLOCK); go(0); answer(t[0], 0); mask_child(SIG_UNBLOCK);
        UNTIL(atomic_load(&calls) >= 2); collect(1); show_calls();
    } else if (!strncmp(c, "nested", 6)) {  // the handler sends the second SIGCHLD itself
        nested = IS("nested_unblock") ? 'u' : IS("nested_blocked") ? 'b' : 'n';
        start(11, 0, 0); install(on_nested, nested == 'n' ? SA_NODEFER : 0);
        t[0] = park(0, kid[0]); if (!IS("nested_sibling")) mask_child(SIG_BLOCK);
        go(0); answer(t[0], 0); if (!IS("nested_blocked")) UNTIL(atomic_load(&calls) >= 2);
        mask_child(SIG_UNBLOCK); traced(3); if (!IS("nested_sibling")) say("routed: waits order=%s\n", order_); show_calls();
    } else if (IS("return_waiting") || IS("return_ready")) {  // others end at the first wait's return
        start(11, 0, 0); start(12, 0, IS("return_ready")); start(13, 0, 1); both[0] = 1; both[1] = 2; install(on_over, 0);
        t[0] = park(0, kid[0]); t[1] = park(1, kid[1]); go(0); if (!routed) { UNTIL(atomic_load(&PAGE->slot[0].done)); atomic_store(&PAGE->held, 1); }
        // Child 2 ends once child 3's call was made, so return_waiting has one call for each end.
        answer(t[0], 0); if (IS("return_waiting")) { UNTIL(atomic_load(&calls) >= 2); go(1); }
        CHECK(!pthread_join(t[1], NULL)); int n = atomic_load(&calls); shown(&PAGE->slot[1]); collect(2);
        if (IS("return_waiting")) say("routed: waits calls at the answer=%d\n", n);
        else { if (routed) settled(1); else UNTIL(atomic_load(&after)); say("routed: waits a call after both ends=%d\n", atomic_load(&after)); }
    } else if (IS("sent_while_ready")) {  // this thread's handler sends a second signal; only the waiter can take it
        nested = 'r'; start(11, 0, 0); install(on_nested, 0); t[0] = park(0, kid[0]);
        go(0); CHECK(!pthread_join(t[0], NULL)); int n = atomic_load(&calls); shown(&PAGE->slot[0]); say("routed: waits calls at the answer=%d\n", n); show_calls();
    } else if (IS("last_call")) {  // the waiter blocks SIGCHLD; this thread makes no call of its own before it looks
        start(11, 0, 0); install(on_child, 0); mask_child(SIG_BLOCK); t[0] = park(0, kid[0]); mask_child(SIG_UNBLOCK);
        go(0); CHECK(!pthread_join(t[0], NULL)); int n = atomic_load(&calls); shown(&PAGE->slot[0]);
        say("routed: waits calls at the answer=%d\n", n); show_calls();
    } else if (IS("early_poll") || IS("early_poll_any")) {  // the child has ended, its report is held back
        start(11, 0, 0); end(0); int st = -1; errno = 0; pid_t r = waitpid(IS("early_poll") ? kid[0] : -1, &st, WNOHANG);
        say("routed: waits poll=%s status=%s errno=%d\n", who(r), ended_as(st), r == -1 ? errno : 0);
        if (!r) collect(0);
    } else if (IS("details_exit") || IS("details_signal") || IS("details_two")) {
        start(37, IS("details_signal") ? SIGTERM : 0, 0); if (IS("details_two")) start(0, SIGPIPE, 0);
        install(on_child, 0); go(0); UNTIL(atomic_load(&calls) >= 1);
        if (made > 1) { go(1); UNTIL(atomic_load(&calls) >= 2); collect(1); } collect(0); show_calls();
    } else if (IS("details_pick")) {
        start(37, 0, 0); install(on_pick, 0); go(0); UNTIL(atomic_load(&calls)); say("routed: waits picked=%s status=%s\n", who(picked), ended_as(picked_status)); show_calls();
    } else if (IS("unblocked") || IS("unblocked_last")) {  // blocked while child 1 ends and is collected
        start(11, 0, 0); if (IS("unblocked")) start(12, 0, 0);
        install(on_child, 0); mask_child(SIG_BLOCK); end(0); UNTIL(pending()); collect(0); say("routed: waits pending=%d\n", pending());
        mask_child(SIG_UNBLOCK); traced(3); show_calls(); if (made > 1) { go(1); collect(1); }
    } else if (!strncmp(c, "signal_action_", 14) || !strncmp(c, "signal_mask_", 12) || !strncmp(c, "signal_port_", 12) || !strncmp(c, "signal_woken_", 13) || !strncmp(c, "eintr_", 6)) {
        // Child 2 ends while this process waits for child 1, or in the woken case child 1 itself. An ordinary signal meets the platform's questions to that
        // waiting thread, which alone can take it. In the eintr cases its handler has no SA_RESTART, so the wait ends.
        int number = strstr(c, "alrm") ? SIGALRM : SIGUSR1, two = !!strstr(c, "_two_"), own = !!strstr(c, "_woken_"); signal(number, on_ordinary);
        if (!strncmp(c, "eintr_", 6)) { struct sigaction a; memset(&a, 0, sizeof a); a.sa_handler = on_ordinary; CHECK(!sigaction(number, &a, NULL)); stays = 1; }
        start(11, 0, 0); start(12, 0, 0); if (two) start(13, 0, 0);
        install(on_child, 0); t[0] = park(0, kid[0]); sigset_t m; sigemptyset(&m); sigaddset(&m, number); sigaddset(&m, SIGCHLD); CHECK(!pthread_sigmask(SIG_BLOCK, &m, NULL));
        if (two) t[1] = park(1, kid[2]);
        // The platform gives the ordinary signal first. Natively two pending signals can mix, so child 2 ends after it.
        if (!routed) { CHECK(!pthread_kill(t[0], number)); UNTIL(atomic_load(&ordinary)); if (stays) UNTIL(atomic_load(&PAGE->slot[0].done)); }
        end(own ? 0 : 1);
        UNTIL(atomic_load(&ordinary)); UNTIL(atomic_load(&calls)); say("routed: waits ordinary=%d\n", atomic_load(&ordinary));
        go(own ? 1 : 0); answer(t[0], 0); if (stays) collect(0); collect(1); if (two) { go(2); answer(t[1], 1); } show_first();
    } else if (!strncmp(c, "idle_", 5) || !strncmp(c, "beside_", 7)) {
        // Every thread waits and no child has ended. Only the signal's handler lets the children end. "sent": the last
        // thread sends it to the other one before its own wait. "other": the first thread blocks it.
        // "late": it comes after the platform has done all it does for a signal. "beside": a third thread outlives it.
        int sent = !!strstr(c, "_sent_"), third = c[0] == 'b', then = !!strstr(c, "_then_"), old = !!strstr(c, "_old_"), other = sent || (third && !then && (!old || strstr(c, "_blocked_"))) || strstr(c, "_other_") || strstr(c, "_late_"), ends = !!strstr(c, "_eintr_");
        // "then": the first thread takes the signal, and the other one takes another signal after that. "wake": child 2 ends by itself, and its signal stops no thread. "blocked": every thread blocks the signal. "left": SIGUSR2 then ends the first thread's wait, and it waits again.
        // "old": a signal that the first thread blocks is pending on it before its wait. With "blocked" it is the one that comes again.
        number = named_signal(c); act(number, on_release, ends ? 0 : SA_RESTART); ends_child = !!strstr(c, "_wake_"); if (ends_child) mask_child(SIG_BLOCK);
        if (then) act(SIGUSR2, on_ordinary, SA_RESTART);
        start(11, 0, 1); start(12, 0, !ends_child); block(SIG_BLOCK, SIGUSR2);
        if (third) { CHECK(!pthread_create(&t[2], NULL, aside, strstr(c, "_busy_") ? &rest : NULL)); UNTIL(atomic_load(&PAGE->slot[3].port)); if (!strstr(c, "_busy_")) kernel_sleep(PAGE->slot[3].port); }
        all_block = !!strstr(c, "_blocked_"); leaves = !!strstr(c, "_left_"); if (leaves) { act(SIGUSR2, on_ordinary, 0); act(number, on_ordinary, SA_RESTART); }
        block(other && !all_block ? SIG_UNBLOCK : SIG_BLOCK, number); if (then) block(SIG_UNBLOCK, SIGUSR2); t[0] = park(0, kid[0]);
        block(other ? SIG_BLOCK : SIG_UNBLOCK, number); if (then) block(SIG_BLOCK, SIGUSR2); if (leaves) block(SIG_UNBLOCK, SIGUSR2); PAGE->slot[1].want = kid[1];
        if (old) CHECK(!(all_block ? kill(getpid(), number) : pthread_kill(pthread_self(), SIGUSR2)));
        if (sent) CHECK(!pthread_kill(t[0], number)); else if (!routed) CHECK(!pthread_create(&z, NULL, sender, NULL));
        waiter(&PAGE->slot[1]);
        if (leaves) { say("routed: waits before=%d\n", atomic_load(&ordinary)); block(SIG_UNBLOCK, number); collect(1); }
        answer(t[0], 0); shown(&PAGE->slot[1]); if (ends) collect(other ? 0 : 1);
        if (all_block && !leaves) { say("routed: waits before=%d\n", atomic_load(&ordinary)); block(SIG_UNBLOCK, number); }
        say("routed: waits ordinary=%d\n", atomic_load(&ordinary));
    } else if (!strncmp(c, "single_", 7)) {
        // One wait beside a thread that makes calls. The first thread blocks the signal and does not wait itself.
        int ends = !!strstr(c, "_eintr_"); number = named_signal(c); act(number, on_release, ends ? 0 : SA_RESTART); start(11, 0, 1);
        if (strstr(c, "_then_")) act(SIGUSR2, on_ordinary, SA_RESTART);
        block(SIG_BLOCK, SIGUSR2);
        CHECK(!pthread_create(&t[2], NULL, aside, &rest)); UNTIL(atomic_load(&PAGE->slot[3].port));
        t[0] = park(0, kid[0]); block(SIG_BLOCK, number); if (strstr(c, "_then_")) block(SIG_UNBLOCK, SIGUSR2);
        atomic_store(&PAGE->idle, 1);
        if (!routed) CHECK(!kill(getpid(), number));
        answer(t[0], 0); if (ends) collect(0);
        say("routed: waits ordinary=%d\n", atomic_load(&ordinary));
    } else if (!strncmp(c, "cross", 5)) {
        // Two waiting threads. The first alone can take SIGCHLD, and this one SIGUSR1. The SIGCHLD handler does not return
        // before the SIGUSR1 handler has run, which in the call case makes a call of its own first. The call is for child 3, or in the ready case for the first thread's own child.
        // "nested": it also needs a second SIGCHLD call, inside the first. "first": the SIGUSR1 handler begins before the call. "hidden": the same, and its frames do not show that it is open.
        // "own": it waits for child 4, which has ended "before" or ends "after". "owed": then the first thread's own child has ended, and child 4's call is still owed.
        int inner_ = !strncmp(c, "cross_own_", 10), owed = !!strstr(c, "_owed"), own = IS("cross_ready") || owed, first_one = IS("cross_first") || IS("cross_hidden"), twice = IS("cross_nested"); before_ = !!strstr(c, "_before");
        pid_t self = getpid(); act(SIGUSR1, inner_ ? on_own : twice ? on_second : IS("cross_hidden") ? on_hidden : first_one ? on_first : IS("cross_call") ? on_call : on_release, SA_RESTART); if (twice) install(on_twice, SA_NODEFER); else install(on_cross, 0);
        int fourth = inner_ && before_ && !owed;  // child 4's end is itself the call that the SIGUSR1 handler meets
        start(11, 0, !own); start(12, 0, 1); start(13, 0, own || fourth); if (inner_) start(14, 0, 0); block(SIG_BLOCK, SIGUSR1); pid_t releaser = fork(); CHECK(releaser >= 0);
        if (!releaser) {
            for (int i = 0; i < 2; i++) CHILD_UNTIL(atomic_load(routed ? &PAGE->slot[i].saved : &PAGE->slot[i].port));
            if (first_one) atomic_store(&PAGE->idle, 1); else go(own ? 0 : fourth ? 3 : 2);
            CHILD_UNTIL(atomic_load(&PAGE->idle)); if (!routed) CHECK(!kill(self, SIGUSR1));
            if (first_one) { CHILD_UNTIL(atomic_load(&PAGE->answered)); go(2); }
            if (inner_ && !fourth) { CHILD_UNTIL(atomic_load(before_ ? &PAGE->answered : routed ? &PAGE->slot[2].saved : &PAGE->slot[2].port)); go(3); }
            CHILD_UNTIL(atomic_load(&PAGE->held)); _exit(0);
        }
        t[0] = park(0, kid[0]); mask_child(SIG_BLOCK); block(SIG_UNBLOCK, SIGUSR1); PAGE->slot[1].want = kid[1]; waiter(&PAGE->slot[1]);
        answer(t[0], 0); shown(&PAGE->slot[1]); collect(2); int st; CHECK(waitpid(releaser, &st, 0) == releaser && !st);
        if (inner_) say("routed: waits inner=%s status=%s\n", who(PAGE->slot[2].got), ended_as(PAGE->slot[2].status));
        say("routed: waits ordinary=%d\n", atomic_load(&ordinary));
    } else if (IS("both_own") || IS("both_third")) {
        // Two waiting threads that both take SIGCHLD. The second call begins while the first is open. It comes from the end of the
        // other thread's own child, or of children 3 and 4, which no wait names.
        int own = IS("both_own"); initial = pthread_self(); install(on_both, 0);
        for (int i = 0; i < (own ? 2 : 4); i++) start(11 + i, 0, 0);
        pid_t releaser = fork(); CHECK(releaser >= 0);
        if (!releaser) {
            for (int i = 0; i < 2; i++) CHILD_UNTIL(atomic_load(routed ? &PAGE->slot[i].saved : &PAGE->slot[i].port));
            go(own ? 1 : 2); CHILD_UNTIL(atomic_load(&PAGE->idle)); go(own ? 0 : 3);
            if (!own) { CHILD_UNTIL(atomic_load(&PAGE->called) >= 2); go(0); go(1); }
            _exit(0);
        }
        t[0] = park(0, kid[0]); PAGE->slot[1].want = kid[1]; waiter(&PAGE->slot[1]); answer(t[0], 0); shown(&PAGE->slot[1]);
        UNTIL(atomic_load(&turn) >= 2); if (!own) { collect(2); collect(3); }
        int st; CHECK(waitpid(releaser, &st, 0) == releaser && !st);
        say("routed: waits both threads had a call=%d\n", by[0] + by[1] == 3);
    } else if (IS("one_returned") || IS("one_left") || IS("one_open") || IS("one_needs") || IS("one_needs_alt") || IS("one_flag") || !strncmp(c, "one_again", 9)) {
        // One waiting thread, whose SIGCHLD handler is open, beside this one. This one's SIGUSR1 handler has returned, was
        // left by siglongjmp, or is open. It then makes a close that ends only after the SIGCHLD handler has gone on, or in the
        // "needs" cases makes no call. "alt": that handler runs on a stack above the normal one.
        // "flag": see on_wants. "again": the order of "open", after an ordinary signal at the same wait, or with "exec" at a wait
        // of the program that ran in this process before.
        int alt = IS("one_needs_alt"), again = !strncmp(c, "one_again", 9), flag = IS("one_flag"), open_ = IS("one_open") || again || flag;
        if (IS("one_again_exec") && argc < 5) {
            start(11, 0, 1); act(SIGUSR2, on_again, SA_RESTART); t[0] = park(0, kid[0]);
            CHECK(!pthread_kill(t[0], SIGUSR2)); UNTIL(atomic_load(&again_)); atomic_store(&PAGE->held, 1); CHECK(!pthread_join(t[0], NULL));
            CHECK(PAGE->slot[0].got == kid[0]); execl(argv[0], argv[0], mode, c, argv[3], "after", NULL); CHECK(0);
        }
        needs = alt ? 2 : IS("one_needs");
        other_ = pthread_mach_thread_np(pthread_self()); start(11, 0, 1); if (!needs && !flag) connection(); install(flag ? on_wants : on_beside, 0); act(SIGUSR2, again ? on_again : on_plain, again ? SA_RESTART : 0);
        if (alt) {
            char here, *high = mmap((void *)0x7200000000, 65536, PROT_READ | PROT_WRITE, MAP_ANON | MAP_PRIVATE | MAP_FIXED, -1, 0);
            CHECK(high != MAP_FAILED && high > &here); stack_t on = {.ss_sp = high, .ss_size = 65536}; CHECK(!sigaltstack(&on, NULL));
        }
        act(SIGUSR1, needs ? on_needed : flag ? on_takes : open_ ? on_blocks : IS("one_left") ? on_leave : on_ordinary, SA_RESTART | (alt ? SA_ONSTACK : 0));
        t[0] = park(0, kid[0]); mask_child(SIG_BLOCK); if (IS("one_again")) { CHECK(!pthread_kill(t[0], SIGUSR2)); UNTIL(atomic_load(&again_)); asleep(&PAGE->slot[0]); }
        // No mask is saved: natively this order hung with a saved one, and the cause is not known.
        if (!sigsetjmp(back, 0)) { CHECK(!raise(SIGUSR1)); CHECK(!IS("one_left")); }
        if (!needs && !open_) deep();
        answer(t[0], 0); say("routed: waits ordinary=%d\n", atomic_load(&ordinary)); show_first();
    } else if (IS("child_left")) {
        // The SIGCHLD handler for child 2 leaves its thread's wait for child 1 by siglongjmp. That thread then makes other calls,
        // and waits for child 1 again. This thread's calls come between the first wait and the end of child 2.
        start(11, 0, 0); start(12, 0, 0); install(on_child_leave, 0); PAGE->slot[0].want = PAGE->slot[1].want = kid[0];
        CHECK(!pthread_create(&t[0], NULL, leaver, NULL)); asleep(&PAGE->slot[0]); mask_child(SIG_BLOCK); traced(5); go(1);
        UNTIL(atomic_load(&calls)); asleep(&PAGE->slot[1]); go(0); answer(t[0], 1); collect(1); show_calls();
    } else if (IS("one_jumps")) {
        // The same jump beside this thread's SIGUSR1 handler, which lets child 2 end and is open until the SIGCHLD handler has
        // begun. After the jump the first thread computes until that handler has ended, so a platform that holds this thread
        // for the handler that was left has to notice the jump by itself.
        start(11, 0, 0); start(12, 0, 1); install(on_child_leave, 0); act(SIGUSR1, on_needed, SA_RESTART);
        PAGE->slot[0].want = PAGE->slot[1].want = kid[0]; CHECK(!pthread_create(&t[0], NULL, jumper, NULL)); asleep(&PAGE->slot[0]);
        mask_child(SIG_BLOCK); CHECK(!raise(SIGUSR1)); asleep(&PAGE->slot[1]); go(0); answer(t[0], 1); collect(1);
        say("routed: waits ordinary=%d\n", atomic_load(&ordinary)); show_calls();
    } else if (IS("one_jumps_late")) {
        // The jump comes after the platform's first look at the handler that runs alone. This thread is then in ordinary code, at
        // no call and in no handler. The first thread computes until this one sets a flag.
        start(11, 0, 0); start(12, 0, 0); install(on_late_leave, 0);
        PAGE->slot[0].want = PAGE->slot[1].want = kid[0]; CHECK(!pthread_create(&t[0], NULL, jumper, NULL)); asleep(&PAGE->slot[0]);
        mask_child(SIG_BLOCK); go(1); UNTIL(atomic_load(&calls)); atomic_fetch_add(&ordinary, 1);
        asleep(&PAGE->slot[1]); go(0); answer(t[0], 1); collect(1); show_calls();
    } else if (IS("one_wait_sigwait")) {
        // One wait at a time, of the first thread, beside a thread that makes calls. Every thread blocks SIGUSR1, which comes when
        // child 1 has ended and before the wait's answer. The first thread takes it with sigwait, and waits again.
        block(SIG_BLOCK, SIGUSR1); start(11, 0, 1); start(12, 0, 0); pid_t releaser = fork(); CHECK(releaser >= 0);
        if (!releaser) { CHILD_UNTIL(atomic_load(routed ? &PAGE->slot[1].saved : &PAGE->slot[1].port)); go(1); _exit(0); }
        takes_child = 1; CHECK(!pthread_create(&t[2], NULL, aside, &rest)); UNTIL(atomic_load(&PAGE->slot[3].port));
        // The other thread takes SIGCHLD, so this one's time is known when SIGUSR1 comes.
        block(SIG_BLOCK, SIGCHLD); if (!routed) { atomic_store(&PAGE->held, 1); CHECK(!kill(getpid(), SIGUSR1)); }
        PAGE->slot[0].want = kid[0]; waiter(&PAGE->slot[0]); shown(&PAGE->slot[0]);
        UNTIL(atomic_load(&quiet));  // only this thread makes calls from here on
        sigset_t m; sigemptyset(&m); sigaddset(&m, SIGUSR1); int got = 0; CHECK(!sigwait(&m, &got)); say("routed: waits sigwait=%d\n", got);
        PAGE->slot[1].want = kid[1]; waiter(&PAGE->slot[1]); shown(&PAGE->slot[1]);
        int st; CHECK(waitpid(releaser, &st, 0) == releaser && !st);
    } else if (IS("blocked_two_alrm")) {
        // Both waiting threads block SIGCHLD. Children 3 and 4, which no wait names, end one after the other, and the
        // second only when the platform has found both threads to block it. Then the alarm lets children 1 and 2 end.
        act(SIGALRM, on_release, SA_RESTART); install(on_child, 0); mask_child(SIG_BLOCK);
        start(11, 0, 1); start(12, 0, 1); start(13, 0, 0); start(14, 0, 0); pid_t releaser = fork(); CHECK(releaser >= 0);
        if (!releaser) {
            for (int i = 0; i < 2; i++) CHILD_UNTIL(atomic_load(routed ? &PAGE->slot[i].saved : &PAGE->called));
            go(2); CHILD_UNTIL(atomic_load(&PAGE->idle)); go(3); CHILD_UNTIL(atomic_load(&PAGE->held)); _exit(0);
        }
        t[0] = park(0, kid[0]); block(SIG_BLOCK, SIGALRM); if (!routed) CHECK(!pthread_create(&z, NULL, two_ends, NULL));
        PAGE->slot[1].want = kid[1]; waiter(&PAGE->slot[1]); answer(t[0], 0); shown(&PAGE->slot[1]); collect(2); collect(3);
        int st; CHECK(waitpid(releaser, &st, 0) == releaser && !st); if (routed) CHECK(close(SETTLE) == -1 && errno == EBADF);
        say("routed: waits ordinary=%d calls=%d sends=%d\n", atomic_load(&ordinary), atomic_load(&calls), atomic_load(&PAGE->sends));
    } else if (IS("children_queues")) {  // four children, one after the other, that each park a wait of their own
        int first_count = 0, last = 0;
        for (int i = 0; i < 4; i++) {
            memset(&PAGE->slot[0], 0, sizeof PAGE->slot[0]); pid_t p = fork(); CHECK(p >= 0);
            if (!p) { start(21, 0, 0); t[0] = park(0, kid[0]); go(0); CHECK(!pthread_join(t[0], NULL)); _exit(PAGE->slot[0].got == kid[0] ? 0 : 1); }
            int st; CHECK(waitpid(p, &st, 0) == p && !st); last = queues(); if (!i) first_count = last;
        }
        say("routed: waits children=4 queues grew=%d\n", last - first_count);
    } else if (IS("gone_child") || IS("gone_alrm")) {
        // The other thread ends while this one waits. Then child 1 ends, or an alarm's handler lets it end.
        int alarm_ = IS("gone_alrm"); pid_t self = getpid(); number = SIGALRM; act(number, on_release, SA_RESTART); start(11, 0, 1);
        pid_t releaser = fork(); CHECK(releaser >= 0);
        if (!releaser) { CHILD_UNTIL(atomic_load(&PAGE->answered)); CHILD_UNTIL(alone(self)); if (!alarm_) atomic_store(&PAGE->held, 1); else if (!routed) kill(self, number); _exit(0); }
        CHECK(!pthread_create(&z, NULL, goes, NULL)); atomic_store(&PAGE->answered, 1); PAGE->slot[0].want = kid[0]; waiter(&PAGE->slot[0]); shown(&PAGE->slot[0]);
        int st; CHECK(waitpid(releaser, &st, 0) == releaser && !st); say("routed: waits ordinary=%d\n", atomic_load(&ordinary));
    } else if (IS("left_wait")) {
        // The handler leaves the first wait by siglongjmp. The next wait of this thread has not begun when SIGALRM comes,
        // so that signal's handler, which has no SA_RESTART, runs before it and does not end it.
        start(11, 0, 0); start(12, 0, 0); start(13, 0, 0); install(on_child, 0); act(SIGUSR1, on_leave, SA_RESTART); act(SIGALRM, on_ordinary, 0);
        first_ = pthread_self(); CHECK(!pthread_create(&z, NULL, beside, NULL));
        if (!sigsetjmp(back, 1)) { PAGE->slot[0].want = kid[0]; waiter(&PAGE->slot[0]); CHECK(0); }
        atomic_store(&left_, 1); UNTIL(atomic_load(&clear_)); mask_child(SIG_BLOCK); end(2); UNTIL(pending()); atomic_store(&PAGE->asleep, 1);
        if (!routed) CHECK(!raise(SIGALRM));
        collect(2); UNTIL(atomic_load(&ordinary) == 2); say("routed: waits ordinary=%d pending=%d\n", atomic_load(&ordinary), pending());
        mask_child(SIG_UNBLOCK); CHECK(!pthread_join(z, NULL)); go(0); collect(0);
    } else if (IS("inner_wait")) {
        // Child 1's end meets SIGUSR1 at the platform's question. The handler makes its own wait for child 2, which ended
        // before. The interrupted wait then starts again, and still has child 1's call before its answer.
        start(11, 0, 0); start(12, 0, 0); install(on_child, 0); act(SIGUSR1, on_inner, SA_RESTART); end(1); UNTIL(atomic_load(&calls) == 1);
        t[0] = park(0, kid[0]); mask_child(SIG_BLOCK); block(SIG_BLOCK, SIGUSR1);
        if (!routed) { CHECK(!pthread_kill(t[0], SIGUSR1)); UNTIL(atomic_load(&ordinary)); asleep(&PAGE->slot[0]); }
        end(0); CHECK(!pthread_join(t[0], NULL)); int n = atomic_load(&calls); shown(&PAGE->slot[0]);
        say("routed: waits inner=%s status=%s\n", who(inner), ended_as(inner_status)); say("routed: waits calls at the answer=%d ordinary=%d\n", n, atomic_load(&ordinary)); show_calls();
    } else if (IS("inner_open") || IS("inner_open_eintr")) {
        // The same without the inner wait. The first thread blocks SIGCHLD for good, so only the waiting thread can take child 1's call,
        // and only after its SIGUSR1 handler. In the eintr case the wait ends, and the call comes all the same.
        stays = IS("inner_open_eintr"); start(11, 0, 0); install(on_child, 0); act(SIGUSR1, on_open, stays ? 0 : SA_RESTART);
        t[0] = park(0, kid[0]); mask_child(SIG_BLOCK); block(SIG_BLOCK, SIGUSR1);
        if (!routed) { CHECK(!pthread_kill(t[0], SIGUSR1)); UNTIL(atomic_load(&ordinary)); if (stays) UNTIL(atomic_load(&PAGE->slot[0].done)); else asleep(&PAGE->slot[0]); }
        end(0); answer(t[0], 0); say("routed: waits calls at the answer=%d ordinary=%d\n", atomic_load(&calls), atomic_load(&ordinary)); if (stays) collect(0); show_calls();
    } else if (!strncmp(c, "signal_", 7)) {  // an ordinary signal meets the platform's question before the wait, or the wait's return
        int number = strstr(c, "alrm") ? SIGALRM : SIGUSR1; signal(number, on_ordinary);
        start(11, 0, 0); start(12, 0, 0); install(on_child, 0); mask_child(SIG_BLOCK); end(0); UNTIL(pending());
        if (!routed && strstr(c, "before")) CHECK(!raise(number));
        collect(0);
        if (!routed && strstr(c, "after")) CHECK(!raise(number));
        UNTIL(atomic_load(&ordinary)); say("routed: waits ordinary=%d pending=%d\n", atomic_load(&ordinary), pending());
        mask_child(SIG_UNBLOCK); traced(3); show_calls(); go(1); collect(1);
    } else if (IS("sibling_call")) {  // the waiter blocks SIGCHLD; this thread takes the call for each end
        start(11, 0, 0); start(12, 0, 0); install(on_child, 0); mask_child(SIG_BLOCK); t[0] = park(0, kid[0]); mask_child(SIG_UNBLOCK);
        go(1); UNTIL(atomic_load(&calls) >= 1); go(0); answer(t[0], 0); UNTIL(atomic_load(&calls) >= 2); collect(1); traced(3); show_calls();
    } else if (IS("waits_in_a_row")) {
        start(11, 0, 0); start(12, 0, 0); install(on_child, 0);
        PAGE->slot[0].want = kid[0]; PAGE->slot[1].want = kid[1]; CHECK(!pthread_create(&t[0], NULL, two_waits, &PAGE->slot[0])); asleep(&PAGE->slot[0]);
        go(0); UNTIL(atomic_load(&PAGE->answered)); UNTIL(atomic_load(&calls) >= 1); asleep(&PAGE->slot[1]); go(1); UNTIL(atomic_load(&calls) >= 2);
        CHECK(!pthread_join(t[0], NULL)); shown(&PAGE->slot[0]); shown(&PAGE->slot[1]); show_calls();
    } else if (IS("sigwait_merged") || IS("sigwait_merged_unreadable")) {
        // Two ends while SIGCHLD is blocked everywhere are one pending signal, which sigwait returns once. The
        // thread then waits again, and nothing more comes: not at other stops, and not after the collection.
        install(on_child, 0); mask_child(SIG_BLOCK); start(11, 0, 0); start(12, 0, 0); start(13, 0, 0); take_set();
        t[0] = park(0, kid[2]); end(0); end(1); UNTIL(pending());
        CHECK(!pthread_create(&z, NULL, taker, NULL)); UNTIL(atomic_load(&taken)); int port = PAGE->slot[3].port; kernel_sleep(port);
        if (IS("sigwait_merged_unreadable")) CHECK(!mprotect(set_, 16384, PROT_NONE));
        traced(20); kernel_sleep(port); say("routed: waits returns=%d\n", atomic_load(&taken));
        collect(0); collect(1); traced(20); kernel_sleep(port); CHECK(close(SETTLE) == -1 && errno == EBADF);
        say("routed: waits returns=%d sends=%d\n", atomic_load(&taken), atomic_load(&PAGE->sends));
        go(2); answer(t[0], 0); say("routed: waits calls=%d\n", atomic_load(&calls));
    } else if (!strncmp(c, "sigwait_", 8) && strncmp(c, "sigwait_late", 12) && !IS("sigwait_other")) {
        // SIGCHLD is blocked everywhere and one thread is in sigwait: each end returns it once and no more, also after the collection.
        int park_ = IS("sigwait_parked") || IS("sigwait_unreadable");
        install(on_child, 0); mask_child(SIG_BLOCK); start(11, 0, 0); start(12, 0, 0); start(13, 0, 0);
        take_set(); CHECK(!pthread_create(&z, NULL, taker, NULL));
        UNTIL(atomic_load(&PAGE->slot[3].port)); int port = PAGE->slot[3].port; kernel_sleep(port);
        if (IS("sigwait_unreadable")) CHECK(!mprotect(set_, 16384, PROT_NONE));
        if (IS("sigwait_sibling")) { pthread_t i; CHECK(!pthread_create(&i, NULL, idle, NULL)); }
        if (park_) t[0] = park(0, kid[2]);
        for (int i = 0; i < 2; i++) {
            end(i); if (IS("sigwait_unreadable") && i) break;
            UNTIL(atomic_load(&taken) >= i + 1); if (!IS("sigwait_unreadable")) kernel_sleep(port);
            traced(20); if (!IS("sigwait_unreadable")) kernel_sleep(port); say("routed: waits returns=%d\n", atomic_load(&taken));
            if (!park_) { collect(i); traced(20); kernel_sleep(port); say("routed: waits returns=%d\n", atomic_load(&taken)); }
        }
        if (park_) { collect(0); collect(1); traced(20); say("routed: waits returns=%d\n", atomic_load(&taken)); }
        go(2); if (park_) answer(t[0], 0); else collect(2); say("routed: waits calls=%d\n", atomic_load(&calls));
    } else if (IS("notice_call_return") || IS("notice_call_entry") || IS("notice_merged")) {
        start(11, 0, 1); if (IS("notice_merged")) { start(12, 0, 1); both[1] = 1; } install(IS("notice_merged") ? on_over : on_child, 0); first = pthread_self(); CHECK(!pthread_create(&z, NULL, notice_call, argv[2]));
        for (;;) pause();
    } else if (IS("sigwait_other")) {  // a thread in sigwait for another signal takes nothing: each end has its call
        start(11, 0, 0); start(12, 0, 0); install(on_child, 0); take_set(); sigemptyset(set_); sigaddset(set_, SIGUSR2);
        CHECK(!pthread_create(&z, NULL, taker, NULL)); UNTIL(atomic_load(&PAGE->slot[3].port)); kernel_sleep(PAGE->slot[3].port);
        mask_child(SIG_BLOCK); t[0] = park(0, kid[0]); mask_child(SIG_UNBLOCK); go(1); UNTIL(atomic_load(&calls) >= 1); go(0); answer(t[0], 0); UNTIL(atomic_load(&calls) >= 2);
        collect(1); traced(3); say("routed: waits returns=%d\n", atomic_load(&taken)); show_calls();
    } else if (!strncmp(c, "sigwait_late", 12)) {  // the kernel takes the first thread that can take the signal or is in sigwait for it
        start(11, 0, 1); install(on_child, 0); take_set(); initial = pthread_self(); CHECK(!pthread_create(&first, NULL, sleeper, NULL));
        mask_child(SIG_BLOCK); CHECK(!pthread_create(&z, NULL, notice_call, argv[2]));
        while (semaphore_wait(rest) != KERN_SUCCESS) ;
        taker(NULL);
    } else if (IS("lost_unseen") || IS("lost_sigwait") || IS("lost_ended") || IS("lost_exit") || !strncmp(c, "unseen_", 7)) {
        start(11, 0, 1); start(12, 0, 0); install(on_lost, 0); signal(SIGUSR2, on_wake); take_set(); mask_child(SIG_BLOCK);
        CHECK(!pthread_create(&loser_, NULL, sleeps_lost, argv[2])); CHECK(!pthread_create(&z, NULL, call_loses, argv[2]));
        for (;;) semaphore_wait(rest);
    } else if (IS("lost_beside_wait") || IS("lost_beside_blocked") || IS("lost_all_parked")) {
        // Beside a waiting thread that does not block SIGCHLD, or one that does. The thread that loses its signal is the
        // older one, so the kernel chooses it. "all_parked": every thread waits when the call is sent.
        int all = IS("lost_all_parked"), blocked = all || IS("lost_beside_blocked");
        start(11, 0, 1); start(12, 0, 0); start(13, 0, 0); install(on_lost, 0); mask_child(SIG_BLOCK);
        pid_t releaser = 0;
        if (all) {
            releaser = fork(); CHECK(releaser >= 0);
            if (!releaser) { for (int i = 0; i < 2; i++) CHILD_UNTIL(atomic_load(routed ? &PAGE->slot[i].saved : &PAGE->slot[i].port)); if (routed) CHILD_UNTIL(atomic_load(&PAGE->looked)); go(1); _exit(0); }
        }
        PAGE->slot[1].want = kid[1]; CHECK(!pthread_create(&loser_, NULL, loses_own, argv[2]));
        if (all) {
            atomic_store(&open_, 1); PAGE->slot[0].want = kid[2]; waiter(&PAGE->slot[0]); CHECK(!pthread_join(loser_, NULL)); shown(&PAGE->slot[0]);
            int st; CHECK(waitpid(releaser, &st, 0) == releaser && !st); collect(0);
        } else {
            if (!blocked) mask_child(SIG_UNBLOCK); t[0] = park(0, kid[2]); mask_child(SIG_BLOCK);
            atomic_store(&open_, 1); CHECK(!pthread_join(loser_, NULL)); go(2); answer(t[0], 0);
            if (IS("lost_beside_wait")) { UNTIL(atomic_load(&elsewhere)); say_lost(); }
            go(1); collect(0); collect(1);
        }
    } else if (IS("kept_in_handler")) {
        start(11, 0, 1); start(12, 0, 3); start(13, 0, 0); install(on_keeps, 0); if (!routed) atomic_store(&PAGE->held, 1);
        CHECK(close(MARK) == -1 && errno == EBADF); settled(2); show_calls(); go(2); collect(2);
    } else if (!strncmp(c, "lost_", 5) || IS("exec_loses") || IS("two_signals_usr1")) {
        if (IS("lost_taken_before")) {  // a child whose signal is dropped, because it was the only one when it was collected
            install(on_lost, 0); mask_child(SIG_BLOCK); start(12, 0, 0); end(0); collect(0); CHECK(!pending()); made = 0;
        }
        start(11, 0, !IS("lost_own_sent")); int one = (!strncmp(c, "lost_taken_", 11) && strncmp(c, "lost_taken_waits", 16) && !strstr(c, "_more")) || IS("lost_collects") || IS("lost_exec_blocked") || IS("lost_exit_blocked") || IS("lost_sent_sigwait") || IS("lost_replaced") || IS("lost_unknown") || !strncmp(c, "lost_inside_wait", 16) || (!strncmp(c, "lost_again", 10) && !IS("lost_again_reads") && !IS("lost_again_closes"));
        if (!one) { CHECK(!pipe(told_)); if (IS("lost_again_closes") || IS("lost_twice_behind")) lingers(); start(IS("lost_exec") || IS("exec_loses") ? -1 : 12, 0, !strncmp(c, "lost_twice", 10) ? 3 : !strncmp(c, "lost_again_", 11) ? 4 : 0); if (IS("lost_twice_behind")) start(13, 0, 4); }
        install(on_lost, 0); signal(SIGUSR2, on_wake); act(SIGUSR1, on_ordinary, 0); take_set(); mask_child(SIG_BLOCK);
        CHECK(!pthread_create(&loser_, NULL, loses_first, NULL)); if (IS("lost_two")) { pthread_t u; CHECK(!pthread_create(&u, NULL, loses_too, NULL)); UNTIL(atomic_load(&PAGE->slot[2].port)); kernel_sleep(PAGE->slot[2].port); }
        CHECK(!pthread_create(&z, NULL, makes_calls, NULL)); for (;;) semaphore_wait(rest);
    } else if (!strncmp(c, "open_flag", 9)) {
        block(SIG_BLOCK, SIGUSR1); lingers(); CHECK(!pipe(told_)); start(11, 0, strstr(c, "_woken") ? 5 : 1); start(12, 0, 0); start(13, 0, 6);
        install(on_replaces, 0); signal(SIGUSR2, on_wake); act(SIGUSR1, on_old, strstr(c, "_ends") ? 0 : SA_RESTART); mask_child(SIG_BLOCK);
        CHECK(!pthread_create(&loser_, NULL, loses_too, NULL)); UNTIL(atomic_load(&PAGE->slot[2].port)); kernel_sleep(PAGE->slot[2].port);
        block(SIG_UNBLOCK, SIGUSR1); waits_ = park(0, kid[1]); block(SIG_BLOCK, SIGUSR1); atomic_store(&PAGE->slot[2].port, 0);
        CHECK(!pthread_create(&z, NULL, closes_beside, NULL));
        if (!routed) { UNTIL(atomic_load(&PAGE->slot[2].port)); kernel_sleep(PAGE->slot[2].port); atomic_store(&PAGE->held, 1); }
        for (;;) semaphore_wait(rest);
    } else if (!strncmp(c, "open_call", 9)) {
        lingers(); CHECK(!pipe(told_)); start(11, 0, 1); if (IS("open_call_two")) start(12, 0, 3); start(IS("open_call_two") ? 13 : 12, 0, 4);
        install(IS("open_call_returns") || IS("open_call_again") ? on_waits : IS("open_call_calls") ? on_calls : IS("open_call_two") ? on_two : on_lost, SA_RESTART); signal(SIGUSR2, on_wake); take_set();
        if (IS("open_call_parked")) { loser_ = park(0, kid[1]); mask_child(SIG_BLOCK); }
        else { mask_child(SIG_BLOCK); CHECK(!pthread_create(&loser_, NULL, takes_first, NULL)); UNTIL(atomic_load(&PAGE->slot[3].port)); kernel_sleep(PAGE->slot[3].port); }
        if (IS("open_call_two")) { pthread_t b; CHECK(!pthread_create(&b, NULL, takes_second, NULL)); UNTIL(atomic_load(&PAGE->slot[1].port)); kernel_sleep(PAGE->slot[1].port); }
        CHECK(!pthread_create(&z, NULL, closes, NULL));
        if (!routed) { UNTIL(atomic_load(&PAGE->slot[2].port)); kernel_sleep(PAGE->slot[2].port); atomic_store(&PAGE->held, 1); }
        for (;;) semaphore_wait(rest);
    } else if (IS("kept_second")) {
        // A SIGCHLD that the program sent to its second thread stays pending there when that thread collects the only ended child.
        start(11, 0, 0); start(12, 0, 0); install(on_lost, 0); mask_child(SIG_BLOCK);
        CHECK(!pthread_create(&loser_, NULL, collects_pending, NULL)); CHECK(!pthread_join(loser_, NULL)); go(1); collect(1);
    } else if (IS("installed_late")) {
        start(11, 0, 0); end(0); install(on_child, 0); traced(3); collect(0); traced(3); show_calls();
    } else return 2;
    say("routed: waits case=%s left=%s\n", c, waitpid(-1, NULL, WNOHANG) == -1 && errno == ECHILD ? "none" : "some");
    leave(0);
}
