#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <stdlib.h>

static int answer(const char *label, int value) {
    int saved = errno;
    printf("dirfd: %s answer=%d errno=%d\n", label, value, saved);
    return value;
}

int main(int argc, char **argv) {
    setbuf(stdout, NULL);
    assert(argc == 2 || argc == 3);
    errno = 0;
    int workspace = answer("workspace open", open(argv[1], O_RDONLY | O_DIRECTORY));
    assert(workspace >= 0);
    if (argc == 3 && strcmp(argv[2], "retired") == 0) {
        char path[4096], replacement[8192];
        snprintf(path, sizeof(path), "%s/empty", argv[1]);
        snprintf(replacement, sizeof(replacement), "%s/child", path);
        int old = answer("old directory", open(path, O_RDONLY | O_DIRECTORY));
        assert(old >= 0);
        assert(answer("remove", unlinkat(AT_FDCWD, path, AT_REMOVEDIR)) == 0);
        assert(answer("recreate", mkdir(path, 0700)) == 0);
        int changed = answer("old fchdir", fchdir(old));
        if (changed == 0)
            answer("relative create", open("child", O_CREAT | O_EXCL | O_RDWR, 0600));
        int child = answer("replacement child", open(replacement, O_RDONLY));
        assert(child == -1 && errno == ENOENT);
        return 0;
    }
    if (argc == 3 && (strcmp(argv[2], "dup") == 0 || strcmp(argv[2], "dup-close") == 0)) {
        int copy = answer("directory copy", dup(workspace));
        assert(copy >= 0);
        if (strcmp(argv[2], "dup-close") == 0) {
            int result = answer("close original", close(workspace));
            assert(result == 0);
        }
        int file = answer("copy relative", openat(copy, "Cargo.toml", O_RDONLY));
        assert(file >= 0);
        puts("dirfd: copy complete");
        return 0;
    }
    if (argc == 3 && strcmp(argv[2], "aliases") == 0) {
        char real[4096], alias[8192];
        assert(realpath(argv[1], real));
        snprintf(alias, sizeof(alias), "/System/Volumes/Data%s", real);
        int other = answer("alias directory", open(alias, O_RDONLY | O_DIRECTORY));
        assert(other >= 0);
        struct stat left, right;
        assert(fstat(workspace, &left) == 0 && fstat(other, &right) == 0);
        printf("dirfd: alias identity agrees=%d\n", left.st_dev == right.st_dev && left.st_ino == right.st_ino);
        assert(left.st_dev == right.st_dev && left.st_ino == right.st_ino);
        int file = answer("alias relative", openat(workspace, "Cargo.toml", O_RDONLY));
        assert(file >= 0);
        return 0;
    }
    if (argc == 3 && strcmp(argv[2], "kinds") == 0) {
        char file_path[4096];
        snprintf(file_path, sizeof(file_path), "%s/Cargo.toml", argv[1]);
        int file = answer("regular open", open(file_path, O_RDONLY));
        assert(file >= 0);
        int pipes[2], sockets[2];
        assert(pipe(pipes) == 0);
        assert(socketpair(AF_UNIX, SOCK_STREAM, 0, sockets) == 0);
        int closed = dup(file);
        assert(closed >= 0 && close(closed) == 0);
        int descriptors[] = {file, pipes[0], sockets[0], closed};
        const char *names[] = {"regular", "pipe", "socket", "closed"};
        for (int i = 0; i < 4; i++) {
            errno = 0;
            int result = openat(descriptors[i], "dirfd-child", O_CREAT | O_WRONLY, 0600);
            int error = errno;
            printf("dirfd: %s openat answer=%d errno=%d\n", names[i], result, error);
            assert(result == -1);
            errno = 0;
            result = mkdirat(descriptors[i], "dirfd-child", 0700);
            error = errno;
            printf("dirfd: %s mkdirat answer=%d errno=%d\n", names[i], result, error);
            assert(result == -1);
        }
        errno = 0;
        int absent = openat(workspace, "dirfd-child", O_RDONLY);
        int absent_errno = errno;
        answer("non-directory calls left child absent", absent);
        assert(absent == -1 && absent_errno == ENOENT);
        puts("dirfd: kinds complete");
        return 0;
    }
    if (argc == 3 && (strcmp(argv[2], "chdir") == 0 || strcmp(argv[2], "fchdir") == 0)) {
        char destination[4096];
        snprintf(destination, sizeof(destination), "%s/src", argv[1]);
        int directory = answer("cwd directory", open(destination, O_RDONLY | O_DIRECTORY));
        assert(directory >= 0);
        int moved = strcmp(argv[2], "chdir") == 0 ? chdir(destination) : fchdir(directory);
        answer("cwd changed", moved);
        assert(moved == 0);
        errno = 0;
        int wrong = open("Cargo.toml", O_RDONLY);
        int saved = errno;
        answer("launch file absent after cwd", wrong);
        assert(wrong == -1 && saved == ENOENT);
        int correct = answer("relative open after cwd", open("lib.rs", O_RDONLY));
        assert(correct >= 0);
        close(correct);
        puts("dirfd: cwd complete");
        return 0;
    }
    if (argc == 3) {
        errno = 0;
        int verified = answer("recorded relative before reuse",
                              openat(workspace, "Cargo.toml", O_RDONLY));
        assert(verified >= 0);
        assert(close(verified) == 0);
        int pair[2];
        int old = workspace;
        if (strcmp(argv[2], "reuse") == 0) {
            errno = 0;
            int result = answer("close before pipe", close(workspace));
            assert(result == 0);
            errno = 0;
            result = answer("pipe", pipe(pair));
            assert(result == 0);
            int reused = answer("pipe reused number", pair[0]);
            assert(reused == old);
        } else {
            assert(strcmp(argv[2], "replace") == 0);
            errno = 0;
            int result = answer("pipe", pipe(pair));
            assert(result == 0);
            errno = 0;
            result = answer("replace with pipe", dup2(pair[0], workspace));
            assert(result == old);
        }
        errno = 0;
        int result = openat(old, "Cargo.toml", O_RDONLY);
        int error = errno;
        answer("pipe relative", result);
        assert(result == -1 && error == ENOTSUP);
        puts("dirfd: unrecorded complete");
        return 0;
    }
    errno = 0;
    int file = answer("workspace relative", openat(workspace, "Cargo.toml", O_RDONLY));
    assert(file >= 0);
    assert(close(file) == 0);
    errno = 0;
    int host = answer("host open", open("/usr/bin", O_RDONLY | O_DIRECTORY));
    assert(host >= 0);
    errno = 0;
    file = answer("host relative", openat(host, "true", O_RDONLY));
    assert(file >= 0);
    assert(close(file) == 0);
    errno = 0;
    file = answer("workspace create",
                  openat(workspace, "umbra-dirfd-created", O_CREAT | O_EXCL | O_RDWR, 0600));
    assert(file >= 0);
    const char bytes[] = "directory descriptor\n";
    errno = 0;
    int written = answer("workspace write", (int)write(file, bytes, sizeof(bytes)));
    assert(written == sizeof(bytes));
    assert(close(file) == 0);
    errno = 0;
    file = answer("created relative read", openat(workspace, "umbra-dirfd-created", O_RDONLY));
    assert(file >= 0);
    char actual[sizeof(bytes)] = {0};
    errno = 0;
    int count = answer("created contents", (int)read(file, actual, sizeof(actual)));
    assert(count == sizeof(bytes) && memcmp(bytes, actual, sizeof(bytes)) == 0);
    assert(close(file) == 0);
    int old = workspace;
    errno = 0;
    int closed = answer("close recorded directory", close(workspace));
    assert(closed == 0);
    errno = 0;
    workspace = answer("reuse open", open("/usr/bin", O_RDONLY | O_DIRECTORY));
    assert(workspace == old);
    errno = 0;
    file = answer("reuse relative", openat(workspace, "true", O_RDONLY));
    assert(file >= 0);
    assert(close(file) == 0);
    assert(close(workspace) == 0);
    errno = 0;
    workspace = answer("replacement target", open(argv[1], O_RDONLY | O_DIRECTORY));
    assert(workspace >= 0);
    errno = 0;
    int replaced = answer("replace directory", dup2(host, workspace));
    assert(replaced == workspace);
    errno = 0;
    file = answer("replacement relative", openat(workspace, "true", O_RDONLY));
    assert(file >= 0);
    assert(close(file) == 0);
    assert(close(host) == 0);
    assert(close(workspace) == 0);
    puts("dirfd: complete");
    return 0;
}
