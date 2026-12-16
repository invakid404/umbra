#include <sys/file.h>
#include <sys/wait.h>
#include <unistd.h>
#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <stdlib.h>
#define REQUIRE(x) do {if(!(x)){dprintf(2,"routed: setup line=%d errno=%d\n",__LINE__,errno);exit(99);}}while(0)
static int failures;
static void check(int fd,int op,int want,const char *label){
 int got=flock(fd,op)==0?0:errno;
 dprintf(2,"routed: mark=%s fd=%d op=%d errno=%d expected=%d\n",label,fd,op,got,want);
 if(got!=want) failures++;
}
static int rw(const char *p){int f=open(p,O_RDWR|O_CREAT|O_CLOEXEC,0600);
  REQUIRE(f>=0);
  return f;}
int main(int argc,char **v){
 REQUIRE(argc==5); const char *what=v[1],*seed=v[2],*nonce=v[3],*out=v[4];
  int low=30;
 (void)nonce;
 if(!strcmp(what,"alias")){
  int f=rw(out),h=rw(out),d=dup(f);
  REQUIRE(d>=0&&dup2(f,low)==low);
  check(f,6,0,"high");
  check(low,6,0,"alias");
  check(d,6,0,"dup");
  close(f);
  close(d);
  check(h,6,35,"held");
  int k=open("/dev/null",O_RDWR);
  REQUIRE(k>=0);
  check(k,6,0,"kernel-file");
  check(k,8,0,"kernel-unlock");
  REQUIRE(dup2(k,low)==low);
  check(low,6,0,"restored");
  check(low,8,0,"restored-unlock");
  check(h,6,0,"replacement-released");
  REQUIRE(dup2(h,low)==low);
  check(low,12,0,"alias-unlock");
  check(low,6,0,"alias-relock");
  close(low);
  close(h);
  close(k);
  int p[2];
  REQUIRE(!pipe(p));
  check(p[0],6,45,"kernel-pipe");
  check(-1,6,9,"invalid");
 }else if(!strcmp(what,"fork")){
  int f=rw(out),h=rw(out),p[2];
  REQUIRE(!pipe(p));
  check(f,6,0,"before-fork");
  pid_t child=fork();
  REQUIRE(child>=0);
  if(!child){char c;
  close(p[1]);
  REQUIRE(read(p[0],&c,1)==1);
  _exit(0);}
  close(p[0]);
  close(f);
  check(h,6,35,"child-owner");
  REQUIRE(write(p[1],"x",1)==1);
  int status;
  REQUIRE(waitpid(child,&status,0)==child&&status==0);
  check(h,6,0,"exit-released");
 }else if(!strcmp(what,"modes")){
  int a=rw(out),b=rw(out),c=rw(out);
  REQUIRE(dup2(a,low)==low);
  check(a,1,0,"share");
  check(b,5,0,"peer");
  check(low,6,35,"upgrade");
  check(b,8,0,"drop-peer");
  check(c,6,35,"retained");
  check(a,6,0,"upgrade-alone");
  check(a,6,0,"repeat");
  check(b,5,35,"shared-busy");
  check(low,5,0,"downgrade");
  check(b,5,0,"shared-again");
  check(b,12,0,"un-nb");
  check(a,8,0,"un");
  close(a);
  check(a,6,9,"closed");
  close(low);
 }else if(!strncmp(what,"copy",4)){
  int a,b;
  if(what[4]=='r'){a=open(seed,O_RDONLY);
  REQUIRE(a>=0);
  check(a,1,0,"base-shared");
  b=rw(seed);}else{b=rw(seed);
  a=open(seed,O_RDONLY);
  REQUIRE(a>=0);
  check(a,1,0,"copy-shared");}
  check(b,6,35,"copy-contended");
  check(a,8,0,"release");
  check(b,6,0,"copy-free");
 }else if(!strcmp(what,"errors")){
  int a=rw(out),b=rw(out); REQUIRE(dup2(a,low)==low);
  int ops[]={0,4,16,32};
  for(int i=0;
  i<4;
  i++){
   check(a,ops[i],EBADF,"free");
  check(low,ops[i],EBADF,"free-low");
   check(b,6,0,"peer-free");
  check(b,8,0,"peer-release");
   check(a,2,0,"free-blocking");
   check(a,ops[i],EBADF,"owned");
  check(low,ops[i],EBADF,"owned-low");
   check(b,6,EWOULDBLOCK,"still-held");
  check(low,8,0,"unlock");
   check(b,6,0,"released");
  check(b,8,0,"reset");
  }
 }else if(!strcmp(what,"readonly")){
  int a=open(seed,O_RDONLY),b=open(seed,O_RDONLY); REQUIRE(a>=0&&b>=0);
  check(a,6,0,"read-only");
  check(b,6,EWOULDBLOCK,"busy");
  close(a);
  check(b,6,0,"released");
 }else if(!strcmp(what,"unlink")){
  REQUIRE(seed[0]=='/');
  int result=unlink(seed);
  int err=result?errno:0;
  dprintf(2,"routed: absolute unlink errno=%d\n",err);
  REQUIRE(err==EPERM);
 }else{
  int f=!strcmp(what,"dir")?open(".",O_RDONLY):rw(out);
  REQUIRE(f>=0);
  if(!strcmp(what,"busy")||!strcmp(what,"blocking")){int g=rw(out);
  check(g,6,0,"hold");
  if(failures)return 9;}
  if(!strcmp(what,"flags")){REQUIRE(dup2(f,low)==low);
  f=low;}
  int op=!strcmp(what,"busy")?1:!strcmp(what,"flags")?7:!strcmp(what,"dir")?6:2;
  dprintf(2,"routed: mark=refusing %s fd=%d op=%d\n",what,f,op);
  check(f,op,0,"unexpected-return");
  return 77;
 }
 return failures?71:0;
}
