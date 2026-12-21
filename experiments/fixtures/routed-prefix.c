#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

extern ssize_t __getdirentries64(int, void *, size_t, off_t *);
#define CHECK(x) do { if (!(x)) { printf("routed: failure line=%d errno=%d\n", __LINE__, errno); return 1; } } while (0)

static int listing(const char *path, int again) {
    int fd = open(path, O_RDONLY);
    CHECK(fd >= 0);
    int alias = dup(fd);
    CHECK(alias >= 0);
    off_t pos = 0;
    int calls = 0;
    printf("routed: names=");
    for (;;) {
        _Alignas(8) char buf[128];
        ssize_t n = __getdirentries64(calls % 2 ? alias : fd, buf, sizeof buf, &pos);
        CHECK(n >= 0 && ++calls < 32);
        if (!n) {
            if (again) CHECK(!__getdirentries64(fd, buf, sizeof buf, &pos));
            break;
        }
        for (int j = 0; j < n;) {
            struct dirent *d = (void *)(buf + j);
            CHECK(d->d_reclen && j + d->d_reclen <= n);
            j += d->d_reclen;
            printf("%s,", d->d_name);
        }
    }
    printf(" calls=%d\n", calls);
    CHECK(!close(alias) && !close(fd));
    return 0;
}

static int walk(char *base, char *deep) {
    const char *names[] = {"/bin/ls", "/usr/share/zoneinfo/Etc/UTC", deep, base, "store", "mixed"};
    CHECK(!mkdir("store", 0700) && !mkdir("store/one", 0700) && !mkdir("mixed/added", 0700));
    for (int pass = 0; pass < 3; pass++) {
        if (pass == 2) {
            CHECK(!mkdir("mixed/later", 0700));
            int fd = open("mixed/later", O_RDONLY);
            CHECK(fd >= 0 && !close(fd));
        }
        for (int i = 0; i < 3; i++) {
            int fd = open(names[i], O_RDONLY);
            CHECK(fd >= 0 && !close(fd));
        }
        for (int i = 3; i < 6; i++) CHECK(!listing(names[i], 0));
    }
    return 0;
}

static volatile sig_atomic_t seen;
static void handler(int sig) { seen = sig == SIGUSR1 && getpid() > 0; }

static int visibility(void) {
    int go[2], done[2];
    CHECK(signal(SIGUSR1, handler) != SIG_ERR && !raise(SIGUSR1) && seen);
    CHECK(!pipe(go) && !pipe(done));
    pid_t pid = fork();
    CHECK(pid >= 0);
    char c;
    if (!pid) {
        close(go[1]); close(done[0]);
        for (int i = 0; i < 3; i++) {
            CHECK(read(go[0], &c, 1) == 1);
            if (!i) {
                int fd = open("mixed/added", O_WRONLY | O_CREAT | O_EXCL, 0600);
                CHECK(fd >= 0 && write(fd, "ab", 2) == 2 && !close(fd));
            } else if (i == 1) {
                CHECK(!renameat(AT_FDCWD, "mixed/added", AT_FDCWD, "mixed/added"));
            } else CHECK(!unlinkat(AT_FDCWD, "mixed/base", 0));
            CHECK(write(done[1], "x", 1) == 1);
        }
        CHECK(read(go[0], &c, 1) == 1);
        _exit(0);
    }
    close(go[0]); close(done[1]);
    for (int i = 0; i < 4; i++) {
        if (i) CHECK(write(go[1], "x", 1) == 1 && read(done[0], &c, 1) == 1);
        int fd = open(i == 3 ? "mixed/base" : "mixed/added", O_RDONLY);
        if (!i || i == 3) {
            CHECK(fd == -1 && errno == ENOENT);
            puts("routed: absent=ENOENT");
        } else {
            int alias = dup(fd), fresh = open("mixed/added", O_RDONLY);
            struct stat a, b;
            CHECK(fd >= 0 && alias >= 0 && fresh >= 0 && !fstat(fd, &a) && !fstat(fresh, &b));
            CHECK(a.st_ino == b.st_ino && a.st_dev == b.st_dev);
            CHECK(read(fd, &c, 1) == 1 && c == 'a' && read(alias, &c, 1) == 1 && c == 'b');
            CHECK(!read(fd, &c, 1) && !read(alias, &c, 1) && read(fresh, &c, 1) == 1 && c == 'a');
            CHECK(!close(fresh) && !close(alias) && !close(fd));
            puts("routed: same object alias=ab eof=2 fresh=a");
        }
        CHECK(!listing("mixed", 1) && !listing("mixed", 1));
    }
    CHECK(write(go[1], "x", 1) == 1);
    int status;
    CHECK(waitpid(pid, &status, 0) == pid && WIFEXITED(status) && !WEXITSTATUS(status));
    return 0;
}

int main(int argc, char **argv) {
    return argc == 3 ? walk(argv[1], argv[2]) : visibility();
}
