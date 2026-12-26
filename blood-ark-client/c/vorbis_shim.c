/* Thin C11 Ogg Vorbis PCM decoder shim (stb_vorbis) + cross-platform peak RSS query. */
#include <stdint.h>
#include <stddef.h>
#include <stdlib.h>
#include <string.h>
#include <math.h>
#ifdef _WIN32
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#else
#include <sys/resource.h>
#endif
#define STB_VORBIS_NO_STDIO
#define STB_VORBIS_NO_PUSHDATA_API
#if defined(__clang__)
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wunused-function"
#pragma clang diagnostic ignored "-Wunused-variable"
#pragma clang diagnostic ignored "-Wunused-parameter"
#pragma clang diagnostic ignored "-Wsign-compare"
#pragma clang diagnostic ignored "-Wmissing-field-initializers"
#pragma clang diagnostic ignored "-Wmaybe-uninitialized"
#pragma clang diagnostic ignored "-Wunknown-warning-option"
#pragma clang diagnostic ignored "-Wshadow"
#elif defined(__GNUC__)
#pragma GCC diagnostic push
#pragma GCC diagnostic ignored "-Wunused-function"
#pragma GCC diagnostic ignored "-Wunused-variable"
#pragma GCC diagnostic ignored "-Wunused-parameter"
#pragma GCC diagnostic ignored "-Wsign-compare"
#pragma GCC diagnostic ignored "-Wmissing-field-initializers"
#pragma GCC diagnostic ignored "-Wmaybe-uninitialized"
#endif
#include "stb_vorbis.c"
#if defined(__clang__)
#pragma clang diagnostic pop
#elif defined(__GNUC__)
#pragma GCC diagnostic pop
#endif

static void write_u32_le(uint8_t *p, uint32_t v) { memcpy(p, &v, 4u); }
static void write_u64_le(uint8_t *p, uint64_t v) { memcpy(p, &v, 8u); }

int32_t ark_vorbis_decode_stats(const uint8_t *ogg, size_t ogg_len, uint8_t *out_stats, size_t out_len) {
    if (!ogg || ogg_len < 32u || !out_stats || out_len < 48u) return -1;
    if (ogg_len > 0x7FFFFFFFu) return -2;
    int ch = 0, sr = 0; short *pcm = NULL;
    int frames = stb_vorbis_decode_memory(ogg, (int)ogg_len, &ch, &sr, &pcm);
    if (frames <= 0 || !pcm || ch <= 0 || sr <= 0) { if (pcm) free(pcm); return -3; }
    uint64_t uframes = (uint64_t)frames, uch = (uint64_t)ch, total = uframes * uch;
    uint32_t peak_abs = 0u; double sum_sq = 0.0; uint64_t zc = 0u, fnv = 14695981039346656037ULL; int prev0 = 0;
    for (uint64_t f = 0; f < uframes; f++) {
        for (uint64_t c = 0; c < uch; c++) {
            int32_t s = (int32_t)pcm[f * uch + c];
            uint32_t a = (uint32_t)(s < 0 ? -s : s);
            if (a > peak_abs) peak_abs = a;
            double sn = (double)s / 32768.0; sum_sq += sn * sn;
            uint16_t u16 = (uint16_t)(int16_t)s;
            fnv = (fnv ^ (uint64_t)(u16 & 0xFFu)) * 1099511628211ULL;
            fnv = (fnv ^ (uint64_t)((u16 >> 8u) & 0xFFu)) * 1099511628211ULL;
            if (c == 0u) { if (f > 0u && ((prev0 < 0 && s >= 0) || (prev0 >= 0 && s < 0))) zc++; prev0 = s; }
        }
    }
    free(pcm);
    uint32_t rms = (uint32_t)((total > 0u ? sqrt(sum_sq / (double)total) : 0.0) * 10000.0 + 0.5);
    if (rms > 10000u) rms = 10000u;
    write_u32_le(out_stats + 0, (uint32_t)sr); write_u32_le(out_stats + 4, (uint32_t)ch);
    write_u64_le(out_stats + 8, uframes); write_u64_le(out_stats + 16, total);
    write_u32_le(out_stats + 24, peak_abs); write_u32_le(out_stats + 28, rms);
    write_u64_le(out_stats + 32, zc); write_u64_le(out_stats + 40, fnv);
    return 0;
}

int32_t ark_vorbis_decode_pcm16(const uint8_t *ogg, size_t ogg_len, uint8_t *out_pcm, size_t out_cap, uint8_t *out_meta, size_t meta_len) {
    if (!ogg || ogg_len < 32u || !out_meta || meta_len < 16u) return -1;
    if (ogg_len > 0x7FFFFFFFu) return -2;
    int ch = 0, sr = 0; short *pcm = NULL;
    int frames = stb_vorbis_decode_memory(ogg, (int)ogg_len, &ch, &sr, &pcm);
    if (frames <= 0 || !pcm || ch <= 0 || sr <= 0) { if (pcm) free(pcm); return -3; }
    size_t fb = (size_t)ch * 2u, mf = (out_pcm && fb > 0u) ? (out_cap / fb) : 0u;
    size_t wf = (size_t)frames < mf ? (size_t)frames : mf;
    if (out_pcm && wf > 0u) memcpy(out_pcm, pcm, wf * fb);
    free(pcm);
    write_u32_le(out_meta + 0, (uint32_t)sr); write_u32_le(out_meta + 4, (uint32_t)ch);
    write_u32_le(out_meta + 8, (uint32_t)wf); write_u32_le(out_meta + 12, (uint32_t)frames);
    return 0;
}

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
    static ProcPlaySoundA s_play = NULL;
    static uint8_t *s_buf = NULL;
    static size_t s_cap = 0u;
    if (!s_play) {
        HMODULE mm = LoadLibraryA("winmm.dll");
        if (mm) s_play = (ProcPlaySoundA)GetProcAddress(mm, "PlaySoundA");
    }
    if (!s_play) return -2;
    if (wav_len > s_cap) {
        uint8_t *nb = (uint8_t *)realloc(s_buf, wav_len);
        if (!nb) return -3;
        s_buf = nb; s_cap = wav_len;
    }
    s_play(NULL, NULL, 0u);
    memcpy(s_buf, wav, wav_len);
    return s_play((LPCSTR)s_buf, NULL, 0x0004u | 0x0001u) ? 0 : -4;
#else
    (void)wav; (void)wav_len;
    return 0;
#endif
}
