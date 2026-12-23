/* Thin C11 Ogg Vorbis PCM decoder shim (powered by public-domain stb_vorbis v1.25)
 * + cross-platform peak RSS query for OpenARK Blood Client (Slice 6).
 * Decodes real cooked UE 4.5 / ARK USoundWave embedded OggS streams directly into
 * 16-bit signed PCM samples without any external runtime dependencies or audio output. */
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

static void write_u32_le(uint8_t *p, uint32_t v) {
    p[0] = (uint8_t)(v & 0xFFu);
    p[1] = (uint8_t)((v >> 8u) & 0xFFu);
    p[2] = (uint8_t)((v >> 16u) & 0xFFu);
    p[3] = (uint8_t)((v >> 24u) & 0xFFu);
}

static void write_u64_le(uint8_t *p, uint64_t v) {
    for (int i = 0; i < 8; i++) {
        p[i] = (uint8_t)((v >> (uint32_t)(i * 8)) & 0xFFu);
    }
}

/* Decodes an Ogg Vorbis stream from memory into full 16-bit PCM, computes exact
 * waveform statistics, and writes a 48-byte little-endian summary into `out_stats`:
 *   [0..4)   sample_rate (u32)
 *   [4..8)   channels (u32)
 *   [8..16)  decoded_frames (u64)
 *   [16..24) total_samples (u64)
 *   [24..28) peak_abs (u32, 0..32768)
 *   [28..32) rms_x10000 (u32, 0..10000)
 *   [32..40) zero_crossings (u64, channel 0)
 *   [40..48) pcm_fnv1a (u64)
 * Returns 0 on success, negative error code on failure. */
int32_t ark_vorbis_decode_stats(
    const uint8_t *ogg,
    size_t ogg_len,
    uint8_t *out_stats,
    size_t out_len
) {
    if (!ogg || ogg_len < 32u || !out_stats || out_len < 48u) return -1;
    if (ogg_len > 0x7FFFFFFFu) return -2;

    int channels = 0;
    int sample_rate = 0;
    short *pcm = NULL;
    int frames = stb_vorbis_decode_memory(ogg, (int)ogg_len, &channels, &sample_rate, &pcm);
    if (frames <= 0 || !pcm || channels <= 0 || sample_rate <= 0) {
        if (pcm) free(pcm);
        return -3;
    }

    uint64_t uframes = (uint64_t)frames;
    uint64_t uch = (uint64_t)channels;
    uint64_t total_samples = uframes * uch;

    uint32_t peak_abs = 0u;
    double sum_sq = 0.0;
    uint64_t zero_crossings = 0u;
    uint64_t fnv = 14695981039346656037ULL;
    int prev_ch0 = 0;

    for (uint64_t f = 0; f < uframes; f++) {
        for (uint64_t c = 0; c < uch; c++) {
            int32_t s = (int32_t)pcm[f * uch + c];
            uint32_t a = (uint32_t)(s < 0 ? -s : s);
            if (a > peak_abs) peak_abs = a;
            double sn = (double)s / 32768.0;
            sum_sq += sn * sn;

            uint16_t u16 = (uint16_t)(int16_t)s;
            fnv ^= (uint64_t)(u16 & 0xFFu);
            fnv *= 1099511628211ULL;
            fnv ^= (uint64_t)((u16 >> 8u) & 0xFFu);
            fnv *= 1099511628211ULL;

            if (c == 0u) {
                if (f > 0u && ((prev_ch0 < 0 && s >= 0) || (prev_ch0 >= 0 && s < 0))) {
                    zero_crossings++;
                }
                prev_ch0 = s;
            }
        }
    }

    free(pcm);

    double rms = total_samples > 0u ? sqrt(sum_sq / (double)total_samples) : 0.0;
    uint32_t rms_x10000 = (uint32_t)(rms * 10000.0 + 0.5);
    if (rms_x10000 > 10000u) rms_x10000 = 10000u;

    write_u32_le(out_stats + 0, (uint32_t)sample_rate);
    write_u32_le(out_stats + 4, (uint32_t)channels);
    write_u64_le(out_stats + 8, uframes);
    write_u64_le(out_stats + 16, total_samples);
    write_u32_le(out_stats + 24, peak_abs);
    write_u32_le(out_stats + 28, rms_x10000);
    write_u64_le(out_stats + 32, zero_crossings);
    write_u64_le(out_stats + 40, fnv);
    return 0;
}

/* Decodes an Ogg Vorbis stream into caller-provided `out_pcm` (little-endian signed 16-bit
 * interleaved PCM, capped at `out_cap` bytes) and writes 16 bytes of metadata into `out_meta`:
 *   [0..4)   sample_rate (u32)
 *   [4..8)   channels (u32)
 *   [8..12)  frames_written (u32)
 *   [12..16) total_frames (u32)
 * Returns 0 on success, negative error code on failure. */
int32_t ark_vorbis_decode_pcm16(
    const uint8_t *ogg,
    size_t ogg_len,
    uint8_t *out_pcm,
    size_t out_cap,
    uint8_t *out_meta,
    size_t meta_len
) {
    if (!ogg || ogg_len < 32u || !out_meta || meta_len < 16u) return -1;
    if (ogg_len > 0x7FFFFFFFu) return -2;

    int channels = 0;
    int sample_rate = 0;
    short *pcm = NULL;
    int frames = stb_vorbis_decode_memory(ogg, (int)ogg_len, &channels, &sample_rate, &pcm);
    if (frames <= 0 || !pcm || channels <= 0 || sample_rate <= 0) {
        if (pcm) free(pcm);
        return -3;
    }

    size_t frame_bytes = (size_t)channels * 2u;
    size_t max_frames = (out_pcm && frame_bytes > 0u) ? (out_cap / frame_bytes) : 0u;
    size_t write_frames = (size_t)frames < max_frames ? (size_t)frames : max_frames;

    if (out_pcm && write_frames > 0u) {
        size_t total_s = write_frames * (size_t)channels;
        for (size_t i = 0; i < total_s; i++) {
            uint16_t u16 = (uint16_t)pcm[i];
            out_pcm[i * 2u] = (uint8_t)(u16 & 0xFFu);
            out_pcm[i * 2u + 1u] = (uint8_t)((u16 >> 8u) & 0xFFu);
        }
    }

    free(pcm);

    write_u32_le(out_meta + 0, (uint32_t)sample_rate);
    write_u32_le(out_meta + 4, (uint32_t)channels);
    write_u32_le(out_meta + 8, (uint32_t)write_frames);
    write_u32_le(out_meta + 12, (uint32_t)frames);
    return 0;
}

/* Returns current process peak resident set size (working set peak on Windows, ru_maxrss on Linux) in bytes. */
uint64_t ark_process_peak_rss_bytes(void) {
#ifdef _WIN32
    typedef struct {
        DWORD cb;
        DWORD PageFaultCount;
        SIZE_T PeakWorkingSetSize;
        SIZE_T WorkingSetSize;
        SIZE_T QuotaPeakPagedPoolUsage;
        SIZE_T QuotaPagedPoolUsage;
        SIZE_T QuotaPeakNonPagedPoolUsage;
        SIZE_T QuotaNonPagedPoolUsage;
        SIZE_T PagefileUsage;
        SIZE_T PeakPagefileUsage;
    } ArkPmc;
    typedef BOOL (WINAPI *ProcGetPmi)(HANDLE, ArkPmc *, DWORD);
    HMODULE k32 = GetModuleHandleA("kernel32.dll");
    ProcGetPmi fn = k32 ? (ProcGetPmi)GetProcAddress(k32, "K32GetProcessMemoryInfo") : NULL;
    if (!fn) {
        HMODULE ps = LoadLibraryA("psapi.dll");
        if (ps) fn = (ProcGetPmi)GetProcAddress(ps, "GetProcessMemoryInfo");
    }
    if (fn) {
        ArkPmc pmc;
        memset(&pmc, 0, sizeof(pmc));
        pmc.cb = (DWORD)sizeof(pmc);
        if (fn(GetCurrentProcess(), &pmc, pmc.cb)) {
            return (uint64_t)pmc.PeakWorkingSetSize;
        }
    }
    return 0ULL;
#else
    struct rusage ru;
    if (getrusage(RUSAGE_SELF, &ru) == 0) {
        return (uint64_t)ru.ru_maxrss * 1024ULL;
    }
    return 0ULL;
#endif
}
