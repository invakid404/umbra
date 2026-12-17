#include <errno.h>
#include <fcntl.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;

// A failed spawn may briefly have a child in the process of exiting.
static int no_child(void) {
    int status;
    alarm(5);
    int rc = waitpid(-1, &status, 0);
    int error = errno;
    alarm(0);
    return rc == -1 && error == ECHILD;
}

static int launch(const char *call, const char *dir, const char *setup) {
    char path[8192], leaf[8192], *args[] = {"true", NULL};
    if (snprintf(path, sizeof(path), "%s:/usr/bin", dir) >= (int)sizeof(path) ||
        snprintf(leaf, sizeof(leaf), "%s/true", dir) >= (int)sizeof(leaf) ||
        setenv("PATH", path, 1)) return 10;
    if (!strcmp(setup, "searchable") || !strcmp(setup, "refused")) {
        mode_t mode = !strcmp(setup, "searchable") ? 0700 : 0600;
        struct stat st;
        if (mkdir(dir, mode)) return 11;
        int fd = open(dir, O_RDONLY | O_DIRECTORY);
        if (fd < 0 || fstat(fd, &st) || close(fd) || !S_ISDIR(st.st_mode) ||
            (st.st_mode & 0777) != mode) return 12;
    }
    fprintf(stderr, "routed: launch %s %s\n", setup, call);
    if (!strcmp(call, "spawn") || !strcmp(call, "spawnp")) {
        pid_t pid;
        int status, rc;
        if (!strcmp(call, "spawn")) {
            rc = posix_spawn(&pid, leaf, NULL, NULL, args, environ);
            fprintf(stderr, "routed: spawn returned %d\n", rc);
            if (rc != ENOENT || !no_child()) return 13;
            rc = posix_spawn(&pid, "/usr/bin/true", NULL, NULL, args, environ);
        } else {
            rc = posix_spawnp(&pid, "true", NULL, NULL, args, environ);
        }
        fprintf(stderr, "routed: true spawn returned %d\n", rc);
        alarm(5);
        if (rc || waitpid(pid, &status, 0) != pid || !WIFEXITED(status) ||
            WEXITSTATUS(status) || !no_child()) return 14;
        fprintf(stderr, "routed: true reaped 0, ECHILD\n");
        return 0;
    }
    if (!strcmp(call, "exec")) {
        pid_t original = getpid();
        int rc = execve(leaf, args, environ);
        int error = errno;
        fprintf(stderr, "routed: exec returned %d errno %d\n", rc, error);
        if (rc != -1 || error != ENOENT || original != getpid()) return 15;
    }
    if (!strcmp(call, "execvp")) execvp("true", args);
    else if (!strcmp(call, "exec") || !strcmp(call, "control")) execve("/usr/bin/true", args, environ);
    fprintf(stderr, "routed: true exec returned\n");
    return 16;
}

int main(int argc, char **argv) {
    char cwd[4096] = "EXPECT=";
    if (argc != 4 || strlen(argv[3]) >= sizeof(cwd) - 7)
        return 80;
    if (!strncmp(argv[1], "launch-", 7)) return launch(argv[1] + 7, argv[2], argv[3]);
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
