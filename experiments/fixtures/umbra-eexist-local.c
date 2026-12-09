#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>
int main(int argc, char **argv) {
    if (argc != 3) return 70;
    char dir[4096], after[4096], before[4096];
    snprintf(dir, sizeof dir, "%s.dir", argv[2]);
    snprintf(after, sizeof after, "%s.after", argv[2]);
    snprintf(before, sizeof before, "%s.before", argv[2]);
    int prior = open(before, O_CREAT | O_WRONLY | O_TRUNC, 0644);
    if (prior < 0 || write(prior, "before\n", 7) != 7 || close(prior)) return 76;
    int rc;
    if (!strcmp(argv[1], "exclusive")) {
        rc = open(argv[2], O_CREAT | O_EXCL | O_WRONLY, 0644);
        if (rc >= 0) { close(rc); return 71; }
    } else {
        rc = mkdir(dir, 0755);
        if (rc == 0) return 71;
    }
    int saved = errno;
    if (saved != 17) return saved;
    char data[8] = {0};
    int fd = open(argv[2], O_RDONLY);
    if (fd < 0 || read(fd, data, 5) != 5 || memcmp(data, "seed\n", 5) || close(fd)) return 73;
    struct stat st;
    if (stat(dir, &st) || !S_ISDIR(st.st_mode)) return 74;
    fd = open(after, O_CREAT | O_WRONLY | O_TRUNC, 0644);
    if (fd < 0 || write(fd, "after\n", 6) != 6 || close(fd)) return 75;
    return saved;
}
