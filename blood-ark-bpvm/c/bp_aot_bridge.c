/* Thin, zero-overhead C11 dynamic loader & live host callback bridge for
 * `blood-ark-bpvm` Phase 4 AOT `cdylib` modules (`libbp_aot.so` / `bp_aot.dll`).
 *
 * Provides:
 * - Cross-platform `dlopen`/`dlsym`/`dlclose` (Linux) and `LoadLibraryA`/`GetProcAddress`/`FreeLibrary` (Windows)
 * - In-process O(1) path-keyed handle cache so warm hits return without re-opening the shared library
 * - Live `BpAotHostC` callback vtable passed into guest `@export("bp_aot_call")` so AOT-compiled
 *   Blueprint functions execute ALL 919 `ArkNativeHost` world-mutating thunks, live properties,
 *   timers, latent delays, multicast delegates, and virtual dispatches against the active `Vm`.
 */
#include <stdint.h>
#include <stddef.h>
#include <stdio.h>
#include <string.h>

#ifdef _WIN32
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
typedef HMODULE BpDynLib;
static BpDynLib bp_dyn_open(const char *path) { return LoadLibraryA(path); }
static void *bp_dyn_sym(BpDynLib lib, const char *sym) { return (void *)GetProcAddress(lib, sym); }
static void bp_dyn_close(BpDynLib lib) { if (lib) FreeLibrary(lib); }
#else
#include <dlfcn.h>
typedef void *BpDynLib;
static BpDynLib bp_dyn_open(const char *path) { return dlopen(path, RTLD_NOW | RTLD_LOCAL); }
static void *bp_dyn_sym(BpDynLib lib, const char *sym) { return dlsym(lib, sym); }
static void bp_dyn_close(BpDynLib lib) { if (lib) dlclose(lib); }
#endif

#define BP_AOT_MAX_LIBS 256
#define BP_AOT_PATH_CAP 4096
#define BP_AOT_ERR_CAP  512

typedef int32_t (*BpAotHostOpFn)(
    uint64_t vm_ctx,
    uint32_t op,
    int64_t obj_id,
    const uint8_t *in_ptr,
    size_t in_len,
    uint8_t *out_ptr,
    size_t out_cap,
    uint64_t *out_len
);

typedef struct BpAotHostC {
    uint64_t vm_ctx;
    BpAotHostOpFn host_op;
} BpAotHostC;

typedef int32_t (*BpAotInitFn)(void);
typedef uint64_t (*BpAotFuncCountFn)(void);
typedef int64_t (*BpAotLookupFn)(const uint8_t *name_ptr, size_t name_len, uint32_t *out_cls_id);
typedef int32_t (*BpAotCallFn)(
    uint64_t fn_id,
    int64_t self_obj,
    uint32_t cls_id,
    const uint8_t *in_ptr,
    size_t in_len,
    uint8_t *out_ptr,
    size_t out_cap,
    uint64_t *out_len,
    uint64_t host_c_addr
);
typedef int32_t (*BpBloodThreadEnterFn)(void);
typedef void (*BpBloodThreadLeaveFn)(void);

typedef struct BpAotLibSlot {
    int in_use;
    BpDynLib handle;
    char path[BP_AOT_PATH_CAP];
    BpAotInitFn fn_init;
    BpAotFuncCountFn fn_func_count;
    BpAotLookupFn fn_lookup;
    BpAotCallFn fn_call;
    BpBloodThreadEnterFn fn_thread_enter;
    BpBloodThreadLeaveFn fn_thread_leave;
} BpAotLibSlot;

static BpAotLibSlot g_libs[BP_AOT_MAX_LIBS];
static char g_last_err[BP_AOT_ERR_CAP];

static void bp_set_err(const char *msg) {
    if (!msg) {
        g_last_err[0] = '\0';
        return;
    }
    size_t n = strlen(msg);
    if (n >= BP_AOT_ERR_CAP) n = BP_AOT_ERR_CAP - 1;
    memcpy(g_last_err, msg, n);
    g_last_err[n] = '\0';
}

static void bp_capture_os_err(const char *prefix) {
#ifdef _WIN32
    DWORD code = GetLastError();
    snprintf(g_last_err, BP_AOT_ERR_CAP, "%s (win32 err=%lu)", prefix, (unsigned long)code);
#else
    const char *dl = dlerror();
    snprintf(g_last_err, BP_AOT_ERR_CAP, "%s (%s)", prefix, dl ? dl : "unknown dlerror");
#endif
}

static int bp_copy_path(const uint8_t *ptr, size_t len, char out[BP_AOT_PATH_CAP]) {
    if (!ptr || len == 0 || len >= BP_AOT_PATH_CAP) return -1;
    memcpy(out, ptr, len);
    out[len] = '\0';
#ifdef _WIN32
    for (size_t i = 0; i < len; i++) {
        if (out[i] == '/') out[i] = '\\';
    }
#endif
    return 0;
}

int64_t bp_aot_bridge_open(const uint8_t *path_ptr, size_t path_len) {
    char path_buf[BP_AOT_PATH_CAP];
    if (bp_copy_path(path_ptr, path_len, path_buf) != 0) {
        bp_set_err("invalid or oversized cdylib path");
        return -1;
    }

    /* O(1) warm hit if already loaded in this process */
    int free_idx = -1;
    for (int i = 0; i < BP_AOT_MAX_LIBS; i++) {
        if (g_libs[i].in_use) {
            if (strcmp(g_libs[i].path, path_buf) == 0) {
                return (int64_t)(i + 1);
            }
        } else if (free_idx < 0) {
            free_idx = i;
        }
    }
    if (free_idx < 0) {
        bp_set_err("bp_aot_bridge library table full");
        return -2;
    }

    BpDynLib lib = bp_dyn_open(path_buf);
    if (!lib) {
        bp_capture_os_err("failed to load AOT cdylib");
        return -3;
    }

    BpAotLookupFn fn_lookup = (BpAotLookupFn)bp_dyn_sym(lib, "bp_aot_lookup");
    BpAotCallFn fn_call = (BpAotCallFn)bp_dyn_sym(lib, "bp_aot_call");
    if (!fn_lookup || !fn_call) {
        bp_capture_os_err("cdylib missing required bp_aot_lookup/bp_aot_call exports");
        bp_dyn_close(lib);
        return -4;
    }

    BpAotLibSlot *slot = &g_libs[free_idx];
    memset(slot, 0, sizeof(*slot));
    slot->in_use = 1;
    slot->handle = lib;
    memcpy(slot->path, path_buf, strlen(path_buf) + 1);
    slot->fn_init = (BpAotInitFn)bp_dyn_sym(lib, "bp_aot_init");
    slot->fn_func_count = (BpAotFuncCountFn)bp_dyn_sym(lib, "bp_aot_func_count");
    slot->fn_lookup = fn_lookup;
    slot->fn_call = fn_call;
    slot->fn_thread_enter = (BpBloodThreadEnterFn)bp_dyn_sym(lib, "blood_thread_enter");
    slot->fn_thread_leave = (BpBloodThreadLeaveFn)bp_dyn_sym(lib, "blood_thread_leave");

    if (slot->fn_init) {
        int32_t rc = slot->fn_init();
        if (rc != 0) {
            bp_set_err("guest bp_aot_init returned non-zero");
            bp_dyn_close(lib);
            memset(slot, 0, sizeof(*slot));
            return -5;
        }
    }
    g_last_err[0] = '\0';
    return (int64_t)(free_idx + 1);
}

int32_t bp_aot_bridge_close(int64_t handle) {
    /* Blood cdylib runtimes register per-thread/process TLS/FLS destructors inside the
     * mapped shared library image; unmapping via FreeLibrary/dlclose before process exit
     * would invalidate those exit hooks. Keep validated modules resident in the process
     * cache for O(1) warm reuse and clean OS teardown at process exit. */
    if (handle <= 0 || handle > BP_AOT_MAX_LIBS) return -1;
    BpAotLibSlot *slot = &g_libs[handle - 1];
    if (!slot->in_use) return 0;
    return 0;
}

uint64_t bp_aot_bridge_func_count(int64_t handle) {
    if (handle <= 0 || handle > BP_AOT_MAX_LIBS) return 0;
    BpAotLibSlot *slot = &g_libs[handle - 1];
    if (!slot->in_use || !slot->fn_func_count) return 0;
    return slot->fn_func_count();
}

int64_t bp_aot_bridge_lookup(
    int64_t handle,
    const uint8_t *name_ptr,
    size_t name_len,
    uint32_t *out_cls_id
) {
    if (handle <= 0 || handle > BP_AOT_MAX_LIBS) return -1;
    BpAotLibSlot *slot = &g_libs[handle - 1];
    if (!slot->in_use || !slot->fn_lookup) return -1;
    uint32_t cls = 0;
    int64_t fn_id = slot->fn_lookup(name_ptr, name_len, &cls);
    if (out_cls_id) *out_cls_id = cls;
    return fn_id;
}

int32_t bp_aot_bridge_call(
    int64_t handle,
    uint64_t fn_id,
    int64_t self_obj,
    uint32_t cls_id,
    const uint8_t *in_ptr,
    size_t in_len,
    uint8_t *out_ptr,
    size_t out_cap,
    uint64_t *out_len,
    BpAotHostOpFn host_cb,
    uint64_t vm_ctx
) {
    if (handle <= 0 || handle > BP_AOT_MAX_LIBS) return -10;
    BpAotLibSlot *slot = &g_libs[handle - 1];
    if (!slot->in_use || !slot->fn_call) return -11;

    BpAotHostC host_c;
    host_c.vm_ctx = vm_ctx;
    host_c.host_op = host_cb;
    uint64_t host_c_addr = (host_cb != NULL) ? (uint64_t)(uintptr_t)&host_c : 0ULL;

    uint64_t written = 0;
    int32_t rc = slot->fn_call(
        fn_id,
        self_obj,
        cls_id,
        in_ptr,
        in_len,
        out_ptr,
        out_cap,
        &written,
        host_c_addr
    );
    if (out_len) *out_len = written;
    return rc;
}

int32_t bp_aot_bridge_last_error(uint8_t *out_ptr, size_t out_cap, uint64_t *out_len) {
    size_t n = strlen(g_last_err);
    if (n > out_cap) n = out_cap;
    if (out_ptr && n > 0) {
        memcpy(out_ptr, g_last_err, n);
    }
    if (out_len) *out_len = (uint64_t)n;
    return 0;
}
