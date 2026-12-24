// Path operands with and without a `..` part met at `/`.
// usage: routed-parent <case> <plain|parent> <folder>
// The folder holds `host` (first byte 'h') and the links `usr`, `null` and
// `fd`, to /usr, /dev/null and /dev/fd/0. In the parent form the caller
// makes those three targets start with `/..` as well.
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static int parent;
static const char *folder;
static char buffers[8][2048];
static int slot;

// An absolute path in the chosen form. "/" itself becomes "/..".
static const char *path(const char *name) {
    char *out = buffers[slot++ & 7];
    if (parent && !strcmp(name, "/")) return "/..";
    snprintf(out, sizeof buffers[0], "%s%s", parent ? "/.." : "", name);
    return out;
}

static const char *in_folder(const char *name) {
    char full[1024];
    snprintf(full, sizeof full, "%s/%s", folder, name);
    return path(full);
}

static void say(const char *name, long result) {
    int error = result < 0 ? errno : 0;
    printf("routed: %s rc=%ld errno=%d\n", name, result, error);
    fflush(stdout);
    errno = 0;
}

static void say_open(const char *name, int fd) {
    say(name, fd < 0 ? -1 : 0);
    if (fd >= 0) close(fd);
    errno = 0;
}

static void say_stat(const char *name, int dir, const char *operand, int flags) {
    struct stat st;
    if (fstatat(dir, operand, &st, flags)) {
        say(name, -1);
        return;
    }
    printf("routed: %s rc=0 type=%o\n", name, st.st_mode & S_IFMT);
    fflush(stdout);
}

static void say_link(const char *name, const char *operand) {
    char target[1024];
    ssize_t n = readlinkat(AT_FDCWD, operand, target, sizeof target);
    if (n < 0) {
        say(name, -1);
        return;
    }
    printf("routed: %s rc=%zd target=%.*s\n", name, n, (int)n, target);
    fflush(stdout);
}

static void say_byte(const char *name, int fd) {
    char byte = 0;
    if (fd < 0) {
        say(name, -1);
        return;
    }
    ssize_t n = read(fd, &byte, 1);
    if (n == 1) printf("routed: %s rc=1 byte=%c\n", name, byte);
    else say(name, n);
    fflush(stdout);
    close(fd);
}

static void answers(void) {
    say_stat("stat /", AT_FDCWD, path("/"), 0);
    say_stat("stat usr", AT_FDCWD, path("/usr"), 0);
    say_stat("stat missing", AT_FDCWD, path("/missing-dotdot"), 0);
    for (int i = 0; i < 2; ++i) {
        int flags = i ? AT_EACCESS | AT_SYMLINK_NOFOLLOW : 0;
        say("exists /", faccessat(AT_FDCWD, path("/"), F_OK, flags));
        say("exists usr", faccessat(AT_FDCWD, path("/usr"), F_OK, flags));
        say("exists missing", faccessat(AT_FDCWD, path("/missing-dotdot"), F_OK, flags));
    }
    say_byte("read host", openat(AT_FDCWD, in_folder("host"), O_RDONLY));
    say_open("open /", openat(AT_FDCWD, path("/"), O_RDONLY | O_DIRECTORY));
    say_open("create /", openat(AT_FDCWD, path("/"), O_WRONLY | O_CREAT | O_EXCL, 0600));
    say("mkdir /", mkdirat(AT_FDCWD, path("/"), 0700));
    say("symlink /", symlinkat("x", AT_FDCWD, path("/")));
    say("unlink host", unlinkat(AT_FDCWD, in_folder("host"), 0));
    say_stat("stat removed", AT_FDCWD, in_folder("host"), 0);
    say("exists removed", faccessat(AT_FDCWD, in_folder("host"), F_OK, 0));
    say("mkdir new", mkdirat(AT_FDCWD, in_folder("new"), 0700));
    say_open("create new", openat(AT_FDCWD, in_folder("file"), O_WRONLY | O_CREAT | O_EXCL, 0600));
    say_stat("stat stored", AT_FDCWD, in_folder("file"), 0);
    say("exists stored", faccessat(AT_FDCWD, in_folder("file"), F_OK, 0));
    say("read mask stored", faccessat(AT_FDCWD, in_folder("file"), R_OK, 0));
    say("symlink new", symlinkat("/../usr", AT_FDCWD, in_folder("link")));
    say_link("readlink stored", in_folder("link"));
    say("exists through stored link", faccessat(AT_FDCWD, in_folder("link"), F_OK, 0));
    say("chown stored", fchownat(AT_FDCWD, in_folder("file"), getuid(), getgid(), 0));
    say("times stored", utimensat(AT_FDCWD, in_folder("file"), NULL, 0));
}

static void starts(void) {
    char cwd[1024];
    int dir = openat(AT_FDCWD, "/usr", O_RDONLY | O_DIRECTORY);
    say("open usr", dir < 0 ? -1 : 0);
    say_stat("from descriptor", dir, parent ? "../../usr" : "../usr", 0);
    close(dir);
    say_stat("followed link", AT_FDCWD, in_folder("usr"), 0);
    say("chdir", chdir(path("/usr")));
    printf("routed: cwd=%s\n", getcwd(cwd, sizeof cwd) ? cwd : "none");
    say_stat("from cwd", AT_FDCWD, parent ? "../../../usr" : "../usr", 0);
}

// The `..` parts here stay below `/` in both forms.
static void within(void) {
    say_stat("stat usr", AT_FDCWD, "/usr", 0);
    say_stat("stat within", AT_FDCWD, "/usr/../usr", 0);
    say("exists within", faccessat(AT_FDCWD, "/usr/../usr", F_OK, 0));
    say("symlink within", symlinkat("/usr/../usr", AT_FDCWD, in_folder("within")));
    say_stat("stat link within", AT_FDCWD, in_folder("within"), 0);
}

int main(int argc, char **argv) {
    if (argc != 4) return 2;
    const char *name = argv[1];
    parent = !strcmp(argv[2], "parent");
    folder = argv[3];
    errno = 0;
    if (!strcmp(name, "answers")) answers();
    else if (!strcmp(name, "starts")) starts();
    else if (!strcmp(name, "within")) within();
    else if (!strcmp(name, "prefix"))
        say(name, mkdirat(AT_FDCWD, in_folder("missing/x"), 0700));
    else if (!strcmp(name, "access")) {
        for (int i = 0; i < 2; ++i)
            for (int mask = 0; mask < 8; ++mask) {
                char label[64];
                int flags = i ? AT_EACCESS | AT_SYMLINK_NOFOLLOW : 0;
                snprintf(label, sizeof label, "access / mask=%d flags=%#x", mask, flags);
                say(label, faccessat(AT_FDCWD, path("/"), mask, flags));
            }
    } else if (!strcmp(name, "unlink")) say(name, unlinkat(AT_FDCWD, path("/"), 0));
    else if (!strcmp(name, "times")) say(name, utimensat(AT_FDCWD, path("/"), NULL, 0));
    else if (!strcmp(name, "write")) say_open(name, openat(AT_FDCWD, path("/"), O_WRONLY));
    else if (!strcmp(name, "rename"))
        say(name, renameat(AT_FDCWD, in_folder("host"), AT_FDCWD, path("/")));
    else if (!strcmp(name, "below-file"))
        say_stat(name, AT_FDCWD, in_folder("host/x"), 0);
    else if (!strcmp(name, "null")) say_open(name, openat(AT_FDCWD, path("/dev/null"), O_RDONLY));
    else if (!strcmp(name, "null-link"))
        say_open(name, openat(AT_FDCWD, in_folder("null"), O_RDONLY));
    else if (!strcmp(name, "no-device"))
        say_open(name, openat(AT_FDCWD, path("/dev/missing-dotdot"), O_RDONLY));
    else if (!strcmp(name, "suffix"))
        say_open(name, openat(AT_FDCWD, path("/dev/null/x"), O_RDONLY));
    else if (!strcmp(name, "fd")) say_open(name, openat(AT_FDCWD, path("/dev/fd/0"), O_RDONLY));
    else if (!strcmp(name, "fd-zeros"))
        say_open(name, openat(AT_FDCWD, path("/dev/fd/00"), O_RDONLY));
    else if (!strcmp(name, "fd-link"))
        say_open(name, openat(AT_FDCWD, in_folder("fd"), O_RDONLY));
    else if (!strcmp(name, "fd-directory")) {
        int dir = openat(AT_FDCWD, "/usr", O_RDONLY | O_DIRECTORY);
        if (dir < 0) return 3;
        say_open(name, openat(dir, path("/dev/fd/0"), O_RDONLY));
    } else if (!strcmp(name, "fd-held")) {
        char held[64];
        int fd = openat(AT_FDCWD, in_folder("host"), O_RDONLY);
        if (fd < 0) return 3;
        snprintf(held, sizeof held, "/dev/fd/%d", fd);
        say_open(name, openat(AT_FDCWD, path(held), O_RDONLY));
    } else if (!strcmp(name, "stat-device"))
        say_stat(name, AT_FDCWD, path("/dev/null"), 0);
    else if (!strcmp(name, "exists-device"))
        say(name, faccessat(AT_FDCWD, path("/dev/null"), F_OK, 0));
    else return 2;
    printf("routed: done\n");
    return 0;
}
