// The outside driver alone writes stdin. A child cannot exit normally until
// the driver observes the saved wait(s) and releases it. Pipes inside this
// program separately require a sibling to make progress while a wait is parked.
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <spawn.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;
static pid_t (*stub)(pid_t, int *, int, struct rusage *);
static int ask[2], reply[2];
static pid_t child;
static const char *name;
static atomic_int finished, win, lose, poised;
static volatile sig_atomic_t caught;
static volatile const unsigned char *release_flag;
#define IS(x) (!strcmp(name, "mt_park_" #x))

static void handler(int signum) { caught += signum == SIGUSR1; }

static void put(const char *file) {
    int fd = open(file, O_WRONLY | O_CREAT | O_TRUNC, 0600);
    if (fd < 0 || write(fd, "ok", 2) != 2 || close(fd)) _exit(9);
}

static void *worker(void *unused) {
    (void)unused;
    struct rusage usage;
    memset(&usage, 0xa5, sizeof usage);
    int status = -1;
    int any = IS(any_refused) || IS(7_any) || IS(400_any);
    int pid = stub(any ? -1 : child, &status, 0, &usage);
    int err = errno;
    if (pid == child && status == 9472 && usage.ru_utime.tv_sec >= 0 &&
        usage.ru_utime.tv_usec >= 0 && usage.ru_utime.tv_usec < 1000000) {
        atomic_fetch_add(&win, 1);
    } else if (pid == -1 && err == ECHILD) {
        atomic_fetch_add(&lose, 1);
    } else {
        fprintf(stderr, "fork: bad answer %d %d %d\n", pid, status, err);
        _exit(10);
    }
    finished = 1;
    return NULL;
}

static void *writer(void *arg) {
    if (IS(stub_contention)) {
        poised = 1;
        while (poised == 1) {}
    }
    put(arg);
    return NULL;
}

static void *extra(void *unused) {
    (void)unused;
    char c;
    if (read(ask[0], &c, 1) != 1) _exit(15);
    if (finished) _exit(16);
    if (write(reply[1], "!", 1) != 1) _exit(17);
    return NULL;
}

static void child_work(const char *path, int many, int single) {
    char c;
    if (IS(child_first_call)) {
        put(path);
        if (write(ask[1], "c", 1) != 1) _exit(41);
    }
    if (release_flag) {
        while (!*release_flag) {}
    } else if (read(0, &c, 1) != 1) {
        _exit(3);
    }
    if (IS(opt_in_expiry)) {
        read(0, &c, 1);
        _exit(32);
    }
    if (single || IS(busy_wake) || IS(owner_loss)) _exit(37);
    for (int i = 0; i <= many; i++)
        if (write(ask[1], "?", 1) != 1) _exit(4);
    if (IS(quiesce_race) || IS(exit) || IS(exec)) _exit(37);
    for (int i = 0; i <= many; i++) {
        struct pollfd answer = {reply[0], POLLIN, 0};
        if (poll(&answer, 1, 4000) != 1) _exit(42);
        if (read(reply[0], &c, 1) != 1) _exit(5);
    }
    _exit(37);
}

static void sibling_work(const char *path) {
    char c;
    if (release_flag) {
        while (!*release_flag) {}
    }
    if (read(ask[0], &c, 1) != 1 || finished) _exit(14);
    pthread_t w;
    if (IS(mediated_sibling)) {
        if (pthread_create(&w, NULL, writer, (void *)path) || pthread_join(w, NULL)) _exit(34);
    }
    if (IS(edit) || IS(absorbed_signal) || IS(quiesce_race)) put(path);
    if (IS(stub_contention)) {
        char other[4096];
        snprintf(other, sizeof other, "%s.2", path);
        if (pthread_create(&w, NULL, writer, other)) _exit(35);
        while (!poised) {}
        poised = 2;
        put(path);
        if (pthread_join(w, NULL)) _exit(36);
    }
    if (IS(sigchld)) raise(SIGCHLD);
    if (IS(signal_resume)) {
        raise(SIGUSR1);
        if (caught != 1) _exit(19);
    }
    if (IS(exit)) _exit(0);
    if (IS(exec)) {
        execl("/usr/bin/true", "true", NULL);
        _exit(21);
    }
    if (IS(failed_exec)) execl("/missing-park-probe", "missing", NULL);
    fprintf(stderr, "fork: reply early=%d signal=%d\n", finished, caught);
    if (!IS(quiesce_race) && (finished || write(reply[1], "!", 1) != 1)) _exit(18);
}

int main(int argc, char **argv) {
    alarm(24);
    char c;
    if (argc == 4) {
        put(argv[2]);
        if (write(atoi(argv[3]), "s", 1) != 1) return 46;
        return read(0, &c, 1) == 1 ? 37 : 30;
    }
    if (argc != 3) return 1;
    name = argv[1];
    // Whole-tree quiesce can interrupt either process's blocking read.
    // Keep both in user space until the driver observes queued dispatch.
    if (IS(quiesce_before_ready)) {
        release_flag = mmap(NULL, 1, PROT_READ, MAP_SHARED, 0, 0);
        if (release_flag == MAP_FAILED) return 48;
    }
    const char *path = argv[2];
    stub = dlsym(RTLD_DEFAULT, "__wait4");
    if (IS(nocancel_refused) || strstr(name, "400")) stub = wait4;
    if (!stub) return 31;
    signal(SIGUSR1, handler);
    if (IS(busy_wake) || IS(owner_loss)) {
        sigset_t set;
        sigemptyset(&set);
        sigaddset(&set, SIGCHLD);
        if (pthread_sigmask(SIG_BLOCK, &set, NULL)) return 35;
    }
    int many = IS(many) ? 64 : 0;
    int single = IS(7_pid) || IS(400_pid) || IS(7_any) || IS(400_any);
    if (pipe(ask) || pipe(reply)) return 2;
    pthread_t threads[66];
    if (!strcmp(name, "mt_fork_refused")) {
        if (pthread_create(threads, NULL, extra, NULL)) return 36;
        fprintf(stderr, "fork: setup multithread fork\n");
        if (!fork()) _exit(38);
        return 39;
    }
    if (IS(spawn)) {
        pthread_t x;
        if (pthread_create(&x, NULL, extra, NULL)) return 32;
        char fd[24];
        snprintf(fd, sizeof fd, "%d", reply[1]);
        char *args[] = {argv[0], "child", argv[2], fd, NULL};
        if (posix_spawn(&child, argv[0], NULL, NULL, args, environ)) return 33;
        if (read(reply[0], &c, 1) != 1 || c != 's') return 47;
    } else {
        child = fork();
        if (child < 0) return 2;
        if (!child) child_work(path, many, single);
    }
    if (IS(child_first_call) && (read(ask[0], &c, 1) != 1 || c != 'c')) return 40;
    for (int i = 0; i < many; i++)
        if (pthread_create(threads + 2 + i, NULL, extra, NULL)) return 11;
    int count = IS(competing) ? 2 : 1;
    fprintf(stderr, "fork: setup child=%d siblings=%d\n", child, single ? 0 : many + 1);
    if (single) {
        worker(NULL);
    } else {
        for (int i = 0; i < count; i++)
            if (pthread_create(threads + i, NULL, worker, NULL)) return 12;
        if (IS(busy_wake) || IS(owner_loss) || IS(spawn)) {
            while (!finished) {}
        } else {
            sibling_work(path);
        }
        for (int i = 0; i < count; i++) pthread_join(threads[i], NULL);
        for (int i = 0; i < many; i++) pthread_join(threads[2 + i], NULL);
    }
    if (win != 1 || lose != count - 1 || stub(child, NULL, 0, NULL) != -1 || errno != ECHILD)
        return 20;
    fprintf(stderr, "fork: pid matched status=9472 usage written ECHILD losers=%d\n", lose);
    return 0;
}
