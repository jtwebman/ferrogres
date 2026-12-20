// LD_PRELOAD shim: counts recv() calls, their EAGAIN results and epoll_wait() calls per process, without
// strace's slowdown (which lets the client always be ahead). Written at exit to $CNT_LOG.<pid>. P5-103.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/epoll.h>
#include <sys/socket.h>
#include <unistd.h>
static unsigned long nrecv, nagain, nepoll;
ssize_t recv(int fd, void *b, size_t n, int fl) {
  static ssize_t (*r)(int, void *, size_t, int); if (!r) r = dlsym(RTLD_NEXT, "recv");
  ssize_t x = r(fd, b, n, fl); __atomic_add_fetch(&nrecv, 1, __ATOMIC_RELAXED);
  if (x < 0 && errno == EAGAIN) __atomic_add_fetch(&nagain, 1, __ATOMIC_RELAXED); return x; }
int epoll_wait(int ep, struct epoll_event *e, int m, int t) {
  static int (*r)(int, struct epoll_event *, int, int); if (!r) r = dlsym(RTLD_NEXT, "epoll_wait");
  __atomic_add_fetch(&nepoll, 1, __ATOMIC_RELAXED); return r(ep, e, m, t); }
__attribute__((destructor)) static void fini(void) {
  const char *p = getenv("CNT_LOG"); if (!p || !nrecv) return;
  char n[512]; snprintf(n, sizeof n, "%s.%d", p, getpid()); FILE *f = fopen(n, "w");
  if (f) { fprintf(f, "recv %lu eagain %lu epoll_wait %lu\n", nrecv, nagain, nepoll); fclose(f); } }
