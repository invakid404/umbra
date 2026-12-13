// Run the observer with simulated children only. Force errors before and
// after sampling, with a CLI status the forced case would accept.
#include <sys/types.h>
#include <sys/event.h>
#include <sys/sysctl.h>
#include <sys/wait.h>
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

enum { OWNER = 101, CLI, PEER };
static int forks, pipes, writer, stage;
static int fake_pipe(int *fds) {
    int rc = pipe(fds);
    if (!rc && ++pipes == 2) writer = fds[1];
    return rc;
}
static int track_close(int fd) {
    if (fd == writer) {
        if (stage != 1) _exit(80);
        stage = 2;
    }
    return close(fd);
}
static pid_t fake_wait(pid_t pid, int *status, int flags) {
    if ((flags & ~WNOHANG) || !((pid == CLI && stage == 0) || (pid == OWNER && stage == 2))) _exit(81);
    ++stage;
    *status = pid == CLI ? 1 << 8 : 0;
    if (stage == 3) puts("session: collected CLI, closed writer, collected owner");
    return pid;
}
static int fake_jobs(struct kinfo_proc *row, size_t *size) {
    *size = sizeof *row;
    memset(row, 0, *size);
    row->kp_eproc.e_pgid = getpgrp();
    row->kp_eproc.e_jobc = 1;
    row->kp_proc.p_pid = PEER;
    row->kp_proc.p_stat = SSTOP;
    return 0;
}
static int fake_event(int registering) {
    if (registering && getenv("FAIL_READ")) return 0;
    errno = EIO;
    return -1;
}
#define getsid(pid) 1
#define setpgid(pid, group) 0
#define pipe fake_pipe
#define fork() (++forks == 1 ? OWNER : CLI)
#define close track_close
#define read(fd, buf, size) (*(buf) = PEER, (ssize_t)(size))
#define sysctl(mib, count, rows, size, in, len) ((void)(mib), fake_jobs(rows, size))
#define waitpid fake_wait
#define kill(pid, sig) (abort(), -1)
#define kqueue() 1000
#define kevent(q, change, count, event, n, timeout) ((void)(timeout), fake_event(count))
#include "umbra-session-watch.c"
