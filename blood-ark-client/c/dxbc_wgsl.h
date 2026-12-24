/* Runtime UE 4.5 DXBC (Shader Model 4/5) -> WGSL transpiler and cache extractor.
 * Loads real cooked D3D11 bytecode from Engine/GlobalShaderCache-PCD3D_SM5.bin and
 * cooked material .uasset files with zero hand-authored shader lighting/material math. */
#ifndef ARK_DXBC_WGSL_H
#define ARK_DXBC_WGSL_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct ArkDxbcBindMap {
    uint32_t cb_group;
    uint32_t cb_binding_base; /* cbN -> cb_binding_base + N */
    uint32_t tex_group;
    uint32_t tex_binding_base; /* tN -> tex_binding_base + N */
    uint32_t samp_group;
    uint32_t samp_binding_base; /* sN -> samp_binding_base + N */
    const char *entry_name; /* optional override; NULL uses "dxbc_main" */
    uint32_t use_explicit_bindings; /* if 0, defaults to group 0, cb=0+N, samp=16+N, tex=32+N */
    uint32_t preserve_cb_layout; /* if 1, emit cbN as array<vec4<f32>, size> */
} ArkDxbcBindMap;

typedef struct ArkDxbcInfo {
    uint32_t stage; /* 0 = pixel, 1 = vertex, 5 = compute */
    uint32_t major;
    uint32_t minor;
    uint32_t num_instrs;
    uint32_t num_temps;
    uint32_t cb_mask;
    uint32_t tex_mask;
    uint32_t samp_mask;
    uint32_t cb_sizes[16];
    uint32_t in_count;
    uint32_t out_count;
    uint32_t dxbc_bytes;
} ArkDxbcInfo;

/* Finds the read-only local ARK install root (containing Engine/GlobalShaderCache-PCD3D_SM5.bin).
 * Writes into out_buf[0..out_cap] and returns 0 on success, negative if not found. */
int ark_dxbc_find_ark_root(char *out_buf, size_t out_cap);

/* Returns 1 if `buf[0..len]` starts with a valid DXBC container header, setting *out_total. */
int ark_dxbc_container_len(const uint8_t *buf, size_t len, size_t *out_total);

/* Extracts a named shader's DXBC container from Engine/GlobalShaderCache-PCD3D_SM5.bin.
 * Returns 0 on success (caller must free(*out_dxbc)), negative on error. */
int ark_dxbc_find_in_global_cache(
    const char *cache_path,
    const char *shader_name,
    uint8_t **out_dxbc,
    size_t *out_len
);

/* Extracts the Nth DXBC container matching stage/size/resource criteria from a cooked .uasset.
 * Pass 0 for any optional filter you do not want to constrain.
 * Returns 0 on success (caller must free(*out_dxbc)), negative on error. */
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
);

/* Reads basic DXBC metadata (stage, version, declared cb/t/s bitmasks, signature counts). */
int ark_dxbc_inspect(const uint8_t *dxbc, size_t dxbc_len, ArkDxbcInfo *out_info);

/* Transpiles a real cooked DXBC SM4/SM5 container into WGSL source text.
 * Returns 0 on success (caller must free(*out_wgsl)), negative on error. */
int ark_dxbc_to_wgsl(
    const uint8_t *dxbc,
    size_t dxbc_len,
    const ArkDxbcBindMap *bind_map,
    char **out_wgsl,
    ArkDxbcInfo *out_info,
    char *err_buf,
    size_t err_cap
);

#ifdef __cplusplus
}
#endif

#endif /* ARK_DXBC_WGSL_H */
