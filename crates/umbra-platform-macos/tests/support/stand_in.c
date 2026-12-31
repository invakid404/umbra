/* Compiles the interposer's own source and makes one step of a routed F_DUPFD
 * fail at a time. The number that would hold the copy's place must be closed
 * after each failure. The traps are answered by a SIGSYS handler: outside a
 * supervised run the kernel does not know the call. */
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdarg.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/ucontext.h>
#include <unistd.h>

static const char *failing = "";
static int options, traps;

static int fails(const char *step) {
    if (strcmp(failing, step)) return 0;
    errno = EIO;
    return 1;
}
static int t_socket(int domain, int type, int protocol) {
    return fails("socket") ? -1 : socket(domain, type, protocol);
}
static int t_setsockopt(int fd, int level, int name, const void *value, socklen_t size) {
    options++;
    if (options == 1 ? fails("timeout mark") : fails("linger mark")) return -1;
    return setsockopt(fd, level, name, value, size);
}
static int t_fcntl(int fd, int command, ...) {
    va_list args;
    va_start(args, command);
    long arg = va_arg(args, long);
    va_end(args);
    if (command == F_DUPFD && fails("move")) return -1;
    if (command == F_SETFD && fails("close-on-exec")) return -1;
    return fcntl(fd, command, arg);
}
/* A close that changes errno, so that a lost cause is seen. */
static int t_close(int fd) {
    int result = close(fd);
    errno = EBADF;
    return result;
}

#define socket t_socket
#define setsockopt t_setsockopt
#define fcntl t_fcntl
#define close t_close
#include INTERPOSER
#undef socket
#undef setsockopt
#undef fcntl
#undef close

/* The first trap of a call asks for the source's flags, the second hands the
 * copy over and is answered with its number. */
static void answer(int signal, siginfo_t *info, void *context) {
    (void)signal, (void)info;
    struct __darwin_arm_thread_state64 *state = &((ucontext_t *)context)->uc_mcontext->__ss;
    int refuse = ++traps == 2 && !strcmp(failing, "hand-over");
    state->__x[0] = refuse ? EIO : traps == 2 ? state->__x[2] : 0;
    state->__cpsr = refuse ? state->__cpsr | 1u << 29 : state->__cpsr & ~(1u << 29);
}

static int sockets(void) {
    int count = 0;
    struct stat info;
    for (int fd = 0; fd < 256; fd++) count += !fstat(fd, &info) && S_ISSOCK(info.st_mode);
    return count;
}

/* The first use of a number in a new image: a host number is settled without a
 * question to umbra, so a signal handler can make that first use. Only a marked
 * number, a copy that came over the exec, needs the answer. */
static int numbers(void) {
    int host[2], bad = pipe(host);
    traps = 0;
    int owned = umbra_low(host[1]);
    printf("routed: host number: owned=%d questions=%d state=%d\n", owned, traps,
           umbra_aliases[host[1]]);
    bad |= owned || traps || umbra_aliases[host[1]] != ALIAS_NONE;
    int marked = umbra_stand_in();
    traps = 0;
    umbra_low(marked);
    printf("routed: marked number: questions=%d\n", traps);
    return bad || marked < 0 || traps != 1;
}

int main(int argc, char **argv) {
    static const char *steps[] = {"socket", "timeout mark",  "linger mark",
                                  "move",   "close-on-exec", "hand-over"};
    struct sigaction action = {.sa_sigaction = answer, .sa_flags = SA_SIGINFO};
    sigaction(SIGSYS, &action, NULL);
    umbra_control.floor = 4096;
    umbra_control.magic = UMBRA_ARM_MAGIC;
    if (argc > 1 && !strcmp(argv[1], "numbers")) return numbers();
    int before = sockets(), bad = 0;
    for (size_t i = 0; i < sizeof steps / sizeof *steps; i++) {
        failing = steps[i];
        options = traps = errno = 0;
        int copy = umbra_dupfd(4096, 100, 1), cause = errno, left = sockets() - before;
        printf("routed: %s fails: copy=%d errno=%d left=%d\n", failing, copy, cause, left);
        bad |= copy != -1 || cause != EIO || left;
    }
    failing = "";
    options = traps = 0;
    int copy = umbra_dupfd(4096, 100, 1);
    printf("routed: nothing fails: copy=%d flags=%d left=%d\n", copy, fcntl(copy, F_GETFD),
           sockets() - before);
    bad |= copy != 100 || fcntl(copy, F_GETFD) != FD_CLOEXEC || sockets() - before != 1;
    return bad;
}
