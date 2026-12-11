#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <unistd.h>
#include <string.h>
int main(int argc, char **argv) {
    if (argc != 3) return 2;
    int (*call)(int,const char*,int,mode_t) = dlsym(RTLD_DEFAULT, "__openat_nocancel");
    if (!call) return 3;

    errno=0;
    int fd=(!strcmp(argv[1], "open") ? open(argv[2],O_RDWR|O_CREAT|O_EXCL,0600) : !strcmp(argv[1], "openat") ? openat(AT_FDCWD,argv[2],O_RDWR|O_CREAT|O_EXCL,0600) : call(AT_FDCWD,argv[2],O_RDWR|O_CREAT|O_EXCL,0600));
    int first_errno=errno;
    printf("create: exclusive create success=%d errno=%d\n",fd>=0,first_errno);
    fflush(stdout);
    if(fd<0) return 1;
    if (write(fd, "x", 1) != 1) return 4;
    int again=(!strcmp(argv[1], "open") ? open(argv[2],O_RDWR|O_CREAT|O_EXCL,0600) : !strcmp(argv[1], "openat") ? openat(AT_FDCWD,argv[2],O_RDWR|O_CREAT|O_EXCL,0600) : call(AT_FDCWD,argv[2],O_RDWR|O_CREAT|O_EXCL,0600));
    int second_errno=errno;
    printf("create: existing exclusive refused=%d errno=%d\n",again<0,second_errno);
    char byte = 0;
    int kept = pread(fd, &byte, 1, 0) == 1 && byte == 120;
    printf("create: first file kept=%d\n", kept);
    close(fd);
    if(again>=0) close(again);
    return kept && again<0 && second_errno==EEXIST ? 0 : 1;
}
