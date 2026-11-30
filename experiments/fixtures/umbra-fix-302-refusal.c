#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <sys/stat.h>

/* One raw call: the public libc wrapper may retry with different flags. */
int main(int argc, char **argv) {
    if (argc != 2) {
        fprintf(stderr, "usage: umbra-fix-302-refusal PATH\n");
        return 2;
    }
    int (*raw_fchmodat)(int, const char *, mode_t, int) =
        (int (*)(int, const char *, mode_t, int))dlsym(RTLD_DEFAULT, "__fchmodat");
    if (raw_fchmodat == NULL) {
        fprintf(stderr, "raw fchmodat unavailable: %s\n", dlerror());
        return 2;
    }
    errno = 0;
    int rc = raw_fchmodat(AT_FDCWD, argv[1], 0600, 0x800);
    int saved_errno = errno;
    printf("raw fchmodat rc=%d errno=%d\n", rc, saved_errno);
    return rc == 0 ? 0 : 1;
}
