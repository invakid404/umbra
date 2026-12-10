#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static ssize_t call_readlink(int at, const char *path, char *buffer, size_t capacity) {
    return at ? readlinkat(AT_FDCWD, path, buffer, capacity)
              : readlink(path, buffer, capacity);
}

int main(int argc, char **argv) {
    assert(argc == 4);
    const size_t allocation = 1048578;
    char *buffer = malloc(allocation);
    assert(buffer != NULL);
    const char *nonlinks[] = {argv[3], "file", "directory"};
    const size_t capacities[] = {0, 3, 64, 1048577};
    assert(symlink("file", "created-link") == 0);
    const char *links[] = {"created-link", "/etc", "/private/var/select/sh"};
    const char *targets[] = {"file", argv[1], argv[2]};
    for (int at = 0; at < 2; at++) {
        for (size_t c = 0; c < 4; c++) {
            size_t capacity = capacities[c];
            for (size_t i = 0; i < 3; i++) {
                errno = 0;
                assert(call_readlink(at, nonlinks[i], buffer, capacity) == -1);
                assert(errno == EINVAL);
            }
            for (size_t i = 0; i < 3; i++) {
                memset(buffer, 0x55, allocation);
                size_t expected = strlen(targets[i]);
                if (expected > capacity) expected = capacity;
                assert(call_readlink(at, links[i], buffer, capacity) == (ssize_t)expected);
                assert(memcmp(buffer, targets[i], expected) == 0);
                for (size_t j = expected; j < allocation; j++) assert(buffer[j] == 0x55);
            }
        }
    }
    free(buffer);
    puts("readlink-continued");
    return 0;
}
