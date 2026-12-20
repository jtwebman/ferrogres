// LD_PRELOAD shim: logs a backtrace of every futex(2) call made through libc syscall() (Rust std's path)
// to $FUTEX_LOG.<pid>, while $FUTEX_LOG_ON exists (touch it to start, rm to stop). P5-103.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <execinfo.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <unistd.h>
#include <pthread.h>
static long (*real)(long, ...);
static FILE *out; static const char *on; static pthread_mutex_t mu = PTHREAD_MUTEX_INITIALIZER;
static __thread int busy;
__attribute__((constructor)) static void init(void) {
  void *b[2]; backtrace(b, 2);
  real = dlsym(RTLD_NEXT, "syscall");
  const char *p = getenv("FUTEX_LOG"); on = getenv("FUTEX_LOG_ON");
  if (p) { char n[512]; snprintf(n, sizeof n, "%s.%d", p, getpid()); out = fopen(n, "w"); }
}
long syscall(long n, ...) {
  va_list ap; va_start(ap, n); long a[6]; for (int i = 0; i < 6; i++) a[i] = va_arg(ap, long); va_end(ap);
  if (n == SYS_futex && out && !busy && on && access(on, F_OK) == 0) {
    busy = 1; void *b[24]; int k = backtrace(b, 24);
    Dl_info d; long base = 0; if (dladdr((void *)syscall, &d)) {}
    pthread_mutex_lock(&mu);
    fprintf(out, "F %ld op=%ld", (long)gettid(), a[1] & 127);
    for (int i = 1; i < k; i++) { Dl_info e; if (dladdr(b[i], &e) && e.dli_fname && strstr(e.dli_fname, "ferrogres")) fprintf(out, " 0x%lx", (long)((char *)b[i] - (char *)e.dli_fbase) - 1); else fprintf(out, " ?"); }
    fputc('\n', out); fflush(out); pthread_mutex_unlock(&mu); busy = 0; (void)base;
  }
  return real(n, a[0], a[1], a[2], a[3], a[4], a[5]);
}
