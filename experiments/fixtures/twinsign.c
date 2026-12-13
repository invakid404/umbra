#include <errno.h>
#include <fcntl.h>
#include <spawn.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

int main(int argc, char **argv) {
    char cwd[4096] = "EXPECT=";
    if (argc != 4 || strlen(argv[3]) >= sizeof(cwd) - 7)
        return 80;
    strcpy(cwd + 7, argv[3]);
    char *args[] = {"discard", argv[1], "two words", "end", NULL};
    char *env[] = {cwd, "TOKEN=twin", "PATH=/bin", NULL};
    int replace = !strcmp(argv[1], "replace");
    int edit = replace || !strcmp(argv[1], "edit");
    if (edit) {
        const char body[] = "#!/bin/bash -pu\n[[ $- = *p* ]] || exit 92\n"
                            "echo 'twinsign: edited'\nexit 37\n";
        if (replace && unlinkat(AT_FDCWD, argv[2], 0)) {
            printf("twinsign: unlink errno=%d\n", errno);
            return 87;
        }
        int flags = O_WRONLY | O_CREAT | (replace ? O_EXCL : O_TRUNC);
        int fd = open(argv[2], flags, 0755);
        if (fd < 0 || write(fd, body, sizeof(body)-1) != sizeof(body)-1 || close(fd))
            return 86;
        char check[sizeof(body)] = {0};
        fd = open(argv[2], O_RDONLY);
        if (fd < 0 || read(fd, check, sizeof(check)) != sizeof(body)-1 ||
            close(fd) || strcmp(body, check))
            return 88;
        puts("twinsign: reopened edited script");
    }
    printf("twinsign: request %s %s\n", argv[1], argv[2]);
    fflush(stdout);
    if (edit || !strcmp(argv[1], "exec")) {
        execve(argv[2], args, env);
        printf("twinsign: exec errno=%d\n", errno);
        return 81;
    }
    posix_spawn_file_actions_t actions;
    int action = !strcmp(argv[1], "action");
    if (action && (posix_spawn_file_actions_init(&actions) ||
                   posix_spawn_file_actions_adddup2(&actions, 1, 7)))
        return 82;
    pid_t pid;
    int status;
    int error = posix_spawn(&pid, argv[2], action ? &actions : NULL, NULL, args, env);
    if (error) {
        printf("twinsign: spawn errno=%d\n", error);
        return 83;
    }
    if (waitpid(pid, &status, 0) != pid || !WIFEXITED(status))
        return 84;
    printf("twinsign: waited %d\n", WEXITSTATUS(status));
    return WEXITSTATUS(status) != 37;
}
