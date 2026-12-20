#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

extern ssize_t __getdirentries64(int, void *, size_t, off_t *);
#define CHECK(x) do { if (!(x)) { printf("routed: line=%d errno=%d\n", __LINE__, errno); return 1; } } while (0)
static unsigned char expected[5000], buf[6000];

static int sequential(const char *path, int create) {
    if (create) {
        int out = open(path, O_WRONLY | O_CREAT | O_EXCL, 0600);
        CHECK(out >= 0 && write(out, expected, sizeof expected) == sizeof expected && !close(out));
    }
    int fd = open(path, O_RDONLY);
    CHECK(fd >= 0);
    int alias = dup(fd);
    CHECK(alias >= 0);
    memset(buf, 0xff, sizeof buf);
    CHECK(read(fd, buf + 1, 4097) == 4097);
    CHECK(buf[0] == 255 && buf[4098] == 255 && !memcmp(buf + 1, expected, 4097));
    CHECK(read(alias, buf, 0) == 0 && buf[0] == 255);
    CHECK(read(alias, buf, 1) == 1 && buf[0] == expected[4097]);
    memset(buf, 0xff, sizeof buf);
    CHECK(read(fd, buf, sizeof buf) == 902 && !memcmp(buf, expected + 4098, 902));
    CHECK(read(alias, buf + 902, 1) == 0 && buf[902] == 255);
    CHECK(!close(alias) && !close(fd));
    return 0;
}

static int faults(const char *which) {
    int fd = open("seed", O_RDONLY);
    CHECK(fd >= 0);
    void *volatile bad = NULL;
    CHECK(read(-1, bad, 1) == -1 && errno == EBADF);
    CHECK(read(fd, bad, 1) == -1 && errno == EFAULT);
    CHECK(read(fd, buf, 1) == 1 && buf[0] == expected[0]);
    size_t page = getpagesize();
    unsigned char *p = mmap(NULL, 2 * page, PROT_READ | PROT_WRITE, MAP_ANON | MAP_PRIVATE, -1, 0);
    CHECK(p != MAP_FAILED);
    memset(p, 255, page * 2);
    int cross = !strcmp(which, "cross");
    int missing = !strcmp(which, "missing");
    if (missing) { CHECK(!munmap(p + page, page)); }
    else { CHECK(!mprotect(p + page, page, cross ? PROT_NONE : PROT_READ)); }
    size_t start = page - (cross ? 2048 : 0);
    printf("routed: destination=%s\n", which);
    ssize_t n = read(fd, p + start, 4097);
    int e = n < 0 ? errno : 0;
    if (!missing) { CHECK(!mprotect(p + page, page, PROT_READ | PROT_WRITE)); }
    size_t end = missing ? page : 2 * page;
    size_t prefix = 0;
    while (prefix < 4097 && start + prefix < end && p[start + prefix] == expected[1 + prefix]) prefix++;
    for (size_t i = 0; i < end; i++) {
        if (i < start || i >= start + prefix) CHECK(p[i] == 255);
    }
    off_t pos = lseek(fd, 0, SEEK_CUR);
    printf("routed: n=%zd errno=%d prefix=%zu pos=%lld\n", n, e, prefix, (long long)pos);
    return close(fd);
}

static int pages(void) {
    enum { count = 128 };
    char name[32];
    int seen[count] = {0};
    for (int i = count / 2; i < count; i++) {
        snprintf(name, sizeof name, "entries/e%03d", i);
        if (i % 2) { CHECK(!mkdir(name, 0700)); }
        else { int f = open(name, O_CREAT | O_EXCL | O_WRONLY, 0600); CHECK(f >= 0 && !close(f)); }
    }
    int fd = open("entries", O_RDONLY | O_DIRECTORY);
    CHECK(fd >= 0);
    int alias = dup(fd);
    CHECK(alias >= 0);
    off_t pos = 0;
    int calls = 0;
    _Alignas(8) char data[1024];
    for (;;) {
        off_t before = pos;
        ssize_t n = __getdirentries64(calls % 2 ? alias : fd, data, sizeof data, &pos);
        CHECK(n >= 0 && n <= (ssize_t)sizeof data);
        if (!n) break;
        CHECK(!calls || pos > before);
        calls++;
        for (ssize_t j = 0; j < n;) {
            struct dirent *d = (void *)(data + j);
            CHECK(d->d_reclen && j + d->d_reclen <= n);
            j += d->d_reclen;
            if (!strcmp(d->d_name, ".") || !strcmp(d->d_name, "..")) continue;
            int k = atoi(d->d_name + 1);
            snprintf(name, sizeof name, "entries/e%03d", k);
            CHECK(k >= 0 && k < count && !strcmp(d->d_name, name + 8) && !seen[k]++);
            CHECK(d->d_type == (k % 2 ? DT_DIR : DT_REG));
            if (k >= count / 2) {
                int fresh = open(name, O_RDONLY);
                struct stat st;
                CHECK(fresh >= 0 && !fstat(fresh, &st) && !close(fresh));
                CHECK(d->d_ino == st.st_ino && (st.st_mode & S_IFMT) == (k % 2 ? S_IFDIR : S_IFREG));
            }
        }
    }
    CHECK(calls > 1 && !__getdirentries64(calls % 2 ? fd : alias, data, sizeof data, &pos));
    for (int i = 0; i < count; i++) CHECK(seen[i] == 1);
    CHECK(!close(alias) && !close(fd));
    return 0;
}

static int listing(const char *workspace, int n) {
    char path[1024];
    int size = snprintf(path, sizeof path, "%s/base%d", workspace, n);
    CHECK(size > 0 && (size_t)size < sizeof path);
    int fd = open(path, O_RDONLY | O_DIRECTORY);
    CHECK(fd >= 0);
    int seen[128] = {0}, total = 0;
    off_t pos = 0;
    _Alignas(8) char data[1024];
    for (;;) {
        ssize_t len = __getdirentries64(fd, data, sizeof data, &pos);
        CHECK(len >= 0 && (size_t)len <= sizeof data);
        if (!len) break;
        for (ssize_t j = 0; j < len;) {
            struct dirent *d = (void *)(data + j);
            CHECK(d->d_reclen && j + d->d_reclen <= len);
            j += d->d_reclen;
            if (!strcmp(d->d_name, ".") || !strcmp(d->d_name, "..")) continue;
            int i;
            CHECK(sscanf(d->d_name, "f%3d", &i) == 1 && i >= 0 && i < n);
            char name[16];
            snprintf(name, sizeof name, "f%03d", i);
            CHECK(!strcmp(name, d->d_name) && !seen[i]++ && d->d_type == DT_REG);
            total++;
        }
    }
    CHECK(total == n && !__getdirentries64(fd, data, sizeof data, &pos));
    CHECK(!close(fd));
    return 0;
}

int main(int argc, char **argv) {
    setbuf(stdout, NULL);
    if (argc == 3 && !strcmp(argv[1], "markers"))
        return listing(argv[2], 1) || listing(argv[2], 16);
    if (argc == 3 && !strcmp(argv[1], "cont")) return listing(argv[2], 128);
    CHECK(argc == 2);
    for (size_t i = 0; i < sizeof expected; i++) expected[i] = i % 251;
    if (!strcmp(argv[1], "pages")) return pages();
    if (!strcmp(argv[1], "read")) return sequential("seed", 0) || sequential("created", 1);
    return faults(argv[1]);
}
