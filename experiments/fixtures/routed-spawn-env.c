// Spawns with a descriptor and a chosen environment, for paired native and
// routed runs. The parent records each answer; each child checks its exact
// environment, directory, group, signals and pipes before it writes a file.
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <signal.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

#define KEY "DYLD_INSERT_LIBRARIES="
#define FLAGS (POSIX_SPAWN_CLOEXEC_DEFAULT | POSIX_SPAWN_SETSIGDEF | POSIX_SPAWN_SETPGROUP)
// The bytes Umbra leaves after a CHDIR and three DUP2 records.
#define TAIL (81920 - 416 - 8 - 4 * 1040)
#define EXTRA_FD 50

extern char **environ;
extern int posix_spawn_file_actions_addchdir_np(posix_spawn_file_actions_t *, const char *);

static const char *self, *root;
static char setting[PATH_MAX + 32]; // This program's own entry.
static int routed;
static char answers[4096];

struct launch {
    const char *file;
    char **list;
    const char *dir; // No CHDIR action when null.
    short flags;
    int closed;     // Start with a DUP2 from a closed descriptor.
    int unreadable; // The list cannot be read back.
    int nested;     // The child starts a child: 1 with the same list, 2 with its own.
    int args;       // The child's arguments: 1 null, 2 none, 3 cannot be read.
};

static int has_setting(char **list) {
    for (; list && *list; list++)
        if (!strncmp(*list, KEY, strlen(KEY))) return 1;
    return 0;
}

// Without CLOEXEC_DEFAULT in its flags a call has attributes and no actions.
// Returns 0 when the call answers `expected` and a started child succeeds.
static int launch(struct launch l, int expected) {
    char group[32], flags[32], cwd[PATH_MAX];
    int count = 0, p[3][2], extra[2], status = 0, piped = l.flags & POSIX_SPAWN_CLOEXEC_DEFAULT;
    while (!l.unreadable && l.list && l.list[count]) count++;
    char **args = calloc(count + 11, sizeof *args), **before = calloc(count + 1, sizeof *before);
    if (!args || !before || !getcwd(cwd, sizeof cwd)) return 10;
    snprintf(group, sizeof group, "%d", getpgrp());
    snprintf(flags, sizeof flags, "%d", l.flags);
    char *fixed[] = {(char *)self, "child", (char *)root, (char *)l.file, l.nested == 2 ? "2" : l.nested ? "1" : "0", flags, group,
                     (char *)(l.dir ? l.dir : cwd), routed && !has_setting(l.unreadable ? NULL : l.list) ? setting : ""};
    memcpy(args, fixed, sizeof fixed);
    for (int i = 0; i < count; i++) {
        args[9 + i] = l.list[i];
        if (!(before[i] = strdup(l.list[i]))) return 10;
    }

    posix_spawn_file_actions_t actions;
    posix_spawnattr_t attr;
    sigset_t defaults;
    if (posix_spawn_file_actions_init(&actions) || posix_spawnattr_init(&attr)) return 11;
    if (l.closed && posix_spawn_file_actions_adddup2(&actions, 200, 0)) return 11;
    if (l.dir && posix_spawn_file_actions_addchdir_np(&actions, l.dir)) return 11;
    for (int i = 0; i < 3; i++) {
        if (pipe(p[i]) || fcntl(p[i][0], F_SETFD, FD_CLOEXEC) || fcntl(p[i][1], F_SETFD, FD_CLOEXEC) ||
            (piped && posix_spawn_file_actions_adddup2(&actions, p[i][i != 0], i))) return 12;
    }
    // Only CLOEXEC_DEFAULT keeps this descriptor from the child.
    if (pipe(extra) || dup2(extra[0], EXTRA_FD) != EXTRA_FD || close(extra[0]) || close(extra[1])) return 12;
    sigemptyset(&defaults);
    sigaddset(&defaults, SIGPIPE);
    if (signal(SIGPIPE, SIG_IGN) == SIG_ERR || posix_spawnattr_setpgroup(&attr, 0) ||
        posix_spawnattr_setsigdefault(&attr, &defaults) || posix_spawnattr_setflags(&attr, l.flags) ||
        write(p[0][1], "i", 1) != 1) return 13;

    char *none[] = {NULL}, **sent[] = {args, NULL, none, (char **)8};
    pid_t pid = -1;
    errno = 0;
    int answer = posix_spawn(&pid, self, piped ? &actions : NULL, &attr, sent[l.args], l.list), error = errno;
    for (int i = 0; i < 3; i++) close(p[i][i != 0]);
    close(p[0][1]);
    if (!answer) {
        if (pid <= 0 || waitpid(pid, &status, 0) != pid) return 14;
        char out = 0, err = 0;
        if (!status && piped && (read(p[1][0], &out, 1) != 1 || out != 'o' || read(p[2][0], &err, 1) != 1 || err != 'e'))
            return 15;
    }
    snprintf(answers + strlen(answers), sizeof answers - strlen(answers), "%s answer=%d errno=%d wait=%d child id kept=%d\n",
             l.file, answer, error, status, pid == -1);
    close(p[1][0]);
    close(p[2][0]);
    close(EXTRA_FD);
    // The caller's list and this program's own setting stay as they were.
    for (int i = 0; i < count; i++) {
        if (l.list[i] != args[9 + i] || strcmp(l.list[i], before[i])) return 16;
        free(before[i]);
    }
    if (!l.unreadable && l.list && l.list[count]) return 16;
    const char *now = getenv("DYLD_INSERT_LIBRARIES");
    if (strcmp(setting + strlen(KEY), now ? now : "")) return 17;
    posix_spawnattr_destroy(&attr);
    posix_spawn_file_actions_destroy(&actions);
    free(before);
    free(args);
    return answer != expected ? 18 : status ? 19 : 0;
}

static int child(int argc, char **argv) {
    // child ROOT FILE NESTED FLAGS PARENT_GROUP CWD RESTORED LIST...
    char cwd[PATH_MAX], path[PATH_MAX], c;
    int count = argc - 9, flags = atoi(argv[5]);
    const char *restored = argv[8];
    for (int i = 0; i < count; i++)
        if (!environ[i] || strcmp(environ[i], argv[9 + i])) return 30;
    if (*restored && (!environ[count] || strcmp(environ[count++], restored))) return 31;
    if (environ[count]) return 32;
    if (!getcwd(cwd, sizeof cwd) || strcmp(cwd, argv[7])) return 33;
    if (getpgrp() != (flags & POSIX_SPAWN_SETPGROUP ? getpid() : atoi(argv[6]))) return 34;
    struct sigaction action;
    if (sigaction(SIGPIPE, NULL, &action) || action.sa_handler != SIG_DFL) return 35;
    int piped = flags & POSIX_SPAWN_CLOEXEC_DEFAULT;
    if (piped && (fcntl(EXTRA_FD, F_GETFD) != -1 || errno != EBADF)) return 36;
    if (piped && (read(0, &c, 1) != 1 || c != 'i' || write(1, "o", 1) != 1 || write(2, "e", 1) != 1)) return 37;
    if (atoi(argv[4])) {
        // Pass the same list again, without the restored entry, or pass on
        // this child's own environment as it is.
        char **list = atoi(argv[4]) == 2 ? environ : argv + 9;
        return launch((struct launch){argv[3], list, piped ? argv[7] : NULL, flags}, 0);
    }
    snprintf(path, sizeof path, "%s/%s", root, argv[3]);
    int fd = open(path, O_CREAT | O_EXCL | O_WRONLY, 0600);
    return fd < 0 || write(fd, "X", 1) != 1 || close(fd) ? 38 : 0;
}

// A child started without arguments finds its root in its environment.
static int bare_child(void) {
    char path[PATH_MAX], c;
    const char *at = getenv("SPAWN_ROOT");
    if (!at || read(0, &c, 1) != 1 || c != 'i' || write(1, "o", 1) != 1 || write(2, "e", 1) != 1) return 40;
    snprintf(path, sizeof path, "%s/answer", at);
    int fd = open(path, O_CREAT | O_EXCL | O_WRONLY, 0600);
    return fd < 0 || write(fd, "X", 1) != 1 || close(fd) ? 41 : 0;
}

// Two parents that start a child at the same time.
static int overlap(char **list, const char *dir) {
    const char *names[] = {"first", "second"};
    pid_t parents[2];
    int bad = 0;
    for (int i = 0; i < 2; i++) {
        if ((parents[i] = fork()) < 0) return 22;
        if (!parents[i]) _exit(launch((struct launch){names[i], list, dir, FLAGS}, 0));
    }
    for (int i = 0; i < 2; i++) {
        int status = 0;
        if (waitpid(parents[i], &status, 0) != parents[i] || status) bad = 23;
    }
    snprintf(answers, sizeof answers, "overlap parents=2 bad=%d\n", bad);
    return bad;
}

// An entry that brings `rest` bytes of list to `over` more than TAIL.
static char *padding(size_t rest, int over) {
    size_t len = TAIL - rest - 1 + over;
    char *pad = malloc(len + 1);
    if (!pad) exit(20);
    memset(pad, 'x', len);
    memcpy(pad, "PAD=", 4);
    pad[len] = 0;
    return pad;
}

static int run(const char *mode, const char *dir, const char *missing) {
    char *marker[] = {"CASE_MARK=ok", NULL}, *exact[] = {setting, NULL}, *empty[] = {NULL};
    char *repeated[] = {"SAME=first", "EMPTY=", "SAME=second", "PAIR=a=b=", NULL};
    // Two entries, their terminator and the setting's own bytes.
    size_t rest = 3 * 8 + strlen(setting) + 1;
    int bad = 0;
    if (!strcmp(mode, "drop")) return launch((struct launch){"answer", marker, dir, FLAGS, .nested = 1}, 0);
    if (!strcmp(mode, "entries")) {
        if ((bad = launch((struct launch){"empty", empty, dir, FLAGS, .nested = 1}, 0))) return bad;
        if ((bad = launch((struct launch){"repeated", repeated, dir, FLAGS, .nested = 1}, 0))) return bad;
        if ((bad = launch((struct launch){"no-chdir", marker, NULL, FLAGS, .nested = 1}, 0))) return bad;
        if ((bad = launch((struct launch){"inherits", marker, dir, FLAGS, .nested = 2}, 0))) return bad;
        short plain = FLAGS & ~POSIX_SPAWN_CLOEXEC_DEFAULT;
        if ((bad = launch((struct launch){"attributes", marker, NULL, plain, .nested = 1}, 0))) return bad;
        return launch((struct launch){"no-group", marker, dir, FLAGS & ~POSIX_SPAWN_SETPGROUP, .nested = 1}, 0);
    }
    if (!strncmp(mode, "keep-", 5)) {
        char *list[] = {"FIRST=1", setting, "LAST=1", NULL};
        char two[sizeof setting + 32];
        snprintf(two, sizeof two, "%s%s/usr/lib/libz.1.dylib", setting, setting[strlen(KEY)] ? ":" : "");
        if (!strcmp(mode, "keep-empty")) list[1] = KEY;
        if (!strcmp(mode, "keep-repeated")) list[2] = setting;
        if (!strcmp(mode, "keep-different")) list[1] = KEY "/usr/lib/libz.1.dylib";
        if (!strcmp(mode, "keep-list")) list[1] = two;
        return launch((struct launch){"answer", list, dir, FLAGS}, 0);
    }
    if (!strcmp(mode, "actions")) {
        if ((bad = launch((struct launch){"closed", marker, dir, FLAGS, .closed = 1}, EBADF))) return bad;
        if ((bad = launch((struct launch){"missing", marker, missing, FLAGS}, ENOENT))) return bad;
        if ((bad = launch((struct launch){"both", marker, missing, FLAGS, .closed = 1}, EBADF))) return bad;
        return launch((struct launch){"answer", exact, dir, FLAGS}, 0);
    }
    if (!strcmp(mode, "null")) return launch((struct launch){"answer", NULL, dir, FLAGS}, 0);
    if (!strcmp(mode, "malformed")) {
        char *entry[] = {"CASE_MARK=ok", (char *)1, NULL};
        size_t page = getpagesize();
        char *map = mmap(NULL, 2 * page, PROT_READ | PROT_WRITE, MAP_ANON | MAP_PRIVATE, -1, 0);
        if (map == MAP_FAILED || mprotect(map + page, page, PROT_NONE)) return 21;
        char **open_end = (char **)(map + page) - 1;
        *open_end = marker[0];
        if ((bad = launch((struct launch){"table", (char **)8, dir, FLAGS, .unreadable = 1}, EFAULT))) return bad;
        if ((bad = launch((struct launch){"entry", entry, dir, FLAGS, .unreadable = 1}, EFAULT))) return bad;
        if ((bad = launch((struct launch){"open-end", open_end, dir, FLAGS, .unreadable = 1}, EFAULT))) return bad;
        if ((bad = launch((struct launch){"arguments", marker, dir, FLAGS, .args = 3}, EFAULT))) return bad;
        return launch((struct launch){"answer", exact, dir, FLAGS}, 0);
    }
    if (!strncmp(mode, "entry-", 6)) {
        char *list[] = {"CASE_MARK=ok", "BROKEN", "LAST=1", NULL};
        if (!strcmp(mode, "entry-no-name")) list[1] = "=value";
        if (!strcmp(mode, "entry-empty")) list[1] = "";
        return launch((struct launch){"answer", list, dir, FLAGS}, 0);
    }
    if (!strncmp(mode, "args-", 5)) {
        char at[PATH_MAX + 16];
        snprintf(at, sizeof at, "SPAWN_ROOT=%s", root);
        int args = strcmp(mode, "args-null") ? 2 : 1;
        return launch((struct launch){"answer", (char *[]){at, NULL}, dir, FLAGS, .args = args}, 0);
    }
    if (!strcmp(mode, "overlap")) return overlap(marker, dir);
    if (!strcmp(mode, "region")) {
        const char *names[] = {"below", "at", "over"};
        for (int over = -1; over <= 1; over++) {
            char *list[] = {padding(rest, over), setting, NULL};
            if ((bad = launch((struct launch){names[over + 1], list, dir, FLAGS}, 0))) return bad;
        }
        return 0;
    }
    // Half the tail is left over once the setting is added.
    if (!strcmp(mode, "region-large"))
        return launch((struct launch){"answer", (char *[]){padding(rest, -TAIL / 2), NULL}, dir, FLAGS}, 0);
    if (!strcmp(mode, "region-over"))
        return launch((struct launch){"answer", (char *[]){padding(rest, 1), NULL}, dir, FLAGS}, 0);
    if (!strcmp(mode, "lifetime")) {
        if ((bad = launch((struct launch){"answer", marker, dir, FLAGS}, 0))) return bad;
        if ((bad = launch((struct launch){"failed", marker, missing, FLAGS}, ENOENT))) return bad;
        if ((bad = launch((struct launch){"keep", exact, dir, FLAGS}, 0))) return bad;
        // Too long for the setting, and refused by the kernel before a child runs.
        return launch((struct launch){"no-fit", (char *[]){padding(rest, 1), NULL}, missing, FLAGS}, ENOENT);
    }
    return 3;
}

int main(int argc, char **argv) {
    if (!argc) return bare_child();
    if (argc < 4) return 2;
    const char *lib = getenv("DYLD_INSERT_LIBRARIES");
    snprintf(setting, sizeof setting, KEY "%s", lib ? lib : "");
    routed = lib && strstr(lib, "/libumbra_interpose.dylib");
    self = argv[0];
    root = argv[2];
    if (!strcmp(argv[1], "child")) return argc < 9 ? 2 : child(argc, argv);
    char dir[PATH_MAX], missing[PATH_MAX], path[PATH_MAX];
    self = argv[3];
    snprintf(dir, sizeof dir, "%s/target", root);
    snprintf(missing, sizeof missing, "%s/missing", root);
    snprintf(path, sizeof path, "%s/parent", root);
    int bad = run(argv[1], dir, missing);
    fprintf(stderr, "routed: spawn-env %s step=%d\n", argv[1], bad);
    int fd = open(path, O_CREAT | O_EXCL | O_WRONLY, 0600);
    size_t len = strlen(answers);
    if (fd < 0 || write(fd, answers, len) != (ssize_t)len || close(fd)) return 4;
    return bad;
}
