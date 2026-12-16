// Paired native and routed exec answers. The writer opens its own output.
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

// Keep the workspace file open while the kernel duplicates a pipe end.
static int device(const char *mode, const char *path) {
    int file = open(path, O_CREAT | O_EXCL | O_WRONLY, 0600);
    if (file < 0 || write(file, "A", 1) != 1) return 20;
    int p[2];
    if (pipe(p)) return 21;
    char name[64];
    if (!strcmp(mode, "closed")) {
        // Free the two lowest slots. The second is where the directory pin
        // normally moves, and must still look closed during the open.
        snprintf(name, sizeof name, "/dev/fd/%d", p[1]);
        if (close(p[0]) || close(p[1])) return 22;
        if (open(name, O_RDONLY) != -1 || errno != EBADF) return 23;
    } else {
        if (dup2(p[0], 63) != 63 || close(p[0]) || write(p[1], "XY", 2) != 2 || close(p[1])) return 24;
        int source = 63;
        if (!strcmp(mode, "high")) source = file;
        if (!strcmp(mode, "low") && dup2(file, source) != source) return 25;
        snprintf(name, sizeof name, "/dev/fd/%d", source);
        if (!strcmp(mode, "stdin")) strcpy(name, "/dev/stdin");
        if (!strcmp(mode, "zeros")) strcpy(name, "/dev/fd/063");
        if (!strcmp(mode, "dir")) {
            int dir = open(".", O_RDONLY | O_DIRECTORY);
            if (dir < 0) return 26;
            openat(dir, name, O_RDONLY);
            return 27;
        }
        int copy = !strcmp(mode, "cwd") ? openat(AT_FDCWD, name, O_RDONLY) : open(name, O_RDONLY);
        char c;
        if (copy < 0 || copy == source || read(copy, &c, 1) != 1 || c != 'X' || close(copy) ||
            read(source, &c, 1) != 1 || c != 'Y' || close(source)) return 28;
    }
    return write(file, "B", 1) != 1 || close(file);
}

int main(int argc, char **argv) {
    if (argc < 3) return 2;
    char path[PATH_MAX];
    const char *mode = argv[1];
    snprintf(path, sizeof path, "%s/answer", argv[2]);
    if (!strcmp(mode, "writer")) {
        int fd = open(path, O_CREAT | O_EXCL | O_WRONLY, 0600);
        if (fd < 0 || write(fd, "X", 1) != 1 || close(fd)) return 3;
        puts(getenv("DYLD_INSERT_LIBRARIES") ? "insert=1" : "insert=0");
        return 0;
    }
    if (argc != 4) return 4;
    char *writer = argv[3];
    if (!strcmp(mode, "substitution"))
        execl("/usr/bin/env", "env", "-i", "/bin/bash", "-c",
              "read -r x < <(echo sub) && test \"$x\" = sub && exec \"$1\" writer \"$2\"",
              "bash", writer, argv[2], NULL);
    if (!strncmp(mode, "fd-", 3)) return device(mode + 3, path);
    char *args[] = {writer, "writer", argv[2], NULL};
    char *empty[] = {NULL};
    if (!strcmp(mode, "deadline")) execve(writer, args, empty);
    if (!strcmp(mode, "direct"))
        execl("/usr/bin/env", "env", "-i", writer, "writer", argv[2], NULL);
    if (!strcmp(mode, "bash"))
        execl("/usr/bin/env", "env", "-i", "/bin/bash", "-c",
              "exec \"$1\" writer \"$2\"", "bash", writer, argv[2], NULL);
    if (!strcmp(mode, "spawn")) {
        pid_t child;
        int status;
        return posix_spawn(&child, writer, NULL, NULL, args, empty) ||
            waitpid(child, &status, 0) != child || status != 0;
    }
    if (!strcmp(mode, "alias") || !strcmp(mode, "failed") || !strcmp(mode, "oversize")) {
        snprintf(path, sizeof path, "%s/seed.txt", argv[2]);
        int fd = open(path, O_RDONLY);
        char c;
        if (fd < 0 || dup2(fd, 17) != 17 || fcntl(17, F_SETFD, FD_CLOEXEC) ||
            read(fd, &c, 1) != 1 || c != 'A') return 5;
        if (fd != 17) close(fd);
        if (!strcmp(mode, "oversize")) {
            // Leave room for the environment pointers but not the insertion.
            // The original arguments already push the call past ARG_MAX.
            size_t len = sysconf(_SC_ARG_MAX) - 24;
            char *pad = malloc(len + 1);
            if (!pad) return 6;
            memset(pad, 'x', len);
            pad[1] = '=';
            pad[len] = 0;
            char *vars[] = {pad, NULL};
            char *large[] = {writer, pad, NULL};
            execve(writer, large, vars);
            if (errno != E2BIG || fcntl(17, F_GETFD) != FD_CLOEXEC ||
                read(17, &c, 1) != 1 || c != 'B') return 6;
            free(pad);
            argv[1] = "writer";
            return main(argc, argv);
        }
        execve(writer, args, empty);
        if (strcmp(mode, "failed") || errno != EACCES) return 6;
        // A bad environment must reach the kernel unchanged. Use the executable
        // caller for this check, not the image with execute permission removed.
        char *bad[] = {(char *)1, NULL};
        execve(argv[0], args, bad);
        if (errno != EFAULT ||
            fcntl(17, F_GETFD) != FD_CLOEXEC || read(17, &c, 1) != 1 || c != 'B') return 6;
        argv[1] = "writer";
        return main(argc, argv);
    }
    if (!strcmp(mode, "limit")) {
        size_t len = sysconf(_SC_ARG_MAX) - strlen(writer) - strlen(argv[2]) - 72;
        char *pad = malloc(len + 1);
        memset(pad, 'x', len);
        pad[len] = 0;
        char *large[] = {writer, "writer", argv[2], pad, NULL};
        execve(writer, large, empty);
    }
    const char *lib = getenv("DYLD_INSERT_LIBRARIES");
    char entry[PATH_MAX + 32];
    snprintf(entry, sizeof entry, "DYLD_INSERT_LIBRARIES=%s", lib ? lib : "");
    char *env[] = {entry, NULL, NULL};
    if (!strcmp(mode, "duplicate")) env[1] = entry;
    if (!strcmp(mode, "conflict")) env[0] = "DYLD_INSERT_LIBRARIES=";
    if (!strcmp(mode, "exact") || !strcmp(mode, "duplicate") || !strcmp(mode, "conflict"))
        execve(writer, args, env);
    return 7;
}
