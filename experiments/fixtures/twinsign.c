#include <errno.h>
#include <fcntl.h>
#include <spawn.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

int main(int argc, char **argv) {
    char cwd[4096] = "EXPECT=";
    if (argc != 4 || strlen(argv[3]) >= sizeof(cwd) - 7)
        return 80;
    strcpy(cwd + 7, argv[3]);
    char *args[] = {"discard", argv[1], "two words", "end", NULL};
    char *env[] = {cwd, "TOKEN=twin", "PATH=/bin", NULL};
    if (!strncmp(argv[1], "view-", 5)) {
        const char *path = argv[2];
        const char *mode = argv[1] + 5;
        int interpreter = !strncmp(mode, "interp-", 7);
        int directory = !strcmp(mode, "directory");
        int overwrite = !strcmp(mode, "interp-edit") || !strcmp(mode, "overwrite") || !strcmp(mode, "through-link");
        int binary = !strcmp(mode, "binary") || !strcmp(mode, "rebuild");
        int link = !strcmp(mode, "link");
        if (link || !strcmp(mode, "swap") || !strcmp(mode, "rebuild")) {
            if (unlinkat(AT_FDCWD, path, 0)) { perror("twinsign: unlink"); return 90; }
        }
        if (directory) {
            if (mkdir(path, 0755)) { perror("twinsign: mkdir"); return 99; }
        } else if (!strcmp(mode, "alias") || !strcmp(mode, "script-alias")) {
            const char *to = !strcmp(mode, "alias") ? "/usr/bin/true" : "replacement";
            if (symlinkat(to, AT_FDCWD, path)) { perror("twinsign: alias"); return 99; }
        } else if (link) {
            if (symlinkat("replacement", AT_FDCWD, path)) { perror("twinsign: link"); return 91; }
        } else if (strcmp(mode, "control") && strcmp(mode, "interp-control")) {
            int out = open(path, O_WRONLY | (overwrite ? O_TRUNC : O_CREAT | O_EXCL), 0755);
            if (out < 0) { perror("twinsign: create"); return 92; }
            if (binary) {
                int in = open("/usr/bin/false", O_RDONLY);
                char buf[8192];
                ssize_t n;
                while ((n = read(in, buf, sizeof(buf))) > 0)
                    if (write(out, buf, n) != n) return 93;
                if (n < 0 || close(in)) return 94;
            } else {
                const char text[] = "#!/bin/sh\nexit 37\n";
                if (write(out, text, sizeof(text)-1) != sizeof(text)-1) return 95;
            }
            if (close(out)) return 96;
        }
        if (directory) {
            printf("twinsign: directory created\n");
        } else {
            int fd = open(path, O_RDONLY);
            char magic[2];
            if (fd < 0 || read(fd, magic, 2) != 2 || close(fd)) { perror("twinsign: reopen"); return 97; }
            printf("twinsign: %s sees %s\n", mode, !memcmp(magic, "#!", 2) ? "script" : "binary");
        }
        fflush(stdout);
        char script[4096];
        if (interpreter) {
            if (snprintf(script, sizeof(script), "%s/script", argv[3]) >= (int)sizeof(script)) return 99;
            path = script;
        }
        execv(path, args);
        int e = errno;
        printf("twinsign: exec errno=%d; continued\n", e);
        return e == ENOENT ? 0 : 98;
    }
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
