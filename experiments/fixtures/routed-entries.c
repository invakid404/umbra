// Calls of several processes that arrive while one process's path check is
// pending in the kernel (#608).
//
//   routed-entries native|routed <pending>[@child]:<kind>[+<kind>...]:<f|b> <destination>
//
// The files are in the destination's folder. The first process makes the
// pending call itself, or a child does with `@child`; every kind is one more
// process. No process coordinates them, so one kind with the first process as
// owner is a run of two processes.
//
// In a routed run each process announces its next call with an existence check
// of an absent `entries-*` name, and announces its answer the same way once it
// has printed it. The platform's order control (native/entry_order.rs) reads
// those names and forces the order. Natively nothing is announced: the other
// processes finish first and the pending call runs after them, which is one
// allowed order of independent calls and the reference for their answers.
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;
enum { MOST = 12 };
static int routed;
static const char *self;
static volatile sig_atomic_t handled, handler_rc, handler_size;
static int handler_fd = -1;

#define CHECK(x) do { if (!(x)) { \
    fprintf(stderr, "routed: entries precondition not met: line %d errno=%d\n", __LINE__, errno); \
    _exit(3); } } while (0)

static void say(const char *line) {
    size_t n = strlen(line);
    CHECK(write(STDERR_FILENO, line, n) == (ssize_t)n);
}

static void announce(const char *name) {
    if (!routed) return;
    CHECK(faccessat(AT_FDCWD, name, F_OK, AT_EACCESS | AT_SYMLINK_NOFOLLOW) == -1 && errno == ENOENT);
}

static void on_signal(int number) {
    (void)number;
    int saved = errno;
    struct stat st;
    memset(&st, 0, sizeof st);
    handler_rc = fstat(handler_fd, &st);
    handler_size = (sig_atomic_t)st.st_size;
    handled++;
    errno = saved;
}

// What the control must see next from a process of this kind: a call number, an
// interposer operation, or an event.
static const char *label(const char *kind) {
    static const char *const known[][2] = {
        {"open", "i1"},   {"read", "i2"},      {"write", "i3"},  {"close", "i4"},
        {"getfd", "i5"},  {"getcwd", "i6"},    {"seek", "i9"},   {"fstat", "c339"},
        {"stat", "c470"}, {"access", "c466"},  {"list", "c344"}, {"readlink", "c58"},
        {"pipe", "c339"}, {"return", "return"}, {"fork", "fork"}, {"spawn", "spawn"},
        {"end", "end"},   {"signal", "signal"}};
    for (size_t i = 0; i < sizeof known / sizeof *known; i++)
        if (!strcmp(known[i][0], kind)) return known[i][1];
    CHECK(!"a known kind");
    return NULL;
}

// One other process: open what the call needs, announce, call, print, acknowledge.
static void other(int index, const char *kind, int start, int pipe_fd) {
    char b[1024] = "", text[256] = "", line[400], name[64];
    struct stat st;
    DIR *dir = NULL;
    int fd = -1, rc = 0, e = 0, status = 0;
    if (!strcmp(kind, "write")) CHECK((fd = open("made.txt", O_RDWR)) >= 0);
    else if (!strcmp(kind, "list")) CHECK((dir = opendir("d")) != NULL);
    else CHECK((fd = open("data.txt", O_RDONLY)) >= 0);
    if (!strcmp(kind, "signal")) {
        handler_fd = fd;
        struct sigaction action = {.sa_handler = on_signal, .sa_flags = SA_RESTART};
        CHECK(!sigaction(SIGUSR1, &action, NULL));
    }
    CHECK(read(start, b, 1) == 1);
    b[0] = 0;
    snprintf(name, sizeof name, "entries-mark-%d-%s", index, label(kind));
    announce(name);
    errno = 0;
    if (!strcmp(kind, "open")) {
        int f = open("data.txt", O_RDONLY);
        e = f < 0 ? errno : 0;
        rc = f < 0 ? -1 : 0;
        if (!rc) {
            ssize_t n = read(f, b, 32);
            snprintf(text, sizeof text, "reads %zd <%s>", n, b);
        }
    } else if (!strcmp(kind, "read")) {
        rc = (int)read(fd, b, 2);
        e = rc < 0 ? errno : 0;
        snprintf(text, sizeof text, "<%s>", b);
    } else if (!strcmp(kind, "write")) {
        rc = (int)write(fd, "abc", 3);
        e = rc < 0 ? errno : 0;
    } else if (!strcmp(kind, "seek")) {
        rc = (int)lseek(fd, 3, SEEK_SET);
        e = rc < 0 ? errno : 0;
        ssize_t n = read(fd, b, 2);
        snprintf(text, sizeof text, "then %zd <%s>", n, b);
    } else if (!strcmp(kind, "close")) {
        rc = close(fd);
        e = rc ? errno : 0;
        errno = 0;
        int gone = fcntl(fd, F_GETFD);
        snprintf(text, sizeof text, "then getfd=%d errno=%d", gone, errno);
    } else if (!strcmp(kind, "getfd")) {
        rc = fcntl(fd, F_GETFD);
        e = rc < 0 ? errno : 0;
    } else if (!strcmp(kind, "getcwd")) {
        char *where = getcwd(b, sizeof b);
        rc = where ? 0 : -1;
        e = where ? 0 : errno;
        // The folder's own name differs between the two runs.
        snprintf(text, sizeof text, "absolute=%d", where && *where == '/');
    } else if (!strcmp(kind, "fstat") || !strcmp(kind, "pipe") || !strcmp(kind, "return")) {
        memset(&st, 0, sizeof st);
        rc = fstat(strcmp(kind, "fstat") ? pipe_fd : fd, &st);
        e = rc ? errno : 0;
        // How full a pipe is depends on who has read it, so only its type counts.
        snprintf(text, sizeof text, "type=%o size=%lld", st.st_mode & S_IFMT,
                 strcmp(kind, "fstat") ? 0LL : (long long)st.st_size);
    } else if (!strcmp(kind, "stat")) {
        memset(&st, 0, sizeof st);
        rc = fstatat(AT_FDCWD, "data.txt", &st, 0);
        e = rc ? errno : 0;
        snprintf(text, sizeof text, "type=%o size=%lld", st.st_mode & S_IFMT, (long long)st.st_size);
    } else if (!strcmp(kind, "access")) {
        rc = faccessat(AT_FDCWD, "data.txt", F_OK, 0);
        e = rc ? errno : 0;
    } else if (!strcmp(kind, "list")) {
        int seen = 0;
        struct dirent *entry;
        while ((errno = 0, entry = readdir(dir)))
            seen += !strcmp(entry->d_name, "a") + 10 * !strcmp(entry->d_name, "b") + 100;
        // NULL is the end of the listing only while errno is still 0.
        e = errno;
        rc = e ? -1 : 0;
        snprintf(text, sizeof text, "entries=%d", seen);
    } else if (!strcmp(kind, "readlink")) {
        rc = (int)readlink("link", b, sizeof b - 1);
        e = rc < 0 ? errno : 0;
        snprintf(text, sizeof text, "<%s>", b);
    } else if (!strcmp(kind, "fork")) {
        pid_t child = fork();
        if (!child) _exit(5);
        rc = child > 0 && waitpid(child, &status, 0) == child ? 0 : -1;
        e = rc ? errno : 0;
        snprintf(text, sizeof text, "status=%x", status);
    } else if (!strcmp(kind, "spawn")) {
        char *args[] = {(char *)self, "leaf", NULL};
        pid_t child;
        e = posix_spawn(&child, self, NULL, NULL, args, environ);
        rc = e ? -1 : 0;
        if (!rc) CHECK(waitpid(child, &status, 0) == child);
        snprintf(text, sizeof text, "status=%x", status);
    } else if (!strcmp(kind, "end")) {
        _exit(7);
    } else {  // "signal"
        rc = raise(SIGUSR1);
        e = rc ? errno : 0;
        snprintf(text, sizeof text, "handled=%d handler fstat rc=%d size=%d", (int)handled,
                 (int)handler_rc, (int)handler_size);
    }
    snprintf(line, sizeof line, "routed: entries other %d %s rc=%d errno=%d %s\n", index, kind, rc, e, text);
    say(line);
    snprintf(name, sizeof name, "entries-ack-%d", index);
    announce(name);
    _exit(0);
}

// The pending call. Its announcement carries every argument the control checks.
static void pending(const char *shape, int folder) {
    static const struct { const char *name; int stat, folder, flags, mask; } known[] = {
        {"exist", 0, 0, AT_EACCESS | AT_SYMLINK_NOFOLLOW, F_OK},
        {"readok", 0, 0, 0, R_OK},
        {"execok", 0, 0, AT_EACCESS, X_OK},
        {"stat", 1, 0, 0, 0},
        {"dirstat", 1, 1, 0, 0}};
    char name[96], line[256], text[64] = "";
    struct stat st;
    for (size_t i = 0; i < sizeof known / sizeof *known; i++) {
        if (strcmp(known[i].name, shape)) continue;
        int dir = known[i].folder ? folder : AT_FDCWD, rc;
        snprintf(name, sizeof name, "entries-gate-c%d-%s%d-%x-%x-gate.txt", known[i].stat ? 470 : 466,
                 dir < 0 ? "cwd" : "", dir < 0 ? 0 : dir, known[i].flags, known[i].mask);
        announce(name);
        errno = 0;
        if (known[i].stat) {
            memset(&st, 0, sizeof st);
            rc = fstatat(dir, "gate.txt", &st, known[i].flags);
            snprintf(text, sizeof text, "type=%o size=%lld", st.st_mode & S_IFMT, (long long)st.st_size);
        } else {
            rc = faccessat(dir, "gate.txt", known[i].mask, known[i].flags);
        }
        snprintf(line, sizeof line, "routed: entries pending %s rc=%d errno=%d %s\n", shape, rc,
                 rc ? errno : 0, text);
        say(line);
        return;
    }
    CHECK(!"a known pending call");
}

int main(int argc, char **argv) {
    if (argc == 2 && !strcmp(argv[1], "leaf")) return 5;
    CHECK(argc == 4);
    self = argv[0];
    routed = !strcmp(argv[1], "routed");
    char folder[1024], text[256], *rest, *kinds[MOST], name[64], line[400];
    // Nothing here bounds the time, so a run that hangs names its case first.
    snprintf(line, sizeof line, "routed: case %s\n", argv[2]);
    say(line);
    CHECK(strlcpy(folder, argv[3], sizeof folder) < sizeof folder && strrchr(folder, '/'));
    *strrchr(folder, '/') = 0;
    CHECK(!chdir(folder) && strlcpy(text, argv[2], sizeof text) < sizeof text);
    if (!strcmp(text, "last_call")) {
        // The check is the last file call of the whole run.
        say("routed: entries last call follows\n");
        _exit(faccessat(AT_FDCWD, "gate.txt", F_OK, AT_EACCESS | AT_SYMLINK_NOFOLLOW) ? 9 : 0);
    }
    char *shape = strtok_r(text, ":", &rest), *list = strtok_r(NULL, ":", &rest), *turn = rest;
    CHECK(shape && list && (!strcmp(turn, "f") || !strcmp(turn, "b")));
    char *child_owner = strstr(shape, "@child");
    if (child_owner) *child_owner = 0;
    int count = 0;
    for (char *k = strtok_r(list, "+", &rest); k; k = strtok_r(NULL, "+", &rest)) {
        CHECK(count < MOST);
        kinds[count++] = k;
    }
    // The folder gets its first change before any descriptor of it is opened.
    int made = open("made.txt", O_WRONLY | O_CREAT | O_EXCL, 0600);
    CHECK(made >= 0 && write(made, "made\n", 5) == 5 && !close(made));
    CHECK(!symlink("data.txt", "link"));
    int here = open(".", O_RDONLY | O_DIRECTORY), start[2], own[2], status;
    CHECK(here >= 0 && !pipe(start) && !pipe(own));
    pid_t child[MOST], owner = 0;
    if (child_owner) {
        CHECK((owner = fork()) >= 0);
        if (!owner) {
            char b;
            CHECK(read(own[0], &b, 1) == 1);
            pending(shape, here);
            _exit(0);
        }
    }
    for (int i = 0; i < count; i++) {
        CHECK((child[i] = fork()) >= 0);
        if (!child[i]) other(i + 1, kinds[i], start[0], start[0]);
    }
    snprintf(name, sizeof name, "entries-arm-%d-%s", count, turn);
    announce(name);
    // Routed, everyone announces itself now and the control decides. Natively
    // the pending call waits until the others have ended.
    CHECK(write(start[1], "................", (size_t)count) == count);
    if (routed && child_owner) CHECK(write(own[1], "!", 1) == 1);
    if (routed && !child_owner) pending(shape, here);
    for (int i = 0; i < count; i++) {
        CHECK(waitpid(child[i], &status, 0) == child[i]);
        snprintf(line, sizeof line, "routed: entries exit %d status=%x\n", i + 1, status);
        say(line);
    }
    if (!routed && child_owner) CHECK(write(own[1], "!", 1) == 1);
    if (!routed && !child_owner) pending(shape, here);
    if (child_owner) CHECK(waitpid(owner, &status, 0) == owner && !status);
    CHECK(waitpid(-1, NULL, WNOHANG) == -1 && errno == ECHILD);
    say("routed: entries done\n");
    return 0;
}
