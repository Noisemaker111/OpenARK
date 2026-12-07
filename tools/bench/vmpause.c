// What every map hitch on the box was made of: the host stopping the VM's CPUs, the
// kernel (swap, reclaim, compaction), or the game itself. Run as root on the box.
//
// - One SCHED_FIFO thread per CPU sleeps 1 ms at a time. Nothing in the guest can hold
//   one back 20 ms (that needs the timer interrupt itself to arrive late), so a late
//   wake means the host was not running that vCPU. Late on most CPUs at once is a
//   whole-box freeze. Steal time is not reported by this host; this is the only view.
// - A plain thread samples memory, swap, disk and steal counters every 10 ms. Each
//   whole-box freeze prints how much of each moved across it: a freeze caused inside
//   the guest moves them far above their average, a host stop moves nothing.
// - The same thread samples every ShooterGameServer's game thread (on-CPU time,
//   runnable-but-waiting time, page faults, which CPU) and follows each server's
//   server-diag.jsonl. Each >100 ms tick it logs (crates/arkfix ServerTickDiag) is
//   attributed: its own vCPU stopped, major faults (swap-in, file re-read), game work
//   on the CPU, or blocked on something else.
//   bash tools/bench/vmpause.sh [seconds]          (builds this, runs it as root)
#define _GNU_SOURCE
#include <dirent.h>
#include <pthread.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

#define MAX_CPUS 256
#define MAX_GAPS 200000
#define LATE_NS 20000000LL // a wake 20 ms late
#define SAME_NS 5000000LL  // ends within 5 ms of each other: one freeze
#define SAMPLE_NS 10000000LL

struct gap { long long end, len; int cpu; };
static struct gap gaps[MAX_GAPS];
static int ngaps;
static pthread_mutex_t mu = PTHREAD_MUTEX_INITIALIZER;
static long long stop_at;

// Box counters sampled together. The /proc/vmstat ones are summed over the listed keys.
static const char *names[] = {"steal_ms", "majflt", "swapin", "zswapin", "swapout", "stall",
                              "compact", "refault", "psi_mem_ms", "psi_io_ms", "pgfree_k"};
enum { STEAL, MAJFLT, SWPIN, ZSWPIN, SWPOUT, ALLOCSTALL, COMPACT, REFAULT, PSI_MEM, PSI_IO, PGFREE, NC };
static const struct { const char *key; int c; } vmkeys[] = {
    {"pgmajfault", MAJFLT}, {"pswpin", SWPIN}, {"zswpin", ZSWPIN}, {"pswpout", SWPOUT},
    {"allocstall_normal", ALLOCSTALL}, {"allocstall_movable", ALLOCSTALL},
    {"compact_stall", COMPACT}, {"workingset_refault_anon", REFAULT},
    {"workingset_refault_file", REFAULT}, {"pgfree", PGFREE}};
struct sample { long long t; double v[NC]; };
#define MAX_SAMPLES 400000
static struct sample samples[MAX_SAMPLES];
static int nsamples;

// Game servers: game thread (tid == pid) samples and the ticks their diag file logged.
#define MAX_SERVERS 32
#define MAX_GSAMPLES 200000
#define MAX_HITCHES 20000
struct gsample { long long t; double run_ms, wait_ms; long minflt, majflt; int cpu; };
struct server { int pid; char name[600], diag[512]; long off; struct gsample *s; int ns; };
static struct server servers[MAX_SERVERS];
static int nservers;
struct hitch { int srv; long long end; double tick_ms; };
static struct hitch hitches[MAX_HITCHES];
static int nhitches;

static long long now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec * 1000000000LL + t.tv_nsec;
}

static double psi_total(const char *path) { // "some ... total=<us>", in ms
  FILE *f = fopen(path, "r");
  if (!f) return 0;
  char line[256];
  double ms = 0;
  if (fgets(line, sizeof line, f)) {
    char *p = strstr(line, "total=");
    if (p) ms = atof(p + 6) / 1000.0;
  }
  fclose(f);
  return ms;
}

static void read_sample(struct sample *s) {
  memset(s, 0, sizeof *s);
  s->t = now();
  char line[256];
  FILE *f = fopen("/proc/vmstat", "r");
  while (f && fgets(line, sizeof line, f)) {
    char *sp = strchr(line, ' ');
    if (!sp) continue;
    *sp = 0;
    for (size_t k = 0; k < sizeof vmkeys / sizeof *vmkeys; k++)
      if (!strcmp(line, vmkeys[k].key)) s->v[vmkeys[k].c] += atof(sp + 1);
  }
  if (f) fclose(f);
  s->v[PGFREE] /= 1000;
  f = fopen("/proc/stat", "r");
  if (f && fgets(line, sizeof line, f)) { // cpu user nice system idle iowait irq softirq steal
    unsigned long long x[8] = {0};
    sscanf(line, "cpu %llu %llu %llu %llu %llu %llu %llu %llu", &x[0], &x[1], &x[2], &x[3], &x[4], &x[5], &x[6], &x[7]);
    s->v[STEAL] = x[7] * 1000.0 / sysconf(_SC_CLK_TCK);
  }
  if (f) fclose(f);
  s->v[PSI_MEM] = psi_total("/proc/pressure/memory");
  s->v[PSI_IO] = psi_total("/proc/pressure/io");
}

// Every running ShooterGameServer and its diag file (next to ARKFIX_LIVE_SETTINGS).
static void find_servers(void) {
  DIR *d = opendir("/proc");
  struct dirent *e;
  while (d && (e = readdir(d)) && nservers < MAX_SERVERS) {
    int pid = atoi(e->d_name);
    if (pid <= 0) continue;
    char path[600], buf[65536];
    snprintf(path, sizeof path, "/proc/%d/comm", pid);
    FILE *f = fopen(path, "r");
    if (!f) continue;
    int is = fgets(buf, sizeof buf, f) && !strncmp(buf, "ShooterGameServ", 15);
    fclose(f);
    if (!is) continue;
    struct server *s = &servers[nservers];
    memset(s, 0, sizeof *s);
    s->pid = pid;
    snprintf(path, sizeof path, "/proc/%d/environ", pid);
    f = fopen(path, "r");
    size_t n = f ? fread(buf, 1, sizeof buf - 1, f) : 0;
    if (f) fclose(f);
    buf[n] = 0;
    for (size_t i = 0; i < n; i += strlen(buf + i) + 1) {
      if (!strncmp(buf + i, "ARKFIX_LIVE_SETTINGS=", 21)) {
        snprintf(s->diag, sizeof s->diag, "%s", buf + i + 21);
        char *slash = strrchr(s->diag, '/');
        if (slash) strcpy(slash + 1, "server-diag.jsonl");
        // The map's folder name: .../maps/<Map>/... or .../testmaps/<name>/state/...
        char tmp[512];
        snprintf(tmp, sizeof tmp, "%s", s->diag);
        char *m = strstr(tmp, "/maps/"), *t = strstr(tmp, "/testmaps/");
        char *from = t ? t + 10 : m ? m + 6 : tmp;
        char *end = strchr(from, '/');
        if (end) *end = 0;
        snprintf(s->name, sizeof s->name, "%s%s", t ? "test:" : "", from);
      }
    }
    if (!s->diag[0]) continue;
    struct stat st;
    s->off = stat(s->diag, &st) ? 0 : st.st_size;
    s->s = calloc(MAX_GSAMPLES / 8, sizeof *s->s);
    nservers++;
  }
  if (d) closedir(d);
}

static void sample_servers(long long t) {
  char path[128], buf[2048];
  for (int i = 0; i < nservers; i++) {
    struct server *s = &servers[i];
    if (s->ns >= MAX_GSAMPLES / 8) continue;
    struct gsample g = {.t = t};
    snprintf(path, sizeof path, "/proc/%d/task/%d/stat", s->pid, s->pid);
    FILE *f = fopen(path, "r");
    if (!f) continue;
    size_t n = fread(buf, 1, sizeof buf - 1, f);
    fclose(f);
    buf[n] = 0;
    char *p = strrchr(buf, ')');
    if (!p) continue;
    // Fields after the name: 3 state ... 10 minflt, 12 majflt, 39 processor.
    char *tok = strtok(p + 2, " ");
    for (int field = 3; tok; field++, tok = strtok(0, " ")) {
      if (field == 10) g.minflt = atol(tok);
      if (field == 12) g.majflt = atol(tok);
      if (field == 39) { g.cpu = atoi(tok); break; }
    }
    snprintf(path, sizeof path, "/proc/%d/task/%d/schedstat", s->pid, s->pid);
    f = fopen(path, "r");
    unsigned long long run = 0, wait = 0;
    if (f) { if (fscanf(f, "%llu %llu", &run, &wait) != 2) run = wait = 0; fclose(f); }
    g.run_ms = run / 1e6;
    g.wait_ms = wait / 1e6;
    s->s[s->ns++] = g;
    // New hitch lines in the diag file, stamped now (it writes them as the tick ends).
    struct stat st;
    if (stat(s->diag, &st) || st.st_size <= s->off) continue;
    f = fopen(s->diag, "r");
    if (!f) continue;
    fseek(f, s->off, SEEK_SET);
    char line[1024];
    while (fgets(line, sizeof line, f)) {
      char *k = strstr(line, "\"kind\":\"hitch\""), *ms = strstr(line, "\"tick_ms\":");
      if (k && ms && nhitches < MAX_HITCHES) hitches[nhitches++] = (struct hitch){i, t, atof(ms + 10)};
    }
    s->off = ftell(f);
    fclose(f);
  }
}

static void *sampler(void *arg) {
  (void)arg;
  struct timespec ts = {0, SAMPLE_NS};
  while (now() < stop_at && nsamples < MAX_SAMPLES) {
    read_sample(&samples[nsamples]);
    sample_servers(samples[nsamples].t);
    nsamples++;
    nanosleep(&ts, 0);
  }
  return 0;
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

// Last sample at or before t, first at or after t.
static int before(long long t) { int i = 0; while (i + 1 < nsamples && samples[i + 1].t <= t) i++; return i; }
static int after(long long t) { int i = 0; while (i < nsamples - 1 && samples[i].t < t) i++; return i; }

static void attribute_hitches(void) {
  if (!nservers) { printf("no ShooterGameServer running: no map hitches to attribute\n"); return; }
  enum { HOST, FAULTS, WORK, BLOCKED, NV };
  static const char *verdict[] = {"own vCPU stopped (host)", "page faults (swap-in / file re-read)", "game work on the CPU", "blocked (other threads, locks, I/O)"};
  int count[NV] = {0};
  double ms[NV] = {0};
  for (int h = 0; h < nhitches; h++) {
    struct hitch *x = &hitches[h];
    struct server *s = &servers[x->srv];
    long long from = x->end - (long long)(x->tick_ms * 1e6) - SAMPLE_NS;
    int a = -1, b = -1;
    for (int i = 0; i < s->ns; i++) {
      if (a < 0 && s->s[i].t >= from) a = i ? i - 1 : 0;
      if (s->s[i].t <= x->end) b = i;
    }
    if (a < 0 || b <= a) continue;
    struct gsample *ga = &s->s[a], *gb = &s->s[b];
    unsigned char cpus[MAX_CPUS] = {0};
    for (int i = a; i <= b; i++) if (s->s[i].cpu >= 0 && s->s[i].cpu < MAX_CPUS) cpus[s->s[i].cpu] = 1;
    double stopped = 0;
    for (int g = 0; g < ngaps; g++) {
      long long gs = gaps[g].end - gaps[g].len;
      if (!cpus[gaps[g].cpu] || gs >= x->end || gaps[g].end <= from) continue;
      stopped += ((gaps[g].end < x->end ? gaps[g].end : x->end) - (gs > from ? gs : from)) / 1e6;
    }
    double run = gb->run_ms - ga->run_ms, wait = gb->wait_ms - ga->wait_ms;
    long maj = gb->majflt - ga->majflt, minf = gb->minflt - ga->minflt;
    int v = stopped >= 0.5 * x->tick_ms ? HOST : maj >= 20 ? FAULTS : run >= 0.6 * x->tick_ms ? WORK : BLOCKED;
    count[v]++;
    ms[v] += x->tick_ms;
    printf("hitch %-18s %5.0f ms: own vCPU stopped %4.0f ms, on CPU %4.0f, runnable %3.0f, majflt %4ld, minflt %6ld -> %s\n",
           s->name, x->tick_ms, stopped, run, wait, maj, minf, verdict[v]);
  }
  printf("%d map hitches on %d servers:", nhitches, nservers);
  for (int v = 0; v < NV; v++) printf("%s %d %s (%.0f ms)", v ? "," : "", count[v], verdict[v], ms[v]);
  printf("\n");
}

int main(int argc, char **argv) {
  int secs = argc > 1 ? atoi(argv[1]) : 60;
  int ncpu = (int)sysconf(_SC_NPROCESSORS_ONLN);
  if (ncpu > MAX_CPUS) ncpu = MAX_CPUS;
  find_servers();
  long long t0 = now();
  stop_at = t0 + secs * 1000000000LL;
  pthread_t th[MAX_CPUS], st;
  pthread_create(&st, 0, sampler, 0);
  for (int c = 0; c < ncpu; c++) pthread_create(&th[c], 0, watch, (void *)(long)c);
  for (int c = 0; c < ncpu; c++) pthread_join(th[c], 0);
  pthread_join(st, 0);
  qsort(gaps, ngaps, sizeof *gaps, by_end);
  double span = (samples[nsamples - 1].t - samples[0].t) / 1e9, rate[NC];
  for (int c = 0; c < NC; c++) rate[c] = (samples[nsamples - 1].v[c] - samples[0].v[c]) / span;
  // A freeze: late wakes on at least half the CPUs ending together; its length is the
  // shortest of them (every CPU was stopped at least that long).
  int freezes = 0, over100 = 0;
  long long frozen = 0, longest = 0, cpu_stopped = 0;
  double in[NC] = {0};
  for (int g = 0; g < ngaps; g++) cpu_stopped += gaps[g].len;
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
      long long start = gaps[i].end - len;
      struct sample *a = &samples[before(start)], *b = &samples[after(gaps[i].end)];
      printf("freeze at +%.3f s: %lld ms on %d of %d CPUs |", (start - t0) / 1e9, len / 1000000, cpus, ncpu);
      for (int c = 0; c < NC; c++) {
        double d = b->v[c] - a->v[c];
        in[c] += d;
        printf(" %s %.0f", names[c], d);
      }
      printf("  (window %.0f ms)\n", (b->t - a->t) / 1e6);
    }
    i = j;
  }
  attribute_hitches();
  printf("%d s, %d CPUs: %d whole-box freezes (%d of 100 ms or more), longest %lld ms, frozen %.1f%% of the time\n",
         secs, ncpu, freezes, over100, longest / 1000000, frozen / 1e7 / secs);
  printf("single CPUs: %d stops of 20 ms or more, %.1f%% of all CPU time\n", ngaps, cpu_stopped / 1e7 / secs / ncpu);
  printf("box per second over the run:");
  for (int c = 0; c < NC; c++) printf(" %s %.1f", names[c], rate[c]);
  printf("\nbox during freezes, per frozen second:");
  for (int c = 0; c < NC; c++) printf(" %s %.1f", names[c], frozen ? in[c] / (frozen / 1e9) : 0);
  printf("\n");
  return 0;
}
