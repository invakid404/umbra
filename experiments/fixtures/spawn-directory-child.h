/* The parent supplies the expected logical directory, never a storage path. */
#include <spawn.h>
#include <sys/stat.h>
#include <sys/wait.h>
extern char **environ;

static int directory_child(char **args) {
    const char *phase = args[1], *which = args[2], *target = args[3];
    char cwd[4096], buf[16];
    if (!getcwd(cwd, sizeof cwd) || strcmp(cwd, target)) return 31;
    if (!strcmp(phase, "directory-followup")) return 0;
    if (!strcmp(which, "git")) {
        if (getpgrp() != getpid() || read(0, buf, 1) != 1 || buf[0] != 'I' ||
            write(1, "O", 1) != 1 || write(2, "E", 1) != 1) return 32;
    } else {
        dprintf(1, "routed: child %s cwd=%s\n", phase, cwd);
    }
    if (!strncmp(which, "valid_orders_", 13)) {
        if (fcntl(91, F_GETFD) != -1 || errno != EBADF || write(90, "D", 1) != 1) return 33;
    }
    if (!strcmp(which, "parent_exec")) {
        if (!strcmp(phase, "directory-start")) {
            args[1] = "directory-exec";
            execve(args[0], args, environ);
            return 34;
        }
        if (!strcmp(phase, "directory-exec")) {
            args[1] = "directory-grandchild";
            pid_t pid;
            int status;
            if (posix_spawn(&pid, args[0], NULL, NULL, args, environ) ||
                waitpid(pid, &status, 0) != pid || status) return 35;
        } else return 0;
    }
    if (!strcmp(which, "relative") || !strcmp(which, "parent_renamed")) {
        int fd = open("marker", O_RDONLY);
        if (fd < 0 || read(fd, buf, sizeof buf) != 6 || memcmp(buf, "target", 6) || close(fd)) return 36;
    }
    if (!strcmp(which, "relative_stat")) {
        struct stat st;
        if (fstatat(AT_FDCWD, "marker", &st, 0) || st.st_size != 6) return 37;
    }
    int fd = open(args[4], O_CREAT|O_EXCL|O_WRONLY, 0600);
    if (fd < 0 || write(fd, "stored", 6) != 6 || close(fd)) return 38;
    if (!strcmp(which, "relative_cleanup")) {
        char tmp[256];
        snprintf(tmp, sizeof tmp, "%s.tmp", args[4]);
        fd = open(tmp, O_CREAT|O_EXCL|O_WRONLY, 0600);
        if (fd < 0 || write(fd, "x", 1) != 1 || close(fd)) return 39;
#define OBSERVE(call) do { errno = 0; int rc = (call); int err = errno; \
        dprintf(1, "routed: %s result=%d errno=%d\n", #call, rc, err); } while (0)
        OBSERVE(fd = open(tmp, O_RDONLY));
        if (fd < 0) return 40;
        int n, closed, removed;
        OBSERVE(n = read(fd, buf, 1));
        OBSERVE(closed = close(fd));
        OBSERVE(removed = unlink(tmp));
        if (n != 1 || *buf != 'x' || closed || removed || open(tmp, O_RDONLY) != -1 || errno != ENOENT) return 41;
#undef OBSERVE
    }
    return 0;
}
