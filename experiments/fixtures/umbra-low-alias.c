#include <errno.h>
#include <fcntl.h>
#include <libproc.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;
extern int rawfcntl(int, int, ...) __asm__("_fcntl$NOCANCEL");
#define OK(x) do { if (!(x)) { dprintf(2, "routed: failure line=%d errno=%d\n", __LINE__, errno); return 77; } } while (0)
#define IS(x) (!strcmp(mode, x))

static void flags(const char *label) {
    struct pipe_fdinfo p;
    int n = proc_pidfdinfo(getpid(), 255, PROC_PIDFDPIPEINFO, &p, sizeof p);
    dprintf(2, "routed: %s get=%d pipe=%d\n", label, fcntl(255, F_GETFD),
            n == sizeof p ? !!(p.pfi.fi_status & PROC_FP_CLEXEC) : -1);
}

int main(int argc, char **v) {
    const char *mode = v[1];
    char b[5] = {0};
    if (argc > 2 && !strcmp(v[2], "child")) {
        int a = fcntl(255, F_GETFD);
        int c = fcntl(254, F_GETFD);
        dprintf(2, "routed: child 255=%d 254=%d\n", a, c);
        OK(a < 0 && c < 0);
        int w = open("out.txt", O_CREAT | O_RDWR | O_EXCL, 0600);
        OK(w >= 0 && write(w, "B255", 4) == 4 && !close(w));
        w = open("out.txt", O_RDONLY);
        OK(w >= 0 && read(w, b, 4) == 4 && !strcmp(b, "B255"));
        dprintf(2, "routed: reopened B255\n");
        return 0;
    }
    int f = open("alias-data", O_CREAT | O_EXCL | O_RDWR, 0600);
    OK(f >= 0 && write(f, "abcd", 4) == 4 && lseek(f, 1, SEEK_SET) == 1);
    OK(dup2(f, 255) == 255);
    OK(!fcntl(255, F_SETFD, FD_CLOEXEC));
    OK(dup2(255, 255) == 255);
    flags("marked");
    if (IS("mixed") || IS("both")) {
        OK(dup2(f, 254) == 254);
        if (IS("both")) OK(!fcntl(254, F_SETFD, FD_CLOEXEC));
    }
    if (IS("replace")) {
        int g = open("alias-second", O_CREAT | O_EXCL | O_RDWR, 0600);
        OK(g >= 0 && dup2(g, 255) == 255);
        flags("replace");
    }
    if (IS("ioctl")) {
        OK(!ioctl(255, FIONCLEX));
        flags("off");
        OK(!ioctl(255, FIOCLEX));
        flags("on");
    }
    if (IS("reuse")) {
        OK(!close(255) && dup2(f, 255) == 255);
        flags("reuse");
        OK(!fcntl(255, F_SETFD, FD_CLOEXEC));
    }
    if (IS("mismatch") || IS("packed_survivor")) {
        OK(!rawfcntl(255, F_SETFD, 0));
        flags(mode);
    }
    if (IS("recycled_pipe")) {
        struct pipe_fdinfo before, after;
        OK(proc_pidfdinfo(getpid(), 255, PROC_PIDFDPIPEINFO, &before, sizeof before) == sizeof before);
        OK(!close(255));
        int matches = 0;
        for (int i = 0; i < 32; i++) {
            int ends[2];
            OK(!pipe(ends) && !close(ends[1]));
            OK(ends[0] != 255 && ends[0] != 254);
            OK(proc_pidfdinfo(getpid(), ends[0], PROC_PIDFDPIPEINFO, &after, sizeof after) == sizeof after);
            matches += before.pipeinfo.pipe_handle == after.pipeinfo.pipe_handle;
        }
        OK(matches > 0);
    }
    if (IS("clofork_word")) {
        fcntl(255, F_SETFD, 2);
        return 77;
    }
    char *args[] = {v[0], v[1], "child", NULL};
    pid_t pid = 0;
    int status;
    if (IS("failed_exec")) {
        OK(execve(getenv("UMBRA_EDGE_NOEXEC"), args, environ) == -1 && errno == EACCES);
        flags("after failure");
        OK(read(255, b, 1) == 1 && *b == 'b');
    }
    if (IS("parent_exec")) {
        for (int i = 0; i < 2; i++) {
            pid_t child = fork();
            OK(child >= 0);
            if (!child) _exit(0);
            OK(waitpid(child, &status, 0) == child && status == 0);
        }
    }
    if (IS("forked") || IS("clear")) {
        pid = fork();
        OK(pid >= 0);
        if (!pid) {
            OK(read(255, b, 1) == 1 && *b == 'b');
            if (IS("clear")) {
                OK(!fcntl(255, F_SETFD, 0));
                flags("clear");
            }
        }
    }
    if (IS("plain") || IS("packed") || IS("packed_survivor")) {
        posix_spawnattr_t attr;
        OK(!posix_spawnattr_init(&attr));
        OK(!posix_spawnattr_setflags(&attr, POSIX_SPAWN_SETSIGDEF));
        OK(!posix_spawn(&pid, v[0], NULL, IS("plain") ? NULL : &attr, args, environ));
    }
    if (!pid) {
        execve(v[0], args, environ);
        OK(0);
    }
    OK(waitpid(pid, &status, 0) == pid && status == 0);
    OK(read(255, b, 1) == 1);
    dprintf(2, "routed: waited exit=0 parent=%c offset=%lld\n", *b, lseek(255, 0, SEEK_CUR));
    return 0;
}
