// Run each case on a fresh native copy and under the routed supervisor.
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

#define CHECK(x) do { if (!(x)) { printf("routed: failed line=%d errno=%d\n", __LINE__, errno); return 1; } } while (0)

static int work(const char *path, int depth, int control) {
    char buf[256], name[1024];
    int calls = 0, bytes = 0;
    for (int i = 0; i < (depth ? 1 : 32); i++) {
        snprintf(name, sizeof name, "%s/%d", path, i % 16);
        int fd = open(name, O_RDONLY);
        struct stat st;
        CHECK(fd >= 0 && !fstat(fd, &st));
        int got = 0;
        while (!depth || got < 25) {
            if (control && got) CHECK(lseek(fd, 0, SEEK_CUR) == got);
            ssize_t n = read(fd, buf, depth ? 1 : sizeof buf);
            calls++;
            CHECK(n >= 0);
            if (!n) break;
            for (int j = 0; j < n; j++) CHECK(buf[j] == 'a' + (got+j)%26);
            got += n;
        }
        CHECK(got == (depth ? 25 : st.st_size) && !close(fd));
        bytes += got;
    }
    printf("routed: calls=%d bytes=%d\n", calls, bytes);
    return 0;
}

int main(int argc, char **argv) {
    CHECK(argc >= 2);
    const char *test = argv[1];
    if (argc == 3) return work(argv[2], !strncmp(test, "depth", 5), strstr(test, "control") != NULL);
    char b[3];
    int fd = open("data", O_RDONLY);
    CHECK(fd >= 0);
    if (!strcmp(test, "positions")) {
        CHECK(read(fd,b,0)==0 && lseek(fd,2,SEEK_SET)==2);
        CHECK(pread(fd,b,3,6)==3 && !memcmp(b,"ghi",3));
        int other = dup(fd);
        CHECK(other>=0 && read(other,b,3)==3 && !memcmp(b,"cde",3));
        CHECK(read(fd,b,3)==3 && !memcmp(b,"fgh",3) && !close(other));
        CHECK(read(fd,NULL,1)==-1 && errno==EFAULT && lseek(fd,0,SEEK_CUR)==8);
        CHECK(read(-1,b,1)==-1 && errno==EBADF);
        other=open("data",O_WRONLY);
        CHECK(other>=0 && read(other,b,1)==-1 && errno==EBADF && !close(other));
    } else {
        int other = -1;
        if (!strcmp(test,"replace")) {
            other=open("data",O_RDONLY);
            CHECK(other>=0 && lseek(other,6,SEEK_SET)==6);
        }
        CHECK(read(fd,b,3)==3 && !memcmp(b,"abc",3));
        CHECK(read(fd,b,3)==3 && !memcmp(b,"def",3));
        if (!strcmp(test,"writer")) {
            pid_t child=fork();
            CHECK(child>=0);
            if (!child) {
                int w=open("data",O_WRONLY);
                _exit(!(w>=0 && lseek(w,6,SEEK_SET)==6 && write(w,"XYZ",3)==3 && !close(w)));
            }
            int status;
            CHECK(waitpid(child,&status,0)==child && WIFEXITED(status) && WEXITSTATUS(status)==0);
        } else if (other>=0) CHECK(dup2(other,fd)==fd);
        else if (!strcmp(test,"shared")) {
            pid_t child=fork();
            CHECK(child>=0);
            if (!child) _exit(!(read(fd,b,3)==3 && !memcmp(b,"ghi",3)));
            int status;
            CHECK(waitpid(child,&status,0)==child && status==0);
        }
        if (strcmp(test,"shared")) CHECK(read(fd,b,3)==3 && !memcmp(b,!strcmp(test,"writer")?"XYZ":"ghi",3));
        if (!strcmp(test,"pieces")) {
            CHECK(read(fd,b,3)==1 && b[0]=='j' && read(fd,b,3)==0);
            CHECK(lseek(fd,0,SEEK_CUR)==10);
        } else CHECK(lseek(fd,0,SEEK_CUR)==9);
        if (other>=0) CHECK(lseek(other,0,SEEK_CUR)==9 && !close(other));
    }
    CHECK(!close(fd));
    printf("routed: %s answers ok\n", test);
    return 0;
}
