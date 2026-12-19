// Exercise both close entries, shared offsets and a close in a signal handler.
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#define CHECK(expr) do { if (!(expr)) { \
    printf("routed: failure line=%d errno=%d\n", __LINE__, errno); return 1; \
} } while (0)

static volatile sig_atomic_t seen, held;
static void handler(int sig) {
    int saved = errno;
    struct stat st;
    if (sig == SIGUSR1 && getpid() > 0 && !fstat(held, &st) &&
        S_ISREG(st.st_mode) && st.st_size == 5000 && !close(held))
        seen = 1;
    errno = saved;
}

int main(int argc, char **argv) {
    CHECK(argc == 2);
    if (!strcmp(argv[1], "handler")) {
        held = open("seed", O_RDONLY);
        CHECK(held >= 0 && signal(SIGUSR1, handler) != SIG_ERR);
        CHECK(!raise(SIGUSR1) && seen);
        CHECK(close(held) == -1 && errno == EBADF);
        puts("routed: handler stat=5000 close=0 double=EBADF");
        return 0;
    }
    int (*nocancel)(int) = dlsym(RTLD_DEFAULT, "__close_nocancel");
    CHECK(nocancel && !mkdir("directory", 0700));
    int fd = open("created", O_CREAT | O_EXCL | O_WRONLY, 0600);
    CHECK(fd >= 0 && write(fd, "ab", 2) == 2 && !close(fd));
    const char *paths[] = {"seed", "entries", "created", "directory"};
    for (int direct = 0; direct < 2; direct++) {
        for (int i = 0; i < 4; i++) {
            fd = open(paths[i], O_RDONLY);
            CHECK(fd >= 0);
            if (i == 0 || i == 2) {
                struct stat st;
                char c;
                for (int j = 0; j < 2; j++) {
                    CHECK(!fstat(fd, &st) && st.st_size == (i ? 2 : 5000));
                    CHECK(lseek(fd, 0, SEEK_SET) == 0);
                    CHECK(read(fd, &c, 1) == 1 && c == (i ? 'a' : 0));
                }
            }
            CHECK(!(direct ? nocancel(fd) : close(fd)));
        }
    }
    CHECK(close(fd) == -1 && errno == EBADF);
    fd = open("created", O_RDONLY);
    CHECK(fd >= 0);
    int alias = dup(fd);
    char c;
    CHECK(alias >= 0 && read(fd, &c, 1) == 1 && c == 'a' && !close(fd));
    CHECK(read(alias, &c, 1) == 1 && c == 'b' && !close(alias));
    puts("routed: matrix=8 double=EBADF alias=ab");
    return 0;
}
