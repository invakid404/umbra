// The start folder search a file watcher makes before it watches: ask whether
// the folder is reachable and, while the answer is no, move to its parent.
// notify 8.2.0 does this through fsevent-sys 4.1.0. The cap of 64 steps is
// added here; the library has none.
// usage: routed-climb <file to store> <start folder>
#include <CoreFoundation/CoreFoundation.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

static long code(CFErrorRef error) {
    long value = error ? (long)CFErrorGetCode(error) : 0;
    if (error) CFRelease(error);
    return value;
}

int main(int argc, char **argv) {
    if (argc != 3) return 2;
    int fd = open(argv[1], O_WRONLY | O_CREAT | O_EXCL, 0600);
    printf("routed: stored=%d errno=%d\n", fd >= 0, fd < 0 ? errno : 0);
    fflush(stdout);
    if (fd < 0) return 3;
    close(fd);
    CFURLRef given = CFURLCreateFromFileSystemRepresentation(
        NULL, (const UInt8 *)argv[2], (CFIndex)strlen(argv[2]), false);
    CFURLRef at = CFURLCopyAbsoluteURL(given);
    CFRelease(given);
    int reachable = 0;
    for (int step = 0; step < 64; ++step) {
        UInt8 path[PATH_MAX] = "";
        CFErrorRef error = NULL;
        CFURLGetFileSystemRepresentation(at, false, path, sizeof path);
        reachable = CFURLResourceIsReachable(at, &error);
        printf("routed: step=%d at-start=%d reachable=%d error=%ld\n", step,
               !strcmp((const char *)path, argv[2]), reachable, code(error));
        fflush(stdout);
        if (reachable) break;
        CFURLRef up = CFURLCreateCopyDeletingLastPathComponent(NULL, at);
        CFRelease(at);
        at = up;
    }
    if (!reachable) {
        printf("routed: ended by the cap\n");
        return 4;
    }
    CFErrorRef error = NULL;
    CFURLRef reference = CFURLCreateFileReferenceURL(NULL, at, &error);
    printf("routed: file reference made=%d error=%ld\n", reference != NULL, code(error));
    if (reference) CFRelease(reference);
    CFRelease(at);
    printf("routed: done\n");
    return 0;
}
