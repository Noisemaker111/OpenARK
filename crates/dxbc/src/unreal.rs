//! Turns the game's cooked D3D11 shader code into what the Vulkan renderer linked into
//! ShooterGame.exe (Unreal's own `FVulkanDynamicRHI`) loads, so that renderer can run on
//! the game's existing shaders. Both formats are read from the shipped binary:
//! `FD3D11DynamicRHI::RHICreatePixelShader` and `operator<<(FArchive&, FVulkanShaderHeader&)`
//! (see `pdbscan disasm`).
//!
//! D3D11 code: u32 resource table bits, four `TArray<u32>` (SRV, sampler, UAV maps and
//! uniform buffer layout hashes), the DXBC container, then one byte saying whether the
//! shader reads `$Globals`.
//!
//! Vulkan code: an `FVulkanShaderHeader`, then the SPIR-V as a `TArray<u32>`. The
//! renderer writes each resource's descriptor set and binding into the SPIR-V at the
//! word offsets the header lists, so ours only needs the decorations to exist.
//!
//! The game's shader parameter maps were built against D3D registers (t#, s#, u#, b#),
//! while the Vulkan renderer indexes one list of "globals" for textures, samplers and
//! UAVs alike. [`Remap`] says which global each register became; the in-game layer
//! rewrites the indices of the parameter calls with it.
use crate::spirv::{self, BindingKind, Translated};
use std::collections::HashMap;

pub const NONE: u16 = u16::MAX;

/// `EUniformBufferBaseType` in this build.
const UBMT_SRV: u8 = 6;
const UBMT_UAV: u8 = 7;
const UBMT_SAMPLER: u8 = 8;
const UBMT_TEXTURE: u8 = 9;

pub struct D3D11Code<'a> {
    pub resource_table_bits: u32,
    pub srv_map: Vec<u32>,
    pub sampler_map: Vec<u32>,
    pub uav_map: Vec<u32>,
    pub layout_hashes: Vec<u32>,
    pub dxbc: &'a [u8],
    pub needs_globals: bool,
}

struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn u32(&mut self) -> Option<u32> {
        let v = u32::from_le_bytes(self.b.get(self.at..self.at + 4)?.try_into().ok()?);
        self.at += 4;
        Some(v)
    }
    fn array(&mut self) -> Option<Vec<u32>> {
        let n = self.u32()? as usize;
        if n > (self.b.len() - self.at) / 4 {
            return None;
        }
        (0..n).map(|_| self.u32()).collect()
    }
}

pub fn parse_d3d11(code: &[u8]) -> Option<D3D11Code<'_>> {
    let mut r = Reader { b: code, at: 0 };
    let resource_table_bits = r.u32()?;
    let srv_map = r.array()?;
    let sampler_map = r.array()?;
    let uav_map = r.array()?;
    let layout_hashes = r.array()?;
    let rest = code.get(r.at..code.len().checked_sub(1)?)?;
    if rest.get(..4)? != b"DXBC" || crate::container_len(rest)? != rest.len() {
        return None;
    }
    Some(D3D11Code {
        resource_table_bits,
        srv_map,
        sampler_map,
        uav_map,
        layout_hashes,
        dxbc: rest,
        needs_globals: *code.last()? != 0,
    })
}

/// Every Unreal D3D11 shader code array in a cooked file (global shader cache, .uasset
/// shader maps): its length field (an i32, or an i64 in the global shader cache) ends
/// right after the DXBC container and the one-byte `$Globals` flag.
pub fn code_arrays(d: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(p) = d[at..].windows(4).position(|w| w == b"DXBC").map(|p| p + at) {
        at = p + 4;
        let Some(len) = crate::container_len(&d[p..]) else { continue };
        let end = p + len + 1;
        let start = (p.saturating_sub(8192)..=p.saturating_sub(20)).rev().find(|&q| {
            [4usize, 8].iter().any(|&k| {
                q >= k
                    && end <= d.len()
                    && u32::from_le_bytes(d[q - k..q - k + 4].try_into().unwrap()) as usize == end - q
                    && parse_d3d11(&d[q..end]).is_some()
            })
        });
        if let Some(q) = start {
            out.push(&d[q..end]);
            at = end;
        }
    }
    out
}

/// Resources a uniform buffer carries, from one resource table map: (resource index in
/// the buffer's layout, register it is bound to).
fn table_entries(map: &[u32], ub: u32) -> Vec<(u16, u32)> {
    let Some(&start) = map.get(ub as usize) else { return Vec::new() };
    if start == 0 {
        return Vec::new();
    }
    map.iter()
        .skip(start as usize)
        .take_while(|&&e| e != u32::MAX && e >> 24 == ub)
        .map(|&e| (((e >> 8) & 0xffff) as u16, e & 0xff))
        .collect()
}

/// Which Vulkan-side index each D3D register of one shader became.
#[derive(Clone, Debug)]
pub struct Remap {
    pub srv: [u16; 128],
    pub sampler: [u16; 16],
    pub uav: [u16; 8],
    pub uniform_buffer: [u16; 16],
    /// D3D `cb#` register of a Vertex Shader's widened 17-vec4 `Primitive` UB (`NONE` if not instanced).
    pub instanced_prim_d3d: u16,
}

impl Default for Remap {
    fn default() -> Self {
        Remap { srv: [NONE; 128], sampler: [NONE; 16], uav: [NONE; 8], uniform_buffer: [NONE; 16], instanced_prim_d3d: NONE }
    }
}

pub struct Converted {
    pub code: Vec<u8>,
    pub remap: Remap,
    pub translated: Translated,
}

/// Word offsets of the DescriptorSet and Binding literals of each (set, binding).
pub fn decoration_offsets(words: &[u32]) -> HashMap<(u32, u32), (u32, u32)> {
    let mut by_id: HashMap<u32, [Option<(u32, u32)>; 2]> = HashMap::new();
    let mut at = 5;
    while at < words.len() {
        let (len, op) = ((words[at] >> 16) as usize, words[at] & 0xffff);
        if len == 0 {
            break;
        }
        // OpDecorate %id DescriptorSet|Binding literal
        if op == 71 && len == 4 && (words[at + 2] == 34 || words[at + 2] == 33) {
            let slot = (words[at + 2] == 33) as usize;
            by_id.entry(words[at + 1]).or_default()[slot] = Some(((at + 3) as u32, words[at + 3]));
        }
        at += len;
    }
    by_id
        .into_values()
        .filter_map(|[s, b]| {
            let ((so, sv), (bo, bv)) = (s?, b?);
            Some(((sv, bv), (so, bo)))
        })
        .collect()
}

fn descriptor_type(k: BindingKind) -> u8 {
    match k {
        BindingKind::Sampler => 0,
        BindingKind::SampledImage => 2,
        BindingKind::StorageImage => 3,
        BindingKind::UniformTexelBuffer => 4,
        BindingKind::StorageTexelBuffer => 5,
        BindingKind::UniformBuffer => 6,
        BindingKind::StorageBuffer => 7,
    }
}

#[derive(Default)]
struct W(Vec<u8>);

impl W {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u16(&mut self, v: u16) {
        self.0.extend(v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.0.extend(v.to_le_bytes());
    }
    /// An FString: length with the terminator, then ANSI bytes; empty is length 0.
    fn string(&mut self, s: &str) {
        if s.is_empty() {
            return self.u32(0);
        }
        self.u32(s.len() as u32 + 1);
        self.0.extend(s.as_bytes());
        self.0.push(0);
    }
}

struct Global {
    reg: u32,
    kind: BindingKind,
    set: u32,
    binding: u32,
}

struct Ub {
    slot: u32,
    binding: Option<(u32, u32)>,
    resources: Vec<(u16, u16, u16, u8)>,
}

/// Converts one shader. `name` goes into the header's debug name.
pub fn convert(d3d11: &[u8], name: &str) -> Result<Converted, String> {
    convert_with(d3d11, name, false)
}

/// Converts a Vertex Shader with automatic GPU instancing: widens its first non-excluded
/// `<= 17`-vec4 (`Primitive`) constant buffer to 240 instances indexed by `gl_InstanceIndex * 17 + reg`.
pub fn convert_instanced(d3d11: &[u8], name: &str) -> Result<Converted, String> {
    convert_with(d3d11, name, true)
}

fn convert_with(d3d11: &[u8], name: &str, instance_primitive_ub: bool) -> Result<Converted, String> {
    let code = parse_d3d11(d3d11).ok_or("not Unreal D3D11 shader code")?;
    let opts = spirv::Options {
        flip_y: true,
        instance_primitive_ub,
        exclude_cb_mask: code.resource_table_bits | u32::from(code.needs_globals),
        ..Default::default()
    };
    let t = spirv::translate_with(code.dxbc, opts).map_err(|e| e.0)?;
    let offsets = decoration_offsets(&t.words);
    let mut remap = Remap {
        instanced_prim_d3d: t.instanced_primitive_slot.map(|s| s as u16).unwrap_or(NONE),
        ..Default::default()
    };

    let mut globals: Vec<Global> = Vec::new();
    let mut packed: Option<(u32, u32, u32)> = None;
    let mut ubs: Vec<Ub> = Vec::new();
    for b in &t.bindings {
        match b.kind {
            BindingKind::UniformBuffer if b.slot == 0 && code.needs_globals => packed = Some((b.size * 16, b.set, b.binding)),
            BindingKind::UniformBuffer => ubs.push(Ub { slot: b.slot, binding: Some((b.set, b.binding)), resources: Vec::new() }),
            _ => {
                let slots: &mut [u16] = match b.kind {
                    BindingKind::Sampler => &mut remap.sampler,
                    BindingKind::StorageImage | BindingKind::StorageTexelBuffer => &mut remap.uav,
                    BindingKind::StorageBuffer if b.binding >= spirv::BINDING_UAV => &mut remap.uav,
                    _ => &mut remap.srv,
                };
                *slots.get_mut(b.slot as usize).ok_or(format!("register {} out of range", b.slot))? = globals.len() as u16;
                globals.push(Global { reg: b.slot, kind: b.kind, set: b.set, binding: b.binding });
            }
        }
    }
    // Uniform buffers that only carry resources have no constant buffer in the DXBC.
    for ub in 0..32u32 {
        if code.resource_table_bits & (1 << ub) != 0 && !ubs.iter().any(|u| u.slot == ub) {
            ubs.push(Ub { slot: ub, binding: None, resources: Vec::new() });
        }
    }
    ubs.sort_by_key(|u| u.slot);
    for (i, u) in ubs.iter_mut().enumerate() {
        *remap.uniform_buffer.get_mut(u.slot as usize).ok_or(format!("uniform buffer {} out of range", u.slot))? = i as u16;
        for (map, regs, is_sampler) in [(&code.srv_map, &remap.srv[..], false), (&code.sampler_map, &remap.sampler[..], true), (&code.uav_map, &remap.uav[..], false)] {
            for (res, reg) in table_entries(map, u.slot) {
                let g = regs.get(reg as usize).copied().unwrap_or(NONE);
                // A table entry the compiler kept but the shader never reads.
                if g == NONE {
                    continue;
                }
                let kind = globals[g as usize].kind;
                let ty = match kind {
                    _ if is_sampler => UBMT_SAMPLER,
                    BindingKind::SampledImage => UBMT_TEXTURE,
                    BindingKind::StorageImage | BindingKind::StorageTexelBuffer => UBMT_UAV,
                    BindingKind::StorageBuffer if globals[g as usize].binding >= spirv::BINDING_UAV => UBMT_UAV,
                    _ => UBMT_SRV,
                };
                u.resources.push((res, reg as u16, g, ty));
            }
        }
    }

    let off = |set: u32, binding: u32| offsets.get(&(set, binding)).copied().ok_or(format!("no decorations for set {set} binding {binding}"));
    let mut w = W::default();
    // UniformBuffers
    w.u32(ubs.len() as u32);
    for u in &ubs {
        w.u32(code.layout_hashes.get(u.slot as usize).copied().unwrap_or(0));
        w.u16(u.slot as u16);
        w.u8(u.binding.is_none() as u8);
        w.u32(u.resources.len() as u32);
        for &(res, reg, g, ty) in &u.resources {
            w.u16(res);
            w.u16(reg);
            w.u16(g);
            w.u8(ty);
            w.string("");
        }
        w.string("");
    }
    // Globals, one descriptor type each.
    w.u32(globals.len() as u32);
    for (i, g) in globals.iter().enumerate() {
        w.u16(g.reg as u16);
        w.u16(NONE);
        w.u16(i as u16);
        w.u8(0);
        w.string("");
    }
    w.u32(globals.len() as u32);
    for g in &globals {
        w.u8(descriptor_type(g.kind));
    }
    // PackedGlobals and PackedUBs: `$Globals` as one packed buffer, which is what
    // RHISetShaderParameter's buffer index 0 writes into.
    let packed_n = packed.is_some() as u32;
    w.u32(packed_n);
    if let Some((size, _, _)) = packed {
        w.u16((size / 4) as u16);
        w.u8(0);
        w.u8(0);
        w.string("");
    }
    w.u32(packed_n);
    if let Some((size, set, binding)) = packed {
        let (so, bo) = off(set, binding)?;
        w.u32(size);
        w.u16(0);
        w.u8(0);
        w.u32(so);
        w.u32(bo);
    }
    w.u32(0); // InputAttachments
    w.u32(0); // EmulatedUBCopyRanges
    w.u32(0); // EmulatedUBsCopyInfo
    let sigs = crate::sig::read(code.dxbc);
    let in_out_mask = match t.stage {
        1 => sigs.inputs.iter().filter(|e| e.system_value == 0).fold(0u32, |m, e| m | 1 << e.vertex_location()),
        0 => sigs.outputs.iter().filter(|e| e.system_value == crate::sig::sv::TARGET || e.name == "SV_Target").fold(0u32, |m, e| m | 1 << e.register),
        _ => 0,
    };
    w.u32(in_out_mask);
    w.u32(1); // bHasRealUBs, serialized as a 32-bit bool
    let h = crate::hash(code.dxbc).to_le_bytes();
    w.0.extend(h);
    w.0.extend(h);
    w.0.extend(&h[..4]);
    // UniformBufferSpirvInfos, GlobalSpirvInfos; -1 means "nothing to patch".
    w.u32(ubs.len() as u32);
    for u in &ubs {
        let (so, bo) = match u.binding {
            Some((s, b)) => off(s, b)?,
            None => (u32::MAX, u32::MAX),
        };
        w.u32(so);
        w.u32(bo);
    }
    w.u32(globals.len() as u32);
    for g in &globals {
        let (so, bo) = off(g.set, g.binding)?;
        w.u32(so);
        w.u32(bo);
    }
    w.string(name);
    w.u32(t.words.len() as u32);
    for &x in &t.words {
        w.u32(x);
    }
    Ok(Converted { code: w.0, remap, translated: t })
}
