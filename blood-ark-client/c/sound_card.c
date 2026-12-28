/* The sound card, and how much memory the program took. */
#include <stdint.h>
#include <stddef.h>
#include <stdlib.h>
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

/* @derived FXAudio2SoundSource::Play */
int32_t ark_audio_play_wav(const uint8_t *wav, size_t wav_len) {
    if (!wav || wav_len <= 44u || wav_len > 8u * 1024u * 1024u) return -1;
#ifdef _WIN32
    typedef BOOL (WINAPI *ProcPlaySoundA)(LPCSTR, HMODULE, DWORD);
    static ProcPlaySoundA s_play = NULL; static uint8_t *s_buf = NULL; static size_t s_cap = 0u;
    if (!s_play) { HMODULE mm = LoadLibraryA("winmm.dll"); if (mm) s_play = (ProcPlaySoundA)GetProcAddress(mm, "PlaySoundA"); }
    if (!s_play) return -2;
    if (wav_len > s_cap) { uint8_t *nb = (uint8_t *)realloc(s_buf, wav_len); if (!nb) return -3; s_buf = nb; s_cap = wav_len; }
    s_play(NULL, NULL, 0u); memcpy(s_buf, wav, wav_len);
    return s_play((LPCSTR)s_buf, NULL, 0x0005u) ? 0 : -4;
#else
    (void)wav; (void)wav_len; return 0;
#endif
}
