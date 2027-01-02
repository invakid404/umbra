// What a program finds from its own executable's location (#687).
// Usage: umbra-own-path <case> [folder [named]]
//   folder: the install folder as the caller knows it. Changes to the install are made there, so a case
//   reaches the call under test even when the program is told another path. Lookups use the folder that the
//   program derives from its own path; with "named" they use the given folder too.
// Each call's result and errno are saved before any output and printed as they were. The errno of a call that
// succeeded means nothing, and a comparison has to ignore it. posix_spawn returns its error number.
// Overlaps are ordered by acknowledgement over pipes. Uses local files and child processes it starts.
// umbra-own-path.sh builds the installs around it. TOP is the folder that holds them.
#include <CoreFoundation/CoreFoundation.h>
#include <dirent.h>
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <libproc.h>
#include <limits.h>
#include <mach/mach.h>
#include <mach-o/dyld.h>
#include <mach-o/dyld_images.h>
#include <mach-o/getsect.h>
#include <mach-o/loader.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/sysctl.h>
#include <sys/event.h>
#include <sys/wait.h>
#include <unistd.h>
extern char **environ;
static char raw[PATH_MAX], real[PATH_MAX], dir[PATH_MAX], home[PATH_MAX];
static const char *who = "app";
static FILE *to;
static int absolute;
#define SAY(...) do { fprintf(to, "routed: %s ", who); fprintf(to, __VA_ARGS__); fputc('\n', to); if (fflush(to)) { int bad = errno; dprintf(2, "routed: %s write failed: errno=%d\n", who, bad); } } while (0)
// Run one call and keep its result and errno.
#define DO(type, name, call) errno = 0; type name = call; int name##_e = errno; (void)name##_e

static void self(const char *folder, int named) {
    uint32_t size = sizeof raw;
    DO(int, rc, _NSGetExecutablePath(raw, &size));
    if (rc) { SAY("_NSGetExecutablePath=%d errno=%d", rc, rc_e); exit(90); }
    DO(char *, p, realpath(raw, real));
    if (!p) strcpy(real, raw);
    strcpy(dir, real);
    *strrchr(dir, '/') = 0;
    strcpy(home, folder ? folder : dir);
    if (named) strcpy(dir, home);
}
static void paths(const char *arg0) {
    char b[PATH_MAX * 4];
    uint32_t size = sizeof raw;
    DO(int, own, _NSGetExecutablePath(raw, &size));
    SAY("_NSGetExecutablePath=%d errno=%d %s", own, own_e, raw);
    DO(char *, r1, realpath(raw, b));
    SAY("realpath(own)=%s errno=%d", r1 ? r1 : "NULL", r1_e);
    SAY("argv0=%s", arg0);
    DO(char *, r2, realpath(arg0, b));
    SAY("realpath(argv0)=%s errno=%d", r2 ? r2 : "NULL", r2_e);
    b[0] = 0;
    DO(int, n, proc_pidpath(getpid(), b, PROC_PIDPATHINFO_MAXSIZE));
    SAY("proc_pidpath(self)=%d errno=%d %s", n, n_e, n > 0 ? b : "-");
    b[0] = 0;
    DO(int, small, proc_pidpath(getpid(), b, 1023));
    SAY("proc_pidpath(self, 1023 bytes)=%d errno=%d", small, small_e);
    b[0] = 0;
    DO(int, g, proc_regionfilename(getpid(), (uint64_t)(uintptr_t)paths, b, sizeof b));
    SAY("proc_regionfilename(main)=%d errno=%d %s", g, g_e, g > 0 ? b : "-");
    const struct mach_header *h = _dyld_get_image_header(0);
    Dl_info info;
    DO(int, d, dladdr((void *)paths, &info));
    SAY("image 0 name=%s", _dyld_get_image_name(0));
    SAY("image 0 is the program: header=%d kind=%d slide=%d", h == info.dli_fbase, h ? (int)h->filetype : -1,
        h && _dyld_get_image_vmaddr_slide(0) == (intptr_t)((uintptr_t)info.dli_fbase - 0x100000000ull));
    SAY("dladdr(main)=%d %s", d, d ? info.dli_fname : "-");
    int mib[3] = {CTL_KERN, KERN_PROCARGS2, getpid()};
    static char big[1 << 20];
    size_t len = sizeof big;
    DO(int, rc, sysctl(mib, 3, big, &len, 0, 0));
    SAY("KERN_PROCARGS2=%d errno=%d %s", rc, rc_e, rc ? "-" : big + sizeof(int));
    CFBundleRef bundle = CFBundleGetMainBundle();
    CFURLRef urls[2] = {bundle ? CFBundleCopyBundleURL(bundle) : 0, bundle ? CFBundleCopyExecutableURL(bundle) : 0};
    for (int i = 0; i < 2; i++) {
        Boolean ok = urls[i] && CFURLGetFileSystemRepresentation(urls[i], true, (UInt8 *)b, sizeof b);
        SAY("main bundle %s=%s", i ? "executable" : "folder", ok ? b : !bundle ? "no bundle" : !urls[i] ? "no URL" : "no path");
    }
    CFStringRef id = bundle ? CFBundleGetIdentifier(bundle) : 0;
    SAY("main bundle identifier=%s", !id ? "none" : CFStringGetCString(id, b, sizeof b, kCFStringEncodingUTF8) ? b : "no text");
}
static const char *resources(void) {
    static char p[PATH_MAX];
    if (absolute) return TOP "/plain/resources";
    size_t n = strlen(dir);
    int app = n > 15 && !strcmp(dir + n - 15, "/Contents/MacOS");
    snprintf(p, sizeof p, app ? "%s/../Resources" : "%s/resources", dir);
    return p;
}
static void show(const char *p) {
    char b[128] = "";
    DO(int, fd, open(p, O_RDONLY));
    SAY("open(%s)=%s errno=%d", p, fd < 0 ? "-1" : "ok", fd_e);
    if (fd < 0) return;
    DO(ssize_t, n, read(fd, b, sizeof b - 1));
    b[n > 0 ? n : 0] = 0;
    b[strcspn(b, "\n")] = 0;
    DO(int, c, close(fd));
    SAY("read=%zd errno=%d %s", n, n_e, b);
    SAY("close=%d errno=%d", c, c_e);
}
static void resource(void) {
    char p[PATH_MAX];
    snprintf(p, sizeof p, "%s/data.txt", resources());
    show(p);
    DO(int, no, access(TOP "/plain/no-such-file", F_OK));
    SAY("access(missing file)=%d errno=%d", no, no_e);
}
static int compare(const void *a, const void *b) { return strcmp(*(char **)a, *(char **)b); }
static void list(void) {
    DO(DIR *, d, opendir(dir));
    SAY("opendir(%s)=%s errno=%d", dir, d ? "ok" : "NULL", d_e);
    if (!d) return;
    char *names[256];
    int n = 0, end;
    for (;;) {
        errno = 0;
        struct dirent *e = readdir(d);
        end = errno;
        if (!e || n == 256) break;
        names[n++] = strdup(e->d_name);
    }
    DO(int, c, closedir(d));
    qsort(names, n, sizeof *names, compare);
    for (int i = 0; i < n; i++) SAY("entry %s", names[i]);
    SAY("readdir end errno=%d entries=%d closedir=%d", end, n, c);
}
static void library(const char *name) {
    dlerror();
    void *h = dlopen(name, RTLD_NOW);
    const char *e = h ? 0 : dlerror();
    SAY("dlopen(%s)=%s", name, h ? "ok" : "NULL");
    if (e) { char line[300]; snprintf(line, sizeof line, "%s", e); line[strcspn(line, "\n")] = 0; SAY("dlerror %s", line); return; }
    const char *(*f)(void) = (const char *(*)(void))dlsym(h, "sib_text");
    if (!f) { SAY("dlsym=NULL %s", dlerror()); return; }
    Dl_info info = {0};
    dladdr((void *)f, &info);
    char b[PATH_MAX] = "";
    DO(int, g, proc_regionfilename(getpid(), (uint64_t)(uintptr_t)f, b, sizeof b));
    SAY("library answers %s from %s", f ? f() : "-", info.dli_fname);
    SAY("proc_regionfilename(library)=%d errno=%d %s", g, g_e, g > 0 ? b : "-");
}
// A system call made at a place in the loader's own code, as the loader makes it there.
long at_loader(const uint32_t *place, long number, long a, long b, long c);
__asm__(".text\n.p2align 2\n.globl _at_loader\n_at_loader:\n mov x9, x0\n mov x16, x1\n mov x0, x2\n mov x1, x3\n mov x2, x4\n br x9\n");
// The place where the loader calls open: the instruction after `mov x16, #5`. It is a call, or the stop that Umbra put there.
static const uint32_t *loader_open(void) {
    struct task_dyld_info info;
    mach_msg_type_number_t count = TASK_DYLD_INFO_COUNT;
    if (task_info(mach_task_self(), TASK_DYLD_INFO, (task_info_t)&info, &count)) return 0;
    const struct dyld_all_image_infos *all = (void *)(uintptr_t)info.all_image_info_addr;
    unsigned long size = 0;
    const uint32_t *code = (void *)getsectiondata((const struct mach_header_64 *)all->dyldImageLoadAddress, "__TEXT", "__text", &size);
    for (size_t i = 1; code && i < size / 4; i++) if (code[i - 1] == 0xd28000b0 && code[i] >> 24 == 0xd4) return code + i;
    return 0;
}
// A system call made here, and the two instructions after it, which count up to 3. The library's own calls
// do not show a missed instruction: the one after them is a branch that an error does not take.
// call: the number and six arguments. out: x0, the error flag, the count.
void own_call(const uint64_t call[7], uint64_t out[3]);
__asm__(".text\n.p2align 2\n.globl _own_call\n_own_call:\n mov x9, x0\n mov x10, x1\n ldp x16, x0, [x9]\n ldp x1, x2, [x9, #16]\n"
    " ldp x3, x4, [x9, #32]\n ldr x5, [x9, #48]\n mov x11, #0\n svc #0x80\n add x11, x11, #1\n add x11, x11, #2\n cset x12, cs\n"
    " stp x0, x12, [x10]\n str x11, [x10, #16]\n ret\n");
static void next(const char *what, uint64_t number, uint64_t a, uint64_t b, uint64_t c, uint64_t d, uint64_t e, uint64_t f) {
    uint64_t call[7] = {number, a, b, c, d, e, f}, out[3] = {0};
    own_call(call, out);
    SAY("own call %s: %s %llu, next=%llu", what, out[1] ? "error" : "answer", out[0], out[2]);
}
static void next_path(const char *what, pid_t pid) { static char b[4096]; next(what, 336, 2, (uint64_t)pid, 11, 0, (uintptr_t)b, sizeof b); }
static int start(const char *program, char *const argv[], pid_t *pid) {
    int rc = posix_spawn(pid, program, 0, 0, argv, environ);
    SAY("posix_spawn(%s) returns %d", program, rc);
    return rc;
}
static int finish(pid_t pid) {
    int st = 0, e;
    pid_t got;
    do { errno = 0; got = waitpid(pid, &st, 0); e = errno; } while (got < 0 && e == EINTR);
    SAY("waitpid=%s errno=%d exit=%d signal=%d", got == pid ? "child" : "-1", e, WIFEXITED(st) ? WEXITSTATUS(st) : -1, WIFSIGNALED(st) ? WTERMSIG(st) : 0);
    return got == pid && WIFEXITED(st) ? WEXITSTATUS(st) : -1;
}
static void spawn(const char *name, char *second) {
    char p[PATH_MAX];
    snprintf(p, sizeof p, "%s/%s", dir, name);
    char *argv[] = {p, second, 0};
    pid_t pid;
    if (!start(p, argv, &pid)) finish(pid);
}
// Two programs at once: both must start and both must acknowledge before either is released.
static int second_first;
static int pair(const char *a, const char *b) {
    const char *programs[2] = {a, b};
    int up[2][2], go[2][2], text[2][2], ready = 0, bad = 0;
    pid_t pid[2] = {0};
    for (int i = 0; i < 2; i++) {
        if (pipe(up[i]) || pipe(go[i]) || pipe(text[i])) { SAY("precondition not met: pipe errno=%d", errno); exit(91); }
        char u[12], g[12], t[12];
        snprintf(u, 12, "%d", up[i][1]); snprintf(g, 12, "%d", go[i][0]); snprintf(t, 12, "%d", text[i][1]);
        char *argv[] = {(char *)programs[i], absolute ? "heldabs" : "held", u, g, t, 0};
        if (start(programs[i], argv, &pid[i])) pid[i] = 0;
        close(up[i][1]); close(go[i][0]); close(text[i][1]);
    }
    for (int i = 0; i < 2; i++) {
        if (!pid[i]) continue;
        char c = 0;
        ssize_t n; int e;
        do { errno = 0; n = read(up[i][0], &c, 1); e = errno; } while (n < 0 && e == EINTR);
        SAY("acknowledgement %d=%zd errno=%d", i, n, e);
        ready += n == 1 && c == 'u';
    }
    SAY("both running=%d", ready == 2);
    // "g" lets it answer; "x" ends it, because it holds a copy of this pipe's write end.
    // The second is released only after the first has ended and was waited for.
    for (int turn = 0; turn < 2; turn++) {
        int i = turn ^ second_first;
        if (!pid[i]) { bad = 1; continue; }
        DO(ssize_t, w, write(go[i][1], ready == 2 ? "g" : "x", 1));
        SAY("release %d=%zd errno=%d", i, w, w_e);
        close(go[i][1]);
        char b[4096];
        for (;;) {
            DO(ssize_t, n, read(text[i][0], b, sizeof b));
            if (n > 0) { fwrite(b, 1, n, stdout); fflush(stdout); }
            else if (n < 0 && n_e == EINTR) dprintf(2, "routed: note #466: read of program %d answered EINTR\n", i);
            else { SAY("text of %d ends: read=%zd errno=%d", i, n, n_e); break; }
        }
        if (finish(pid[i]) != 5) bad = 1;
    }
    return ready == 2 && !bad ? 0 : 96;
}
// The program's own folder, spelled so that the path of "app" in it has exactly this many bytes.
static char *spelled(size_t size) {
    static char p[PATH_MAX * 2];
    size_t n = strlen(strcpy(p, dir));
    if (size < n + 4 || size >= sizeof p) { SAY("precondition not met: a path of %zu bytes", size); exit(91); }
    for (; size - n >= 6; n += 2) strcpy(p + n, "/.");
    strcpy(p + n, size - n == 5 ? "//app" : "/app");
    return p;
}
// Change files beside the program inside the run.
static int put(const char *name, const char *from, const char *text) {
    static char b[1 << 20];
    char p[PATH_MAX], q[PATH_MAX];
    snprintf(p, sizeof p, "%s/%s", home, name);
    ssize_t n = 0;
    if (from) {
        snprintf(q, sizeof q, "%s/%s", home, from);
        DO(int, in, open(q, O_RDONLY));
        SAY("copy from %s: open=%s errno=%d", from, in < 0 ? "-1" : "ok", in_e);
        for (;;) {
            DO(ssize_t, k, in < 0 ? -1 : read(in, b + n, sizeof b - n));
            if (k <= 0) { SAY("copy from %s: last read=%zd errno=%d total=%zd", from, k, k_e, n); break; }
            n += k;
        }
        if (in >= 0) close(in);
    } else { n = strlen(text); memcpy(b, text, n); }
    DO(int, fd, open(p, O_WRONLY | O_CREAT | O_TRUNC, 0755));
    SAY("run writes %s: open=%s errno=%d", name, fd < 0 ? "-1" : "ok", fd_e);
    if (fd < 0) return 0;
    ssize_t done = 0;
    while (done < n) {
        DO(ssize_t, w, write(fd, b + done, n - done));
        if (w <= 0) { SAY("run writes %s: write=%zd errno=%d", name, w, w_e); break; }
        done += w;
    }
    DO(int, c, close(fd));
    SAY("run writes %s: written=%zd of %zd close=%d errno=%d", name, done, n, c, c_e);
    // The run must see the new bytes before the case goes on.
    static char seen[1 << 20];
    DO(int, back, open(p, O_RDONLY));
    DO(ssize_t, got, back < 0 ? -1 : read(back, seen, sizeof seen));
    if (back >= 0) close(back);
    int same = got == n && !memcmp(b, seen, n);
    SAY("run reads %s back: open=%s read=%zd same=%d", name, back < 0 ? "-1" : "ok", got, same);
    return n > 0 && done == n && !c && same;
}
static void must(int ok) { if (!ok) { SAY("precondition not met: the run's change failed"); exit(95); } }
// Each buffer is filled first. "kept" is the number of bytes that a question left as they were.
static char b_[8192];
static void fill(void) { memset(b_, 0x5a, sizeof b_); }
static size_t kept(void) { size_t n = 0; for (size_t i = 0; i < sizeof b_; i++) n += b_[i] == 0x5a; return n; }
// Every question about the running file, and about a file that is not it.
static void questions(void) {
    extern int __proc_info(int, int, unsigned, uint64_t, uint64_t, int);
    char *b = b_;
    void *lib = dlopen("@executable_path/libkeep.dylib", RTLD_NOW), *f = lib ? dlsym(lib, "sib_text") : 0, *heap = malloc(1 << 20);
    struct { const char *n; uint64_t a; } r[] = {{"program", (uintptr_t)questions}, {"library", (uintptr_t)f}, {"memory", (uintptr_t)heap}};
    int sizes[] = {4096, 1023, 0, 4097};
    for (int i = 0; i < 4; i++) {
        fill(); DO(int, k, __proc_info(2, getpid(), 11, 0, (uintptr_t)b, sizes[i])); size_t left = kept();
        SAY("question path size=%d: %d errno=%d %s", sizes[i], k, k_e, k ? "-" : b); SAY("question path size=%d kept=%zu", sizes[i], left);
    }
    fill(); DO(int, pub, proc_pidpath(getpid(), b, PROC_PIDPATHINFO_MAXSIZE)); size_t left = kept();
    SAY("question public path: %d errno=%d %s", pub, pub_e, pub > 0 ? b : "-"); SAY("question public path kept=%zu", left);
    for (int i = 0; i < 3; i++) {
        fill(); b[16] = 0; DO(int, k, __proc_info(2, getpid(), 31, r[i].a, (uintptr_t)b, 1040)); SAY("question region-name %s: %d errno=%d %s", r[i].n, k, k_e, k > 0 && b[16] ? b + 16 : "-");
        DO(int, s1, __proc_info(2, getpid(), 31, r[i].a, (uintptr_t)b, 100)); SAY("question region-name %s short: %d errno=%d", r[i].n, s1, s1_e);
        struct proc_regionwithpathinfo i8; memset(&i8, 0, sizeof i8);
        DO(int, j, __proc_info(2, getpid(), 8, r[i].a, (uintptr_t)&i8, sizeof i8)); SAY("question region-file %s: %d errno=%d %s", r[i].n, j, j_e, j > 0 && i8.prp_vip.vip_path[0] ? i8.prp_vip.vip_path : "-");
    }
    DO(int, bad, __proc_info(2, getpid(), 11, 0, 8, 4096)); SAY("question path bad address: %d errno=%d", bad, bad_e);
}
static int away(const char *how) {
    char p[PATH_MAX];
    snprintf(p, sizeof p, "%s.new", real);
    if (!strcmp(how, "rename")) { DO(int, rc, rename(real, p)); SAY("rename(own file)=%d errno=%d", rc, rc_e); return rc; }
    if (!strcmp(how, "renameat")) { DO(int, rc, renameat(AT_FDCWD, real, AT_FDCWD, p)); SAY("renameat(own file)=%d errno=%d", rc, rc_e); return rc; }
    if (!strcmp(how, "unlink")) { DO(int, rc, unlink(real)); SAY("unlink(own file)=%d errno=%d", rc, rc_e); return rc; }
    snprintf(p, sizeof p, "%s%s", !strcmp(how, "data") ? "/System/Volumes/Data" : "", real);  // "data": by its name there
    DO(int, rc, unlinkat(AT_FDCWD, p, 0)); SAY("unlinkat(own file)=%d errno=%d", rc, rc_e); return rc;
}
#ifdef EARLY
// The same questions before main: this runs with the library initializers. The library whose own
// initializer asks is umbra-own-path-lib.c with EARLY.
// With "stay" it first waits for a line, and says so. Without one it never finishes.
__attribute__((constructor)) static void before(int argc, char **argv) {
    to = stdout;
    if (argc > 1 && !strcmp(argv[1], "stay")) {
        char c = 0;
        printf("up pid=%d in an initializer\n", getpid()); fflush(stdout);
        while (read(0, &c, 1) == 1 && c != '\n') {}
        printf("routed: initializer goes on\n"); fflush(stdout);
    }
    who = "initializer";
    self(0, 0);
    paths(argc ? argv[0] : "-");
    resource();
    who = "app";
}
#endif
int main(int argc, char **argv) {
    to = stdout;
    const char *c = argc > 1 ? argv[1] : "paths";
    self(argc >= 3 && argv[2][0] == '/' ? argv[2] : 0, argc == 4 && !strcmp(argv[3], "named"));
    char p[PATH_MAX];
#ifdef LINKED
    extern const char *sib_text(void);
    Dl_info info = {0};
    dladdr((void *)sib_text, &info);
    SAY("linked library answers %s from %s", sib_text(), info.dli_fname);
    SAY("done");
    return 0;
#endif
#ifdef EARLY
    SAY("main runs");
    DO(int, me, proc_pidpath(getpid(), p, sizeof p));
    SAY("proc_pidpath(self)=%d errno=%d %s", me, me_e, me > 0 ? p : "-");
    resource();
    return 0;
#endif
#ifdef SIBLING
    who = SIBLING;
    SAY("ran with %s", c);
    paths(argv[0]);
    char parent[PROC_PIDPATHINFO_MAXSIZE] = "";
    DO(int, n, proc_pidpath(getppid(), parent, sizeof parent));
    SAY("parent (#312) proc_pidpath=%d errno=%d %s", n, n_e, n > 0 ? parent : "-");
    resource();
    if (!strcmp(c, "deeper")) spawn("sib", "last");
    return 7;
#endif
    int rc = 0;
    if (!strcmp(c, "paths")) paths(argv[0]);
    else if (!strcmp(c, "spawn")) spawn("sib", "plain");
    else if (!strcmp(c, "hardened")) spawn("hard", "deeper");
    else if (!strcmp(c, "resource")) resource();
    else if (!strcmp(c, "many") || !strcmp(c, "wait")) {  // children end one by one; then a look from outside
        int ended = 0;
        for (int i = 0; !strcmp(c, "many") && i < 30; i++) {
            char *next[] = {raw, "none", 0};
            pid_t pid; int st = -1;
            if (!posix_spawn(&pid, raw, 0, 0, next, environ) && waitpid(pid, &st, 0) == pid && WIFEXITED(st) && !WEXITSTATUS(st)) ended++;
        }
        printf("up pid=%d ended=%d\n", getpid(), ended); fflush(stdout);
        char line[64];
        if (!fgets(line, sizeof line, stdin)) return 9;
        questions();
    } else if (!strcmp(c, "leafwait")) {  // enters a folder; that folder is moved outside and another put in its place; then a plain library name
        snprintf(p, sizeof p, "%s/old/leaf", home);
        DO(int, k, chdir(p));
        printf("up pid=%d chdir=%d errno=%d\n", getpid(), k, k_e); fflush(stdout);
        char line[64];
        if (k || !fgets(line, sizeof line, stdin)) return 9;
        library("libsib.dylib");
    } else if (!strncmp(c, "volume-", 7)) {  // one library under its two names: volume-<gone|same|other|changed>-<plain|full|launch>-<name changed>-<name asked>
        // "same" and "other": removed, and made again under that name or under the other one.
        // The names are the usual one and the one on the data volume. "sub" has the library, and so has the folder above.
        // "launch" removes or changes the program's own file and starts it again.
        const char *file = strstr(c, "-launch-") ? "app" : "sub/libsib.dylib", *from = strstr(c, "-launch-") ? "sib" : "libalt.dylib";
        const char *volume = "/System/Volumes/Data", *asked = !strcmp(strrchr(c, '-'), "-data") ? volume : "";
        const char *changed = strstr(c, "-data-") ? volume : "";
        struct stat one, two;
        snprintf(p, sizeof p, "%s%s/%s", volume, dir, file);
        DO(int, s, stat(p, &one) || stat(p + strlen(volume), &two));
        must(!s && one.st_dev == two.st_dev && one.st_ino == two.st_ino);
        snprintf(home, sizeof home, "%s%s", changed, dir);
        snprintf(p, sizeof p, "%s/%s", home, file);
        if (!strstr(c, "-changed-")) { DO(int, u, unlinkat(AT_FDCWD, p, 0)); SAY("unlinkat=%d errno=%d", u, u_e); must(!u); }
        if (strstr(c, "-other-")) { changed = *changed ? "" : volume; snprintf(home, sizeof home, "%s%s", changed, dir); }
        if (!strstr(c, "-gone-")) must(put(file, from, 0));
        // Ordinary file calls show what the run sees under each name.
        for (int i = 0; i < 2; i++) {
            static char got[1 << 20], alt[1 << 20];
            snprintf(p, sizeof p, "%s%s/%s", i ? asked : changed, dir, file);
            DO(int, f, open(p, O_RDONLY));
            ssize_t n = f < 0 ? -1 : read(f, got, sizeof got);
            if (f >= 0) close(f);
            snprintf(p, sizeof p, "%s/%s", home, from);
            DO(int, g, open(p, O_RDONLY));
            ssize_t m = g < 0 ? -2 : read(g, alt, sizeof alt);
            if (g >= 0) close(g);
            SAY("the name %s: open=%s errno=%d new bytes=%d", i ? "asked" : "changed", f < 0 ? "-1" : "ok", f < 0 ? f_e : 0, n > 0 && n == m && !memcmp(got, alt, (size_t)n));
        }
        if (strstr(c, "-launch-")) {
            snprintf(p, sizeof p, "%s%s/app", asked, dir);
            pid_t child = 0;
            char *av[] = {p, "none", 0};
            int s = posix_spawn(&child, p, 0, 0, av, environ), st = 0;
            if (!s) waitpid(child, &st, 0);
            SAY("posix_spawn(app)=%d status=%d", s, st);
            return 0;
        }
        snprintf(p, sizeof p, "%s%s/sub", asked, dir);
        if (strstr(c, "-plain-")) { DO(int, k, chdir(p)); SAY("chdir=%d errno=%d", k, k_e); must(!k); strcpy(p, "libsib.dylib"); }
        else strcat(p, "/libsib.dylib");
        library(p);
    } else if (!strncmp(c, "foldergone-", 11)) {  // enters an empty folder, its own or the host's, and removes it; then a plain library name
        snprintf(p, sizeof p, "%s/%s", home, c + 11);
        if (!strcmp(c + 11, "made")) { DO(int, m, mkdir(p, 0755)); SAY("mkdir=%d errno=%d", m, m_e); must(!m); }
        DO(int, k, chdir(p)); SAY("chdir=%d errno=%d", k, k_e); must(!k);
        DO(int, u, unlinkat(AT_FDCWD, p, AT_REMOVEDIR)); SAY("unlinkat(folder)=%d errno=%d", u, u_e); must(!u);
        char b[PATH_MAX];
        DO(char *, g, getcwd(b, sizeof b)); SAY("getcwd=%s errno=%d", g ? "ok" : "NULL", g_e);
        library("libsib.dylib");
    } else if (!strcmp(c, "none")) return 0;
    else if (!strcmp(c, "list")) list();
    else if (!strcmp(c, "library")) {
        int app = strstr(dir, "/Contents/MacOS") != 0;
        library(app ? "@executable_path/../Frameworks/libsib.dylib" : "@executable_path/libsib.dylib");
        library(app ? "@loader_path/../Frameworks/libloader.dylib" : "@loader_path/libloader.dylib");
        library("@rpath/librpath.dylib");
        if (app) library("@rpath/Demo.framework/Demo");
        library("@executable_path/libmissing.dylib");
    } else if (!strcmp(c, "self")) {
        int hop = argc > 2 ? atoi(argv[2]) : 0;
        who = hop == 0 ? "hop0" : hop == 1 ? "hop1" : "hop2";
        paths(argv[0]);
        resource();
        if (hop == 0) {  // an exec that fails leaves the program and its answers as they are
            char *none[] = {"none", 0};
            snprintf(p, sizeof p, "%s/no-such-program", dir);
            DO(int, x, execv(p, none));
            SAY("execv(no-such-program)=%d errno=%d", x, x_e);
            DO(int, k, proc_pidpath(getpid(), p, sizeof p));
            SAY("proc_pidpath after failed exec=%d errno=%d %s", k, k_e, p);
        }
        if (hop == 2) { SAY("done"); return 0; }
        strcpy(p, raw);
        if (hop == 1 && proc_pidpath(getpid(), p, sizeof p) <= 0) return 92;
        char *next[] = {p, "self", hop ? "2" : "1", 0};
        SAY("execv(%s)", p);
        execv(p, next);
        SAY("execv failed errno=%d", errno);
        return 93;
    } else if (!strcmp(c, "two")) rc = pair(raw, raw);
    else if (!strcmp(c, "twoabs")) { absolute = 1; rc = pair(raw, raw); }
    else if (!strcmp(c, "same")) { snprintf(p, sizeof p, "%s/../other/app", dir); rc = pair(raw, p); }
    else if (!strcmp(c, "installs")) rc = pair(TOP "/plain/app", TOP "/other/app");
    else if (!strcmp(c, "installs-second")) { second_first = 1; rc = pair(TOP "/plain/app", TOP "/other/app"); }  // named outright: also starts on the base
    else if (!strcmp(c, "held") || !strcmp(c, "heldabs")) {
        absolute = !strcmp(c, "heldabs");
        who = "held";
        DO(ssize_t, u, write(atoi(argv[2]), "u", 1));
        if (u != 1) { dprintf(2, "routed: held: acknowledgement write=%zd errno=%d\n", u, u_e); return 94; }
        char g = 0;
        for (;;) {
            DO(ssize_t, n, read(atoi(argv[3]), &g, 1));
            if (n < 0 && n_e == EINTR) continue;
            if (n != 1 || g != 'g') { dprintf(2, "routed: held: release read=%zd errno=%d byte=%d\n", n, n_e, g); return 94; }
            break;
        }
        to = fdopen(atoi(argv[4]), "w");
        paths(argv[0]);
        resource();
        fclose(to);
        return 5;
    } else if (!strcmp(c, "fork")) {  // the child answers for itself after the parent's pipe says go
        int up[2];
        if (pipe(up)) return 91;
        pid_t pid = fork();
        if (!pid) {
            char g = 0;
            who = "forked";
            close(up[1]);
            DO(ssize_t, got, read(up[0], &g, 1));
            if (got != 1 || g != 'g') { SAY("precondition not met: release read=%zd errno=%d", got, got_e); _exit(91); }
            DO(int, k, proc_pidpath(getpid(), p, sizeof p));
            SAY("proc_pidpath(self)=%d errno=%d %s", k, k_e, k > 0 ? p : "-");
            resource();
            _exit(8);
        }
        DO(int, k, proc_pidpath(pid, p, sizeof p));
        SAY("proc_pidpath(live child)=%d errno=%d %s", k, k_e, k > 0 ? p : "-");
        close(up[0]);
        if (write(up[1], "g", 1) != 1) SAY("write failed");
        close(up[1]);
        finish(pid);
        DO(int, z, proc_pidpath(pid, p, sizeof p));
        SAY("proc_pidpath(ended child)=%d errno=%d", z, z_e);
    } else if (!strcmp(c, "argument")) {  // the caller's own first argument is not Umbra's to change
        char *names[] = {"chosen-name", "/no/such/folder/app"};
        for (int i = 0; i < 2; i++) {
            char *next[] = {names[i], "paths", 0};
            pid_t pid;
            snprintf(p, sizeof p, "%s/app", dir);
            if (!start(p, next, &pid)) finish(pid);
        }
    } else if (!strcmp(c, "relative")) {  // a relative launch from another folder
        DO(int, k, chdir(dir));
        SAY("chdir=%d errno=%d", k, k_e);
        char *next[] = {"./sib", "plain", 0};
        pid_t pid;
        if (!start("./sib", next, &pid)) finish(pid);
    } else if (!strcmp(c, "script")) spawn("tool", "word");
    else if (!strcmp(c, "shell")) spawn("tool.sh", "word");
    else if (!strcmp(c, "runfiles")) {  // the run's own version of files beside the program, and a ../ resource
        must(put("resources/data.txt", 0, "text of the run\n"));
        put("added.txt", 0, "added by the run\n");
        resource();
        snprintf(p, sizeof p, "%s/../share/data.txt", dir);
        show(p);
        list();
    } else if (!strncmp(c, "lib-", 4) && (strstr(c, "-system") || strstr(c, "-alias") || strstr(c, "-folder") || strstr(c, "-device") || !strcmp(c, "lib-added-pipe"))) {  // a link to a library of the system, to one of the workspace, to its folder, or to a device; or to a pipe
        if (!strcmp(c, "lib-added-pipe")) {  // a name of the run that leads to a pipe of the host
            snprintf(p, sizeof p, "%s/libadded.dylib", home);
            DO(int, l, symlink(TOP "/link/libpipe.dylib", p)); SAY("symlink(libadded.dylib)=%d errno=%d", l, l_e); must(!l);
            library(p);
            SAY("done");
            return 0;
        }
        strcpy(home, TOP "/link");
        const char *name = strstr(c, "-alias") ? "libalias.dylib" : strstr(c, "-folder") ? "folder" : strstr(c, "-device") ? "libdevice.dylib" : "libsystem.dylib";
        snprintf(p, sizeof p, "%s/%s", home, name);
        if (!strncmp(c, "lib-gone", 8) || !strncmp(c, "lib-changed", 11)) { DO(int, u, unlinkat(AT_FDCWD, p, 0)); SAY("unlinkat(link)=%d errno=%d", u, u_e); must(!u); }
        if (!strncmp(c, "lib-changed", 11)) must(put(name, "../ws/pkg/libalt.dylib", 0));
        if (!strncmp(c, "lib-through", 11)) must(put(name, "../ws/pkg/libalt.dylib", 0));  // the write goes to the link's target
        if (!strcmp(name, "folder")) strcat(p, "/libsib.dylib");
        library(p);
    } else if (!strncmp(c, "lib-", 4) && strcmp(c, "lib-search")) {  // a library the run changed, added or removed: lib-<change>-<form>
        const char *form = strrchr(c, '-') + 1;
        const char *file = !strcmp(form, "loader") ? "libloader.dylib" : !strcmp(form, "rpath") ? "librpath.dylib" : !strcmp(form, "below") || !strcmp(form, "leafbelow") ? "sub/libsib.dylib" : !strcmp(form, "leaf") ? "resources/libsib.dylib" : "libsib.dylib";
        if (!strncmp(c, "lib-new", 7)) { file = "libnew.dylib"; must(put(file, "libalt.dylib", 0)); }
        else if (!strncmp(c, "lib-gone", 8)) { snprintf(p, sizeof p, "%s/%s", home, file); DO(int, u, unlinkat(AT_FDCWD, p, 0)); SAY("unlinkat(%s)=%d errno=%d", file, u, u_e); must(!u); }
        else if (!strncmp(c, "lib-changed", 11) || !strncmp(c, "lib-added", 9)) must(put(file, "libalt.dylib", 0));
        else if (!strncmp(c, "lib-replaced", 12)) {  // a folder of the run has the library's name
            snprintf(p, sizeof p, "%s/%s", home, file);
            DO(int, u, unlinkat(AT_FDCWD, p, 0)); SAY("unlinkat(%s)=%d errno=%d", file, u, u_e); must(!u);
            DO(int, m, mkdir(p, 0755)); SAY("mkdir(%s)=%d errno=%d", file, m, m_e); must(!m);
        }
        // "dots" and "data" are names that begin with a system folder and lead to the same file.
        const char *before = !strcmp(form, "dots") ? "/usr/lib/../.." : !strcmp(form, "data") ? "/System/Volumes/Data" : "";
        snprintf(p, sizeof p, "%s%s/%s", before, !strcmp(form, "loader") ? "@loader_path" : !strcmp(form, "rpath") ? "@rpath" : !strcmp(form, "full") || *before ? dir : "@executable_path", file);
        if (!strcmp(form, "cwd") || !strcmp(form, "cwddata")) {  // "cwddata": the folder by its name on the data volume
            snprintf(p, sizeof p, "%s%s", form[3] ? "/System/Volumes/Data" : "", dir);
            DO(int, k, chdir(p)); SAY("chdir=%d errno=%d", k, k_e); strcpy(p, file);
        }
        if (!strncmp(form, "leaf", 4)) {  // a name without a folder; "sub" has such a file, "resources" and a new folder do not
            snprintf(p, sizeof p, "%s/%s", dir, !strcmp(form, "leafbelow") ? "sub" : !strcmp(form, "leafmade") ? "made" : "resources");
            if (!strcmp(form, "leafmade")) { DO(int, m, mkdir(p, 0755)); SAY("mkdir(made)=%d errno=%d", m, m_e); must(!m); }
            DO(int, k, chdir(p)); SAY("chdir=%d errno=%d", k, k_e); strcpy(p, "libsib.dylib");
        }
        if (!strcmp(form, "below")) {  // the folder above has another library with this name
            snprintf(p, sizeof p, "%s/sub", dir);
            DO(int, k, chdir(p)); SAY("chdir=%d errno=%d", k, k_e); strcpy(p, "./libsib.dylib");
        }
        library(p);
    } else if (!strncmp(c, "loader-", 7)) {  // the loader opens a library by its name in a folder that it opened before
        // It is made to do so at its own call. The working folder has an unchanged library with the same name.
        const uint32_t *place = loader_open();
        if (!place) { SAY("precondition not met: the loader has no call of open"); return 95; }
        must(put("libsib.dylib", "libalt.dylib", 0));
        snprintf(p, sizeof p, "%s/sub", home);
        DO(int, k, chdir(p)); SAY("chdir=%d errno=%d", k, k_e);
        long below = at_loader(place, 5, (long)p, O_RDONLY, 0), above = at_loader(place, 5, (long)home, O_RDONLY, 0);
        SAY("folders open=%d", below > 2 && above > 2);
        if (below <= 2 || above <= 2) return 95;
        if (!strcmp(c, "loader-nofolder")) { close(99); above = 99; }
        if (!strcmp(c, "loader-cwd")) below = AT_FDCWD;
        long same = at_loader(place, 463, below, (long)"./libsib.dylib", O_RDONLY);
        SAY("unchanged library opens=%d", same > 2);
        long other = at_loader(place, 463, above, (long)"libsib.dylib", O_RDONLY);
        SAY("the other library opens=%d", other > 2);
    } else if (!strncmp(c, "start-", 6)) {  // a library the run changed, needed before main: start-<change>-<form>
        const char *form = strrchr(c, '-') + 1;
        char lib[64], prog[64];
        snprintf(prog, sizeof prog, "linked%s", !strcmp(form, "exec") ? "" : form);
        snprintf(lib, sizeof lib, "lib%s.dylib", !strcmp(form, "exec") ? "sib" : !strcmp(form, "full") ? "abs" : form);
        if (!strncmp(c, "start-changed", 13)) must(put(lib, "libalt.dylib", 0));
        spawn(prog, "x");
    } else if (!strcmp(c, "early")) spawn("early", "x");
    else if (!strcmp(c, "early-stay")) spawn("early", "stay");
    else if (!strcmp(c, "early-changed")) {  // a resource the run changed, read by an initializer and by main
        must(put("resources/data.txt", 0, "text of the run\n"));
        spawn("early", "x");
    } else if (!strcmp(c, "runsib")) { must(put("sib", "hard", 0)); spawn("sib", "plain"); }   // a sibling the run changed
    else if (!strcmp(c, "runnew")) { must(put("newsib", "sib", 0)); spawn("newsib", "plain"); }  // a sibling only the run has
    else if (!strcmp(c, "uncollected")) {  // a child that ended, before and after the parent collects it
        // The child ends when its pipe does, and that is after the kernel was asked to report the end.
        int go[2];
        if (pipe(go) || fcntl(go[1], F_SETFD, FD_CLOEXEC)) { SAY("precondition not met: pipe errno=%d", errno); return 91; }
        char g[12];
        snprintf(g, sizeof g, "%d", go[0]);
        char *next[] = {raw, "await", g, 0};
        pid_t pid;
        if (!start(raw, next, &pid)) {
            close(go[0]);
            struct kevent ask, end = {0};
            EV_SET(&ask, pid, EVFILT_PROC, EV_ADD, NOTE_EXIT, 0, 0);
            int queue = kqueue();
            DO(int, added, kevent(queue, &ask, 1, 0, 0, 0));
            SAY("end asked for=%d errno=%d", added, added_e);
            close(go[1]);
            // The kernel reports the end here without collecting the child.
            DO(int, w, added ? -1 : kevent(queue, 0, 0, &end, 1, 0));
            SAY("end reported=%d errno=%d", w == 1 && end.fflags & NOTE_EXIT, w_e);
            if (w != 1) return 91;
            close(queue);
            DO(int, k, proc_pidpath(pid, p, sizeof p));
            SAY("proc_pidpath(uncollected child)=%d errno=%d", k, k_e);
            finish(pid);
            DO(int, z, proc_pidpath(pid, p, sizeof p));
            SAY("proc_pidpath(collected child)=%d errno=%d", z, z_e);
        }
    }
    else if (!strcmp(c, "await")) {  // ends when the other end of this pipe is closed
        char g;
        ssize_t n;
        do { errno = 0; n = read(atoi(argv[2]), &g, 1); } while (n < 0 && errno == EINTR);
        return n == 0 ? 5 : 94;
    } else if (!strcmp(c, "ask-exec")) {  // a child starts another program, and its parent asks about it at once
        int began[2], go[2];
        if (pipe(began) || pipe(go) || fcntl(began[1], F_SETFD, FD_CLOEXEC)) { SAY("precondition not met: pipe errno=%d", errno); return 91; }
        pid_t pid = fork();
        if (!pid) {
            char g[12];
            close(began[0]); close(go[1]);
            snprintf(g, sizeof g, "%d", go[0]);
            char *next[] = {TOP "/other/app", "await", g, 0};
            execv(next[0], next);
            _exit(90);
        }
        close(began[1]); close(go[0]);
        char g;
        ssize_t n; int e;
        do { errno = 0; n = read(began[0], &g, 1); e = errno; } while (n < 0 && e == EINTR);
        SAY("the other program begins: read=%zd errno=%d", n, e);
        DO(int, k, proc_pidpath(pid, p, sizeof p));
        SAY("proc_pidpath(other program)=%d errno=%d %s", k, k_e, k > 0 ? p : "-");
        close(go[1]);
        finish(pid);
    } else if (!strcmp(c, "where")) {
        SAY("own path of %zu bytes %s", strlen(raw), raw);
        DO(int, k, proc_pidpath(getpid(), p, sizeof p));
        SAY("proc_pidpath(self)=%d errno=%d %s", k, k_e, k > 0 ? p : "-");
    } else if (!strcmp(c, "spelled")) {  // the longest paths that a program can be started by
        size_t sizes[] = {1008, 1009, 1022, 1023};
        for (int i = 0; i < 4; i++) {
            char *name = spelled(sizes[i]), *next[] = {name, "where", 0};
            pid_t pid;
            if (!start(name, next, &pid)) finish(pid);
        }
    } else if (!strcmp(c, "search")) {  // names that are no library, then a good one
        library(TOP "/plain/resources");
        library(TOP "/plain/resources/data.txt/libsib.dylib");
        library(TOP "/plain/looped.dylib");
        library(TOP "/plain/libsib.dylib");
    } else if (!strcmp(c, "lib-search")) {  // the same in a folder in which the run changed a file
        must(put("resources/data.txt", 0, "text of the run\n"));
        snprintf(p, sizeof p, "%s/resources", home); library(p);
        snprintf(p, sizeof p, "%s/libsib.dylib", home); library(p);
    }
    else if (!strcmp(c, "long")) {  // arguments close to the limit of 1 MiB
        int sizes[] = {1040000, 1048576};
        for (int i = 0; i < 2; i++) {
            char *text = malloc(sizes[i] + 1);
            memset(text, 'a', sizes[i]);
            text[sizes[i]] = 0;
            char *next[] = {raw, "none", text, 0};
            pid_t pid;
            SAY("argument of %d bytes", sizes[i]);
            if (!start(raw, next, &pid)) finish(pid);
            free(text);
        }
    }
    else if (!strcmp(c, "absent")) spawn("no-such-program", "plain");
    else if (!strcmp(c, "questions")) questions();
    else if (!strcmp(c, "next-wait")) {  // its own call about its own path, after something outside the run changed the file
        printf("up pid=%d\n", getpid()); fflush(stdout);
        char line[64];
        if (!fgets(line, sizeof line, stdin)) return 9;
        next_path("path", getpid());
    } else if (!strcmp(c, "next-gone")) {  // the same after the run removed the file
        snprintf(real, sizeof real, "%s/app", home);
        must(!away("unlinkat"));
        next_path("path", getpid());
    } else if (!strcmp(c, "next-entry")) {  // calls that the kernel refuses, or Umbra in its place
        char *none[] = {"none", 0};
        snprintf(p, sizeof p, "%s/no-such-program", dir);
        next("execve", 59, (uintptr_t)p, (uintptr_t)none, (uintptr_t)environ, 0, 0, 0);
        next("path of process 0", 336, 2, 0, 11, 0, (uintptr_t)p, sizeof p);
        next_path("path", getpid());
    } else if (!strcmp(c, "next-ended")) {  // about a child that ends when the input does, and again after its end
        char *then[] = {raw, "await", "0", 0};
        pid_t pid;
        if (start(raw, then, &pid)) return 91;
        next_path("child", pid);
        finish(pid);
        next_path("child", pid);
    }
    else if (!strcmp(c, "replaced") || !strcmp(c, "replaced-data") || !strcmp(c, "replaced-other")) {  // the run gives the program's own name to another file; "data": under its name on the data volume; "other": removed by the usual name and made by that one
        snprintf(real, sizeof real, "%s/app", home);
        if (c[8]) { char folder[PATH_MAX]; snprintf(folder, sizeof folder, "/System/Volumes/Data%s", home); snprintf(home, sizeof home, "%s", folder); }
        if (!strcmp(c, "replaced-data")) snprintf(real, sizeof real, "%s/app", home);
        DO(int, u, unlinkat(AT_FDCWD, real, 0)); SAY("unlinkat(own file)=%d errno=%d", u, u_e);
        must(!u && put("app", "sib", 0));
        questions();
    }
    else if (!strncmp(c, "away-", 5)) {  // the running program's own file goes away in the run
        snprintf(real, sizeof real, "%s/app", home);
        int gone = away(c + 5);
        DO(int, k, proc_pidpath(getpid(), p, sizeof p));
        SAY("proc_pidpath(self)=%d errno=%d %s", k, k_e, k > 0 ? p : "-");
        DO(int, a, access(real, F_OK));
        SAY("access(old name)=%d errno=%d", a, a_e);
        (void)gone;
        questions();
    } else return 64;
    SAY("done");
    return rc;
}
