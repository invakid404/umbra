/*
 * The buffered-output fixture: three ways to put the same bytes in the same
 * routed destination, told apart only by what the program does with the
 * result.
 *
 * WHY ONE ARGV-DISPATCHED BINARY AND NOT THREE
 * --------------------------------------------
 * The rule this experiment is built around is "persist the same small
 * generated-file payload in every case, and inspect it independently through
 * the NFS client". One image makes the first half of that a single `PAYLOAD`
 * constant every case reads; three images would make it three copies, three
 * places to drift, and a convention nothing checks. The three shapes differ in
 * exactly one dimension -- how the write's result is handled -- and that
 * dimension is the axis under test, so splitting them across images would
 * separate the very things whose comparability is the whole point. The
 * precedent is `umbra-userspace-edges.c`, which dispatches eighteen cases
 * (sixteen of them launched by the harness) the same way.
 *
 * WHAT THE THREE CASES MEASURE -- issue #127
 * ------------------------------------------
 * stdio writes its buffer from inside the system library:
 *
 *     fflush / fclose -> __sflush -> _swrite -> __swrite -> __write_nocancel(397)
 *
 * The interposer replaces that name for every image but the one that defines
 * it, which is another library, so the bytes reach the routed file.
 *
 *   raw      open(2) + write(2) + close(2), the executable's own calls.
 *   checked  fopen + fprintf + fflush + fclose with every result consulted.
 *   ignored  the same, with `fclose`'s result discarded, as many programs do.
 *            Lost bytes would show nowhere but in the store, at exit 0.
 *
 * Each case exits 0, and the store holds every byte. `PAYLOAD` is smaller than
 * the 4096 bytes that stdio buffers here, so that the bytes are written by the
 * flush and not by `fprintf`.
 *
 * Nothing is printed: the harness reads the exit code and the stored bytes.
 *
 * WHAT THIS FIXTURE DOES NOT CLAIM
 * --------------------------------
 * It does not claim a measured set of syscalls for its `raw` case. The two
 * buffered cases link stdio, so the image contains stdio symbols whichever case
 * runs, and `umbra-userspace-toy.c:25-27`'s `nm -u` argument -- "exactly
 * `_open`, `_read`, `_write`, `_close`" -- is simply not available here. That is
 * a real cost of one binary over three and it is paid knowingly;
 * `umbra-userspace-rustio.rs` argues the general case at length. What this
 * fixture proves is behavioural: the exit codes below, plus the bytes and sizes
 * the harness reads back out of the export.
 *
 * EXIT CODES
 * ----------
 * Distinct per failure so a run that fails is diagnosable from its status
 * alone, with no debugger and no log. Kept clear of
 * `umbra-userspace-edges.c`'s 70-86 and `umbra-userspace-rustio.rs`'s 90-107,
 * so a status is never ambiguous between fixtures. 127 and 128 are skipped: no
 * shell is anywhere in the launch path, but those two carry shell meanings
 * ("command not found", "invalid exit argument") and a reader should not have
 * to rule that out.
 *
 *   120  wrong argument count, or an unknown case name
 *   121  raw: create/open for writing failed
 *   122  raw: short or failed write
 *   123  raw: close after writing failed
 *   124  checked/ignored: fopen for writing failed
 *   125  checked/ignored: fprintf wrote short, or set the stream's error flag
 *   126  checked: fflush reported failure
 *   129  checked: fclose reported failure, after a flush that had succeeded
 *
 * Build: clang -arch arm64 -O1 umbra-userspace-stdio.c -o umbra-userspace-stdio
 */

#include <fcntl.h>
#include <stddef.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

/* The bytes every case persists.
 *
 * One constant, read by all three cases, is what makes "the same payload in
 * every case" a property of the program rather than a convention. Must match
 * `userspace_run.rs`'s `PAYLOAD`, which is what the harness compares the
 * export against, and must stay below 4096 bytes -- see the header. */
static const char PAYLOAD[] = "umbra-userspace-nfs\n";

/* The positive control: the executable's own open/write/close. */
static int case_raw(const char *path) {
    const size_t n = sizeof PAYLOAD - 1;

    int fd = open(path, O_CREAT | O_WRONLY | O_TRUNC, 0644);
    if (fd < 0) {
        return 121;
    }
    if (write(fd, PAYLOAD, n) != (ssize_t)n) {
        return 122;
    }
    if (close(fd) < 0) {
        return 123;
    }
    return 0;
}

/* The two buffered cases, which differ in one decision and share every call.
 *
 * `check_close` is what the case names mean. With it, every result is
 * consulted. Without it, `fclose`'s result is thrown away exactly as an
 * ordinary program throws it away -- and nothing else is: the `fopen` and the
 * `fprintf` are checked in both cases, which is the point. A program can be as
 * careful as this one is about its writes and still be told they succeeded. */
static int case_buffered(const char *path, int check_close) {
    const int n = (int)(sizeof PAYLOAD - 1);

    FILE *stream = fopen(path, "w");
    if (stream == NULL) {
        return 124;
    }
    /* "%s" rather than the payload as the format string, so no byte of the
     * payload is ever read as a conversion. */
    if (fprintf(stream, "%s", PAYLOAD) != n || ferror(stream)) {
        fclose(stream);
        return 125;
    }
    if (!check_close) {
        /* The entire `ignored` case, in one line. The result is discarded on
         * purpose, and the cast says so to the compiler and the reader both. */
        (void)fclose(stream);
        return 0;
    }
    /* `fflush` on its own, so that the exit code says which call failed. */
    if (fflush(stream) != 0 || ferror(stream)) {
        fclose(stream);
        return 126;
    }
    if (fclose(stream) != 0) {
        return 129;
    }
    return 0;
}

int main(int argc, char **argv) {
    if (argc != 3) {
        return 120;
    }
    if (strcmp(argv[1], "raw") == 0) {
        return case_raw(argv[2]);
    }
    if (strcmp(argv[1], "checked") == 0) {
        return case_buffered(argv[2], 1);
    }
    if (strcmp(argv[1], "ignored") == 0) {
        return case_buffered(argv[2], 0);
    }
    return 120;
}
