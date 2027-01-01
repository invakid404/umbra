/* Native and routed controls use the same file layout and outside-writer barrier. */
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

#define CASE(s) (!strcmp(name, s))

static void barrier(void) {
    char c = 'A';
    assert(write(1, &c, 1) == 1 && read(0, &c, 1) == 1 && c == 'B');
}

int main(int argc, char **argv) {
    assert(argc == 4 || argc == 5);
    const char *name = argv[1], *path = argv[2], *other = argv[3];
    if (CASE("no_mapping")) {
        int copy = open(path, O_WRONLY);
        assert(copy >= 0);
        assert(!close(copy));
        dprintf(2, "routed: write-open without mapping succeeded\n");
        return 0;
    }
    size_t page = getpagesize();
    int fd = open(path, CASE("writable") ? O_RDWR : O_RDONLY);
    assert(fd >= 0);
    if (CASE("before")) barrier();
    if (CASE("closed") || CASE("writable")) {
        /* Establish host placement independently of the invalid or copied-up fd. */
        int base = open(other, O_RDONLY);
        volatile char *control = mmap(NULL, 1, PROT_READ, MAP_SHARED, base, 0);
        assert(control != MAP_FAILED && *control == 'X');
        assert(!munmap((void *)control, 1) && !close(base));
    }
    if (CASE("closed")) assert(!close(fd));
    size_t offset = CASE("offset") ? page : 0;
    size_t len = CASE("partial") ? page + 3 : CASE("past") ? page + 4 : 1;
    int flags = MAP_SHARED | (CASE("flags") ? MAP_NOCACHE : 0);
    dprintf(2, "routed: %s before mmap page=%zu\n", name, page);
    volatile unsigned char *view = mmap(NULL, len, PROT_READ, flags, fd, offset);
    if (CASE("closed")) {
        assert(view == MAP_FAILED && errno == EBADF);
        dprintf(2, "routed: closed EBADF\n");
        return 0;
    }
    assert(view != MAP_FAILED && view[0] == (offset ? 'P' : CASE("before") ? 'B' : 'A'));
    if (CASE("partial")) assert(view[page+2] == 'Z' && view[page+3] == 0);
    assert(!close(fd));
    if (CASE("reuse")) {
        int next = open(other, O_RDONLY);
        assert(next >= 0);
        if (next != fd) assert(dup2(next, fd) == fd);
        volatile char *second = mmap(NULL, 1, PROT_READ, MAP_SHARED, fd, 0);
        assert(second != MAP_FAILED && *second == 'X' && *view == 'A');
        assert(!munmap((void *)second, 1));
    }
    if (CASE("writer")) {
        barrier();
        assert(*view == 'B');
    }
    dprintf(2, "routed: %s loaded %c\n", name, *view);
    if (CASE("unmap")) assert(!munmap((void *)view, len));
    if (CASE("child")) {
        pid_t pid = fork();
        assert(pid >= 0);
        if (pid) {
            int status;
            assert(waitpid(pid, &status, 0) == pid && status == 0 && *view == 'A');
            return 0;
        }
        dprintf(2, "routed: child opening\n");
    }
    if (CASE("unlinkat")) {
        assert(!munmap((void *)view, len));
        assert(!unlinkat(AT_FDCWD, path, 0));
        assert(open(path, O_RDONLY) == -1 && errno == ENOENT);
        dprintf(2, "routed: unlinkat succeeded then ENOENT\n");
        return 0;
    }
    int answer;
    if (CASE("copy_swap")) answer = open(argv[3], O_WRONLY);
    else if (CASE("alias")) answer = open(other, O_WRONLY);
    else if (CASE("truncate")) answer = open(path, O_WRONLY | O_TRUNC);
    else if (CASE("child") || CASE("write") || CASE("unmap")) answer = open(path, O_WRONLY);
    else if (CASE("metadata")) answer = utimensat(AT_FDCWD, path, (struct timespec[2]){{1,0},{2,0}}, 0);
    else if (CASE("rename")) answer = renameat(AT_FDCWD, path, AT_FDCWD, other);
    else if (CASE("destination")) answer = renameat(AT_FDCWD, other, AT_FDCWD, path);
    else {
        assert(!munmap((void *)view, len));
        return 0;
    }
    dprintf(2, "routed: mutation returned %d errno=%d\n", answer, answer < 0 ? errno : 0);
    assert(answer >= 0);
    /* The mapping still shows the file. A load after truncation would end the program. */
    if (!CASE("truncate") && !CASE("unmap")) assert(*view == 'A');
    int name_now = open(path, O_RDONLY);
    char first = 0;
    if (CASE("rename")) assert(name_now == -1 && errno == ENOENT);
    else if (CASE("truncate")) assert(read(name_now, &first, 1) == 0);
    else assert(read(name_now, &first, 1) == 1 && first == (CASE("destination") ? 'X' : 'A'));
    dprintf(2, "routed: %s verified\n", name);
    return 0;
}
