// Exercise the real observer and owner, but substitute a peer that cannot
// stop or signal any host process. Force timeout exactly at readiness.
#include <sys/wait.h>
#include <signal.h>
#include <stdio.h>
#include <unistd.h>

#define FAKE_PEER 12345
#define FORK_PEER() FAKE_PEER
static int continued;
static int peer_signal(pid_t pid, int sig) {
    if (pid != FAKE_PEER || sig != SIGCONT) _exit(80);
    continued = 1;
    return 0;
}
static pid_t peer_wait(pid_t pid, int *status, int flags) {
    if (pid != FAKE_PEER) return waitpid(pid, status, flags);
    if (flags & WUNTRACED) {
        *status = (SIGSTOP << 8) | 0x7f;
    } else {
        if (!continued) _exit(81);
        dprintf(STDOUT_FILENO, "session: continued then collected\n");
        *status = 0;
    }
    return pid;
}
static int timeout_at_ready(const char *line) {
    (void)line;
    dprintf(STDOUT_FILENO, "session: observer timeout\n");
    raise(SIGALRM);
    _exit(82);
}
#define kill peer_signal
#define waitpid peer_wait
#define puts timeout_at_ready
#include "umbra-session-watch.c"
