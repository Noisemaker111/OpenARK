//! Sparse Vulkan descriptor-set compaction for HLSL bindless register spaces.
//!
//! UE 5.8.3 emits HLSL `space1000` / `space1001` bindings. In `Direct` binding
//! mode the translator copies the register space into the Vulkan descriptor
//! set (`set = register_space + descriptor_set_offset`), so `OpDecorate`
//! `DescriptorSet 1000` reaches SPIR-V. `1000` is legal SPIR-V, but a
//! `VkPipelineLayout` must provide contiguous set layouts `0..=1000`, which
//! exceeds `VkPhysicalDeviceLimits::maxBoundDescriptorSets` (8 guaranteed by
//! the Vulkan spec, 32 on many GPUs) and fails pipeline creation.
//!
//! This module deterministically compacts sparse raw sets to dense physical
//! sets `0, 1, 2, ...` by sorted rank, rewriting only the `DescriptorSet`
//! decoration literal in place. Modules whose sets are all already below
//! `max_sets` take a zero-op identity fast path (no word changes), preserving
//! the existing VS-offset-0 / PS-offset-1 pipeline convention. Graphics
//! pipelines must compact VS+PS *jointly* ([`compact_translated_shaders_joint`]
//! or [`apply_set_map_to_shader`] with the `PipelineLayoutSpec::set_remap`
//! table from `ark-vk-pipeline::pso_map`) so shared logical spaces map
//! identically across stages. Every rewritten module is re-validated
//! (structural + `spirv-val` when present) and compaction fails closed on
//! any error without mutating the input.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::translator::{TranslatedShader, VulkanDescriptorKind};
use crate::validate::validate_spirv;

/// Guaranteed Vulkan minimum for `maxBoundDescriptorSets`; compacting to at
/// most this many sets works on every Vulkan 1.3 device.
pub const DEFAULT_MAX_DESCRIPTOR_SETS: u32 = 8;

const SPIRV_MAGIC: u32 = 0x0723_0203;
const OP_DECORATE: u32 = 71;
const DECORATION_DESCRIPTOR_SET: u32 = 34;

#[derive(Debug, Error)]
pub enum SetRemapError {
    #[error("malformed SPIR-V: {0}")]
    Malformed(String),
    #[error("descriptor set {set} has no entry in the compaction map")]
    UnmappedDescriptorSet { set: u32 },
    #[error("descriptor set count {count} exceeds max descriptor sets ({max_sets})")]
    TooManyDescriptorSets { count: usize, max_sets: u32 },
    #[error("compacted SPIR-V failed validation: {0}")]
    ValidationFailed(String),
    #[error("max descriptor sets must be at least 1, got {0}")]
    InvalidMaxSets(u32),
}

/// Outcome of compacting one SPIR-V module.
#[derive(Debug, Clone)]
pub struct CompactedModule {
    pub spirv: Vec<u32>,
    /// Logical (raw) -> physical (compacted) descriptor set map applied.
    pub set_map: BTreeMap<u32, u32>,
    /// `false` on the zero-op identity fast path (`spirv` is untouched input).
    pub changed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetRemapReport {
    pub raw_sets: Vec<u32>,
    pub set_map: BTreeMap<u32, u32>,
    pub changed: bool,
}

fn check_header(words: &[u32]) -> Result<(), SetRemapError> {
    if words.len() < 5 {
        return Err(SetRemapError::Malformed(format!(
            "SPIR-V shorter than 5-word header ({} words)",
            words.len()
        )));
    }
    if words[0] != SPIRV_MAGIC {
        return Err(SetRemapError::Malformed(format!(
            "invalid SPIR-V magic 0x{:08x}",
            words[0]
        )));
    }
    Ok(())
}

/// Word indices of every `DescriptorSet` literal operand in `OpDecorate`
/// instructions (the operand after target id and decoration kind).
fn descriptor_set_operand_indices(words: &[u32]) -> Result<Vec<usize>, SetRemapError> {
    check_header(words)?;
    let mut out = Vec::new();
    let mut idx = 5usize;
    while idx < words.len() {
        let head = words[idx];
        let op = head & 0xFFFF;
        let count = (head >> 16) as usize;
        if count == 0 || idx + count > words.len() {
            return Err(SetRemapError::Malformed(format!(
                "malformed instruction at word {idx}: opcode={op} word_count={count} total={}",
                words.len()
            )));
        }
        if op == OP_DECORATE && count >= 4 && words[idx + 2] == DECORATION_DESCRIPTOR_SET {
            out.push(idx + 3);
        }
        idx += count;
    }
    Ok(out)
}

/// Sorted unique raw descriptor sets declared via `OpDecorate ... DescriptorSet`.
pub fn descriptor_sets_in(words: &[u32]) -> Result<BTreeSet<u32>, SetRemapError> {
    let sets = descriptor_set_operand_indices(words)?
        .into_iter()
        .map(|i| words[i])
        .collect();
    Ok(sets)
}

/// Deterministic dense map: sorted unique raw sets ranked to `0, 1, 2, ...`.
pub fn build_dense_set_map(
    raw_sets: &BTreeSet<u32>,
    max_sets: u32,
) -> Result<BTreeMap<u32, u32>, SetRemapError> {
    if max_sets == 0 {
        return Err(SetRemapError::InvalidMaxSets(max_sets));
    }
    if raw_sets.len() > max_sets as usize {
        return Err(SetRemapError::TooManyDescriptorSets {
            count: raw_sets.len(),
            max_sets,
        });
    }
    Ok(raw_sets
        .iter()
        .enumerate()
        .map(|(rank, &raw)| (raw, rank as u32))
        .collect())
}

/// Identity map when every set is already `< max_sets` (zero-op fast path),
/// otherwise the dense rank map over the union of `raw_sets`.
pub fn build_set_map(
    raw_sets: &BTreeSet<u32>,
    max_sets: u32,
) -> Result<BTreeMap<u32, u32>, SetRemapError> {
    if max_sets == 0 {
        return Err(SetRemapError::InvalidMaxSets(max_sets));
    }
    if raw_sets.iter().all(|&s| s < max_sets) {
        return Ok(raw_sets.iter().map(|&s| (s, s)).collect());
    }
    build_dense_set_map(raw_sets, max_sets)
}

/// Map over the union of descriptor sets across `modules`, so VS+PS stages of
/// one graphics pipeline share one logical -> physical table.
pub fn build_joint_set_map(
    modules: &[&[u32]],
    max_sets: u32,
) -> Result<BTreeMap<u32, u32>, SetRemapError> {
    let mut union = BTreeSet::new();
    for module in modules {
        union.extend(descriptor_sets_in(module)?);
    }
    build_set_map(&union, max_sets)
}

/// Rewrite every `DescriptorSet` literal in `words` through `set_map`.
/// Fails closed if a decoration's set has no map entry. Does not validate;
/// callers that persist/execute the result use the `compact_*` entry points.
pub fn apply_set_map(
    words: &[u32],
    set_map: &BTreeMap<u32, u32>,
) -> Result<Vec<u32>, SetRemapError> {
    let indices = descriptor_set_operand_indices(words)?;
    let mut out = words.to_vec();
    for i in indices {
        let raw = out[i];
        let physical = set_map
            .get(&raw)
            .copied()
            .ok_or(SetRemapError::UnmappedDescriptorSet { set: raw })?;
        out[i] = physical;
    }
    Ok(out)
}

fn validate_or_err(words: &[u32]) -> Result<(), SetRemapError> {
    let report = validate_spirv(words, false);
    if report.valid {
        Ok(())
    } else {
        Err(SetRemapError::ValidationFailed(
            report
                .message
                .unwrap_or_else(|| "unknown validation failure".to_string()),
        ))
    }
}

fn is_identity(set_map: &BTreeMap<u32, u32>) -> bool {
    set_map.iter().all(|(&raw, &physical)| raw == physical)
}

/// Compact one SPIR-V module. Zero-op (input words returned unchanged) when
/// all descriptor sets are already `< max_sets`.
pub fn compact_descriptor_sets(
    words: &[u32],
    max_sets: u32,
) -> Result<CompactedModule, SetRemapError> {
    let raw = descriptor_sets_in(words)?;
    let set_map = build_set_map(&raw, max_sets)?;
    if is_identity(&set_map) {
        validate_or_err(words)?;
        return Ok(CompactedModule {
            spirv: words.to_vec(),
            set_map,
            changed: false,
        });
    }
    let spirv = apply_set_map(words, &set_map)?;
    validate_or_err(&spirv)?;
    Ok(CompactedModule {
        spirv,
        set_map,
        changed: true,
    })
}

/// Compact several SPIR-V modules under one shared logical -> physical map.
/// All-or-nothing: on any error no module is returned.
pub fn compact_descriptor_sets_joint(
    modules: &[&[u32]],
    max_sets: u32,
) -> Result<Vec<CompactedModule>, SetRemapError> {
    let set_map = build_joint_set_map(modules, max_sets)?;
    let changed = !is_identity(&set_map);
    let mut out = Vec::with_capacity(modules.len());
    for module in modules {
        let spirv = apply_set_map(module, &set_map)?;
        validate_or_err(&spirv)?;
        out.push(CompactedModule {
            spirv,
            set_map: set_map.clone(),
            changed,
        });
    }
    Ok(out)
}

fn binding_sets(shader: &TranslatedShader) -> BTreeSet<u32> {
    shader
        .bindings
        .iter()
        .filter(|b| b.vk_descriptor != VulkanDescriptorKind::PushConstants)
        .map(|b| b.vk_set)
        .collect()
}

fn remapped_bindings(
    shader: &TranslatedShader,
    set_map: &BTreeMap<u32, u32>,
) -> Result<Vec<crate::translator::BoundResource>, SetRemapError> {
    let mut bindings = shader.bindings.clone();
    for b in &mut bindings {
        if b.vk_descriptor == VulkanDescriptorKind::PushConstants {
            continue;
        }
        b.vk_set = *set_map
            .get(&b.vk_set)
            .ok_or(SetRemapError::UnmappedDescriptorSet { set: b.vk_set })?;
    }
    bindings.sort_by_key(|b| {
        (
            b.vk_set,
            b.vk_binding,
            b.class,
            b.d3d_space,
            b.d3d_register,
            b.is_bindless_heap,
        )
    });
    Ok(bindings)
}

/// Apply an existing logical -> physical map (e.g. the
/// `PipelineLayoutSpec::set_remap` table built by `pso_map`, whose union also
/// covers root-signature-only sets) to one translated shader: rewrites its
/// SPIR-V `DescriptorSet` decorations and `BoundResource::vk_set` reflection,
/// validating the result before committing. Mutates nothing on error.
pub fn apply_set_map_to_shader(
    shader: &mut TranslatedShader,
    set_map: &BTreeMap<u32, u32>,
) -> Result<(), SetRemapError> {
    let spirv = apply_set_map(&shader.spirv, set_map)?;
    validate_or_err(&spirv)?;
    let bindings = remapped_bindings(shader, set_map)?;
    shader.spirv = spirv;
    shader.bindings = bindings;
    Ok(())
}

/// Jointly compact a set of translated shaders (e.g. VS+PS of one graphics
/// pipeline) under one shared map. Unions both SPIR-V decorations and
/// reflected binding sets; all-or-nothing (no shader is mutated on error).
/// Returns the logical -> physical map.
pub fn compact_translated_shaders_joint(
    shaders: &mut [&mut TranslatedShader],
    max_sets: u32,
) -> Result<BTreeMap<u32, u32>, SetRemapError> {
    let mut union = BTreeSet::new();
    for shader in shaders.iter() {
        union.extend(descriptor_sets_in(&shader.spirv)?);
        union.extend(binding_sets(shader));
    }
    let set_map = build_set_map(&union, max_sets)?;

    // Compute and validate every output before committing any mutation.
    let mut staged: Vec<(Vec<u32>, Vec<crate::translator::BoundResource>)> =
        Vec::with_capacity(shaders.len());
    for shader in shaders.iter() {
        let spirv = apply_set_map(&shader.spirv, &set_map)?;
        validate_or_err(&spirv)?;
        let bindings = remapped_bindings(shader, &set_map)?;
        staged.push((spirv, bindings));
    }
    for (shader, (spirv, bindings)) in shaders.iter_mut().zip(staged) {
        shader.spirv = spirv;
        shader.bindings = bindings;
    }
    Ok(set_map)
}

/// Compact a single translated shader (compute/mesh or standalone use).
/// For graphics VS+PS pairs use [`compact_translated_shaders_joint`].
pub fn compact_translated_shader(
    shader: &mut TranslatedShader,
    max_sets: u32,
) -> Result<BTreeMap<u32, u32>, SetRemapError> {
    compact_translated_shaders_joint(&mut [shader], max_sets)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::difftest::{FIXTURE_CS_ALU, FIXTURE_VS_MAT};
    use crate::translator::{translate_dxil, TranslateOptions};
    use crate::validate::validate_spirv;

    const OP_ENTRY_POINT: u32 = 15;
    const DECORATION_BINDING: u32 = 33;

    fn inst(op: u32, operands: &[u32]) -> Vec<u32> {
        let mut v = vec![(((operands.len() + 1) as u32) << 16) | op];
        v.extend_from_slice(operands);
        v
    }

    /// Synthetic (not spirv-val-complete) module carrying DescriptorSet
    /// decorations for `sets` plus a Binding decoy that must never be touched.
    fn synthetic(sets: &[u32]) -> Vec<u32> {
        let mut words = vec![SPIRV_MAGIC, 0x0001_0600, 0, 64, 0];
        words.extend(inst(OP_ENTRY_POINT, &[0, 1, 0x006e_6961])); // "main"
        for (i, &set) in sets.iter().enumerate() {
            // OpDecorate <var> DescriptorSet <set>; OpDecorate <var> Binding <set>
            words.extend(inst(OP_DECORATE, &[100 + i as u32, DECORATION_DESCRIPTOR_SET, set]));
            words.extend(inst(OP_DECORATE, &[100 + i as u32, DECORATION_BINDING, set]));
        }
        words
    }

    fn set_operand_indices(words: &[u32]) -> Vec<usize> {
        descriptor_set_operand_indices(words).expect("well-formed synthetic module")
    }

    #[test]
    fn sparse_sets_compact_deterministically_to_dense() {
        let raw: BTreeSet<u32> = [1001, 0, 1000].into_iter().collect();
        let map = build_dense_set_map(&raw, 8).expect("dense map");
        assert_eq!(map, BTreeMap::from([(0, 0), (1000, 1), (1001, 2)]));

        let words = synthetic(&[0, 1000, 1001, 1000]);
        let out = apply_set_map(&words, &map).expect("apply");
        let got: Vec<u32> = set_operand_indices(&out).iter().map(|&i| out[i]).collect();
        assert_eq!(got, vec![0, 1, 2, 1]);
        // Binding decorations keep their raw values (only DescriptorSet
        // literals are rewritten).
        let binding_idx: Vec<usize> = (0..out.len()).filter(|&i| out[i] == 1001).collect();
        assert!(!binding_idx.is_empty(), "binding decoys keep their raw values");
    }

    #[test]
    fn small_sets_take_identity_fast_path() {
        let raw: BTreeSet<u32> = [0, 1, 5].into_iter().collect();
        let map = build_set_map(&raw, 8).expect("identity map");
        assert_eq!(map, BTreeMap::from([(0, 0), (1, 1), (5, 5)]));
        assert!(is_identity(&map));
    }

    #[test]
    fn too_many_sets_and_unmapped_sets_fail_closed() {
        let raw: BTreeSet<u32> = (0..9).collect();
        assert!(matches!(
            build_dense_set_map(&raw, 8),
            Err(SetRemapError::TooManyDescriptorSets { count: 9, max_sets: 8 })
        ));
        assert!(matches!(
            build_dense_set_map(&BTreeSet::new(), 0),
            Err(SetRemapError::InvalidMaxSets(0))
        ));
        let words = synthetic(&[1000]);
        assert!(matches!(
            apply_set_map(&words, &BTreeMap::from([(0, 0)])),
            Err(SetRemapError::UnmappedDescriptorSet { set: 1000 })
        ));
    }

    #[test]
    fn malformed_modules_fail_closed() {
        assert!(matches!(
            descriptor_sets_in(&[]),
            Err(SetRemapError::Malformed(_))
        ));
        assert!(matches!(
            descriptor_sets_in(&[0xDEAD_BEEF, 0, 0, 1, 0]),
            Err(SetRemapError::Malformed(_))
        ));
        // Truncated instruction: word_count runs past the end.
        let mut bad = synthetic(&[0]);
        bad[5] = (99 << 16) | OP_ENTRY_POINT;
        assert!(matches!(
            descriptor_sets_in(&bad),
            Err(SetRemapError::Malformed(_))
        ));
    }

    /// Rewrite every DescriptorSet literal in a real module to `raw`, in
    /// rotation, simulating HLSL `space<raw>` allocation.
    fn sparsify(spirv: &[u32], raws: &[u32]) -> Vec<u32> {
        let mut out = spirv.to_vec();
        for (n, i) in descriptor_set_operand_indices(spirv)
            .expect("fixture spirv")
            .into_iter()
            .enumerate()
        {
            out[i] = raws[n % raws.len()];
        }
        out
    }

    #[test]
    fn real_shader_sparse_sets_compact_and_revalidate() {
        let mut shader = translate_dxil(FIXTURE_CS_ALU, &TranslateOptions::default()).unwrap();
        let original = shader.spirv.clone();
        shader.spirv = sparsify(&original, &[1000, 1001]);
        let sparse_sets = descriptor_sets_in(&shader.spirv).unwrap();
        assert!(
            sparse_sets.iter().all(|&s| s >= 1000),
            "fixture should simulate space1000/1001, got {sparse_sets:?}"
        );
        for b in &mut shader.bindings {
            if b.vk_descriptor != VulkanDescriptorKind::PushConstants {
                b.vk_set = 1000;
            }
        }

        let map = compact_translated_shader(&mut shader, DEFAULT_MAX_DESCRIPTOR_SETS)
            .expect("sparse shader compacts");
        assert_eq!(map.values().max(), Some(&(map.len() as u32 - 1)));
        assert!(map.values().all(|&phys| phys < 8), "physical sets 0..7: {map:?}");
        assert!(validate_spirv(&shader.spirv, false).valid, "compacted spirv-val clean");
        let compacted_sets = descriptor_sets_in(&shader.spirv).unwrap();
        assert!(
            compacted_sets.iter().all(|&s| s < 8),
            "no sparse sets remain: {compacted_sets:?}"
        );
        assert!(
            shader
                .bindings
                .iter()
                .filter(|b| b.vk_descriptor != VulkanDescriptorKind::PushConstants)
                .all(|b| b.vk_set < 8),
            "reflected vk_set values compacted too"
        );
    }

    #[test]
    fn joint_vs_ps_compaction_keeps_shared_sets_aligned() {
        let mut vs = translate_dxil(FIXTURE_VS_MAT, &TranslateOptions::default()).unwrap();
        let mut ps = translate_dxil(
            FIXTURE_VS_MAT,
            &TranslateOptions {
                descriptor_set_offset: 1,
                ..TranslateOptions::default()
            },
        )
        .unwrap();
        // Simulate VS space1000 and PS space1001 (post-offset raw sets).
        // The VS fixture emits a single surviving DescriptorSet decoration,
        // so every decoration/binding takes the sparse value; the dense
        // four-set union case is covered synthetically below.
        vs.spirv = sparsify(&vs.spirv, &[1000]);
        ps.spirv = sparsify(&ps.spirv, &[1001]);
        for b in &mut vs.bindings {
            if b.vk_descriptor != VulkanDescriptorKind::PushConstants {
                b.vk_set = 1000;
            }
        }
        for b in &mut ps.bindings {
            if b.vk_descriptor != VulkanDescriptorKind::PushConstants {
                b.vk_set = 1001;
            }
        }

        let map = compact_translated_shaders_joint(
            &mut [&mut vs, &mut ps],
            DEFAULT_MAX_DESCRIPTOR_SETS,
        )
        .expect("joint compaction");
        assert_eq!(
            map,
            BTreeMap::from([(1000, 0), (1001, 1)]),
            "one shared map: VS 1000->0, PS 1001->1 (no per-stage collision)"
        );
        assert!(validate_spirv(&vs.spirv, false).valid);
        assert!(validate_spirv(&ps.spirv, false).valid);
        let vs_sets = descriptor_sets_in(&vs.spirv).unwrap();
        let ps_sets = descriptor_sets_in(&ps.spirv).unwrap();
        assert_eq!(vs_sets, BTreeSet::from([0]), "VS physical {vs_sets:?}");
        assert_eq!(ps_sets, BTreeSet::from([1]), "PS physical {ps_sets:?}");
        assert!(
            vs.bindings
                .iter()
                .filter(|b| b.vk_descriptor != VulkanDescriptorKind::PushConstants)
                .all(|b| b.vk_set == 0)
        );
        assert!(
            ps.bindings
                .iter()
                .filter(|b| b.vk_descriptor != VulkanDescriptorKind::PushConstants)
                .all(|b| b.vk_set == 1)
        );

        // Synthetic four-set union {0, 1001...} -> dense {0,1,2,3} under one map.
        let joint = build_joint_set_map(
            &[&synthetic(&[0, 1000]), &synthetic(&[1, 1001])],
            DEFAULT_MAX_DESCRIPTOR_SETS,
        )
        .expect("synthetic joint map");
        assert_eq!(joint, BTreeMap::from([(0, 0), (1, 1), (1000, 2), (1001, 3)]));
    }

    #[test]
    fn joint_compaction_is_all_or_nothing_on_error() {
        let mut vs = translate_dxil(FIXTURE_VS_MAT, &TranslateOptions::default()).unwrap();
        let before = vs.spirv.clone();
        let mut bad = vs.clone();
        bad.spirv = vec![0xDEAD_BEEF, 0, 0, 1, 0];
        assert!(compact_translated_shaders_joint(
            &mut [&mut vs, &mut bad],
            DEFAULT_MAX_DESCRIPTOR_SETS
        )
        .is_err());
        assert_eq!(vs.spirv, before, "first shader untouched when a sibling fails");
    }

    #[test]
    fn normal_shader_is_zero_op() {
        let mut shader = translate_dxil(FIXTURE_CS_ALU, &TranslateOptions::default()).unwrap();
        let before = shader.spirv.clone();
        let map = compact_translated_shader(&mut shader, DEFAULT_MAX_DESCRIPTOR_SETS).unwrap();
        assert!(is_identity(&map), "small sets keep identity map: {map:?}");
        assert_eq!(shader.spirv, before, "zero-op fast path leaves words unchanged");
    }

    #[test]
    fn word_level_joint_compaction_shares_one_map() {
        // Real spirv from two stages; word-level joint API must agree with
        // the translated-shader joint API map.
        let vs = translate_dxil(FIXTURE_VS_MAT, &TranslateOptions::default()).unwrap();
        let ps = translate_dxil(
            FIXTURE_VS_MAT,
            &TranslateOptions {
                descriptor_set_offset: 1,
                ..TranslateOptions::default()
            },
        )
        .unwrap();
        let vs_sparse = sparsify(&vs.spirv, &[1000]);
        let ps_sparse = sparsify(&ps.spirv, &[1001]);
        let out = compact_descriptor_sets_joint(
            &[&vs_sparse, &ps_sparse],
            DEFAULT_MAX_DESCRIPTOR_SETS,
        )
        .expect("word-level joint compaction");
        assert_eq!(out[0].set_map, out[1].set_map, "one shared map");
        assert_eq!(out[0].set_map, BTreeMap::from([(1000, 0), (1001, 1)]));
        assert!(out.iter().all(|m| m.changed));
        assert!(out.iter().all(|m| validate_spirv(&m.spirv, false).valid));
    }
}
