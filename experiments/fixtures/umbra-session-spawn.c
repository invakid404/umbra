// A self-spawn with a bounded handshake. Only the child touches the test file.
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>
extern char **environ;

static int child(const char *port, const char *path) {
    pid_t pid = getpid();
    printf("session: child=%d parent=%d sid=%d group=%d\n", pid, getppid(), getsid(0), getpgrp());
    if (getsid(0) != pid || getpgrp() != pid) return 40;
    if (!strcmp(port, "native")) return 0;
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    struct sockaddr_in addr = {.sin_family = AF_INET, .sin_port = htons(atoi(port)),
                               .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    if (connect(fd, (struct sockaddr *)&addr, sizeof addr)) return 41;
    char c;
    if (read(fd, &c, 1) != 1 || c != 'G') return 42;
    int f = open(path, O_CREAT | O_EXCL | O_RDWR, 0600);
    char buf[6] = {0};
    int ok = f >= 0 && write(f, "child", 5) == 5 && lseek(f, 0, SEEK_SET) == 0 &&
             read(f, buf, 5) == 5 && !strcmp(buf, "child") && close(f) == 0;
    printf("session: overlay ok=%d value=%s\n", ok, buf);
    if (!ok || write(fd, "A", 1) != 1 || read(fd, &c, 1) != 1) return 43;
    printf("session: decision=%c\n", c);
    if (c == 'R') return 0;
    if (c != 'F') return 44;
    posix_spawnattr_t attr;
    if (posix_spawnattr_init(&attr) || posix_spawnattr_setflags(&attr, POSIX_SPAWN_RESETIDS)) return 45;
    char *args[] = {"/usr/bin/true", NULL};
    posix_spawn(&pid, args[0], NULL, &attr, args, environ);
    return 46;
}

int main(int argc, char **argv) {
    setbuf(stdout, NULL);
    alarm(25);
    if (argc != 5) return 20;
    const char *mode = argv[1];
    if (!strcmp(mode, "child")) return child(argv[2], argv[3]);
    int sid = getsid(0), group = getpgrp();
    int both = !strncmp(mode, "both", 4), defaults = !strcmp(mode, "codex");
    int operand = !strcmp(mode, "both_existing") ? group : !strcmp(mode, "both_unavailable") ? 99998 : 0;
    if (operand == 99998 && (killpg(operand, 0) != -1 || errno != ESRCH)) return 21;
    posix_spawnattr_t attr;
    int flags = 0x0400 | (both ? POSIX_SPAWN_SETPGROUP : 0) | (defaults ? POSIX_SPAWN_SETSIGDEF : 0);
    if (posix_spawnattr_init(&attr) || posix_spawnattr_setflags(&attr, flags) ||
        (both && posix_spawnattr_setpgroup(&attr, operand))) return 22;
    sigset_t all;
    sigfillset(&all);
    if (defaults && posix_spawnattr_setsigdefault(&attr, &all)) return 23;
    char *args[] = {argv[4], "child", argv[2], argv[3], argv[4], NULL};
    pid_t pid = -77;
    printf("session: root=%d group=%d sid=%d flags=%x operand=%d\n", getpid(), group, sid, flags, operand);
    int rc = posix_spawn(&pid, args[0], NULL, &attr, args, environ);
    int f = open("/dev/null", O_RDONLY);
    if (f >= 0) close(f);
    int unchanged = sid == getsid(0) && group == getpgrp();
    printf("session: answer=%d slot=%d unchanged=%d next=%d\n", rc, pid, unchanged, f >= 0);
    if (!unchanged || f < 0) return 24;
    if (rc) return !(both && operand != group && rc == EPERM && pid == -77);
    if (!strncmp(mode, "leave", 5) && strcmp(argv[2], "native")) return 0;
    int status = -1;
    int waited = waitpid(pid, &status, 0);
    printf("session: collected=%d status=%d\n", waited, status);
    return waited != pid || status != 0 || (both && operand != group);
}
