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
