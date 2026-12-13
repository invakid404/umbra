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
    char *env[] = {cwd, "TOKEN=twin", NULL};
    printf("twinsign: request %s %s\n", argv[1], argv[2]);
    fflush(stdout);
    if (!strcmp(argv[1], "exec")) {
        execve(argv[2], args, env);
        return 81;
    }
    posix_spawn_file_actions_t actions;
    int action = !strcmp(argv[1], "action");
    if (action && (posix_spawn_file_actions_init(&actions) ||
                   posix_spawn_file_actions_adddup2(&actions, 1, 7)))
        return 82;
    pid_t pid;
    int status;
    if (posix_spawn(&pid, argv[2], action ? &actions : NULL, NULL, args, env))
        return 83;
    if (waitpid(pid, &status, 0) != pid || !WIFEXITED(status))
        return 84;
    printf("twinsign: waited %d\n", WEXITSTATUS(status));
    return WEXITSTATUS(status) != 37;
}
