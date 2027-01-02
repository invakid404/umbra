// A library beside umbra-own-path. With EARLY its initializer asks for the program's path before main.
const char *sib_text(void) { return TEXT; }
#ifdef EARLY
#include <errno.h>
#include <fcntl.h>
#include <libproc.h>
#include <limits.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>
__attribute__((constructor)) static void before(void) {
    char p[PROC_PIDPATHINFO_MAXSIZE] = "", r[PATH_MAX + 32], b[64] = "";
    errno = 0;
    int n = proc_pidpath(getpid(), p, sizeof p), e = errno;
    printf("routed: library initializer proc_pidpath(self)=%d errno=%d %s\n", n, e, n > 0 ? p : "-");
    if (n > 0 && strrchr(p, '/')) *strrchr(p, '/') = 0;
    snprintf(r, sizeof r, "%s/resources/data.txt", p);
    errno = 0;
    int fd = open(r, O_RDONLY);
    e = errno;
    ssize_t k = fd < 0 ? -1 : read(fd, b, sizeof b - 1);
    b[strcspn(b, "\n")] = 0;
    printf("routed: library initializer open(%s)=%s errno=%d %s\n", r, fd < 0 ? "-1" : "ok", e, k > 0 ? b : "-");
    if (fd >= 0) close(fd);
    fflush(stdout);
}
#endif
