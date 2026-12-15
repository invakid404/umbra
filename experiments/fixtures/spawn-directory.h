#include <sys/stat.h>

/* Shared by the native control and the routed reading. */
static int directory_parent(const char *which, const char *root, const char *helper) {
#define CASE(name) (!strcmp(which, name))
#define CHECK(expr) do { if (!(expr)) { dprintf(2, "routed: line %d %s errno=%d\n", __LINE__, #expr, errno); return 42; } } while (0)
    char target[4096], leaf[128], sibling[4096], parent[4096];
    snprintf(target, sizeof target, "%s/src", root);
    snprintf(leaf, sizeof leaf, "mark-%s", strrchr(root, '/') + 1);
    snprintf(sibling, sizeof sibling, "%s-sibling/old", root);
    CHECK(chdir(root) == 0);
    posix_spawn_file_actions_t actions;
    posix_spawnattr_t attr;
    CHECK(!posix_spawn_file_actions_init(&actions));
    CHECK(!posix_spawnattr_init(&attr));
#define ACTION(op, ...) CHECK(!posix_spawn_file_actions_add##op(&actions, __VA_ARGS__))
    int git = CASE("git"), valid = !strncmp(which, "valid_orders_", 13);
    int in[2], out[2], err[2];
    if (git || valid) CHECK(!pipe(out));
    if (git) {
        CHECK(!pipe(in) && !pipe(err));
        CHECK(write(in[1], "I", 1) == 1);
        sigset_t defaults;
        sigemptyset(&defaults);
        sigaddset(&defaults, SIGPIPE);
        CHECK(!posix_spawnattr_setsigdefault(&attr, &defaults));
        CHECK(!posix_spawnattr_setpgroup(&attr, 0));
        CHECK(!posix_spawnattr_setflags(&attr, POSIX_SPAWN_SETPGROUP | POSIX_SPAWN_SETSIGDEF));
        ACTION(dup2, in[0], 0);
        ACTION(dup2, out[1], 1);
        ACTION(dup2, err[1], 2);
    }
    if (valid) {
        CHECK(dup2(out[1], 91) == 91 && fcntl(90, F_GETFD) == -1 && errno == EBADF);
        if (CASE("valid_orders_dup_first")) ACTION(dup2, out[1], 90);
        else ACTION(close, 91);
    }
    int expected = 0;
    const char *path = "src";
    if (git || CASE("absolute")) path = target;
    if (CASE("accepts") || CASE("accepts_late")) {
        if (CASE("accepts_late")) ACTION(dup2, 1, 100);
        snprintf(target, sizeof target, "%s", root);
        path = target;
    }
    if (CASE("created") || CASE("parent_exec")) {
        CHECK(!mkdir("made", 0700));
        snprintf(target, sizeof target, "%s/made", root);
        path = "made";
        if (CASE("parent_exec")) {
            CHECK(!chdir("src"));
            path = "../made";
        }
    }
    if (CASE("warm_base")) {
        int fd = open("src/warm", O_CREAT|O_EXCL|O_WRONLY, 0600);
        CHECK(fd >= 0 && !close(fd));
    }
    if (CASE("chain_link")) {
        CHECK(!symlink("src", "link"));
        ACTION(chdir_np, "link");
        path = ".";
    }
    if (CASE("chain_reset")) {
        ACTION(chdir_np, "src");
        ACTION(chdir_np, root);
    }
    if (CASE("parent_renamed") || CASE("no_search_copied")) {
        if (CASE("parent_renamed")) {
            CHECK(!chdir(sibling));
            snprintf(target, sizeof target, "%s-sibling/moved/child", root);
            path = "child";
        } else {
            char warm[4096];
            snprintf(warm, sizeof warm, "%s/warm", sibling);
            int fd = open(warm, O_CREAT|O_EXCL|O_WRONLY, 0600);
            CHECK(fd >= 0 && write(fd, "W", 1) == 1 && !close(fd));
            path = sibling;
            expected = EACCES;
        }
        dprintf(1, "routed: barrier\n");
        char go;
        CHECK(read(0, &go, 1) == 1 && go == 'G');
    }
    if (CASE("no_search_created")) {
        CHECK(!mkdir("private", 0600));
        path = "private";
        expected = EACCES;
    }
    if (CASE("no_search") || CASE("no_search_dotdot")) {
        path = CASE("no_search") ? "closed" : "closed/..";
        expected = EACCES;
    }
    if (CASE("file")) { path = "seed.txt"; expected = ENOTDIR; }
    if (CASE("missing") || CASE("chain_bad_fd") || !strncmp(which, "dup_", 4) || !strncmp(which, "close_", 6)) {
        path = "missing";
        expected = ENOENT;
        if (CASE("chain_bad_fd")) ACTION(chdir_np, "src");
        if (CASE("dup_before") || CASE("chain_bad_fd")) { ACTION(dup2, 3999, 90); expected = EBADF; }
        if (CASE("close_before")) { ACTION(close, 3999); expected = EBADF; }
    }
    ACTION(chdir_np, path);
    if (CASE("dup_after")) ACTION(dup2, 3999, 90);
    if (CASE("close_after")) ACTION(close, 3999);
    if (CASE("valid_orders_dup_first")) ACTION(close, 91);
    if (CASE("valid_orders_close_first")) ACTION(dup2, out[1], 90);
    CHECK(getcwd(parent, sizeof parent));
    char *args[] = {(char *)helper, "directory-start", (char *)which, target, leaf, NULL};
    pid_t pid = -1;
    dprintf(1, "routed: %s CHDIR %s expected=%d\n", which, path, expected);
    int rc = posix_spawn(&pid, helper, &actions, git ? &attr : NULL, args, environ);
    dprintf(1, "routed: spawn=%d pid=%d\n", rc, pid);
    CHECK(rc == expected);
    if (expected) {
        /* Like the local control, allow the failed start to be awaiting reap. */
        int unused;
        errno = 0;
        int waited = waitpid(-1, &unused, WNOHANG), error = errno;
        dprintf(1, "routed: failed start wait=%d errno=%d\n", waited, error);
        CHECK(pid == -1 && (waited == 0 || (waited == -1 && error == ECHILD)));
        args[1] = "directory-followup";
        args[3] = parent;
        CHECK(!posix_spawn(&pid, helper, NULL, NULL, args, environ));
    }
    int status;
    CHECK(waitpid(pid, &status, 0) == pid);
    dprintf(1, "routed: wait=%d\n", status);
    CHECK(!status);
    char byte;
    if (git || valid) {
        CHECK(!close(out[1]) && read(out[0], &byte, 1) == 1 && byte == (git ? 'O' : 'D'));
        if (git) {
            CHECK(!close(err[1]) && read(err[0], &byte, 1) == 1 && byte == 'E');
            CHECK(fcntl(in[0], F_GETFD) >= 0 && fcntl(in[1], F_GETFD) >= 0);
        } else CHECK(fcntl(91, F_GETFD) >= 0 && fcntl(90, F_GETFD) == -1 && errno == EBADF);
    }
    return 0;
#undef ACTION
#undef CHECK
#undef CASE
}
