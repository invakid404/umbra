#include <Security/Security.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

int main(int argc, char **argv) {
    if (argc != 2) return 2;
    if (!strcmp(argv[1], "domains")) {
        const SecTrustSettingsDomain domains[] = {
            kSecTrustSettingsDomainUser, kSecTrustSettingsDomainAdmin,
            kSecTrustSettingsDomainSystem
        };
        for (int i = 0; i < 3; i++) {
            CFArrayRef certificates = NULL;
            OSStatus status = SecTrustSettingsCopyCertificates(domains[i], &certificates);
            printf("routed: domain %d status %d count %ld\n", i, (int)status,
                   certificates ? CFArrayGetCount(certificates) : 0L);
            if (certificates) CFRelease(certificates);
        }
        return 0;
    }

    int other = !strcmp(argv[1], "other");
    char name[32] = "com.apple.AppleDatabaseChanged";
    if (other) snprintf(name, sizeof name, "/umbra-other-%d", getpid());
    errno = 0;
    int fd = shm_open(name, O_RDWR | O_CREAT | (other ? O_EXCL : 0), 0600);
    int error = errno;
    printf("routed: open %d errno %d\n", fd < 0 ? -1 : 0, error);
    if (fd >= 0) {
        close(fd);
        if (other) shm_unlink(name);
    }
    return 0;
}
