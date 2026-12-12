// Exercise the caller's next launch after a failed spawn or exec.
#include <errno.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;

static int finished(pid_t child) {
    int status;
    return waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 0;
}

int main(int argc, char **argv) {
    if (argc != 3) return 2;
    setbuf(stdout, NULL);
    char *args[] = {"echo", "twin: next launch", NULL};
    pid_t child = -1;
    if (!strcmp(argv[1], "spawnp") || !strcmp(argv[1], "execvp")) {
        if (setenv("PATH", "/nonexistent-twin-directory:/bin", 1)) return 3;
        if (!strcmp(argv[1], "execvp")) return execvp("echo", args);
        return posix_spawnp(&child, "echo", NULL, NULL, args, environ) || !finished(child);
    }
    pid_t caller = getpid();
    int expected = strstr(argv[1], "13") ? EACCES : ENOENT;
    if (!strncmp(argv[1], "exec", 4)) {
        execve(argv[2], args, environ);
        int answer = errno;
        printf("twin: exec %d\n", answer);
        if (answer != expected) return 4;
    } else {
        posix_spawn_file_actions_t actions;
        if (posix_spawn_file_actions_init(&actions) ||
            posix_spawn_file_actions_adddup2(&actions, STDOUT_FILENO, 9)) return 5;
        for (int packed = 0; packed <= 1; ++packed) {
            int answer = posix_spawn(&child, argv[2], packed ? &actions : NULL, NULL, args, environ);
            printf("twin: spawn %s %d\n", packed ? "actions" : "plain", answer);
            if (answer != expected || waitpid(-1, NULL, WNOHANG) != -1 || errno != ECHILD) return 6;
        }
        posix_spawn_file_actions_destroy(&actions);
    }
    if (getpid() != caller || strcmp(args[0], "echo") || strcmp(args[1], "twin: next launch")) return 7;
    return posix_spawn(&child, "/bin/echo", NULL, NULL, args, environ) || !finished(child);
}
