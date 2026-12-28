/* How much memory the program took. */
#include <stdint.h>
#include <stddef.h>
#include <string.h>
#ifdef _WIN32
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#else
#include <sys/resource.h>
#endif

uint64_t ark_process_peak_rss_bytes(void) {
#ifdef _WIN32
    typedef struct { DWORD cb, pf; SIZE_T peak_ws, ws, qpp, qp, qpnp, qnp, pfu, ppfu; } ArkPmc;
    typedef BOOL (WINAPI *ProcGetPmi)(HANDLE, ArkPmc *, DWORD);
    HMODULE k32 = GetModuleHandleA("kernel32.dll");
    ProcGetPmi fn = k32 ? (ProcGetPmi)GetProcAddress(k32, "K32GetProcessMemoryInfo") : NULL;
    if (!fn) { HMODULE ps = LoadLibraryA("psapi.dll"); if (ps) fn = (ProcGetPmi)GetProcAddress(ps, "GetProcessMemoryInfo"); }
    if (fn) { ArkPmc pmc; memset(&pmc, 0, sizeof(pmc)); pmc.cb = (DWORD)sizeof(pmc); if (fn(GetCurrentProcess(), &pmc, pmc.cb)) return (uint64_t)pmc.peak_ws; }
    return 0ULL;
#else
    struct rusage ru;
    return getrusage(RUSAGE_SELF, &ru) == 0 ? (uint64_t)ru.ru_maxrss * 1024ULL : 0ULL;
#endif
}
