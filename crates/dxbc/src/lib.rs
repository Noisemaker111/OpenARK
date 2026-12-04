//! Reads compiled D3D11 shaders (DXBC) as the game hands them to the driver: the
//! container, the shader stage, and the instruction stream. This is the input side of
//! the DXBC -> SPIR-V translator, and what `dxbcscan` uses to measure what it must cover.

pub mod decode;
pub mod patch;
pub mod sig;
pub mod spirv;
pub mod unreal;

pub const STAGES: [&str; 6] = ["pixel", "vertex", "geometry", "hull", "domain", "compute"];

pub struct Program {
    pub stage: usize,
    pub major: u32,
    pub minor: u32,
    pub tokens: Vec<u32>,
}

pub struct Instruction<'a> {
    pub opcode: u32,
    pub tokens: &'a [u32],
}

/// A shader's name in every tool and log: FNV-1a of its whole container.
pub fn hash(blob: &[u8]) -> u64 {
    blob.iter().fold(0xcbf29ce484222325u64, |h, &b| (h ^ b as u64).wrapping_mul(0x100000001b3))
}

/// Every file under the given files and folders (folders walked recursively, sorted).
pub fn files(paths: impl IntoIterator<Item = impl AsRef<std::path::Path>>) -> Vec<std::path::PathBuf> {
    fn walk(p: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        if p.is_dir() {
            let mut entries: Vec<_> = std::fs::read_dir(p).into_iter().flatten().flatten().map(|e| e.path()).collect();
            entries.sort();
            for e in entries {
                walk(&e, out);
            }
        } else {
            out.push(p.to_path_buf());
        }
    }
    let mut out = vec![];
    for p in paths {
        walk(p.as_ref(), &mut out);
    }
    out
}

/// Calls `f(hash, container)` once for every distinct shader inside the given files and
/// folders (walked recursively): shader caches, `.uasset` packages, or the
/// `ark-render-shaders/` folder the DLL fills while playing.
pub fn each_shader(paths: impl IntoIterator<Item = impl AsRef<std::path::Path>>, mut f: impl FnMut(u64, &[u8])) {
    let files = files(paths);
    let mut seen = std::collections::HashSet::new();
    for p in files {
        let Ok(b) = std::fs::read(&p) else { continue };
        let mut at = 0;
        while let Some(i) = b[at..].windows(4).position(|w| w == b"DXBC") {
            let start = at + i;
            at = start + 4;
            let Some(len) = container_len(&b[start..]) else { continue };
            let blob = &b[start..start + len];
            at = start + len;
            let h = hash(blob);
            if seen.insert(h) {
                f(h, blob);
            }
        }
    }
}

fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}

/// Length of a DXBC container starting at `b`, if its header is sane.
pub fn container_len(b: &[u8]) -> Option<usize> {
    if b.get(0..4)? != b"DXBC" || u32_at(b, 20)? != 1 {
        return None;
    }
    let total = u32_at(b, 24)? as usize;
    (total >= 32 && total <= b.len()).then_some(total)
}

/// The SHEX/SHDR program inside a container.
pub fn program(b: &[u8]) -> Option<Program> {
    let n = u32_at(b, 28)? as usize;
    for i in 0..n.min(64) {
        let off = u32_at(b, 32 + i * 4)? as usize;
        let fourcc = b.get(off..off + 4)?;
        if fourcc == b"SHEX" || fourcc == b"SHDR" {
            let size = u32_at(b, off + 4)? as usize;
            let body = b.get(off + 8..off + 8 + size)?;
            let words: Vec<u32> = body.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
            let v = *words.first()?;
            let len = (*words.get(1)? as usize).min(words.len());
            return Some(Program {
                stage: ((v >> 16) & 0xffff) as usize,
                major: (v >> 4) & 0xf,
                minor: v & 0xf,
                tokens: words[2..len].to_vec(),
            });
        }
    }
    None
}

impl Program {
    pub fn instructions(&self) -> impl Iterator<Item = Instruction<'_>> + '_ {
        let mut at = 0;
        std::iter::from_fn(move || {
            let t = *self.tokens.get(at)?;
            let opcode = t & 0x7ff;
            // customdata (0x35) carries its length in the next token.
            let len = if opcode == 0x35 { *self.tokens.get(at + 1)? as usize } else { ((t >> 24) & 0x7f) as usize };
            if len == 0 || at + len > self.tokens.len() {
                return None;
            }
            let ins = Instruction { opcode, tokens: &self.tokens[at..at + len] };
            at += len;
            Some(ins)
        })
    }
}

/// Instruction names for the shader model 4 opcodes (0-87); later opcodes print as
/// their number until the translator names them.
pub fn opcode_name(op: u32) -> &'static str {
    const SM4: [&str; 88] = [
        "add", "and", "break", "breakc", "call", "callc", "case", "continue", "continuec", "cut",
        "default", "deriv_rtx", "deriv_rty", "discard", "div", "dp2", "dp3", "dp4", "else", "emit",
        "emitthencut", "endif", "endloop", "endswitch", "eq", "exp", "frc", "ftoi", "ftou", "ge",
        "iadd", "if", "ieq", "ige", "ilt", "imad", "imax", "imin", "imul", "ine", "ineg", "ishl",
        "ishr", "itof", "label", "ld", "ld_ms", "log", "loop", "lt", "mad", "min", "max",
        "customdata", "mov", "movc", "mul", "ne", "nop", "not", "or", "resinfo", "ret", "retc",
        "round_ne", "round_ni", "round_pi", "round_z", "rsq", "sample", "sample_c", "sample_c_lz",
        "sample_l", "sample_d", "sample_b", "sqrt", "switch", "sincos", "udiv", "ult", "uge",
        "umul", "umad", "umax", "umin", "ushr", "utof", "xor",
    ];
    const SM5: [&str; 119] = [
        "dcl_resource", "dcl_constantbuffer", "dcl_sampler", "dcl_index_range",
        "dcl_gs_output_topology", "dcl_gs_input_primitive", "dcl_max_output_vertex_count",
        "dcl_input", "dcl_input_sgv", "dcl_input_siv", "dcl_input_ps", "dcl_input_ps_sgv",
        "dcl_input_ps_siv", "dcl_output", "dcl_output_sgv", "dcl_output_siv", "dcl_temps",
        "dcl_indexable_temp", "dcl_global_flags", "reserved_107", "lod", "gather4", "sample_pos",
        "sample_info", "reserved_112", "hs_decls", "hs_control_point_phase", "hs_fork_phase",
        "hs_join_phase", "emit_stream", "cut_stream", "emitthencut_stream", "interface_call",
        "bufinfo", "deriv_rtx_coarse", "deriv_rtx_fine", "deriv_rty_coarse", "deriv_rty_fine",
        "gather4_c", "gather4_po", "gather4_po_c", "rcp", "f32tof16", "f16tof32", "uaddc", "usubb",
        "countbits", "firstbit_hi", "firstbit_lo", "firstbit_shi", "ubfe", "ibfe", "bfi", "bfrev",
        "swapc", "dcl_stream", "dcl_function_body", "dcl_function_table", "dcl_interface",
        "dcl_input_control_point_count", "dcl_output_control_point_count", "dcl_tess_domain",
        "dcl_tess_partitioning", "dcl_tess_output_primitive", "dcl_hs_max_tessfactor",
        "dcl_hs_fork_phase_instance_count", "dcl_hs_join_phase_instance_count", "dcl_thread_group",
        "dcl_uav_typed", "dcl_uav_raw", "dcl_uav_structured", "dcl_tgsm_raw", "dcl_tgsm_structured",
        "dcl_resource_raw", "dcl_resource_structured", "ld_uav_typed", "store_uav_typed", "ld_raw",
        "store_raw", "ld_structured", "store_structured", "atomic_and", "atomic_or", "atomic_xor",
        "atomic_cmp_store", "atomic_iadd", "atomic_imax", "atomic_imin", "atomic_umax",
        "atomic_umin", "imm_atomic_alloc", "imm_atomic_consume", "imm_atomic_iadd",
        "imm_atomic_and", "imm_atomic_or", "imm_atomic_xor", "imm_atomic_exch",
        "imm_atomic_cmp_exch", "imm_atomic_imax", "imm_atomic_imin", "imm_atomic_umax",
        "imm_atomic_umin", "sync", "dadd", "dmax", "dmin", "dmul", "deq", "dge", "dlt", "dne",
        "dmov", "dmovc", "dtof", "ftod", "eval_snapped", "eval_sample_index", "eval_centroid",
        "dcl_gs_instance_count",
    ];
    match op {
        0..88 => SM4[op as usize],
        88..207 => SM5[op as usize - 88],
        _ => "unknown",
    }
}
