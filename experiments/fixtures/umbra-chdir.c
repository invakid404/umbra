// A separate invocation for each starting directory. Keep answers visible even
// when the supervisor stops the run before posix_spawn can return.
#include <errno.h>
#include <fcntl.h>
#include <libproc.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;
#define CHECK(x) do { if (!(x)) { \
    printf("chdir: failed line=%d errno=%d\n", __LINE__, errno); exit(44); \
} } while (0)
#define IS(x) (strcmp(mode, x) == 0)

static char *exe;
static char parent[4096];

static void observe(const char *who, char *out) {
    struct proc_vnodepathinfo v = {0};
    CHECK(proc_pidinfo(getpid(), PROC_PIDVNODEPATHINFO, 0, &v, sizeof v) == sizeof v);
    CHECK(strlcpy(out, v.pvi_cdir.vip_path, 4096) < 4096);
    char cwd[4096];
    printf("chdir: %s kernel=%s getcwd=%s\n", who, out,
           getcwd(cwd, sizeof cwd) ? cwd : "(failed)");
}

static void put(const char *name) {
    int fd = open(name, O_WRONLY | O_CREAT | O_EXCL, 0644);
    CHECK(fd >= 0);
    CHECK(write(fd, "witness", 7) == 7);
    CHECK(close(fd) == 0);
}

static void readback(const char *name, const char *want) {
    char buf[64];
    int fd = open(name, O_RDONLY);
    CHECK(fd >= 0);
    ssize_t n = read(fd, buf, sizeof buf);
    printf("chdir: read %s bytes=%zd\n", name, n);
    CHECK(n == (ssize_t)strlen(want) && !memcmp(buf, want, n));
    CHECK(read(fd, buf, 1) == 0 && close(fd) == 0);
}

static int add_directory(posix_spawn_file_actions_t *actions, const char *name) {
    int fd = -1;
    if (!name) {
        fd = open(".", O_RDONLY | O_DIRECTORY);
        CHECK(fd >= 0);
    }
#if __MAC_OS_X_VERSION_MIN_REQUIRED >= 260000
    return name ? posix_spawn_file_actions_addchdir(actions, name)
                : posix_spawn_file_actions_addfchdir(actions, fd);
#else
#if __MAC_OS_X_VERSION_MAX_ALLOWED >= 260000
    if (__builtin_available(macOS 26.0, *)) {
        return name ? posix_spawn_file_actions_addchdir(actions, name)
                    : posix_spawn_file_actions_addfchdir(actions, fd);
    }
#endif
    return name ? posix_spawn_file_actions_addchdir_np(actions, name)
                : posix_spawn_file_actions_addfchdir_np(actions, fd);
#endif
}

static void start(const char *first, const char *second, int bad_dup,
                  int want, const char *operation) {
    posix_spawn_file_actions_t actions;
    CHECK(!posix_spawn_file_actions_init(&actions));
    if (bad_dup < 0) CHECK(!posix_spawn_file_actions_adddup2(&actions, 999, 1));
    if (first) CHECK(!add_directory(&actions, !strcmp(first, "(fd)") ? NULL : first));
    if (second) CHECK(!add_directory(&actions, second));
    if (bad_dup > 0) CHECK(!posix_spawn_file_actions_adddup2(&actions, 999, 1));
    printf("chdir: added=0 first=%s second=%s dup=%d want=%d\n",
           first ? first : "(plain)", second ? second : "-", bad_dup, want);
    char *args[] = {exe, "child", (char *)operation, NULL};
    pid_t pid = -1;
    int status = -1;
    int answer = posix_spawn(&pid, exe, &actions, NULL, args, environ);
    if (!answer) CHECK(waitpid(pid, &status, 0) == pid);
    printf("chdir: answer=%d pid=%d status=%d\n", answer, pid, status);
    CHECK(answer == want);
    if (answer) {
        errno = 0;
        int w = waitpid(-1, &status, WNOHANG);
        printf("chdir: wait=%d errno=%d\n", w, errno);
        CHECK(pid == -1 && (w == 0 || (w == -1 && errno == ECHILD)));
    } else {
        CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 0);
    }
    CHECK(!posix_spawn_file_actions_destroy(&actions));
    char now[4096];
    observe("parent", now);
    CHECK(!strcmp(now, parent));
    readback("parent-only", "parent");
}

int main(int argc, char **argv) {
    setbuf(stdout, NULL);
    CHECK(argc >= 2);
    exe = argv[0];
    const char *mode = argv[1];
    if (IS("child")) {
        observe("child", parent);
        const char *op = argv[2];
        if (!strcmp(op, "root")) readback("parent-only", "parent");
        if (!strcmp(op, "warm")) readback("warm", "witness");
        if (!strcmp(op, "warm") || !strcmp(op, "base")) readback("base", "base");
        if (strcmp(op, "root")) put("proof");
        return 0;
    }
    observe("initial", parent);
    char absolute[5000], deep[1024] = {0};
    const char *dir = "src", *second = NULL, *op = "base";
    int want = 0, dup = 0;
    if (strstr(mode, "warm")) {
        put("src/warm");
        op = "warm";
        if (IS("plain_warm")) start(NULL, NULL, 0, 0, "root");
    }
    if (IS("made") || IS("made_absolute") || IS("long") || IS("recreated")) {
        dir = "made";
        if (IS("recreated")) {
            dir = "old";
            CHECK(!unlinkat(AT_FDCWD, dir, AT_REMOVEDIR));
        }
        if (IS("long")) {
            dir = deep;
            for (int i = 0; i < 5; i++) {
                if (i) strcat(deep, "/");
                memset(deep + strlen(deep), 'x', 150);
                CHECK(!mkdir(deep, 0755));
            }
        } else CHECK(!mkdir(dir, 0755));
        op = "store";
    } else if (IS("two")) {
        second = "..";
        op = "root";
    } else if (IS("link") || IS("loop")) {
        dir = "alias";
        CHECK(!symlink(IS("loop") ? "alias" : "src", dir));
        if (IS("loop")) want = ELOOP;
    } else if (IS("host_link")) dir = "../host-link";
    else if (IS("fd")) dir = "(fd)";
    else if (IS("file") || IS("intermediate")) {
        put("file");
        dir = IS("file") ? "file" : "file/x";
        want = ENOTDIR;
    } else if (IS("review_root")) {
        CHECK(snprintf(deep, sizeof deep, "/..%s/src", parent) < (int)sizeof deep);
        dir = deep;
    } else if (IS("review_missing_parent")) {
        dir = "missing/../src";
        want = ENOENT;
    } else if (IS("review_owner_parent") || IS("review_owner_child")) {
        CHECK(geteuid() != 0);
        dir = IS("review_owner_parent") ? "../locked/.." : "../locked/child";
        want = EACCES;
    } else if (IS("review_device") || IS("review_device_child") || IS("review_device_dup")) {
        dir = IS("review_device_child") ? "/dev/null/x" : "/dev/null";
        if (IS("review_device_dup")) dup = -1;
        want = dup ? EBADF : ENOTDIR;
    } else if (IS("review_component") || IS("review_component_warm") ||
               IS("component_1023") || IS("component_1023_warm")) {
        memset(deep, 'x', strstr(mode, "1023") ? 1023 : 800);
        dir = deep;
        want = ENAMETOOLONG;
    } else if (IS("denied") || IS("denied_parent") || IS("denied_store")) {
        if (IS("denied_store")) CHECK(!mkdir("locked", 0400));
        dir = IS("denied_parent") ? "../locked/.." : IS("denied_store") ? "locked" : "../locked";
        want = EACCES;
    } else if (IS("hidden")) {
        dir = "old";
        CHECK(!unlinkat(AT_FDCWD, dir, AT_REMOVEDIR));
        want = ENOENT;
    } else if (IS("second_failure")) {
        second = "parent-only";
        want = ENOENT;
    } else if (IS("missing") || IS("empty") || IS("first_failure") ||
               IS("bad_dup_first") || IS("bad_dup_last")) {
        dir = IS("empty") ? "" : "missing";
        if (IS("first_failure")) second = "src";
        dup = IS("bad_dup_first") ? -1 : IS("bad_dup_last");
        want = dup < 0 ? EBADF : ENOENT;
    }
    snprintf(absolute, sizeof absolute, "%s/%s", parent, dir);
    if (!IS("plain_warm")) {
        start(strstr(mode, "abs") ? absolute : dir, second, dup, want, op);
        if (want) start("src", NULL, 0, 0, "base");
        if (strcmp(op, "root")) {
            snprintf(absolute, sizeof absolute, "%s/proof", !strcmp(op, "store") ? dir : "src");
            readback(absolute, "witness");
            CHECK(open("proof", O_RDONLY) == -1 && errno == ENOENT);
        }
    }
    start(NULL, NULL, 0, 0, "root");
    printf("chdir: PASS %s\n", mode);
    return 0;
}
