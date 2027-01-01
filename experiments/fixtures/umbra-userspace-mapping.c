/*
 * Mappings of routed files (#613). usage: umbra-userspace-mapping <case> <seed> <other>
 *
 * Every expected value is native behaviour, and the test runs each case without
 * umbra first. The seed is three pages of 'a', 'b' and 'c' and 100 bytes of 'd'.
 * Orders between processes are forced by a byte on a pipe or by a hold, and between
 * threads by an atomic variable or a lock.
 */
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <libproc.h>
#include <locale.h>
#include <mach/mach.h>
#include <pthread.h>
#include <signal.h>
#include <stdatomic.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/proc.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#define PAGE 16384L
#define SIZE (3 * PAGE + 100)
#define SAY(...) dprintf(2, "routed: " __VA_ARGS__)

static const char *name, *seed, *other, *self;

static void want(const char *what, long got, long wanted) {
    if (got == wanted) return;
    SAY("%s: %s is %ld, not %ld\n", name, what, got, wanted);
    _exit(1);
}
static void must(const char *what, int ok) {
    if (ok) return;
    SAY("%s: precondition %s errno=%d\n", name, what, errno);
    _exit(81);
}
static int opened(const char *path, int flags) {
    int fd = open(path, flags, 0644);
    must("open", fd >= 0);
    return fd;
}
/* One byte of the file, by a read. -1 at the end. */
static long at(int fd, off_t offset) {
    unsigned char b = 0;
    ssize_t n = pread(fd, &b, 1, offset);
    return n == 1 ? b : n == 0 ? -1 : -2;
}
/* One byte of the file, through a descriptor of its own. */
static long now(off_t offset) {
    int fd = opened(seed, O_RDONLY);
    long b = at(fd, offset);
    close(fd);
    return b;
}
/* The errno of a mapping call, 0 if it worked. The descriptor's offset must not move. */
static char *map;
static int mapped(void *where, size_t length, int prot, int flags, int fd, off_t offset) {
    off_t before = lseek(fd, 0, SEEK_CUR);
    map = mmap(where, length, prot, flags, fd, offset);
    int e = map == MAP_FAILED ? errno : 0;
    want("offset after mmap", lseek(fd, 0, SEEK_CUR), before);
    return e;
}
static void put(int fd, const char *two, off_t offset) { want("pwrite", pwrite(fd, two, 2, offset), 2); }
static int code(int r) { return r ? errno : 0; }

/* A second thread that looks for a descriptor nobody opened, all the time. */
static struct { int first; atomic_int on, stop, over; atomic_long rounds, seen; uint64_t id, maps; } *watch;
static void *watches(void *unused) {
    (void)unused;
    pthread_threadid_np(0, &watch->id);
    while (!watch->stop) {
        for (int n = watch->first; n < watch->first + 8; n++)
            if (fcntl(n, F_GETFD) != -1) watch->seen++;
        watch->rounds++;
        watch->on = 1;
    }
    return 0;
}
/* Memory that a fork shares. */
static void *common(void) {
    void *p = mmap(0, PAGE, 3, MAP_ANON | MAP_SHARED, -1, 0);
    must("shared memory", p != MAP_FAILED);
    return p;
}

static int up[2], down[2];
static void tell(int fd) { must("tell", write(fd, "x", 1) == 1); }
static void hear(int fd) { char c; must("hear", read(fd, &c, 1) == 1); }
static pid_t forked(void) {
    must("pipe", !pipe(up) && !pipe(down));
    pid_t p = fork();
    must("fork", p >= 0);
    return p;
}
static int ended(pid_t p) {
    int st = 0;
    must("waitpid", waitpid(p, &st, 0) == p);
    return st;
}

/* Only under umbra: this process stops its child exactly between the loan of a file and
 * the child's mapping. The lent file is a Mach port in the child, in slot 0x7a while that
 * is free. The port is there before the child runs on, so a hold that is taken then and
 * still sees the port has the child before its `mmap`. */
#define LENT 0x7a03
static int routed(void) { return getenv("UMBRA_MAPPING_ROUTED") != 0; }
static task_t held;
struct right {
    mach_msg_header_t head;
    mach_msg_body_t body;
    mach_msg_port_descriptor_t right;
    mach_msg_trailer_t trailer;
};
/* Fork the program that maps, in which this answers 0. It sends its own task right here:
 * a program may not ask for it by process number. */
static pid_t mapper(void) {
    const mach_port_t me = mach_task_self();
    mach_port_t port, old;
    struct right m = {0};
    int sent[2];
    must("pipe", !pipe(sent));
    must("port", !mach_port_allocate(me, MACH_PORT_RIGHT_RECEIVE, &port));
    must("send right", !mach_port_insert_right(me, port, port, MACH_MSG_TYPE_MAKE_SEND));
    must("bootstrap port", !task_get_special_port(me, TASK_BOOTSTRAP_PORT, &old));
    must("bootstrap port", !task_set_special_port(me, TASK_BOOTSTRAP_PORT, port));
    pid_t p = forked();
    if (!p) {
        must("the way back", !task_get_special_port(mach_task_self(), TASK_BOOTSTRAP_PORT, &port));
        m.head.msgh_bits = MACH_MSGH_BITS(MACH_MSG_TYPE_COPY_SEND, 0) | MACH_MSGH_BITS_COMPLEX;
        m.head.msgh_size = offsetof(struct right, trailer);
        m.head.msgh_remote_port = port;
        m.body.msgh_descriptor_count = 1;
        m.right.name = mach_task_self();
        m.right.disposition = MACH_MSG_TYPE_COPY_SEND;
        m.right.type = MACH_MSG_PORT_DESCRIPTOR;
        must("send", !mach_msg(&m.head, MACH_SEND_MSG, m.head.msgh_size, 0, 0, 0, 0));
        tell(sent[1]);
        return 0;
    }
    must("bootstrap port again", !task_set_special_port(me, TASK_BOOTSTRAP_PORT, old));
    close(sent[1]);
    hear(sent[0]);
    must("receive", !mach_msg(&m.head, MACH_RCV_MSG | MACH_RCV_TIMEOUT, 0, sizeof m, port, 0, 0));
    held = m.right.name;
    return p;
}
static void release(void) { must("release", !task_resume(held)); }
static int holds_of(void) {
    struct task_basic_info_64 info;
    mach_msg_type_number_t n = TASK_BASIC_INFO_64_COUNT;
    must("the program that maps lives", !task_info(held, TASK_BASIC_INFO_64, (task_info_t)&info, &n));
    return info.suspend_count;
}
static void hold_in_loan(void) {
    for (;;) {
        mach_port_type_t type;
        while (mach_port_type(held, LENT, &type)) holds_of();
        must("hold", !task_suspend(held));
        /* More holds than this one are umbra's stop, in which it answers the loan. */
        while (holds_of() > 1) {}
        if (!mach_port_type(held, LENT, &type)) return;
        release();
    }
}
/* A thread of the held process, by its number. */
static thread_act_t thread_of(task_t task, uint64_t id) {
    thread_act_array_t all;
    mach_msg_type_number_t count, n;
    must("threads", !task_threads(task, &all, &count));
    for (unsigned i = 0; i < count; i++) {
        thread_identifier_info_data_t info;
        n = THREAD_IDENTIFIER_INFO_COUNT;
        if (!thread_info(all[i], THREAD_IDENTIFIER_INFO, (thread_info_t)&info, &n) && info.thread_id == id)
            return all[i];
    }
    must("thread by number", 0);
    return 0;
}
static struct thread_basic_info basics(thread_act_t t) {
    struct thread_basic_info info;
    mach_msg_type_number_t n = THREAD_BASIC_INFO_COUNT;
    must("thread state", !thread_info(t, THREAD_BASIC_INFO, (thread_info_t)&info, &n));
    return info;
}
/* Does the thread stand in this call: asleep in the kernel, or stopped at its entry? */
static int stands_in(thread_act_t t, const char *call) {
    arm_thread_state64_t regs;
    mach_msg_type_number_t n = ARM_THREAD_STATE64_COUNT;
    struct thread_basic_info info = basics(t);
    Dl_info where;
    must("registers", !thread_get_state(t, ARM_THREAD_STATE64, (thread_state_t)&regs, &n));
    return (info.run_state == TH_STATE_WAITING || info.suspend_count > 0) &&
           dladdr((void *)arm_thread_state64_get_pc(regs), &where) && where.dli_sname &&
           strstr(where.dli_sname, call);
}
static int stands_in_wait(thread_act_t t) { return stands_in(t, "wait4"); }

static int signal_of(int status) { return WIFSIGNALED(status) ? WTERMSIG(status) : 0; }
static int exit_of(int status) { return WIFEXITED(status) ? WEXITSTATUS(status) : -1; }

/* Every protection, on one kind of descriptor. `answers` holds one errno per protection. */
static void rights(int access, int type, const int answers[8]) {
    int fd = opened(seed, access), look = opened(seed, O_RDONLY);
    for (int prot = 0; prot < 8; prot++) {
        char what[40];
        snprintf(what, sizeof what, "errno of protection %d", prot);
        want(what, mapped(0, SIZE, prot, type, fd, 0), answers[prot]);
        if (answers[prot]) continue;
        if ((prot & 1) && !(prot & 4)) want("mapped byte", map[PAGE], 'b');
        if (prot & 2) {
            map[1] = 'Z';
            want("byte in the file after a store", at(look, 1), type == MAP_SHARED ? 'Z' : 'a');
            map[1] = 'a';
        }
        want("munmap", munmap(map, SIZE), 0);
    }
}

/* Take every number below the limit. */
static void fill(rlim_t soft, rlim_t hard) {
    struct rlimit l = {soft, hard};
    must("setrlimit", !setrlimit(RLIMIT_NOFILE, &l));
    int one = opened("/dev/null", O_RDONLY);
    while (dup(one) >= 0) {}
    must("full table", errno == EMFILE);
}

/* Is any range of this process the file `s`? Asked only at `where` if that is not 0. */
static int holds(const struct stat *s, unsigned long long where) {
    struct proc_regionwithpathinfo r;
    unsigned long long a = where;
    for (;;) {
        int n = proc_pidinfo(getpid(), PROC_PIDREGIONPATHINFO, a, &r, sizeof r);
        if (n <= 0) { must("region query", !where && (errno == EINVAL || errno == ESRCH)); return 0; }
        const struct vinfo_stat *v = &r.prp_vip.vip_vi.vi_stat;
        if (v->vst_ino == s->st_ino && v->vst_dev == (uint32_t)s->st_dev) return 1;
        if (where) return 0;
        a = r.prp_prinfo.pri_address + r.prp_prinfo.pri_size;
    }
}

static atomic_int handled;
static void count(int s) { (void)s; handled++; }
static struct waiter { pid_t child, got; int status; uint64_t id; atomic_int on, over; } *waiter;
/* Two threads that sleep until a signal comes. The handler makes an ordinary call. */
static struct { uint64_t maps, id[2]; atomic_int on, over, handled, paused, got; } *signals;
static void calls(int s) {
    (void)s;
    int e = errno;
    close(opened(seed, O_RDONLY));
    signals->handled++;
    errno = e;
}
static void *pauses(void *v) {
    sigset_t set;
    (void)v;
    sigemptyset(&set);
    sigaddset(&set, SIGUSR1);
    must("mask", !pthread_sigmask(SIG_UNBLOCK, &set, 0));
    pthread_threadid_np(0, &signals->id[0]);
    signals->on++;
    signals->paused = pause() == -1 ? errno : 0;
    return 0;
}
static void *ignores(void *v) {
    sigset_t set;
    sigemptyset(&set);
    sigaddset(&set, SIGUSR2);
    must("mask", !pthread_sigmask(SIG_UNBLOCK, &set, 0));
    pthread_threadid_np(0, &signals->id[1]);
    signals->on++;
    pause();
    return v;
}
static void *takes(void *v) {
    sigset_t set;
    int got = 0;
    (void)v;
    sigemptyset(&set);
    sigaddset(&set, SIGUSR2);
    pthread_threadid_np(0, &signals->id[1]);
    signals->on++;
    must("sigwait", !sigwait(&set, &got));
    signals->got = got;
    return 0;
}
/* The thread's time while it sleeps, -1 while it does not, -2 after its end. */
static long spent(thread_act_t t) {
    struct thread_basic_info info;
    mach_msg_type_number_t n = THREAD_BASIC_INFO_COUNT;
    if (thread_info(t, THREAD_BASIC_INFO, (thread_info_t)&info, &n)) return -2;
    if (info.run_state != TH_STATE_WAITING) return -1;
    return (info.user_time.seconds + info.system_time.seconds) * 1000000L + info.user_time.microseconds +
           info.system_time.microseconds;
}
static void *waits(void *v) {
    (void)v;
    pthread_threadid_np(0, &waiter->id);
    waiter->on = 1;
    waiter->got = waitpid(waiter->child, &waiter->status, 0);
    return 0;
}

/* The Mach port names of this process. Returns their count. */
static unsigned ports(mach_port_name_t *names, unsigned room) {
    mach_port_name_array_t all;
    mach_port_type_array_t types;
    mach_msg_type_number_t n, m;
    must("port names", !mach_port_names(mach_task_self(), &all, &n, &types, &m) && n <= room);
    memcpy(names, all, n * sizeof *names);
    vm_deallocate(mach_task_self(), (vm_address_t)all, n * sizeof *all);
    vm_deallocate(mach_task_self(), (vm_address_t)types, m * sizeof *types);
    return n;
}
/* A name is a slot and a generation (the low 8 bits), which is 3 in a fresh slot and
 * another one each time the slot is used again. Going up from slot 0x7a, is there one
 * used again before the first free one? A right that is put there by name meets it. */
static int taken(void) {
    static mach_port_name_t names[65536];
    unsigned n = ports(names, 65536);
    for (unsigned slot = 0x7a;; slot++) {
        unsigned i = 0;
        while (i < n && names[i] >> 8 != slot) i++;
        if (i == n) return 0;
        if ((names[i] & 0xff) != 3) return 1;
    }
}
/* Every kind of mapping once, and no right is left behind. */
static void each_kind(const char *who, char byte) {
    static mach_port_name_t names[65536];
    int ro = opened(seed, O_RDONLY), rw = opened(seed, O_RDWR);
    unsigned before = ports(names, 65536);
    want(who, mapped(0, SIZE, 1, MAP_PRIVATE, ro, 0), 0);
    want("private byte", map[PAGE], 'b');
    want("munmap", munmap(map, SIZE), 0);
    want(who, mapped(0, SIZE, 1, MAP_SHARED, ro, 0), 0);
    want("shared byte", map[SIZE - 1], 'd');
    want("munmap", munmap(map, SIZE), 0);
    want(who, mapped(0, SIZE, 3, MAP_SHARED, rw, 0), 0);
    map[0] = byte;
    want("msync", code(msync(map, SIZE, MS_SYNC)), 0);
    want("munmap", munmap(map, SIZE), 0);
    want("the stored byte", at(ro, 0), byte);
    want("port names after", ports(names, 65536), before);
    close(ro);
    close(rw);
}
static struct { pthread_mutex_t lock; pthread_cond_t wake; int on, stop; } crowd =
    {PTHREAD_MUTEX_INITIALIZER, PTHREAD_COND_INITIALIZER, 0, 0};
static void *stands(void *v) {
    (void)v;
    pthread_mutex_lock(&crowd.lock);
    crowd.on++;
    pthread_cond_broadcast(&crowd.wake);
    while (!crowd.stop) pthread_cond_wait(&crowd.wake, &crowd.lock);
    pthread_mutex_unlock(&crowd.lock);
    return 0;
}
static void *maps_too(void *v) { each_kind("mmap in the last thread", *(char *)v); return 0; }

#define IS(x) (!strcmp(name, x))
static int run(void) {
    int fd, two;
    char *m;
    pid_t p;

    if (IS("private_rights_ro")) { rights(O_RDONLY, MAP_PRIVATE, (int[]){0, 0, 0, 0, 1, 1, 1, 1}); return 0; }
    if (IS("private_rights_rw")) { rights(O_RDWR, MAP_PRIVATE, (int[]){0, 0, 0, 0, 1, 1, 1, 1}); return 0; }
    if (IS("shared_rights_ro")) { rights(O_RDONLY, MAP_SHARED, (int[]){0, 0, 13, 13, 1, 1, 13, 13}); return 0; }
    if (IS("shared_rights_rw")) { rights(O_RDWR, MAP_SHARED, (int[]){0, 0, 0, 0, 1, 1, 1, 1}); return 0; }
    if (IS("write_only")) {
        fd = opened(seed, O_WRONLY);
        want("private, no rights", mapped(0, SIZE, 0, MAP_PRIVATE, fd, 0), 0);
        want("shared, no rights", mapped(0, SIZE, 0, MAP_SHARED, fd, 0), 0);
        m = map;
        for (int prot = 1; prot < 8; prot++) {
            want("private", mapped(0, SIZE, prot, MAP_PRIVATE, fd, 0), 13);
            want("shared", mapped(0, SIZE, prot, MAP_SHARED, fd, 0), 13);
        }
        want("raise to 2", code(mprotect(m, SIZE, 2)), 0);
        want("raise to 3", code(mprotect(m, SIZE, 3)), 0);
        return 0;
    }
    if (IS("extra_bits_private") || IS("extra_bits_refused")) {
        int ok = IS("extra_bits_private"), bits[] = {ok ? 0x20 : 0x4, ok ? 0x40 : 0x8, ok ? 0x40 : 0x800};
        fd = opened(seed, O_RDONLY);
        for (int i = 0; i < 3; i++) {
            want("private read with one more flag", mapped(0, SIZE, 1, MAP_PRIVATE | bits[i], fd, 0), ok ? 0 : 22);
            if (ok) want("mapped byte", map[0], 'a');
        }
        return 0;
    }
    if (IS("flag_bits")) {
        static const int bits[][2] = {{0x20, 0}, {0x40, 0}, {0x80, 0}, {0x100, 0}, {0x200, 0}, {0x400, 0},
            {0x4000, 0}, {0x40000, 0}, {0x2000, 1}, {0x8000, 12}, {0x80000, 22}};
        fd = opened(seed, O_RDWR);
        for (int i = 0; i < 11; i++) {
            char what[40];
            snprintf(what, sizeof what, "errno with flag 0x%x", bits[i][0]);
            want(what, mapped(0, SIZE, 3, MAP_SHARED | bits[i][0], fd, 0), bits[i][1]);
        }
        return 0;
    }
    if (IS("both_types")) {
        fd = opened(seed, O_RDWR);
        want("mmap", mapped(0, SIZE, 3, MAP_SHARED | MAP_PRIVATE, fd, 0), 0);
        map[0] = 90;
        want("byte in another open", now(0), 90);
        return 0;
    }
    if (IS("raise_denied")) {
        fd = opened(seed, O_RDONLY);
        want("shared", mapped(0, SIZE, 1, MAP_SHARED, fd, 0), 0);
        want("shared raise to 2", code(mprotect(map, SIZE, 2)), 13);
        want("shared raise to 3", code(mprotect(map, SIZE, 3)), 13);
        want("private", mapped(0, SIZE, 1, MAP_PRIVATE, fd, 0), 0);
        want("private raise to 3", code(mprotect(map, SIZE, 3)), 0);
        map[0] = 'Z';
        want("byte in the file", at(fd, 0), 'a');
        return 0;
    }
    if (IS("fixed_private") || IS("fixed_shared") || IS("private_hint") || IS("shared_hint")) {
        int fixed = !strncmp(name, "fixed", 5), type = strstr(name, "private") ? MAP_PRIVATE : MAP_SHARED;
        fd = opened(seed, O_RDONLY);
        char *hole = mmap(0, 8 * PAGE, 3, MAP_ANON | MAP_PRIVATE, -1, 0);
        must("hole", hole != MAP_FAILED);
        memset(hole, 'h', 8 * PAGE);
        if (!fixed) must("room", !munmap(hole + 2 * PAGE, 4 * PAGE));
        want("mmap", mapped(hole + 2 * PAGE, SIZE, 1, type | (fixed ? MAP_FIXED : 0), fd, 0), 0);
        want("distance to the address", map - (hole + 2 * PAGE), 0);
        want("page before", hole[2 * PAGE - 1], 'h');
        want("first byte", map[0], 'a');
        want("last byte", map[SIZE - 1], 'd');
        want("page after", hole[6 * PAGE], 'h');
        return 0;
    }
    if (IS("directory") || IS("directory_changed")) {
        char d[1100];
        snprintf(d, sizeof d, "%s.folder", other);
        must("mkdir", !mkdir(d, 0755));
        if (IS("directory_changed")) must("mkdir inside", !mkdir(strcat(d, "/one"), 0755));
        fd = opened(d, O_RDONLY);
        want("private", mapped(0, PAGE, 1, MAP_PRIVATE, fd, 0), 22);
        want("shared", mapped(0, PAGE, 1, MAP_SHARED, fd, 0), 22);
        return 0;
    }
    if (IS("locale")) {
        const char *l = setlocale(LC_ALL, "C.UTF-8");
        want("locale is set", l && !strcmp(l, "C.UTF-8"), 1);
        return 0;
    }
    if (IS("private_read")) {
        fd = opened(seed, O_RDONLY);
        want("mmap", mapped(0, SIZE, 1, MAP_PRIVATE, fd, 0), 0);
        want("last byte", map[SIZE - 1], 'd');
        return 0;
    }
    if (IS("private_final")) {
        fd = opened(seed, O_RDWR);
        want("mmap", mapped(0, SIZE, 3, MAP_PRIVATE, fd, 0), 0);
        map[0] = 86;
        want("own byte", map[0], 86);
        want("byte in the file", at(fd, 0), 'a');
        want("munmap", munmap(map, SIZE), 0);
        want("byte in the file after unmap", now(0), 'a');
        return 0;
    }
    if (IS("private_none_raised")) {
        fd = opened(seed, O_RDWR);
        want("mmap", mapped(0, SIZE, 0, MAP_PRIVATE, fd, 0), 0);
        put(fd, "12", 0);
        put(fd, "34", PAGE);
        want("raise to 1", code(mprotect(map, SIZE, 1)), 0);
        want("mapped page 0", map[0], 'a');
        want("mapped page 1", map[PAGE], 'b');
        want("file page 0", at(fd, 0), '1');
        return 0;
    }
    if (IS("private_fork")) {
        fd = opened(seed, O_RDWR);
        want("mmap", mapped(0, SIZE, 3, MAP_PRIVATE, fd, 0), 0);
        map[0] = 80;
        if (!(p = forked())) {
            want("byte from the parent", map[0], 80);
            map[0] = map[PAGE] = 67;
            tell(up[1]);
            hear(down[0]);
            want("child page 1", map[PAGE], 67);
            _exit(0);
        }
        hear(up[0]);
        want("parent page 0", map[0], 80);
        want("parent page 1", map[PAGE], 'b');
        tell(down[1]);
        want("child status", ended(p), 0);
        want("file page 0", now(0), 'a');
        return 0;
    }
    if (IS("lower_private") || IS("lower_shared") || IS("past_end")) {
        fd = opened(seed, O_RDWR);
        if (!(p = forked())) {
            if (IS("past_end")) {
                want("mmap", mapped(0, 5 * PAGE, 3, MAP_SHARED, fd, 0), 0);
                map[2 * PAGE] = 76;
                SAY("%s last page %d then page 4\n", name, map[2 * PAGE]);
                _exit(((volatile char *)map)[4 * PAGE]);
            }
            want("mmap", mapped(0, SIZE, 3, IS("lower_shared") ? MAP_SHARED : MAP_PRIVATE, fd, 0), 0);
            map[0] = 76;
            want("lower", code(mprotect(map, SIZE, 1)), 0);
            SAY("%s lowered %d then stores\n", name, map[0]);
            *(volatile char *)map = 'x';
            _exit(0);
        }
        want("child signal", signal_of(ended(p)), SIGBUS);
        want("byte in the file", now(IS("past_end") ? 2 * PAGE : 0), IS("lower_shared") || IS("past_end") ? 76 : IS("past_end") ? 'c' : 'a');
        return 0;
    }
    if (IS("read_changed") || IS("read_new")) {
        /* `read_new` maps a file that this program made. */
        const char *file = IS("read_new") ? other : seed;
        two = opened(file, IS("read_new") ? O_RDWR | O_CREAT | O_EXCL : O_RDWR);
        if (IS("read_new")) {
            put(two, "bb", PAGE);
            put(two, "dd", SIZE - 2);
        }
        put(two, "12", 0);
        if (IS("read_changed")) put(two, "34", PAGE);
        put(two, "56", 2 * PAGE);
        fd = opened(file, O_RDONLY);
        want("mmap", mapped(0, SIZE, 1, MAP_SHARED, fd, 0), 0);
        want("page 0", map[0], '1');
        want("page 1", map[PAGE], IS("read_changed") ? '3' : 'b');
        want("page 2", map[2 * PAGE + 1], '6');
        want("tail", map[SIZE - 1], 'd');
        return 0;
    }
    if (IS("read_then_write") || IS("fork_then_write") || IS("unmap_then_write")) {
        fd = opened(seed, O_RDONLY);
        want("mmap", mapped(0, SIZE, 1, MAP_SHARED, fd, 0), 0);
        want("before", map[0], 'a');
        p = 0;
        if (IS("fork_then_write") && !(p = forked())) {
            want("child before", map[0], 'a');
            tell(up[1]);
            hear(down[0]);
            want("child after", map[0], '1');
            _exit(0);
        }
        if (p) hear(up[0]);
        if (IS("unmap_then_write")) want("munmap", munmap(map, SIZE), 0);
        put(opened(seed, O_RDWR), "12", 0);
        if (p) { tell(down[1]); want("child status", ended(p), 0); }
        if (!IS("unmap_then_write")) want("after", map[1], '2');
        want("a new open", now(0), '1');
        return 0;
    }
    if (IS("shared_two")) {
        fd = opened(seed, O_RDWR);
        want("mmap", mapped(0, SIZE, 3, MAP_SHARED, fd, 0), 0);
        map[0] = 80;
        if (!(p = forked())) {
            want("child page 0", map[0], 80);
            map[PAGE] = 67;
            tell(up[1]);
            hear(down[0]);
            want("child after the write", map[0], '1');
            _exit(0);
        }
        hear(up[0]);
        want("parent page 1", map[PAGE], 67);
        put(fd, "12", 0);
        tell(down[1]);
        want("child status", ended(p), 0);
        return 0;
    }
    if (IS("store_exit") || IS("raise_exit")) {
        int raise = IS("raise_exit");
        fd = opened(seed, O_RDWR);
        want("mmap", mapped(0, SIZE, raise ? 1 : 3, MAP_SHARED, fd, 0), 0);
        if (raise) want("raise to 3", code(mprotect(map, SIZE, 3)), 0);
        map[0] = 82;
        map[PAGE] = 85;
        want("close", close(fd), 0);
        want("munmap", munmap(map, SIZE), 0);
        return 0;
    }
    if (IS("exec")) {
        struct stat s;
        fd = opened(seed, O_RDWR);
        want("mmap", mapped(0, SIZE, 3, MAP_SHARED, fd, 0), 0);
        map[0] = 88;
        struct proc_regionwithpathinfo r;
        must("region query", proc_pidinfo(getpid(), PROC_PIDREGIONPATHINFO, (unsigned long long)map, &r, sizeof r) > 0);
        s.st_ino = r.prp_vip.vip_vi.vi_stat.vst_ino;
        s.st_dev = (dev_t)r.prp_vip.vip_vi.vi_stat.vst_dev;
        want("the range is the file", holds(&s, (unsigned long long)map), 1);
        char ino[32], dev[32];
        snprintf(ino, sizeof ino, "%llu", (unsigned long long)s.st_ino);
        snprintf(dev, sizeof dev, "%d", (int)s.st_dev);
        execl(self, self, "exec_after", seed, other, ino, dev, (char *)0);
        must("exec", 0);
    }
    if (IS("msync_reader") || IS("msync_page")) {
        int page = IS("msync_page");
        fd = opened(seed, O_RDWR);
        want("mmap", mapped(0, SIZE, 3, MAP_SHARED, fd, 0), 0);
        map[0] = 87;
        if (page) map[PAGE] = 89;
        want("msync", code(msync(map + page * PAGE, PAGE, MS_SYNC)), 0);
        want("the synced page", now(page * PAGE), page ? 89 : 87);
        tell(1);
        hear(0);
        return 0;
    }
    if (IS("fsync_other")) {
        fd = opened(seed, O_RDWR);
        two = opened(seed, O_RDWR);
        want("mmap", mapped(0, SIZE, 3, MAP_SHARED, fd, 0), 0);
        map[PAGE] = 70;
        want("fsync", code(fsync(two)), 0);
        want("page 0", at(two, 0), 'a');
        want("page 1", at(two, PAGE), 70);
        tell(1);
        hear(0);
        return 0;
    }
    if (IS("msync_flags")) {
        static const int flags[][2] = {{0, 0}, {1, 0}, {2, 0}, {3, 0}, {4, 0}, {8, 0}, {16, 0}, {18, 0}, {32, 0}, {17, 22}};
        fd = opened(seed, O_RDWR);
        want("mmap", mapped(0, SIZE, 3, MAP_SHARED, fd, 0), 0);
        for (int i = 0; i < 10; i++) {
            char what[40];
            snprintf(what, sizeof what, "msync with flags %d", flags[i][0]);
            want(what, code(msync(map, PAGE, flags[i][0])), flags[i][1]);
        }
        want("msync at an odd address", code(msync(map + 1, PAGE, MS_SYNC)), 22);
        must("hole", !munmap(map + PAGE, PAGE));
        want("msync over a hole", code(msync(map, 3 * PAGE, MS_SYNC)), 12);
        return 0;
    }
    if (IS("same_page_store_first") || IS("same_page_write_first")) {
        int first = IS("same_page_store_first");
        fd = opened(seed, O_RDWR);
        want("mmap", mapped(0, SIZE, 3, MAP_SHARED, fd, 0), 0);
        if (first) map[100] = 77;
        put(fd, "12", 0);
        if (!first) map[100] = 77;
        want("page 0", map[1], '2');
        want("byte 100", at(fd, 100), 77);
        return 0;
    }
    if (IS("length")) {
        fd = opened(seed, O_RDWR);
        want("mmap", mapped(0, SIZE, 3, MAP_SHARED, fd, 0), 0);
        map[100] = 77;
        want("shrink", code(ftruncate(fd, 50)), 0);
        want("extend", code(ftruncate(fd, SIZE)), 0);
        want("byte 100 after shrink and extend", map[100], 0);
        want("page 1 after shrink and extend", map[PAGE], 0);
        map[100] = 77;
        two = opened(seed, O_WRONLY | O_APPEND);
        want("append", write(two, "ee", 2), 2);
        want("size", lseek(fd, 0, SEEK_END), SIZE + 2);
        want("byte 100 after an append", at(fd, 100), 77);
        want("appended byte in the mapping", map[SIZE + 1], 'e');
        return 0;
    }
    if (IS("ranges")) {
        fd = opened(seed, O_RDWR);
        want("mmap", mapped(0, SIZE, 3, MAP_SHARED, fd, 0), 0);
        map[0] = 65;
        map[PAGE] = 66;
        map[2 * PAGE] = 67;
        want("unmap page 0", munmap(map, PAGE), 0);
        want("lower page 1", code(mprotect(map + PAGE, PAGE, 1)), 0);
        for (int i = 0; i < 3; i++) want("file", now(i * PAGE), 65 + i);
        return 0;
    }
    if (strstr(name, "zero_") == name || strstr(name, "unaligned_") == name) {
        int zero = name[0] == 'z', type = strstr(name, "private") ? MAP_PRIVATE : MAP_SHARED;
        fd = opened(seed, O_RDONLY);
        want("errno", mapped(0, zero ? 0 : PAGE, 1, type, fd, zero ? 0 : 1), 22);
        return 0;
    }
    if (IS("full_shared_read") || IS("full_private_read")) {
        struct rlimit l;
        fd = opened(seed, O_RDONLY);
        must("getrlimit", !getrlimit(RLIMIT_NOFILE, &l));
        fill(32, l.rlim_max);
        want("mmap", mapped(0, SIZE, 1, IS("full_shared_read") ? MAP_SHARED : MAP_PRIVATE, fd, 0), 0);
        want("last byte", map[SIZE - 1], 'd');
        return 0;
    }
    if (IS("hard_limit")) {
        fd = opened(seed, O_RDONLY);
        two = opened(seed, O_RDWR);
        put(two, "12", 0);
        fill(32, 32);
        want("length 0", mapped(0, 0, 1, MAP_PRIVATE, fd, 0), 22);
        want("offset 1", mapped(0, PAGE, 1, MAP_PRIVATE, fd, 1), 22);
        want("length 0, executable", mapped(0, 0, 5, MAP_PRIVATE, fd, 0), 22);
        want("offset 1, executable", mapped(0, PAGE, 5, MAP_PRIVATE, fd, 1), 22);
        want("write only rights", mapped(0, PAGE, 2, MAP_SHARED, fd, 0), 13);
        want("private read", mapped(0, SIZE, 1, MAP_PRIVATE, fd, 0), 0);
        want("private byte", map[0], '1');
        want("shared read", mapped(0, SIZE, 1, MAP_SHARED, fd, 0), 0);
        want("shared byte", map[SIZE - 1], 'd');
        char *hole = mmap(0, 8 * PAGE, 3, MAP_ANON | MAP_PRIVATE, -1, 0);
        must("hole", hole != MAP_FAILED);
        memset(hole, 'h', 8 * PAGE);
        want("fixed", mapped(hole + 2 * PAGE, SIZE, 1, MAP_SHARED | MAP_FIXED, fd, 0), 0);
        want("page before", hole[2 * PAGE - 1], 'h');
        want("page after", hole[6 * PAGE], 'h');
        put(two, "34", PAGE);
        want("a later write", map[PAGE], '3');
        return 0;
    }
    if (IS("move_holders")) {
        fd = opened(seed, O_RDONLY);
        want("mmap", mapped(0, SIZE, 1, MAP_SHARED, fd, 0), 0);
        m = map;
        want("second mmap", mapped(0, PAGE, 1, MAP_SHARED, fd, PAGE), 0);
        pid_t kids[2];
        int ends[2];
        for (int i = 0; i < 2; i++) {
            if (!(kids[i] = forked())) {
                want("child page 1", map[0], 'b');
                tell(up[1]);
                hear(down[0]);
                want("child page 0", m[0], '1');
                want("child page 1 through both", m[PAGE] * 256 + map[0], '3' * 257);
                _exit(0);
            }
            hear(up[0]);
            ends[i] = down[1];
        }
        two = opened(seed, O_RDWR);
        put(two, "12", 0);
        put(two, "34", PAGE);
        want("page 0", m[1], '2');
        want("page 1 through both", m[PAGE] * 256 + map[0], '3' * 257);
        for (int i = 0; i < 2; i++) { tell(ends[i]); want("child status", ended(kids[i]), 0); }
        return 0;
    }
    if (IS("parked_wait")) {
        struct sigaction a = {.sa_handler = count, .sa_flags = SA_RESTART};
        pthread_t t;
        must("handler", !sigaction(SIGCHLD, &a, 0));
        fd = opened(seed, O_RDWR);
        /* The child ends while this process has a loan open and the wait is parked. */
        int ends[2];
        waiter = common();
        must("pipe", !pipe(ends));
        if (routed() && (p = mapper())) {
            hold_in_loan();
            while (waiter->on < 2) {
                release();
                hold_in_loan();
            }
            want("the wait is parked", stands_in_wait(thread_of(held, waiter->id)), 1);
            tell(ends[1]);
            struct proc_bsdinfo info;
            while (proc_pidinfo(waiter->child, PROC_PIDTBSDINFO, 1, &info, sizeof info) > 0 &&
                   info.pbi_status != SZOMB) {}
            SAY("parked_wait child ended inside a loan\n");
            waiter->over = 1;
            release();
            want("the program that maps", exit_of(ended(p)), 0);
            return 0;
        }
        handled = 0;
        if (!(p = forked())) { hear(ends[0]); _exit(7); }
        waiter->child = p;
        must("thread", !pthread_create(&t, 0, waits, 0));
        while (!waiter->on) {}
        while (!stands_in_wait(thread_of(mach_task_self(), waiter->id))) {}
        waiter->on = 2;
        for (int i = 0; i < 60 || (routed() && !waiter->over); i++) {
            want("mmap", mapped(0, SIZE, 3, MAP_SHARED, fd, 0), 0);
            map[0] = 'A' + i % 26;
            want("munmap", munmap(map, SIZE), 0);
            if (i == 30 && !routed()) tell(ends[1]);
        }
        put(fd, "ZZ", 0);
        must("join", !pthread_join(t, 0));
        want("the wait's child", waiter->got, waiter->child);
        want("its status", WEXITSTATUS(waiter->status), 7);
        want("handler calls", handled, 1);
        return 0;
    }
    if (IS("signal_in_loan") || IS("signal_ends_in_loan")) {
        /* The second: SIGUSR2 is ignored, and SIGUSR1 ends the program after that. */
        int ends = IS("signal_ends_in_loan");
        pthread_t t[2];
        sigset_t set;
        struct sigaction a = {.sa_handler = calls, .sa_flags = SA_RESTART};
        fd = opened(seed, O_RDONLY);
        signals = common();
        /* The first process keeps the mapping thread inside a loan. One thread sleeps in `pause`
         * and one in `sigwait`, and each takes its signal there. */
        if (routed() && (p = mapper())) {
            do hold_in_loan();
            while (signals->on < 3 && (release(), 1));
            thread_act_t maps = thread_of(held, signals->maps);
            must("keep the mapping thread", !thread_suspend(maps));
            for (int k = 0; k < 2; k++) {
                int i = ends ? !k : k;
                thread_act_t sleeps = thread_of(held, signals->id[i]);
                long before = spent(sleeps), after;
                int in_call = before >= 0;
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
                /* `kill` is not allowed here. This is what `pthread_kill` does, with the port. */
                int sent = in_call && !syscall(SYS___pthread_kill, sleeps, i ? SIGUSR2 : SIGUSR1);
#pragma clang diagnostic pop
                if (!k) release();
                /* A program that ended, for whatever reason, must not keep a thread held. */
                while (sent && (after = spent(sleeps)) >= -1 && (after < 0 || after == before)) {}
                if (!sent || after < -1 || signals->handled) thread_resume(maps);
                want("asleep and sent", in_call + sent, 2);
                want("the program lives", after >= 0, 1);
                want("handler calls inside a loan", signals->handled, 0);
            }
            SAY("%s both taken inside a loan\n", name);
            signals->over = 1;
            must("let it map", !thread_resume(maps));
            int status = ended(p);
            want("the signal that ended it", signal_of(status), ends ? SIGUSR1 : 0);
            want("the program that maps", ends ? 0 : exit_of(status), 0);
            return 0;
        }
        if (ends && !routed() && (p = forked())) {
            want("the signal that ended it", signal_of(ended(p)), SIGUSR1);
            return 0;
        }
        must("handler", ends ? signal(SIGUSR2, SIG_IGN) != SIG_ERR : !sigaction(SIGUSR1, &a, 0));
        sigemptyset(&set);
        sigaddset(&set, SIGUSR1);
        sigaddset(&set, SIGUSR2);
        must("mask", !pthread_sigmask(SIG_BLOCK, &set, 0));
        pthread_threadid_np(0, &signals->maps);
        must("thread", !pthread_create(&t[0], 0, pauses, 0));
        must("thread", !pthread_create(&t[1], 0, ends ? ignores : takes, 0));
        while (signals->on < 2) {}
        while (!stands_in(thread_of(mach_task_self(), signals->id[0]), "sigsuspend")) {}
        while (!stands_in(thread_of(mach_task_self(), signals->id[1]), ends ? "sigsuspend" : "sigwait")) {}
        signals->on++;
        for (int i = 0; i < 60 || (routed() && !signals->over); i++) {
            want("mmap", mapped(0, SIZE, 1, MAP_PRIVATE, fd, 0), 0);
            want("byte", map[PAGE], 'b');
            want("munmap", munmap(map, SIZE), 0);
            if (i == 30 && !routed()) {
                must("signal", !pthread_kill(t[1], SIGUSR2));
                must("signal", !pthread_kill(t[0], SIGUSR1));
            }
        }
        must("join", !pthread_join(t[0], 0) && !pthread_join(t[1], 0));
        want("errno of pause", signals->paused, EINTR);
        want("handler calls", signals->handled, 1);
        want("the signal of sigwait", signals->got, SIGUSR2);
        return 0;
    }
    if (IS("second_thread")) {
        pthread_t t;
        fd = opened(seed, O_RDWR);
        int spare[2];
        watch = common();
        /* The first process keeps the mapping thread inside a loan and lets the program run:
         * the other thread, which never waits for anything, must be held by umbra then. */
        if (routed() && (p = mapper())) {
            do hold_in_loan();
            while (!watch->on && (release(), 1));
            thread_act_t maps = thread_of(held, watch->maps), looks = thread_of(held, watch->id);
            must("keep the mapping thread", !thread_suspend(maps));
            long before = watch->rounds;
            release();
            while (!basics(looks).suspend_count) want("rounds inside a loan", watch->rounds, before);
            want("rounds inside a loan", watch->rounds, before);
            SAY("second_thread held inside a loan\n");
            watch->over = 1;
            must("let it map", !thread_resume(maps));
            want("the program that maps", exit_of(ended(p)), 0);
            return 0;
        }
        /* The lowest free number: a file that is lent to map gets it for a moment. */
        must("pipe", !pipe(spare));
        watch->first = spare[0];
        close(spare[0]);
        close(spare[1]);
        pthread_threadid_np(0, &watch->maps);
        must("thread", !pthread_create(&t, 0, watches, 0));
        while (!watch->on) {}
        for (int i = 0; i < 60 || (routed() && !watch->over); i++) {
            want("mmap", mapped(0, SIZE, 3, MAP_SHARED, fd, 0), 0);
            map[0] = 'A' + i % 26;
            want("msync", code(msync(map, PAGE, MS_SYNC)), 0);
            want("munmap", munmap(map, SIZE), 0);
            long before = watch->rounds;
            while (watch->rounds < before + 2) {}
        }
        put(fd, "ZZ", 0);
        watch->stop = 1;
        must("join", !pthread_join(t, 0));
        want("numbers the second thread saw", watch->seen, 0);
        return 0;
    }
    if (IS("private_outside")) {
        /* Between the loan and the mapping, this run changes the file first and another
         * program changes the host file then. The mapping must be the run's file. */
        atomic_int *over = common();
        fd = opened(seed, O_RDONLY);
        if (!routed()) {
            put(opened(seed, O_RDWR), "12", 0);
            want("mmap", mapped(0, SIZE, 1, MAP_PRIVATE, fd, 0), 0);
        } else {
            if ((p = mapper())) {
                hold_in_loan();
                put(opened(seed, O_RDWR), "12", 0);
                tell(1);
                hear(0);
                SAY("private_outside changed inside a loan\n");
                *over = 1;
                release();
                want("the program that maps", exit_of(ended(p)), 0);
                return 0;
            }
            for (;;) {
                want("mmap", mapped(0, SIZE, 1, MAP_PRIVATE, fd, 0), 0);
                if (*over) break;
                want("munmap", munmap(map, SIZE), 0);
            }
        }
        want("page 1, which the run never changed", map[PAGE], 'b');
        want("page 0", map[0], '1');
        return 0;
    }
    /* More files than umbra may have open, one at a time, while one mapping lives on.
     * Private reads of new files, shared stores to new files, first changes of host files. */
    if (IS("many_moves") || IS("many_reads") || IS("many_stores")) {
        char path[1100];
        fd = opened(seed, O_RDWR);
        want("mmap", mapped(0, SIZE, 3, MAP_SHARED, fd, 0), 0);
        m = map;
        m[0] = 'K';
        for (int i = 0; i < 280; i++) {
            char byte = 'A' + i % 26;
            snprintf(path, sizeof path, "%s.%d", seed, i);
            two = opened(path, IS("many_moves") ? O_RDONLY : O_RDWR | O_CREAT);
            if (!IS("many_moves")) want("write", write(two, &byte, 1), 1);
            int errors = mapped(0, 1, IS("many_stores") ? 3 : 1, IS("many_reads") ? MAP_PRIVATE : MAP_SHARED, two, 0);
            want("mmap of the next file", errors, 0);
            want("its byte", map[0], IS("many_moves") ? 'h' : byte);
            if (IS("many_stores")) map[0] = 's';
            if (IS("many_moves")) {
                int w = opened(path, O_RDWR);
                want("first change", pwrite(w, &byte, 1, 0), 1);
                want("the change in the mapping", map[0], byte);
                close(w);
            }
            want("munmap", munmap(map, 1), 0);
            close(two);
        }
        want("the mapping that lives on", m[0] * 256 + m[PAGE], 'K' * 256 + 'b');
        return 0;
    }
    if (IS("refused_invalid")) {
        /* A file with two names. Calls that are not valid get the kernel's answer. */
        fd = opened(seed, O_RDWR);
        for (int prot = 0; prot < 8; prot++) {
            want("length 0", mapped(0, 0, prot, MAP_SHARED, fd, 0), 22);
            want("offset 1", mapped(0, PAGE, prot, MAP_SHARED, fd, 1), 22);
            want("address 1", mapped((void *)1, PAGE, prot, MAP_SHARED | MAP_FIXED, fd, 0), 22);
            want("length 0, more flags", mapped(0, 0, prot, MAP_SHARED | 0x20000, fd, 0), 22);
        }
        for (int prot = 0; prot < 4; prot++)
            want("address 0", mapped(0, PAGE, prot, MAP_SHARED | MAP_FIXED, fd, 0), 12);
        return 0;
    }
    if (IS("failed_map")) {
        /* A call that failed mapped nothing, so a change of this file with two names is an
         * ordinary one. */
        fd = opened(seed, O_RDONLY);
        want("length 0", mapped(0, 0, 1, MAP_SHARED, fd, 0), 22);
        want("write without the right", mapped(0, PAGE, 3, MAP_SHARED, fd, 0), 13);
        put(opened(seed, O_RDWR), "12", 0);
        want("the change", at(fd, 0), '1');
        return 0;
    }
    if (IS("failed_writable")) {
        /* Calls that are not valid for any file, on a descriptor that can write. */
        fd = opened(seed, O_RDWR);
        want("length 0", mapped(0, 0, 3, MAP_SHARED, fd, 0), 22);
        want("offset 1", mapped(0, PAGE, 3, MAP_SHARED, fd, 1), 22);
        want("address 1", mapped((void *)1, PAGE, 3, MAP_SHARED | MAP_FIXED, fd, 0), 22);
        return 0;
    }
    if (IS("hard_limit_invalid")) {
        fd = opened(seed, O_RDONLY);
        two = opened(seed, O_RDWR);
        put(two, "12", 0);
        fill(32, 32);
        static const int more[] = {0, 0x2000, 0x4000, 0x20000, 0x40000, 0x80000};
        for (int type = MAP_SHARED; type <= MAP_PRIVATE; type++)
            for (int prot = 4; prot < 6; prot++)
                for (unsigned i = 0; i < sizeof more / sizeof *more; i++) {
                    int f = type | more[i];
                    want("length 0", mapped(0, 0, prot, f, fd, 0), 22);
                    want("offset 1", mapped(0, PAGE, prot, f, fd, 1), 22);
                    want("address 1", mapped((void *)1, PAGE, prot, f | MAP_FIXED, fd, 0), 22);
                }
        want("shared store right", mapped(0, PAGE, 6, MAP_SHARED, fd, 0), 13);
        /* A flag that is not valid, or the missing store right, with a flag for code. */
        static const int high[] = {0x20000, 0x80000};
        for (unsigned i = 0; i < 2; i++) {
            want("private, flag 4", mapped(0, PAGE, 5, MAP_PRIVATE | 4 | high[i], fd, 0), 22);
            want("shared, flag 4", mapped(0, PAGE, 6, MAP_SHARED | 4 | high[i], fd, 0), 22);
        }
        want("the store right first", mapped(0, PAGE, 6, MAP_SHARED | 0x20000, fd, 0), 13);
        return 0;
    }
    if (IS("port_names")) {
        static mach_port_t some[1000];
        for (int i = 0; i < 2000; i++) {
            mach_port_t *port = &some[i % 1000], self_ = mach_task_self();
            if (i >= 1000)
                must("release", !mach_port_mod_refs(self_, *port, MACH_PORT_RIGHT_RECEIVE, -1));
            must("port", !mach_port_allocate(self_, MACH_PORT_RIGHT_RECEIVE, port));
        }
        must("slot in use", taken());
        SAY("port_names has the slot in use\n");
        each_kind("mmap", 'P');
        return 0;
    }
    if (IS("many_threads")) {
        static pthread_t threads[1000];
        pthread_t last;
        int n = 0;
        /* Threads come and go first, as in any program with a pool of them. */
        for (; n < 300; n++) must("thread", !pthread_create(&threads[n], 0, stands, 0));
        pthread_mutex_lock(&crowd.lock);
        while (crowd.on < n) pthread_cond_wait(&crowd.wake, &crowd.lock);
        crowd.stop = 1;
        pthread_cond_broadcast(&crowd.wake);
        pthread_mutex_unlock(&crowd.lock);
        while (n) must("join", !pthread_join(threads[--n], 0));
        crowd.on = crowd.stop = 0;
        while (n < 1000 && !taken()) {
            must("thread", !pthread_create(&threads[n++], 0, stands, 0));
            pthread_mutex_lock(&crowd.lock);
            while (crowd.on < n) pthread_cond_wait(&crowd.wake, &crowd.lock);
            pthread_mutex_unlock(&crowd.lock);
        }
        must("slot in use", taken());
        SAY("many_threads has the slot in use\n");
        each_kind("mmap", 'M');
        must("thread", !pthread_create(&last, 0, maps_too, "L"));
        must("join", !pthread_join(last, 0));
        pthread_mutex_lock(&crowd.lock);
        crowd.stop = 1;
        pthread_cond_broadcast(&crowd.wake);
        pthread_mutex_unlock(&crowd.lock);
        while (n) must("join", !pthread_join(threads[--n], 0));
        return 0;
    }
    if (IS("no_room")) {
        fd = opened(seed, O_RDWR);
        want("extend", code(ftruncate(fd, 32L << 20)), 0);
        want("plain private read", mapped(0, SIZE, 1, MAP_PRIVATE, fd, 0), 0);
        want("its bytes", map[2 * PAGE], 'c');
        want("unaligned", mapped(0, SIZE, 3, MAP_SHARED, fd, 1), 22);
        SAY("no_room lets a plain read work\n");
        want("shared", mapped(0, SIZE, 3, MAP_SHARED, fd, 0), 0);
        return 0;
    }
    if (IS("script_marker")) {
        fd = opened(seed, O_RDWR);
        static const char script[] = "#!/bin/sh\nexit 23\n#";
        want("mmap", mapped(0, SIZE, 3, MAP_SHARED, fd, 0), 0);
        memcpy(map, script, sizeof script - 1);
        map[sizeof script - 1] = '\n';
        want("shorten", code(ftruncate(fd, sizeof script)), 0);
        want("mode", code(fchmod(fd, 0755)), 0);
        if (!(p = fork())) { execl(seed, seed, (char *)0); _exit(errno); }
        want("the script's exit", exit_of(ended(p)), 23);
        return 0;
    }
    if (IS("truncating_open")) {
        fd = opened(seed, O_RDWR);
        want("mmap", mapped(0, SIZE, 3, MAP_SHARED, fd, 0), 0);
        map[PAGE] = 'X';
        two = opened(seed, O_WRONLY | O_TRUNC);
        want("write", write(two, "zz", 2), 2);
        want("size", lseek(fd, 0, SEEK_END), 2);
        want("first byte", map[0], 'z');
        return 0;
    }
    if (IS("several_names")) {
        fd = opened(seed, O_RDWR);
        want("mmap", mapped(0, SIZE, 3, MAP_SHARED, fd, 0), 0);
        map[0] = 'N';
        want("the other name", at(opened(other, O_RDONLY), 0), 'N');
        return 0;
    }
    /* A helper outside changes the file between the two signals, before or after this program's own change. */
    if (!strncmp(name, "outside_", 8)) {
        int after = IS("outside_after"), own = !IS("outside_unchanged");
        fd = opened(seed, O_RDONLY);
        want("mmap", mapped(0, SIZE, 1, MAP_SHARED, fd, 0), 0);
        want("before", map[PAGE], 'b');
        if (after) put(opened(seed, O_RDWR), "12", 0);
        tell(1);
        hear(0);
        if (own && !after) put(opened(seed, O_RDWR), "12", 0);
        /* Natively both files are one. Under umbra a file the run has changed is the run's own. */
        long shown = after && getenv("UMBRA_MAPPING_ROUTED") ? 'b' : 'O';
        want("the outside change, mapped", map[PAGE], shown);
        want("the outside change, read", now(PAGE), shown);
        return 0;
    }
    SAY("%s: unknown case\n", name);
    return 86;
}

int main(int argc, char **argv) {
    if (argc < 4) return 64;
    self = argv[0];
    name = argv[1];
    seed = argv[2];
    other = argv[argc - 1];
    if (IS("exec_after")) {
        struct stat s;
        s.st_ino = strtoull(argv[4], 0, 10);
        s.st_dev = (dev_t)atoi(argv[5]);
        want("ranges of the old file", holds(&s, 0), 0);
        want("byte 0", now(0), 88);
        SAY("exec finished\n");
        return 0;
    }
    int r = run();
    if (!r) SAY("%s finished\n", name);
    return r;
}
