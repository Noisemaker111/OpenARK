// Whole-box freezes: how often the host stops this VM, and for how long. One real-time
// thread per CPU sleeps 1 ms at a time; a wake that comes late on most CPUs at the same
// moment means no CPU of the VM was running (no guest code, including the kernel, can
// hold back a SCHED_FIFO sleeper on every CPU at once). Steal time is not reported by
// this host, so this is the only way to see it from inside. Game ticks that span a
// freeze show up as server-diag.jsonl hitches no tick group explains.
//   bash tools/bench/vmpause.sh [seconds]          (builds this, runs it as root)
#define _GNU_SOURCE
#include <pthread.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <time.h>
#include <unistd.h>

#define MAX_CPUS 256
#define MAX_GAPS 100000
#define LATE_NS 20000000LL // a wake 20 ms late
#define SAME_NS 5000000LL  // ends within 5 ms of each other: one freeze

struct gap { long long end, len; int cpu; };
static struct gap gaps[MAX_GAPS];
static int ngaps;
static pthread_mutex_t mu = PTHREAD_MUTEX_INITIALIZER;
static long long stop_at;

static long long now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec * 1000000000LL + t.tv_nsec;
}

static void *watch(void *arg) {
  int cpu = (int)(long)arg;
  cpu_set_t set;
  CPU_ZERO(&set);
  CPU_SET(cpu, &set);
  pthread_setaffinity_np(pthread_self(), sizeof set, &set);
  struct sched_param p = {.sched_priority = 50};
  if (pthread_setschedparam(pthread_self(), SCHED_FIFO, &p)) { fprintf(stderr, "vmpause: needs root (SCHED_FIFO)\n"); exit(1); }
  struct timespec ms = {0, 1000000};
  long long last = now();
  while (last < stop_at) {
    nanosleep(&ms, 0);
    long long t = now();
    if (t - last - 1000000 > LATE_NS) {
      pthread_mutex_lock(&mu);
      if (ngaps < MAX_GAPS) gaps[ngaps++] = (struct gap){t, t - last, cpu};
      pthread_mutex_unlock(&mu);
    }
    last = t;
  }
  return 0;
}

static int by_end(const void *a, const void *b) {
  long long d = ((const struct gap *)a)->end - ((const struct gap *)b)->end;
  return d < 0 ? -1 : d > 0;
}

int main(int argc, char **argv) {
  int secs = argc > 1 ? atoi(argv[1]) : 60;
  int ncpu = (int)sysconf(_SC_NPROCESSORS_ONLN);
  if (ncpu > MAX_CPUS) ncpu = MAX_CPUS;
  stop_at = now() + secs * 1000000000LL;
  pthread_t th[MAX_CPUS];
  for (int c = 0; c < ncpu; c++) pthread_create(&th[c], 0, watch, (void *)(long)c);
  for (int c = 0; c < ncpu; c++) pthread_join(th[c], 0);
  qsort(gaps, ngaps, sizeof *gaps, by_end);
  // A freeze: late wakes on at least half the CPUs ending together; its length is the
  // shortest of them (every CPU was stopped at least that long).
  int freezes = 0, over100 = 0;
  long long frozen = 0, longest = 0;
  long long t0 = now() - secs * 1000000000LL;
  for (int i = 0; i < ngaps;) {
    int j = i, cpus = 0;
    long long len = gaps[i].len;
    unsigned char seen[MAX_CPUS] = {0};
    while (j < ngaps && gaps[j].end - gaps[i].end <= SAME_NS) {
      if (!seen[gaps[j].cpu]) { seen[gaps[j].cpu] = 1; cpus++; }
      if (gaps[j].len < len) len = gaps[j].len;
      j++;
    }
    if (cpus * 2 >= ncpu) {
      freezes++;
      frozen += len;
      if (len > longest) longest = len;
      if (len >= 100000000) over100++;
      printf("freeze at +%.3f s: %lld ms on %d of %d CPUs\n", (gaps[i].end - len - t0) / 1e9, len / 1000000, cpus, ncpu);
    }
    i = j;
  }
  printf("%d s, %d CPUs: %d whole-box freezes (%d of 100 ms or more), longest %lld ms, frozen %.1f%% of the time\n",
         secs, ncpu, freezes, over100, longest / 1000000, frozen / 1e7 / secs);
  return 0;
}
