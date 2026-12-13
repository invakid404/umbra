// Run beside the CLI or, with no command, inside the platform provider's group.
#include <sys/types.h>
#include <sys/sysctl.h>
#include <sys/wait.h>
#include <sys/ioctl.h>
#include <util.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#ifndef FORK_PEER
#define FORK_PEER fork
#endif

static volatile sig_atomic_t hup, cont;
static void record(int sig) {
    if (sig == SIGHUP) ++hup;
    if (sig == SIGCONT) ++cont;
}

static pid_t collect(pid_t pid, int *status, int flags) {
    pid_t got;
    do {
        got = waitpid(pid, status, flags);
    } while (got < 0 && errno == EINTR);
    return got;
}

// Only the observer holds the write end of the lifetime pipe. This owner
// has no alarm and survives observer exit, including SIGALRM and SIGPIPE.
static int own_peer(int ready, int lifetime) {
    signal(SIGPIPE, SIG_IGN);
    signal(SIGHUP, SIG_IGN);
    pid_t peer = FORK_PEER();
    if (peer < 0) return 54;
    if (!peer) {
        close(ready);
        close(lifetime);
        raise(SIGSTOP);
        _exit(0);
    }
    int status;
    pid_t got = collect(peer, &status, WUNTRACED);
    if (got != peer || !WIFSTOPPED(status)) return 55;
    int ok = write(ready, &peer, sizeof peer) == sizeof peer;
    close(ready);
    if (ok) {
        char unused;
        ssize_t n;
        do {
            n = read(lifetime, &unused, 1);
        } while (n < 0 && errno == EINTR);
        ok = n == 0;
    }
    if (kill(peer, SIGCONT) && errno != ESRCH) {
        kill(peer, SIGKILL);
        ok = 0;
    }
    return collect(peer, &status, 0) == peer && status == 0 && ok ? 0 : 55;
}

static int jobs(int group, int peer) {
    struct kinfo_proc rows[256];
    size_t n = sizeof rows;
    int mib[] = {CTL_KERN, KERN_PROC, KERN_PROC_PGRP, group};
    if (sysctl(mib, 4, rows, &n, NULL, 0)) return -1;
    int count = -1, stopped = 0;
    for (size_t i = 0; i < n / sizeof(*rows); ++i) {
        if (rows[i].kp_eproc.e_pgid != group) continue;
        int value = rows[i].kp_eproc.e_jobc;
        if (count >= 0 && value != count) return -1;
        count = value;
        if (rows[i].kp_proc.p_pid == peer && rows[i].kp_proc.p_stat == SSTOP) stopped = 1;
    }
    return stopped ? count : -1;
}

int main(int argc, char **argv) {
    alarm(30);
    int inside = argc == 2;
    if (!inside) {
        if (!strcmp(argv[2], "terminal")) {
            int master, slave, gate[2];
            if (openpty(&master, &slave, NULL, NULL, NULL) || setsid() < 0 ||
                ioctl(slave, TIOCSCTTY, 0) || pipe(gate)) return 50;
            // Stay alive in the leader's group. This parent supplies a positive
            // job count for the separate foreground group under observation.
            pid_t foreground = fork();
            if (foreground < 0) return 50;
            if (foreground) {
                close(gate[0]);
                if (setpgid(foreground, foreground) || tcsetpgrp(slave, foreground) ||
                    write(gate[1], "G", 1) != 1) return 50;
                int result;
                if (waitpid(foreground, &result, 0) != foreground || !WIFEXITED(result)) return 50;
                return WEXITSTATUS(result);
            }
            close(gate[1]);
            char go;
            if (read(gate[0], &go, 1) != 1 || tcgetpgrp(slave) != getpgrp()) return 50;
            alarm(30);
        } else if (getsid(0) != 1 || setpgid(0, 0)) return 51;
    }
    FILE *log = fopen(argv[1], "w");
    if (!log) return 52;
    setbuf(log, NULL);
    signal(SIGHUP, record);
    signal(SIGCONT, record);
    sigset_t mask;
    sigemptyset(&mask);
    sigprocmask(SIG_SETMASK, &mask, NULL);
    raise(SIGHUP);
    raise(SIGCONT);
    if (hup != 1 || cont != 1) return 53;
    hup = cont = 0;
    int ready[2], lifetime[2];
    if (pipe(ready) || pipe(lifetime) || fcntl(lifetime[1], F_SETFD, FD_CLOEXEC)) return 54;
    pid_t owner = fork();
    if (owner < 0) return 54;
    if (!owner) {
        close(ready[0]);
        close(lifetime[1]);
        _exit(own_peer(ready[1], lifetime[0]));
    }
    close(ready[1]);
    close(lifetime[0]);
    pid_t peer;
    int status;
    ssize_t n;
    do {
        n = read(ready[0], &peer, sizeof peer);
    } while (n < 0 && errno == EINTR);
    close(ready[0]);
    if (n != sizeof peer) {
        close(lifetime[1]);
        collect(owner, &status, 0);
        return 55;
    }
    int group = getpgrp(), before = jobs(group, peer);
    fprintf(log, "session: group=%d sid=%d jobs=%d positive=1\n", group, getsid(0), before);
    pid_t cli = -1;
    if (inside) {
        puts("ready");
        fflush(stdout);
    } else {
        cli = fork();
        if (!cli) { close(lifetime[1]); execv(argv[3], argv + 3); _exit(56); }
    }
    int samples = 0, bad = before < 0 || (!inside && !before), code = 57;
    for (;;) {
        int count = jobs(group, peer);
        if (count < 0 || (before > 0 && !count)) ++bad;
        before = count;
        ++samples;
        struct pollfd p = {STDIN_FILENO, POLLIN, 0};
        if (inside) {
            if (poll(&p, 1, 2) > 0) { code = 0; break; }
        } else {
            if (cli < 0) break;
            pid_t done = waitpid(cli, &status, WNOHANG);
            if (done == cli) { if (WIFEXITED(status)) code = WEXITSTATUS(status); break; }
            if (done < 0 && errno != EINTR) break;
            poll(NULL, 0, 2);
        }
    }
    close(lifetime[1]);
    if (collect(owner, &status, 0) != owner || status) ++bad;
    fprintf(log, "session: samples=%d bad=%d hup=%d cont=%d\n", samples, bad, hup, cont);
    return code;
}
