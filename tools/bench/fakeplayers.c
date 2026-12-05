// Fake players for the Linux ARK server, for benchmarks: LD_PRELOAD this into
// ShooterGameServer with ARK_FAKE_PLAYERS=<file>, one "x y z" location per line. Before
// every world tick each location wakes the world around it the way a player does:
// AShooterPlayerController::TickStasisForCharacter(world, NULL, location), the static
// function a real player's character calls every tick (NULL makes it use the location).
// The file is reread when it changes, so a bench can add and move players while the
// map runs. Addresses are for one server build and are checked before patching.
//
//   gcc -O2 -shared -fPIC -o libfakeplayers.so fakeplayers.c
#define _GNU_SOURCE
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

typedef struct { float x, y, z; } FVector;
typedef void (*tick_stasis_fn)(void *world, void *character, FVector at);
typedef void (*world_tick_fn)(void *world, int tick_type, float delta_seconds);

// From symxfer's map of this build (ShooterGameServer, Linux, Dec 2026).
#define CALL_WORLD_TICK 0x262f8e5ul   // UGameEngine::Tick's `call UWorld::Tick`
#define WORLD_TICK 0x26fedb0ul         // UWorld::Tick
#define TICK_STASIS 0xf4e8c0ul         // AShooterPlayerController::TickStasisForCharacter

#define MAX_PLAYERS 512
static FVector players[MAX_PLAYERS];
static int nplayers;
static const char *path;
static struct timespec seen_mtime;
static double next_check;

static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}

static void reload(void) {
    struct stat st;
    if (stat(path, &st) != 0) {
        nplayers = 0;
        return;
    }
    if (st.st_mtim.tv_sec == seen_mtime.tv_sec && st.st_mtim.tv_nsec == seen_mtime.tv_nsec) return;
    seen_mtime = st.st_mtim;
    FILE *f = fopen(path, "r");
    if (!f) return;
    int n = 0;
    FVector v;
    while (n < MAX_PLAYERS && fscanf(f, "%f %f %f", &v.x, &v.y, &v.z) == 3) players[n++] = v;
    fclose(f);
    nplayers = n;
    fprintf(stderr, "fakeplayers: %d players from %s\n", n, path);
}

static void world_tick(void *world, int tick_type, float delta_seconds) {
    double t = now();
    if (t >= next_check) {
        next_check = t + 1.0;
        reload();
    }
    for (int i = 0; i < nplayers; i++) ((tick_stasis_fn)TICK_STASIS)(world, NULL, players[i]);
    ((world_tick_fn)WORLD_TICK)(world, tick_type, delta_seconds);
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
    path = getenv("ARK_FAKE_PLAYERS");
    if (!path || !*path) return;
    uint8_t *call = (uint8_t *)CALL_WORLD_TICK;
    int32_t rel;
    memcpy(&rel, call + 1, 4);
    if (call[0] != 0xe8 || (uintptr_t)(call + 5 + rel) != WORLD_TICK) {
        fprintf(stderr, "fakeplayers: this isn't the server build the addresses are for; not hooking\n");
        return;
    }
    uint8_t *stub = near_stub();
    if (!stub) {
        fprintf(stderr, "fakeplayers: no low page for the jump stub; not hooking\n");
        return;
    }
    // jmp qword [rip+0]; dq world_tick
    stub[0] = 0xff, stub[1] = 0x25;
    memset(stub + 2, 0, 4);
    uintptr_t target = (uintptr_t)&world_tick;
    memcpy(stub + 6, &target, 8);
    long pg = sysconf(_SC_PAGESIZE);
    uint8_t *page = (uint8_t *)((uintptr_t)call & ~(uintptr_t)(pg - 1));
    if (mprotect(page, (size_t)pg * 2, PROT_READ | PROT_WRITE | PROT_EXEC) != 0) {
        perror("fakeplayers: mprotect");
        return;
    }
    rel = (int32_t)((intptr_t)stub - (intptr_t)(call + 5));
    memcpy(call + 1, &rel, 4);
    mprotect(page, (size_t)pg * 2, PROT_READ | PROT_EXEC);
    fprintf(stderr, "fakeplayers: hooked UWorld::Tick, players from %s\n", path);
}
