/*
 * The append fixture: three ways to ask a routed namespace for `O_APPEND`,
 * told apart by whether the target exists and whether the open may create it.
 * `umbra-userspace-appendstd.rs` issues the same three through Rust's
 * `OpenOptions`, which sets the same flag bit; the pair shows that both
 * languages get the same answers. `umbra-routed-append.c` has the other forms.
 *
 *   bare-existing  `O_WRONLY | O_APPEND` on the harness's `seed.txt`, which
 *                  has content. Two writes land behind it (#161).
 *   bare-absent    the same open on a name that is not there. No `O_CREAT`, so
 *                  it answers ENOENT. The errno is the exit code.
 *   create-absent  `O_CREAT | O_WRONLY | O_APPEND` on a name that is not there,
 *                  as a program opens its log. The file holds the two writes.
 *
 * `<path>.<case>live` holds the case name. It is written before the open where
 * the open succeeds, and after the refused open in `bare-absent`, where it
 * shows that the run went on. Nothing is printed: the harness reads the exit
 * code and the stored bytes.
 *
 * EXIT CODES, the same in both halves and apart from the other fixtures':
 *   0     both writes were whole, and the offset was at the file's end after each
 *   errno the open failed with it; expected from `bare-absent` alone (2)
 *   130   wrong argument count, or an unknown case name
 *   131   `bare-absent` opened a file that is not there
 *   132   setup failed: a path or the target was not usable
 *   133   a call failed without an errno
 *   134   the sentinel's own write failed
 *   135   an append write was short, or the offset after it was not the end
 *
 * Build: clang -arch arm64 -O1 umbra-userspace-append.c -o umbra-userspace-append
 */

#include <errno.h>
#include <fcntl.h>
#include <stddef.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

/*
 * Build `<path><suffix>` into `out`, refusing to truncate.
 *
 * `umbra-userspace-edges.c`'s `derive`, for its reason: a silently truncated
 * path is a case that asserts against the wrong object, which looks exactly
 * like a pass when the object it should have named is absent.
 */
static int derive(char *out, size_t size, const char *path, const char *suffix) {
    int written = snprintf(out, size, "%s%s", path, suffix);
    if (written <= 0 || (size_t)written >= size) {
        return 132;
    }
    return 0;
}

/*
 * Build `<dirname(path)>/<name>` into `out`, refusing to truncate.
 *
 * The harness hands every fixture one destination inside the workspace and
 * each derives the siblings it needs from it -- `derive` covers the suffix
 * case, and this covers the one `derive` cannot: naming a *different* file in
 * the same directory. `seed.txt` is that file, and it is the harness's own
 * pre-seeded nonempty object rather than anything this fixture creates, which
 * is what makes `bare-existing` an append against content the run did not
 * write. `umbra-userspace-rustio.rs` reaches it as `parent.join("seed.txt")`.
 */
static int sibling(char *out, size_t size, const char *path, const char *name) {
    const char *slash = strrchr(path, '/');
    if (slash == NULL) {
        return 132;
    }
    int written = snprintf(out, size, "%.*s/%s", (int)(slash - path), path, name);
    if (written <= 0 || (size_t)written >= size) {
        return 132;
    }
    return 0;
}

/* One routed create-and-write, used only by the sentinel below. */
static int routed_write(const char *path, const char *bytes, size_t n) {
    int fd = open(path, O_CREAT | O_WRONLY | O_TRUNC, 0644);
    if (fd < 0) {
        return 134;
    }
    if (write(fd, bytes, n) != (ssize_t)n) {
        (void)close(fd);
        return 134;
    }
    if (close(fd) < 0) {
        return 134;
    }
    return 0;
}

/*
 * Write the liveness sentinel for one case, at `<path>.<case>live`.
 *
 * Collapsed to 134 rather than propagating the errno, for the reason
 * `umbra-userspace-edges.c` gives its 87: the sentinel is a known-good
 * operation that every other case crosses, so its failure is a broken run
 * rather than this case's finding, and a distinct code is the diagnosis.
 */
static int sentinel(const char *path, const char *case_name) {
    char derived[1024];
    char suffix[64];
    int written = snprintf(suffix, sizeof suffix, ".%slive", case_name);
    if (written <= 0 || (size_t)written >= sizeof suffix) {
        return 132;
    }
    int failure = derive(derived, sizeof derived, path, suffix);
    if (failure) {
        return failure;
    }
    return routed_write(derived, case_name, strlen(case_name));
}

/* Open for append, write twice, and check the offset after each write. */
static int append_twice(const char *path, int flags, off_t end) {
    errno = 0;
    int fd = open(path, flags, 0644);
    if (fd < 0) {
        return errno ? errno : 133;
    }
    for (int i = 0; i < 2; i++) {
        end += 4;
        if (write(fd, i ? "two\n" : "one\n", 4) != 4 || lseek(fd, 0, SEEK_CUR) != end) {
            (void)close(fd);
            return 135;
        }
    }
    return close(fd) ? 135 : 0;
}

/* The target must have content, or an append could not be told from a create. */
static int case_bare_existing(const char *path) {
    char target[1024];
    int failure = sibling(target, sizeof target, path, "seed.txt");
    if (failure) {
        return failure;
    }
    struct stat info;
    if (stat(target, &info) != 0 || info.st_size == 0) {
        return 132;
    }
    failure = sentinel(path, "bare-existing");
    if (failure) {
        return failure;
    }
    return append_twice(target, O_WRONLY | O_APPEND, info.st_size);
}

/* No `O_CREAT`, so the missing name is the answer. */
static int case_bare_absent(const char *path) {
    char target[1024];
    int failure = derive(target, sizeof target, path, ".ab");
    if (failure) {
        return failure;
    }
    errno = 0;
    int fd = open(target, O_WRONLY | O_APPEND);
    if (fd >= 0) {
        (void)close(fd);
        return 131;
    }
    int answer = errno;
    failure = sentinel(path, "bare-absent");
    if (failure) {
        return failure;
    }
    if (answer == 0) {
        return 133;
    }
    return answer;
}

/* The target is deliberately not there before the open. */
static int case_create_absent(const char *path) {
    char target[1024];
    int failure = derive(target, sizeof target, path, ".ap");
    if (failure) {
        return failure;
    }
    failure = sentinel(path, "create-absent");
    if (failure) {
        return failure;
    }
    return append_twice(target, O_CREAT | O_WRONLY | O_APPEND, 0);
}

int main(int argc, char **argv) {
    if (argc != 3) {
        return 130;
    }
    if (strcmp(argv[1], "bare-existing") == 0) {
        return case_bare_existing(argv[2]);
    }
    if (strcmp(argv[1], "bare-absent") == 0) {
        return case_bare_absent(argv[2]);
    }
    if (strcmp(argv[1], "create-absent") == 0) {
        return case_create_absent(argv[2]);
    }
    return 130;
}
