// Access checks on objects in the run's store, beside host-only and missing names.
// usage: routed-exists <rows|masks|root|controls|below|slash> <folder>
// The folder holds `hostfile`, `hostdir`, `gone` and `hostlink` -> hostfile.
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static const int FLAGS[] = {AT_EACCESS | AT_SYMLINK_NOFOLLOW, 0};

static void check(int dir, const char *path, int mask) {
    for (int i = 0; i < 2; ++i) {
        errno = 0;
        int result = faccessat(dir, path, mask, FLAGS[i]);
        printf("routed: %s%s mask=%d flags=%#x rc=%d errno=%d\n", dir == AT_FDCWD ? "" : "by descriptor ",
               path, mask, FLAGS[i], result, result ? errno : 0);
        fflush(stdout);
    }
}

static int step(const char *name, int result) {
    if (result < 0) {
        printf("routed: setup %s errno=%d\n", name, errno);
        fflush(stdout);
        _exit(3);
    }
    return result;
}

int main(int argc, char **argv) {
    if (argc != 3) return 2;
    const char *name = argv[1];
    if (!strcmp(name, "root")) {
        for (int mask = 0; mask < 8; ++mask) check(AT_FDCWD, "/", mask);
        printf("routed: done\n");
        return 0;
    }
    step("chdir", chdir(argv[2]));
    close(step("stored file", openat(AT_FDCWD, "s", O_WRONLY | O_CREAT | O_EXCL, 0600)));
    step("stored folder", mkdirat(AT_FDCWD, "d", 0700));
    close(step("file in stored folder", openat(AT_FDCWD, "d/f", O_WRONLY | O_CREAT | O_EXCL, 0600)));
    step("link to file", symlinkat("s", AT_FDCWD, "lf"));
    step("link to folder", symlinkat("d", AT_FDCWD, "ld"));
    step("dangling link", symlinkat("missing", AT_FDCWD, "lm"));
    step("remove gone", unlinkat(AT_FDCWD, "gone", 0));
    if (!strcmp(name, "rows")) {
        int fd = step("open hostfile", openat(AT_FDCWD, "hostfile", O_WRONLY));
        step("write hostfile", (int)write(fd, "y", 1));
        close(fd);
        const char *paths[] = {"s", "d", "d/f", "/", "/tmp", "/private", "d/", "ld/", "./s", "d/../s",
                               "lf", "ld", "ld/f", "lm", "hostfile", "hostlink", "hostdir", "gone",
                               "missing", "d/missing", "missing/x", "missing/.."};
        for (size_t i = 0; i < sizeof paths / sizeof *paths; ++i) check(AT_FDCWD, paths[i], F_OK);
        int dir = step("open stored folder", openat(AT_FDCWD, "d", O_RDONLY | O_DIRECTORY));
        check(dir, "f", F_OK);
        check(dir, "missing", F_OK);
    } else if (!strcmp(name, "masks")) {
        for (int mask = 1; mask < 8; ++mask) {
            check(AT_FDCWD, "s", mask);
            check(AT_FDCWD, "d", mask);
            check(AT_FDCWD, "/", mask);
        }
    } else if (!strcmp(name, "controls")) {
        check(AT_FDCWD, "missing", F_OK);
        check(AT_FDCWD, "lm", F_OK);
        check(AT_FDCWD, "gone", F_OK);
        check(AT_FDCWD, "hostdir", F_OK);
    } else if (!strcmp(name, "below")) check(AT_FDCWD, "s/x", F_OK);
    else if (!strcmp(name, "slash")) check(AT_FDCWD, "s/", F_OK);
    else return 2;
    printf("routed: done\n");
    return 0;
}
