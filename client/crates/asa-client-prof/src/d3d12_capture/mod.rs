//! Opt-in D3D12 shader, PSO, root-signature, resource/descriptor, pass-timeline, and
//! pass-boundary render-target readback frame capture (`ASA_CAPTURE_D3D12_FRAME=1`, default OFF
//! with zero overhead).
//!
//! Module layout:
//! - [`container`]: pure FIPS 180-4 SHA-256, DXBC/DXIL container & `RTS0` root-signature parsers,
//!   and PIX/RDG event name decoder.
//! - [`pso_stream`]: pure bounds-checked `D3D12_PIPELINE_STATE_STREAM_DESC` subobject decoder +
//!   Win64 compile-time ABI proofs.
//! - [`resources`]: committed/placed texture & buffer registry, GPU VA resolution, sampler &
//!   descriptor view tracking, command-list root/IA bindings, and `ASA_CAPTURE_PASS_FILTER`.
//! - [`dump`]: row-pitch RT unpacking, pure-Rust RGBA8 PNG encoder, atomic `manifest.json` +
//!   `shaders/` + `rootsigs/` + `passes/` flush, and bounded GPU readback helper.
//! - `hooks` (`#[cfg(windows)]`): opt-in `FD3D12Viewport::PresentChecked` detour and COM vtable
//!   hooks with atomic reverse-order restore on `detach()`.

pub mod container;
pub mod dump;
#[cfg(windows)]
pub mod hooks;
pub(crate) mod lifetime;
pub mod pso_stream;
pub mod readback_aov;
pub mod resources;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::RwLock;
use std::sync::atomic::{AtomicUsize, Ordering};

pub use container::{
    ContainerFormat, ContainerParseError, PIX_EVENT_ANSI_VERSION, PIX_EVENT_PIX3BLOB_VERSION,
    PIX_EVENT_UNICODE_VERSION, ParsedRootSignature, ParsedShaderContainer, ShaderModel, ShaderPartInfo, ShaderStage,
    decode_pix_event_name, parse_root_signature_blob, parse_shader_container, sha256_bytes, sha256_hex,
};
pub use dump::{
    FlushReport, MAX_FRAME_RT_READBACK_BYTES, MAX_RT_READBACK_BYTES, MAX_RT_READBACKS_PER_FRAME, RtReadbackCapture,
    RtReadbackError, RtReadbackMetadata, dxgi_format_bpp, encode_rgba8_png, flush_capture_atomic,
    sanitize_pass_filename, serialize_manifest_json, serialize_rt_meta_json, unpack_rt_to_rgba8,
};
pub use pso_stream::{
    BlendStateSummary, DecodedPipelineStream, DepthStencilStateSummary, RasterizerStateSummary,
    RenderTargetBlendSummary, SampleDescSummary, ShaderBytecodeRef, StreamDecodeError, decode_pipeline_state_stream,
    subobject_type,
};
pub use readback_aov::{
    AovBinding, AovDimension, AovKind, AovPassContext, DEFAULT_MAX_AOV_COUNT, DEFAULT_MAX_AOV_FRAME_BYTES,
    DEFAULT_MAX_AOV_PER_RT_BYTES, ENV_CAPTURE_RT_MAX_BYTES, ENV_CAPTURE_RT_MAX_COUNT, ENV_CAPTURE_RT_MAX_PER_RT_BYTES,
    MAX_LUT_READBACKS_PER_FRAME, ReadbackCaps, claim_lut_readback, depth_to_rgba8, expand_single_handle_range,
    footprint_plane_bpp, is_depth_format, is_lut_capture_transition, lut_slot_label, pack_tightly_packed,
    raw_format_bpp, resolve_aov_bindings, tight_layout,
};
pub use resources::{
    CmdListBindings, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS_BIT, D3D12_HEAP_FLAG_DENY_BUFFERS_BIT,
    D3D12_HEAP_FLAG_DENY_NON_RT_DS_TEXTURES_BIT, D3D12_HEAP_FLAG_DENY_RT_DS_TEXTURES_BIT, D3D12_HEAP_FLAG_SHARED_BIT,
    D3D12_HEAP_FLAG_SHARED_CROSS_ADAPTER_BIT, D3D12_HEAP_TYPE_DEFAULT, D3D12_HEAP_TYPE_READBACK,
    D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL_BIT, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET_BIT,
    DescriptorViewKind, DescriptorViewRecord, IndexBufferBinding, MAX_PASS_ROOT_BINDINGS, MAX_TRACKED_RESOURCES,
    MAX_TRACKED_SAMPLERS, PassBindingSummary, PassFilter, ResourceDescRecord, ResourceDimension, ResourceOrigin,
    ResourceRegistry, RootBindKind, RootBindingRecord, SamplerDescRecord, VertexBufferBinding,
    promoted_shared_heap_flags, should_promote_shared_heap, should_promote_shared_heap_desc,
    try_promoted_then_fallback,
};

/// Opt-in environment flag enabling D3D12 shader/PSO/pass capture (must be `"1"`).
pub const ENV_CAPTURE_FRAME: &str = "ASA_CAPTURE_D3D12_FRAME";
/// Optional explicit present-frame index to capture (`u64`); unset = capture once world settles.
pub const ENV_CAPTURE_FRAME_INDEX: &str = "ASA_CAPTURE_D3D12_FRAME_INDEX";
/// Optional minimum number of consecutive `world_active` Present frames before triggering capture
/// when `ASA_CAPTURE_D3D12_FRAME_INDEX` is unset (defaults to `120` to skip map-load frames).
pub const ENV_CAPTURE_MIN_WORLD_FRAMES: &str = "ASA_CAPTURE_D3D12_MIN_WORLD_FRAMES";
/// Optional output directory for `manifest.json`, `shaders/`, `rootsigs/`, and `passes/`.
pub const ENV_CAPTURE_OUT: &str = "ASA_CAPTURE_D3D12_OUT";
/// Optional substring (or comma-separated substrings) filtering targeted passes for RT readback.
pub const ENV_CAPTURE_PASS_FILTER: &str = "ASA_CAPTURE_PASS_FILTER";
/// Alternate alias accepted for `ASA_CAPTURE_PASS_FILTER`.
pub const ENV_CAPTURE_PASS_FILTER_ALIAS: &str = "ASA_CAPTURE_D3D12_PASS_FILTER";
/// Opt-in flag enabling bounded GPU color RT readback at matching RDG pass boundaries (`"1"`).
pub const ENV_CAPTURE_RT_READBACK: &str = "ASA_CAPTURE_RT_READBACK";
/// Alternate alias accepted for `ASA_CAPTURE_RT_READBACK`.
pub const ENV_CAPTURE_RT_READBACK_ALIAS: &str = "ASA_CAPTURE_D3D12_RT_READBACK";
/// Default output directory when `ASA_CAPTURE_D3D12_OUT` is unset.
pub const DEFAULT_CAPTURE_OUT: &str = ".runs/d3d12-capture/frame";
/// Default consecutive `world_active` Present frames to wait when `ASA_CAPTURE_D3D12_FRAME_INDEX` is unset.
pub const DEFAULT_MIN_WORLD_FRAMES: u64 = 120;

/// Current manifest schema version consumed by downstream DXIL->SPIR-V & pass replay tooling.
pub const MANIFEST_SCHEMA_VERSION: u32 = 1;

/// Inline lock-free cache capacity for hot per-vtable lookups before consulting the unlimited
/// `RwLock<Option<HashMap<usize, usize>>>` spillover table.
const VTABLE_FAST_INLINE_SLOTS: usize = 16;
/// Sentinel stored in `uniform_orig` once two or more distinct `orig_fn` pointers are registered.
const VTABLE_MIXED_ORIG_SENTINEL: usize = 1;

const MAX_CAPTURE_EVENTS: usize = 65_536;

/// Throttles per-instance dynamic CL vtable hook logs so NVIDIA's per-command-list heap vtables
/// (500+ identical instances) never spam `client.log`: logs the first 8 individually and periodic
/// summary milestones thereafter.
#[inline]
pub const fn should_log_dynamic_cl_vtable(cl_vtables_total: usize) -> bool {
    cl_vtables_total <= 8
        || cl_vtables_total == 16
        || cl_vtables_total == 64
        || cl_vtables_total == 256
        || (cl_vtables_total > 0 && cl_vtables_total % 512 == 0)
}

// =============================================================================
// 0. Zero-Saturation Per-Vtable Original Dispatch Table (Direct / Compute / Open / Closed)
// =============================================================================

/// Zero-saturation `(vtable_ptr -> orig_fn_ptr)` dispatch table for COM hook slots shared across
/// arbitrarily many COM vtables (including NVIDIA's 500+ per-instance heap-backed command-list
/// vtables, Direct vs Compute, Open vs Closed, and Agility SDK wrappers):
/// - **O(1) lock-free fast path**: when all hooked vtables share one `orig_fn` pointer (the common
///   NVIDIA heap-vtable case), `lookup()` resolves in a single `Acquire` atomic load.
/// - **Inline lock-free cache + unlimited `RwLock<Option<HashMap<usize, usize>>>` spillover**:
///   when vtables have distinct `orig_fn` pointers, never saturates and never drops a vtable.
pub struct VtableOrigTable {
    /// `0` = empty, `> 1` = single shared `orig_fn` for all entries, `1` = mixed distinct `orig_fn`s.
    uniform_orig: AtomicUsize,
    /// First registered `orig_fn`, used as fallback by `lookup()` for unexpected wrapper vtables.
    first_orig: AtomicUsize,
    /// Total count of distinct registered COM vtable pointers.
    count: AtomicUsize,
    /// Lock-free inline cache of the first [`VTABLE_FAST_INLINE_SLOTS`] distinct vtables.
    fast_vtables: [AtomicUsize; VTABLE_FAST_INLINE_SLOTS],
    fast_origs: [AtomicUsize; VTABLE_FAST_INLINE_SLOTS],
    /// Authoritative unlimited `(vtable -> orig_fn)` map (lazily allocated on first insert).
    spill: RwLock<Option<HashMap<usize, usize>>>,
}

impl Default for VtableOrigTable {
    fn default() -> Self {
        Self::new()
    }
}

impl VtableOrigTable {
    pub const fn new() -> Self {
        Self {
            uniform_orig: AtomicUsize::new(0),
            first_orig: AtomicUsize::new(0),
            count: AtomicUsize::new(0),
            fast_vtables: [const { AtomicUsize::new(0) }; VTABLE_FAST_INLINE_SLOTS],
            fast_origs: [const { AtomicUsize::new(0) }; VTABLE_FAST_INLINE_SLOTS],
            spill: RwLock::new(None),
        }
    }

    /// Returns `true` when all registered vtables share a single `orig_fn` (O(1) lock-free path).
    #[inline]
    pub fn is_uniform(&self) -> bool {
        self.uniform_orig.load(Ordering::Acquire) > VTABLE_MIXED_ORIG_SENTINEL
    }

    /// Inserts `(vtable, orig_fn)` if `vtable` is not already present.
    /// Returns `true` for every valid `(vtable > 1, orig_fn > 1)` (NEVER saturates or drops),
    /// and `false` only for invalid pointers (`vtable <= 1 || orig_fn <= 1`).
    pub fn insert(&self, vtable: usize, orig_fn: usize) -> bool {
        if vtable <= VTABLE_MIXED_ORIG_SENTINEL || orig_fn <= VTABLE_MIXED_ORIG_SENTINEL {
            return false;
        }
        // Fast lock-free hit for already-cached hot vtables.
        for i in 0..VTABLE_FAST_INLINE_SLOTS {
            let cur = self.fast_vtables[i].load(Ordering::Acquire);
            if cur == vtable {
                return true;
            }
            if cur == 0 {
                break;
            }
        }

        let mut guard = self.spill.write().unwrap_or_else(|e| e.into_inner());
        let map = guard.get_or_insert_with(HashMap::new);
        if map.contains_key(&vtable) {
            return true;
        }
        map.insert(vtable, orig_fn);

        // Publish original BEFORE returning so concurrent callers after vtable patch always see it.
        let _ = self
            .first_orig
            .compare_exchange(0, orig_fn, Ordering::AcqRel, Ordering::Acquire);
        let cur_uniform = self.uniform_orig.load(Ordering::Acquire);
        if cur_uniform == 0 {
            self.uniform_orig.store(orig_fn, Ordering::Release);
        } else if cur_uniform != orig_fn && cur_uniform != VTABLE_MIXED_ORIG_SENTINEL {
            self.uniform_orig.store(VTABLE_MIXED_ORIG_SENTINEL, Ordering::Release);
        }

        // Populate inline fast cache while holding the write lock (sequentially filled).
        for i in 0..VTABLE_FAST_INLINE_SLOTS {
            if self.fast_vtables[i].load(Ordering::Acquire) == 0 {
                self.fast_origs[i].store(orig_fn, Ordering::Release);
                self.fast_vtables[i].store(vtable, Ordering::Release);
                break;
            }
        }
        self.count.store(map.len(), Ordering::Release);
        true
    }

    /// Updates `orig_fn` for an already-registered `vtable`, or inserts it if absent.
    pub fn upsert(&self, vtable: usize, orig_fn: usize) -> bool {
        if vtable <= VTABLE_MIXED_ORIG_SENTINEL || orig_fn <= VTABLE_MIXED_ORIG_SENTINEL {
            return false;
        }
        let mut guard = self.spill.write().unwrap_or_else(|e| e.into_inner());
        let map = guard.get_or_insert_with(HashMap::new);
        let existed = map.insert(vtable, orig_fn).is_some();

        let mut updated_fast = false;
        for i in 0..VTABLE_FAST_INLINE_SLOTS {
            let cur = self.fast_vtables[i].load(Ordering::Acquire);
            if cur == vtable {
                self.fast_origs[i].store(orig_fn, Ordering::Release);
                updated_fast = true;
                break;
            }
            if cur == 0 {
                if !existed {
                    self.fast_origs[i].store(orig_fn, Ordering::Release);
                    self.fast_vtables[i].store(vtable, Ordering::Release);
                    updated_fast = true;
                }
                break;
            }
        }
        let _ = updated_fast;

        if map.len() == 1 {
            self.first_orig.store(orig_fn, Ordering::Release);
            self.uniform_orig.store(orig_fn, Ordering::Release);
        } else {
            let _ = self
                .first_orig
                .compare_exchange(0, orig_fn, Ordering::AcqRel, Ordering::Acquire);
            let all_same = map.values().all(|&v| v == orig_fn);
            self.uniform_orig.store(
                if all_same { orig_fn } else { VTABLE_MIXED_ORIG_SENTINEL },
                Ordering::Release,
            );
        }
        self.count.store(map.len(), Ordering::Release);
        true
    }

    /// Exact lookup by COM vtable pointer (`None` if `vtable` was never registered).
    /// Lock-free when the inline cache hits or has room; shared `RwLock::read` on spillover.
    #[inline]
    pub fn lookup_exact(&self, vtable: usize) -> Option<usize> {
        if vtable <= VTABLE_MIXED_ORIG_SENTINEL {
            return None;
        }
        for i in 0..VTABLE_FAST_INLINE_SLOTS {
            let vt = self.fast_vtables[i].load(Ordering::Acquire);
            if vt == vtable {
                let fn_ptr = self.fast_origs[i].load(Ordering::Acquire);
                return (fn_ptr > VTABLE_MIXED_ORIG_SENTINEL).then_some(fn_ptr);
            }
            if vt == 0 {
                return None;
            }
        }
        let guard = self.spill.read().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().and_then(|m| m.get(&vtable).copied())
    }

    /// Hot-path lookup by COM vtable pointer:
    /// - O(1) 1-atomic-load lock-free when all registered vtables share one `orig_fn`.
    /// - Lock-free inline cache + shared `RwLock::read` spillover when distinct `orig_fn`s exist,
    ///   falling back cleanly to the first registered original for unexpected wrapper vtables.
    #[inline]
    pub fn lookup(&self, vtable: usize) -> usize {
        let uniform = self.uniform_orig.load(Ordering::Acquire);
        if uniform > VTABLE_MIXED_ORIG_SENTINEL {
            return uniform;
        }
        if uniform == 0 {
            return 0;
        }
        if vtable > VTABLE_MIXED_ORIG_SENTINEL {
            let mut full_fast = true;
            for i in 0..VTABLE_FAST_INLINE_SLOTS {
                let vt = self.fast_vtables[i].load(Ordering::Acquire);
                if vt == vtable {
                    let fn_ptr = self.fast_origs[i].load(Ordering::Acquire);
                    if fn_ptr > VTABLE_MIXED_ORIG_SENTINEL {
                        return fn_ptr;
                    }
                }
                if vt == 0 {
                    full_fast = false;
                    break;
                }
            }
            if full_fast {
                let guard = self.spill.read().unwrap_or_else(|e| e.into_inner());
                if let Some(&fn_ptr) = guard.as_ref().and_then(|m| m.get(&vtable)) {
                    if fn_ptr > VTABLE_MIXED_ORIG_SENTINEL {
                        return fn_ptr;
                    }
                }
            }
        }
        self.first_orig.load(Ordering::Acquire)
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.count.load(Ordering::Acquire)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn reset(&self) {
        let mut guard = self.spill.write().unwrap_or_else(|e| e.into_inner());
        *guard = None;
        for i in 0..VTABLE_FAST_INLINE_SLOTS {
            self.fast_vtables[i].store(0, Ordering::Release);
            self.fast_origs[i].store(0, Ordering::Release);
        }
        self.uniform_orig.store(0, Ordering::Release);
        self.first_orig.store(0, Ordering::Release);
        self.count.store(0, Ordering::Release);
    }

    /// Records a vtable whose slots ALREADY point at our detours (NVIDIA per-command-list heap
    /// vtables copied from the already-patched template) under its known shared original.
    /// Returns `true` only when this call newly recorded the vtable; `false` when it was already
    /// present or either pointer is invalid. Never overwrites an existing exact original, so a
    /// mixed-orig table is never poisoned with a guessed fallback mapping.
    pub fn record_prehooked(&self, vtable: usize, known_orig: usize) -> bool {
        if vtable <= VTABLE_MIXED_ORIG_SENTINEL || known_orig <= VTABLE_MIXED_ORIG_SENTINEL {
            return false;
        }
        if self.lookup_exact(vtable).is_some() {
            return false;
        }
        self.insert(vtable, known_orig) && self.lookup_exact(vtable) == Some(known_orig)
    }
}

// =============================================================================
// 0b. Heap-Vtable Seen Set, Memory Classification & Hook Planning (Pure)
// =============================================================================

/// Inline capacity of the lock-free fast path in [`SeenVtableSet`] before spillover.
const SEEN_VTABLE_FAST_SLOTS: usize = 64;

/// Lock-free-first set of command-list vtable pointers already fully hooked by this process.
///
/// NVIDIA's D3D12 driver allocates a fresh heap vtable per command list by copying the (already
/// detour-patched) template, so `Reset` already points at our detour on a brand-new instance.
/// Keying the "already hooked" decision only on the orig table therefore never records such a
/// vtable and re-enters the slow path (QueryInterface + blocking runtime lock + `VirtualProtect`
/// on transient heap memory) on EVERY `Reset`. This set is the fast gate: `contains` is atomic
/// loads for the first [`SEEN_VTABLE_FAST_SLOTS`] vtables and a shared read lock thereafter, and
/// callers additionally verify the live slots still hold our detours before skipping, so a freed
/// heap address reused by a new command list is re-hooked instead of skipped forever.
pub struct SeenVtableSet {
    fast: [AtomicUsize; SEEN_VTABLE_FAST_SLOTS],
    count: AtomicUsize,
    spill: RwLock<Option<HashSet<usize>>>,
}

impl SeenVtableSet {
    pub const fn new() -> Self {
        Self {
            fast: [const { AtomicUsize::new(0) }; SEEN_VTABLE_FAST_SLOTS],
            count: AtomicUsize::new(0),
            spill: RwLock::new(None),
        }
    }

    #[inline]
    pub fn contains(&self, vtable: usize) -> bool {
        if vtable <= 1 {
            return false;
        }
        for slot in &self.fast {
            let cur = slot.load(Ordering::Acquire);
            if cur == vtable {
                return true;
            }
            if cur == 0 {
                return false;
            }
        }
        let guard = self.spill.read().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().is_some_and(|set| set.contains(&vtable))
    }

    /// Marks `vtable` seen. Returns `true` only when this call newly recorded it.
    pub fn insert_new(&self, vtable: usize) -> bool {
        if vtable <= 1 {
            return false;
        }
        for slot in &self.fast {
            let cur = slot.load(Ordering::Acquire);
            if cur == vtable {
                return false;
            }
            if cur == 0 {
                // Claim the empty slot; a lost CAS race means another thread claimed a slot
                // (possibly this same vtable), so rescan from the top.
                match slot.compare_exchange(0, vtable, Ordering::AcqRel, Ordering::Acquire) {
                    Ok(_) => {
                        self.count.fetch_add(1, Ordering::AcqRel);
                        return true;
                    }
                    Err(_) => return self.insert_new(vtable),
                }
            }
        }
        let mut guard = self.spill.write().unwrap_or_else(|e| e.into_inner());
        let set = guard.get_or_insert_with(HashSet::new);
        if set.insert(vtable) {
            self.count.fetch_add(1, Ordering::AcqRel);
            true
        } else {
            false
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.count.load(Ordering::Acquire)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn reset(&self) {
        let mut guard = self.spill.write().unwrap_or_else(|e| e.into_inner());
        *guard = None;
        for slot in &self.fast {
            slot.store(0, Ordering::Release);
        }
        self.count.store(0, Ordering::Release);
    }
}

impl Default for SeenVtableSet {
    fn default() -> Self {
        Self::new()
    }
}

/// Win32 `MEM_*` state/type constants (`VirtualQuery` `MEMORY_BASIC_INFORMATION`).
pub const MEM_FREE_STATE: u32 = 0x1_0000;
pub const MEM_COMMIT_STATE: u32 = 0x1000;
pub const MEM_PRIVATE_TYPE: u32 = 0x2_0000;
pub const MEM_MAPPED_TYPE: u32 = 0x4_0000;
pub const MEM_IMAGE_TYPE: u32 = 0x100_0000;

/// Win32 `PAGE_*` protection constants relevant to vtable classification.
pub const PAGE_NOACCESS: u32 = 0x01;
pub const PAGE_READWRITE: u32 = 0x04;
pub const PAGE_WRITECOPY: u32 = 0x08;
pub const PAGE_EXECUTE_READWRITE: u32 = 0x40;
pub const PAGE_EXECUTE_WRITECOPY: u32 = 0x80;
pub const PAGE_GUARD: u32 = 0x100;

/// Where a COM vtable's memory lives, as reported by `VirtualQuery` at patch time.
/// Per-instance heap vtables (MEM_PRIVATE/MAPPED, writable) must never be `VirtualProtect`ed
/// (protection flips cause TLB shootdowns across all cores) and must never be written back to
/// on `detach()` (the allocation may already be freed and reused). Only image-backed static
/// vtables are both `VirtualProtect`-patched and restored on `detach()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VtableMemoryKind {
    /// Committed memory in a loaded image (driver/game `.rdata`): patch via `VirtualProtect`,
    /// restore on `detach()`.
    ImageBacked,
    /// Committed writable heap/mapped memory (per-instance command-list vtables): patch by
    /// direct atomic write, never restore on `detach()`.
    WritableHeap,
    /// Not committed, guarded/inaccessible, or indeterminate (e.g. `VirtualQuery` failed):
    /// patch via `VirtualProtect` (legacy path), never restore on `detach()`.
    Other,
}

/// Classifies vtable memory from raw `VirtualQuery` fields (pure; Win32 wrapper in `hooks.rs`).
#[inline]
pub const fn classify_vtable_memory(protect: u32, ty: u32, state: u32) -> VtableMemoryKind {
    if state != MEM_COMMIT_STATE {
        return VtableMemoryKind::Other;
    }
    if ty == MEM_IMAGE_TYPE {
        return VtableMemoryKind::ImageBacked;
    }
    if protect & PAGE_GUARD != 0 || protect & PAGE_NOACCESS != 0 {
        return VtableMemoryKind::Other;
    }
    let writable = protect & (PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY);
    if writable != 0 {
        VtableMemoryKind::WritableHeap
    } else {
        VtableMemoryKind::Other
    }
}

/// `true` when patching this vtable requires `VirtualProtect` (anything but writable heap).
#[inline]
pub const fn vtable_needs_virtual_protect(kind: VtableMemoryKind) -> bool {
    !matches!(kind, VtableMemoryKind::WritableHeap)
}

/// `true` when this vtable's slots may be written back during `detach()`: image-backed only.
/// Heap vtables may be freed/reused by detach time and must never be touched.
#[inline]
pub const fn vtable_should_restore_on_detach(kind: VtableMemoryKind) -> bool {
    matches!(kind, VtableMemoryKind::ImageBacked)
}

/// `true` when every live slot already holds its detour (same-length, non-empty slices).
#[inline]
pub const fn vtable_slots_all_hooked(slots: &[usize], detours: &[usize]) -> bool {
    if slots.len() != detours.len() || slots.is_empty() {
        return false;
    }
    let mut i = 0;
    while i < slots.len() {
        if slots[i] != detours[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// Decision for the dynamic command-list hook slow path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClVtableHookPlan {
    /// Vtable is recorded seen AND its live slots still all hold our detours: skip entirely
    /// (no QueryInterface, no blocking lock, no `VirtualProtect`).
    SkipAlreadyHooked,
    /// Patch any remaining slots, then record the vtable seen (once).
    HookRemaining,
}

/// Whole-instruction prologue prefix selected for an early `D3D12CreateDevice` detour:
/// total length plus the single RIP-relative displacement (if any) inside the prefix so the
/// loader can relocate it in the trampoline (`hook_detour_rip`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProloguePrefix {
    pub len: usize,
    pub rip_disp_off: Option<usize>,
    pub rip_insn_end: Option<usize>,
}

/// Decodes a minimal x64 MSVC prologue subset (REX-prefixed mov/lea/sub/add, push/pop)
/// from the live `D3D12CreateDevice` bytes and returns the shortest whole-instruction
/// prefix of at least 14 bytes, or `None` when an unsupported instruction (or a second
/// RIP-relative reference) appears first — the caller then skips the early hook entirely
/// and keeps the `PresentChecked` fallback path. Pure and offline-testable.
pub fn d3d12_create_device_prologue_prefix(bytes: &[u8]) -> Option<ProloguePrefix> {
    fn modrm_len(bytes: &[u8], modrm_pos: usize, insn_start: usize, rip: &mut Option<(usize, usize)>) -> Option<usize> {
        let modrm = *bytes.get(modrm_pos)?;
        let mode = modrm >> 6;
        let rm = modrm & 0x7;
        let mut i = modrm_pos + 1;
        let mut sib_base: Option<u8> = None;
        if rm == 4 && mode != 3 {
            let sib = *bytes.get(i)?;
            sib_base = Some(sib & 0x7);
            i += 1;
        }
        match mode {
            3 => {}
            0 => {
                if rm == 5 {
                    if rip.is_some() {
                        return None;
                    }
                    *rip = Some((i, i + 4));
                    i += 4;
                } else if sib_base == Some(5) {
                    i += 4;
                }
            }
            1 => i += 1,
            _ => i += 4,
        }
        let _ = insn_start;
        if i > bytes.len() { None } else { Some(i) }
    }

    let mut pos = 0usize;
    let mut rip: Option<(usize, usize)> = None;
    while pos < 14 {
        let start = pos;
        let b = *bytes.get(pos)?;
        let next = if (0x40..=0x4F).contains(&b) {
            let op = *bytes.get(pos + 1)?;
            if (0x50..=0x5F).contains(&op) {
                pos + 2
            } else {
                match op {
                    0x88 | 0x89 | 0x8A | 0x8B | 0x8D | 0x3B | 0xFF => {
                        let mut r = rip;
                        let end = modrm_len(bytes, pos + 2, start, &mut r)?;
                        rip = r;
                        end
                    }
                    0x83 => {
                        let mut r = rip;
                        let end = modrm_len(bytes, pos + 2, start, &mut r)? + 1;
                        rip = r;
                        if end > bytes.len() {
                            return None;
                        }
                        end
                    }
                    0x81 | 0xC7 => {
                        let mut r = rip;
                        let end = modrm_len(bytes, pos + 2, start, &mut r)? + 4;
                        rip = r;
                        if end > bytes.len() {
                            return None;
                        }
                        end
                    }
                    0x90 => pos + 2,
                    _ => return None,
                }
            }
        } else if (0x50..=0x5F).contains(&b) || b == 0x90 {
            pos + 1
        } else {
            return None;
        };
        if next <= pos || next > bytes.len() {
            return None;
        }
        pos = next;
    }
    if pos == 0 || pos > 24 {
        return None;
    }
    Some(ProloguePrefix {
        len: pos,
        rip_disp_off: rip.map(|(d, _)| d),
        rip_insn_end: rip.map(|(_, e)| e),
    })
}

/// Pure fast-path decision combining the seen set with the live-slot verification that guards
/// against freed-heap address reuse.
#[inline]
pub const fn plan_cl_vtable_hook(seen: bool, fully_hooked: bool) -> ClVtableHookPlan {
    if seen && fully_hooked {
        ClVtableHookPlan::SkipAlreadyHooked
    } else {
        ClVtableHookPlan::HookRemaining
    }
}

// =============================================================================
// 1. Configuration & Frame Trigger State Machine (Pure, Offline-Testable)
// =============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureConfig {
    pub enabled: bool,
    pub trigger_frame_index: Option<u64>,
    pub min_world_frames: u64,
    pub out_dir: PathBuf,
    pub pass_filter: PassFilter,
    pub rt_readback: bool,
    pub aov_caps: ReadbackCaps,
}

impl CaptureConfig {
    pub fn from_env_fn<F>(get: F) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        let non_empty = |k: &str| get(k).filter(|s| !s.trim().is_empty());
        let enabled = get(ENV_CAPTURE_FRAME).as_deref() == Some("1");
        let trigger_frame_index = get(ENV_CAPTURE_FRAME_INDEX).and_then(|s| s.trim().parse::<u64>().ok());
        let min_world_frames = get(ENV_CAPTURE_MIN_WORLD_FRAMES)
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_MIN_WORLD_FRAMES);
        let out_dir = non_empty(ENV_CAPTURE_OUT)
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_CAPTURE_OUT));
        let pass_filter =
            PassFilter::new(non_empty(ENV_CAPTURE_PASS_FILTER).or_else(|| non_empty(ENV_CAPTURE_PASS_FILTER_ALIAS)));
        let rt_readback = non_empty(ENV_CAPTURE_RT_READBACK)
            .or_else(|| non_empty(ENV_CAPTURE_RT_READBACK_ALIAS))
            .as_deref()
            == Some("1");
        Self {
            enabled,
            trigger_frame_index,
            min_world_frames,
            out_dir,
            pass_filter,
            rt_readback,
            aov_caps: ReadbackCaps::from_env_fn(|k| get(k)),
        }
    }

    pub fn from_env() -> Self {
        Self::from_env_fn(|k| std::env::var(k).ok())
    }
}

/// Pure opt-in predicate (`ASA_CAPTURE_D3D12_FRAME=1` strictly).
#[inline]
pub fn is_enabled() -> bool {
    std::env::var(ENV_CAPTURE_FRAME).ok().as_deref() == Some("1")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapturePhase {
    WaitingForTrigger,
    Capturing { frame_index: u64, world_active: bool },
    Completed { frame_index: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerTransition {
    Noop,
    StartCapture { frame_index: u64 },
    FinishAndFlush { frame_index: u64, world_active: bool },
}

/// Deterministic frame-boundary trigger state machine driven once per `PresentChecked`.
#[derive(Debug, Clone)]
pub struct FrameTriggerMachine {
    target_frame_index: Option<u64>,
    min_world_frames: u64,
    world_active_frames: u64,
    phase: CapturePhase,
    present_count: u64,
}

impl FrameTriggerMachine {
    pub fn new(target_frame_index: Option<u64>) -> Self {
        Self::with_min_world_frames(target_frame_index, DEFAULT_MIN_WORLD_FRAMES)
    }

    pub fn with_min_world_frames(target_frame_index: Option<u64>, min_world_frames: u64) -> Self {
        Self {
            target_frame_index,
            min_world_frames,
            world_active_frames: 0,
            phase: CapturePhase::WaitingForTrigger,
            present_count: 0,
        }
    }

    pub fn phase(&self) -> CapturePhase {
        self.phase
    }

    pub fn present_count(&self) -> u64 {
        self.present_count
    }

    pub fn min_world_frames(&self) -> u64 {
        self.min_world_frames
    }

    pub fn world_active_frames(&self) -> u64 {
        self.world_active_frames
    }

    /// Advances the state machine at each `Present` boundary (0-indexed present call).
    pub fn on_present(&mut self, world_active: bool) -> TriggerTransition {
        let cur_frame = self.present_count;
        self.present_count = self.present_count.saturating_add(1);

        match self.phase {
            CapturePhase::Completed { .. } => TriggerTransition::Noop,
            CapturePhase::Capturing {
                frame_index,
                world_active: started_world_active,
            } => {
                self.phase = CapturePhase::Completed { frame_index };
                TriggerTransition::FinishAndFlush {
                    frame_index,
                    world_active: started_world_active || world_active,
                }
            }
            CapturePhase::WaitingForTrigger => {
                if world_active {
                    self.world_active_frames = self.world_active_frames.saturating_add(1);
                } else {
                    self.world_active_frames = 0;
                }
                let should_arm = match self.target_frame_index {
                    Some(target) => {
                        let arm_at = target.saturating_sub(1);
                        cur_frame >= arm_at
                    }
                    None => world_active && self.world_active_frames >= self.min_world_frames.max(1),
                };
                if should_arm {
                    let captured_idx = cur_frame.saturating_add(1);
                    self.phase = CapturePhase::Capturing {
                        frame_index: captured_idx,
                        world_active,
                    };
                    TriggerTransition::StartCapture {
                        frame_index: captured_idx,
                    }
                } else {
                    TriggerTransition::Noop
                }
            }
        }
    }
}

// =============================================================================
// 2. DXGI Format Names, Deduplication Store & Frame Pass Recorder
// =============================================================================

pub fn dxgi_format_name(fmt: u32) -> &'static str {
    match fmt {
        0 => "UNKNOWN",
        2 => "R32G32B32A32_FLOAT",
        3 => "R32G32B32A32_UINT",
        9 => "R16G16B16A16_TYPELESS",
        10 => "R16G16B16A16_FLOAT",
        11 => "R16G16B16A16_UNORM",
        16 => "R32G32_FLOAT",
        17 => "R32G32_UINT",
        19 => "R32G8X24_TYPELESS",
        20 => "D32_FLOAT_S8X24_UINT",
        21 => "R32_FLOAT_X8X24_TYPELESS",
        23 => "R10G10B10A2_TYPELESS",
        24 => "R10G10B10A2_UNORM",
        26 => "R11G11B10_FLOAT",
        27 => "R8G8B8A8_TYPELESS",
        28 => "R8G8B8A8_UNORM",
        29 => "R8G8B8A8_UNORM_SRGB",
        31 => "R8G8B8A8_SNORM",
        34 => "R16G16_FLOAT",
        35 => "R16G16_UNORM",
        36 => "R16G16_UINT",
        39 => "R32_TYPELESS",
        40 => "D32_FLOAT",
        41 => "R32_FLOAT",
        42 => "R32_UINT",
        44 => "R24G8_TYPELESS",
        45 => "D24_UNORM_S8_UINT",
        46 => "R24_UNORM_X8_TYPELESS",
        49 => "R8G8_UNORM",
        50 => "R8G8_UINT",
        54 => "R16_FLOAT",
        55 => "D16_UNORM",
        56 => "R16_UNORM",
        57 => "R16_UINT",
        61 => "R8_UNORM",
        62 => "R8_UINT",
        71 => "BC1_UNORM",
        72 => "BC1_UNORM_SRGB",
        77 => "BC3_UNORM",
        78 => "BC3_UNORM_SRGB",
        80 => "BC4_UNORM",
        83 => "BC5_UNORM",
        87 => "B8G8R8A8_UNORM",
        90 => "B8G8R8A8_TYPELESS",
        91 => "B8G8R8A8_UNORM_SRGB",
        95 => "BC6H_UF16",
        98 => "BC7_UNORM",
        99 => "BC7_UNORM_SRGB",
        _ => "OTHER",
    }
}

#[derive(Debug, Clone)]
pub struct StoredShader {
    pub parsed: ParsedShaderContainer,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct StoredRootSignature {
    pub parsed: ParsedRootSignature,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PsoKind {
    Graphics,
    Compute,
    Mesh,
}

impl PsoKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Graphics => "graphics",
            Self::Compute => "compute",
            Self::Mesh => "mesh",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PsoRecord {
    pub pso_hash: String,
    pub kind: PsoKind,
    pub root_signature_sha256: Option<String>,
    pub shaders: BTreeMap<String, String>,
    pub rt_formats: Vec<u32>,
    pub dsv_format: Option<u32>,
    pub sample_desc: Option<SampleDescSummary>,
    pub blend: Option<BlendStateSummary>,
    pub rasterizer: Option<RasterizerStateSummary>,
    pub depth_stencil: Option<DepthStencilStateSummary>,
    pub primitive_topology_type: Option<u32>,
    pub sample_mask: Option<u32>,
}

impl PsoRecord {
    /// Computes a deterministic SHA-256 content hash over all shaders and render states of this PSO.
    pub fn compute_hash(&self) -> String {
        let mut key = String::with_capacity(512);
        key.push_str(self.kind.as_str());
        key.push('|');
        if let Some(rs) = &self.root_signature_sha256 {
            key.push_str(rs);
        }
        for (stage, hash) in &self.shaders {
            key.push('|');
            key.push_str(stage);
            key.push('=');
            key.push_str(hash);
        }
        key.push_str("|rt=");
        for &f in &self.rt_formats {
            key.push_str(&format!("{f},"));
        }
        key.push_str(&format!(
            "|dsv={:?}|sd={:?}|sm={:?}|pt={:?}",
            self.dsv_format, self.sample_desc, self.sample_mask, self.primitive_topology_type
        ));
        if let Some(b) = &self.blend {
            key.push_str(&format!(
                "|bl={},{},{},{},{},{},{},{},{},{}",
                b.alpha_to_coverage_enable as u8,
                b.independent_blend_enable as u8,
                b.render_targets[0].blend_enable as u8,
                b.render_targets[0].src_blend,
                b.render_targets[0].dest_blend,
                b.render_targets[0].blend_op,
                b.render_targets[0].src_blend_alpha,
                b.render_targets[0].dest_blend_alpha,
                b.render_targets[0].blend_op_alpha,
                b.render_targets[0].write_mask,
            ));
        }
        if let Some(r) = &self.rasterizer {
            key.push_str(&format!(
                "|rs={},{},{},{:08x},{:08x},{:08x},{},{}",
                r.fill_mode,
                r.cull_mode,
                r.front_counter_clockwise as u8,
                r.depth_bias.to_bits(),
                r.depth_bias_clamp.to_bits(),
                r.slope_scaled_depth_bias.to_bits(),
                r.depth_clip_enable as u8,
                r.conservative_raster,
            ));
        }
        if let Some(ds) = &self.depth_stencil {
            key.push_str(&format!(
                "|ds={},{},{},{},{},{},{}",
                ds.depth_enable as u8,
                ds.depth_write_mask,
                ds.depth_func,
                ds.stencil_enable as u8,
                ds.stencil_read_mask,
                ds.stencil_write_mask,
                ds.depth_bounds_test_enable as u8,
            ));
        }
        sha256_hex(key.as_bytes())
    }
}

/// Process-lifetime deduplicated store of captured shaders, root signatures, PSOs, resources, and COM maps.
#[derive(Debug, Default)]
pub struct CaptureStore {
    pub shaders: BTreeMap<String, StoredShader>,
    pub root_sigs: BTreeMap<String, StoredRootSignature>,
    pub psos: BTreeMap<String, PsoRecord>,
    pub rs_ptr_to_hash: HashMap<usize, String>,
    pub pso_ptr_to_hash: HashMap<usize, String>,
    pub rtv_handle_to_format: HashMap<usize, u32>,
    pub dsv_handle_to_format: HashMap<usize, u32>,
    pub shader_dedup_hits: u64,
    pub rootsig_dedup_hits: u64,
    pub pso_dedup_hits: u64,
    pub resources: ResourceRegistry,
}

impl CaptureStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_shader_blob(&mut self, bytes: &[u8]) -> Result<String, ContainerParseError> {
        let hash = sha256_hex(bytes);
        if self.shaders.contains_key(&hash) {
            self.shader_dedup_hits += 1;
            return Ok(hash);
        }
        let parsed = parse_shader_container(bytes)?;
        self.shaders.insert(
            hash.clone(),
            StoredShader {
                parsed,
                bytes: bytes.to_vec(),
            },
        );
        Ok(hash)
    }

    pub fn register_root_signature(&mut self, rs_ptr: usize, bytes: &[u8]) -> String {
        let hash = sha256_hex(bytes);
        if self.root_sigs.contains_key(&hash) {
            self.rootsig_dedup_hits += 1;
        } else {
            let parsed = parse_root_signature_blob(bytes).unwrap_or_else(|_| ParsedRootSignature {
                sha256: hash.clone(),
                byte_size: bytes.len(),
                wrapped_in_dxbc: false,
                version: 0,
                num_parameters: 0,
                num_static_samplers: 0,
                flags: 0,
            });
            self.root_sigs.insert(
                hash.clone(),
                StoredRootSignature {
                    parsed,
                    bytes: bytes.to_vec(),
                },
            );
        }
        if rs_ptr != 0 {
            self.rs_ptr_to_hash.insert(rs_ptr, hash.clone());
        }
        hash
    }

    pub fn register_pso(&mut self, pso_ptr: usize, mut record: PsoRecord) -> String {
        let hash = record.compute_hash();
        record.pso_hash = hash.clone();
        if self.psos.contains_key(&hash) {
            self.pso_dedup_hits += 1;
        } else {
            self.psos.insert(hash.clone(), record);
        }
        if pso_ptr != 0 {
            self.pso_ptr_to_hash.insert(pso_ptr, hash.clone());
        }
        hash
    }

    pub fn lookup_pso(&self, pso_ptr: usize) -> Option<&PsoRecord> {
        let hash = self.pso_ptr_to_hash.get(&pso_ptr)?;
        self.psos.get(hash)
    }

    pub fn lookup_rs_hash(&self, rs_ptr: usize) -> Option<&str> {
        self.rs_ptr_to_hash.get(&rs_ptr).map(String::as_str)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrawOpKind {
    DrawInstanced,
    DrawIndexedInstanced,
    Dispatch,
    DispatchMesh,
    ExecuteIndirect,
}

impl DrawOpKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DrawInstanced => "DrawInstanced",
            Self::DrawIndexedInstanced => "DrawIndexedInstanced",
            Self::Dispatch => "Dispatch",
            Self::DispatchMesh => "DispatchMesh",
            Self::ExecuteIndirect => "ExecuteIndirect",
        }
    }

    pub const fn is_compute(self) -> bool {
        matches!(self, Self::Dispatch)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrawDispatchEvent {
    pub op: DrawOpKind,
    pub pso_hash: Option<String>,
    pub root_signature_sha256: Option<String>,
    pub rt_count: u32,
    pub has_dsv: bool,
    pub args: [u32; 4],
}

#[derive(Debug, Clone, Default)]
pub struct PassRecord {
    pub pass_index: usize,
    pub name: String,
    pub path: String,
    pub depth: usize,
    pub matched_filter: bool,
    pub draw_instanced_count: u64,
    pub draw_indexed_count: u64,
    pub dispatch_count: u64,
    pub dispatch_mesh_count: u64,
    pub execute_indirect_count: u64,
    pub pso_hashes: BTreeSet<String>,
    pub root_signature_hashes: BTreeSet<String>,
    pub rt_formats: Vec<u32>,
    pub dsv_format: Option<u32>,
    pub events: Vec<DrawDispatchEvent>,
    pub bindings: PassBindingSummary,
    pub rt_readback_png: Option<String>,
    pub(crate) rt_readback_attempted: bool,
}

impl PassRecord {
    pub fn total_draws(&self) -> u64 {
        self.draw_instanced_count + self.draw_indexed_count + self.dispatch_mesh_count
    }

    pub fn total_dispatches(&self) -> u64 {
        self.dispatch_count
    }
}

#[derive(Debug, Clone, Default)]
struct CmdListTrackState {
    pass_stack: Vec<String>,
    active_pass_idx: Option<usize>,
    synthetic_pass_active: bool,
    synthetic_is_compute: bool,
    synthetic_pso_ptr: usize,
    bound_pso_ptr: usize,
    bound_gfx_rs_ptr: usize,
    bound_comp_rs_ptr: usize,
    bound_rtvs: Vec<usize>,
    bound_dsv: Option<usize>,
    /// Texture UAV resource pointers from root UAV VA / descriptor-table base bindings.
    bound_uav_ptrs: Vec<usize>,
    bindings: CmdListBindings,
}

pub fn format_dxgi_token(fmt: u32) -> String {
    if fmt == 0 {
        return "unknown".to_owned();
    }
    let name = dxgi_format_name(fmt);
    if name == "OTHER" {
        format!("fmt{fmt}")
    } else {
        name.to_owned()
    }
}

fn synthetic_pass_name(
    store: &CaptureStore,
    state: &CmdListTrackState,
    op: DrawOpKind,
    pso_rec: Option<&PsoRecord>,
    pso_hash: Option<&str>,
) -> String {
    if op.is_compute() {
        if let Some(h) = pso_hash {
            return format!("compute_{}", &h[..h.len().min(8)]);
        }
        if state.bound_pso_ptr != 0 {
            return format!("compute_ptr_{:x}", state.bound_pso_ptr);
        }
        return "compute_unscoped".to_owned();
    }
    if let Some(rtv0) = state.bound_rtvs.first().copied().filter(|&h| h != 0) {
        let fmt = store
            .rtv_handle_to_format
            .get(&rtv0)
            .copied()
            .filter(|&f| f != 0)
            .or_else(|| {
                store
                    .resources
                    .lookup_rtv(rtv0)
                    .map(|v| v.dxgi_format)
                    .filter(|&f| f != 0)
            })
            .or_else(|| pso_rec.and_then(|p| p.rt_formats.first().copied()).filter(|&f| f != 0))
            .unwrap_or(0);
        let fmt_tok = format_dxgi_token(fmt);
        if let Some(res_id) = store.resources.lookup_rtv(rtv0).and_then(|v| v.resource_id) {
            return format!("rt_{fmt_tok}_{res_id}");
        }
        return format!("rt_{fmt_tok}_h{rtv0:x}");
    }
    if let Some(dsv) = state.bound_dsv.filter(|&h| h != 0) {
        let fmt = store
            .dsv_handle_to_format
            .get(&dsv)
            .copied()
            .filter(|&f| f != 0)
            .or_else(|| {
                store
                    .resources
                    .lookup_dsv(dsv)
                    .map(|v| v.dxgi_format)
                    .filter(|&f| f != 0)
            })
            .or_else(|| pso_rec.and_then(|p| p.dsv_format).filter(|&f| f != 0))
            .unwrap_or(0);
        let fmt_tok = format_dxgi_token(fmt);
        if let Some(res_id) = store.resources.lookup_dsv(dsv).and_then(|v| v.resource_id) {
            return format!("dsv_{fmt_tok}_{res_id}");
        }
        return format!("dsv_{fmt_tok}_h{dsv:x}");
    }
    if let Some(h) = pso_hash {
        return format!("gfx_{}", &h[..h.len().min(8)]);
    }
    "<unscoped>".to_owned()
}

#[derive(Debug, Clone, Default)]
pub struct CapturedFrame {
    pub passes: Vec<PassRecord>,
    pub total_draw_instanced: u64,
    pub total_draw_indexed: u64,
    pub total_dispatches: u64,
    pub total_dispatch_mesh: u64,
    pub total_execute_indirect: u64,
    pub unresolved_pso_binds: u64,
    pub total_events_recorded: usize,
    pub events_truncated: bool,
    /// Bindings skipped fail-closed because `(resource_ptr, resource_gen)` was not live.
    pub skipped_stale_bindings: u64,
    pub pass_filter: PassFilter,
    pub rt_readbacks: Vec<RtReadbackCapture>,
    pub rt_readbacks_skipped: Vec<RtReadbackMetadata>,
    /// Bindless LUT readbacks already claimed this frame: `(resource_ptr, slot)`.
    pub lut_readbacks_claimed: Vec<(usize, String)>,
    cmd_lists: HashMap<usize, CmdListTrackState>,
}

impl CapturedFrame {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_pass_filter(&mut self, filter: PassFilter) {
        self.pass_filter = filter;
    }

    pub fn reset(&mut self) {
        self.passes.clear();
        self.total_draw_instanced = 0;
        self.total_draw_indexed = 0;
        self.total_dispatches = 0;
        self.total_dispatch_mesh = 0;
        self.total_execute_indirect = 0;
        self.unresolved_pso_binds = 0;
        self.total_events_recorded = 0;
        self.events_truncated = false;
        self.skipped_stale_bindings = 0;
        self.rt_readbacks.clear();
        self.rt_readbacks_skipped.clear();
        self.lut_readbacks_claimed.clear();
        self.cmd_lists.clear();
    }

    /// Drops all per-command-list tracked state on `Reset`: bound RTVs/DSV/UAVs, root +
    /// descriptor-table bindings, IA buffers, pass stack, and the active pass index.
    /// Removing the whole entry is a superset of clearing each field, so no stale
    /// binding can survive command-list reuse.
    pub fn on_reset_cmdlist(&mut self, cmd_list_id: usize) {
        self.cmd_lists.remove(&cmd_list_id);
    }

    /// Snapshots the currently bound MRT/DSV/UAV handles for `pass_idx` into an AOV context.
    fn snapshot_aov_context(
        state: &CmdListTrackState,
        pass_idx: usize,
        pass_name: &str,
        pass_path: &str,
    ) -> Option<AovPassContext> {
        let mut table_gpus = Vec::new();
        for rec in state
            .bindings
            .gfx_root_bindings
            .values()
            .chain(state.bindings.comp_root_bindings.values())
        {
            if matches!(
                rec.kind,
                RootBindKind::GraphicsDescriptorTable | RootBindKind::ComputeDescriptorTable
            ) && rec.gpu_va_or_handle != 0
                && !table_gpus.contains(&rec.gpu_va_or_handle)
            {
                table_gpus.push(rec.gpu_va_or_handle);
            }
        }
        let ctx = AovPassContext {
            pass_index: pass_idx,
            pass_name: pass_name.to_owned(),
            pass_path: pass_path.to_owned(),
            rtv_handles: state.bound_rtvs.iter().copied().filter(|&h| h != 0).collect(),
            dsv_handle: state.bound_dsv.filter(|&h| h != 0),
            uav_resource_ptrs: state.bound_uav_ptrs.clone(),
            descriptor_table_gpus: table_gpus,
        };
        ctx.has_any().then_some(ctx)
    }

    /// Closes any active synthetic (non-PIX) pass on `cmd_list_id` when the command list is about
    /// to close (`ID3D12GraphicsCommandList::Close`) and returns its AOV context if the closing
    /// pass matched `pass_filter`, performed `>=1` draw/dispatch, and has bound MRT/DSV/UAVs.
    pub fn on_close_cmdlist(&mut self, cmd_list_id: usize) -> Option<AovPassContext> {
        let state = self.cmd_lists.get_mut(&cmd_list_id)?;
        if !state.pass_stack.is_empty() || !state.synthetic_pass_active {
            return None;
        }
        let pass_idx = state.active_pass_idx.take()?;
        state.synthetic_pass_active = false;
        state.synthetic_is_compute = false;
        state.synthetic_pso_ptr = 0;
        let pass = self.passes.get(pass_idx)?;
        if !pass.matched_filter
            || (pass.total_draws() == 0 && pass.total_dispatches() == 0)
            || pass.rt_readback_attempted
        {
            return None;
        }
        let ctx = Self::snapshot_aov_context(state, pass_idx, &pass.name.clone(), &pass.path.clone())?;
        self.passes[pass_idx].rt_readback_attempted = true;
        Some(ctx)
    }

    /// AOV context for the active pass on `cmd_list_id` (PIX-scoped graphics or compute) if it
    /// matched `pass_filter`, performed `>=1` draw/dispatch, and has any bound AOV handles.
    pub fn active_pass_aov_context(&self, cmd_list_id: usize) -> Option<AovPassContext> {
        let state = self.cmd_lists.get(&cmd_list_id)?;
        let pass_idx = state.active_pass_idx?;
        let pass = self.passes.get(pass_idx)?;
        if !pass.matched_filter
            || (pass.total_draws() == 0 && pass.total_dispatches() == 0)
            || pass.rt_readback_attempted
        {
            return None;
        }
        Self::snapshot_aov_context(state, pass_idx, &pass.name, &pass.path)
    }

    pub fn mark_pass_rt_readback_attempted(&mut self, pass_idx: usize) {
        if let Some(pass) = self.passes.get_mut(pass_idx) {
            pass.rt_readback_attempted = true;
        }
    }

    pub fn on_begin_event(&mut self, cmd_list_id: usize, name: String) {
        let label = if name.is_empty() { "<unnamed>".to_owned() } else { name };
        let state = self.cmd_lists.entry(cmd_list_id).or_default();
        state.synthetic_pass_active = false;
        state.synthetic_is_compute = false;
        state.synthetic_pso_ptr = 0;
        state.pass_stack.push(label.clone());
        let path = state.pass_stack.join("/");
        let depth = state.pass_stack.len();
        let matched_filter = self.pass_filter.matches(&label, &path);
        let pass_index = self.passes.len();
        self.passes.push(PassRecord {
            pass_index,
            name: label,
            path,
            depth,
            matched_filter,
            ..PassRecord::default()
        });
        state.active_pass_idx = Some(pass_index);
    }

    /// Returns `(pass_index, pass_name, pass_path, rtv0_handle)` if the active pass on
    /// `cmd_list_id` matches `pass_filter`, performed at least one graphics draw, and has a
    /// bound color RTV0 eligible for pass-boundary readback.
    pub fn active_pass_rtv0_context(&self, cmd_list_id: usize) -> Option<(usize, String, String, usize)> {
        let state = self.cmd_lists.get(&cmd_list_id)?;
        let pass_idx = state.active_pass_idx?;
        let pass = self.passes.get(pass_idx)?;
        if !pass.matched_filter || pass.total_draws() == 0 || pass.rt_readback_attempted {
            return None;
        }
        let &rtv0 = state.bound_rtvs.first()?;
        if rtv0 == 0 {
            return None;
        }
        Some((pass_idx, pass.name.clone(), pass.path.clone(), rtv0))
    }

    pub fn on_end_event(&mut self, cmd_list_id: usize) {
        let Some(state) = self.cmd_lists.get_mut(&cmd_list_id) else {
            return;
        };
        state.pass_stack.pop();
        state.synthetic_pass_active = false;
        state.synthetic_is_compute = false;
        state.synthetic_pso_ptr = 0;
        if state.pass_stack.is_empty() {
            state.active_pass_idx = None;
        } else {
            let parent_path = state.pass_stack.join("/");
            state.active_pass_idx = self.passes.iter().rposition(|p| p.path == parent_path);
        }
    }

    pub fn on_set_pipeline_state(&mut self, cmd_list_id: usize, pso_ptr: usize) {
        let state = self.cmd_lists.entry(cmd_list_id).or_default();
        state.bound_pso_ptr = pso_ptr;
    }

    pub fn on_set_graphics_root_signature(&mut self, cmd_list_id: usize, rs_ptr: usize) {
        let state = self.cmd_lists.entry(cmd_list_id).or_default();
        state.bound_gfx_rs_ptr = rs_ptr;
        state.bindings.gfx_root_bindings.clear();
        state.bound_uav_ptrs.clear();
    }

    pub fn on_set_compute_root_signature(&mut self, cmd_list_id: usize, rs_ptr: usize) {
        let state = self.cmd_lists.entry(cmd_list_id).or_default();
        state.bound_comp_rs_ptr = rs_ptr;
        state.bindings.comp_root_bindings.clear();
        state.bound_uav_ptrs.clear();
    }

    /// Updates bound RTV/DSV handles on `cmd_list_id`. When no explicit PIX event is open and the
    /// command list switches render targets, closes the active synthetic pass so the next draw
    /// starts a fresh synthetic pass. Returns the previous pass's AOV context (all bound
    /// MRT/DSV/UAV handles) when a synthetic graphics pass with `>=1` draw switches targets.
    pub fn on_om_set_render_targets(
        &mut self,
        cmd_list_id: usize,
        rtvs: &[usize],
        dsv: Option<usize>,
    ) -> Option<AovPassContext> {
        // Snapshot prev bindings before borrowing state mutably for the switch.
        let prev_ctx = {
            let state = self.cmd_lists.entry(cmd_list_id).or_default();
            let targets_changed = state.bound_rtvs.as_slice() != rtvs || state.bound_dsv != dsv;
            let mut prev = None;
            if state.pass_stack.is_empty() && state.synthetic_pass_active && targets_changed {
                if let Some(pass_idx) = state.active_pass_idx {
                    if let Some(pass) = self.passes.get(pass_idx) {
                        if pass.matched_filter && pass.total_draws() > 0 && !pass.rt_readback_attempted {
                            prev = Self::snapshot_aov_context(state, pass_idx, &pass.name, &pass.path);
                        }
                    }
                }
            }
            prev
        };
        let state = self.cmd_lists.entry(cmd_list_id).or_default();
        let targets_changed = state.bound_rtvs.as_slice() != rtvs || state.bound_dsv != dsv;
        if state.pass_stack.is_empty() && state.synthetic_pass_active && targets_changed {
            state.active_pass_idx = None;
            state.synthetic_pass_active = false;
            state.synthetic_is_compute = false;
            state.synthetic_pso_ptr = 0;
        }
        state.bound_rtvs.clear();
        state.bound_rtvs.extend_from_slice(rtvs);
        state.bound_dsv = dsv;
        if let Some(ctx) = &prev_ctx {
            if let Some(pass) = self.passes.get_mut(ctx.pass_index) {
                pass.rt_readback_attempted = true;
            }
        }
        prev_ctx
    }

    pub fn on_set_root_va(
        &mut self,
        store: &CaptureStore,
        cmd_list_id: usize,
        kind: RootBindKind,
        root_param_index: u32,
        gpu_va: u64,
    ) {
        let state = self.cmd_lists.entry(cmd_list_id).or_default();
        state
            .bindings
            .set_root_va(&store.resources, kind, root_param_index, gpu_va);
        // Root UAV (texture buffers resolve via GPU VA; texture UAVs usually arrive via tables).
        if matches!(kind, RootBindKind::GraphicsUav | RootBindKind::ComputeUav) {
            if let Some((rec, _)) = store.resources.lookup_by_gpu_va(gpu_va) {
                if rec.ptr != 0 && !state.bound_uav_ptrs.contains(&rec.ptr) {
                    state.bound_uav_ptrs.push(rec.ptr);
                }
            }
        }
    }

    pub fn on_set_root_descriptor_table(
        &mut self,
        store: &CaptureStore,
        cmd_list_id: usize,
        kind: RootBindKind,
        root_param_index: u32,
        gpu_handle: u64,
    ) {
        let state = self.cmd_lists.entry(cmd_list_id).or_default();
        state
            .bindings
            .set_root_descriptor_table(kind, root_param_index, gpu_handle);
        // Exact table-base UAV, when the base descriptor itself is a UAV view.
        if matches!(
            kind,
            RootBindKind::GraphicsDescriptorTable | RootBindKind::ComputeDescriptorTable
        ) {
            if let Some(cpu) = store.resources.lookup_cpu_handle(gpu_handle) {
                if let Some(view) = store.resources.lookup_uav(cpu) {
                    if view.resource_ptr != 0 && !state.bound_uav_ptrs.contains(&view.resource_ptr) {
                        state.bound_uav_ptrs.push(view.resource_ptr);
                    }
                }
            }
        }
    }

    pub fn on_set_root_32bit_constants(
        &mut self,
        cmd_list_id: usize,
        kind: RootBindKind,
        root_param_index: u32,
        dest_offset: u32,
        values: &[u32],
    ) {
        let state = self.cmd_lists.entry(cmd_list_id).or_default();
        state
            .bindings
            .set_root_32bit_constants(kind, root_param_index, dest_offset, values);
    }

    pub fn on_ia_set_vertex_buffers(
        &mut self,
        store: &CaptureStore,
        cmd_list_id: usize,
        start_slot: u32,
        views: &[(u64, u32, u32)],
    ) {
        let state = self.cmd_lists.entry(cmd_list_id).or_default();
        state.bindings.set_vertex_buffers(&store.resources, start_slot, views);
    }

    pub fn on_ia_set_index_buffer(&mut self, store: &CaptureStore, cmd_list_id: usize, view: Option<(u64, u32, u32)>) {
        let state = self.cmd_lists.entry(cmd_list_id).or_default();
        state.bindings.set_index_buffer(&store.resources, view);
    }

    pub fn on_draw_or_dispatch(&mut self, store: &CaptureStore, cmd_list_id: usize, op: DrawOpKind, args: [u32; 4]) {
        match op {
            DrawOpKind::DrawInstanced => self.total_draw_instanced += 1,
            DrawOpKind::DrawIndexedInstanced => self.total_draw_indexed += 1,
            DrawOpKind::Dispatch => self.total_dispatches += 1,
            DrawOpKind::DispatchMesh => self.total_dispatch_mesh += 1,
            DrawOpKind::ExecuteIndirect => self.total_execute_indirect += 1,
        }

        let state = self.cmd_lists.entry(cmd_list_id).or_default();
        let pso_rec = store.lookup_pso(state.bound_pso_ptr);
        let pso_hash = pso_rec.map(|p| p.pso_hash.clone());
        if state.bound_pso_ptr != 0 && pso_hash.is_none() {
            self.unresolved_pso_binds += 1;
        }

        if state.pass_stack.is_empty() && state.synthetic_pass_active {
            let mode_changed = state.synthetic_is_compute != op.is_compute();
            let compute_pso_changed = op.is_compute() && state.synthetic_pso_ptr != state.bound_pso_ptr;
            if mode_changed || compute_pso_changed {
                state.active_pass_idx = None;
                state.synthetic_pass_active = false;
                state.synthetic_is_compute = false;
                state.synthetic_pso_ptr = 0;
            }
        }

        let pass_idx = match state.active_pass_idx {
            Some(idx) if idx < self.passes.len() => idx,
            _ => {
                let idx = self.passes.len();
                let name = synthetic_pass_name(store, state, op, pso_rec, pso_hash.as_deref());
                let matched_filter = self.pass_filter.matches(&name, &name);
                self.passes.push(PassRecord {
                    pass_index: idx,
                    name: name.clone(),
                    path: name,
                    depth: 0,
                    matched_filter,
                    ..PassRecord::default()
                });
                state.active_pass_idx = Some(idx);
                if state.pass_stack.is_empty() {
                    state.synthetic_pass_active = true;
                    state.synthetic_is_compute = op.is_compute();
                    state.synthetic_pso_ptr = state.bound_pso_ptr;
                }
                idx
            }
        };
        let active_rs_ptr = if op.is_compute() {
            state.bound_comp_rs_ptr
        } else {
            state.bound_gfx_rs_ptr
        };
        let rs_hash = store
            .lookup_rs_hash(active_rs_ptr)
            .map(str::to_owned)
            .or_else(|| pso_rec.and_then(|p| p.root_signature_sha256.clone()));

        let rt_count = state.bound_rtvs.len() as u32;
        let has_dsv = state.bound_dsv.is_some();

        let rtv_res_ids: Vec<u64> = state
            .bound_rtvs
            .iter()
            .filter_map(|&h| store.resources.lookup_rtv(h).and_then(|v| v.resource_id))
            .collect();
        let dsv_res_id = state
            .bound_dsv
            .and_then(|h| store.resources.lookup_dsv(h).and_then(|v| v.resource_id));

        let pass = &mut self.passes[pass_idx];
        match op {
            DrawOpKind::DrawInstanced => pass.draw_instanced_count += 1,
            DrawOpKind::DrawIndexedInstanced => pass.draw_indexed_count += 1,
            DrawOpKind::Dispatch => pass.dispatch_count += 1,
            DrawOpKind::DispatchMesh => pass.dispatch_mesh_count += 1,
            DrawOpKind::ExecuteIndirect => pass.execute_indirect_count += 1,
        }
        if let Some(h) = &pso_hash {
            pass.pso_hashes.insert(h.clone());
        }
        if let Some(h) = &rs_hash {
            pass.root_signature_hashes.insert(h.clone());
        }

        if pass.rt_formats.is_empty() {
            if let Some(pso) = pso_rec {
                if !pso.rt_formats.is_empty() {
                    pass.rt_formats = pso.rt_formats.clone();
                }
            }
            if pass.rt_formats.is_empty() && !state.bound_rtvs.is_empty() {
                let resolved: Vec<u32> = state
                    .bound_rtvs
                    .iter()
                    .filter_map(|h| {
                        store.rtv_handle_to_format.get(h).copied().or_else(|| {
                            store
                                .resources
                                .lookup_rtv(*h)
                                .map(|v| v.dxgi_format)
                                .filter(|&f| f != 0)
                        })
                    })
                    .collect();
                if !resolved.is_empty() {
                    pass.rt_formats = resolved;
                }
            }
        }
        if pass.dsv_format.is_none() {
            pass.dsv_format = pso_rec.and_then(|p| p.dsv_format).filter(|&f| f != 0).or_else(|| {
                state.bound_dsv.and_then(|h| {
                    store
                        .dsv_handle_to_format
                        .get(&h)
                        .copied()
                        .or_else(|| store.resources.lookup_dsv(h).map(|v| v.dxgi_format).filter(|&f| f != 0))
                })
            });
        }

        pass.bindings
            .record_snapshot(&state.bindings, op.is_compute(), &rtv_res_ids, dsv_res_id);

        if self.total_events_recorded < MAX_CAPTURE_EVENTS {
            pass.events.push(DrawDispatchEvent {
                op,
                pso_hash,
                root_signature_sha256: rs_hash,
                rt_count,
                has_dsv,
                args,
            });
            self.total_events_recorded += 1;
        } else {
            self.events_truncated = true;
        }
    }
}

/// Installs opt-in D3D12 shader/PSO/pass capture hooks ONLY when `ASA_CAPTURE_D3D12_FRAME=1`.
#[cfg(windows)]
pub fn attach(host: Option<&crate::host_abi::ClientHostApi>) -> bool {
    hooks::attach(host)
}

/// Restores all patched D3D12 COM vtable slots cleanly on payload detach.
#[cfg(windows)]
pub fn detach() {
    hooks::detach();
}

#[cfg(test)]
mod tests {
    use super::container::test_helpers::{build_dxbc_container, build_dxil_part};
    use super::*;

    #[test]
    fn create_device_prologue_prefix_walks_system_d3d12_bytes_and_rip_rel() {
        // Real `D3D12CreateDevice` prologue prefix (system d3d12.dll, Win11):
        // mov [rsp+8],rbx (5) mov [rsp+0x10],rsi (5) mov [rsp+0x18],rdi (5) -> 15 >= 14.
        let sys = [
            0x48, 0x89, 0x5C, 0x24, 0x08, 0x48, 0x89, 0x6C, 0x24, 0x10, 0x48, 0x89, 0x74, 0x24, 0x18, 0x57, 0x48, 0x83,
            0xEC, 0x30,
        ];
        let p = d3d12_create_device_prologue_prefix(&sys).expect("system prefix");
        assert_eq!(p.len, 15);
        assert_eq!(p.rip_disp_off, None);
        assert_eq!(p.rip_insn_end, None);

        // push rbx; push rdi; sub rsp,0x58; mov rax,[rip+0x10] -> len 14, RIP at 9..13.
        let rip_bytes = [
            0x53, 0x57, 0x48, 0x83, 0xEC, 0x58, 0x48, 0x8B, 0x05, 0x10, 0x00, 0x00, 0x00, 0x90,
        ];
        let p2 = d3d12_create_device_prologue_prefix(&rip_bytes).expect("rip prefix");
        assert_eq!(p2.len, 14);
        assert_eq!(p2.rip_disp_off, Some(9));
        assert_eq!(p2.rip_insn_end, Some(13));

        // Unsupported first instruction / truncated input fail closed.
        assert_eq!(d3d12_create_device_prologue_prefix(&[0xE8, 0, 0, 0, 0]), None);
        assert_eq!(d3d12_create_device_prologue_prefix(&[0x48, 0x89]), None);
        assert_eq!(d3d12_create_device_prologue_prefix(&[]), None);
    }

    #[test]
    fn opt_in_config_defaults_off_and_parses_env_and_aliases() {
        let off = CaptureConfig::from_env_fn(|_| None);
        assert!(!off.enabled);
        assert_eq!(off.trigger_frame_index, None);
        assert_eq!(off.min_world_frames, DEFAULT_MIN_WORLD_FRAMES);
        assert_eq!(off.out_dir, PathBuf::from(DEFAULT_CAPTURE_OUT));
        assert!(!off.rt_readback);
        assert!(!off.pass_filter.is_filtered());

        let off_zero = CaptureConfig::from_env_fn(|k| (k == ENV_CAPTURE_FRAME).then(|| "0".into()));
        assert!(!off_zero.enabled);

        let on = CaptureConfig::from_env_fn(|k| match k {
            ENV_CAPTURE_FRAME => Some("1".into()),
            ENV_CAPTURE_FRAME_INDEX => Some("42".into()),
            ENV_CAPTURE_MIN_WORLD_FRAMES => Some("240".into()),
            ENV_CAPTURE_OUT => Some("/tmp/custom-capture".into()),
            ENV_CAPTURE_PASS_FILTER => Some("BasePass,Tonemap".into()),
            ENV_CAPTURE_RT_READBACK => Some("1".into()),
            _ => None,
        });
        assert!(on.enabled);
        assert_eq!(on.trigger_frame_index, Some(42));
        assert_eq!(on.min_world_frames, 240);
        assert_eq!(on.out_dir, PathBuf::from("/tmp/custom-capture"));
        assert!(on.rt_readback);
        assert!(on.pass_filter.is_filtered());
        assert!(on.pass_filter.matches("BasePass", "Scene/BasePass"));
        assert!(on.pass_filter.matches("Tonemap", "Post/Tonemap"));
        assert!(!on.pass_filter.matches("ShadowDepths", "Scene/ShadowDepths"));

        // Verify legacy/alternate D3D12 aliases are accepted when canonical names are unset.
        let alias = CaptureConfig::from_env_fn(|k| match k {
            ENV_CAPTURE_FRAME => Some("1".into()),
            ENV_CAPTURE_PASS_FILTER_ALIAS => Some("rt_R16G16B16A16_FLOAT".into()),
            ENV_CAPTURE_RT_READBACK_ALIAS => Some("1".into()),
            _ => None,
        });
        assert!(alias.enabled);
        assert!(alias.rt_readback);
        assert_eq!(alias.pass_filter.as_str(), Some("rt_R16G16B16A16_FLOAT"));

        // Canonical env var takes precedence over alias when both are present.
        let precedence = CaptureConfig::from_env_fn(|k| match k {
            ENV_CAPTURE_RT_READBACK => Some("0".into()),
            ENV_CAPTURE_RT_READBACK_ALIAS => Some("1".into()),
            ENV_CAPTURE_PASS_FILTER => Some("Tonemap".into()),
            ENV_CAPTURE_PASS_FILTER_ALIAS => Some("BasePass".into()),
            _ => None,
        });
        assert!(!precedence.rt_readback);
        assert_eq!(precedence.pass_filter.as_str(), Some("Tonemap"));
    }

    #[test]
    fn frame_trigger_machine_handles_world_active_settle_delay_and_explicit_override() {
        // 1. Custom 1-frame settle triggers on first world_active frame.
        let mut immediate = FrameTriggerMachine::with_min_world_frames(None, 1);
        assert_eq!(immediate.on_present(false), TriggerTransition::Noop);
        assert_eq!(immediate.on_present(false), TriggerTransition::Noop);
        assert_eq!(
            immediate.on_present(true),
            TriggerTransition::StartCapture { frame_index: 3 }
        );
        assert_eq!(
            immediate.on_present(true),
            TriggerTransition::FinishAndFlush {
                frame_index: 3,
                world_active: true
            }
        );
        assert_eq!(immediate.on_present(true), TriggerTransition::Noop);

        // 2. Default settle delay (120 consecutive world_active frames) skips early map-load frames
        // and resets its counter if world_active dips back to false during map transition.
        let mut settled = FrameTriggerMachine::new(None);
        assert_eq!(settled.min_world_frames(), DEFAULT_MIN_WORLD_FRAMES);
        assert_eq!(settled.on_present(true), TriggerTransition::Noop);
        assert_eq!(settled.on_present(true), TriggerTransition::Noop);
        assert_eq!(settled.world_active_frames(), 2);
        assert_eq!(settled.on_present(false), TriggerTransition::Noop);
        assert_eq!(settled.world_active_frames(), 0);
        for _ in 0..(DEFAULT_MIN_WORLD_FRAMES - 1) {
            assert_eq!(settled.on_present(true), TriggerTransition::Noop);
        }
        let expected_idx = 3 + DEFAULT_MIN_WORLD_FRAMES;
        assert_eq!(
            settled.on_present(true),
            TriggerTransition::StartCapture {
                frame_index: expected_idx
            }
        );
        assert_eq!(
            settled.on_present(true),
            TriggerTransition::FinishAndFlush {
                frame_index: expected_idx,
                world_active: true
            }
        );
        assert_eq!(settled.on_present(true), TriggerTransition::Noop);

        // 3. Explicit frame_index overrides the 120-frame settle delay immediately.
        let mut explicit = FrameTriggerMachine::new(Some(3));
        assert_eq!(explicit.on_present(false), TriggerTransition::Noop);
        assert_eq!(explicit.on_present(false), TriggerTransition::Noop);
        assert_eq!(
            explicit.on_present(false),
            TriggerTransition::StartCapture { frame_index: 3 }
        );
        assert_eq!(
            explicit.on_present(false),
            TriggerTransition::FinishAndFlush {
                frame_index: 3,
                world_active: false
            }
        );
        assert_eq!(explicit.on_present(true), TriggerTransition::Noop);
    }

    #[test]
    fn vtable_orig_table_isolates_distinct_vtables_and_falls_back_cleanly() {
        let tbl = VtableOrigTable::new();
        assert!(tbl.is_empty());
        assert!(!tbl.is_uniform());
        assert_eq!(tbl.lookup(0x1000), 0);

        let direct_open_vt = 0x7FF8_0001_0000usize;
        let direct_closed_vt = 0x7FF8_0001_1000usize;
        let compute_open_vt = 0x7FF8_0002_0000usize;
        let compute_closed_vt = 0x7FF8_0002_1000usize;

        assert!(tbl.insert(direct_open_vt, 0x1111_0001));
        assert!(tbl.is_uniform());
        assert!(tbl.insert(direct_closed_vt, 0x1111_0002));
        assert!(!tbl.is_uniform());
        assert!(tbl.insert(compute_open_vt, 0x2222_0001));
        assert!(tbl.insert(compute_closed_vt, 0x2222_0002));
        assert_eq!(tbl.len(), 4);

        // Duplicate insert must not overwrite or consume another slot.
        assert!(tbl.insert(direct_open_vt, 0xDEAD_BEEF));
        assert_eq!(tbl.len(), 4);

        // Direct and Compute, Open and Closed each resolve to their own exact original method.
        assert_eq!(tbl.lookup_exact(direct_open_vt), Some(0x1111_0001));
        assert_eq!(tbl.lookup_exact(direct_closed_vt), Some(0x1111_0002));
        assert_eq!(tbl.lookup_exact(compute_open_vt), Some(0x2222_0001));
        assert_eq!(tbl.lookup_exact(compute_closed_vt), Some(0x2222_0002));
        assert_eq!(tbl.lookup(direct_open_vt), 0x1111_0001);
        assert_eq!(tbl.lookup(compute_open_vt), 0x2222_0001);

        // Unknown wrapper vtable returns None on exact lookup and falls back cleanly on lookup().
        assert_eq!(tbl.lookup_exact(0x7FF8_9999_0000), None);
        assert_eq!(tbl.lookup(0x7FF8_9999_0000), 0x1111_0001);

        // Upsert updates existing entry in place.
        assert!(tbl.upsert(compute_open_vt, 0x2222_9999));
        assert_eq!(tbl.len(), 4);
        assert_eq!(tbl.lookup_exact(compute_open_vt), Some(0x2222_9999));

        // Invalid inputs rejected cleanly.
        assert!(!tbl.insert(0, 0x1234));
        assert!(!tbl.insert(1, 0x1234));
        assert!(!tbl.insert(0x3000, 0));
        assert!(!tbl.insert(0x3000, 1));

        tbl.reset();
        assert!(tbl.is_empty());
        assert!(!tbl.is_uniform());
        assert_eq!(tbl.lookup(direct_open_vt), 0);
    }

    #[test]
    fn vtable_orig_table_handles_500_shared_and_distinct_vtables_with_zero_saturation() {
        // 1. 500 distinct NVIDIA per-instance heap vtables sharing one common orig_fn:
        //    must stay on the O(1) lock-free uniform path with 0 drops and 100% exact lookup.
        let shared = VtableOrigTable::new();
        let common_orig = 0x7FF9_AA00_1234usize;
        for i in 0..500usize {
            let vt = 0x0000_0210_0000_0000usize + i * 0x100;
            assert!(shared.insert(vt, common_orig), "shared vtable {i} must never saturate");
        }
        assert_eq!(shared.len(), 500);
        assert!(
            shared.is_uniform(),
            "500 shared-orig vtables must remain on O(1) uniform fast path"
        );
        for i in 0..500usize {
            let vt = 0x0000_0210_0000_0000usize + i * 0x100;
            assert_eq!(shared.lookup(vt), common_orig);
            assert_eq!(shared.lookup_exact(vt), Some(common_orig));
        }
        assert_eq!(shared.lookup_exact(0x0000_0210_FFFF_0000), None);
        assert_eq!(shared.lookup(0x0000_0210_FFFF_0000), common_orig);

        // 2. 500 distinct vtables with 500 distinct orig_fn pointers:
        //    spills cleanly into RwLock<HashMap> with 0 drops and 100% exact original dispatch.
        let distinct = VtableOrigTable::new();
        for i in 0..500usize {
            let vt = 0x0000_0220_0000_0000usize + i * 0x100;
            let orig = 0x7FF9_BB00_0000usize + i * 0x10;
            assert!(distinct.insert(vt, orig), "distinct vtable {i} must never saturate");
        }
        assert_eq!(distinct.len(), 500);
        assert!(!distinct.is_uniform());
        for i in 0..500usize {
            let vt = 0x0000_0220_0000_0000usize + i * 0x100;
            let orig = 0x7FF9_BB00_0000usize + i * 0x10;
            assert_eq!(distinct.lookup(vt), orig);
            assert_eq!(distinct.lookup_exact(vt), Some(orig));
        }

        // Upsert on a spillover entry (>16) updates exact dispatch without losing entries.
        let spill_vt = 0x0000_0220_0000_0000usize + 450 * 0x100;
        let updated_orig = 0x7FF9_CCCC_9999usize;
        assert!(distinct.upsert(spill_vt, updated_orig));
        assert_eq!(distinct.len(), 500);
        assert_eq!(distinct.lookup(spill_vt), updated_orig);
        assert_eq!(distinct.lookup_exact(spill_vt), Some(updated_orig));

        // 3. Log throttling prevents client.log spam across 500 per-instance heap vtables.
        let logged_count = (1..=500).filter(|&n| should_log_dynamic_cl_vtable(n)).count();
        assert_eq!(
            logged_count, 11,
            "expected 8 initial + 3 milestones (16, 64, 256), got {logged_count}"
        );

        shared.reset();
        distinct.reset();
        assert!(shared.is_empty());
        assert!(distinct.is_empty());
    }

    #[test]
    fn shipping_pass_splitting_on_rt_transitions_and_close_triggers_rt_readback_without_pix_events() {
        let mut store = CaptureStore::new();
        let rt1_id = store
            .resources
            .register_resource(ResourceDescRecord {
                resource_id: 0,
                ptr: 0xAA01_0000,
                origin: ResourceOrigin::Committed,
                dimension: ResourceDimension::Texture2D,
                width: 1920,
                height: 1080,
                depth_or_array_size: 1,
                mip_levels: 1,
                dxgi_format: 10, // R16G16B16A16_FLOAT
                sample_count: 1,
                sample_quality: 0,
                flags: 1,
                heap_type: Some(1),
                heap_flags: 0,
                gpu_va_start: None,
                gpu_va_size: None,
            })
            .unwrap();
        let rt2_id = store
            .resources
            .register_resource(ResourceDescRecord {
                resource_id: 0,
                ptr: 0xAA02_0000,
                origin: ResourceOrigin::Committed,
                dimension: ResourceDimension::Texture2D,
                width: 1920,
                height: 1080,
                depth_or_array_size: 1,
                mip_levels: 1,
                dxgi_format: 87, // B8G8R8A8_UNORM
                sample_count: 1,
                sample_quality: 0,
                flags: 1,
                heap_type: Some(1),
                heap_flags: 0,
                gpu_va_start: None,
                gpu_va_size: None,
            })
            .unwrap();
        store.resources.register_view(DescriptorViewRecord {
            kind: DescriptorViewKind::Rtv,
            cpu_handle: 0xD001,
            resource_ptr: 0xAA01_0000,
            resource_gen: 0,
            resource_id: Some(rt1_id),
            dxgi_format: 10,
            view_dimension: 4,
            mip_slice: 0,
            first_array_slice: 0,
            buffer_gpu_va: None,
            buffer_size: None,
        });
        store.resources.register_view(DescriptorViewRecord {
            kind: DescriptorViewKind::Rtv,
            cpu_handle: 0xD002,
            resource_ptr: 0xAA02_0000,
            resource_gen: 0,
            resource_id: Some(rt2_id),
            dxgi_format: 87,
            view_dimension: 4,
            mip_slice: 0,
            first_array_slice: 0,
            buffer_gpu_va: None,
            buffer_size: None,
        });
        let cs_pso_hash = store.register_pso(
            0xC001,
            PsoRecord {
                pso_hash: String::new(),
                kind: PsoKind::Compute,
                root_signature_sha256: None,
                shaders: BTreeMap::new(),
                rt_formats: Vec::new(),
                dsv_format: None,
                sample_desc: None,
                blend: None,
                rasterizer: None,
                depth_stencil: None,
                primitive_topology_type: None,
                sample_mask: None,
            },
        );

        let mut frame = CapturedFrame::new();
        let cl = 0xCAFE_0001usize;

        // Switching RTVs with 0 draws must NOT trigger readback or create empty passes.
        assert_eq!(frame.on_om_set_render_targets(cl, &[0xD001], None), None);
        assert_eq!(frame.on_om_set_render_targets(cl, &[0xD002], None), None);
        assert_eq!(frame.passes.len(), 0);

        // Pass 0: draw twice to RTV1 (R16G16B16A16_FLOAT). Redundant OMSetRenderTargets must NOT split.
        assert_eq!(frame.on_om_set_render_targets(cl, &[0xD001], None), None);
        frame.on_draw_or_dispatch(&store, cl, DrawOpKind::DrawIndexedInstanced, [36, 1, 0, 0]);
        assert_eq!(frame.on_om_set_render_targets(cl, &[0xD001], None), None);
        frame.on_draw_or_dispatch(&store, cl, DrawOpKind::DrawInstanced, [3, 1, 0, 0]);
        assert_eq!(frame.passes.len(), 1);
        assert_eq!(frame.passes[0].name, format!("rt_R16G16B16A16_FLOAT_{rt1_id}"));
        assert_eq!(frame.passes[0].total_draws(), 2);

        // Switching away from RTV1 to RTV2 MUST return Pass 0 for RT readback!
        let rb0 = frame
            .on_om_set_render_targets(cl, &[0xD002], None)
            .expect("switching away from drawn RTV0 must trigger RT readback");
        assert_eq!(rb0.pass_index, 0);
        assert_eq!(rb0.pass_name, format!("rt_R16G16B16A16_FLOAT_{rt1_id}"));
        assert_eq!(rb0.rtv_handles, vec![0xD001]);

        // Pass 1: draw once to RTV2 (B8G8R8A8_UNORM), then close CL -> MUST trigger RT readback for Pass 1!
        frame.on_draw_or_dispatch(&store, cl, DrawOpKind::DrawInstanced, [6, 1, 0, 0]);
        assert_eq!(frame.passes.len(), 2);
        assert_eq!(frame.passes[1].name, format!("rt_B8G8R8A8_UNORM_{rt2_id}"));
        let rb1 = frame
            .on_close_cmdlist(cl)
            .expect("closing CL with drawn synthetic graphics pass must trigger RT readback");
        assert_eq!(rb1.pass_index, 1);
        assert_eq!(rb1.pass_name, format!("rt_B8G8R8A8_UNORM_{rt2_id}"));
        assert_eq!(rb1.rtv_handles, vec![0xD002]);
        // Closing again must not double-trigger.
        assert_eq!(frame.on_close_cmdlist(cl), None);

        // Compute pass on separate command list splits cleanly as compute_<pso_short> with no RT readback.
        let ccl = 0xCAFE_0002usize;
        frame.on_set_pipeline_state(ccl, 0xC001);
        frame.on_draw_or_dispatch(&store, ccl, DrawOpKind::Dispatch, [16, 16, 1, 0]);
        assert_eq!(frame.passes.len(), 3);
        assert_eq!(frame.passes[2].name, format!("compute_{}", &cs_pso_hash[..8]));
        assert_eq!(frame.on_close_cmdlist(ccl), None);

        // Interleaved graphics -> compute -> graphics on the same Direct CL splits compute cleanly.
        let mixed_cl = 0xCAFE_0003usize;
        frame.on_om_set_render_targets(mixed_cl, &[0xD001], None);
        frame.on_draw_or_dispatch(&store, mixed_cl, DrawOpKind::DrawInstanced, [3, 1, 0, 0]);
        frame.on_set_pipeline_state(mixed_cl, 0xC001);
        frame.on_draw_or_dispatch(&store, mixed_cl, DrawOpKind::Dispatch, [8, 8, 1, 0]);
        frame.on_draw_or_dispatch(&store, mixed_cl, DrawOpKind::DrawInstanced, [3, 1, 0, 0]);
        assert_eq!(frame.passes.len(), 6);
        assert_eq!(frame.passes[3].name, format!("rt_R16G16B16A16_FLOAT_{rt1_id}"));
        assert_eq!(frame.passes[4].name, format!("compute_{}", &cs_pso_hash[..8]));
        assert_eq!(frame.passes[5].name, format!("rt_R16G16B16A16_FLOAT_{rt1_id}"));

        // PassFilter still gates synthetic RT readback while recording all pass metadata.
        let mut filtered = CapturedFrame::new();
        filtered.set_pass_filter(PassFilter::new(Some("B8G8R8A8".into())));
        filtered.on_om_set_render_targets(cl, &[0xD001], None);
        filtered.on_draw_or_dispatch(&store, cl, DrawOpKind::DrawInstanced, [3, 1, 0, 0]);
        assert_eq!(filtered.on_om_set_render_targets(cl, &[0xD002], None), None);
        filtered.on_draw_or_dispatch(&store, cl, DrawOpKind::DrawInstanced, [3, 1, 0, 0]);
        let rb_filtered = filtered
            .on_close_cmdlist(cl)
            .expect("B8G8R8A8 synthetic pass matches PassFilter");
        assert_eq!(rb_filtered.pass_index, 1);
        assert_eq!(rb_filtered.rtv_handles, vec![0xD002]);
        assert!(!filtered.passes[0].matched_filter);
        assert!(filtered.passes[1].matched_filter);
    }

    #[test]
    fn interleaved_command_lists_reset_dispatch_mesh_and_nan_json_sanitization() {
        let mut store = CaptureStore::new();
        store.rtv_handle_to_format.insert(0xF001, 28);
        store.dsv_handle_to_format.insert(0xF002, 40);

        let ms_blob = build_dxbc_container(&[(b"ILDB", &build_dxil_part(13, 6, 5, 1, 5))]);
        let ms_hash = store.register_shader_blob(&ms_blob).expect("ILDB mesh shader");
        let mut shaders = BTreeMap::new();
        shaders.insert("MS".into(), ms_hash);
        store.register_pso(
            0x5555,
            PsoRecord {
                pso_hash: String::new(),
                kind: PsoKind::Mesh,
                root_signature_sha256: None,
                shaders,
                rt_formats: vec![24],
                dsv_format: Some(40),
                sample_desc: None,
                blend: None,
                rasterizer: Some(RasterizerStateSummary {
                    depth_bias: f32::NAN,
                    depth_bias_clamp: f32::INFINITY,
                    slope_scaled_depth_bias: f32::NEG_INFINITY,
                    ..RasterizerStateSummary::default()
                }),
                depth_stencil: None,
                primitive_topology_type: None,
                sample_mask: None,
            },
        );

        let mut frame = CapturedFrame::new();
        frame.on_set_pipeline_state(0x101, 0x9999);
        frame.on_om_set_render_targets(0x101, &[0xF001], Some(0xF002));
        frame.on_draw_or_dispatch(&store, 0x101, DrawOpKind::DrawInstanced, [6, 1, 0, 0]);
        frame.on_begin_event(0x202, "Nanite::MeshPass".into());
        frame.on_set_pipeline_state(0x202, 0x5555);
        frame.on_draw_or_dispatch(&store, 0x202, DrawOpKind::DispatchMesh, [32, 1, 1, 0]);
        frame.on_end_event(0x202);
        frame.on_reset_cmdlist(0x202);

        assert_eq!(frame.unresolved_pso_binds, 1);
        assert_eq!(frame.total_dispatch_mesh, 1);
        assert_eq!(frame.passes.len(), 2);
        assert_eq!(frame.passes[0].name, "rt_R8G8B8A8_UNORM_hf001");
        assert_eq!(frame.passes[0].rt_formats, vec![28]);
        assert_eq!(frame.passes[0].dsv_format, Some(40));
        assert_eq!(frame.passes[1].name, "Nanite::MeshPass");
        assert_eq!(frame.passes[1].dispatch_mesh_count, 1);
        assert_eq!(frame.passes[1].total_draws(), 1);

        let json = serialize_manifest_json(12, true, &store, &frame);
        assert!(!json.contains("NaN"), "manifest JSON must never emit NaN");
        assert!(!json.contains("inf"), "manifest JSON must never emit inf");
        assert!(json.contains("\"kind\": \"mesh\""));
        assert!(json.contains("\"shader_model\": \"ms_6_5\""));
        assert!(json.contains("\"unresolved_pso_binds\": 1"));
    }

    #[test]
    fn pass_filter_gates_rtv0_readback_context_while_recording_all_pass_metadata() {
        let store = CaptureStore::new();
        let mut frame = CapturedFrame::new();
        frame.set_pass_filter(PassFilter::new(Some("BasePass".into())));

        frame.on_begin_event(0x1, "ShadowDepths".into());
        frame.on_om_set_render_targets(0x1, &[0xA001], None);
        frame.on_draw_or_dispatch(&store, 0x1, DrawOpKind::DrawIndexedInstanced, [12, 1, 0, 0]);
        assert_eq!(frame.active_pass_rtv0_context(0x1), None);
        frame.on_end_event(0x1);

        frame.on_begin_event(0x1, "BasePass".into());
        frame.on_om_set_render_targets(0x1, &[0xA002], None);
        frame.on_draw_or_dispatch(&store, 0x1, DrawOpKind::DrawIndexedInstanced, [36, 1, 0, 0]);
        let ctx = frame.active_pass_rtv0_context(0x1).expect("BasePass matches filter");
        assert_eq!(ctx.0, 1);
        assert_eq!(ctx.1, "BasePass");
        assert_eq!(ctx.3, 0xA002);
        frame.on_end_event(0x1);

        assert_eq!(frame.passes.len(), 2);
        assert!(!frame.passes[0].matched_filter);
        assert!(frame.passes[1].matched_filter);
        assert_eq!(frame.passes[0].total_draws(), 1);
        assert_eq!(frame.passes[1].total_draws(), 1);
    }

    #[test]
    fn heap_vtable_with_prehooked_reset_is_recorded_once_and_never_repatched() {
        const ORIG: usize = 0xAAAA_0000;
        const DETOUR: usize = 0xBBBB_0000;
        const TEMPLATE_VT: usize = 0x7FFC_0000_1000;
        const HEAP_VT: usize = 0x2D51_80A9_848;
        const RESET_SLOT: usize = 7;

        // Template vtable registered first: all instances share one original (uniform).
        let table = VtableOrigTable::new();
        assert!(table.insert(TEMPLATE_VT, ORIG));
        assert!(table.is_uniform());
        assert_eq!(table.lookup(HEAP_VT), ORIG);

        let seen = SeenVtableSet::new();
        // Heap copy copied from the patched template: Reset already detour, the rest original.
        let detours = [DETOUR; 26];
        let mut slots = [ORIG; 26];
        slots[RESET_SLOT] = DETOUR;
        assert!(!vtable_slots_all_hooked(&slots, &detours));
        assert_eq!(
            plan_cl_vtable_hook(seen.contains(HEAP_VT), vtable_slots_all_hooked(&slots, &detours)),
            ClVtableHookPlan::HookRemaining
        );

        // First encounter: patch only the slots not already detour (Reset is NOT re-patched),
        // record the vtable in the orig table (uniform original) and in the seen set, once.
        let shared_orig = table.lookup(HEAP_VT);
        let mut patches = 0usize;
        for (slot, &detour) in slots.iter_mut().zip(&detours) {
            if *slot != detour {
                *slot = detour;
                patches += 1;
            }
        }
        assert_eq!(patches, 25);
        assert!(table.record_prehooked(HEAP_VT, shared_orig));
        assert!(seen.insert_new(HEAP_VT));
        assert_eq!(table.lookup_exact(HEAP_VT), Some(ORIG));

        // Every later Reset: seen + live slots still detours -> skip with ZERO patches (and, in
        // hooks.rs, zero QueryInterface / blocking lock / VirtualProtect on this path).
        let mut reentry_patches = 0usize;
        for &slot in &slots {
            if slot == DETOUR {
                continue;
            }
            reentry_patches += 1;
        }
        assert_eq!(reentry_patches, 0);
        assert_eq!(
            plan_cl_vtable_hook(seen.contains(HEAP_VT), vtable_slots_all_hooked(&slots, &detours)),
            ClVtableHookPlan::SkipAlreadyHooked
        );
        // Recording is once-only: second attempts report "already recorded".
        assert!(!table.record_prehooked(HEAP_VT, shared_orig));
        assert!(!seen.insert_new(HEAP_VT));
        assert_eq!(table.len(), 2);
        assert_eq!(seen.len(), 1);

        // Freed-address reuse guard: a new command list reusing HEAP_VT with original slots
        // (only Reset copied pre-hooked) must NOT skip, seen or not.
        let mut reused = [ORIG; 26];
        reused[RESET_SLOT] = DETOUR;
        assert_eq!(
            plan_cl_vtable_hook(seen.contains(HEAP_VT), vtable_slots_all_hooked(&reused, &detours)),
            ClVtableHookPlan::HookRemaining
        );
        // Invalid pointers are never recorded.
        assert!(!table.record_prehooked(0, ORIG));
        assert!(!table.record_prehooked(HEAP_VT, 0));
        assert!(!seen.insert_new(0));
        assert!(!vtable_slots_all_hooked(&slots[..25], &detours));
        assert!(!vtable_slots_all_hooked(&[], &[]));
    }

    #[test]
    fn heap_and_freed_vtables_are_never_virtual_protected_or_restored_on_detach() {
        // Image-backed static vtable (driver .rdata): VirtualProtect patch + detach restore.
        let image = classify_vtable_memory(0x02 /* PAGE_READONLY */, MEM_IMAGE_TYPE, MEM_COMMIT_STATE);
        assert_eq!(image, VtableMemoryKind::ImageBacked);
        assert!(vtable_needs_virtual_protect(image));
        assert!(vtable_should_restore_on_detach(image));

        // Per-instance heap vtable (NVIDIA command lists): direct write, NO VirtualProtect
        // (no TLB shootdowns), and NEVER written back on detach (may be freed/reused).
        for ty in [MEM_PRIVATE_TYPE, MEM_MAPPED_TYPE] {
            let heap = classify_vtable_memory(PAGE_READWRITE, ty, MEM_COMMIT_STATE);
            assert_eq!(heap, VtableMemoryKind::WritableHeap);
            assert!(!vtable_needs_virtual_protect(heap));
            assert!(!vtable_should_restore_on_detach(heap));
        }

        // Freed memory (state MEM_FREE, as VirtualQuery reports after free): never touched.
        let freed = classify_vtable_memory(0, 0, MEM_FREE_STATE);
        assert_eq!(freed, VtableMemoryKind::Other);
        assert!(!vtable_should_restore_on_detach(freed));
        // Guarded / no-access committed heap pages are likewise never restored.
        let guarded = classify_vtable_memory(PAGE_READWRITE | PAGE_GUARD, MEM_PRIVATE_TYPE, MEM_COMMIT_STATE);
        assert_eq!(guarded, VtableMemoryKind::Other);
        assert!(!vtable_should_restore_on_detach(guarded));
        let noaccess = classify_vtable_memory(PAGE_NOACCESS, MEM_PRIVATE_TYPE, MEM_COMMIT_STATE);
        assert_eq!(noaccess, VtableMemoryKind::Other);
        assert!(!vtable_should_restore_on_detach(noaccess));
    }

    #[test]
    fn seen_vtable_set_spills_beyond_fast_slots_and_resets() {
        let seen = SeenVtableSet::new();
        assert!(seen.is_empty());
        for i in 0..(SEEN_VTABLE_FAST_SLOTS + 40) {
            let vt = 0x1000usize + i * 0x100;
            assert!(seen.insert_new(vt), "new vtable {vt:#x}");
            assert!(seen.contains(vt));
            assert!(!seen.insert_new(vt), "duplicate vtable {vt:#x}");
        }
        assert_eq!(seen.len(), SEEN_VTABLE_FAST_SLOTS + 40);
        assert!(!seen.contains(0xDEAD_0000));
        seen.reset();
        assert!(seen.is_empty());
        assert!(!seen.contains(0x1000));
        assert!(seen.insert_new(0x1000));
    }

    #[cfg(windows)]
    #[test]
    fn windows_attach_and_detach_are_zero_overhead_noops_when_env_unset() {
        if std::env::var(ENV_CAPTURE_FRAME).ok().as_deref() != Some("1") {
            assert!(!attach(None));
            detach();
        }
    }
}
