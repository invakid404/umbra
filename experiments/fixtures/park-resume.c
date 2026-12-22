#include <assert.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdlib.h>
#include <sys/wait.h>
#include <unistd.h>

// The test platform sets the word after status only after recording the wait.
static struct { int status; _Atomic int parked; } answer;
static int ends[2], handler_fd;
static volatile sig_atomic_t handled;

static void ordinary(int sig) {
    handled = sig == SIGUSR1 && close(handler_fd) == 0;
}

static void *writer(void *arg) {
    unsigned char id = (uintptr_t)arg;
    while (!atomic_load(&answer.parked)) sched_yield();
    assert(write(ends[1], &id, 1) == 1);
    return NULL;
}

int main(int argc, char **argv) {
    assert(argc == 2);
    int n = atoi(argv[1]);
    assert(n == 144 || n == 3);
    assert(pipe(ends) == 0);
    if (n == 3) {
        handler_fd = dup(ends[0]);
        assert(handler_fd >= 0 && signal(SIGUSR1, ordinary) != SIG_ERR);
        assert(raise(SIGUSR1) == 0 && handled);
    }
    pid_t child = fork();
    assert(child >= 0);
    if (!child) {
        unsigned char seen[144] = {0}, id;
        for (int i = 0; i < n; ++i) {
            assert(read(ends[0], &id, 1) == 1);
            assert(id < n && !seen[id]);
            seen[id] = 1;
        }
        _exit(37);
    }
    pthread_t threads[144];
    for (int i = 0; i < n; ++i)
        assert(!pthread_create(&threads[i], NULL, writer, (void *)(uintptr_t)i));
    assert(waitpid(child, &answer.status, 0) == child);
    assert(answer.status == 9472);
    for (int i = 0; i < n; ++i) assert(!pthread_join(threads[i], NULL));
    return 0;
}
