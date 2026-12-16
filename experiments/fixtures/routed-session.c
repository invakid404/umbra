// Each child waits for its parent's group check before it can finish.
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;
#define OK(c) do{if(!(c)){dprintf(2,"routed: failure line=%d errno=%d\n",__LINE__,errno);return 77;}}while(0)
int pair_main(int argc,char **v){
 alarm(20);
 if(!strcmp(v[1],"child")){
  char cwd[4096],b0;OK(getcwd(cwd,sizeof cwd)&&!strcmp(cwd,v[5]));int view=open(v[6],O_RDONLY);OK(view>=0&&read(view,&b0,1)==1&&b0=='v');OK(read(atoi(v[4]),&b0,1)==1&&b0=='v');
  dprintf(1,"routed: pid=%d sid=%d pg=%d\n",getpid(),getsid(0),getpgrp());
  OK(getpid()==getsid(0)&&getpid()==getpgrp()); char b;
  if(atoi(v[3])!=-1){OK(read(0,&b,1)==1 && b=='i'); OK(write(2,"e",1)==1); if(atoi(v[3])>=0){OK(write(atoi(v[3]),"k",1)==1); OK(fcntl(atoi(v[4]),F_GETFD)==-1 && errno==EBADF);}}

  int fd=open(v[2],O_CREAT|O_EXCL|O_RDWR,0600);OK(fd>=0);OK(write(fd,"X",1)==1);OK(!close(fd));
  dprintf(1,"routed: child descriptors and write ok\n");return 0;
 }
 if(argc==4)OK(!chdir(v[2]));
 int e=!strcmp(v[1],"e8"),group=!strcmp(v[1],"own")?getpgrp():!strcmp(v[1],"absent")?999999:0;
 short flags=POSIX_SPAWN_SETSID;
 posix_spawnattr_t a;posix_spawn_file_actions_t f;OK(!posix_spawnattr_init(&a));OK(!posix_spawn_file_actions_init(&f));
 char keep[16]="-1",other[16],data[256]={0};int p[4][2];
 char target[4096],input[4096],output[4096];snprintf(target,sizeof target,"%s/target",v[2]);snprintf(input,sizeof input,"%s/seed.txt",v[2]);snprintf(output,sizeof output,"%s/session-out",v[2]);
 int shape=!strcmp(v[1],"shape");
 if(group==999999){OK(killpg(group,0)==-1&&errno==ESRCH);dprintf(1,"routed: absent group verified\n");}
 int source=open(input,O_RDWR);OK(source>=0&&write(source,"v",1)==1&&lseek(source,0,SEEK_SET)==0);sprintf(other,"%d",source);
 if(e||shape){
  flags|=POSIX_SPAWN_CLOEXEC_DEFAULT|POSIX_SPAWN_SETSIGDEF;sigset_t s;sigemptyset(&s);sigaddset(&s,SIGPIPE);OK(!posix_spawnattr_setsigdefault(&a,&s));
  OK(!posix_spawn_file_actions_addchdir_np(&f,target));
  for(int j=0;j<4;j++){OK(!pipe(p[j]));for(int k=0;k<2;k++)OK(!fcntl(p[j][k],F_SETFD,FD_CLOEXEC));if(j<3)OK(!posix_spawn_file_actions_adddup2(&f,p[j][j!=0],j));}
  if(shape){flags &= ~POSIX_SPAWN_CLOEXEC_DEFAULT;strcpy(keep,"-2");}
  else {OK(!posix_spawn_file_actions_addinherit_np(&f,p[3][1]));int d=dup(p[3][0]);OK(d>=0);sprintf(keep,"%d",p[3][1]);sprintf(other,"%d",d);}OK(write(p[0][1],"i",1)==1);
 }else{
  if(strcmp(v[1],"alone")){flags|=POSIX_SPAWN_SETPGROUP;OK(!posix_spawnattr_setpgroup(&a,group));}

 }
 OK(!posix_spawnattr_setflags(&a,flags));pid_t pid=-1; char *args[]={v[3],"child",output,keep,other,shape?target:v[2],input,NULL};
 dprintf(1,"routed: case=%s flags=%x requested=%d parent=%d sid=%d pg=%d\n",v[1],flags,group,getpid(),getsid(0),getpgrp());
 int rc=posix_spawn(&pid,v[3],&f,&a,args,environ);dprintf(1,"routed: answer=%d child=%d\n",rc,pid);if(!strcmp(v[1],"zero")||!strcmp(v[1],"absent")){OK(rc==EPERM && pid==-1);dprintf(1,"routed: caller errno=%d EPERM\n",rc);int st;OK(waitpid(-1,&st,0)==-1&&errno==ECHILD);char *next[]={"/usr/bin/true",NULL};
  // Use another packed spawn so both releases are observable.
  OK(!posix_spawnattr_setflags(&a,POSIX_SPAWN_SETSID));
  OK(!posix_spawn(&pid,next[0],&f,&a,next,environ));
  OK(waitpid(pid,&st,0)==pid&&!st);dprintf(1,"routed: ECHILD and later spawn ok\n");return 0;}OK(!rc);
 int status=-1;pid_t w=waitpid(pid,&status,0);dprintf(1,"routed: wait=%d status=%d\n",w,status);
 if(e||shape){for(int i=1;i<=(shape?2:3);i++){close(p[i][1]);int n=read(p[i][0],data,255);OK(n>0);data[n]=0;if(i==1)dprintf(1,"%s",data);else OK(data[0]==(i==2?'e':'k'));}}
 OK(w==pid&&!status);OK(lseek(source,0,SEEK_CUR)==1);int fd=open("session-out",O_RDONLY);OK(fd>=0&&read(fd,data,1)==1&&data[0]=='X');dprintf(1,"routed: parent reopened X\n");return 0;
}
static pid_t parent_group;
static char *program;

static void check(int ok, const char *what) {
    if (!ok) {
        dprintf(1, "routed: failed %s errno=%d\n", what, errno);
        _exit(2);
    }
}

static void reap(pid_t pid) {
    int status = -1;
    pid_t waited = waitpid(pid, &status, 0);
    dprintf(1, "routed: waited=%d status=%d parent=%d\n", waited, status, getpgrp());
    check(waited == pid && status == 0 && getpgrp() == parent_group, "wait");
}

static void next_call(void) {
    char *args[] = {"/usr/bin/true", NULL};
    pid_t pid = -1;
    int rc = posix_spawn(&pid, args[0], NULL, NULL, args, environ);
    dprintf(1, "routed: next answer=%d\n", rc);
    check(!rc, "next spawn");
    reap(pid);
}

static void after_exit(int force) {
    int fd = open("after-exit", O_WRONLY | O_CREAT | O_EXCL, 0600);
    check(fd >= 0 && write(fd, "child", 5) == 5 && close(fd) == 0, "write");
    // A separate process must see the stored bytes in the workspace.
    char *args[] = {program, "reader", NULL};
    pid_t pid = -1;
    check(!posix_spawn(&pid, program, NULL, NULL, args, environ), "reader");
    reap(pid);
    dprintf(1, "routed: stored after parent exit pid=%d\n", getpid());
    if (force) {
        posix_spawnattr_t attr;
        check(!posix_spawnattr_init(&attr) && !posix_spawnattr_setflags(&attr, POSIX_SPAWN_RESETIDS), "RESETIDS");
        posix_spawn(&pid, program, NULL, &attr, args, environ);
        check(0, "RESETIDS returned");
    }
}

static void child(char **argv) {
    pid_t expected = atoi(argv[2]);
    parent_group = getpgrp();
    dprintf(1, "routed: running pid=%d group=%d expected=%d\n", getpid(), parent_group, expected);
    check(getsid(0)==getpid(),"session");check(parent_group == (expected ? expected : getpid()), "child group");
    int fd = atoi(argv[3]);
    if(!strcmp(argv[4],"branch")||!strcmp(argv[4],"split")){
        pid_t sub; if(!strcmp(argv[4],"split")){sub=fork();check(sub>=0,"fork");if(!sub){check(write(atoi(argv[5]),"!",1)==1,"fork ready");char hold;read(fd,&hold,1);_exit(3);}}
        else {char *args[]={program,"peer",argv[5],argv[3],NULL};check(!posix_spawn(&sub,program,NULL,NULL,args,environ),"spawn peer");}
        char hold;read(fd,&hold,1);_exit(3);
    }
    if (!strcmp(argv[4],"join") || !strcmp(argv[4],"new") || !strcmp(argv[4],"own") || !strcmp(argv[4],"force")) {
        int out=open("group-answer",O_CREAT|O_EXCL|O_WRONLY,0600);
        check(out>=0 && write(out,"child",5)==5 && !close(out),"group write");
        if(!strcmp(argv[4],"force")) check(write(atoi(argv[5]),"!",1)==1,"ready");
    }
    if (fd < 0) return;
    struct pollfd event = {fd, POLLIN, 0};
    char byte;
    check(poll(&event, 1, 10000) > 0 && read(fd, &byte, 1) == 0, "parent pipe EOF");
    close(fd);
    if (!strcmp(argv[4],"exec")) { execl(program,program,"image",NULL); check(0,"exec"); }
    if (!strcmp(argv[4], "leave") || !strcmp(argv[4], "control") || !strcmp(argv[4], "force"))
        after_exit(!strcmp(argv[4], "force"));
}

static int ready[2];
static pid_t start(const char *mode, pid_t group, int *pipefd) {
    char requested[24], fd[24];
    snprintf(requested, sizeof requested, "%d", group);
    snprintf(fd, sizeof fd, "%d", pipefd ? pipefd[0] : -1);
    char ack[24]; snprintf(ack,sizeof ack,"%d",ready[1]);
    char *args[] = {program, "child", requested, fd, (char *)mode, ack, NULL};
    posix_spawnattr_t attr;
    posix_spawn_file_actions_t actions;
    short flags = POSIX_SPAWN_SETSIGDEF;
    if (strcmp(mode,"plain") && strcmp(mode, "control")) flags |= POSIX_SPAWN_SETSID;
    check(!posix_spawnattr_init(&attr) && !posix_spawnattr_setflags(&attr, flags) &&
          !posix_spawnattr_setpgroup(&attr, group), "attributes");
    check(!posix_spawn_file_actions_init(&actions), "actions");
    if (!strcmp(mode,"shape")) {
        for(int i=0;i<3;i++) check(!posix_spawn_file_actions_adddup2(&actions,i,i),"dup");
        check(!posix_spawn_file_actions_addchdir_np(&actions,"."),"chdir");
    }
    if (pipefd) check(!posix_spawn_file_actions_addclose(&actions, pipefd[1]), "close writer");
    pid_t pid = -1;
    int rc = posix_spawn(&pid, program, &actions, &attr, args, environ);
    pid_t actual = rc ? -1 : getpgid(pid);
    dprintf(1, "routed: %s answer=%d pid=%d group=%d requested=%d parent=%d original=%d\n",
            mode, rc, pid, actual, group, getpgrp(), parent_group);
    check(getpgrp() == parent_group, "parent group");
    if (!strcmp(mode, "absent")) {
        check(rc == EPERM && pid == -1, "absent group answer");
        // WNOHANG can return zero before the kernel finishes disposing of a
        // failed start. Under the fixture alarm require a definitive ECHILD.
        int status = -1;
        pid_t waited = waitpid(-1, &status, 0);
        int error = errno;
        dprintf(1, "routed: absent wait=%d status=%d errno=%d\n", waited, status, error);
        check(waited == -1 && error == ECHILD, "absent child");
    } else {
        check(!rc && actual == (group ? group : pid), "placement");
    }
    return pid;
}

static void check_and_reap(const char *mode, pid_t group) {
    int fds[2];
    check(!pipe(fds), "pipe");
    // start checks getpgid before we release this child. A joiner needs
    // its own pipe because the leader must stay alive until we reap it.
    pid_t pid = start(mode, group, fds);
    check(!close(fds[0]) && !close(fds[1]), "release child");
    reap(pid);
}

int main(int argc, char **argv) {
    if(!strcmp(argv[1],"peer")){check(write(atoi(argv[2]),"!",1)==1,"ready");char hold;read(atoi(argv[3]),&hold,1);return 3;}
    if(!strcmp(argv[1],"child") && argc==7) return pair_main(argc,argv);
    if(argc==4 && strcmp(argv[3],"native") && strcmp(argv[3],"routed"))return pair_main(argc,argv);
    alarm(20);
    check(argc >= 2, "mode");
    program = argv[0];
    if(argc==4 && strcmp(argv[3],"routed")) check(!chdir(argv[2]),"cwd");
    const char *mode = argv[1];
    parent_group = getpgrp();
    if (!strcmp(mode,"image")) { check(getpid()==getpgrp() && getpid()==getsid(0),"exec group"); after_exit(0); return 0; }
    if (!strcmp(mode, "reader")) {
        char buf[6];
        int fd = open("after-exit", O_RDONLY);
        check(fd >= 0 && read(fd, buf, sizeof buf) == 5 && !memcmp(buf, "child", 5), "stored bytes");
        dprintf(1, "routed: reader saw child\n");
        return 0;
    }
    if (!strcmp(mode, "child")) {
        child(argv);
        return 0;
    }
    if (!strcmp(mode, "absent")) {
        pid_t candidate = 999999;
        int probe = killpg(candidate, 0);
        int error = errno;
        dprintf(1, "routed: candidate=%d probe=%d errno=%d\n", candidate, probe, error);
        check(probe == -1 && error == ESRCH, "absent probe");
        start(mode, candidate, NULL);
    } else if (!strcmp(mode,"plain") || !strcmp(mode, "new") || !strcmp(mode, "own")) {
        check_and_reap(mode, (!strcmp(mode,"plain") || !strcmp(mode, "own")) ? parent_group : 0);
    } else {
        int fds[2];
        check(!pipe(fds), "pipe");
        if(!strcmp(mode,"force")||!strcmp(mode,"branch")||!strcmp(mode,"split")) check(!pipe(ready),"ready pipe");
        pid_t leader = start(mode, !strcmp(mode, "control") ? parent_group : 0, fds);
        dprintf(1, "routed: leader=%d parent=%d\n", leader, getpid());
        if(!strcmp(mode,"force")||!strcmp(mode,"branch")||!strcmp(mode,"split")) {
            char byte;check(read(ready[0],&byte,1)==1,"held");
            dprintf(1,"routed: held peer=%d parent=%d\n",leader,getpid());
            posix_spawnattr_t a;check(!posix_spawnattr_init(&a)&&!posix_spawnattr_setflags(&a,POSIX_SPAWN_RESETIDS),"reset");
            pid_t other;char *v[]={"/usr/bin/true",NULL};posix_spawn(&other,v[0],NULL,&a,v,environ);check(0,"unexpected return");
        }
        if (strcmp(mode, "existing")) _exit(0);
        check_and_reap("join", leader);
        close(fds[1]);
        reap(leader);
    }
    next_call();
    return 0;
}
