#include <fcntl.h>
#include <unistd.h>
#include <stdio.h>
#include <errno.h>
#include <string.h>
#include <dirent.h>

static int boundary(const char *kind, const char *ordinary, const char *special) {
    int from_dev = strstr(kind, "from-dev") != NULL;
    const char *source = from_dev ? special : ordinary;
    const char *destination = from_dev ? ordinary : special;
    int result = strncmp(kind, "rename-", 7) == 0
        ? renameat(AT_FDCWD, source, AT_FDCWD, destination)
        : linkat(AT_FDCWD, source, AT_FDCWD, destination, 0);
    int error = errno;
    fprintf(stderr, "%s result=%d errno=%d\n", kind, result, error);
    if (result != -1 || error != EXDEV) return 30;
    puts("boundary-exdev");
    puts("special-mount-continued");
    return 0;
}

static int access_probe(void) {
    const char *paths[] = {"/dev/null", "/dev/urandom", "/dev"};
    for (unsigned i = 0; i < sizeof(paths) / sizeof(paths[0]); ++i) {
        errno = 0;
        int result = faccessat(AT_FDCWD, paths[i], R_OK, 0);
        printf("access %s result=%d errno=%d\n", paths[i], result, errno);
    }
    puts("special-mount-continued");
    return 0;
}

static int listing_probe(void) {
    DIR *dir = opendir("/dev");
    if (!dir) { perror("opendir dev"); return 40; }
    int null_seen = 0, random_seen = 0, fd_seen = 0;
    struct dirent *entry;
    errno = 0;
    while ((entry = readdir(dir))) {
        if (!strcmp(entry->d_name, "null")) null_seen = 1;
        if (!strcmp(entry->d_name, "urandom")) random_seen = 1;
        if (!strcmp(entry->d_name, "fd")) fd_seen = 1;
    }
    int error = errno;
    closedir(dir);
    if (error || !null_seen || !random_seen || !fd_seen) return 41;
    printf("listing null=%d urandom=%d fd=%d\n", null_seen, random_seen, fd_seen);
    puts("special-mount-continued");
    return 0;
}

static int descriptor_probe(void) {
    int pair[2];
    if (pipe(pair)) return 50;
    if (write(pair[1], "ab", 2) != 2) return 51;
    close(pair[1]);
    if (dup2(pair[0], STDIN_FILENO) < 0) return 52;
    close(pair[0]);
    const char *names[] = {"/dev/stdin", "/dev/fd/0"};
    for (unsigned i = 0; i < 2; ++i) {
        int fd = open(names[i], O_RDONLY);
        char byte = 0;
        if (fd < 0) { perror(names[i]); return 53; }
        if (read(fd, &byte, 1) != 1 || byte != "ab"[i]) return 54;
        close(fd);
    }
    puts("tracee-descriptor-aliases");
    puts("special-mount-continued");
    return 0;
}

static int disposable_probe(const char *kind, const char *path) {
    errno = 0;
    if (!strcmp(kind, "create")) {
        int fd = open(path, O_CREAT | O_EXCL | O_WRONLY, 0600);
        int error = fd < 0 ? errno : 0;
        if (fd >= 0) {
            close(fd);
            // Only our successfully created O_EXCL fixture can be removed.
            if (unlinkat(AT_FDCWD, path, 0)) { perror("fixture cleanup"); return 60; }
        }
        printf("create result=%d errno=%d\n", fd < 0 ? -1 : 0, error);
    } else {
        int result = unlinkat(AT_FDCWD, path, 0);
        int error = result < 0 ? errno : 0;
        printf("unlink result=%d errno=%d\n", result, error);
    }
    puts("special-mount-continued");
    return 0;
}

static int write_byte(const char *path, int expect_denial) {
    int fd = open(path, O_WRONLY);
    if (fd < 0) {
        int error = errno;
        fprintf(stderr, "open: %s errno=%d\n", path, error);
        return expect_denial && (error == EPERM || error == EACCES) ? 0 : 20;
    }
    ssize_t count = write(fd, "x", 1);
    int error = errno;
    close(fd);
    if (expect_denial) {
        fprintf(stderr, "write: %s count=%zd errno=%d\n", path, count, error);
        return count == -1 && (error == EPERM || error == EACCES) ? 0 : 21;
    }
    return count == 1 ? 0 : 22;
}

int main(int argc, char **argv) {
    if (argc == 4 && (!strncmp(argv[1], "rename-", 7) ||
                      !strncmp(argv[1], "link-", 5)))
        return boundary(argv[1], argv[2], argv[3]);
    if (argc >= 2 && !strcmp(argv[1], "access")) return access_probe();
    if (argc >= 2 && !strcmp(argv[1], "listing")) return listing_probe();
    if (argc >= 2 && !strcmp(argv[1], "aliases")) return descriptor_probe();
    if (argc == 4 && (!strcmp(argv[1], "create") || !strcmp(argv[1], "unlink")))
        return disposable_probe(argv[1], argv[3]);
    if (argc == 3 && strcmp(argv[1], "write") == 0)
        return write_byte(argv[2], 0);
    if (argc == 3 && strcmp(argv[1], "denied") == 0)
        return write_byte(argv[2], 1);
    unsigned char bytes[32];
    int random = open("/dev/urandom", O_RDONLY);
    if (random < 0) { perror("open urandom"); return 10; }
    if (read(random, bytes, sizeof bytes) != sizeof bytes) {
        perror("read urandom"); return 14;
    }
    if (close(random)) return 11;
    int sink = open("/dev/null", O_WRONLY);
    if (sink < 0) { perror("open null"); return 12; }
    if (write(sink, bytes, sizeof bytes) != sizeof bytes) {
        perror("write null"); return 15;
    }
    if (close(sink)) return 13;
    if (argc == 4 && !strcmp(argv[1], "io")) {
        errno = 0;
        int invalid = open("/dev/urandom/child", O_RDONLY);
        if (invalid >= 0 || errno != ENOTDIR) return 70;
        // A native errno must leave the next ordinary transaction usable.
        int ordinary = open(argv[2], O_WRONLY | O_TRUNC);
        if (ordinary < 0 || write(ordinary, "changed", 7) != 7) return 71;
        close(ordinary);
        char alias[4096];
        if (snprintf(alias, sizeof alias, "%s-link", argv[2]) >= (int)sizeof alias)
            return 72;
        // The link exists only in shadow, so native execution needs the
        // resolved operand and must discard its temporary completion frame.
        if (symlink("/dev/urandom", alias)) return 73;
        int linked = open(alias, O_RDONLY);
        if (linked < 0 || read(linked, bytes, sizeof bytes) != sizeof bytes) return 74;
        close(linked);
        ordinary = open(argv[2], O_RDONLY);
        char content[7];
        if (ordinary < 0 || read(ordinary, content, sizeof content) != sizeof content ||
            memcmp(content, "changed", sizeof content)) return 75;
        close(ordinary);
        puts("native-failure-shadow-link-ordinary-write");
    }
    puts("special-mount-continued");
    return 0;
}
