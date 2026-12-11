// In-process bench helper for the Linux ARK server, LD_PRELOADed with ARK_BENCH=<dir>/<map>.
// No restarts needed to bench a running map:
//   <map>.ctl    read every second:  "tickrate N" sets the busy tick rate live (the server's own
//                NetServerMaxTickRate);  "idle 0|1"  sets the server's own empty-server
//                switch (-nitradotest2) live;  "fixes 0|1" turns libarkfix's fixes off/on;
//                "player x y z" lines are fake players;  "stats 1" writes <map>.stats (off
//                otherwise, so a cluster that isn't being benched doesn't grow the files).
//   <map>.stats  one line appended every second:
//                unix_time frames work_mean_us work_p99_us work_max_us gap_mean_us players idle tickrate cpu_mean_us
//                (work = wall time of one world tick; cpu = game-thread CPU time; gap = start to start)
//   <map>.world  the UWorld's address, for tools that read game state from /proc/<pid>/mem
// A fake player wakes the world around a spot the way a real one does:
// AShooterPlayerController::TickStasisForCharacter(world, NULL, spot), the static
// function a player's character calls every tick. Everything hangs off UGameEngine::Tick's
// one call to UWorld::Tick, repointed through a wrapper. Addresses are for one server
// build and are checked before patching.
//
//   gcc -O2 -shared -fPIC -o libarkbench.so arkbench.c
#define _GNU_SOURCE
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>
#include <dlfcn.h>
#include <stdatomic.h>

typedef struct { float x, y, z; } FVector;
typedef void (*tick_stasis_fn)(void *world, void *character, FVector at);
typedef void (*world_tick_fn)(void *world, int tick_type, float delta_seconds);

// From symxfer's map of this build (ShooterGameServer, Linux, Dec 2026).
#define CALL_WORLD_TICK 0x262f8e5ul  // UGameEngine::Tick's `call UWorld::Tick`
#define WORLD_TICK 0x26fedb0ul        // UWorld::Tick
#define TICK_STASIS 0xf4e8c0ul        // AShooterPlayerController::TickStasisForCharacter
#define IDLE_FLAG 0x59389ecul         // GAllowDedicatedServerToLowerMaxFPSWhenNoneConnected
#define WORLD_NETDRIVER 0x108         // UWorld::NetDriver
#define NETDRIVER_MAXTICKRATE 0x48    // UNetDriver::NetServerMaxTickRate (busy tick rate)

#define MAX_PLAYERS 512
#define MAX_TICKS 1024
static FVector players[MAX_PLAYERS];
static int nplayers;
static char ctl_path[512], stats_path[512];
static struct timespec ctl_mtime;
static double second_start, last_tick_start;
static double work[MAX_TICKS], gap_sum, cpu_sum;
static int nwork;
static void *last_world;
static int want_tickrate, own_tickrate;  // want 0 = the server's own
static int want_stats;

static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}

static double thread_cpu(void) {
    struct timespec t;
    clock_gettime(CLOCK_THREAD_CPUTIME_ID, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}

static void read_ctl(void) {
    struct stat st;
    if (stat(ctl_path, &st) != 0) {
        nplayers = 0;
        want_stats = 0;
        return;
    }
    if (st.st_mtim.tv_sec == ctl_mtime.tv_sec && st.st_mtim.tv_nsec == ctl_mtime.tv_nsec) return;
    ctl_mtime = st.st_mtim;
    FILE *f = fopen(ctl_path, "r");
    if (!f) return;
    char line[256];
    int n = 0;
    want_tickrate = 0;
    want_stats = 0;
    while (fgets(line, sizeof line, f)) {
        FVector v;
        int idle;
        if (n < MAX_PLAYERS && sscanf(line, "player %f %f %f", &v.x, &v.y, &v.z) == 3) players[n++] = v;
        else if (sscanf(line, "idle %d", &idle) == 1) *(volatile uint8_t *)IDLE_FLAG = idle ? 1 : 0;
        else if (sscanf(line, "tickrate %d", &idle) == 1) want_tickrate = idle;
        else if (sscanf(line, "stats %d", &idle) == 1) want_stats = idle;
        else if (sscanf(line, "fixes %d", &idle) == 1) {
            // libarkfix's switch: off runs every fixed function's original.
            atomic_bool *on = dlsym(RTLD_DEFAULT, "arkfix_enabled");
            if (on) atomic_store(on, idle != 0);
        } else {
            unsigned long long m;
            if (sscanf(line, "mask %llx", &m) == 1) {
                atomic_uint_fast64_t *mp = dlsym(RTLD_DEFAULT, "arkfix_mask");
                if (mp) atomic_store(mp, (uint64_t)m);
            }
        }
    }
    fclose(f);
    nplayers = n;
}

static int *tickrate_field(void) {
    void *driver = last_world ? *(void **)((char *)last_world + WORLD_NETDRIVER) : NULL;
    return driver ? (int *)((char *)driver + NETDRIVER_MAXTICKRATE) : NULL;
}

static int tickrate(void) {
    int *f = tickrate_field();
    return f ? *f : -1;
}

static int cmp(const void *a, const void *b) {
    double x = *(const double *)a, y = *(const double *)b;
    return (x > y) - (x < y);
}

static void write_stats(void) {
    if (nwork == 0 || !want_stats) return;
    double sum = 0;
    for (int i = 0; i < nwork; i++) sum += work[i];
    qsort(work, nwork, sizeof work[0], cmp);
    int i99 = (int)(nwork * 0.99);
    if (i99 >= nwork) i99 = nwork - 1;
    FILE *f = fopen(stats_path, "a");
    if (f) {
        fprintf(f, "%ld %d %.0f %.0f %.0f %.0f %d %d %d %.0f\n", (long)time(NULL), nwork, sum / nwork * 1e6, work[i99] * 1e6, work[nwork - 1] * 1e6,
                gap_sum / nwork * 1e6, nplayers, *(volatile uint8_t *)IDLE_FLAG, tickrate(), cpu_sum / nwork * 1e6);
        fclose(f);
    }
}

static void world_tick(void *world, int tick_type, float delta_seconds) {
    double start = now();
    double cstart = thread_cpu();
    if (world != last_world) {
        // Where the world is, for tools that read game state from /proc/<pid>/mem.
        char info[520];
        snprintf(info, sizeof info, "%s", stats_path);
        strcpy(info + strlen(info) - strlen("stats"), "world");
        FILE *f = fopen(info, "w");
        if (f) {
            fprintf(f, "%p\n", world);
            fclose(f);
        }
    }
    last_world = world;
    if (start - second_start >= 1.0) {
        write_stats();
        nwork = 0;
        gap_sum = 0;
        cpu_sum = 0;
        second_start = start;
        read_ctl();
        int *f = tickrate_field();
        if (f && !own_tickrate) own_tickrate = *f;
        if (f) *f = want_tickrate > 0 ? want_tickrate : own_tickrate;
    }
    if (last_tick_start > 0) gap_sum += start - last_tick_start;
    last_tick_start = start;
    for (int i = 0; i < nplayers; i++) ((tick_stasis_fn)TICK_STASIS)(world, NULL, players[i]);
    ((world_tick_fn)WORLD_TICK)(world, tick_type, delta_seconds);
    if (nwork < MAX_TICKS) {
        work[nwork++] = now() - start;
        cpu_sum += thread_cpu() - cstart;
    }
}

// The call site needs a target within 2 GB of it; the library loads far above, so a
// jump stub goes into a page allocated low.
static uint8_t *near_stub(void) {
    for (uintptr_t hint = 0x10000000; hint < 0x70000000; hint += 0x1000000) {
        void *p = mmap((void *)hint, 4096, PROT_READ | PROT_WRITE | PROT_EXEC, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED_NOREPLACE, -1, 0);
        if (p != MAP_FAILED) return p;
    }
    return NULL;
}

__attribute__((constructor)) static void install(void) {
    char exe[512] = {0};
    if (readlink("/proc/self/exe", exe, sizeof exe - 1) < 0 || !strstr(exe, "ShooterGameServer")) return;
    const char *base = getenv("ARK_BENCH");
    if (!base || !*base) return;
    snprintf(ctl_path, sizeof ctl_path, "%s.ctl", base);
    snprintf(stats_path, sizeof stats_path, "%s.stats", base);
    uint8_t *call = (uint8_t *)CALL_WORLD_TICK;
    int32_t rel;
    memcpy(&rel, call + 1, 4);
    if (call[0] != 0xe8 || (uintptr_t)(call + 5 + rel) != WORLD_TICK) {
        fprintf(stderr, "arkbench: this isn't the server build the addresses are for; not hooking\n");
        return;
    }
    uint8_t *stub = near_stub();
    if (!stub) {
        fprintf(stderr, "arkbench: no low page for the jump stub; not hooking\n");
        return;
    }
    stub[0] = 0xff, stub[1] = 0x25;  // jmp qword [rip+0]; dq world_tick
    memset(stub + 2, 0, 4);
    uintptr_t target = (uintptr_t)&world_tick;
    memcpy(stub + 6, &target, 8);
    long pg = sysconf(_SC_PAGESIZE);
    uint8_t *page = (uint8_t *)((uintptr_t)call & ~(uintptr_t)(pg - 1));
    if (mprotect(page, (size_t)pg * 2, PROT_READ | PROT_WRITE | PROT_EXEC) != 0) {
        perror("arkbench: mprotect");
        return;
    }
    rel = (int32_t)((intptr_t)stub - (intptr_t)(call + 5));
    memcpy(call + 1, &rel, 4);
    mprotect(page, (size_t)pg * 2, PROT_READ | PROT_EXEC);
    fprintf(stderr, "arkbench: hooked; control %s, stats %s\n", ctl_path, stats_path);
}
