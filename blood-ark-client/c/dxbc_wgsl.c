/* Runtime UE 4.5 DXBC (Shader Model 4/5) -> WGSL transpiler and cache extractor.
 * Mechanical instruction-level translator mirroring ark-render/crates/dxbc/src/decode.rs.
 * Contains zero hand-authored lighting, material, sky, water, or UI shader math. */
#include "dxbc_wgsl.h"

#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#ifdef _WIN32
#include <direct.h>
#define DXBC_MKDIR(p) _mkdir(p)
#else
#include <sys/stat.h>
#define DXBC_MKDIR(p) mkdir((p), 0755)
#endif

/* ---- Dynamic string builder ---- */

typedef struct StrBuf {
    char *data;
    size_t len;
    size_t cap;
    int oom;
} StrBuf;

static void sb_free(StrBuf *sb) {
    free(sb->data);
    sb->data = NULL;
    sb->len = 0;
    sb->cap = 0;
}

static int sb_reserve(StrBuf *sb, size_t extra) {
    if (sb->oom) return 0;
    if (sb->len + extra + 1 <= sb->cap) return 1;
    size_t ncap = sb->cap ? sb->cap * 2 : 1024;
    while (ncap < sb->len + extra + 1) ncap *= 2;
    char *nd = (char *)realloc(sb->data, ncap);
    if (!nd) {
        sb->oom = 1;
        return 0;
    }
    sb->data = nd;
    sb->cap = ncap;
    return 1;
}

static void sb_append(StrBuf *sb, const char *s) {
    if (!s || sb->oom) return;
    size_t n = strlen(s);
    if (!sb_reserve(sb, n)) return;
    memcpy(sb->data + sb->len, s, n);
    sb->len += n;
    sb->data[sb->len] = '\0';
}

static void sb_printf(StrBuf *sb, const char *fmt, ...) {
    if (sb->oom) return;
    va_list ap, ap2;
    va_start(ap, fmt);
    va_copy(ap2, ap);
    int need = vsnprintf(NULL, 0, fmt, ap);
    va_end(ap);
    if (need < 0) {
        va_end(ap2);
        return;
    }
    if (!sb_reserve(sb, (size_t)need)) {
        va_end(ap2);
        return;
    }
    vsnprintf(sb->data + sb->len, (size_t)need + 1, fmt, ap2);
    sb->len += (size_t)need;
    va_end(ap2);
}

static void set_err(char *err, size_t cap, const char *fmt, ...) {
    if (!err || cap == 0) return;
    va_list ap;
    va_start(ap, fmt);
    vsnprintf(err, cap, fmt, ap);
    va_end(ap);
}

/* ---- Binary helpers ---- */

static uint32_t u32_le(const uint8_t *p) {
    return (uint32_t)p[0] | ((uint32_t)p[1] << 8) | ((uint32_t)p[2] << 16) | ((uint32_t)p[3] << 24);
}

static float bits_to_f32(uint32_t b) {
    float f = 0.0f;
    memcpy(&f, &b, sizeof(f));
    return f;
}

static uint8_t *read_whole_file(const char *path, size_t *out_len) {
    FILE *fp = fopen(path, "rb");
    if (!fp) return NULL;
    if (fseek(fp, 0, SEEK_END) != 0) {
        fclose(fp);
        return NULL;
    }
    long sz = ftell(fp);
    if (sz <= 0 || sz > 256L * 1024L * 1024L) {
        fclose(fp);
        return NULL;
    }
    if (fseek(fp, 0, SEEK_SET) != 0) {
        fclose(fp);
        return NULL;
    }
    uint8_t *buf = (uint8_t *)malloc((size_t)sz);
    if (!buf) {
        fclose(fp);
        return NULL;
    }
    size_t got = fread(buf, 1, (size_t)sz, fp);
    fclose(fp);
    if (got != (size_t)sz) {
        free(buf);
        return NULL;
    }
    *out_len = (size_t)sz;
    return buf;
}

/* ---- Read-only ARK install discovery ---- */

static int file_readable(const char *path) {
    FILE *fp = fopen(path, "rb");
    if (!fp) return 0;
    fclose(fp);
    return 1;
}

int ark_dxbc_find_ark_root(char *out_buf, size_t out_cap) {
    if (!out_buf || out_cap < 16) return -1;
    const char *env_dir = getenv("ARK_DIR");
    const char *cands[] = {
        env_dir,
        "C:/Program Files (x86)/Steam/steamapps/common/ARK (Stream)",
        "C:/Program Files (x86)/Steam/steamapps/common/ARK",
        "D:/SteamLibrary/steamapps/common/ARK",
        "D:/SteamLibrary/steamapps/common/ARK (Stream)",
        NULL
    };
    char probe[1024];
    for (int i = 0; i < 5; i++) {
        if (!cands[i] || !cands[i][0]) continue;
        snprintf(probe, sizeof(probe), "%s/Engine/GlobalShaderCache-PCD3D_SM5.bin", cands[i]);
        if (file_readable(probe)) {
            snprintf(out_buf, out_cap, "%s", cands[i]);
            return 0;
        }
    }
    return -2;
}

/* ---- DXBC container ---- */

int ark_dxbc_container_len(const uint8_t *buf, size_t len, size_t *out_total) {
    if (!buf || len < 32) return 0;
    if (memcmp(buf, "DXBC", 4) != 0) return 0;
    if (u32_le(buf + 20) != 1u) return 0;
    uint32_t total = u32_le(buf + 24);
    if (total < 32u || (size_t)total > len) return 0;
    if (out_total) *out_total = (size_t)total;
    return 1;
}

static const uint8_t *find_chunk(const uint8_t *dxbc, size_t dxbc_len, const char fourcc[4], size_t *out_size) {
    if (dxbc_len < 32) return NULL;
    uint32_t n = u32_le(dxbc + 28);
    if (n > 64u) n = 64u;
    if (32u + (size_t)n * 4u > dxbc_len) return NULL;
    for (uint32_t i = 0; i < n; i++) {
        uint32_t off = u32_le(dxbc + 32u + i * 4u);
        if ((size_t)off + 8u > dxbc_len) return NULL;
        if (memcmp(dxbc + off, fourcc, 4) == 0) {
            uint32_t sz = u32_le(dxbc + off + 4u);
            if ((size_t)off + 8u + (size_t)sz > dxbc_len) return NULL;
            *out_size = (size_t)sz;
            return dxbc + off + 8u;
        }
    }
    return NULL;
}

static char g_gsc_cached_path[1280] = {0};
static uint8_t *g_gsc_cached_buf = NULL;
static size_t g_gsc_cached_len = 0;

/* @derived FShaderCache::InitRHI / Engine/GlobalShaderCache-PCD3D_SM5.bin (ShooterGame.pdb) */
static const uint8_t *get_cached_global_cache(const char *cache_path, size_t *out_len) {
    if (!cache_path || !out_len) return NULL;
    if (g_gsc_cached_buf && g_gsc_cached_len > 0 && strcmp(g_gsc_cached_path, cache_path) == 0) {
        *out_len = g_gsc_cached_len;
        return g_gsc_cached_buf;
    }
    size_t fsz = 0;
    uint8_t *buf = read_whole_file(cache_path, &fsz);
    if (!buf) return NULL;
    free(g_gsc_cached_buf);
    g_gsc_cached_buf = buf;
    g_gsc_cached_len = fsz;
    snprintf(g_gsc_cached_path, sizeof(g_gsc_cached_path), "%s", cache_path);
    *out_len = fsz;
    return g_gsc_cached_buf;
}

/* @derived FPlatformFileManager::FileSize (ShooterGame.pdb) */
static uint64_t get_file_size_u64(const char *path) {
    FILE *fp = fopen(path, "rb");
    if (!fp) return 0;
    if (fseek(fp, 0, SEEK_END) != 0) { fclose(fp); return 0; }
    long sz = ftell(fp);
    fclose(fp);
    return (sz > 0) ? (uint64_t)sz : 0;
}

/* @derived FDerivedDataCacheInterface / Engine/GlobalShaderCache-PCD3D_SM5.bin (ShooterGame.pdb) */
static int build_dxbc_disk_cache_path(const char *cache_path, const char *shader_name, char *out_path, size_t out_cap) {
    uint64_t gsc_sz = get_file_size_u64(cache_path);
    if (gsc_sz == 0) return -1;
    char dir1[1024] = {0}, dir2[1024] = {0};
#ifdef _WIN32
    const char *la = getenv("LOCALAPPDATA");
    if (!la || !la[0]) return -1;
    snprintf(dir1, sizeof(dir1), "%s\\OpenARK", la);
    snprintf(dir2, sizeof(dir2), "%s\\OpenARK\\cache", la);
    DXBC_MKDIR(dir1); DXBC_MKDIR(dir2);
#else
    const char *home = getenv("HOME");
    if (!home || !home[0]) return -1;
    snprintf(dir1, sizeof(dir1), "%s/.cache/openark", home);
    snprintf(dir2, sizeof(dir2), "%s/.cache/openark/dxbc", home);
    DXBC_MKDIR(dir1); DXBC_MKDIR(dir2);
#endif
    char safe[128];
    size_t si = 0;
    for (size_t i = 0; shader_name[i] && si + 1 < sizeof(safe); i++) {
        char ch = shader_name[i];
        if ((ch >= 'a' && ch <= 'z') || (ch >= 'A' && ch <= 'Z') || (ch >= '0' && ch <= '9') || ch == '_' || ch == '-') {
            safe[si++] = ch;
        } else {
            safe[si++] = '_';
        }
    }
    safe[si] = '\0';
#ifdef _WIN32
    snprintf(out_path, out_cap, "%s\\gsc_%llu_%s.dxbc", dir2, (unsigned long long)gsc_sz, safe);
#else
    snprintf(out_path, out_cap, "%s/gsc_%llu_%s.dxbc", dir2, (unsigned long long)gsc_sz, safe);
#endif
    return 0;
}

int ark_dxbc_find_in_global_cache(
    const char *cache_path,
    const char *shader_name,
    uint8_t **out_dxbc,
    size_t *out_len
) {
    if (!cache_path || !shader_name || !out_dxbc || !out_len) return -1;
    *out_dxbc = NULL;
    *out_len = 0;
    char dcache[1280] = {0};
    int have_dcache = (build_dxbc_disk_cache_path(cache_path, shader_name, dcache, sizeof(dcache)) == 0);
    if (have_dcache) {
        size_t clen = 0;
        uint8_t *cbuf = read_whole_file(dcache, &clen);
        if (cbuf) {
            size_t tot = 0;
            if (ark_dxbc_container_len(cbuf, clen, &tot) && tot == clen) {
                *out_dxbc = cbuf;
                *out_len = clen;
                return 0;
            }
            free(cbuf);
        }
    }
    size_t fsz = 0;
    const uint8_t *buf = get_cached_global_cache(cache_path, &fsz);
    if (!buf) return -2;
    size_t nlen = strlen(shader_name);
    if (nlen == 0 || nlen >= fsz) {
        return -3;
    }
    for (size_t i = 0; i + nlen < fsz; i++) {
        if (buf[i] == (uint8_t)shader_name[0] && memcmp(buf + i, shader_name, nlen) == 0 && !(buf[i + nlen] >= '0' && buf[i + nlen] <= '9')) {
            size_t search_end = i + nlen + 512u;
            if (search_end > fsz) search_end = fsz;
            for (size_t j = i + nlen; j + 32u <= search_end; j++) {
                size_t total = 0;
                if (buf[j] == 'D' && ark_dxbc_container_len(buf + j, fsz - j, &total)) {
                    uint8_t *copy = (uint8_t *)malloc(total);
                    if (!copy) {
                        return -4;
                    }
                    memcpy(copy, buf + j, total);
                    if (have_dcache) {
                        FILE *wf = fopen(dcache, "wb");
                        if (wf) {
                            fwrite(copy, 1, total, wf);
                            fclose(wf);
                        }
                    }
                    *out_dxbc = copy;
                    *out_len = total;
                    return 0;
                }
            }
        }
    }
    return -5;
}

int ark_dxbc_find_in_uasset(
    const char *uasset_path,
    int want_stage,
    uint32_t min_cbs,
    uint32_t min_tex,
    uint32_t min_shex,
    uint32_t max_shex,
    uint32_t match_index,
    uint8_t **out_dxbc,
    size_t *out_len
) {
    if (!uasset_path || !out_dxbc || !out_len) return -1;
    *out_dxbc = NULL;
    *out_len = 0;
    size_t fsz = 0;
    uint8_t *buf = read_whole_file(uasset_path, &fsz);
    if (!buf) return -2;
    uint32_t seen = 0;
    for (size_t i = 0; i + 32u <= fsz; i++) {
        if (buf[i] != 'D') continue;
        size_t total = 0;
        if (!ark_dxbc_container_len(buf + i, fsz - i, &total)) continue;
        size_t sh_sz = 0;
        const uint8_t *sh = find_chunk(buf + i, total, "SHEX", &sh_sz);
        if (!sh) sh = find_chunk(buf + i, total, "SHDR", &sh_sz);
        if (!sh || sh_sz < 8u) continue;
        uint32_t ver = u32_le(sh);
        int stage = (int)((ver >> 16) & 0xffffu);
        if (want_stage >= 0 && stage != want_stage) continue;
        if (min_shex > 0 && sh_sz < (size_t)min_shex) continue;
        if (max_shex > 0 && sh_sz > (size_t)max_shex) continue;
        if (min_cbs > 0 || min_tex > 0) {
            ArkDxbcInfo info;
            if (ark_dxbc_inspect(buf + i, total, &info) != 0) continue;
            uint32_t nc = 0, nt = 0;
            for (int b = 0; b < 16; b++) if (info.cb_mask & (1u << b)) nc++;
            for (int b = 0; b < 64; b++) if (info.tex_mask & (1ULL << b)) nt++;
            if (nc < min_cbs || nt < min_tex) continue;
        }
        if (seen == match_index) {
            uint8_t *copy = (uint8_t *)malloc(total);
            if (!copy) {
                free(buf);
                return -4;
            }
            memcpy(copy, buf + i, total);
            free(buf);
            *out_dxbc = copy;
            *out_len = total;
            return 0;
        }
        seen++;
        i += total - 1u;
    }
    free(buf);
    return -5;
}

/* ---- Signature parsing ---- */

typedef struct SigElem {
    char name[48];
    uint32_t sem_idx;
    uint32_t sys_val;
    uint32_t comp_type; /* 1=uint, 2=sint, 3=float */
    uint32_t reg;
    uint8_t mask;
    uint8_t rw_mask;
} SigElem;

static uint32_t parse_sig(const uint8_t *chunk, size_t len, SigElem *out, uint32_t max_out) {
    if (!chunk || len < 8u) return 0;
    uint32_t cnt = u32_le(chunk);
    if (cnt > max_out) cnt = max_out;
    if (8u + (size_t)cnt * 24u > len) return 0;
    for (uint32_t i = 0; i < cnt; i++) {
        const uint8_t *e = chunk + 8u + (size_t)i * 24u;
        uint32_t noff = u32_le(e);
        memset(&out[i], 0, sizeof(out[i]));
        if ((size_t)noff < len) {
            size_t k = 0;
            while ((size_t)noff + k < len && chunk[noff + k] != 0 && k + 1 < sizeof(out[i].name)) {
                out[i].name[k] = (char)chunk[noff + k];
                k++;
            }
            out[i].name[k] = '\0';
        }
        out[i].sem_idx = u32_le(e + 4);
        out[i].sys_val = u32_le(e + 8);
        out[i].comp_type = u32_le(e + 12);
        out[i].reg = u32_le(e + 16);
        /* @derived D3D11_SIGNATURE_PARAMETER_DESC: 24-byte DXBC ISGN/OSGN entry layout
         * (mask at byte 20, rw_mask at byte 21; handle compact 24B layout when reg > 31). */
        out[i].mask = e[20];
        out[i].rw_mask = e[21];
        /* Some UE4.5 DXBC packs comp_type/reg in 24 bytes: verify bounds. */
        if (out[i].reg > 31u) {
            out[i].sys_val = u32_le(e + 4);
            out[i].comp_type = u32_le(e + 8);
            out[i].reg = u32_le(e + 12);
        }
    }
    return cnt;
}

/* ---- SM4/SM5 Operand Decoder ---- */

enum {
    COMP_NONE = 0,
    COMP_ONE = 1,
    COMP_MASK = 2,
    COMP_SWIZZLE = 3,
    COMP_SELECT = 4
};

enum {
    OTY_TEMP = 0,
    OTY_INPUT = 1,
    OTY_OUTPUT = 2,
    OTY_INDEXABLE_TEMP = 3,
    OTY_IMM32 = 4,
    OTY_IMM64 = 5,
    OTY_SAMPLER = 6,
    OTY_RESOURCE = 7,
    OTY_CB = 8,
    OTY_ICB = 9,
    OTY_PRIM_ID = 11,
    OTY_OUT_DEPTH = 12,
    OTY_NULL = 13,
    OTY_OUT_DEPTH_GE = 38,
    OTY_OUT_DEPTH_LE = 39
};

enum {
    MOD_NONE = 0,
    MOD_NEG = 1,
    MOD_ABS = 2,
    MOD_ABS_NEG = 3
};

typedef struct DecIndex {
    uint32_t rep; /* 0=imm, 2=rel, 3=imm+rel */
    uint32_t imm;
    int has_rel;
    uint32_t rel_ty;
    uint32_t rel_reg;
    uint8_t rel_sel;
} DecIndex;

typedef struct DecOp {
    uint32_t ty;
    uint32_t comp_kind;
    uint8_t mask;
    uint8_t swiz[4];
    uint8_t sel;
    uint8_t mod;
    uint32_t n_imm;
    uint32_t imm[4];
    uint32_t n_idx;
    DecIndex idx[3];
} DecOp;

static int decode_operand(const uint32_t *t, uint32_t len, uint32_t *at, DecOp *out) {
    if (*at >= len) return -1;
    memset(out, 0, sizeof(*out));
    uint32_t tok = t[(*at)++];
    uint32_t nc = tok & 3u;
    if (nc == 0u) {
        out->comp_kind = COMP_NONE;
    } else if (nc == 1u) {
        out->comp_kind = COMP_ONE;
        out->mask = 1u;
    } else if (nc == 2u) {
        uint32_t mode = (tok >> 2) & 3u;
        if (mode == 0u) {
            out->comp_kind = COMP_MASK;
            out->mask = (uint8_t)((tok >> 4) & 0xfu);
        } else if (mode == 1u) {
            out->comp_kind = COMP_SWIZZLE;
            out->swiz[0] = (uint8_t)((tok >> 4) & 3u);
            out->swiz[1] = (uint8_t)((tok >> 6) & 3u);
            out->swiz[2] = (uint8_t)((tok >> 8) & 3u);
            out->swiz[3] = (uint8_t)((tok >> 10) & 3u);
        } else if (mode == 2u) {
            out->comp_kind = COMP_SELECT;
            out->sel = (uint8_t)((tok >> 4) & 3u);
        } else {
            return -2;
        }
    } else {
        return -3;
    }
    out->ty = (tok >> 12) & 0xffu;
    uint32_t dims = (tok >> 20) & 3u;
    uint32_t ext = (tok >> 31) & 1u;
    while (ext) {
        if (*at >= len) return -4;
        uint32_t e = t[(*at)++];
        if ((e & 0x3fu) == 1u) {
            out->mod = (uint8_t)((e >> 6) & 0xffu);
        }
        ext = (e >> 31) & 1u;
    }
    if (out->ty == OTY_IMM32 || out->ty == OTY_IMM64) {
        uint32_t n = (out->comp_kind == COMP_ONE ? 1u : 4u) * (out->ty == OTY_IMM64 ? 2u : 1u);
        if (*at + n > len) return -5;
        out->n_imm = (n > 4u) ? 4u : n;
        for (uint32_t i = 0; i < n; i++) {
            uint32_t v = t[(*at)++];
            if (i < 4u) out->imm[i] = v;
        }
    }
    out->n_idx = dims > 3u ? 3u : dims;
    for (uint32_t d = 0; d < dims; d++) {
        uint32_t rep = (tok >> (22u + 3u * d)) & 7u;
        DecIndex di;
        memset(&di, 0, sizeof(di));
        di.rep = rep;
        if (rep == 0u) {
            if (*at >= len) return -6;
            di.imm = t[(*at)++];
        } else if (rep == 1u) {
            if (*at + 2u > len) return -7;
            uint32_t hi = t[(*at)++];
            uint32_t lo = t[(*at)++];
            if (hi != 0u) return -8;
            di.imm = lo;
            di.rep = 0u;
        } else if (rep == 2u || rep == 3u) {
            if (rep == 3u) {
                if (*at >= len) return -9;
                di.imm = t[(*at)++];
            }
            DecOp rel;
            if (decode_operand(t, len, at, &rel) != 0) return -10;
            di.has_rel = 1;
            di.rel_ty = rel.ty;
            di.rel_reg = (rel.n_idx > 0u) ? rel.idx[0].imm : 0u;
            di.rel_sel = (rel.comp_kind == COMP_SELECT) ? rel.sel : ((rel.comp_kind == COMP_SWIZZLE) ? rel.swiz[0] : 0u);
        } else {
            return -11;
        }
        if (d < 3u) out->idx[d] = di;
    }
    return 0;
}

static int is_decl_op(uint32_t op) {
    return (op >= 88u && op <= 106u) || (op >= 143u && op <= 162u) || op == 206u;
}

/* ---- SM4/SM5 Opcodes ---- */
enum {
    OP_ADD = 0, OP_AND = 1, OP_BREAK = 2, OP_BREAKC = 3, OP_CASE = 6, OP_CONTINUE = 7, OP_CONTINUEC = 8,
    OP_DEFAULT = 10, OP_DERIV_RTX = 11, OP_DERIV_RTY = 12, OP_DISCARD = 13, OP_DIV = 14, OP_DP2 = 15,
    OP_DP3 = 16, OP_DP4 = 17, OP_ELSE = 18, OP_ENDIF = 21, OP_ENDLOOP = 22, OP_ENDSWITCH = 23, OP_EQ = 24,
    OP_EXP = 25, OP_FRC = 26, OP_FTOI = 27, OP_FTOU = 28, OP_GE = 29, OP_IADD = 30,
    OP_IF = 31, OP_IEQ = 32, OP_IGE = 33, OP_ILT = 34, OP_IMAD = 35, OP_IMAX = 36,
    OP_IMIN = 37, OP_IMUL = 38, OP_INE = 39, OP_INEG = 40, OP_ISHL = 41, OP_ISHR = 42,
    OP_ITOF = 43, OP_LD = 45, OP_LOG = 47, OP_LOOP = 48, OP_LT = 49, OP_MAD = 50,
    OP_MIN = 51, OP_MAX = 52, OP_CUSTOMDATA = 53, OP_MOV = 54, OP_MOVC = 55, OP_MUL = 56,
    OP_NE = 57, OP_NOP = 58, OP_NOT = 59, OP_OR = 60, OP_RESINFO = 61, OP_RET = 62,
    OP_RETC = 63, OP_ROUND_NE = 64, OP_ROUND_NI = 65, OP_ROUND_PI = 66, OP_ROUND_Z = 67,
    OP_RSQ = 68, OP_SAMPLE = 69, OP_SAMPLE_C = 70, OP_SAMPLE_C_LZ = 71, OP_SAMPLE_L = 72,
    OP_SAMPLE_B = 74, OP_SQRT = 75, OP_SWITCH = 76, OP_SINCOS = 77, OP_ULT = 79, OP_UGE = 80, OP_UMAD = 82,
    OP_UMAX = 83, OP_UMIN = 84, OP_USHR = 85, OP_UTOF = 86, OP_XOR = 87,
    OP_DCL_RESOURCE = 88, OP_DCL_CB = 89, OP_DCL_SAMPLER = 90,
    OP_DCL_INPUT = 95, OP_DCL_INPUT_SGV = 96, OP_DCL_INPUT_SIV = 97,
    OP_DCL_INPUT_PS = 98, OP_DCL_INPUT_PS_SGV = 99, OP_DCL_INPUT_PS_SIV = 100,
    OP_DCL_OUTPUT = 101, OP_DCL_OUTPUT_SGV = 102, OP_DCL_OUTPUT_SIV = 103,
    OP_DCL_TEMPS = 104, OP_DCL_INDEXABLE_TEMP = 105, OP_DCL_GLOBAL_FLAGS = 106,
    OP_GATHER4 = 109,
    OP_DERIV_RTX_COARSE = 122, OP_DERIV_RTX_FINE = 123,
    OP_DERIV_RTY_COARSE = 124, OP_DERIV_RTY_FINE = 125, OP_RCP = 129, OP_BFI = 140
};

/* ---- Inspect ---- */

int ark_dxbc_inspect(const uint8_t *dxbc, size_t dxbc_len, ArkDxbcInfo *out_info) {
    if (!dxbc || !out_info) return -1;
    memset(out_info, 0, sizeof(*out_info));
    size_t total = 0;
    if (!ark_dxbc_container_len(dxbc, dxbc_len, &total)) return -2;
    out_info->dxbc_bytes = (uint32_t)total;

    size_t sh_sz = 0;
    const uint8_t *sh = find_chunk(dxbc, total, "SHEX", &sh_sz);
    if (!sh) sh = find_chunk(dxbc, total, "SHDR", &sh_sz);
    if (!sh || sh_sz < 8u) return -3;
    uint32_t ver = u32_le(sh);
    uint32_t nwords = u32_le(sh + 4);
    if (nwords * 4u > sh_sz) nwords = (uint32_t)(sh_sz / 4u);
    out_info->stage = (ver >> 16) & 0xffffu;
    out_info->major = (ver >> 4) & 0xfu;
    out_info->minor = ver & 0xfu;

    size_t is_sz = 0, os_sz = 0;
    const uint8_t *isgn = find_chunk(dxbc, total, "ISGN", &is_sz);
    const uint8_t *osgn = find_chunk(dxbc, total, "OSGN", &os_sz);
    SigElem tmp_sig[32];
    out_info->in_count = parse_sig(isgn, is_sz, tmp_sig, 32);
    out_info->out_count = parse_sig(osgn, os_sz, tmp_sig, 32);

    const uint32_t *toks = (const uint32_t *)(sh + 8);
    uint32_t tlen = (nwords > 2u) ? (nwords - 2u) : 0u;
    uint32_t pos = 0;
    while (pos < tlen) {
        uint32_t tok = toks[pos];
        uint32_t op = tok & 0x7ffu;
        if (op == OP_CUSTOMDATA) {
            if (pos + 1u >= tlen) break;
            uint32_t clen = toks[pos + 1u];
            if (clen == 0u || pos + clen > tlen) break;
            pos += clen;
            continue;
        }
        uint32_t ilen = (tok >> 24) & 0x7fu;
        if (ilen == 0u || pos + ilen > tlen) break;
        if (op == OP_DCL_CB && ilen >= 4u) {
            uint32_t at = 1;
            DecOp d;
            if (decode_operand(toks + pos, ilen, &at, &d) == 0 && d.n_idx >= 1u) {
                uint32_t slot = d.idx[0].imm;
                uint32_t sz = (d.n_idx >= 2u) ? d.idx[1].imm : 16u;
                if (slot < 16u) {
                    out_info->cb_mask |= (1u << slot);
                    out_info->cb_sizes[slot] = sz;
                }
            }
        } else if (op == OP_DCL_RESOURCE && ilen >= 3u) {
            uint32_t at = 1;
            DecOp d;
            if (decode_operand(toks + pos, ilen, &at, &d) == 0 && d.n_idx >= 1u && d.idx[0].imm < 64u) {
                out_info->tex_mask |= (1ULL << d.idx[0].imm);
            }
        } else if (op == OP_DCL_SAMPLER && ilen >= 3u) {
            uint32_t at = 1;
            DecOp d;
            if (decode_operand(toks + pos, ilen, &at, &d) == 0 && d.n_idx >= 1u && d.idx[0].imm < 16u) {
                out_info->samp_mask |= (1u << d.idx[0].imm);
            }
        } else if (op == OP_DCL_TEMPS && ilen >= 2u) {
            out_info->num_temps = toks[pos + 1u];
        } else if (!is_decl_op(op) && op != OP_NOP) {
            out_info->num_instrs++;
        }
        pos += ilen;
    }
    return 0;
}

/* ---- WGSL Emission ---- */

static char ch_of(uint32_t c) {
    static const char map[4] = {'x', 'y', 'z', 'w'};
    return map[c & 3u];
}

static uint32_t mask_count(uint8_t mask) {
    uint32_t n = 0;
    for (int i = 0; i < 4; i++) if (mask & (1u << i)) n++;
    return n ? n : 4u;
}

static void fmt_mask_suffix(uint8_t mask, char out[8]) {
    int k = 0;
    out[k++] = '.';
    for (int i = 0; i < 4; i++) if (mask & (1u << i)) out[k++] = ch_of((uint32_t)i);
    if (k == 1) { out[0] = '\0'; return; }
    out[k] = '\0';
}

static void fmt_swiz_for_mask(const DecOp *op, uint8_t dst_mask, char out[8]) {
    int k = 0;
    out[k++] = '.';
    for (int i = 0; i < 4; i++) {
        if (!(dst_mask & (1u << i))) continue;
        uint8_t c = 0;
        if (op->comp_kind == COMP_SWIZZLE) c = op->swiz[i];
        else if (op->comp_kind == COMP_SELECT) c = op->sel;
        else if (op->comp_kind == COMP_ONE) c = 0;
        else c = (uint8_t)i;
        out[k++] = ch_of(c);
    }
    out[k] = '\0';
}

static void emit_f32_lit(StrBuf *sb, uint32_t bits) {
    float f = bits_to_f32(bits);
    if (f != f) { sb_append(sb, "0.0"); return; }
    if (f > 3.4e38f) { sb_append(sb, "3.4e38"); return; }
    if (f < -3.4e38f) { sb_append(sb, "-3.4e38"); return; }
    char tmp[48];
    snprintf(tmp, sizeof(tmp), "%.9g", (double)f);
    if (!strchr(tmp, '.') && !strchr(tmp, 'e') && !strchr(tmp, 'E')) {
        strncat(tmp, ".0", sizeof(tmp) - strlen(tmp) - 1);
    }
    sb_append(sb, tmp);
}

static void emit_index_expr(StrBuf *sb, const DecIndex *ix) {
    if (!ix->has_rel) {
        sb_printf(sb, "%uu", ix->imm);
        return;
    }
    const char *base = (ix->rel_ty == OTY_INPUT) ? "v_in" : "r";
    sb_printf(sb, "(bitcast<u32>(%s%u.%c) + %uu)", base, ix->rel_reg, ch_of(ix->rel_sel), ix->imm);
}

static void fmt_vec_ctor_f(StrBuf *sb, const DecOp *op, uint8_t dst_mask, int as_int, int as_uint) {
    uint32_t nc = mask_count(dst_mask);
    int wrap_neg = (op->mod == MOD_NEG || op->mod == MOD_ABS_NEG);
    int wrap_abs = (op->mod == MOD_ABS || op->mod == MOD_ABS_NEG);

    if (as_int || as_uint) {
        const char *ct = as_int ? "i32" : "u32";
        if (op->ty == OTY_IMM32) {
            if (nc == 1u) {
                int i0 = 0;
                for (int i = 0; i < 4; i++) if (dst_mask & (1u << i)) { i0 = i; break; }
                uint32_t val = (op->comp_kind == COMP_ONE) ? op->imm[0] : op->imm[i0 & 3];
                if (as_int) sb_printf(sb, "%di", (int32_t)val);
                else sb_printf(sb, "%uu", val);
            } else {
                sb_printf(sb, "vec%u<%s>(", nc, ct);
                int first = 1;
                for (int i = 0; i < 4; i++) {
                    if (!(dst_mask & (1u << i))) continue;
                    if (!first) sb_append(sb, ", ");
                    first = 0;
                    uint32_t val = (op->comp_kind == COMP_ONE) ? op->imm[0] : op->imm[i & 3];
                    if (as_int) sb_printf(sb, "%di", (int32_t)val);
                    else sb_printf(sb, "%uu", val);
                }
                sb_append(sb, ")");
            }
            return;
        }
        if (nc == 1u) sb_printf(sb, "bitcast<%s>(", ct);
        else sb_printf(sb, "bitcast<vec%u<%s>>(", nc, ct);
        DecOp raw = *op;
        raw.mod = MOD_NONE;
        fmt_vec_ctor_f(sb, &raw, dst_mask, 0, 0);
        sb_append(sb, ")");
        return;
    }

    if (wrap_neg) sb_append(sb, "(-");
    if (wrap_abs) sb_append(sb, "abs(");

    char sw[8];
    fmt_swiz_for_mask(op, dst_mask, sw);

    switch (op->ty) {
        case OTY_TEMP:
            sb_printf(sb, "r%u%s", op->idx[0].imm, sw);
            break;
        case OTY_INPUT:
            sb_printf(sb, "v_in%u%s", op->idx[0].imm, sw);
            break;
        case OTY_OUTPUT:
            sb_printf(sb, "v_out%u%s", op->idx[0].imm, sw);
            break;
        case OTY_CB:
            sb_printf(sb, "cb%u[", op->idx[0].imm);
            emit_index_expr(sb, &op->idx[1]);
            sb_printf(sb, "]%s", sw);
            break;
        case OTY_IMM32:
            if (nc == 1u) {
                int i0 = 0;
                for (int i = 0; i < 4; i++) if (dst_mask & (1u << i)) { i0 = i; break; }
                uint32_t val = (op->comp_kind == COMP_ONE) ? op->imm[0] : op->imm[i0 & 3];
                emit_f32_lit(sb, val);
            } else {
                sb_printf(sb, "vec%u<f32>(", nc);
                int first = 1;
                for (int i = 0; i < 4; i++) {
                    if (!(dst_mask & (1u << i))) continue;
                    if (!first) sb_append(sb, ", ");
                    first = 0;
                    uint32_t val = (op->comp_kind == COMP_ONE) ? op->imm[0] : op->imm[i & 3];
                    emit_f32_lit(sb, val);
                }
                sb_append(sb, ")");
            }
            break;
        case OTY_INDEXABLE_TEMP:
            sb_printf(sb, "x%u[", op->idx[0].imm);
            emit_index_expr(sb, &op->idx[1]);
            sb_printf(sb, "]%s", sw);
            break;
        case OTY_OUT_DEPTH: sb_append(sb, "out_depth"); break;
        case 32: sb_printf(sb, "v_cs_tid%s", sw); break;
        case 33: sb_printf(sb, "v_cs_gid%s", sw); break;
        case 34: sb_printf(sb, "v_cs_lid%s", sw); break;
        case 36: sb_printf(sb, "v_cs_flat%s", sw); break;
        default:
            sb_append(sb, (nc == 1u) ? "0.0" : (nc == 2u ? "vec2<f32>(0.0)" : (nc == 3u ? "vec3<f32>(0.0)" : "vec4<f32>(0.0)")));
            break;
    }

    if (wrap_abs) sb_append(sb, ")");
    if (wrap_neg) sb_append(sb, ")");
}

static uint8_t dst_mask_of(const DecOp *dst) {
    if (dst->ty == OTY_OUT_DEPTH || dst->ty == OTY_OUT_DEPTH_GE || dst->ty == OTY_OUT_DEPTH_LE) return 1u;
    if (dst->comp_kind == COMP_MASK && dst->mask) return dst->mask;
    if (dst->comp_kind == COMP_ONE) return 1u;
    return 0xfu;
}

static void emit_dst_base(StrBuf *sb, const DecOp *dst) {
    if (dst->ty == OTY_OUT_DEPTH || dst->ty == OTY_OUT_DEPTH_GE || dst->ty == OTY_OUT_DEPTH_LE) {
        sb_append(sb, "out_depth");
        return;
    }
    if (dst->ty == OTY_TEMP) sb_printf(sb, "r%u", dst->idx[0].imm);
    else if (dst->ty == OTY_OUTPUT) sb_printf(sb, "v_out%u", dst->idx[0].imm);
    else if (dst->ty == OTY_INDEXABLE_TEMP) {
        sb_printf(sb, "x%u[", dst->idx[0].imm);
        emit_index_expr(sb, &dst->idx[1]);
        sb_append(sb, "]");
    } else {
        sb_append(sb, "dummy_sink");
    }
}

static void emit_dst_lhs(StrBuf *sb, const DecOp *dst) {
    if (dst->ty == OTY_OUT_DEPTH || dst->ty == OTY_OUT_DEPTH_GE || dst->ty == OTY_OUT_DEPTH_LE) {
        sb_append(sb, "out_depth");
        return;
    }
    uint8_t m = dst_mask_of(dst);
    emit_dst_base(sb, dst);
    if (m == 0xfu) return;
    char ms[8];
    fmt_mask_suffix(m, ms);
    sb_append(sb, ms);
}

static int dst_needs_swiz_tmp(const DecOp *dst, uint8_t mask) {
    if (dst->ty == OTY_OUT_DEPTH || dst->ty == OTY_OUT_DEPTH_GE || dst->ty == OTY_OUT_DEPTH_LE) return 0;
    uint32_t nc = mask_count(mask);
    return (nc > 1u && nc < 4u);
}

static void emit_assign_open(StrBuf *sb, const DecOp *dst, int sat, uint8_t mask) {
    if (dst_needs_swiz_tmp(dst, mask)) {
        sb_append(sb, "{ let _dv = ");
    } else {
        emit_dst_lhs(sb, dst);
        sb_append(sb, " = ");
    }
    if (sat) sb_append(sb, "clamp(");
}

static void emit_assign_close_dst(StrBuf *sb, const DecOp *dst, int sat, uint8_t mask) {
    if (sat) {
        uint32_t nc = mask_count(mask);
        if (nc == 1u) sb_append(sb, ", 0.0, 1.0)");
        else sb_printf(sb, ", vec%u<f32>(0.0), vec%u<f32>(1.0))", nc, nc);
    }
    if (dst_needs_swiz_tmp(dst, mask)) {
        sb_append(sb, "; ");
        int ti = 0;
        for (int i = 0; i < 4; i++) {
            if (!(mask & (1u << i))) continue;
            emit_dst_base(sb, dst);
            sb_printf(sb, ".%c = _dv.%c; ", ch_of((uint32_t)i), ch_of((uint32_t)ti));
            ti++;
        }
        sb_append(sb, "}\n");
    } else {
        sb_append(sb, ";\n");
    }
}

static uint32_t first_comp_mask(uint8_t mask) {
    for (int i = 0; i < 4; i++) if (mask & (1u << i)) return (1u << i);
    return 1u;
}

static void emit_bool_vec_to_mask_bits(StrBuf *sb, uint8_t mask) {
    uint32_t nc = mask_count(mask);
    if (nc == 1u) sb_append(sb, "bitcast<f32>(select(0u, 0xffffffffu, ");
    else sb_printf(sb, "bitcast<vec%u<f32>>(select(vec%u<u32>(0u), vec%u<u32>(0xffffffffu), ", nc, nc, nc);
}

static void emit_tex_sample_args(StrBuf *sb, const DecOp *coord, uint32_t dim) {
    if (dim == 5u || dim == 6u) {
        fmt_vec_ctor_f(sb, coord, 0x7u, 0, 0); /* 3D (5) or Cube (6) */
    } else {
        fmt_vec_ctor_f(sb, coord, 0x3u, 0, 0); /* 2D (3) */
    }
}

#include "dxbc_compute.h"
int ark_dxbc_to_wgsl(
    const uint8_t *dxbc,
    size_t dxbc_len,
    const ArkDxbcBindMap *bind_map,
    char **out_wgsl,
    ArkDxbcInfo *out_info,
    char *err_buf,
    size_t err_cap
) {
    if (!dxbc || !out_wgsl) return -1;
    *out_wgsl = NULL;
    size_t total = 0;
    if (!ark_dxbc_container_len(dxbc, dxbc_len, &total)) {
        set_err(err_buf, err_cap, "invalid DXBC container");
        return -2;
    }
    ArkDxbcInfo info;
    if (ark_dxbc_inspect(dxbc, total, &info) != 0) {
        set_err(err_buf, err_cap, "failed to inspect DXBC");
        return -3;
    }
    if (out_info) *out_info = info;

    size_t sh_sz = 0, is_sz = 0, os_sz = 0;
    const uint8_t *sh = find_chunk(dxbc, total, "SHEX", &sh_sz);
    if (!sh) sh = find_chunk(dxbc, total, "SHDR", &sh_sz);
    const uint8_t *isgn = find_chunk(dxbc, total, "ISGN", &is_sz);
    const uint8_t *osgn = find_chunk(dxbc, total, "OSGN", &os_sz);
    if (!sh || sh_sz < 8u) {
        set_err(err_buf, err_cap, "missing SHEX/SHDR chunk");
        return -4;
    }

    SigElem ins[32], outs[32];
    uint32_t nin = parse_sig(isgn, is_sz, ins, 32);
    uint32_t nout = parse_sig(osgn, os_sz, outs, 32);

    uint32_t cb_grp = 0, cb_base = 0, tex_grp = 0, tex_base = 32, samp_grp = 0, samp_base = 16;
    const char *entry = "dxbc_main";
    if (bind_map) {
        if (bind_map->use_explicit_bindings) {
            cb_grp = bind_map->cb_group;
            cb_base = bind_map->cb_binding_base;
            tex_grp = bind_map->tex_group;
            tex_base = bind_map->tex_binding_base;
            samp_grp = bind_map->samp_group;
            samp_base = bind_map->samp_binding_base;
        }
        if (bind_map->entry_name && bind_map->entry_name[0]) entry = bind_map->entry_name;
    }

    /* Pre-scan resource dimensions, indexable temps, and compute TGSM/UAV declarations */
    uint32_t tex_dim[64];
    for (int i = 0; i < 64; i++) tex_dim[i] = 3u;
    uint32_t idx_temp_sz[16]; memset(idx_temp_sz, 0, sizeof(idx_temp_sz));
    ArkDxbcCsState cs_st; memset(&cs_st, 0, sizeof(cs_st));
    uint32_t nwords = u32_le(sh + 4);
    if (nwords * 4u > sh_sz) nwords = (uint32_t)(sh_sz / 4u);
    const uint32_t *toks = (const uint32_t *)(sh + 8);
    uint32_t tlen = (nwords > 2u) ? (nwords - 2u) : 0u;
    uint32_t pos = 0;
    while (pos < tlen) {
        uint32_t tok = toks[pos];
        uint32_t op = tok & 0x7ffu;
        if (op == OP_CUSTOMDATA) {
            if (pos + 1u >= tlen) break;
            uint32_t clen = toks[pos + 1u];
            if (clen == 0u || pos + clen > tlen) break;
            pos += clen; continue;
        }
        uint32_t ilen = (tok >> 24) & 0x7fu;
        if (ilen == 0u || pos + ilen > tlen) break;
        if (op == OP_DCL_RESOURCE) {
            uint32_t dim = (tok >> 11) & 0x1fu; uint32_t at = 1; DecOp d;
            if (decode_operand(toks + pos, ilen, &at, &d) == 0 && d.n_idx >= 1u && d.idx[0].imm < 64u) tex_dim[d.idx[0].imm] = dim;
        } else if (op == OP_DCL_INDEXABLE_TEMP && ilen >= 4u) {
            uint32_t slot = toks[pos + 1u]; uint32_t cnt = toks[pos + 2u];
            if (slot < 16u) idx_temp_sz[slot] = cnt;
        } else if (info.stage == 5u) {
            ark_dxbc_cs_prescan_decl(&cs_st, toks + pos, ilen, op);
        }
        pos += ilen;
    }

    StrBuf sb;
    memset(&sb, 0, sizeof(sb));
    sb_printf(&sb, "// Auto-transpiled from cooked UE 4.5 DXBC (%s_%u_%u, %u ops)\n",
        info.stage == 0 ? "ps" : (info.stage == 1 ? "vs" : "cs"),
        info.major, info.minor, info.num_instrs);

    /* Resource declarations */
    for (uint32_t i = 0; i < 16u; i++) {
        if (info.cb_mask & (1u << i)) {
            uint32_t sz = info.cb_sizes[i] ? info.cb_sizes[i] : 64u;
            sb_printf(&sb, "@group(%u) @binding(%u) var<uniform> cb%u: array<vec4<f32>, %u>;\n",
                cb_grp, cb_base + i, i, sz);
        }
    }
    for (uint32_t i = 0; i < 64u; i++) {
        if (info.tex_mask & (1ULL << i)) {
            const char *t_type = "texture_2d<f32>";
            if (tex_dim[i] == 5u) t_type = "texture_3d<f32>";
            else if (tex_dim[i] == 6u) t_type = "texture_cube<f32>";
            else if (tex_dim[i] == 8u) t_type = "texture_2d_array<f32>";
            sb_printf(&sb, "@group(%u) @binding(%u) var t%u: %s;\n", tex_grp, tex_base + i, i, t_type);
        }
    }
    for (uint32_t i = 0; i < 16u; i++) {
        if (info.samp_mask & (1u << i)) {
            sb_printf(&sb, "@group(%u) @binding(%u) var s%u: sampler;\n", samp_grp, samp_base + i, i);
        }
    }

    /* Deduplicate signature entries sharing the same register (packed xy/zw varyings) */
    uint32_t in_seen = 0u, out_seen = 0u;
    if (info.stage == 0u || info.stage == 1u) {
        sb_append(&sb, "struct DxbcIn {\n");
        for (uint32_t i = 0; i < nin; i++) {
            const SigElem *e = &ins[i];
            if (e->reg < 32u) {
                if (in_seen & (1u << e->reg)) continue;
                in_seen |= (1u << e->reg);
            }
            if (info.stage == 0u && e->sys_val == 1u) sb_printf(&sb, "  @builtin(position) in%u: vec4<f32>,\n", e->reg);
            else if (info.stage == 0u && e->sys_val == 9u) sb_printf(&sb, "  @builtin(front_facing) in%u: bool,\n", e->reg);
            else sb_printf(&sb, "  @location(%u) in%u: vec4<f32>,\n", e->reg, e->reg);
        }
        sb_append(&sb, "};\n");
        sb_append(&sb, "struct DxbcOut {\n");
        for (uint32_t i = 0; i < nout; i++) {
            const SigElem *e = &outs[i];
            if (e->reg < 32u) {
                if (out_seen & (1u << e->reg)) continue;
                out_seen |= (1u << e->reg);
            }
            if (info.stage == 1u && e->sys_val == 1u) {
                sb_printf(&sb, "  @builtin(position) out%u: vec4<f32>,\n", e->reg);
            } else {
                sb_printf(&sb, "  @location(%u) out%u: vec4<f32>,\n", e->reg, e->reg);
            }
        }
        sb_append(&sb, "};\n");
        sb_printf(&sb, "%s fn %s(dx_in: DxbcIn) -> DxbcOut {\n",
            info.stage == 0u ? "@fragment" : "@vertex", entry);
    } else {
        ark_dxbc_cs_emit_header(&sb, &cs_st, tex_grp, 48u, entry);
    }

    /* Local IO mirrors and temporaries */
    uint32_t in_decl = 0u, out_decl = 0u;
    for (uint32_t i = 0; i < nin; i++) {
        if (ins[i].reg < 32u) {
            if (in_decl & (1u << ins[i].reg)) continue;
            in_decl |= (1u << ins[i].reg);
        }
        if (info.stage == 0u && ins[i].sys_val == 9u) sb_printf(&sb, "  var v_in%u: vec4<f32> = select(vec4<f32>(0.0), vec4<f32>(bitcast<f32>(0xffffffffu)), dx_in.in%u);\n", ins[i].reg, ins[i].reg);
        else sb_printf(&sb, "  var v_in%u: vec4<f32> = dx_in.in%u;\n", ins[i].reg, ins[i].reg);
    }
    for (uint32_t i = 0; i < nout; i++) {
        if (outs[i].reg < 32u) {
            if (out_decl & (1u << outs[i].reg)) continue;
            out_decl |= (1u << outs[i].reg);
        }
        sb_printf(&sb, "  var v_out%u: vec4<f32> = vec4<f32>(0.0);\n", outs[i].reg);
    }
    for (uint32_t i = 0; i < info.num_temps; i++) {
        sb_printf(&sb, "  var r%u: vec4<f32> = vec4<f32>(0.0);\n", i);
    }
    for (uint32_t i = 0; i < 16u; i++) {
        if (idx_temp_sz[i] > 0u) {
            sb_printf(&sb, "  var x%u: array<vec4<f32>, %u>;\n", i, idx_temp_sz[i]);
        }
    }
    sb_append(&sb, "  var out_depth: f32 = 0.0;\n");
    sb_append(&sb, "  var dummy_sink: vec4<f32> = vec4<f32>(0.0);\n");
    sb_append(&sb, "  var _dxbc_discard: bool = false;\n");

    int indent = 2;
    int last_was_ret = 0;
    int sw_depth = 0;
    int sw_in_case[16] = {0};
    int sw_saw_default[16] = {0};
    int sw_case_pending[16] = {0};
    pos = 0;
    while (pos < tlen) {
        uint32_t tok = toks[pos];
        uint32_t op = tok & 0x7ffu;
        if (op == OP_CUSTOMDATA) {
            if (pos + 1u >= tlen) break;
            uint32_t clen = toks[pos + 1u];
            if (clen == 0u || pos + clen > tlen) break;
            pos += clen;
            continue;
        }
        uint32_t ilen = (tok >> 24) & 0x7fu;
        if (ilen == 0u || pos + ilen > tlen) break;
        if (is_decl_op(op) || op == OP_NOP) {
            pos += ilen;
            continue;
        }
        uint32_t ctrl = (tok >> 11) & 0x1fffu;
        int sat = ((tok >> 13) & 1u) != 0u;
        uint32_t at = 1;
        uint32_t ext = (tok >> 31) & 1u;
        int has_tex_off = 0;
        int tex_off_u = 0, tex_off_v = 0;
        while (ext && at < ilen) {
            uint32_t e = toks[pos + at++];
            if ((e & 0x3fu) == 1u) {
                /* D3D10_SB_EXTENDED_OPCODE_SAMPLE_CONTROLS: 4-bit signed immediate texel offsets in [12:9] (U), [16:13] (V) */
                int u4 = (int)((e >> 9) & 0xfu); if (u4 >= 8) u4 -= 16;
                int v4 = (int)((e >> 13) & 0xfu); if (v4 >= 8) v4 -= 16;
                if (u4 != 0 || v4 != 0) {
                    has_tex_off = 1;
                    tex_off_u = u4;
                    tex_off_v = v4;
                }
            }
            ext = (e >> 31) & 1u;
        }
        DecOp ops[8];
        uint32_t nops = 0;
        while (at < ilen && nops < 8u) {
            if (decode_operand(toks + pos, ilen, &at, &ops[nops]) != 0) {
                sb_free(&sb);
                set_err(err_buf, err_cap, "failed decoding operand for opcode %u at token %u", op, pos);
                return -10;
            }
            nops++;
        }

        if ((op == OP_ELSE || op == OP_ENDIF || op == OP_ENDLOOP) && indent >= 4) indent -= 2;
        if (op == OP_ENDSWITCH && sw_depth > 0) {
            if (sw_case_pending[sw_depth - 1]) {
                sb_append(&sb, ": {}\n");
                sw_case_pending[sw_depth - 1] = 0;
            }
            if (sw_in_case[sw_depth - 1]) {
                if (indent >= 4) indent -= 2;
                for (int k = 0; k < indent; k++) sb_append(&sb, " ");
                sb_append(&sb, "}\n");
                sw_in_case[sw_depth - 1] = 0;
            }
            if (!sw_saw_default[sw_depth - 1]) {
                for (int k = 0; k < indent; k++) sb_append(&sb, " ");
                sb_append(&sb, "default: {}\n");
            }
            if (indent >= 4) indent -= 2;
            for (int k = 0; k < indent; k++) sb_append(&sb, " ");
            sb_append(&sb, "}\n");
            sw_depth--;
            pos += ilen;
            continue;
        }
        if ((op == OP_CASE || op == OP_DEFAULT) && sw_depth > 0) {
            int sd = sw_depth - 1;
            if (sw_in_case[sd]) {
                if (indent >= 4) indent -= 2;
                for (int k = 0; k < indent; k++) sb_append(&sb, " ");
                sb_append(&sb, "}\n");
                sw_in_case[sd] = 0;
            }
            if (!sw_case_pending[sd]) {
                for (int k = 0; k < indent; k++) sb_append(&sb, " ");
                if (op == OP_DEFAULT) {
                    sb_append(&sb, "default");
                    sw_saw_default[sd] = 1;
                } else {
                    sb_append(&sb, "case ");
                    if (nops >= 1u) fmt_vec_ctor_f(&sb, &ops[0], 1u, 1, 0);
                    else sb_append(&sb, "0i");
                }
                sw_case_pending[sd] = 1;
            } else {
                if (op == OP_DEFAULT) {
                    sb_append(&sb, ", default");
                    sw_saw_default[sd] = 1;
                } else {
                    sb_append(&sb, ", ");
                    if (nops >= 1u) fmt_vec_ctor_f(&sb, &ops[0], 1u, 1, 0);
                    else sb_append(&sb, "0i");
                }
            }
            pos += ilen;
            continue;
        }
        if (sw_depth > 0 && sw_case_pending[sw_depth - 1]) {
            sb_append(&sb, ": {\n");
            sw_case_pending[sw_depth - 1] = 0;
            sw_in_case[sw_depth - 1] = 1;
            indent += 2;
        }
        for (int k = 0; k < indent; k++) sb_append(&sb, " ");

        if (op == OP_RET) {
            if (indent == 2) last_was_ret = 1;
            if (info.stage == 0u || info.stage == 1u) {
                if (info.stage == 0u) {
                    sb_append(&sb, "if (_dxbc_discard) { discard; }\n");
                    for (int k = 0; k < indent; k++) sb_append(&sb, " ");
                }
                sb_append(&sb, "var dx_out: DxbcOut;\n");
                uint32_t out_ret = 0u;
                for (uint32_t i = 0; i < nout; i++) {
                    if (outs[i].reg < 32u) {
                        if (out_ret & (1u << outs[i].reg)) continue;
                        out_ret |= (1u << outs[i].reg);
                    }
                    for (int k = 0; k < indent; k++) sb_append(&sb, " ");
                    sb_printf(&sb, "dx_out.out%u = v_out%u;\n", outs[i].reg, outs[i].reg);
                }
                for (int k = 0; k < indent; k++) sb_append(&sb, " ");
                sb_append(&sb, "return dx_out;\n");
            } else {
                sb_append(&sb, "return;\n");
            }
        } else if (op == OP_DISCARD && nops >= 1u) {
            int nz = ((ctrl >> 7) & 1u) != 0u;
            sb_append(&sb, "if (bitcast<u32>(");
            fmt_vec_ctor_f(&sb, &ops[0], first_comp_mask(0xfu), 0, 0);
            sb_printf(&sb, ") %s 0u) { _dxbc_discard = true; }\n", nz ? "!=" : "==");
        } else if (op == OP_IF && nops >= 1u) {
            int nz = ((ctrl >> 7) & 1u) != 0u;
            sb_append(&sb, "if (bitcast<u32>(");
            fmt_vec_ctor_f(&sb, &ops[0], 1u, 0, 0);
            sb_printf(&sb, ") %s 0u) {\n", nz ? "!=" : "==");
            indent += 2;
        } else if (op == OP_ELSE) {
            sb_append(&sb, "} else {\n");
            indent += 2;
        } else if (op == OP_ENDIF || op == OP_ENDLOOP) {
            sb_append(&sb, "}\n");
        } else if (op == OP_SWITCH && nops >= 1u) {
            sb_append(&sb, "switch (");
            fmt_vec_ctor_f(&sb, &ops[0], 1u, 1, 0);
            sb_append(&sb, ") {\n");
            if (sw_depth < 16) {
                sw_in_case[sw_depth] = 0;
                sw_saw_default[sw_depth] = 0;
                sw_case_pending[sw_depth] = 0;
                sw_depth++;
            }
            indent += 2;
        } else if (op == OP_LOOP) {
            sb_append(&sb, "loop {\n");
            indent += 2;
        } else if (op == OP_BREAK) {
            sb_append(&sb, "break;\n");
        } else if (op == OP_CONTINUE) {
            sb_append(&sb, "continue;\n");
        } else if (op == OP_BREAKC && nops >= 1u) {
            int nz = ((ctrl >> 7) & 1u) != 0u;
            sb_append(&sb, "if (bitcast<u32>(");
            fmt_vec_ctor_f(&sb, &ops[0], 1u, 0, 0);
            sb_printf(&sb, ") %s 0u) { break; }\n", nz ? "!=" : "==");
        } else if (op == OP_CONTINUEC && nops >= 1u) {
            int nz = ((ctrl >> 7) & 1u) != 0u;
            sb_append(&sb, "if (bitcast<u32>(");
            fmt_vec_ctor_f(&sb, &ops[0], 1u, 0, 0);
            sb_printf(&sb, ") %s 0u) { continue; }\n", nz ? "!=" : "==");
        } else if (op == OP_MOV && nops >= 2u) {
            uint8_t m = dst_mask_of(&ops[0]);
            emit_assign_open(&sb, &ops[0], sat, m);
            fmt_vec_ctor_f(&sb, &ops[1], m, 0, 0);
            emit_assign_close_dst(&sb, &ops[0], sat, m);
        } else if (op == OP_ADD && nops >= 3u) {
            uint8_t m = dst_mask_of(&ops[0]);
            emit_assign_open(&sb, &ops[0], sat, m);
            sb_append(&sb, "("); fmt_vec_ctor_f(&sb, &ops[1], m, 0, 0);
            sb_append(&sb, " + "); fmt_vec_ctor_f(&sb, &ops[2], m, 0, 0); sb_append(&sb, ")");
            emit_assign_close_dst(&sb, &ops[0], sat, m);
        } else if (op == OP_MUL && nops >= 3u) {
            uint8_t m = dst_mask_of(&ops[0]);
            emit_assign_open(&sb, &ops[0], sat, m);
            sb_append(&sb, "("); fmt_vec_ctor_f(&sb, &ops[1], m, 0, 0);
            sb_append(&sb, " * "); fmt_vec_ctor_f(&sb, &ops[2], m, 0, 0); sb_append(&sb, ")");
            emit_assign_close_dst(&sb, &ops[0], sat, m);
        } else if (op == OP_MAD && nops >= 4u) {
            uint8_t m = dst_mask_of(&ops[0]);
            emit_assign_open(&sb, &ops[0], sat, m);
            sb_append(&sb, "fma("); fmt_vec_ctor_f(&sb, &ops[1], m, 0, 0);
            sb_append(&sb, ", "); fmt_vec_ctor_f(&sb, &ops[2], m, 0, 0);
            sb_append(&sb, ", "); fmt_vec_ctor_f(&sb, &ops[3], m, 0, 0); sb_append(&sb, ")");
            emit_assign_close_dst(&sb, &ops[0], sat, m);
        } else if (op == OP_DIV && nops >= 3u) {
            uint8_t m = dst_mask_of(&ops[0]);
            emit_assign_open(&sb, &ops[0], sat, m);
            sb_append(&sb, "("); fmt_vec_ctor_f(&sb, &ops[1], m, 0, 0);
            sb_append(&sb, " / "); fmt_vec_ctor_f(&sb, &ops[2], m, 0, 0); sb_append(&sb, ")");
            emit_assign_close_dst(&sb, &ops[0], sat, m);
        } else if ((op == OP_DP2 || op == OP_DP3 || op == OP_DP4) && nops >= 3u) {
            uint8_t m = dst_mask_of(&ops[0]);
            uint8_t dm = (op == OP_DP2) ? 0x3u : (op == OP_DP3 ? 0x7u : 0xfu);
            emit_assign_open(&sb, &ops[0], sat, m);
            uint32_t nc = mask_count(m);
            if (nc > 1u) sb_printf(&sb, "vec%u<f32>(", nc);
            sb_append(&sb, "dot("); fmt_vec_ctor_f(&sb, &ops[1], dm, 0, 0);
            sb_append(&sb, ", "); fmt_vec_ctor_f(&sb, &ops[2], dm, 0, 0); sb_append(&sb, ")");
            if (nc > 1u) sb_append(&sb, ")");
            emit_assign_close_dst(&sb, &ops[0], sat, m);
        } else if ((op == OP_MIN || op == OP_MAX) && nops >= 3u) {
            uint8_t m = dst_mask_of(&ops[0]);
            emit_assign_open(&sb, &ops[0], sat, m);
            sb_printf(&sb, "%s(", op == OP_MIN ? "min" : "max");
            fmt_vec_ctor_f(&sb, &ops[1], m, 0, 0); sb_append(&sb, ", ");
            fmt_vec_ctor_f(&sb, &ops[2], m, 0, 0); sb_append(&sb, ")");
            emit_assign_close_dst(&sb, &ops[0], sat, m);
        } else if ((op == OP_EXP || op == OP_LOG || op == OP_SQRT || op == OP_RSQ || op == OP_FRC
                    || op == OP_ROUND_NE || op == OP_ROUND_NI || op == OP_ROUND_PI || op == OP_ROUND_Z
                    || op == OP_DERIV_RTX || op == OP_DERIV_RTX_COARSE || op == OP_DERIV_RTX_FINE
                    || op == OP_DERIV_RTY || op == OP_DERIV_RTY_COARSE || op == OP_DERIV_RTY_FINE
                    || op == OP_RCP) && nops >= 2u) {
            uint8_t m = dst_mask_of(&ops[0]);
            const char *fn = "exp2";
            if (op == OP_LOG) fn = "log2";
            else if (op == OP_SQRT) fn = "sqrt";
            else if (op == OP_RSQ) fn = "inverseSqrt";
            else if (op == OP_FRC) fn = "fract";
            else if (op == OP_ROUND_NE) fn = "round";
            else if (op == OP_ROUND_NI) fn = "floor";
            else if (op == OP_ROUND_PI) fn = "ceil";
            else if (op == OP_ROUND_Z) fn = "trunc";
            else if (op == OP_DERIV_RTX || op == OP_DERIV_RTX_COARSE || op == OP_DERIV_RTX_FINE) fn = "dpdx";
            else if (op == OP_DERIV_RTY || op == OP_DERIV_RTY_COARSE || op == OP_DERIV_RTY_FINE) fn = "dpdy";
            emit_assign_open(&sb, &ops[0], sat, m);
            if (op == OP_RCP) {
                uint32_t nc = mask_count(m);
                if (nc == 1u) sb_append(&sb, "(1.0 / ");
                else sb_printf(&sb, "(vec%u<f32>(1.0) / ", nc);
                fmt_vec_ctor_f(&sb, &ops[1], m, 0, 0);
                sb_append(&sb, ")");
            } else {
                sb_printf(&sb, "%s(", fn);
                fmt_vec_ctor_f(&sb, &ops[1], m, 0, 0);
                sb_append(&sb, ")");
            }
            emit_assign_close_dst(&sb, &ops[0], sat, m);
        } else if (op == OP_SINCOS && nops >= 3u) {
            uint8_t m0 = (ops[0].ty != OTY_NULL) ? dst_mask_of(&ops[0]) : dst_mask_of(&ops[1]);
            uint32_t nc0 = mask_count(m0);
            if (nc0 == 1u) sb_append(&sb, "{ let _sc_a = ");
            else sb_printf(&sb, "{ let _sc_a: vec%u<f32> = ", nc0);
            fmt_vec_ctor_f(&sb, &ops[2], m0, 0, 0);
            sb_append(&sb, ";\n");
            if (ops[0].ty != OTY_NULL) {
                for (int k = 0; k < indent + 2; k++) sb_append(&sb, " ");
                emit_assign_open(&sb, &ops[0], sat, m0);
                sb_append(&sb, "sin(_sc_a)");
                emit_assign_close_dst(&sb, &ops[0], sat, m0);
            }
            if (ops[1].ty != OTY_NULL) {
                uint8_t m1 = dst_mask_of(&ops[1]);
                for (int k = 0; k < indent + 2; k++) sb_append(&sb, " ");
                emit_assign_open(&sb, &ops[1], sat, m1);
                sb_append(&sb, "cos(_sc_a)");
                emit_assign_close_dst(&sb, &ops[1], sat, m1);
            }
            for (int k = 0; k < indent; k++) sb_append(&sb, " ");
            sb_append(&sb, "}\n");
        } else if ((op == OP_LT || op == OP_GE || op == OP_EQ || op == OP_NE) && nops >= 3u) {
            uint8_t m = dst_mask_of(&ops[0]);
            const char *cmp = op == OP_LT ? "<" : (op == OP_GE ? ">=" : (op == OP_EQ ? "==" : "!="));
            emit_assign_open(&sb, &ops[0], 0, m); emit_bool_vec_to_mask_bits(&sb, m);
            fmt_vec_ctor_f(&sb, &ops[1], m, 0, 0);
            sb_printf(&sb, " %s ", cmp);
            fmt_vec_ctor_f(&sb, &ops[2], m, 0, 0);
            sb_append(&sb, "))"); emit_assign_close_dst(&sb, &ops[0], 0, m);
        } else if ((op == OP_ILT || op == OP_IGE || op == OP_IEQ || op == OP_INE) && nops >= 3u) {
            uint8_t m = dst_mask_of(&ops[0]);
            const char *cmp = op == OP_ILT ? "<" : (op == OP_IGE ? ">=" : (op == OP_IEQ ? "==" : "!="));
            emit_assign_open(&sb, &ops[0], 0, m); emit_bool_vec_to_mask_bits(&sb, m);
            fmt_vec_ctor_f(&sb, &ops[1], m, 1, 0);
            sb_printf(&sb, " %s ", cmp);
            fmt_vec_ctor_f(&sb, &ops[2], m, 1, 0);
            sb_append(&sb, "))"); emit_assign_close_dst(&sb, &ops[0], 0, m);
        } else if ((op == OP_ULT || op == OP_UGE) && nops >= 3u) {
            uint8_t m = dst_mask_of(&ops[0]);
            emit_assign_open(&sb, &ops[0], 0, m); emit_bool_vec_to_mask_bits(&sb, m);
            fmt_vec_ctor_f(&sb, &ops[1], m, 0, 1);
            sb_printf(&sb, " %s ", op == OP_ULT ? "<" : ">=");
            int rhs_signed = (op == OP_IADD);
            fmt_vec_ctor_f(&sb, &ops[2], m, rhs_signed, !rhs_signed);
            sb_append(&sb, "))"); emit_assign_close_dst(&sb, &ops[0], 0, m);
        } else if ((op == OP_AND || op == OP_OR || op == OP_XOR) && nops >= 3u) {
            uint8_t m = dst_mask_of(&ops[0]);
            uint32_t nc = mask_count(m);
            const char *bop = op == OP_AND ? "&" : (op == OP_OR ? "|" : "^");
            emit_assign_open(&sb, &ops[0], 0, m); if (nc == 1u) sb_append(&sb, "bitcast<f32>(");
            else sb_printf(&sb, "bitcast<vec%u<f32>>(", nc);
            fmt_vec_ctor_f(&sb, &ops[1], m, 0, 1);
            sb_printf(&sb, " %s ", bop);
            int rhs_signed = (op == OP_IADD);
            fmt_vec_ctor_f(&sb, &ops[2], m, rhs_signed, !rhs_signed);
            sb_append(&sb, ")"); emit_assign_close_dst(&sb, &ops[0], 0, m);
        } else if (op == OP_NOT && nops >= 2u) {
            uint8_t m = dst_mask_of(&ops[0]);
            uint32_t nc = mask_count(m);
            emit_assign_open(&sb, &ops[0], 0, m);
            if (nc == 1u) sb_append(&sb, "bitcast<f32>(~(");
            else sb_printf(&sb, "bitcast<vec%u<f32>>(~(", nc);
            fmt_vec_ctor_f(&sb, &ops[1], m, 0, 1);
            sb_append(&sb, "))"); emit_assign_close_dst(&sb, &ops[0], 0, m);
        } else if ((op == OP_IADD || op == OP_ISHL || op == OP_USHR || op == OP_ISHR) && nops >= 3u) {
            uint8_t m = dst_mask_of(&ops[0]);
            uint32_t nc = mask_count(m);
            int is_signed = (op == OP_ISHR || op == OP_IADD);
            const char *iop = op == OP_IADD ? "+" : (op == OP_ISHL ? "<<" : ">>");
            emit_assign_open(&sb, &ops[0], 0, m); if (nc == 1u) sb_append(&sb, "bitcast<f32>("); else sb_printf(&sb, "bitcast<vec%u<f32>>(", nc);
            fmt_vec_ctor_f(&sb, &ops[1], m, is_signed, !is_signed); sb_printf(&sb, " %s ", iop);
            int rhs_signed = (op == OP_IADD); fmt_vec_ctor_f(&sb, &ops[2], m, rhs_signed, !rhs_signed);
            sb_append(&sb, ")"); emit_assign_close_dst(&sb, &ops[0], 0, m);
        } else if (op == OP_BFI && nops >= 5u) {
            uint8_t m = dst_mask_of(&ops[0]); uint32_t nc = mask_count(m);
            const char *ut = nc == 1u ? "u32" : (nc == 2u ? "vec2<u32>" : (nc == 3u ? "vec3<u32>" : "vec4<u32>"));
            const char *ft = nc == 1u ? "f32" : (nc == 2u ? "vec2<f32>" : (nc == 3u ? "vec3<f32>" : "vec4<f32>"));
            sb_append(&sb, "{ let _bw="); fmt_vec_ctor_f(&sb, &ops[1], m, 0, 1); sb_append(&sb, "; let _bo="); fmt_vec_ctor_f(&sb, &ops[2], m, 0, 1);
            sb_append(&sb, "; let _bi="); fmt_vec_ctor_f(&sb, &ops[3], m, 0, 1); sb_append(&sb, "; let _bb="); fmt_vec_ctor_f(&sb, &ops[4], m, 0, 1);
            sb_printf(&sb, "; let _bm=((%s(1u)<<(_bw&%s(31u)))-%s(1u))<<(_bo&%s(31u)); ", ut, ut, ut, ut);
            emit_assign_open(&sb, &ops[0], 0, m); sb_printf(&sb, "bitcast<%s>((_bb&~_bm)|((_bi<<(_bo&%s(31u)))&_bm))", ft, ut);
            emit_assign_close_dst(&sb, &ops[0], 0, m); sb_append(&sb, " }\n");
        } else if (op == OP_IMUL && nops >= 4u) {
            if (ops[1].ty != OTY_NULL) {
                uint8_t m = dst_mask_of(&ops[1]); uint32_t nc = mask_count(m);
                emit_assign_open(&sb, &ops[1], 0, m); if (nc == 1u) sb_append(&sb, "bitcast<f32>("); else sb_printf(&sb, "bitcast<vec%u<f32>>(", nc);
                fmt_vec_ctor_f(&sb, &ops[2], m, 1, 0); sb_append(&sb, " * "); fmt_vec_ctor_f(&sb, &ops[3], m, 1, 0);
                sb_append(&sb, ")"); emit_assign_close_dst(&sb, &ops[1], 0, m);
            }
            if (ops[0].ty != OTY_NULL) {
                if (ops[1].ty != OTY_NULL) for (int k = 0; k < indent; k++) sb_append(&sb, " ");
                uint8_t m = dst_mask_of(&ops[0]); uint32_t nc = mask_count(m);
                emit_assign_open(&sb, &ops[0], 0, m);
                if (nc == 1u) sb_append(&sb, "0.0");
                else sb_printf(&sb, "vec%u<f32>(0.0)", nc);
                emit_assign_close_dst(&sb, &ops[0], 0, m);
            }
        } else if ((op == OP_IMAD || op == OP_UMAD) && nops >= 4u) {
            uint8_t m = dst_mask_of(&ops[0]);
            uint32_t nc = mask_count(m);
            int is_s = (op == OP_IMAD);
            emit_assign_open(&sb, &ops[0], 0, m);
            if (nc == 1u) sb_append(&sb, "bitcast<f32>((");
            else sb_printf(&sb, "bitcast<vec%u<f32>>((", nc);
            fmt_vec_ctor_f(&sb, &ops[1], m, is_s, !is_s);
            sb_append(&sb, " * ");
            fmt_vec_ctor_f(&sb, &ops[2], m, is_s, !is_s);
            sb_append(&sb, ") + ");
            fmt_vec_ctor_f(&sb, &ops[3], m, is_s, !is_s);
            sb_append(&sb, ")"); emit_assign_close_dst(&sb, &ops[0], 0, m);
        } else if ((op == OP_IMAX || op == OP_IMIN || op == OP_UMAX || op == OP_UMIN) && nops >= 3u) {
            uint8_t m = dst_mask_of(&ops[0]);
            uint32_t nc = mask_count(m);
            int is_s = (op == OP_IMAX || op == OP_IMIN);
            const char *fn = (op == OP_IMAX || op == OP_UMAX) ? "max" : "min";
            emit_assign_open(&sb, &ops[0], 0, m);
            if (nc == 1u) sb_printf(&sb, "bitcast<f32>(%s(", fn);
            else sb_printf(&sb, "bitcast<vec%u<f32>>(%s(", nc, fn);
            fmt_vec_ctor_f(&sb, &ops[1], m, is_s, !is_s);
            sb_append(&sb, ", ");
            fmt_vec_ctor_f(&sb, &ops[2], m, is_s, !is_s);
            sb_append(&sb, "))"); emit_assign_close_dst(&sb, &ops[0], 0, m);
        } else if (op == OP_INEG && nops >= 2u) {
            uint8_t m = dst_mask_of(&ops[0]);
            uint32_t nc = mask_count(m);
            emit_assign_open(&sb, &ops[0], 0, m);
            if (nc == 1u) sb_append(&sb, "bitcast<f32>(-(");
            else sb_printf(&sb, "bitcast<vec%u<f32>>(-(", nc);
            fmt_vec_ctor_f(&sb, &ops[1], m, 1, 0);
            sb_append(&sb, "))"); emit_assign_close_dst(&sb, &ops[0], 0, m);
        } else if (op == OP_MOVC && nops >= 4u) {
            uint8_t m = dst_mask_of(&ops[0]);
            uint32_t nc = mask_count(m);
            emit_assign_open(&sb, &ops[0], sat, m);
            sb_append(&sb, "select(");
            fmt_vec_ctor_f(&sb, &ops[3], m, 0, 0); sb_append(&sb, ", ");
            fmt_vec_ctor_f(&sb, &ops[2], m, 0, 0); sb_append(&sb, ", ");
            fmt_vec_ctor_f(&sb, &ops[1], m, 0, 1);
            if (nc == 1u) sb_append(&sb, " != 0u)");
            else sb_printf(&sb, " != vec%u<u32>(0u))", nc);
            emit_assign_close_dst(&sb, &ops[0], sat, m);
        } else if (op == OP_FTOI || op == OP_FTOU) {
            if (nops >= 2u) {
                uint8_t m = dst_mask_of(&ops[0]);
                uint32_t nc = mask_count(m);
                emit_assign_open(&sb, &ops[0], 0, m);
                const char *ct = (op == OP_FTOI) ? "i32" : "u32";
                if (nc == 1u) sb_printf(&sb, "bitcast<f32>(%s(", ct);
                else sb_printf(&sb, "bitcast<vec%u<f32>>(vec%u<%s>(", nc, nc, ct);
                fmt_vec_ctor_f(&sb, &ops[1], m, 0, 0);
                sb_append(&sb, "))");
                emit_assign_close_dst(&sb, &ops[0], 0, m);
            }
        } else if ((op == OP_ITOF || op == OP_UTOF) && nops >= 2u) {
            uint8_t m = dst_mask_of(&ops[0]);
            uint32_t nc = mask_count(m);
            emit_assign_open(&sb, &ops[0], sat, m);
            if (nc == 1u) sb_append(&sb, "f32(");
            else sb_printf(&sb, "vec%u<f32>(", nc);
            fmt_vec_ctor_f(&sb, &ops[1], m, op == OP_ITOF, op == OP_UTOF);
            sb_append(&sb, ")");
            emit_assign_close_dst(&sb, &ops[0], sat, m);
        } else if ((op == OP_SAMPLE || op == OP_SAMPLE_L || op == OP_SAMPLE_B) && nops >= 4u) {
            uint8_t m = dst_mask_of(&ops[0]);
            uint32_t tslot = ops[2].idx[0].imm;
            uint32_t sslot = ops[3].idx[0].imm;
            uint32_t dim = (tslot < 64u) ? tex_dim[tslot] : 2u;
            char sw[8];
            fmt_swiz_for_mask(&ops[2], m, sw);
            emit_assign_open(&sb, &ops[0], sat, m);
            if (op == OP_SAMPLE_L && nops >= 5u) {
                sb_printf(&sb, "textureSampleLevel(t%u, s%u, ", tslot, sslot);
                emit_tex_sample_args(&sb, &ops[1], dim);
                sb_append(&sb, ", ");
                fmt_vec_ctor_f(&sb, &ops[4], 1u, 0, 0);
                sb_printf(&sb, ")%s", sw);
            } else if (op == OP_SAMPLE_B && nops >= 5u) {
                sb_printf(&sb, "textureSampleBias(t%u, s%u, ", tslot, sslot);
                emit_tex_sample_args(&sb, &ops[1], dim);
                sb_append(&sb, ", ");
                fmt_vec_ctor_f(&sb, &ops[4], 1u, 0, 0);
                sb_printf(&sb, ")%s", sw);
            } else {
                sb_printf(&sb, "textureSample(t%u, s%u, ", tslot, sslot);
                emit_tex_sample_args(&sb, &ops[1], dim);
                sb_printf(&sb, ")%s", sw);
            }
            emit_assign_close_dst(&sb, &ops[0], sat, m);
        } else if (op == OP_GATHER4 && nops >= 4u) {
            uint8_t m = dst_mask_of(&ops[0]);
            uint32_t tslot = ops[2].idx[0].imm;
            uint32_t sslot = ops[3].idx[0].imm;
            uint32_t comp = (ops[3].swiz[0] < 4u) ? ops[3].swiz[0] : 0u;
            char sw[8];
            fmt_swiz_for_mask(&ops[2], m, sw);
            emit_assign_open(&sb, &ops[0], sat, m);
            sb_printf(&sb, "textureGather(%u, t%u, s%u, ", comp, tslot, sslot);
            emit_tex_sample_args(&sb, &ops[1], 2u);
            if (has_tex_off) {
                sb_printf(&sb, ", vec2<i32>(%d, %d)", tex_off_u, tex_off_v);
            }
            sb_printf(&sb, ")%s", sw);
            emit_assign_close_dst(&sb, &ops[0], sat, m);
        } else if (op == OP_LD && nops >= 3u) {
            uint8_t m = dst_mask_of(&ops[0]);
            uint32_t tslot = ops[2].idx[0].imm;
            char sw[8];
            fmt_swiz_for_mask(&ops[2], m, sw);
            emit_assign_open(&sb, &ops[0], sat, m);
            sb_printf(&sb, "textureLoad(t%u, ", tslot);
            fmt_vec_ctor_f(&sb, &ops[1], 0x3u, 1, 0);
            sb_append(&sb, ", ");
            fmt_vec_ctor_f(&sb, &ops[1], 0x4u, 1, 0);
            sb_printf(&sb, ")%s", sw);
            emit_assign_close_dst(&sb, &ops[0], sat, m);
        } else if (op == OP_RESINFO && nops >= 3u) {
            uint8_t m = dst_mask_of(&ops[0]);
            uint32_t tslot = ops[2].idx[0].imm;
            uint32_t nc = mask_count(m);
            emit_assign_open(&sb, &ops[0], 0, m);
            if (nc == 1u) sb_printf(&sb, "f32(textureDimensions(t%u).x)", tslot);
            else sb_printf(&sb, "vec%u<f32>(vec4<f32>(vec2<f32>(textureDimensions(t%u)), 1.0, f32(textureNumLevels(t%u))).%s)", nc, tslot, tslot, (nc == 2u ? "xy" : (nc == 3u ? "xyz" : "xyzw")));
            emit_assign_close_dst(&sb, &ops[0], 0, m);
        } else if (info.stage == 5u && ark_dxbc_cs_emit_op(&sb, &cs_st, op, ops, nops)) {
        } else {
            sb_printf(&sb, "// skipped SM5 op=%u (nops=%u)\n", op, nops);
        }
        if (op != OP_RET) last_was_ret = 0;
        pos += ilen;
    }

    if ((info.stage == 0u || info.stage == 1u) && !last_was_ret) {
        if (info.stage == 0u) sb_append(&sb, "  if (_dxbc_discard) { discard; }\n");
        sb_append(&sb, "  var dx_out_end: DxbcOut;\n");
        uint32_t out_end = 0u;
        for (uint32_t i = 0; i < nout; i++) {
            if (outs[i].reg < 32u) {
                if (out_end & (1u << outs[i].reg)) continue;
                out_end |= (1u << outs[i].reg);
            }
            sb_printf(&sb, "  dx_out_end.out%u = v_out%u;\n", outs[i].reg, outs[i].reg);
        }
        sb_append(&sb, "  return dx_out_end;\n");
    }
    sb_append(&sb, "}\n");

    if (sb.oom) {
        sb_free(&sb);
        set_err(err_buf, err_cap, "out of memory generating WGSL");
        return -20;
    }
    *out_wgsl = sb.data;
    return 0;
}
