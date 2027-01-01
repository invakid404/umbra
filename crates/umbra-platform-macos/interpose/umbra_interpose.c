/*
 * umbra's userspace-routing interposer.
 *
 * WHAT THIS IS
 * ------------
 * A dylib umbra loads into the tracee before its first instruction, via
 * DYLD_INSERT_LIBRARIES on the supervised launch. It replaces libc's `open`,
 * `read`, `write`, `close`, `lseek`, `pread`, `dup`, `dup2`, `mmap`, `msync`, public
 * `fcntl` queries, `fchmod`, `getcwd` and shared
 * `flock` with functions that hand routed operations to umbra. It
 * exists so a run can be backed by storage with no kernel-visible path at all --
 * a userspace NFS client -- where rewriting a syscall's path operand has nothing
 * to rewrite the operand to.
 *
 * It is not a security boundary and does not claim to be one. See LIMITS.
 *
 * HOW A REQUEST REACHES UMBRA: THE STOP PATH
 * ------------------------------------------
 * A request that stops the program uses `svc #0x80` with UMBRA_TRAP_NUMBER in
 * x16. Umbra scans both the main image and the interposer for `svc`
 * instructions. The trap number alone does not identify the image. For `fchmod`, native dispatch also
 * requires routing and a breakpoint in the current interposer.
 * Arguments go in x0..x3 as for a syscall. Umbra answers like the kernel:
 * x0 holds the result, and the carry flag distinguishes errno from a value.
 * Bytes for a read are written straight into the caller's buffer by umbra,
 * before the thread leaves the `svc` or the slot it waits on.
 *
 * READS THAT DO NOT STOP THE PROGRAM
 * ----------------------------------
 * A sequential `read` of a routed descriptor first tries a page of slots that
 * umbra shares with this image. The reader claims a slot, writes its request,
 * publishes it, rings a second shared page and sleeps on the slot's own word.
 * Umbra answers through the same resolve / prepare / emulate / observe / commit
 * sequence, on the thread that owns the namespace, writes the bytes into the
 * caller's buffer and changes the slot's word. No thread is stopped. Umbra's
 * event loop can be waiting for this program at that moment, so one small thread
 * in umbra does nothing but turn the bell into something the loop polls.
 *
 * Everything else uses the trap, and so does a read when umbra shared no page,
 * the page is closed, every slot is taken, the calling thread runs inside a
 * return window, or umbra hands the request back unserved. A forked child has
 * its parent's control block but not the pages, so it compares its process id
 * and uses the trap. Signals wait from the claim to the answer: a handler then
 * runs when the read returns, as it does for a native read of a regular file.
 *
 * There is still no socket and no file. A descriptor would have to be kept out
 * of the program's own descriptor space, hidden from this file's own `close`,
 * and reasoned about across fork and exec. The pages use no descriptor, and umbra
 * writes their addresses here itself.
 *
 * ARMING, AND WHY THIS LIBRARY CANNOT ARM ITSELF
 * ----------------------------------------------
 * Nothing here decides to route. `umbra_control.magic` starts zero and is
 * written by **umbra**, into this library's `__DATA,__umbra_arm` section,
 * through the debugger port, while the tracee is stopped -- and only *after*
 * umbra has planted breakpoints on the `svc` sites below.
 *
 * That order is the whole point, and an earlier version got it wrong. umbra can
 * only learn this library's load address once dyld has mapped it, which means
 * running the tracee to its entry point, which means every library initializer
 * has already run. A version of this file that armed itself from its own
 * constructor was therefore live, with no breakpoint on its trap, for the entire
 * initializer window: any program with a file-touching `__attribute__
 * ((constructor))`, ObjC `+load`, or its own inserted dylib turned its first
 * `open` into an `svc` the kernel does not know, took SIGSYS, and died before
 * `main` with an undecoded debugger packet for a diagnosis.
 *
 * So the rule is mechanical rather than aspirational: **this library routes from
 * the instruction that arms it until the library is disarmed or the process
 * exits.** Before arming -- dyld's own image loading and every library
 * initializer -- every call here passes straight through to libc and reaches the
 * host, covered by the Seatbelt profile umbra installed before the target's
 * first instruction and by nothing else. That window is strictly larger than a
 * rewrite-backed run's, because such a run plants its breakpoints before any
 * initializer runs and a routed one cannot; see `Session::wait_for_image`.
 *
 * "or disarmed" is not a hedge. A tracee can find this section through
 * `getsectiondata` and zero it, which ends the window early. Measured, the
 * consequence is fail-closed and self-inflicted: after disarming, a `read` on a
 * virtual descriptor it already holds gets EBADF from the kernel -- the number is
 * not a kernel object -- and a fresh `open` is still routed, because umbra
 * breakpoints libc's `__open` stub independently of this library. So the tracee
 * loses its own descriptors and gains nothing. It is recorded because the
 * sentence used to say "and process exit", which was simply not true.
 *
 * Do not reintroduce a constructor that sets `umbra_control.magic`, and do not
 * take the value from the environment: arming has to happen after breakpoints
 * exist, and only umbra knows when that is.
 *
 * IF UMBRA IS NOT THERE
 * ---------------------
 * Nothing arms the control block, so every interposed function passes through to
 * libc and this library is inert. It is not a fallback layer and it does not
 * become one: without a supervisor there is no routing to fall back *from*.
 *
 * The trap itself, executed anyway (by hand, or by a build that armed the block
 * some other way), is refused by the kernel with **SIGSYS** -- measured. Under a
 * supervisor the same instruction is breakpointed and never reaches the kernel;
 * a supervisor that *resumed* one instead of answering it would get Darwin's
 * `nosys`, which returns ENOSYS and posts SIGSYS, which is why umbra answers
 * every trap it intercepts and never resumes one.
 *
 * DORMANCY
 * --------
 * DYLD_INSERT_LIBRARIES applies to every image in the exec chain, so this
 * library is loaded into more images than umbra means to route -- always the
 * `sandbox-exec` installer that umbra's supervised launch runs before the
 * target, and then into whatever the tracee execs afterwards. It must route
 * only where umbra says, and it does, for free: this file ships inert and
 * nothing here decides whether it is live. umbra arms an image by writing the
 * control block below, so an image umbra did not arm reaches libc exactly as it
 * did before.
 *
 * **The set of armed images is not "the one image named at launch".** It was,
 * and this section used to describe that two-image world -- installer and
 * target -- as if it were the whole story. It is not: `exec` replaces the
 * address space, dyld re-loads this library into the new image and re-runs its
 * (absent) constructor, and the control block comes back zeroed, so umbra
 * re-arms it there. The requirement umbra matches against is per-session and
 * follows that session's execs and its attached children, which is what makes a
 * shell's tool calls routed rather than silently inert. A *forked* child is the
 * opposite case and is not re-armed: `fork` copies an already-armed block, and
 * re-arming would fail the zero-check below by design.
 *
 * None of that changes anything in this file, which is the point of it being
 * here: dormancy is still decided entirely by whether the control block was
 * written, and this library still never asks which image it is in.
 *
 * VIRTUAL DESCRIPTORS
 * -------------------
 * umbra allocates the descriptor numbers, not this file, and they are always at
 * or above `umbra_control.floor` -- the RLIMIT_NOFILE ceiling umbra set on the
 * tracee before exec, and written into this library beside the arming magic. The kernel never allocates a number at or above its
 * own RLIMIT_NOFILE, so the two ranges cannot collide for the lifetime of the
 * process or any descendant, and the tracee cannot move the boundary because the
 * hard limit was lowered too. Two calls put a routed file below the floor. For
 * dup2 a pipe read end occupies the slot until close or restore. For F_DUPFD a
 * marked socket does, and the copy also survives an exec.
 * Other kernel descriptors pass through unchanged.
 *
 * LIMITS -- read these before assuming an operation is covered
 * ------------------------------------------------------------
 * 1. The table at the end of this file is the list of replaced names. It also has
 *    the names that the system library uses for its own calls
 *    (`__write_nocancel` and the like), so stdio's flush is routed. Of fcntl,
 *    the commands in `umbra_fcntl` are routed; all others go to libc. No fcntl
 *    kernel stub is breakpointed. "Not interposed" is not the same as "not
 *    routed". umbra also breakpoints libc syscall stubs, so a **path** operation
 *    this file does not replace -- `openat` is the one that matters -- is routed
 *    through the tracer instead, and works. Measured: `openat(AT_FDCWD, ...)` returns a
 *    virtual descriptor and writes through it.
 *
 *    `fstat` is not interposed here either; it is routed through the tracer, on
 *    the `fstat`(339) and `__fstat`(189) libc stubs.
 *
 *    Routing it needs the descriptor fence *more* than interposing it would,
 *    not less: every `fstat` in the process reaches a breakpoint, including
 *    libsystem's own on kernel descriptors, so the supervisor applies the same
 *    floor test this file applies to `read`/`write`/`close` before the call is
 *    resolved at all. Below the floor ordinary kernel descriptors pass through
 *    untouched. Measured: XPC bundle resolution `fstat`s fd 3 during startup
 *    and `cat` `fstat`s fd 1.
 *
 *    A **descriptor-relative** call that is neither in the table nor
 *    breakpointed reaches the kernel: the other `fcntl` commands, such as
 *    `F_SETLK`, and the directory-reading calls entry 6 below does not claim.
 *    A virtual descriptor is not a kernel object, so on a high number such a
 *    call receives EBADF; on a low one it reaches the pipe or the socket that
 *    holds the place. That is a refusal, not a wrong answer, and it is why the
 *    descriptor fence above is load-bearing rather than tidy. `openat` with a
 *    tracked virtual dirfd is routed through the tracer's path resolver.
 *
 *    Mappings of routed files are the kernel's own: `umbra_mmap` maps a local
 *    file that the supervisor lends for the call.
 * 2. A program that reaches the syscall layer directly -- its own `svc`, or a
 *    libc entry point that is not interposed -- is not routed by this file at
 *    all. Nothing here can prevent that, and nothing here claims to: what stops
 *    such a call writing the host is the kernel-enforced Seatbelt profile umbra
 *    installs before the target runs, never this library. That is unchanged by
 *    the calls the tracer routes -- `mkdir`(136), `fstat`(339)/`__fstat`(189),
 *    `setattrlistat`(524) (which is how `utimensat` reaches the kernel),
 *    `chdir`(12), and the four directory-read calls of entry 6 below, one of
 *    which (`close`) this file also interposes. `abi::TRACED_STUBS` is the
 *    authoritative list; this one names the shape and will go stale again if it
 *    is read as membership. Each is breakpointed at its libc stub, so a program that
 *    issues the `svc` itself bypasses every one of them exactly as it bypasses
 *    `open`, and Seatbelt is what refuses it.
 * 3. A store to a resident page of a shared mapping is not a call of any kind, so
 *    nothing here sees it. The supervisor finds the changed bytes at `msync`, at
 *    a sync of the file and at the end of the run.
 * 4. Unlinking or renaming a file that is open is not representable: umbra maps
 *    a descriptor to a logical *path*, so an unlinked open object has no name
 *    left to route to.
 * 5. Calls made before umbra arms this library are not routed -- dyld's image
 *    loading and every library initializer. See ARMING above and the note over
 *    `umbra_open`.
 * 6. Plain `ls` on a virtual descriptor is **routed**, and it takes four
 *    calls: `getattrlistbulk`(461), which is what `ls` actually uses,
 *    `fchdir`(13), and both `close`(6) and `__close_nocancel`(399). All four
 *    are in `TRACED_STUBS`; the first two are *only* there, and the two close
 *    forms are **both breakpointed and interposed by this file**. That is not
 *    a double route and it is the newly interesting fact here: `umbra_close`
 *    traps for a virtual descriptor. Public close of a low alias releases its routed
 *    binding before closing the reserved kernel slot. Only the latter reaches
 *    the real close stub. The two layers cover different
 *    calls -- this file rebinds the names in its table, also for the system
 *    library's own calls, and the breakpoint catches what it passes on. That is
 *    how `fts` releases its dirfd: through `__close_nocancel`, which this file
 *    serves for low numbers and leaves to the stub for high ones. A routed `open` of a directory is no
 *    longer refused, and `ls` lists the shadow's merged entries and exits 0 --
 *    measured end to end against a live NFSv4 fixture.
 *
 *    **This entry previously attributed the dirfd `close` refusal to "the
 *    tracer layer", and that named the wrong layer for the wrong symbol.**
 *    `close`(6) was interposed and *only* interposed -- it is one of the
 *    functions below -- and was never in `TRACED_STUBS` (it is now, which is
 *    what the paragraph above is about); what fts actually closes the dirfd with is
 *    `__close_nocancel`(399), which was neither interposed nor breakpointed.
 *    Both are in `TRACED_STUBS` and in the table below now, and that is where
 *    they are handled. The rest of that entry described a state master could no
 *    longer reach either: it claimed `ls` lists names through fts's `readdir`
 *    fallback and exits 1 at every errno, dying on SIGTRAP with the dirfd close
 *    refused, when in fact the run *stopped* at the routed directory `open`
 *    long before `getattrlistbulk` was reached.
 *
 *    Independently, `readdir` refills through the traced `__getdirentries64`
 *    (344). Legacy `getdirentries`(196) remains unserved.
 *    `ls -l` needs `listxattr`(240) plus a wider
 *    `getattrlistbulk` attribute set, which is refused by name because the
 *    bitmap is the reply layout. That refusal is `ENOTSUP` answered **to the
 *    tracee**, and it is evaluated *after* the supervisor's descriptor floor
 *    test, never before: the kernel serves the wider set perfectly well, so a
 *    descriptor umbra does not own must reach it untouched. Refusing earlier
 *    regressed `ls -l` on the rewrite-backed registries from exit 0 to a
 *    stopped run. `ls -l`'s `fstat` on a virtual *dirfd* is now
 *    supplied -- routing `fstat` did not use to reach it, because a routed
 *    `open` of a directory was refused before a dirfd was ever issued, and that
 *    is no longer true -- but `listxattr` is not, so `-l` stays unclaimed.
 * 7. `touch -t` and `-r` take the same path as plain `touch` and are expected
 *    to work, but nothing tests them, so they are claimed as unverified rather
 *    than as supported.
 * 8. `touch` on a file that **already exists** is served on the
 *    `nfs-userspace` registry only. It reaches the kernel as
 *    `setattrlistat`(524), which umbra routes on every registry -- but only
 *    `umbra-storage-nfs-userspace` can apply a timestamp, mapping it onto
 *    NFSv4's `FATTR4_TIME_ACCESS_SET`/`FATTR4_TIME_MODIFY_SET`.
 *    `umbra-storage-local`, `umbra-storage-nfs` and `umbra-storage-tar` refuse
 *    a timestamp update outright, each in its own `check_update`.
 *
 *    So on `--local-dev` and on kernel-`nfs`, `touch <existing>` is refused to
 *    the tracee with `ENOTSUP` and **the run survives** -- measured: exit 1,
 *    `touch: <path>: Operation not supported`, host untouched, nothing
 *    journalled. That is the point of the refusal rather than an accident of
 *    it: the check is `STORAGE_TIMESTAMP_FIDELITY_V1` at `resolve`, before any
 *    journal record exists, because reaching the backend's refusal from inside
 *    `prepare` would flush an intent for a change that never happened and stop
 *    the run. `touch` on a file that does not exist creates it on every
 *    registry; only the existing-file case is conditional.
 *
 *    Recorded here rather than only in the capability's own doc comment
 *    because this is the list a reader consults to learn what does not work,
 *    and a per-registry limitation on the canonical case of a shipped utility
 *    belongs in it. Implementing `utimensat(2)` in the three refusing backends
 *    and advertising the name is what removes this item.
 *
 * Adding an interposed function here is not sufficient to support it. umbra must
 * be able to represent the operation too, and the refusals above stay honest
 * only while both halves agree.
 */

#include <errno.h>
#include <fcntl.h>
#include <sys/ioctl.h>
#include <mach/mach.h>
#include <mach/mach_vm.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stddef.h>
#include <stdint.h>
#include <limits.h>
#include <sys/mman.h>
#include <sys/uio.h>
#include <sys/attr.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <mach-o/dyld.h>
#include <mach-o/loader.h>
#include <sys/stat.h>
#include <sys/time.h>
#include <time.h>
#include <sys/types.h>

/*
 * The reserved trap number, in x16.
 *
 * Far above every Darwin BSD syscall number and not a Mach trap (those are
 * negative), so it cannot be mistaken for a real call in either direction: the
 * kernel refuses it outright (SIGSYS), and umbra's decoder reaches its trap arm
 * only for this exact value. Changing it is a wire-format change shared with
 * `umbra-platform-macos/src/abi.rs`, which carries the same constant and a test
 * asserting the two agree.
 */
#define UMBRA_TRAP_NUMBER 0x554d4252 /* 'UMBR' */

/* Operation codes, in x0. Mirrored by `abi.rs`. */
#define UMBRA_OP_OPEN 1
#define UMBRA_DEVICE_OPEN 0x100000000L
#define UMBRA_OP_READ 2
#define UMBRA_OP_WRITE 3
#define UMBRA_OP_CLOSE 4
#define UMBRA_OP_GETFD 5
#define UMBRA_OP_GETCWD 6
#define UMBRA_OP_FLOCK 8
#define UMBRA_OP_SEEK 9
#define UMBRA_OP_PREAD 10
#define UMBRA_OP_GETPATH 11
#define UMBRA_OP_PLACE_MAP 12
#define UMBRA_OP_DUP 13
#define UMBRA_OP_DUP2 14
#define UMBRA_OP_FCHMOD 15
#define UMBRA_OP_SETFD 16
#define UMBRA_OP_PWRITE 17
#define UMBRA_OP_WRITEV 18
#define UMBRA_OP_FTRUNCATE 19
#define UMBRA_OP_GETFL 20
#define UMBRA_OP_SETFL 21
#define UMBRA_OP_DUPFD 22
#define UMBRA_OP_SYNC 23
#define UMBRA_OP_SETTIMES 24
#define UMBRA_OP_ALIASES 25
#define UMBRA_OP_PWRITEV 26
#define UMBRA_OP_READV 27
#define UMBRA_OP_PREADV 28
#define UMBRA_OP_LEND_MAP 29
#define UMBRA_OP_END_MAP 30
#define UMBRA_OP_SYNC_MAP 31

/*
 * What umbra writes to arm this library. See ARMING.
 *
 * It lives in its own section so umbra can find it by name while it is already
 * walking this image's load commands to plant breakpoints, rather than parsing a
 * symbol table. `used` keeps the linker from dropping it; `volatile` keeps the
 * compiler from caching a pre-arming read of `magic` across a call, because the
 * write comes from outside this process's own instruction stream.
 *
 * The layout is a wire format of little-endian `uint64_t`, mirrored by
 * `interpose::ARM_MAGIC` and `Session::arm_interposer` in `native.rs`. `magic`
 * and `floor` are written in one 16-byte poke, last. Before them come the bell
 * page and the process id, then the slot page, so a nonzero `slots` is always
 * complete. In an image that has no channel `slots` is zero, and the other two mean
 * nothing: a failed setup can leave them behind. Adding a field means changing both
 * sides.
 */
struct umbra_control {
    volatile uint64_t magic;
    volatile uint64_t floor;
    volatile uint64_t slots;
    volatile uint64_t bell;
    volatile uint64_t pid;
};

__attribute__((used)) static struct umbra_control umbra_control
    __attribute__((section("__DATA,__umbra_arm"))) = {0, 0, 0, 0, 0};

/*
 * Written by umbra, never here. `'UMBRARM1'` big-endian as a 64-bit literal, so
 * a partially-written or zeroed block cannot read as armed.
 */
#define UMBRA_ARM_MAGIC 0x554d425241524d31ULL

/* Whether umbra has armed this library. See ARMING. */
static int umbra_active(void) { return umbra_control.magic == UMBRA_ARM_MAGIC; }

/*
 * Calling the real libc function: by name, deliberately.
 *
 * dyld does not apply an interpose table to calls made from the interposing
 * image itself. Measured on this host: a replacement that calls `open` by name
 * creates the file once per call, with no recursion.
 *
 * `dlsym(RTLD_NEXT, ...)` was tried first, on the reasoning that it states the
 * intent rather than relying on dyld's policy. It **deadlocks**, and why is
 * worth recording. An interposed function here can run *before* this library's
 * constructor: dyld calls `open` while loading images, and those calls already
 * reach these replacements. The resolution therefore had to happen lazily inside
 * the wrapper -- which puts a `dlsym` call inside an `open` call dyld is making
 * while it holds its own loader lock, and the process hangs before reaching
 * `main`. Do not reintroduce it.
 */
extern int open(const char *, int, ...);
extern off_t lseek(int, off_t, int);
extern ssize_t pread(int, void *, size_t, off_t);
extern ssize_t read(int, void *, size_t);
extern ssize_t write(int, const void *, size_t);
extern int close(int);
extern int dup(int);
extern int dup2(int, int);
extern int pipe(int *);
extern int fcntl(int, int, ...);
extern ssize_t pwrite(int, const void *, size_t, off_t);
extern int ftruncate(int, off_t);

/*
 * Hand one operation to umbra.
 *
 * `failed` receives the carry flag: umbra sets it exactly when x0 holds an errno
 * rather than a result, which is the convention a Darwin arm64 syscall return
 * already uses -- so `abi::emulate_result` needs no special case for this trap.
 * Unsupervised, control does not come back here at all: see IF UMBRA IS NOT
 * THERE.
 *
 * "memory" is in the clobber list because umbra writes the caller's read buffer
 * while the thread is stopped at this instruction; without it the compiler is
 * free to keep a stale copy of those bytes.
 */
static long umbra_trap4(long op, long a1, long a2, long a3, long a4, int *failed) {
    register long x16 __asm__("x16") = UMBRA_TRAP_NUMBER;
    register long x0 __asm__("x0") = op;
    register long x1 __asm__("x1") = a1;
    register long x2 __asm__("x2") = a2;
    register long x3 __asm__("x3") = a3;
    register long carry __asm__("x4") = a4;
    __asm__ __volatile__("svc #0x80\n\t"
                         "cset x4, cs"
                         : "+r"(x0), "+r"(carry)
                         : "r"(x16), "r"(x1), "r"(x2), "r"(x3)
                         : "cc", "memory");
    *failed = (int)carry;
    return x0;
}

static long umbra_trap(long op, long a1, long a2, long a3, int *failed) {
    return umbra_trap4(op, a1, a2, a3, 0, failed);
}

/* Translate a trap answer into the POSIX return convention. */
static long umbra_finish(long value, int failed) {
    if (failed) {
        errno = (int)value;
        return -1;
    }
    return value;
}

/* A dup2 onto a kernel number reserves that slot with a read-only pipe
 * end. The supervisor owns the binding; this fork-inherited set selects
 * the public wrapper path. Exec with such a binding is refused. */
enum { ALIAS_NONE, ALIAS_HELD, ALIAS_UNKNOWN, ALIAS_COPY };
__attribute__((used)) static _Atomic unsigned char umbra_aliases[4096] = {[0 ... 4095] = ALIAS_UNKNOWN};

/* A copy made by F_DUPFD is held by a marked, unconnected socket: a
 * stray read or write on it fails. The mark stays with the socket over dup,
 * fork and exec. So a number that was closed behind the library, or by the
 * kernel, is seen at its next use, also when a host file has taken it. */
#define UMBRA_MARK_SEC 0x554d4252
#define UMBRA_MARK_USEC 0x4d31
static int umbra_stand_in(void) {
    int fd = socket(AF_UNIX, SOCK_STREAM, 0);
    struct timeval mark = {UMBRA_MARK_SEC, UMBRA_MARK_USEC};
    struct linger seen = {0, UMBRA_MARK_USEC}; /* what the supervisor can read */
    if (fd >= 0 && (setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &mark, sizeof mark) ||
                    setsockopt(fd, SOL_SOCKET, SO_LINGER, &seen, sizeof seen))) {
        int saved = errno;
        close(fd);
        errno = saved;
        return -1;
    }
    return fd;
}
static int umbra_marked(int fd) {
    struct timeval mark = {0, 0};
    socklen_t size = sizeof mark;
    int saved = errno;
    int found = !getsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &mark, &size) &&
                mark.tv_sec == UMBRA_MARK_SEC && mark.tv_usec == UMBRA_MARK_USEC;
    errno = saved;
    return found;
}
/* A new image starts without the table. Only a copy with the mark comes over an
 * exec or spawn, so a number without it is settled here. Umbra is asked for the
 * table at the first marked number only: the question is a stop, and a signal
 * handler that runs while a wait is held must not make one for a host number. */
__attribute__((used, noinline)) static int umbra_low(int fd) {
    unsigned char state = umbra_aliases[fd];
    if (state == ALIAS_UNKNOWN && !umbra_marked(fd)) {
        /* Another thread may have made a copy here: its state stays. */
        atomic_compare_exchange_strong(&umbra_aliases[fd], &state, ALIAS_NONE);
    } else if (state == ALIAS_UNKNOWN) {
        int failed = 0;
        umbra_trap(UMBRA_OP_ALIASES, (long)umbra_aliases, sizeof umbra_aliases, 0, &failed);
        if (failed) __builtin_trap();
    }
    return umbra_aliases[fd] == ALIAS_HELD || (umbra_aliases[fd] == ALIAS_COPY && umbra_marked(fd));
}

/*
 * Whether this descriptor is one umbra issued. See VIRTUAL DESCRIPTORS.
 *
 * **This predicate has a twin in Rust and they must agree.** `fstat` is routed
 * through the tracer rather than through this file -- libsystem calls its own
 * entry point, so there is nothing here to interpose -- and every `fstat` in
 * the process therefore reaches a breakpoint, including libsystem's own on
 * kernel descriptors. The supervisor applies this same test before resolving
 * one, in `Supervisor::syscall_entry`, against the same constant: umbra's
 * `descriptor_floor` is `DESCRIPTOR_FENCE`, which is also the `RLIMIT_NOFILE`
 * written into `umbra_control.floor` below. So the *value* cannot drift -- there
 * is one constant and one assignment in the whole tree -- but the *comparison*
 * is written twice, in two languages.
 *
 * `abi.rs`'s `the_interposers_descriptor_test_is_the_one_the_supervisor_applies`
 * pins this function's text so a change here fails a test that names the Rust
 * twin. Change one, change both.
 */
static int umbra_owns(int fd) {
    return umbra_active() && fd >= 0 &&
           ((uint64_t)fd >= umbra_control.floor || umbra_low(fd));
}

/*
 * `open` routes unconditionally when active, for every path.
 *
 * Not "paths that look like they belong to the run": the overlay *is* the
 * tracee's namespace, so which layer answers a path -- the run's shadow or the
 * read-only host base -- is a question only umbra can answer, and answering it
 * here would be a second resolver free to disagree with the real one. A path the
 * run's shadow does not cover is still resolved by umbra, which reads it from the
 * base and hands the bytes back. Every read still reaches umbra. Only the overlay
 * can skip a store lookup between consecutive pieces of the same base file.
 *
 * The exception is timing rather than policy: an `open` that runs before umbra
 * arms this library passes through. Those are dyld's own image loads and the
 * program's library initializers, which reached the host before this library
 * existed and still do, under the same Seatbelt profile. See ARMING.
 */
static int umbra_open(const char *path, int flags, ...) {
    mode_t mode = 0;
    if (flags & 0x0200 /* O_CREAT */) {
        va_list args;
        va_start(args, flags);
        mode = (mode_t)va_arg(args, int);
        va_end(args);
    }
    if (!umbra_active()) {
        return open(path, flags, mode);
    }
    int failed = 0;
    long value =
        umbra_trap(UMBRA_OP_OPEN, (long)path, (long)flags, (long)mode, &failed);
    /* Outside the range of a descriptor. The supervisor owns the resolved
     * operand and will bind it to this same-image import's open stub. */
    if (!failed && value == UMBRA_DEVICE_OPEN)
        return open(path, flags, mode);
    return (int)umbra_finish(value, failed);
}

static off_t umbra_lseek(int fd, off_t offset, int whence) {
    if (!umbra_owns(fd)) return lseek(fd, offset, whence);
    int failed = 0;
    long value = umbra_trap(UMBRA_OP_SEEK, fd, offset, whence, &failed);
    return umbra_finish(value, failed);
}

static ssize_t umbra_pread(int fd, void *buffer, size_t count, off_t offset) {
    if (!umbra_owns(fd)) return pread(fd, buffer, count, offset);
    int failed = 0;
    long value = umbra_trap4(UMBRA_OP_PREAD, fd, (long)buffer, count, offset, &failed);
    return umbra_finish(value, failed);
}

/*
 * A routed file is mapped by the program's own `mmap`, so the kernel gives every
 * answer: Umbra lends a local file as a file port, this function makes a descriptor
 * of it, maps it, closes it and reports. From the loan to the report only this thread
 * runs the program's code, and it takes no signal, so nobody sees the number or the
 * address early.
 */
extern int fileport_makefd(mach_port_t);
extern int guarded_close_np(int, const uint64_t *);
extern int change_fdguard_np(int, const uint64_t *, unsigned, const uint64_t *, unsigned, int *);
extern int pthread_sigmask(int, const unsigned *, unsigned *);

/* This process, or one it was forked from, made a shared mapping of a routed file. */
static _Atomic int umbra_mapped_shared;

/* The descriptor of a lent file, or -1. With no number free below the soft limit, the
 * limit is raised for this one call: no other thread runs the program's code meanwhile. */
static int umbra_lent_fd(mach_port_t port) {
    int fd = fileport_makefd(port);
    struct rlimit limit;
    if (fd >= 0 || errno != EMFILE || getrlimit(RLIMIT_NOFILE, &limit) ||
        limit.rlim_cur >= limit.rlim_max)
        return fd;
    const struct rlimit most = {limit.rlim_max, limit.rlim_max};
    if (!setrlimit(RLIMIT_NOFILE, &most)) {
        fd = fileport_makefd(port);
        int saved = errno;
        /* The program must not go on with another limit than its own. */
        if (setrlimit(RLIMIT_NOFILE, &limit)) __builtin_trap();
        errno = saved;
    }
    return fd;
}

/* A plain private read of a changed file that has no room for a local copy: its bytes
 * go into anonymous memory. Umbra has checked the arguments. */
static void *umbra_map_copy(void *address, size_t length, int fd, off_t offset) {
    char *bytes = mmap(address, length, PROT_READ | PROT_WRITE,
                       MAP_ANON | MAP_PRIVATE, -1, 0);
    if (bytes == MAP_FAILED) return MAP_FAILED;
    size_t done = 0;
    while (done < length) {
        ssize_t n = umbra_pread(fd, bytes + done, length - done, offset + (off_t)done);
        if (n < 0) goto fail;
        if (!n) break;
        done += (size_t)n;
    }
    if (!mprotect(bytes, length, PROT_READ)) return bytes;
fail: {
        int saved = errno;
        munmap(bytes, length);
        errno = saved;
        return MAP_FAILED;
    }
}

static void *umbra_mmap(void *address, size_t length, int prot, int flags,
                        int fd, off_t offset) {
    if (!umbra_owns(fd) || (flags & MAP_ANON))
        return mmap(address, length, prot, flags, fd, offset);
    const uint64_t form[5] = {(uint64_t)address, length, (uint64_t)(unsigned)prot,
                              (uint64_t)(unsigned)flags, (uint64_t)offset};
    const uint64_t guard = UMBRA_TRAP_NUMBER;
    const unsigned all = ~0u;
    unsigned before;
    int failed = 0, told = 0, saved = 0;
    long again = 0;
    void *result;
    pthread_sigmask(1 /* SIG_BLOCK */, &all, &before);
map:
    result = MAP_FAILED;
    long port = umbra_trap(UMBRA_OP_LEND_MAP, fd, (long)form, again, &failed);
    if (failed || !port) {
        pthread_sigmask(3 /* SIG_SETMASK */, &before, 0);
        if (!failed) return umbra_map_copy(address, length, fd, offset);
        errno = (int)port;
        return MAP_FAILED;
    }
    int lent = umbra_lent_fd((mach_port_t)port);
    saved = errno;
    mach_port_deallocate(mach_task_self(), (mach_port_t)port);
    if (lent >= 0) {
        result = mmap(address, length, prot, flags, lent, offset);
        saved = errno;
        /* An interposed `close` of another library must not see this number. */
        if (change_fdguard_np(lent, 0, 0, &guard, 3, 0) || guarded_close_np(lent, &guard))
            __builtin_trap();
    } else if (saved == EMFILE) {
        long placed = umbra_trap(UMBRA_OP_PLACE_MAP, fd, (long)form, 0, &failed);
        if (failed) saved = (int)placed;
        else result = (void *)placed;
    }
    if (result != MAP_FAILED && (flags & MAP_SHARED)) umbra_mapped_shared = 1;
    again = umbra_trap(UMBRA_OP_END_MAP, fd, result != MAP_FAILED, 1, &told);
    if (again == 1 && !told) {
        /* The run changed the file since the loan, so a private mapping can have bytes
         * that the run never had. Nobody has seen it. The next loan is the run's file. */
        munmap(result, length);
        goto map;
    }
    pthread_sigmask(3 /* SIG_SETMASK */, &before, 0);
    if (result == MAP_FAILED) errno = saved;
    return result;
}

/* The kernel answers first. Then Umbra sends what the range stored to the run's file,
 * before the program goes on: a sync that worked is a sync of the routed file. */
static int umbra_msync(void *address, size_t length, int flags) {
    if (!umbra_active() || !umbra_mapped_shared) return msync(address, length, flags);
    const unsigned all = ~0u;
    unsigned before;
    int failed = 0;
    long floor = (long)umbra_control.floor;
    pthread_sigmask(1 /* SIG_BLOCK */, &all, &before);
    umbra_trap(UMBRA_OP_SYNC_MAP, floor, (long)address, (long)length, &failed);
    int result = msync(address, length, flags), saved = errno;
    long sent = umbra_trap(UMBRA_OP_END_MAP, floor, !result, 0, &failed);
    pthread_sigmask(3 /* SIG_SETMASK */, &before, 0);
    if (!result) return (int)umbra_finish(sent, failed);
    errno = saved;
    return result;
}

static int umbra_dup(int fd) {
    if (!umbra_owns(fd)) return dup(fd);
    int failed = 0;
    long result = umbra_trap(UMBRA_OP_DUP, fd, 0, 0, &failed);
    return (int)umbra_finish(result, failed);
}

/*
 * The slot page, a wire format mirrored by `channel.rs`: six words (state, gate,
 * slot count, unused, reads that found no slot, reads that met the gate), then
 * 64-byte slots from offset 64.
 */
extern int getpid(void);
extern int pthread_threadid_np(void *, uint64_t *);
extern int __ulock_wait(uint32_t, void *, uint64_t, uint32_t);
extern int __ulock_wake(uint32_t, void *, uint64_t);
typedef _Atomic uint32_t umbra_word;
struct umbra_slot {
    umbra_word word;
    uint32_t unused;
    volatile uint64_t thread, fd, buffer, length, value, failed, spare;
};
struct umbra_slots {
    umbra_word state, gate, count, unused, busy, gated;
    char pad[40];
    struct umbra_slot slot[];
};
enum { SLOTS_OPEN = 1 };
enum { SLOT_FREE, SLOT_CLAIMED, SLOT_PUBLISHED, SLOT_ACCEPTED, SLOT_ANSWERED, SLOT_RETIRED };
#define UMBRA_SHARED_WAIT 3 /* UL_COMPARE_AND_WAIT_SHARED */

static int umbra_swap(umbra_word *word, uint32_t from, uint32_t to) {
    return __c11_atomic_compare_exchange_strong(word, &from, to, __ATOMIC_SEQ_CST, __ATOMIC_SEQ_CST);
}
static uint32_t umbra_load(umbra_word *word) {
    return __c11_atomic_load(word, __ATOMIC_SEQ_CST);
}

/* 1 when umbra answered through a slot; 0 when the read must use the trap, and
 * nothing has happened to it. */
static int umbra_slot_read(int fd, void *buffer, size_t count, long *value, int *failed) {
    struct umbra_slots *page = (struct umbra_slots *)umbra_control.slots;
    if (!page || (uint64_t)getpid() != umbra_control.pid) return 0;
    int saved = errno, answered = 0;
    unsigned all = ~0u, before = 0;
    pthread_sigmask(1 /* SIG_BLOCK */, &all, &before);
    struct umbra_slot *slot = 0;
    if (umbra_load(&page->state) != SLOTS_OPEN) goto out;
    if (!umbra_load(&page->gate)) {
        __c11_atomic_fetch_add(&page->gated, 1, __ATOMIC_RELAXED);
        goto out;
    }
    uint32_t slots = umbra_load(&page->count);
    for (uint32_t i = 0; i < slots && !slot; i++)
        if (umbra_swap(&page->slot[i].word, SLOT_FREE, SLOT_CLAIMED)) slot = &page->slot[i];
    if (!slot) {
        __c11_atomic_fetch_add(&page->busy, 1, __ATOMIC_RELAXED);
        goto out;
    }
    uint64_t thread = 0;
    pthread_threadid_np(0, &thread);
    slot->thread = thread;
    slot->fd = (uint64_t)fd;
    slot->buffer = (uint64_t)buffer;
    slot->length = count;
    /* A close that missed this claim has already changed the state. One that
     * comes later finds the slot and retires it, so the swap fails or the
     * word changes before the sleep below. */
    if (umbra_load(&page->state) == SLOTS_OPEN &&
        umbra_swap(&slot->word, SLOT_CLAIMED, SLOT_PUBLISHED)) {
        umbra_word *bell = (umbra_word *)umbra_control.bell;
        __c11_atomic_fetch_add(bell, 1, __ATOMIC_SEQ_CST);
        __ulock_wake(UMBRA_SHARED_WAIT, bell, 0);
        uint32_t now;
        while ((now = umbra_load(&slot->word)) != SLOT_ANSWERED && now != SLOT_RETIRED)
            __ulock_wait(UMBRA_SHARED_WAIT, &slot->word, now, 0);
        if (now == SLOT_ANSWERED) {
            *value = (long)slot->value;
            *failed = (int)slot->failed;
            answered = 1;
        }
    }
    __c11_atomic_store(&slot->word, SLOT_FREE, __ATOMIC_SEQ_CST);
out:
    errno = saved;
    pthread_sigmask(3 /* SIG_SETMASK */, &before, 0);
    return answered;
}

static ssize_t umbra_read(int fd, void *buffer, size_t count) {
    if (!umbra_owns(fd)) {
        return read(fd, buffer, count);
    }
    int failed = 0;
    long value;
    if (!umbra_slot_read(fd, buffer, count, &value, &failed))
        value = umbra_trap(UMBRA_OP_READ, (long)fd, (long)buffer, (long)count, &failed);
    return (ssize_t)umbra_finish(value, failed);
}

static ssize_t umbra_write(int fd, const void *buffer, size_t count) {
    if (!umbra_owns(fd)) {
        return write(fd, buffer, count);
    }
    int failed = 0;
    long value =
        umbra_trap(UMBRA_OP_WRITE, (long)fd, (long)buffer, (long)count, &failed);
    return (ssize_t)umbra_finish(value, failed);
}

/* The C library's own calls. Its streams reach the kernel by these names. */
extern ssize_t __write_nocancel(int, const void *, size_t);
extern ssize_t __writev_nocancel(int, const struct iovec *, int);
extern ssize_t __pwrite_nocancel(int, const void *, size_t, off_t);
extern ssize_t __read_nocancel(int, void *, size_t);
extern ssize_t __pread_nocancel(int, void *, size_t, off_t);
extern int __close_nocancel(int);
extern int __fsync_nocancel(int);
static ssize_t umbra_write_nc(int fd, const void *buffer, size_t count) {
    return umbra_owns(fd) ? umbra_write(fd, buffer, count) : __write_nocancel(fd, buffer, count);
}

static ssize_t umbra_pwrite(int fd, const void *buffer, size_t count, off_t offset) {
    if (!umbra_owns(fd)) return pwrite(fd, buffer, count, offset);
    int failed = 0;
    long value = umbra_trap4(UMBRA_OP_PWRITE, fd, (long)buffer, (long)count, offset, &failed);
    return (ssize_t)umbra_finish(value, failed);
}

static int umbra_ftruncate(int fd, off_t length) {
    if (!umbra_owns(fd)) return ftruncate(fd, length);
    int failed = 0;
    long value = umbra_trap(UMBRA_OP_FTRUNCATE, fd, length, 0, &failed);
    return (int)umbra_finish(value, failed);
}

static ssize_t umbra_writev(int fd, const struct iovec *vector, int count) {
    if (!umbra_owns(fd)) return writev(fd, vector, count);
    int failed = 0;
    long value = umbra_trap(UMBRA_OP_WRITEV, fd, (long)vector, count, &failed);
    return (ssize_t)umbra_finish(value, failed);
}

extern ssize_t __pwritev_nocancel(int, const struct iovec *, int, off_t);
static ssize_t umbra_pwritev(int fd, const struct iovec *vector, int count, off_t offset) {
    if (!umbra_owns(fd)) return pwritev(fd, vector, count, offset);
    int failed = 0;
    long value = umbra_trap4(UMBRA_OP_PWRITEV, fd, (long)vector, count, offset, &failed);
    return (ssize_t)umbra_finish(value, failed);
}
static ssize_t umbra_pwritev_nc(int fd, const struct iovec *vector, int count, off_t offset) {
    return umbra_owns(fd) ? umbra_pwritev(fd, vector, count, offset) : __pwritev_nocancel(fd, vector, count, offset);
}

static ssize_t umbra_writev_nc(int fd, const struct iovec *vector, int count) {
    return umbra_owns(fd) ? umbra_writev(fd, vector, count) : __writev_nocancel(fd, vector, count);
}
static ssize_t umbra_pwrite_nc(int fd, const void *buffer, size_t count, off_t offset) {
    return umbra_owns(fd) ? umbra_pwrite(fd, buffer, count, offset) : __pwrite_nocancel(fd, buffer, count, offset);
}
static ssize_t umbra_read(int fd, void *buffer, size_t count);
static ssize_t umbra_read_nc(int fd, void *buffer, size_t count) {
    return umbra_owns(fd) ? umbra_read(fd, buffer, count) : __read_nocancel(fd, buffer, count);
}

static ssize_t umbra_pread_nc(int fd, void *buffer, size_t count, off_t offset) {
    return umbra_owns(fd) ? umbra_pread(fd, buffer, count, offset) : __pread_nocancel(fd, buffer, count, offset);
}

static int umbra_release(int fd) {
    int failed = 0;
    long value = umbra_trap(UMBRA_OP_CLOSE, (long)fd, 0, 0, &failed);
    if (!failed && (uint64_t)fd < umbra_control.floor) umbra_aliases[fd] = 0;
    return (int)umbra_finish(value, failed);
}

static int umbra_close(int fd) {
    if (!umbra_owns(fd)) {
        return close(fd);
    }
    if (umbra_release(fd)) return -1;
    return (uint64_t)fd < umbra_control.floor ? close(fd) : 0;
}

/* High numbers keep their stop on the stub. */
static int umbra_close_nc(int fd) {
    return umbra_owns(fd) && (uint64_t)fd < umbra_control.floor ? umbra_close(fd) : __close_nocancel(fd);
}

/* Fixed-signature slow path. No variadic operand is consumed for F_GETFD. */
__attribute__((used, noinline)) static int umbra_getfd(int fd) {
    int failed = 0;
    long value = umbra_trap(UMBRA_OP_GETFD, (long)fd, 0, 0, &failed);
    return (int)umbra_finish(value, failed);
}

static int umbra_dup2(int fd, int target) {
    if (!umbra_owns(fd)) {
        int routed = umbra_owns(target); /* asked before the host file takes the number */
        int result = dup2(fd, target);
        if (result >= 0 && routed && umbra_release(target)) return -1;
        return result;
    }
    if (target < 0 || (uint64_t)target >= 2 * umbra_control.floor) {
        errno = EBADF;
        return -1;
    }
    int reserve = (uint64_t)target < umbra_control.floor && !umbra_low(target);
    if (reserve) {
        /* Validate before displacing anything. Never leave the original
         * kernel file available for a libc-internal write to the alias. */
        if (umbra_getfd(fd) < 0) return -1;
        int pair[2];
        if (pipe(pair)) return -1;
        int result = dup2(pair[0], target);
        int saved = errno;
        if (pair[0] != target) close(pair[0]);
        if (pair[1] != target || result < 0) close(pair[1]);
        if (result < 0) {
            errno = saved;
            return -1;
        }
    }
    int failed = 0;
    long value = umbra_trap(UMBRA_OP_DUP2, fd, target, 0, &failed);
    if (!failed && !reserve && fd != target && (uint64_t)target < umbra_control.floor &&
        fcntl(target, F_SETFD, 0) < 0) {
        umbra_trap(UMBRA_OP_SETFD, target, -1, 0, &failed);
        return -1;
    }
    if (reserve) {
        if (failed) close(target);
        else umbra_aliases[target] = ALIAS_HELD;
    }
    return (int)umbra_finish(value, failed);
}

static int umbra_copy(void *to, const void *from, size_t length);
/* The kernel picks the number: the lowest free one at or above `least`, over
 * its own descriptors and the stand-ins of routed copies. Each copy gets a new
 * stand-in: another one could be closed while it is copied. The new one uses
 * the lowest free number until it is moved. */
static int umbra_dupfd(int fd, int least, int cloexec) {
    int failed = 0;
    if (umbra_getfd(fd) < 0) return -1;
    struct rlimit limit;
    if (getrlimit(RLIMIT_NOFILE, &limit)) return -1;
    if (least < 0 || (uint64_t)least >= umbra_control.floor || (uint64_t)least >= limit.rlim_cur) {
        errno = EINVAL;
        return -1;
    }
    int held = umbra_stand_in();
    if (held < 0) return -1;
    if (held < least) {
        int found = fcntl(held, F_DUPFD, least), saved = errno;
        close(held);
        if (found < 0) {
            errno = saved;
            return -1;
        }
        held = found;
    }
    if (cloexec && fcntl(held, F_SETFD, FD_CLOEXEC) < 0) {
        int saved = errno;
        close(held);
        errno = saved;
        return -1;
    }
    long value = umbra_trap(UMBRA_OP_DUPFD, fd, held, cloexec, &failed);
    if (failed) close(held);
    else umbra_aliases[held] = ALIAS_COPY;
    return (int)umbra_finish(value, failed);
}

static int umbra_sync(int fd, int data_only) {
    int failed = 0;
    long value = umbra_trap(UMBRA_OP_SYNC, fd, data_only, 0, &failed);
    return (int)umbra_finish(value, failed);
}
extern int fsync(int);
extern int fdatasync(int);
static int umbra_fsync(int fd) { return umbra_owns(fd) ? umbra_sync(fd, 0) : fsync(fd); }
static int umbra_fsync_nc(int fd) { return umbra_owns(fd) ? umbra_sync(fd, 0) : __fsync_nocancel(fd); }
static int umbra_fdatasync(int fd) { return umbra_owns(fd) ? umbra_sync(fd, 1) : fdatasync(fd); }

extern int fsetattrlist(int, void *, void *, size_t, uint32_t);
static int umbra_fsetattrlist(int fd, void *list, void *buffer, size_t size, uint32_t options) {
    if (!umbra_owns(fd)) return fsetattrlist(fd, list, buffer, size, options);
    uint64_t call[4] = {(uint64_t)list, (uint64_t)buffer, size, options};
    int failed = 0;
    long value = umbra_trap(UMBRA_OP_SETTIMES, fd, (long)call, 0, &failed);
    return (int)umbra_finish(value, failed);
}
extern int clock_gettime(clockid_t, struct timespec *);
extern int futimens(int, const struct timespec *);
static int umbra_futimens(int fd, const struct timespec *times) {
    if (!umbra_owns(fd)) return futimens(fd, times);
    struct timespec now, given[2] = {{0, UTIME_NOW}, {0, UTIME_NOW}}, out[2];
    if (times && umbra_copy(given, times, sizeof given)) return -1;
    struct attrlist list = {ATTR_BIT_MAP_COUNT, 0, 0, 0, 0, 0, 0};
    size_t n = 0;
    clock_gettime(CLOCK_REALTIME, &now);
    for (int i = 1; i >= 0; i--) {
        if (given[i].tv_nsec == UTIME_OMIT) continue;
        list.commonattr |= i ? ATTR_CMN_MODTIME : ATTR_CMN_ACCTIME;
        out[n++] = given[i].tv_nsec == UTIME_NOW ? now : given[i];
    }
    if (!n) return umbra_getfd(fd) < 0 ? -1 : 0;
    return umbra_fsetattrlist(fd, &list, out, n * sizeof *out, 0);
}
extern int futimes(int, const struct timeval *);
static int umbra_futimes(int fd, const struct timeval *times) {
    if (!umbra_owns(fd)) return futimes(fd, times);
    struct timeval given[2];
    if (!times) return umbra_futimens(fd, 0);
    if (umbra_copy(given, times, sizeof given)) return -1;
    struct timespec out[2];
    for (int i = 0; i < 2; i++) out[i] = (struct timespec){given[i].tv_sec, given[i].tv_usec * 1000L};
    return umbra_futimens(fd, out);
}

__attribute__((used, noinline)) static int umbra_fcntl_more(int fd, int command, long arg) {
    int failed = 0;
    if (command == F_FULLFSYNC || command == F_BARRIERFSYNC) return umbra_sync(fd, 0);
    if (command == F_DUPFD || command == F_DUPFD_CLOEXEC)
        return umbra_dupfd(fd, (int)arg, command == F_DUPFD_CLOEXEC);
    long value = command == F_GETFL   ? umbra_trap(UMBRA_OP_GETFL, fd, 0, 0, &failed)
                                      : umbra_trap(UMBRA_OP_SETFL, fd, (int)arg, 0, &failed);
    return (int)umbra_finish(value, failed);
}

/* Use a checked copy even in our own task: a bad fcntl argument must not
 * turn into a fault in the caller. */
static int umbra_copy(void *to, const void *from, size_t length) {
    mach_vm_size_t copied = 0;
    if (mach_vm_read_overwrite(mach_task_self(), (uintptr_t)from, length,
                               (uintptr_t)to, &copied) != KERN_SUCCESS ||
        copied != length) {
        errno = EFAULT;
        return -1;
    }
    return 0;
}

__attribute__((used, noinline)) static int umbra_getlk(int fd, struct flock *arg) {
    if (umbra_getfd(fd) < 0) return -1;
    struct flock query;
    if (umbra_copy(&query, arg, sizeof query)) return -1;
    if ((query.l_type != F_RDLCK && query.l_type != F_WRLCK) ||
        (query.l_whence != SEEK_SET && query.l_whence != SEEK_CUR &&
         query.l_whence != SEEK_END)) {
        errno = EINVAL;
        return -1;
    }
    /* No routed descriptor can acquire a record lock. If SETLK is served
     * later, query that lock table here. Whole-file flock is independent. */
    query.l_type = F_UNLCK;
    return umbra_copy(arg, &query, sizeof query);
}

__attribute__((used, noinline)) static int umbra_getpath(int fd, char *path) {
    int failed = 0;
    long value = umbra_trap(UMBRA_OP_GETPATH, fd, (long)path, 0, &failed);
    return (int)umbra_finish(value, failed);
}

/* Older SDKs keep this name private, and their kernels ignore the bit in
 * F_SETFD. The supervisor asks the running kernel before it keeps the flag. */
#ifndef FD_CLOFORK
#define FD_CLOFORK 2
#endif
__attribute__((used, noinline)) static int umbra_setfd(int fd, int flags) {
    int failed = 0;
    int mark = flags & (FD_CLOEXEC | FD_CLOFORK); /* the kernel ignores every other bit */
    if ((uint64_t)fd >= umbra_control.floor)
        return (int)umbra_finish(umbra_trap(UMBRA_OP_SETFD, fd, mark, 0, &failed), failed);
    /* Umbra refuses close-on-fork on a dup2 copy and names it: its pipe has no
     * mark, so a fork child could not tell that the number is closed. */
    /* Publish a mark last; withdraw it first. */
    if (mark && fcntl(fd, F_SETFD, mark) < 0) mark = -1;
    long result = umbra_trap(UMBRA_OP_SETFD, fd, mark, 0, &failed);
    if (!failed && !mark && fcntl(fd, F_SETFD, 0) < 0)
        result = umbra_trap(UMBRA_OP_SETFD, fd, -1, 0, &failed);
    return (int)umbra_finish(result, failed);
}

/* FIOCLEX and FIONCLEX change close-on-exec only; close-on-fork stays as it
 * is, on the reserved number and in umbra's record. */
#define UMBRA_KEEP_CLOFORK 4
__attribute__((used, noinline)) static int umbra_clo_ioctl(int fd, unsigned long op) {
    if (!umbra_owns(fd)) return ioctl(fd, op);
    int failed = 0, low = (uint64_t)fd < umbra_control.floor;
    int mark = UMBRA_KEEP_CLOFORK | (op == FIOCLEX ? FD_CLOEXEC : 0);
    /* Publish a mark last; withdraw it first. */
    if (low && op == FIOCLEX && ioctl(fd, op) < 0) mark = -1;
    long result = umbra_trap(UMBRA_OP_SETFD, fd, mark, 0, &failed);
    if (!failed && low && op == FIONCLEX && ioctl(fd, op) < 0)
        result = umbra_trap(UMBRA_OP_SETFD, fd, -1, 0, &failed);
    return (int)umbra_finish(result, failed);
}
_Static_assert(FIOCLEX == 0x20006601 && FIONCLEX == 0x20006602, "ioctl");
__attribute__((naked)) static int umbra_ioctl(int fd __attribute__((unused)), unsigned long op __attribute__((unused)), ...) {
    __asm__ __volatile__(
        "mov x9, #0x6601\n\t"
        "movk x9, #0x2000, lsl #16\n\t"
        "cmp x1, x9\n\t"
        "b.eq 1f\n\t"
        "add x9, x9, #1\n\t"
        "cmp x1, x9\n\t"
        "b.eq 1f\n\t"
        "b _ioctl\n\t"
        "1: b _umbra_clo_ioctl\n\t");
}
_Static_assert(F_SETFD == 2 && F_GETLK == 7 && F_GETFD == 1 && F_GETPATH == 50, "fcntl shim command numbers");
_Static_assert(UMBRA_ARM_MAGIC == 0x554d425241524d31ULL,
               "fcntl shim immediates must match UMBRA_ARM_MAGIC");
_Static_assert(offsetof(struct umbra_control, floor) == 8,
               "fcntl shim floor load must match the control layout");

/* Darwin arm64 variadic arguments can live in the caller's stack area.
 * Passthrough therefore tail-branches without touching SP, LR, x0-x8 or
 * vector registers. Only caller-scratch x9-x11 and condition flags change.
 * The same-image libc import has the binding policy documented above.
 * This reaches public dyld-bound fcntl calls, not libc-internal calls. */
/* The commands that are looked at: 0 F_DUPFD, 1 F_GETFD, 2 F_SETFD, 3 F_GETFL,
 * 4 F_SETFL, 7 F_GETLK, 50 F_GETPATH, 51 F_FULLFSYNC, 67 F_DUPFD_CLOEXEC,
 * 85 F_BARRIERFSYNC. */
#define UMBRA_FCNTL(NAME, REAL) \
__attribute__((naked)) static int NAME(int fd __attribute__((unused)), int command __attribute__((unused)), ...) { \
    __asm__ __volatile__( \
        "cmp w1, #0\n\t" \
        "b.eq 2f\n\t" \
        "cmp w1, #3\n\t" \
        "b.eq 2f\n\t" \
        "cmp w1, #4\n\t" \
        "b.eq 2f\n\t" \
        "cmp w1, #67\n\t" \
        "b.eq 2f\n\t" \
        "cmp w1, #51\n\t" \
        "b.eq 2f\n\t" \
        "cmp w1, #85\n\t" \
        "b.eq 2f\n\t" \
        "cmp w1, #1\n\t" \
        "b.eq 2f\n\t" \
        "cmp w1, #2\n\t" \
        "b.eq 2f\n\t" \
        "cmp w1, #7\n\t" \
        "b.eq 2f\n\t" \
        "cmp w1, #50\n\t" \
        "b.ne 1f\n\t" \
        "2: tbnz w0, #31, 1f\n\t" \
        "adrp x9, _umbra_control@PAGE\n\t" \
        "add x9, x9, _umbra_control@PAGEOFF\n\t" \
        "ldr x10, [x9]\n\t" \
        "movz x11, #0x4d31\n\t" \
        "movk x11, #0x4152, lsl #16\n\t" \
        "movk x11, #0x4252, lsl #32\n\t" \
        "movk x11, #0x554d, lsl #48\n\t" \
        "cmp x10, x11\n\t" \
        "b.ne 1f\n\t" \
        "ldr x10, [x9, #8]\n\t" \
        "uxtw x11, w0\n\t" \
        "cmp x11, x10\n\t" \
        "b.lo 6f\n\t" \
        "cmp w1, #2\n\t" \
        "b.ne 5f\n\t" \
        "ldr w1, [sp]\n\t" \
        "b _umbra_setfd\n\t" \
        "6: adrp x9, _umbra_aliases@PAGE\n\t" \
        "add x9, x9, _umbra_aliases@PAGEOFF\n\t" \
        "add x9, x9, x11\n\t" \
        "ldarb w10, [x9]\n\t" \
        "cbz w10, 1f\n\t" \
        "cmp w10, #1\n\t" \
        "b.eq 8f\n\t" \
        "stp x29, x30, [sp, #-32]!\n\t" \
        "stp x0, x1, [sp, #16]\n\t" \
        "mov x29, sp\n\t" \
        "bl _umbra_low\n\t" \
        "mov w10, w0\n\t" \
        "ldp x0, x1, [sp, #16]\n\t" \
        "ldp x29, x30, [sp], #32\n\t" \
        "cbz w10, 1f\n\t" \
        "8:\n\t" \
        "cmp w1, #2\n\t" \
        "b.ne 5f\n\t" \
        "ldr w1, [sp]\n\t" \
        "b _umbra_setfd\n\t" \
        "5: cmp w1, #0\n\t" \
        "b.eq 7f\n\t" \
        "cmp w1, #3\n\t" \
        "b.eq 7f\n\t" \
        "cmp w1, #4\n\t" \
        "b.eq 7f\n\t" \
        "cmp w1, #67\n\t" \
        "b.eq 7f\n\t" \
        "cmp w1, #51\n\t" \
        "b.eq 7f\n\t" \
        "cmp w1, #85\n\t" \
        "b.eq 7f\n\t" \
        "cmp w1, #1\n\t" \
        "b.ne 3f\n\t" \
        "b _umbra_getfd\n\t" \
        "3: cmp w1, #50\n\t" \
        "ldr x1, [sp]\n\t" \
        "b.ne 4f\n\t" \
        "b _umbra_getpath\n\t" \
        "4: " \
        "b _umbra_getlk\n\t" \
        "7: mov x2, #0\n\t" \
        "cmp w1, #0\n\t" \
        "b.eq 9f\n\t" \
        "cmp w1, #4\n\t" \
        "b.eq 9f\n\t" \
        "cmp w1, #67\n\t" \
        "b.ne 10f\n\t" \
        "9: ldr x2, [sp]\n\t" \
        "10:\n\t" \
        "b _umbra_fcntl_more\n\t" \
        "1: b " REAL "\n\t"); \
}
UMBRA_FCNTL(umbra_fcntl, "_fcntl")

/* The C library asks for a stream's flags by this name. */
extern int umbra_real_fcntl_nc(int, int, ...) __asm__("_fcntl$NOCANCEL");
UMBRA_FCNTL(umbra_fcntl_nc, "\"_fcntl$NOCANCEL\"")

extern ssize_t __readv_nocancel(int, const struct iovec *, int);
extern ssize_t __preadv_nocancel(int, const struct iovec *, int, off_t);
static ssize_t umbra_scatter(int fd, const struct iovec *vector, int count, int positioned, off_t offset) {
    int failed = 0;
    long value = umbra_trap4(positioned ? UMBRA_OP_PREADV : UMBRA_OP_READV, fd, (long)vector, count, offset, &failed);
    return (ssize_t)umbra_finish(value, failed);
}
static ssize_t umbra_readv(int fd, const struct iovec *v, int n) { return umbra_owns(fd) ? umbra_scatter(fd, v, n, 0, 0) : readv(fd, v, n); }
static ssize_t umbra_preadv(int fd, const struct iovec *v, int n, off_t at) { return umbra_owns(fd) ? umbra_scatter(fd, v, n, 1, at) : preadv(fd, v, n, at); }
static ssize_t umbra_readv_nc(int fd, const struct iovec *v, int n) { return umbra_owns(fd) ? umbra_scatter(fd, v, n, 0, 0) : __readv_nocancel(fd, v, n); }
static ssize_t umbra_preadv_nc(int fd, const struct iovec *v, int n, off_t at) { return umbra_owns(fd) ? umbra_scatter(fd, v, n, 1, at) : __preadv_nocancel(fd, v, n, at); }

extern int fchmod(int, mode_t);
static int umbra_fchmod(int fd, mode_t mode) {
    if (!umbra_owns(fd)) return fchmod(fd, mode);
    int failed = 0;
    long result = umbra_trap(UMBRA_OP_FCHMOD, fd, mode, 0, &failed);
    if (failed) {
        errno = (int)result;
        return -1;
    }
    return 0;
}

extern int flock(int, int);
static int umbra_flock(int fd, int operation) {
    /* Only armed routed launches own numbers. Never lock a reservation pipe. */
    if (!umbra_owns(fd))
        return flock(fd, operation);
    int failed = 0;
    long result = umbra_trap(UMBRA_OP_FLOCK, fd, operation, 0, &failed);
    if (failed) {
        errno = (int)result;
        return -1;
    }
    return 0;
}

extern char *getcwd(char *, size_t);
extern void *malloc(size_t);
extern void free(void *);

static char *umbra_getcwd(char *buf, size_t size) {
    if (!umbra_active()) return getcwd(buf, size);
    if (buf && !size) {
        errno = EINVAL;
        return NULL;
    }
    int failed = 0;
    char *out = buf;
    if (!out) {
        /* Darwin ignores size for NULL. Ask for the required allocation,
         * including NUL, before the one copy. Never guess a PATH_MAX. */
        long length = umbra_trap(UMBRA_OP_GETCWD, 0, 0, 0, &failed);
        if (failed || length <= 0) {
            errno = failed ? (int)length : EIO;
            return NULL;
        }
        size = (size_t)length;
        out = malloc(size);
        if (!out) return NULL;
    }
    long result = umbra_trap(UMBRA_OP_GETCWD, (long)out, (long)size, 0, &failed);
    if (failed) {
        if (!buf) free(out);
        errno = (int)result;
        return NULL;
    }
    return out;
}

/* Natively the program is image 0. This library is listed before it, so give index 0
 * back to the program and move the images before it up by one. */
static uint32_t umbra_image(uint32_t index) {
    uint32_t count = _dyld_image_count();
    for (uint32_t i = 0; i < count; i++) {
        const struct mach_header *h = _dyld_get_image_header(i);
        if (h && h->filetype == MH_EXECUTE) return index == 0 ? i : index <= i ? index - 1 : index;
    }
    return index;
}
static const char *umbra_image_name(uint32_t index) { return _dyld_get_image_name(umbra_image(index)); }
static const struct mach_header *umbra_image_header(uint32_t index) { return _dyld_get_image_header(umbra_image(index)); }
static intptr_t umbra_image_slide(uint32_t index) { return _dyld_get_image_vmaddr_slide(umbra_image(index)); }

struct umbra_interpose_entry {
    const void *replacement;
    const void *original;
};

__attribute__((used)) static struct umbra_interpose_entry umbra_interposed[]
    __attribute__((section("__DATA,__interpose"))) = {
        {(const void *)umbra_open, (const void *)open},
        {(const void *)umbra_lseek, (const void *)lseek},
        {(const void *)umbra_pread, (const void *)pread},
        {(const void *)umbra_mmap, (const void *)mmap},
        {(const void *)umbra_msync, (const void *)msync},
        {(const void *)umbra_dup, (const void *)dup},
        {(const void *)umbra_dup2, (const void *)dup2},
        {(const void *)umbra_read, (const void *)read},
        {(const void *)umbra_write, (const void *)write},
        {(const void *)umbra_pwrite, (const void *)pwrite},
        {(const void *)umbra_writev, (const void *)writev},
        {(const void *)umbra_pwritev, (const void *)pwritev},
        {(const void *)umbra_readv, (const void *)readv},
        {(const void *)umbra_preadv, (const void *)preadv},
        {(const void *)umbra_readv_nc, (const void *)__readv_nocancel},
        {(const void *)umbra_preadv_nc, (const void *)__preadv_nocancel},
        {(const void *)umbra_pwritev_nc, (const void *)__pwritev_nocancel},
        {(const void *)umbra_ftruncate, (const void *)ftruncate},
        {(const void *)umbra_fsync, (const void *)fsync},
        {(const void *)umbra_write_nc, (const void *)__write_nocancel},
        {(const void *)umbra_writev_nc, (const void *)__writev_nocancel},
        {(const void *)umbra_pwrite_nc, (const void *)__pwrite_nocancel},
        {(const void *)umbra_read_nc, (const void *)__read_nocancel},
        {(const void *)umbra_pread_nc, (const void *)__pread_nocancel},
        {(const void *)umbra_fcntl_nc, (const void *)umbra_real_fcntl_nc},
        {(const void *)umbra_close_nc, (const void *)__close_nocancel},
        {(const void *)umbra_fsync_nc, (const void *)__fsync_nocancel},
        {(const void *)umbra_fdatasync, (const void *)fdatasync},
        {(const void *)umbra_futimes, (const void *)futimes},
        {(const void *)umbra_futimens, (const void *)futimens},
        {(const void *)umbra_fsetattrlist, (const void *)fsetattrlist},
        {(const void *)umbra_getcwd, (const void *)getcwd},
        {(const void *)umbra_flock, (const void *)flock},
        {(const void *)umbra_fchmod, (const void *)fchmod},
        {(const void *)umbra_close, (const void *)close},
        {(const void *)umbra_ioctl, (const void *)ioctl},
        {(const void *)umbra_fcntl, (const void *)fcntl},
        {(const void *)umbra_image_name, (const void *)_dyld_get_image_name},
        {(const void *)umbra_image_header, (const void *)_dyld_get_image_header},
        {(const void *)umbra_image_slide, (const void *)_dyld_get_image_vmaddr_slide},
};
