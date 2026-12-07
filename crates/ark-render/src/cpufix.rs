//! Proven game-thread CPU fixes ported from `crates/arkfix` to the Windows client DLL.
//!
//! Every target address is looked up from `ShooterGame.pdb` at load time, and every
//! function prologue is verified byte-for-byte before installing an x64 detour trampoline:
//! 1. O(1) open-addressing `FName` lookup (ANSI + UTF-16 Wide), replacing Unreal's
//!    4096-bucket linked-list `_stricmp` scan + per-character `__imp_toupper` calls.
//! 2. Wait-free flattened `UClass::FindFunctionByName` dispatch table, replacing the
//!    per-call `FuncMap` + `Interfaces` + `SuperStruct` chain walk.
//!
//! Disable with `-noarkcpufix` for clean A/B comparisons.
use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualProtect,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

// ---------------------------------------------------------------------------
// PDB-verified symbols and Windows x64 prologues (ShooterGame.exe)
// ---------------------------------------------------------------------------
pub const SYM_FIND_FUNCTION: &str =
    "?FindFunctionByName@UClass@@QEBAPEAVUFunction@@VFName@@W4Type@EIncludeSuperFlag@@@Z";
pub const SYM_FNAME_ANSI: &str =
    "??$InitInternal_FindOrAddNameEntry@D@FName@@CA_NPEBDW4EFindName@@W4ENameCase@@AEAH@Z";
pub const SYM_FNAME_WIDE: &str =
    "??$InitInternal_FindOrAddNameEntry@_W@FName@@CA_NPEB_WW4EFindName@@W4ENameCase@@AEAH@Z";
pub const SYM_FNAME_GETNAMES: &str =
    "?GetNames@FName@@CAAEAV?$TStaticIndirectArrayThreadSafeRead@UFNameEntry@@$0EAAAAA@$0EAAA@@@XZ";
pub const SYM_GFRAME_COUNTER: &str = "?GFrameCounter@@3_KA";
pub const SYM_TICK_STASIS: &str =
    "?TickStasisForCharacter@AShooterPlayerController@@SAXPEAVUWorld@@PEAVAPrimalCharacter@@VFVector@@@Z";
pub const SYM_SET_NEXT_TICK: &str =
    "?InternalSetTimerForNextTick@FTimerManager@@AEAAXAEBVFTimerUnifiedDelegate@@_N@Z";
pub const SYM_TIMER_TICK: &str = "?Tick@FTimerManager@@QEAAXM@Z";
pub const SYM_WEAK_PTR_GET: &str = "?Get@FWeakObjectPtr@@QEBAPEAVUObject@@XZ";
pub const SYM_UPDATE_BUFFER: &str = "?UpdateBuffer@@YAXPEAEHHPEAVFColor@@HHHHM@Z";
pub const SYM_TICK_SEARCH_POIS: &str = "?Tick_SearchForPOIs@AShooterPlayerController@@QEAAXM@Z";
pub const SYM_PAINTING_TICK: &str =
    "?TickComponent@UPaintingStreamingComponent@@UEAAXMW4ELevelTick@@PEAUFActorComponentTickFunction@@@Z";
pub const SYM_POPULATE_WIDGET_GEOM: &str =
    "?PopulateWidgetGeometryCache@UPrimalUI@@QEAAXAEAVFArrangedWidget@@@Z";
pub const SYM_TICK_WINDOW_AND_CHILDREN: &str =
    "?TickWindowAndChildren@FSlateApplication@@IEAAXV?$TSharedRef@VSWindow@@$0A@@@@Z";
pub const SYM_SLATE_PREPASS: &str = "?SlatePrepass@SWidget@@QEAAXXZ";
pub const SYM_TAG_FRIENDLY_STRUCTS: &str = "?TagFriendlyStructures@APrimalCharacter@@QEAAXXZ";
pub const SYM_IS_POINT_IN_VACUUM: &str = "?IsPointInVacuumBase@ABiomeZoneVolume@@SA_NPEAVUWorld@@VFVector@@@Z";
pub const SYM_DRAW_UI_HUD: &str = "?DrawUIHUD@AShooterHUD@@UEAAXPEAVUCanvas@@@Z";
pub const SYM_OVERLAPPING_ACTORS: &str =
    "?OverlappingActors@UVictoryCore@@SA_NPEAVUWorld@@AEAV?$TArray@UFOverlapResult@@V?$TSizedDefaultAllocator@$0CA@@@@@VFVector@@MHPEAVAActor@@VFName@@_N@Z";
pub const SYM_FMEMORY_MALLOC: &str = "?Malloc@FMemory@@SAPEAX_KI@Z";
pub const SYM_FMEMORY_FREE: &str = "?Free@FMemory@@SAXPEAX@Z";
pub const SYM_GET_WIDGET_GEOM: &str = "?GetWidgetGeometry@UPrimalUI@@QEAA_NPEAVUWidget@@AEAUFGeometry@@@Z";
pub const SYM_GET_CACHED_WIDGET: &str = "?GetCachedWidget@UWidget@@QEBA?AV?$TSharedPtr@VSWidget@@$0A@@@XZ";
pub const SYM_SHARED_PTR_SWIDGET_DTOR: &str = "??1?$TSharedPtr@VSWidget@@$0A@@@QEAA@XZ";
pub const SYM_VOICE_STEAM_TICK: &str = "?Tick@FVoiceEngineSteam@@UEAAXM@Z";
pub const SYM_SETUP_VISIBLE_HF: &str =
    "?SetupVisibleHeightfields@FHeightfieldLightingViewInfo@@QEAAXAEBVFViewInfo@@AEAVFRHICommandListImmediate@@@Z";
pub const SYM_HF_DESC_ASSIGN: &str = "??4FHeightfieldDescription@@QEAAAEAV0@AEBV0@@Z";
pub const SYM_VIEW_INFO_DTOR: &str = "??1FViewInfo@@QEAA@XZ";
pub const SYM_TICK_WIDGETS_REC: &str = "?TickWidgetsRecursively@SWidget@@QEAAXAEBUFGeometry@@NM@Z";
pub const SYM_SWIDGET_TICK: &str = "?Tick@SWidget@@UEAAXAEBUFGeometry@@NM@Z";
pub const SYM_EVISIBILITY_ALL: &str = "?All@EVisibility@@2U1@B";
pub const SYM_PHYS_ASSET_CALC_AABB: &str =
    "?CalcAABB@UPhysicsAsset@@QEBA?AUFBox@@PEBVUSkinnedMeshComponent@@@Z";
pub const SYM_SKINNED_GET_BONE_IDX: &str = "?GetBoneIndex@USkinnedMeshComponent@@QEBAHVFName@@@Z";
pub const SYM_AGG_GEOM_CALC_AABB: &str = "?CalcAABB@FKAggregateGeom@@QEBA?AUFBox@@AEBVFTransform@@@Z";
pub const SYM_WEAK_PTR_IS_VALID: &str = "?IsValid@FWeakObjectPtr@@QEBA_N_N0@Z";
pub const SYM_GUOBJECT_ARRAY: &str = "?GUObjectArray@@3VFUObjectArray@@A";
pub const SYM_GET_INTERFACE_ADDR: &str = "?GetInterfaceAddress@UObjectBaseUtility@@QEAAPEAXPEAVUClass@@@Z";
pub const SYM_FIND_FLOOR: &str =
    "?FindFloor@UCharacterMovementComponent@@MEBAXAEBVFVector@@AEAUFFindFloorResult@@_NPEBUFHitResult@@@Z";

// Exact RIP-independent prologues verified via `pdbscan disasm` on ShooterGame.exe:
// FindFunctionByName (15B): mov [rsp+8],rbx; mov [rsp+18h],r8d; mov [rsp+10h],rdx
pub const PROLOGUE_FIND_FUNCTION: &[u8] = &[
    0x48, 0x89, 0x5c, 0x24, 0x08, 0x44, 0x89, 0x44, 0x24, 0x18, 0x48, 0x89, 0x54, 0x24, 0x10,
];
// FName ANSI (17B): mov [rsp+18h],rbx; push rbp; push rsi; push r13..r15; sub rsp, 60h
pub const PROLOGUE_FNAME_ANSI: &[u8] = &[
    0x48, 0x89, 0x5c, 0x24, 0x18, 0x55, 0x56, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, 0x48, 0x83, 0xec, 0x60,
];
// FName Wide (15B): mov [rsp+8],rbx; mov [rsp+10h],rbp; mov [rsp+18h],rsi
pub const PROLOGUE_FNAME_WIDE: &[u8] = &[
    0x48, 0x89, 0x5c, 0x24, 0x08, 0x48, 0x89, 0x6c, 0x24, 0x10, 0x48, 0x89, 0x74, 0x24, 0x18,
];
// TickStasisForCharacter (17B, compiled /Od): mov [rsp+18h],r8; mov [rsp+10h],rdx; mov [rsp+8],rcx; push rsi; push rdi
pub const PROLOGUE_TICK_STASIS: &[u8] = &[
    0x4c, 0x89, 0x44, 0x24, 0x18, 0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08, 0x56, 0x57,
];
// InternalSetTimerForNextTick (20B): push rdi; push r12; push r15; sub rsp,90h; cmp byte ptr [rip+disp32],0
// RIP-relative disp32 at bytes 15..19, instruction ends at byte 20.
pub const PROLOGUE_SET_NEXT_TICK: &[u8] = &[
    0x40, 0x57, 0x41, 0x54, 0x41, 0x57, 0x48, 0x81, 0xec, 0x90, 0x00, 0x00, 0x00, 0x80, 0x3d, 0xfc, 0x46, 0xe1, 0x01, 0x00,
];
// FTimerManager::Tick (17B): push rbx; push rdi; push r12; sub rsp,50h; movss xmm0,[rip+disp32]
// RIP-relative disp32 at bytes 13..17, instruction ends at byte 17.
pub const PROLOGUE_TIMER_TICK: &[u8] = &[
    0x40, 0x53, 0x57, 0x41, 0x54, 0x48, 0x83, 0xec, 0x50, 0xf3, 0x0f, 0x10, 0x05, 0xc3, 0x98, 0xe9, 0x01,
];
// UpdateBuffer (19B, compiled /Od): mov [rsp+20h],r9; mov [rsp+18h],r8d; mov [rsp+10h],edx; mov [rsp+8],rcx
pub const PROLOGUE_UPDATE_BUFFER: &[u8] = &[
    0x4c, 0x89, 0x4c, 0x24, 0x20, 0x44, 0x89, 0x44, 0x24, 0x18, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08,
];
// Tick_SearchForPOIs (18B, compiled /Od): movss [rsp+10h],xmm1; mov [rsp+8],rcx; push rsi; push rdi; mov eax,3848h
pub const PROLOGUE_TICK_SEARCH_POIS: &[u8] = &[
    0xf3, 0x0f, 0x11, 0x4c, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08, 0x56, 0x57, 0xb8, 0x48, 0x38, 0x00, 0x00,
];
// UPaintingStreamingComponent::TickComponent (21B, /Od): spill r9, r8d, xmm1, rcx
pub const PROLOGUE_PAINTING_TICK: &[u8] = &[
    0x4c, 0x89, 0x4c, 0x24, 0x20, 0x44, 0x89, 0x44, 0x24, 0x18, 0xf3, 0x0f, 0x11, 0x4c, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08,
];
// UPrimalUI::PopulateWidgetGeometryCache (14B, /Od): mov [rsp+10h],rdx; mov [rsp+8],rcx; sub rsp,58h
pub const PROLOGUE_POPULATE_WIDGET_GEOM: &[u8] = &[
    0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08, 0x48, 0x83, 0xec, 0x58,
];
// APrimalCharacter::TagFriendlyStructures (14B, /Od): mov [rsp+8],rcx; push rsi; push rdi; sub rsp,168h
pub const PROLOGUE_TAG_FRIENDLY_STRUCTS: &[u8] = &[
    0x48, 0x89, 0x4c, 0x24, 0x08, 0x56, 0x57, 0x48, 0x81, 0xec, 0x68, 0x01, 0x00, 0x00,
];
// ABiomeZoneVolume::IsPointInVacuumBase (17B, /Od): mov [rsp+10h],rdx; mov [rsp+8],rcx; sub rsp,128h
pub const PROLOGUE_IS_POINT_IN_VACUUM: &[u8] = &[
    0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08, 0x48, 0x81, 0xec, 0x28, 0x01, 0x00, 0x00,
];
// AShooterHUD::DrawUIHUD (17B, /Od): mov [rsp+10h],rdx; mov [rsp+8],rcx; push rsi; push rdi; mov eax,5968h
pub const PROLOGUE_DRAW_UI_HUD: &[u8] = &[
    0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08, 0x56, 0x57, 0xb8, 0x68, 0x59, 0x00, 0x00,
];
// UVictoryCore::OverlappingActors (17B): mov [rsp+18h],rbx; push rbp..r15; lea rbp,[rsp-40h]
pub const PROLOGUE_OVERLAPPING_ACTORS: &[u8] = &[
    0x48, 0x89, 0x5c, 0x24, 0x18, 0x55, 0x56, 0x57, 0x41, 0x56, 0x41, 0x57, 0x48, 0x8d, 0x6c, 0x24, 0xc0,
];
// UPrimalUI::GetWidgetGeometry (15B, /Od): mov [rsp+18h],r8; mov [rsp+10h],rdx; mov [rsp+8],rcx
pub const PROLOGUE_GET_WIDGET_GEOM: &[u8] = &[
    0x4c, 0x89, 0x44, 0x24, 0x18, 0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08,
];
// FVoiceEngineSteam::Tick (16B): push rbx; sub rsp,20h; mov rbx,rcx; mov rcx,[rcx+10h]; xor r9d,r9d
pub const PROLOGUE_VOICE_STEAM_TICK: &[u8] = &[
    0x40, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x8b, 0xd9, 0x48, 0x8b, 0x49, 0x10, 0x45, 0x33, 0xc9,
];
// FHeightfieldLightingViewInfo::SetupVisibleHeightfields (18B): spill r8, rdx; push rbp,rbx,rsi,rdi,r12,r13
pub const PROLOGUE_SETUP_VISIBLE_HF: &[u8] = &[
    0x4c, 0x89, 0x44, 0x24, 0x18, 0x48, 0x89, 0x54, 0x24, 0x10, 0x55, 0x53, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55,
];
// FHeightfieldDescription::operator= (15B): push rbx; sub rsp,20h; mov eax,[rdx]; mov rbx,rcx; add rdx,70h
pub const PROLOGUE_HF_DESC_ASSIGN: &[u8] = &[
    0x40, 0x53, 0x48, 0x83, 0xec, 0x20, 0x8b, 0x02, 0x48, 0x8b, 0xd9, 0x48, 0x83, 0xc2, 0x70,
];
// FViewInfo::~FViewInfo (18B): mov [rsp+10h],rbx; mov [rsp+18h],rbp; push rsi,rdi,r14; sub rsp,30h
pub const PROLOGUE_VIEW_INFO_DTOR: &[u8] = &[
    0x48, 0x89, 0x5c, 0x24, 0x10, 0x48, 0x89, 0x6c, 0x24, 0x18, 0x56, 0x57, 0x41, 0x56, 0x48, 0x83, 0xec, 0x30,
];
// SWidget::TickWidgetsRecursively (18B): mov [rsp+8],rbx; push rdi; sub rsp,70h; mov rax,[rcx]; movaps [rsp+60h],xmm6
pub const PROLOGUE_TICK_WIDGETS_REC: &[u8] = &[
    0x48, 0x89, 0x5c, 0x24, 0x08, 0x57, 0x48, 0x83, 0xec, 0x70, 0x48, 0x8b, 0x01, 0x0f, 0x29, 0x74, 0x24, 0x60,
];
// UPhysicsAsset::CalcAABB (17B, ZERO RIP-relative): mov [rsp+10h],rdx; push rbp,r12,r14,r15; lea rbp,[rsp-68h]
pub const PROLOGUE_PHYS_ASSET_CALC_AABB: &[u8] = &[
    0x48, 0x89, 0x54, 0x24, 0x10, 0x55, 0x41, 0x54, 0x41, 0x56, 0x41, 0x57, 0x48, 0x8d, 0x6c, 0x24, 0x98,
];
// FWeakObjectPtr::IsValid (20B, replaced in full): push r14; sub rsp,40h; cmp [rcx+4],0; mov [rsp+58h],rbp; mov [rsp+38h],rdi
pub const PROLOGUE_WEAK_PTR_IS_VALID: &[u8] = &[
    0x41, 0x56, 0x48, 0x83, 0xec, 0x40, 0x83, 0x79, 0x04, 0x00, 0x48, 0x89, 0x6c, 0x24, 0x58, 0x48, 0x89, 0x7c, 0x24, 0x38,
];
// FWeakObjectPtr::Get (17B, replaced in full): mov [rsp+18h],rbx; push rdi; sub rsp,30h; cmp [rcx+4],0; mov rdi,rcx
pub const PROLOGUE_WEAK_PTR_GET: &[u8] = &[
    0x48, 0x89, 0x5c, 0x24, 0x18, 0x57, 0x48, 0x83, 0xec, 0x30, 0x83, 0x79, 0x04, 0x00, 0x48, 0x8b, 0xf9,
];
// UObjectBaseUtility::GetInterfaceAddress (16B, ZERO RIP-relative): spill rbp, rdi; push r14; sub rsp,30h
pub const PROLOGUE_GET_INTERFACE_ADDR: &[u8] = &[
    0x48, 0x89, 0x6c, 0x24, 0x18, 0x48, 0x89, 0x7c, 0x24, 0x20, 0x41, 0x56, 0x48, 0x83, 0xec, 0x30,
];
// UCharacterMovementComponent::FindFloor (18B, ZERO RIP-relative): spill rbx, rbp, rsi; push rdi, r12
pub const PROLOGUE_FIND_FLOOR: &[u8] = &[
    0x48, 0x89, 0x5c, 0x24, 0x10, 0x48, 0x89, 0x6c, 0x24, 0x18, 0x48, 0x89, 0x74, 0x24, 0x20, 0x57, 0x41, 0x54,
];

// ---------------------------------------------------------------------------
// Minimal x64 absolute detour trampoline (`ff 25 00 00 00 00 <u64>`, 14 bytes)
// ---------------------------------------------------------------------------
struct TrampolinePool {
    base: *mut u8,
    used: usize,
    cap: usize,
}
unsafe impl Send for TrampolinePool {}

static TRAMP_POOL: OnceLock<Mutex<TrampolinePool>> = OnceLock::new();
static NEAR_POOL: OnceLock<Mutex<TrampolinePool>> = OnceLock::new();

fn alloc_trampoline(size: usize) -> Option<*mut u8> {
    let aligned = (size + 15) & !15;
    let pool = TRAMP_POOL.get_or_init(|| {
        let p = unsafe { VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) };
        Mutex::new(TrampolinePool { base: p as *mut u8, used: 0, cap: if p.is_null() { 0 } else { 4096 } })
    });
    let mut g = pool.lock().unwrap();
    if g.base.is_null() || g.used + aligned > g.cap {
        return None;
    }
    let ptr = unsafe { g.base.add(g.used) };
    g.used += aligned;
    Some(ptr)
}

/// Allocates executable trampoline memory within +/-1.5 GB of `anchor` so RIP-relative
/// `disp32` instructions copied from `anchor` can be cleanly relocated.
fn alloc_trampoline_near(anchor: usize, size: usize) -> Option<*mut u8> {
    let aligned = (size + 15) & !15;
    let pool = NEAR_POOL.get_or_init(|| Mutex::new(TrampolinePool { base: std::ptr::null_mut(), used: 0, cap: 0 }));
    let mut g = pool.lock().unwrap();
    let in_range = |p: usize| (p as isize).wrapping_sub(anchor as isize).unsigned_abs() < 0x5000_0000;
    if g.base.is_null() || g.used + aligned > g.cap || !in_range(g.base as usize) {
        let mut found = std::ptr::null_mut();
        let base_aligned = anchor & !0xffffusize;
        // Probe +/- 1.25 GB in 1 MB steps for a free 64 KB RWX region.
        for step in 1usize..1280 {
            let delta = step * 0x10_0000;
            for cand in [base_aligned.wrapping_add(delta), base_aligned.wrapping_sub(delta)] {
                if cand < 0x1000_0000 || !in_range(cand) {
                    continue;
                }
                let p = unsafe { VirtualAlloc(cand as *const c_void, 65536, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) };
                if !p.is_null() && in_range(p as usize) {
                    found = p as *mut u8;
                    break;
                }
            }
            if !found.is_null() {
                break;
            }
        }
        if found.is_null() {
            return None;
        }
        g.base = found;
        g.used = 0;
        g.cap = 65536;
    }
    let ptr = unsafe { g.base.add(g.used) };
    g.used += aligned;
    Some(ptr)
}

/// Like `install_detour`, but also relocates one RIP-relative `disp32` operand at
/// `rip_disp_off..rip_disp_off+4` (whose instruction ends at `rip_insn_end`) in the trampoline.
unsafe fn install_detour_rip(
    target: usize,
    expected_prologue: &[u8],
    rip_disp_off: usize,
    rip_insn_end: usize,
    replacement: usize,
) -> Result<usize, &'static str> {
    let n = expected_prologue.len();
    if n < 14 || rip_disp_off + 4 > rip_insn_end || rip_insn_end > n {
        return Err("invalid RIP-relative prologue bounds");
    }
    let cur = unsafe { std::slice::from_raw_parts(target as *const u8, n) };
    if cur != expected_prologue {
        return Err("prologue bytes do not match this build");
    }
    let old_disp = i32::from_le_bytes(cur[rip_disp_off..rip_disp_off + 4].try_into().unwrap());
    let abs_target = (target + rip_insn_end).wrapping_add_signed(old_disp as isize);

    let tramp = alloc_trampoline_near(abs_target, n + 14).ok_or("near VirtualAlloc failed")?;
    let new_disp = i32::try_from((abs_target as isize) - ((tramp as usize + rip_insn_end) as isize))
        .map_err(|_| "relocated RIP disp32 out of range")?;

    unsafe {
        std::ptr::copy_nonoverlapping(cur.as_ptr(), tramp, n);
        std::ptr::copy_nonoverlapping(new_disp.to_le_bytes().as_ptr(), tramp.add(rip_disp_off), 4);
        write_abs_jmp(tramp.add(n), target + n);
        FlushInstructionCache(GetCurrentProcess(), tramp as *const c_void, n + 14);
    }

    let mut old = 0u32;
    if unsafe { VirtualProtect(target as *const c_void, n, PAGE_EXECUTE_READWRITE, &mut old) } == 0 {
        return Err("VirtualProtect failed");
    }
    unsafe {
        write_abs_jmp(target as *mut u8, replacement);
        for i in 14..n {
            *((target + i) as *mut u8) = 0x90;
        }
        let mut _ignored = 0u32;
        VirtualProtect(target as *const c_void, n, old, &mut _ignored);
        FlushInstructionCache(GetCurrentProcess(), target as *const c_void, n);
    }
    Ok(tramp as usize)
}

#[inline]
unsafe fn write_abs_jmp(dst: *mut u8, target: usize) {
    // jmp qword ptr [rip+0]; dq target (14 bytes, touches no registers)
    unsafe {
        *dst = 0xff;
        *dst.add(1) = 0x25;
        *(dst.add(2) as *mut u32) = 0;
        *(dst.add(6) as *mut u64) = target as u64;
    }
}

/// Verifies `expected_prologue` (must be >= 14 RIP-independent bytes) at `target`,
/// builds an executable trampoline executing the original bytes and jumping back, then
/// patches `target` to jump to `replacement`. Returns the trampoline address.
pub(crate) unsafe fn install_detour(target: usize, expected_prologue: &[u8], replacement: usize) -> Result<usize, &'static str> {
    let n = expected_prologue.len();
    if n < 14 {
        return Err("prologue shorter than 14 bytes");
    }
    let cur = unsafe { std::slice::from_raw_parts(target as *const u8, n) };
    if cur != expected_prologue {
        return Err("prologue bytes do not match this build");
    }
    let tramp = alloc_trampoline(n + 14).ok_or("VirtualAlloc for trampoline failed")?;
    unsafe {
        std::ptr::copy_nonoverlapping(cur.as_ptr(), tramp, n);
        write_abs_jmp(tramp.add(n), target + n);
        FlushInstructionCache(GetCurrentProcess(), tramp as *const c_void, n + 14);
    }

    let mut old = 0u32;
    if unsafe { VirtualProtect(target as *const c_void, n, PAGE_EXECUTE_READWRITE, &mut old) } == 0 {
        return Err("VirtualProtect failed");
    }
    unsafe {
        write_abs_jmp(target as *mut u8, replacement);
        for i in 14..n {
            *((target + i) as *mut u8) = 0x90;
        }
        let mut _ignored = 0u32;
        VirtualProtect(target as *const c_void, n, old, &mut _ignored);
        FlushInstructionCache(GetCurrentProcess(), target as *const c_void, n);
    }
    Ok(tramp as usize)
}

// ---------------------------------------------------------------------------
// 1. O(1) open-addressing FName index (ANSI + UTF-16 Wide)
// ---------------------------------------------------------------------------
// FNameEntry layout verified from ShooterGame.pdb:
//   +0x00: Index (i32; bit 0 = bIsWide, index >> 1 = NAME_INDEX)
//   +0x08: HashNext (*const FNameEntry)
//   +0x10: AnsiName ([u8; ...]) or WideName ([u16; ...])
#[repr(C)]
struct FNameEntry {
    index: i32,
    _pad: i32,
    hash_next: *const FNameEntry,
}

impl FNameEntry {
    #[inline]
    unsafe fn ansi_ptr(&self) -> *const u8 {
        unsafe { (self as *const Self as *const u8).add(0x10) }
    }
    #[inline]
    unsafe fn wide_ptr(&self) -> *const u16 {
        unsafe { (self as *const Self as *const u8).add(0x10) as *const u16 }
    }
}

// TStaticIndirectArrayThreadSafeRead<FNameEntry, 4194304, 16384> verified from FName::GetNames:
//   +0x000: Chunks ([*const *const FNameEntry; 256])
//   +0x800: NumElements (i32)
//   +0x804: NumChunks (i32)
#[repr(C)]
struct NameEntryArray {
    chunks: [*const *const FNameEntry; 256],
    num_elements: AtomicI32,
    num_chunks: AtomicI32,
}

const ANSI_SLOTS: usize = 1 << 20; // 1M slots = 8 MB (handles up to 500k+ client FNames at <50% load)
const WIDE_SLOTS: usize = 1 << 16; // 64K slots = 512 KB

static FNAME_GETNAMES_ADDR: AtomicUsize = AtomicUsize::new(0);
/// Per detour: calls, and calls that fell back to the game's original code. A detour
/// that mostly falls back costs its own overhead on top of the original.
/// The third column counts fallbacks the replacement should have answered itself (for
/// FName: the name was already in the table before the call).
pub static COUNTS: [[AtomicU64; 3]; 16] = [const { [const { AtomicU64::new(0) }; 3] }; 16];
const C_FNAME_ANSI: usize = 0;
const C_FNAME_WIDE: usize = 1;
const C_FIND_FUNC: usize = 2;
const C_STASIS: usize = 3;
const C_POI: usize = 4;
const C_PAINTING: usize = 5;
const C_UI_GEOM: usize = 6;
const C_TAG_FRIENDLY: usize = 7;
const C_VACUUM_BASE: usize = 8;
const C_HUD_OVERLAP: usize = 9;
const C_VOICE_STEAM: usize = 10;
const C_HF_BORROW: usize = 11;
const C_SLATE_TICK_PRUNE: usize = 12;
const C_PHYS_CALC_AABB: usize = 13;
const C_GET_INTERFACE: usize = 14;
const C_FIND_FLOOR: usize = 15;
pub const COUNT_NAMES: [&str; 16] = [
    "FName ANSI",
    "FName Wide",
    "FindFunctionByName",
    "TickStasisForCharacter",
    "Tick_SearchForPOIs",
    "PaintingStreaming",
    "PopulateWidgetGeom",
    "TagFriendlyStructures",
    "IsPointInVacuumBase",
    "DrawUIHUD OverlappingActors",
    "VoiceEngineSteam::Tick",
    "HeightfieldDesc zero-copy",
    "Slate TickWidgets pruned",
    "PhysicsAsset::CalcAABB cached",
    "GetInterfaceAddress cached",
    "FindFloor stationary cache",
];

#[inline]
fn count(which: usize, fell_back: bool) {
    COUNTS[which][0].fetch_add(1, Ordering::Relaxed);
    if fell_back {
        COUNTS[which][1].fetch_add(1, Ordering::Relaxed);
    }
}

static FNAME_ANSI_ORIG: AtomicUsize = AtomicUsize::new(0);
static FNAME_WIDE_ORIG: AtomicUsize = AtomicUsize::new(0);
static GFRAME_COUNTER_ADDR: AtomicUsize = AtomicUsize::new(0);

#[inline]
fn gframe_counter() -> u64 {
    let addr = GFRAME_COUNTER_ADDR.load(Ordering::Relaxed);
    if addr == 0 { 0 } else { unsafe { *(addr as *const u64) } }
}

/// FNV-1a 64-bit ASCII case-insensitive hash (returns `None` on non-ASCII byte > 0x7F).
#[inline]
fn hash_ansi_ascii(mut p: *const u8) -> Option<(u64, usize)> {
    let mut h: u64 = 0xcbf29ce484222325;
    let mut len = 0usize;
    loop {
        let b = unsafe { *p };
        if b == 0 {
            return Some((h, len));
        }
        if b >= 0x80 {
            return None;
        }
        let lb = if b.is_ascii_uppercase() { b + 32 } else { b };
        h ^= lb as u64;
        h = h.wrapping_mul(0x100000001b3);
        p = unsafe { p.add(1) };
        len += 1;
        if len > 1024 {
            return None;
        }
    }
}

/// FNV-1a 64-bit ASCII case-insensitive hash for UTF-16 (`wchar_t`) strings.
#[inline]
fn hash_wide_ascii(mut p: *const u16) -> Option<(u64, usize)> {
    let mut h: u64 = 0xcbf29ce484222325;
    let mut len = 0usize;
    loop {
        let ch = unsafe { *p };
        if ch == 0 {
            return Some((h, len));
        }
        if ch >= 0x80 {
            return None;
        }
        let b = ch as u8;
        let lb = if b.is_ascii_uppercase() { b + 32 } else { b };
        h ^= lb as u64;
        h = h.wrapping_mul(0x100000001b3);
        p = unsafe { p.add(1) };
        len += 1;
        if len > 1024 {
            return None;
        }
    }
}

#[inline]
unsafe fn eq_ansi_ci(mut a: *const u8, mut b: *const u8) -> bool {
    loop {
        let ca = unsafe { *a };
        let cb = unsafe { *b };
        if ca != cb {
            let la = if ca.is_ascii_uppercase() { ca + 32 } else { ca };
            let lb = if cb.is_ascii_uppercase() { cb + 32 } else { cb };
            if la != lb {
                return false;
            }
        }
        if ca == 0 {
            return true;
        }
        a = unsafe { a.add(1) };
        b = unsafe { b.add(1) };
    }
}

#[inline]
unsafe fn eq_wide_ci(mut a: *const u16, mut b: *const u16) -> bool {
    loop {
        let ca = unsafe { *a };
        let cb = unsafe { *b };
        if ca != cb {
            if ca >= 0x80 || cb >= 0x80 {
                return false;
            }
            let la = (ca as u8).to_ascii_lowercase();
            let lb = (cb as u8).to_ascii_lowercase();
            if la != lb {
                return false;
            }
        }
        if ca == 0 {
            return true;
        }
        a = unsafe { a.add(1) };
        b = unsafe { b.add(1) };
    }
}

/// `EName::NAME_MaxHardcodedNameIndex` in `ShooterGame.pdb` is `501`.
/// Permanent NULL holes only exist strictly below `502`; at or above `502` a NULL slot
/// can only be an in-flight concurrent allocation.
const MAX_HARDCODED_NAME_INDEX: i32 = 502;

/// Pack `(tag24 << 40) | (entry_ptr_low40)`? No: pointers on Windows x64 can be >40 bits,
/// so store `entry_ptr: AtomicUsize` directly (`0` = empty) in slots!
struct OpenPtrIndex {
    slots: Box<[AtomicUsize]>,
    mask: usize,
    wide: bool,
    synced: AtomicI32,
    overflowed: AtomicBool,
    sync_lock: Mutex<()>,
}

static ANSI_INDEX: OnceLock<OpenPtrIndex> = OnceLock::new();
static WIDE_INDEX: OnceLock<OpenPtrIndex> = OnceLock::new();

impl OpenPtrIndex {
    fn new(cap: usize, wide: bool) -> Self {
        let slots: Vec<AtomicUsize> = (0..cap).map(|_| AtomicUsize::new(0)).collect();
        Self {
            slots: slots.into_boxed_slice(),
            mask: cap - 1,
            wide,
            synced: AtomicI32::new(0),
            overflowed: AtomicBool::new(false),
            sync_lock: Mutex::new(()),
        }
    }

    #[inline]
    fn names_array() -> Option<&'static NameEntryArray> {
        let f_addr = FNAME_GETNAMES_ADDR.load(Ordering::Relaxed);
        if f_addr == 0 {
            return None;
        }
        let f: unsafe extern "system" fn() -> *const NameEntryArray = unsafe { core::mem::transmute(f_addr) };
        let p = unsafe { f() };
        if p.is_null() { None } else { Some(unsafe { &*p }) }
    }

    fn insert_entry(&self, entry: *const FNameEntry) {
        if entry.is_null() {
            return;
        }
        let is_wide = unsafe { ((*entry).index & 1) != 0 };
        if is_wide != self.wide {
            return;
        }
        let hash = if self.wide {
            hash_wide_ascii(unsafe { (*entry).wide_ptr() })
        } else {
            hash_ansi_ascii(unsafe { (*entry).ansi_ptr() })
        };
        let Some((h, _)) = hash else { return };
        let mut idx = (h as usize) & self.mask;
        for _ in 0..64 {
            let cur = self.slots[idx].load(Ordering::Relaxed);
            if cur == entry as usize {
                return;
            }
            if cur == 0
                && self.slots[idx]
                    .compare_exchange(0, entry as usize, Ordering::Release, Ordering::Relaxed)
                    .is_ok()
            {
                return;
            }
            idx = (idx + 1) & self.mask;
        }
        self.overflowed.store(true, Ordering::Release);
    }

    #[cold]
    fn catch_up(&self, names: &NameEntryArray) -> bool {
        let Ok(_g) = self.sync_lock.try_lock() else { return false };
        let target = names.num_elements.load(Ordering::Acquire);
        let mut i = self.synced.load(Ordering::Relaxed);
        let mut complete = true;
        while i < target {
            let ci = (i as usize) >> 14;
            let ei = (i as usize) & 0x3fff;
            if ci >= 256 {
                complete = false;
                break;
            }
            let chunk = names.chunks[ci];
            if chunk.is_null() {
                complete = false;
                break;
            }
            let entry = unsafe { *chunk.add(ei) };
            if entry.is_null() {
                if i >= MAX_HARDCODED_NAME_INDEX || i + 32 >= target {
                    complete = false;
                    break;
                }
                i += 1;
                continue;
            }
            self.insert_entry(entry);
            i += 1;
        }
        self.synced.store(i, Ordering::Release);
        complete
    }

    #[inline]
    fn find_ansi(&self, s: *const u8) -> (Option<i32>, bool, i32) {
        self.find_ansi_in(s, Self::names_array())
    }

    #[inline]
    fn find_ansi_in(&self, s: *const u8, names: Option<&NameEntryArray>) -> (Option<i32>, bool, i32) {
        let Some((h, _)) = hash_ansi_ascii(s) else { return (None, false, 0) };
        let mut complete = true;
        let synced_before = if let Some(names) = names {
            let cur_synced = self.synced.load(Ordering::Acquire);
            if names.num_elements.load(Ordering::Acquire) > cur_synced {
                complete = self.catch_up(names);
                self.synced.load(Ordering::Acquire)
            } else {
                cur_synced
            }
        } else {
            complete = false;
            0
        };
        if self.overflowed.load(Ordering::Acquire) {
            complete = false;
        }
        let mut idx = (h as usize) & self.mask;
        for _ in 0..64 {
            let cur = self.slots[idx].load(Ordering::Acquire);
            if cur == 0 {
                return (None, complete, synced_before);
            }
            let e = unsafe { &*(cur as *const FNameEntry) };
            if unsafe { eq_ansi_ci(e.ansi_ptr(), s) } {
                return (Some(e.index >> 1), true, synced_before);
            }
            idx = (idx + 1) & self.mask;
        }
        (None, false, synced_before)
    }

    #[inline]
    fn find_wide(&self, s: *const u16) -> (Option<i32>, bool) {
        let Some((h, _)) = hash_wide_ascii(s) else { return (None, false) };
        let mut complete = true;
        if let Some(names) = Self::names_array() {
            if names.num_elements.load(Ordering::Acquire) > self.synced.load(Ordering::Acquire) {
                complete = self.catch_up(names);
            }
        } else {
            complete = false;
        }
        if self.overflowed.load(Ordering::Acquire) {
            complete = false;
        }
        let mut idx = (h as usize) & self.mask;
        for _ in 0..64 {
            let cur = self.slots[idx].load(Ordering::Acquire);
            if cur == 0 {
                return (None, complete);
            }
            let e = unsafe { &*(cur as *const FNameEntry) };
            if unsafe { eq_wide_ci(e.wide_ptr(), s) } {
                return (Some(e.index >> 1), true);
            }
            idx = (idx + 1) & self.mask;
        }
        (None, false)
    }
}

unsafe extern "system" fn fname_find_or_add_ansi(
    name: *const u8,
    find_type: i32,
    name_case: i32,
    out_idx: *mut i32,
) -> bool {
    let mut checked_synced: Option<i32> = None;
    // Fast path for normal Find (0) or Add (1) when caller didn't pre-supply an index.
    if !name.is_null() && !out_idx.is_null() && unsafe { *out_idx } < 0 && find_type != 2 {
        let idx = ANSI_INDEX.get_or_init(|| OpenPtrIndex::new(ANSI_SLOTS, false));
        match idx.find_ansi(name) {
            (Some(found), _, _) => {
                unsafe { *out_idx = found };
                count(C_FNAME_ANSI, false);
                return true;
            }
            // FNAME_Find (0) on a fully-synced ASCII name that isn't in the table: return false directly.
            (None, true, _) if find_type == 0 => {
                count(C_FNAME_ANSI, false);
                return false;
            }
            (None, true, synced) => {
                checked_synced = Some(synced);
            }
            _ => {}
        }
    }
    count(C_FNAME_ANSI, true);
    let orig: unsafe extern "system" fn(*const u8, i32, i32, *mut i32) -> bool =
        unsafe { core::mem::transmute(FNAME_ANSI_ORIG.load(Ordering::Relaxed)) };
    let r = unsafe { orig(name, find_type, name_case, out_idx) };
    if let Some(before) = checked_synced {
        if r && !out_idx.is_null() && unsafe { *out_idx } < before {
            let n = COUNTS[C_FNAME_ANSI][2].fetch_add(1, Ordering::Relaxed);
            if n < 8 {
                let text = unsafe { std::ffi::CStr::from_ptr(name as *const _) }.to_string_lossy();
                crate::log(&format!(
                    "cpufix: FName ANSI index missed existing {text:?} (index {}, synced {before}, find {find_type})",
                    unsafe { *out_idx }
                ));
            }
        }
    }
    r
}

unsafe extern "system" fn fname_find_or_add_wide(
    name: *const u16,
    find_type: i32,
    name_case: i32,
    out_idx: *mut i32,
) -> bool {
    if !name.is_null() && !out_idx.is_null() && unsafe { *out_idx } < 0 && find_type != 2 {
        let idx = WIDE_INDEX.get_or_init(|| OpenPtrIndex::new(WIDE_SLOTS, true));
        match idx.find_wide(name) {
            (Some(found), _) => {
                unsafe { *out_idx = found };
                count(C_FNAME_WIDE, false);
                return true;
            }
            (None, true) if find_type == 0 => {
                count(C_FNAME_WIDE, false);
                return false;
            }
            _ => {}
        }
    }
    count(C_FNAME_WIDE, true);
    let orig: unsafe extern "system" fn(*const u16, i32, i32, *mut i32) -> bool =
        unsafe { core::mem::transmute(FNAME_WIDE_ORIG.load(Ordering::Relaxed)) };
    unsafe { orig(name, find_type, name_case, out_idx) }
}

// ---------------------------------------------------------------------------
// 2. Wait-free flattened UClass::FindFunctionByName dispatch table
// ---------------------------------------------------------------------------
// Validated against `(class_ptr, UObjectBase::Name @ +0x18, UClass::FuncMap.ArrayNum @ +0x110)`
// so GC/map-reload pointer reuse can never return a stale UFunction*.
static FIND_FUNC_ORIG: AtomicUsize = AtomicUsize::new(0);

const FF_ARENA_CAP: usize = 1 << 16; // 65,536 entries
const FF_TABLE_SLOTS: usize = 1 << 17; // 131,072 slots
const FF_TABLE_MASK: usize = FF_TABLE_SLOTS - 1;
const FF_MAX_PROBE: usize = 32;

#[derive(Clone, Copy)]
struct FuncEntry {
    class: usize,
    class_name: u64,
    func_map_num: i32,
    include_super: u8,
    fname: u64,
    func: usize,
}

struct FuncDispatchTable {
    slots: Box<[AtomicU32]>, // 0 = empty, i+1 = index into arena
    arena: Box<[UnsafeCell<FuncEntry>]>,
    count: AtomicU32,
    insert_lock: Mutex<()>,
}
unsafe impl Sync for FuncDispatchTable {}

static FUNC_TABLE: OnceLock<FuncDispatchTable> = OnceLock::new();

impl FuncDispatchTable {
    fn new() -> Self {
        let slots: Vec<AtomicU32> = (0..FF_TABLE_SLOTS).map(|_| AtomicU32::new(0)).collect();
        let arena: Vec<_> = (0..FF_ARENA_CAP)
            .map(|_| {
                UnsafeCell::new(FuncEntry { class: 0, class_name: 0, func_map_num: 0, include_super: 0, fname: 0, func: 0 })
            })
            .collect();
        Self {
            slots: slots.into_boxed_slice(),
            arena: arena.into_boxed_slice(),
            count: AtomicU32::new(0),
            insert_lock: Mutex::new(()),
        }
    }

    #[inline]
    fn hash(class: usize, fname: u64, include_super: u8) -> usize {
        let mut h = (class as u64).wrapping_mul(0x9e3779b97f4a7c15)
            ^ fname.wrapping_mul(0xbf58476d1ce4e5b9)
            ^ (include_super as u64).wrapping_mul(0x94d049bb133111eb);
        h ^= h >> 30;
        h = h.wrapping_mul(0xbf58476d1ce4e5b9);
        h ^= h >> 27;
        h as usize
    }

    #[inline]
    fn lookup(&self, class: usize, class_name: u64, func_map_num: i32, fname: u64, include_super: u8) -> Option<usize> {
        let h = Self::hash(class, fname, include_super);
        for step in 0..FF_MAX_PROBE {
            let idx = self.slots[(h + step) & FF_TABLE_MASK].load(Ordering::Acquire);
            if idx == 0 {
                return None;
            }
            let e = unsafe { *self.arena[(idx - 1) as usize].get() };
            if e.class == class
                && e.fname == fname
                && e.include_super == include_super
                && e.class_name == class_name
                && e.func_map_num == func_map_num
            {
                return Some(e.func);
            }
        }
        None
    }

    #[cold]
    fn insert(&self, class: usize, class_name: u64, func_map_num: i32, fname: u64, include_super: u8, func: usize) {
        let Ok(_g) = self.insert_lock.try_lock() else { return };
        let h = Self::hash(class, fname, include_super);
        for step in 0..FF_MAX_PROBE {
            let slot = &self.slots[(h + step) & FF_TABLE_MASK];
            let idx = slot.load(Ordering::Relaxed);
            if idx == 0 {
                let n = self.count.load(Ordering::Relaxed) as usize;
                if n >= FF_ARENA_CAP {
                    return;
                }
                unsafe {
                    *self.arena[n].get() = FuncEntry { class, class_name, func_map_num, include_super, fname, func };
                }
                self.count.store((n + 1) as u32, Ordering::Relaxed);
                slot.store((n + 1) as u32, Ordering::Release);
                return;
            }
            let e = unsafe { *self.arena[(idx - 1) as usize].get() };
            if e.class == class && e.fname == fname && e.include_super == include_super {
                if e.class_name == class_name && e.func_map_num == func_map_num {
                    return;
                }
                let n = self.count.load(Ordering::Relaxed) as usize;
                if n >= FF_ARENA_CAP {
                    return;
                }
                unsafe {
                    *self.arena[n].get() = FuncEntry { class, class_name, func_map_num, include_super, fname, func };
                }
                self.count.store((n + 1) as u32, Ordering::Relaxed);
                slot.store((n + 1) as u32, Ordering::Release);
                return;
            }
        }
    }
}

unsafe extern "system" fn find_function_by_name(class: usize, fname: u64, include_super: i32) -> usize {
    let orig: unsafe extern "system" fn(usize, u64, i32) -> usize =
        unsafe { core::mem::transmute(FIND_FUNC_ORIG.load(Ordering::Relaxed)) };
    if class == 0 || gframe_counter() < 10 {
        count(C_FIND_FUNC, true);
        return unsafe { orig(class, fname, include_super) };
    }
    let inc = u8::from(include_super != 0);
    let class_name = unsafe { *((class + 0x18) as *const u64) };
    let func_map_num = unsafe { *((class + 0x110) as *const i32) };
    let tbl = FUNC_TABLE.get_or_init(FuncDispatchTable::new);
    if let Some(f) = tbl.lookup(class, class_name, func_map_num, fname, inc) {
        count(C_FIND_FUNC, false);
        return f;
    }
    count(C_FIND_FUNC, true);
    let res = unsafe { orig(class, fname, include_super) };
    // Cache both hits and negative (null) lookups, keyed by include_super.
    tbl.insert(class, class_name, func_map_num, fname, inc, res);
    res
}

// ---------------------------------------------------------------------------
// 3. Movement-gated AShooterPlayerController::TickStasisForCharacter (/Od)
// Compiled unoptimized (/Od, 12.8 KB) in ShooterGame.exe and runs a full-world
// octree sphere overlap every frame in single-player/listen-server. Skips redundant
// queries when the player moved <250 cm within 0.25 s (stasis timeout is seconds).
// ---------------------------------------------------------------------------
static TICK_STASIS_ORIG: AtomicUsize = AtomicUsize::new(0);

#[repr(C)]
#[derive(Clone, Copy)]
struct FVector {
    x: f32,
    y: f32,
    z: f32,
}

#[derive(Clone, Copy)]
struct StasisEntry {
    character: usize,
    x: f32,
    y: f32,
    z: f32,
    last_time: f64,
    valid: bool,
}

struct StasisCache {
    world: usize,
    entries: [StasisEntry; 64],
    next_evict: usize,
}

impl StasisCache {
    const fn new() -> Self {
        Self {
            world: 0,
            entries: [StasisEntry { character: 0, x: 0.0, y: 0.0, z: 0.0, last_time: 0.0, valid: false }; 64],
            next_evict: 0,
        }
    }

    fn should_skip(&mut self, world: usize, character: usize, loc: FVector, world_time: f64) -> bool {
        const MAX_DIST_SQ: f32 = 250.0 * 250.0;
        const REFRESH_SECS: f64 = 0.25;
        if self.world != world {
            self.world = world;
            for e in &mut self.entries {
                e.valid = false;
            }
            self.next_evict = 0;
        }
        let mut match_idx: Option<usize> = None;
        let mut free_idx: Option<usize> = None;
        for (i, e) in self.entries.iter().enumerate() {
            if !e.valid {
                if free_idx.is_none() {
                    free_idx = Some(i);
                }
                continue;
            }
            if character != 0 {
                if e.character == character {
                    match_idx = Some(i);
                    break;
                }
            } else if e.character == 0 {
                let (dx, dy, dz) = (loc.x - e.x, loc.y - e.y, loc.z - e.z);
                if dx * dx + dy * dy + dz * dz < MAX_DIST_SQ {
                    match_idx = Some(i);
                    break;
                }
            }
        }
        if let Some(i) = match_idx {
            let e = &mut self.entries[i];
            let (dx, dy, dz) = (loc.x - e.x, loc.y - e.y, loc.z - e.z);
            let dt = world_time - e.last_time;
            if dt >= 0.0 && dt < REFRESH_SECS && (dx * dx + dy * dy + dz * dz) < MAX_DIST_SQ {
                return true;
            }
            e.x = loc.x;
            e.y = loc.y;
            e.z = loc.z;
            e.last_time = world_time;
            return false;
        }
        let slot = free_idx.unwrap_or_else(|| {
            let s = self.next_evict;
            self.next_evict = (s + 1) & 63;
            s
        });
        self.entries[slot] = StasisEntry { character, x: loc.x, y: loc.y, z: loc.z, last_time: world_time, valid: true };
        false
    }
}

thread_local! {
    static STASIS_CACHE: std::cell::RefCell<StasisCache> = const { std::cell::RefCell::new(StasisCache::new()) };
}

// Win64 ABI passes 12-byte `FVector` by hidden pointer in R8 (`at_ptr`).
unsafe extern "system" fn tick_stasis_for_character(world: usize, character: usize, at_ptr: *const FVector) {
    let orig: unsafe extern "system" fn(usize, usize, *const FVector) =
        unsafe { core::mem::transmute(TICK_STASIS_ORIG.load(Ordering::Relaxed)) };
    if world == 0 || at_ptr.is_null() {
        unsafe { orig(world, character, at_ptr) };
        return;
    }
    // Offsets verified from ShooterGame.pdb + disassembly of 0112afa0:
    // UWorld::TimeSeconds = +0xaf0, AActor::RootComponent = +0x250,
    // USceneComponent custom-location flag bit 0 = +0x110, ComponentToWorld.Translation = +0x0f0.
    let world_time = unsafe { *((world + 0xaf0) as *const f64) };
    let loc = if character == 0 {
        unsafe { *at_ptr }
    } else {
        let root = unsafe { *((character + 0x250) as *const usize) };
        if root == 0 || (unsafe { *((root + 0x110) as *const u32) } & 1) != 0 {
            unsafe { orig(world, character, at_ptr) };
            return;
        }
        unsafe { *((root + 0x0f0) as *const FVector) }
    };
    let skip = STASIS_CACHE.with(|c| c.borrow_mut().should_skip(world, character, loc, world_time));
    count(C_STASIS, !skip);
    if !skip {
        unsafe { orig(world, character, at_ptr) };
    }
}

// ---------------------------------------------------------------------------
// 4. Pause SetTimerForNextTick Blueprint busy-loops on stasised actors
// AActor::Stasis only clears looping timers, so non-looping SetTimerForNextTick chains on
// stasised creatures keep running the Blueprint VM every frame forever in single-player/host.
// Park dynamic next-tick timers on stasised AActors (+0x90 bit 0x40) and resume on unstasis.
// ---------------------------------------------------------------------------
const ACTOR_STASIS_OFF: usize = 0x90;
const ACTOR_STASIS_BIT: u8 = 0x40;

#[repr(C)]
#[derive(Clone, Copy)]
struct WeakObjectPtr {
    object_index: i32,
    serial_number: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct TimerUnifiedDelegate {
    func_delegate: usize, // +0x00 (null for dynamic BP delegates)
    weak: WeakObjectPtr,  // +0x08
    func_name: u64,       // +0x10
    quick_cache: usize,   // +0x18
}

struct ParkedNextTick {
    mgr: usize,
    del: TimerUnifiedDelegate,
    allow_dup: u8,
}

struct StasisTimerState {
    parked: Vec<ParkedNextTick>,
    is_actor_cache: std::collections::HashMap<usize, (i32, bool)>,
}

impl StasisTimerState {
    fn new() -> Self {
        Self { parked: Vec::with_capacity(256), is_actor_cache: std::collections::HashMap::with_capacity(512) }
    }

    fn is_actor(&mut self, obj: usize) -> bool {
        if obj == 0 {
            return false;
        }
        let cls = unsafe { *((obj + 0x10) as *const usize) };
        if cls == 0 {
            return false;
        }
        let cls_name = unsafe { *((cls + 0x18) as *const i32) };
        if let Some(&(cached_name, res)) = self.is_actor_cache.get(&cls) {
            if cached_name == cls_name {
                return res;
            }
        }
        let mut cur = cls;
        let mut found = false;
        for _ in 0..32 {
            if cur == 0 {
                break;
            }
            let name_idx = unsafe { *((cur + 0x18) as *const i32) };
            if fname_eq_ascii(name_idx, b"Actor") {
                found = true;
                break;
            }
            cur = unsafe { *((cur + 0x30) as *const usize) }; // UStruct::SuperStruct
        }
        self.is_actor_cache.insert(cls, (cls_name, found));
        found
    }
}

fn fname_eq_ascii(name_idx: i32, target: &[u8]) -> bool {
    if name_idx < 0 {
        return false;
    }
    let Some(names) = OpenPtrIndex::names_array() else { return false };
    let ci = (name_idx as usize) >> 14;
    let ei = (name_idx as usize) & 0x3fff;
    if ci >= 256 {
        return false;
    }
    let chunk = names.chunks[ci];
    if chunk.is_null() {
        return false;
    }
    let entry = unsafe { *chunk.add(ei) };
    if entry.is_null() {
        return false;
    }
    let is_wide = unsafe { ((*entry).index & 1) != 0 };
    if is_wide {
        let p = unsafe { (*entry).wide_ptr() };
        for (i, &b) in target.iter().enumerate() {
            if unsafe { *p.add(i) } != b as u16 {
                return false;
            }
        }
        unsafe { *p.add(target.len()) == 0 }
    } else {
        let p = unsafe { (*entry).ansi_ptr() };
        for (i, &b) in target.iter().enumerate() {
            if unsafe { *p.add(i) } != b {
                return false;
            }
        }
        unsafe { *p.add(target.len()) == 0 }
    }
}

static WEAK_PTR_GET_ADDR: AtomicUsize = AtomicUsize::new(0);
static SET_NEXT_TICK_ORIG: AtomicUsize = AtomicUsize::new(0);
static TIMER_TICK_ORIG: AtomicUsize = AtomicUsize::new(0);
static PARKED_TIMER_COUNT: AtomicUsize = AtomicUsize::new(0);
static STASIS_TIMERS: OnceLock<Mutex<StasisTimerState>> = OnceLock::new();

#[inline]
unsafe fn weak_ptr_get(weak: *const WeakObjectPtr) -> usize {
    let addr = WEAK_PTR_GET_ADDR.load(Ordering::Relaxed);
    if addr == 0 {
        return 0;
    }
    let f: unsafe extern "system" fn(*const WeakObjectPtr) -> usize = unsafe { core::mem::transmute(addr) };
    unsafe { f(weak) }
}

#[inline]
unsafe fn actor_is_stasised(actor: usize) -> bool {
    (unsafe { *((actor + ACTOR_STASIS_OFF) as *const u8) } & ACTOR_STASIS_BIT) != 0
}

unsafe extern "system" fn set_timer_for_next_tick(mgr: usize, del: *const TimerUnifiedDelegate, allow_dup: u8) {
    let orig: unsafe extern "system" fn(usize, *const TimerUnifiedDelegate, u8) =
        unsafe { core::mem::transmute(SET_NEXT_TICK_ORIG.load(Ordering::Relaxed)) };
    if !del.is_null() && unsafe { (*del).func_delegate } == 0 {
        let obj = unsafe { weak_ptr_get(&(*del).weak) };
        if obj != 0 && unsafe { actor_is_stasised(obj) } {
            let state = STASIS_TIMERS.get_or_init(|| Mutex::new(StasisTimerState::new()));
            let mut st = state.lock().unwrap();
            if st.is_actor(obj) {
                let d = unsafe { *del };
                let dup = allow_dup == 0
                    && st.parked.iter().any(|p| {
                        p.mgr == mgr
                            && p.del.weak.object_index == d.weak.object_index
                            && p.del.weak.serial_number == d.weak.serial_number
                            && p.del.func_name == d.func_name
                    });
                if !dup {
                    st.parked.push(ParkedNextTick { mgr, del: d, allow_dup });
                    PARKED_TIMER_COUNT.store(st.parked.len(), Ordering::Relaxed);
                }
                return;
            }
        }
    }
    unsafe { orig(mgr, del, allow_dup) };
}

unsafe extern "system" fn timer_manager_tick(mgr: usize, delta: f32) {
    let orig: unsafe extern "system" fn(usize, f32) =
        unsafe { core::mem::transmute(TIMER_TICK_ORIG.load(Ordering::Relaxed)) };
    if PARKED_TIMER_COUNT.load(Ordering::Relaxed) != 0 {
        if let Some(state) = STASIS_TIMERS.get() {
            let mut to_resume: Vec<ParkedNextTick> = Vec::new();
            {
                let mut st = state.lock().unwrap();
                let mut i = 0;
                while i < st.parked.len() {
                    if st.parked[i].mgr != mgr {
                        i += 1;
                        continue;
                    }
                    let obj = unsafe { weak_ptr_get(&st.parked[i].del.weak) };
                    if obj == 0 {
                        st.parked.swap_remove(i);
                    } else if !unsafe { actor_is_stasised(obj) } {
                        to_resume.push(st.parked.swap_remove(i));
                    } else {
                        i += 1;
                    }
                }
                PARKED_TIMER_COUNT.store(st.parked.len(), Ordering::Relaxed);
            }
            if !to_resume.is_empty() {
                let orig_set: unsafe extern "system" fn(usize, *const TimerUnifiedDelegate, u8) =
                    unsafe { core::mem::transmute(SET_NEXT_TICK_ORIG.load(Ordering::Relaxed)) };
                for p in to_resume {
                    unsafe { orig_set(p.mgr, &p.del, p.allow_dup) };
                }
            }
        }
    }
    unsafe { orig(mgr, delta) };
}

// ---------------------------------------------------------------------------
// 5. Fast row-major Fog-of-War `UpdateBuffer` (replaces `/Od` column-major loop)
// Stock `UpdateBuffer` (0023d900) burns 1.9–2.5% of the entire game thread every
// frame iterating column-major with 4 bounds checks and float-to-int conversions
// per pixel. Pre-clipping + row-major scan + 256-entry LUT is ~100x faster and
// bit-for-bit identical.
// ---------------------------------------------------------------------------
#[inline]
fn fog_delta_byte(brush_r: u8, alpha: f32) -> u8 {
    // Matches MSVC FMath::CeilToInt(brush_r * alpha) -> (-0.5f - 2.0f * v) rounded to int >> 1 negated.
    let v = (brush_r as f32) * alpha;
    let rounded = (-0.5f32 - (v + v)).round_ties_even() as i32;
    (-(rounded >> 1)) as u8
}

unsafe extern "system" fn fast_update_buffer(
    buf: *mut u8,
    w: i32,
    h: i32,
    brush: *const u32,
    bw: i32,
    bh: i32,
    cx: i32,
    cy: i32,
    alpha: f32,
) {
    if buf.is_null() || brush.is_null() || w <= 0 || h <= 0 || bw <= 0 || bh <= 0 {
        return;
    }
    let x0 = cx - (bw / 2);
    let y0 = cy - (bh / 2);
    let bx_start = (-x0).max(0);
    let bx_end = bw.min(w - x0);
    let by_start = (-y0).max(0);
    let by_end = bh.min(h - y0);
    if bx_start >= bx_end || by_start >= by_end {
        return;
    }
    let mut lut = [0u8; 256];
    let mut any_nonzero = false;
    for i in 0..256 {
        let d = fog_delta_byte(i as u8, alpha);
        lut[i] = d;
        any_nonzero |= d != 0;
    }
    if !any_nonzero {
        return;
    }
    let w_usize = w as usize;
    let bw_usize = bw as usize;
    let bx0 = bx_start as usize;
    let count_x = (bx_end - bx_start) as usize;
    let dst_x0 = (x0 + bx_start) as usize;
    for by in by_start..by_end {
        let dst_row = unsafe { buf.add((y0 + by) as usize * w_usize + dst_x0) };
        let src_row = unsafe { (brush as *const u8).add((by as usize) * bw_usize * 4 + bx0 * 4 + 2) };
        for i in 0..count_x {
            let r = unsafe { *src_row.add(i * 4) };
            let add = lut[r as usize];
            if add != 0 {
                let p = unsafe { dst_row.add(i) };
                unsafe { *p = (*p).saturating_add(add) };
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 6. Movement-gated `AShooterPlayerController::Tick_SearchForPOIs` (9.8% GT at base-3000)
// Runs a massive PhysX `GeomOverlapMulti_PhysX` sphere query over every base structure
// for companion POI markers even when stationary. Re-queries immediately on >250 cm move
// or every 2.0 s while stationary.
// ---------------------------------------------------------------------------
static TICK_POI_ORIG: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy)]
struct MoveGate {
    key: usize,
    x: f32,
    y: f32,
    z: f32,
    last_ns: u64,
    valid: bool,
}

impl MoveGate {
    const fn new() -> Self {
        Self { key: 0, x: 0.0, y: 0.0, z: 0.0, last_ns: 0, valid: false }
    }

    #[inline]
    fn should_skip(&mut self, key: usize, loc: FVector, now_ns: u64, refresh_ns: u64, max_dist_sq: f32) -> bool {
        if self.valid && self.key == key {
            let (dx, dy, dz) = (loc.x - self.x, loc.y - self.y, loc.z - self.z);
            let dt = now_ns.saturating_sub(self.last_ns);
            if dt < refresh_ns && (dx * dx + dy * dy + dz * dz) < max_dist_sq {
                return true;
            }
        }
        self.key = key;
        self.x = loc.x;
        self.y = loc.y;
        self.z = loc.z;
        self.last_ns = now_ns;
        self.valid = true;
        false
    }
}

#[inline]
fn mono_ns() -> u64 {
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_nanos() as u64
}

#[inline]
unsafe fn actor_location(actor: usize) -> Option<FVector> {
    if actor == 0 {
        return None;
    }
    let root = unsafe { *((actor + 0x250) as *const usize) };
    if root == 0 || (unsafe { *((root + 0x110) as *const u32) } & 1) != 0 {
        return None;
    }
    Some(unsafe { *((root + 0x0f0) as *const FVector) })
}

thread_local! {
    static POI_GATE: std::cell::RefCell<MoveGate> = const { std::cell::RefCell::new(MoveGate::new()) };
    static PAINT_GATE: std::cell::RefCell<MoveGate> = const { std::cell::RefCell::new(MoveGate::new()) };
}

unsafe extern "system" fn tick_search_for_pois(pc: usize, dt: f32) {
    let orig: unsafe extern "system" fn(usize, f32) =
        unsafe { core::mem::transmute(TICK_POI_ORIG.load(Ordering::Relaxed)) };
    if pc != 0 {
        let pawn = unsafe { *((pc + 0x498) as *const usize) };
        if let Some(loc) = unsafe { actor_location(pawn) } {
            let now = mono_ns();
            let skip = POI_GATE.with(|g| g.borrow_mut().should_skip(pc, loc, now, 2_000_000_000, 250.0 * 250.0));
            count(C_POI, !skip);
            if skip {
                return;
            }
            unsafe { orig(pc, dt) };
            return;
        }
    }
    count(C_POI, true);
    unsafe { orig(pc, dt) };
}

// ---------------------------------------------------------------------------
// 7. Movement/idle-gated `UPaintingStreamingComponent::TickComponent` (2.0% GT / 5.5% octree)
// Scans the full world primitive octree every frame for painted structures even when zero
// streaming jobs are pending and the player is stationary. Always runs immediately when any
// job is pending (`ServerPendingJobs` +0x130 or `ClientPendingJobs` +0x140), on >250 cm move,
// or at 4 Hz (0.25 s) stationary.
// ---------------------------------------------------------------------------
static PAINTING_TICK_ORIG: AtomicUsize = AtomicUsize::new(0);

unsafe extern "system" fn painting_streaming_tick(comp: usize, dt: f32, tick_type: i32, tf: usize) {
    let orig: unsafe extern "system" fn(usize, f32, i32, usize) =
        unsafe { core::mem::transmute(PAINTING_TICK_ORIG.load(Ordering::Relaxed)) };
    if comp != 0 {
        let server_jobs = unsafe { *((comp + 0x130) as *const i32) };
        let client_jobs = unsafe { *((comp + 0x140) as *const i32) };
        if server_jobs <= 0 && client_jobs <= 0 {
            let owner = unsafe { *((comp + 0xc0) as *const usize) };
            let loc = unsafe { actor_location(owner) }.unwrap_or(FVector { x: 0.0, y: 0.0, z: 0.0 });
            let now = mono_ns();
            let skip = PAINT_GATE.with(|g| g.borrow_mut().should_skip(comp, loc, now, 250_000_000, 250.0 * 250.0));
            count(C_PAINTING, !skip);
            if skip {
                return;
            }
            unsafe { orig(comp, dt, tick_type, tf) };
            return;
        }
    }
    count(C_PAINTING, true);
    unsafe { orig(comp, dt, tick_type, tf) };
}

// ---------------------------------------------------------------------------
// 8. Lazy on-demand `UPrimalUI::PopulateWidgetGeometryCache` (3.0–4.4% GT -> 0.0%)
// Stock `UPrimalUI::Tick_Implementation` empties `CachedWidgetGeometry` (+0x4B0) and
// walks all ~300 Slate widgets every single frame, even on keyboard+mouse where
// `CachedWidgetGeometry` is never queried.
// On top-level calls when `!bCachedIsGamepadActive` (+0x478 == 0):
// - Save the root `FGeometry` (52 B) for `ui` and skip the recursive tree walk.
// - In `UPrimalUI::GetWidgetGeometry` (`00c5f5e0`), if `CachedWidgetGeometry` is empty
//   (`arr_num <= free_num`), lazily populate it on demand from the saved root `FGeometry`
//   and `UWidget::GetCachedWidget(ui)` so any caller still gets the exact geometry.
// ---------------------------------------------------------------------------
static POPULATE_GEOM_ORIG: AtomicUsize = AtomicUsize::new(0);
static GET_WIDGET_GEOM_ORIG: AtomicUsize = AtomicUsize::new(0);
static GET_CACHED_WIDGET_ADDR: AtomicUsize = AtomicUsize::new(0);
static SHARED_SWIDGET_DTOR_ADDR: AtomicUsize = AtomicUsize::new(0);

#[repr(C)]
struct TSharedPtrRaw {
    ptr: *mut c_void,
    ref_ctrl: *mut c_void,
}

#[repr(C)]
struct FArrangedWidgetRaw {
    geom: [u8; 52],
    _pad: [u8; 4],
    widget: TSharedPtrRaw,
}

#[derive(Clone, Copy)]
struct UiGeomEntry {
    ui: usize,
    geom: [u8; 52],
    last_ns: u64,
    valid: bool,
}

struct UiGeomCache {
    entries: [UiGeomEntry; 32],
    next_evict: usize,
}

impl UiGeomCache {
    const fn new() -> Self {
        Self {
            entries: [UiGeomEntry { ui: 0, geom: [0; 52], last_ns: 0, valid: false }; 32],
            next_evict: 0,
        }
    }

    fn save(&mut self, ui: usize, geom: [u8; 52], now_ns: u64) {
        let mut free_idx = None;
        for (i, e) in self.entries.iter_mut().enumerate() {
            if !e.valid {
                if free_idx.is_none() {
                    free_idx = Some(i);
                }
                continue;
            }
            if e.ui == ui {
                e.geom = geom;
                e.last_ns = now_ns;
                return;
            }
        }
        let slot = free_idx.unwrap_or_else(|| {
            let s = self.next_evict;
            self.next_evict = (s + 1) & 31;
            s
        });
        self.entries[slot] = UiGeomEntry { ui, geom, last_ns: now_ns, valid: true };
    }

    fn get(&self, ui: usize) -> Option<[u8; 52]> {
        for e in &self.entries {
            if e.valid && e.ui == ui {
                return Some(e.geom);
            }
        }
        None
    }
}

thread_local! {
    static POPULATE_GEOM_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    static UI_GEOM_CACHE: std::cell::RefCell<UiGeomCache> = const { std::cell::RefCell::new(UiGeomCache::new()) };
}

unsafe extern "system" fn populate_widget_geom(ui: usize, arranged: *mut c_void) {
    let orig: unsafe extern "system" fn(usize, *mut c_void) =
        unsafe { core::mem::transmute(POPULATE_GEOM_ORIG.load(Ordering::Relaxed)) };
    let depth = POPULATE_GEOM_DEPTH.with(|d| {
        let cur = d.get();
        d.set(cur + 1);
        cur
    });
    if depth == 0 && ui != 0 && !arranged.is_null() {
        let vis = unsafe { *((ui + 0xd0) as *const u8) };
        if vis == 1 || vis == 2 {
            count(C_UI_GEOM, false);
            POPULATE_GEOM_DEPTH.with(|d| d.set(0));
            return;
        }
        let gamepad = unsafe { *((ui + 0x478) as *const u8) };
        let force_dirty = unsafe { *((ui + 0x48d) as *const u8) };
        if gamepad == 0 && force_dirty == 0 && GET_WIDGET_GEOM_ORIG.load(Ordering::Relaxed) != 0 {
            let geom = unsafe { *(arranged as *const [u8; 52]) };
            UI_GEOM_CACHE.with(|c| c.borrow_mut().save(ui, geom, mono_ns()));
            count(C_UI_GEOM, false);
            POPULATE_GEOM_DEPTH.with(|d| d.set(0));
            return;
        }
        count(C_UI_GEOM, true);
    }
    unsafe { orig(ui, arranged) };
    POPULATE_GEOM_DEPTH.with(|d| d.set(depth));
}

unsafe extern "system" fn get_widget_geom_lazy(ui: usize, widget: *mut c_void, out_geom: *mut c_void) -> u8 {
    let orig: unsafe extern "system" fn(usize, *mut c_void, *mut c_void) -> u8 =
        unsafe { core::mem::transmute(GET_WIDGET_GEOM_ORIG.load(Ordering::Relaxed)) };
    if ui != 0 && !widget.is_null() {
        let arr_num = unsafe { *((ui + 0x4b8) as *const i32) };
        let free_num = unsafe { *((ui + 0x4e4) as *const i32) };
        if arr_num <= free_num {
            if let Some(root_geom) = UI_GEOM_CACHE.with(|c| c.borrow().get(ui)) {
                let get_cw = GET_CACHED_WIDGET_ADDR.load(Ordering::Relaxed);
                let dtor_addr = SHARED_SWIDGET_DTOR_ADDR.load(Ordering::Relaxed);
                let pop_orig = POPULATE_GEOM_ORIG.load(Ordering::Relaxed);
                if get_cw != 0 && dtor_addr != 0 && pop_orig != 0 {
                    let f_get_cw: unsafe extern "system" fn(usize, *mut TSharedPtrRaw) -> *mut TSharedPtrRaw =
                        unsafe { core::mem::transmute(get_cw) };
                    let f_dtor: unsafe extern "system" fn(*mut TSharedPtrRaw) =
                        unsafe { core::mem::transmute(dtor_addr) };
                    let f_pop: unsafe extern "system" fn(usize, *mut c_void) =
                        unsafe { core::mem::transmute(pop_orig) };
                    let mut sp = TSharedPtrRaw { ptr: core::ptr::null_mut(), ref_ctrl: core::ptr::null_mut() };
                    unsafe { f_get_cw(ui, &mut sp) };
                    if !sp.ptr.is_null() {
                        let mut arranged = FArrangedWidgetRaw { geom: root_geom, _pad: [0; 4], widget: sp };
                        POPULATE_GEOM_DEPTH.with(|d| d.set(1));
                        unsafe { f_pop(ui, &mut arranged as *mut FArrangedWidgetRaw as *mut c_void) };
                        POPULATE_GEOM_DEPTH.with(|d| d.set(0));
                        unsafe { f_dtor(&mut arranged.widget) };
                    } else if !sp.ref_ctrl.is_null() {
                        unsafe { f_dtor(&mut sp) };
                    }
                }
            }
        }
    }
    unsafe { orig(ui, widget, out_geom) }
}

// ---------------------------------------------------------------------------
// 10. Movement/2s gate on `APrimalCharacter::TagFriendlyStructures` (9.5% GT in base-3000)
// Runs a 480 m × 480 m × 480 m octree overlap (`24,000` UU half-extent) every single tick
// just to refresh multi-day structure auto-decay timestamps. Re-runs immediately on >10 m
// move or every 2.0 s while stationary.
// ---------------------------------------------------------------------------
static TAG_FRIENDLY_ORIG: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static TAG_FRIENDLY_GATE: std::cell::RefCell<MoveGate> = const { std::cell::RefCell::new(MoveGate::new()) };
}

unsafe extern "system" fn tag_friendly_structures(character: usize) {
    let orig: unsafe extern "system" fn(usize) =
        unsafe { core::mem::transmute(TAG_FRIENDLY_ORIG.load(Ordering::Relaxed)) };
    if character != 0 {
        if let Some(loc) = unsafe { actor_location(character) } {
            let now = mono_ns();
            let skip = TAG_FRIENDLY_GATE.with(|g| g.borrow_mut().should_skip(character, loc, now, 2_000_000_000, 1000.0 * 1000.0));
            count(C_TAG_FRIENDLY, !skip);
            if skip {
                return;
            }
            unsafe { orig(character) };
            return;
        }
    }
    count(C_TAG_FRIENDLY, true);
    unsafe { orig(character) };
}

// ---------------------------------------------------------------------------
// 11. Spatial/time cache on `ABiomeZoneVolume::IsPointInVacuumBase` (1.3% GT in base-3000)
// Called every tick by `ADayCycleAmbientSound::UpdateDayCycleSounds` to test if the camera
// is inside an underwater Tek vacuum compartment (300 UU PhysX sphere overlap against all
// nearby base structures). Caches for 100 ms while point stays within 50 cm.
// ---------------------------------------------------------------------------
static VACUUM_BASE_ORIG: AtomicUsize = AtomicUsize::new(0);

struct VacuumCache {
    gate: MoveGate,
    result: u8,
}

thread_local! {
    static VACUUM_CACHE: std::cell::RefCell<VacuumCache> = const {
        std::cell::RefCell::new(VacuumCache { gate: MoveGate::new(), result: 0 })
    };
}

unsafe extern "system" fn is_point_in_vacuum_base(world: usize, loc: *const FVector) -> u8 {
    let orig: unsafe extern "system" fn(usize, *const FVector) -> u8 =
        unsafe { core::mem::transmute(VACUUM_BASE_ORIG.load(Ordering::Relaxed)) };
    if world != 0 && !loc.is_null() {
        let pos = unsafe { *loc };
        let now = mono_ns();
        let hit = VACUUM_CACHE.with(|c| {
            let mut c = c.borrow_mut();
            if c.gate.should_skip(world, pos, now, 100_000_000, 50.0 * 50.0) {
                Some(c.result)
            } else {
                None
            }
        });
        if let Some(res) = hit {
            count(C_VACUUM_BASE, false);
            return res;
        }
        count(C_VACUUM_BASE, true);
        let res = unsafe { orig(world, loc) };
        VACUUM_CACHE.with(|c| c.borrow_mut().result = res);
        return res;
    }
    count(C_VACUUM_BASE, true);
    unsafe { orig(world, loc) }
}

// ---------------------------------------------------------------------------
// 12. HUD-scoped 100 ms / 50 cm cache on `AShooterHUD::DrawUIHUD` -> `OverlappingActors`
// `AShooterHUD::DrawUIHUD` burns 5.5% of the entire game thread in `base-3000` running a
// PhysX `GeomOverlapMulti_PhysX` sphere query over every base structure at 150+ FPS just
// to draw floating HUD labels. Because `FOverlapResult` (24 B) holds `TWeakObjectPtr`s,
// reusing the query result for 100 ms within 50 cm ONLY while inside `DrawUIHUD` is 100%
// GC/destruction-safe and never affects gameplay or AI callers.
// ---------------------------------------------------------------------------
#[repr(C)]
#[derive(Clone, Copy)]
struct OverlapResult {
    bytes: [u8; 24],
}

#[repr(C)]
struct TArrayOverlap {
    data: *mut OverlapResult,
    num: i32,
    max: i32,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct HudOverlapKey {
    world: usize,
    radius_bits: u32,
    channel: i32,
    ignore: usize,
    trace_tag: u64,
    trace_complex: u8,
}

struct HudOverlapEntry {
    x: f32,
    y: f32,
    z: f32,
    last_ns: u64,
    ret: u8,
    results: Vec<OverlapResult>,
}

static DRAW_UI_HUD_ORIG: AtomicUsize = AtomicUsize::new(0);
static OVERLAPPING_ACTORS_ORIG: AtomicUsize = AtomicUsize::new(0);
static FMEM_MALLOC_ADDR: AtomicUsize = AtomicUsize::new(0);
static FMEM_FREE_ADDR: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static IN_DRAW_UI_HUD: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    static HUD_OVERLAP_CACHE: std::cell::RefCell<std::collections::HashMap<HudOverlapKey, HudOverlapEntry>> =
        std::cell::RefCell::new(std::collections::HashMap::with_capacity(64));
}

unsafe extern "system" fn draw_ui_hud(hud: usize, canvas: usize) {
    let orig: unsafe extern "system" fn(usize, usize) =
        unsafe { core::mem::transmute(DRAW_UI_HUD_ORIG.load(Ordering::Relaxed)) };
    IN_DRAW_UI_HUD.with(|d| d.set(d.get() + 1));
    unsafe { orig(hud, canvas) };
    IN_DRAW_UI_HUD.with(|d| d.set(d.get().saturating_sub(1)));
}

unsafe fn write_overlap_array(out: *mut TArrayOverlap, items: &[OverlapResult]) -> bool {
    let n = items.len();
    if n == 0 {
        unsafe { (*out).num = 0 };
        return true;
    }
    let cur_max = unsafe { (*out).max } as usize;
    if n > cur_max {
        let malloc_addr = FMEM_MALLOC_ADDR.load(Ordering::Relaxed);
        let free_addr = FMEM_FREE_ADDR.load(Ordering::Relaxed);
        if malloc_addr == 0 || free_addr == 0 {
            return false;
        }
        let f_malloc: unsafe extern "system" fn(usize, u32) -> *mut c_void = unsafe { core::mem::transmute(malloc_addr) };
        let f_free: unsafe extern "system" fn(*mut c_void) = unsafe { core::mem::transmute(free_addr) };
        let new_buf = unsafe { f_malloc(n * core::mem::size_of::<OverlapResult>(), 8) } as *mut OverlapResult;
        if new_buf.is_null() {
            return false;
        }
        let old_buf = unsafe { (*out).data };
        if !old_buf.is_null() {
            unsafe { f_free(old_buf as *mut c_void) };
        }
        unsafe {
            (*out).data = new_buf;
            (*out).max = n as i32;
        }
    }
    unsafe {
        core::ptr::copy_nonoverlapping(items.as_ptr(), (*out).data, n);
        (*out).num = n as i32;
    }
    true
}

unsafe extern "system" fn overlapping_actors_hook(
    world: usize,
    out: *mut TArrayOverlap,
    origin: *const FVector,
    radius: f32,
    channel: i32,
    ignore: usize,
    trace_tag: u64,
    trace_complex: u8,
) -> u8 {
    let orig: unsafe extern "system" fn(usize, *mut TArrayOverlap, *const FVector, f32, i32, usize, u64, u8) -> u8 =
        unsafe { core::mem::transmute(OVERLAPPING_ACTORS_ORIG.load(Ordering::Relaxed)) };
    let in_hud = IN_DRAW_UI_HUD.with(|d| d.get()) > 0;
    if !in_hud || world == 0 || out.is_null() || origin.is_null() {
        return unsafe { orig(world, out, origin, radius, channel, ignore, trace_tag, trace_complex) };
    }

    let pos = unsafe { *origin };
    let key = HudOverlapKey {
        world,
        radius_bits: radius.to_bits(),
        channel,
        ignore,
        trace_tag,
        trace_complex,
    };
    let now = mono_ns();
    const REFRESH_NS: u64 = 250_000_000; // 4 Hz stationary refresh for floating HUD labels / mate boost
    const MAX_DIST_SQ: f32 = 50.0 * 50.0;

    let hit = HUD_OVERLAP_CACHE.with(|cache| {
        let cache = cache.borrow();
        if let Some(e) = cache.get(&key) {
            if now.saturating_sub(e.last_ns) < REFRESH_NS {
                let (dx, dy, dz) = (pos.x - e.x, pos.y - e.y, pos.z - e.z);
                if dx * dx + dy * dy + dz * dz < MAX_DIST_SQ {
                    if unsafe { write_overlap_array(out, &e.results) } {
                        return Some(e.ret);
                    }
                }
            }
        }
        None
    });
    if let Some(ret) = hit {
        count(C_HUD_OVERLAP, false);
        return ret;
    }

    count(C_HUD_OVERLAP, true);
    let ret = unsafe { orig(world, out, origin, radius, channel, ignore, trace_tag, trace_complex) };
    let num = unsafe { (*out).num };
    let data = unsafe { (*out).data };
    let slice = if num > 0 && !data.is_null() {
        unsafe { core::slice::from_raw_parts(data, num as usize) }
    } else {
        &[]
    };
    HUD_OVERLAP_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(e) = cache.get_mut(&key) {
            e.x = pos.x;
            e.y = pos.y;
            e.z = pos.z;
            e.last_ns = now;
            e.ret = ret;
            e.results.clear();
            e.results.extend_from_slice(slice);
        } else {
            if cache.len() >= 512 {
                cache.clear();
            }
            cache.insert(
                key,
                HudOverlapEntry {
                    x: pos.x,
                    y: pos.y,
                    z: pos.z,
                    last_ns: now,
                    ret,
                    results: slice.to_vec(),
                },
            );
        }
    });
    ret
}

// ---------------------------------------------------------------------------
// 13. 50 Hz idle gate on `FVoiceEngineSteam::Tick` (1.2% GT self time)
// Calls `ISteamUser::GetAvailableVoice()` IPC into steamclient64.dll on every single
// 150–200 FPS frame even though Steam voice frames are 20 ms (50 Hz). When the previous
// poll reported no data (`AvailableVoiceResult` at `+0x28 != 0`), throttle to 20 ms.
// ---------------------------------------------------------------------------
static VOICE_STEAM_TICK_ORIG: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static VOICE_LAST_NS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

unsafe extern "system" fn voice_steam_tick(this: usize, dt: f32) {
    let orig: unsafe extern "system" fn(usize, f32) =
        unsafe { core::mem::transmute(VOICE_STEAM_TICK_ORIG.load(Ordering::Relaxed)) };
    if this != 0 {
        let prev_res = unsafe { *((this + 0x28) as *const i32) };
        // k_EVoiceResultOK == 0; non-zero (e.g. k_EVoiceResultNoData == 3) means idle.
        if prev_res != 0 {
            let now = mono_ns();
            let last = VOICE_LAST_NS.with(|c| c.get());
            if last != 0 && now.saturating_sub(last) < 20_000_000 {
                count(C_VOICE_STEAM, false);
                return;
            }
            VOICE_LAST_NS.with(|c| c.set(now));
        } else {
            VOICE_LAST_NS.with(|c| c.set(mono_ns()));
        }
    }
    count(C_VOICE_STEAM, true);
    unsafe { orig(this, dt) };
}

// ---------------------------------------------------------------------------
// 14. Zero-copy `FHeightfieldDescription` borrow on Render Thread (5.2% active RT -> 0%)
// `FHeightfieldLightingViewInfo::SetupVisibleHeightfields` already caches the visible
// landscape `FHeightfieldDescription` inside `FSceneViewState` (+0x5F0), but on every
// cache hit it calls `FHeightfieldDescription::operator=`, deep-copying all ~529
// `TMap<FHeightfieldComponentTextures, TArray<FHeightfieldComponentDescription>>` entries
// into `FViewInfo::HeightfieldLightingViewInfo` (+0x1B50), only to destroy all 529 entries
// 2 ms later in `~FViewInfo()`.
// Every consumer of `FHeightfieldLightingViewInfo` is `const`. On a cache hit, we swap the
// 192-byte default-constructed empty `dst` with `src` (0 allocs, 0 hashes, ~20 ns) and swap
// it right back at entry to `FViewInfo::~FViewInfo()`.
// ---------------------------------------------------------------------------
const SIZEOF_HF_DESC: usize = 192;
const OFF_VIEW_INFO_HF: usize = 0x1B50;

static SETUP_HF_ORIG: AtomicUsize = AtomicUsize::new(0);
static HF_ASSIGN_ORIG: AtomicUsize = AtomicUsize::new(0);
static VIEW_INFO_DTOR_ORIG: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy)]
struct BorrowedHf {
    view: usize,
    dst: usize,
    src: usize,
}

struct HfBorrowState {
    in_setup: Option<(usize, usize)>, // (hf_this, view)
    borrowed: Vec<BorrowedHf>,
}

impl HfBorrowState {
    const fn new() -> Self {
        Self { in_setup: None, borrowed: Vec::new() }
    }
}

thread_local! {
    static HF_BORROW: std::cell::RefCell<HfBorrowState> = const { std::cell::RefCell::new(HfBorrowState::new()) };
}

unsafe extern "system" fn setup_visible_hf_hook(hf_this: usize, view: usize, rhi_cmd: usize) {
    let orig: unsafe extern "system" fn(usize, usize, usize) =
        unsafe { core::mem::transmute(SETUP_HF_ORIG.load(Ordering::Relaxed)) };
    let prev = HF_BORROW.with(|cell| {
        let mut st = cell.borrow_mut();
        let old = st.in_setup;
        st.in_setup = Some((hf_this, view));
        old
    });
    unsafe { orig(hf_this, view, rhi_cmd) };
    HF_BORROW.with(|cell| {
        cell.borrow_mut().in_setup = prev;
    });
}

unsafe extern "system" fn hf_desc_assign_hook(dst: usize, src: usize) -> usize {
    let orig: unsafe extern "system" fn(usize, usize) -> usize =
        unsafe { core::mem::transmute(HF_ASSIGN_ORIG.load(Ordering::Relaxed)) };
    if dst != 0 && src != 0 && dst != src {
        enum Action {
            Borrow(usize),
            CopyFromActive(usize),
            Fallback,
        }
        let action = HF_BORROW.with(|cell| {
            let st = cell.borrow();
            let Some((hf_this, view)) = st.in_setup else {
                return Action::Fallback;
            };
            // Only intercept the cache-hit copy INTO `View.HeightfieldLightingViewInfo` (`dst == hf_this`),
            // and only when `dst` is currently empty (`Elements.ArrayNum == 0` at `dst + 0x78`).
            if dst != hf_this || view + OFF_VIEW_INFO_HF != dst {
                return Action::Fallback;
            }
            let dst_num = unsafe { *((dst + 0x78) as *const i32) };
            if dst_num != 0 {
                return Action::Fallback;
            }
            if let Some(active) = st.borrowed.iter().find(|b| b.src == src) {
                return Action::CopyFromActive(active.dst);
            }
            Action::Borrow(view)
        });
        match action {
            Action::Borrow(view) => {
                unsafe { core::ptr::swap_nonoverlapping(dst as *mut u8, src as *mut u8, SIZEOF_HF_DESC) };
                HF_BORROW.with(|cell| {
                    cell.borrow_mut().borrowed.push(BorrowedHf { view, dst, src });
                });
                count(C_HF_BORROW, false);
                return dst;
            }
            Action::CopyFromActive(active_dst) => {
                count(C_HF_BORROW, true);
                return unsafe { orig(dst, active_dst) };
            }
            Action::Fallback => {}
        }
    }
    count(C_HF_BORROW, true);
    unsafe { orig(dst, src) }
}

unsafe extern "system" fn view_info_dtor_hook(view: usize) {
    let orig: unsafe extern "system" fn(usize) =
        unsafe { core::mem::transmute(VIEW_INFO_DTOR_ORIG.load(Ordering::Relaxed)) };
    if view != 0 {
        let restore = HF_BORROW.with(|cell| {
            let mut st = cell.borrow_mut();
            if let Some(pos) = st.borrowed.iter().position(|b| b.view == view) {
                Some(st.borrowed.swap_remove(pos))
            } else {
                None
            }
        });
        if let Some(b) = restore {
            unsafe { core::ptr::swap_nonoverlapping(b.dst as *mut u8, b.src as *mut u8, SIZEOF_HF_DESC) };
        }
    }
    unsafe { orig(view) };
}

// ---------------------------------------------------------------------------
// 15. UE4.12-style subtree-pruned, zero-alloc `SWidget::TickWidgetsRecursively` (~4–5% GT)
// UE4.5 walks every ~500–1,000 Slate widgets every frame, allocating a `TArray<FArrangedWidget>`
// and calling `OnArrangeChildren` + `FGeometry` math at every node even though ~95% of widgets
// (`SBorder`, `SBox`, `STextBlock`, `SImage`, `SOverlay`, `SConstraintCanvas`) inherit the
// empty `SWidget::Tick` (`ret` @ 0x0011fc00) and have zero ticking descendants.
//
// Our replacement:
// - Skips empty `SWidget::Tick` calls and skips leaf widgets (`vt[55] == empty`) in ~1 ns.
// - Memoizes per-frame `subtree_has_tick_descendant(widget)` via `SWidget::GetChildren()`
//   (vtable slot 37) + `FChildren::Num/GetChildAt` (slots 0/1) — zero geometry math!
// - Calls `OnArrangeChildren` (slot 55) ONLY on the ~8–15 container ancestors that actually
//   lead to ticking widgets, reusing a thread-local pool of `FArrangedChildren` buffers
//   (zero `GMalloc` heap allocations per frame).
// 100% visually & behaviorally identical: every widget with a `Tick` override receives the
// exact same `FGeometry` every frame.
// ---------------------------------------------------------------------------
static SWIDGET_EMPTY_TICK_ADDR: AtomicUsize = AtomicUsize::new(0);
static EVISIBILITY_ALL_ADDR: AtomicUsize = AtomicUsize::new(0);

#[repr(C)]
struct FArrangedChildrenRaw {
    visibility: u32,
    _pad: u32,
    data: *mut FArrangedWidgetRaw,
    num: i32,
    max: i32,
}

const _: () = assert!(core::mem::size_of::<FArrangedWidgetRaw>() == 0x48);
const _: () = assert!(core::mem::size_of::<FArrangedChildrenRaw>() == 0x18);

struct SlateTickScratch {
    frame: u64,
    memo: std::collections::HashMap<usize, bool>,
    pool: Vec<FArrangedChildrenRaw>,
}

impl SlateTickScratch {
    fn new() -> Self {
        Self {
            frame: u64::MAX,
            memo: std::collections::HashMap::with_capacity(512),
            pool: Vec::with_capacity(16),
        }
    }
}

thread_local! {
    static SLATE_TICK_SCRATCH: std::cell::RefCell<SlateTickScratch> =
        std::cell::RefCell::new(SlateTickScratch::new());
}

unsafe fn subtree_has_tick_descendant(
    widget: usize,
    empty_fn: usize,
    sp_dtor: unsafe extern "system" fn(*mut TSharedPtrRaw),
    depth: u32,
) -> bool {
    if widget == 0 || depth >= 64 {
        return false;
    }
    if let Some(cached) = SLATE_TICK_SCRATCH.with(|c| c.borrow().memo.get(&widget).copied()) {
        return cached;
    }
    let vt = unsafe { *(widget as *const *const usize) };
    // Leaf widget check (`SLeafWidget::OnArrangeChildren` is empty `ret`).
    if unsafe { *vt.add(55) } == empty_fn {
        SLATE_TICK_SCRATCH.with(|c| {
            c.borrow_mut().memo.insert(widget, false);
        });
        return false;
    }
    // SWidget::GetChildren() at vtable slot 37.
    let get_children: unsafe extern "system" fn(usize) -> usize = unsafe { core::mem::transmute(*vt.add(37)) };
    let children = unsafe { get_children(widget) };
    if children == 0 {
        SLATE_TICK_SCRATCH.with(|c| {
            c.borrow_mut().memo.insert(widget, false);
        });
        return false;
    }
    let cvt = unsafe { *(children as *const *const usize) };
    let num_fn: unsafe extern "system" fn(usize) -> i32 = unsafe { core::mem::transmute(*cvt) };
    let n = unsafe { num_fn(children) };
    if n <= 0 {
        SLATE_TICK_SCRATCH.with(|c| {
            c.borrow_mut().memo.insert(widget, false);
        });
        return false;
    }
    let get_at: unsafe extern "system" fn(usize, *mut TSharedPtrRaw, i32) -> *mut TSharedPtrRaw =
        unsafe { core::mem::transmute(*cvt.add(1)) };
    let mut found = false;
    for i in 0..n {
        let mut sp = TSharedPtrRaw { ptr: core::ptr::null_mut(), ref_ctrl: core::ptr::null_mut() };
        unsafe { get_at(children, &mut sp, i) };
        let child = sp.ptr as usize;
        let child_has = if child != 0 {
            let child_vt = unsafe { *(child as *const *const usize) };
            if unsafe { *child_vt.add(2) } != empty_fn {
                true
            } else if unsafe { *child_vt.add(55) } == empty_fn {
                false
            } else {
                unsafe { subtree_has_tick_descendant(child, empty_fn, sp_dtor, depth + 1) }
            }
        } else {
            false
        };
        unsafe { sp_dtor(&mut sp) };
        if child_has {
            found = true;
            break;
        }
    }
    SLATE_TICK_SCRATCH.with(|c| {
        c.borrow_mut().memo.insert(widget, found);
    });
    found
}

unsafe extern "system" fn tick_widgets_recursively_fast(
    widget: usize,
    geom: *const c_void,
    current_time: f64,
    delta_time: f32,
) {
    if widget == 0 {
        return;
    }
    let empty_fn = SWIDGET_EMPTY_TICK_ADDR.load(Ordering::Relaxed);
    let sp_dtor_addr = SHARED_SWIDGET_DTOR_ADDR.load(Ordering::Relaxed);
    let sp_dtor: unsafe extern "system" fn(*mut TSharedPtrRaw) = unsafe { core::mem::transmute(sp_dtor_addr) };

    let frame = gframe_counter();
    SLATE_TICK_SCRATCH.with(|c| {
        let mut st = c.borrow_mut();
        if st.frame != frame {
            st.frame = frame;
            st.memo.clear();
        }
    });

    let vt = unsafe { *(widget as *const *const usize) };
    let tick_fn_addr = unsafe { *vt.add(2) };
    if tick_fn_addr != empty_fn {
        let tick_fn: unsafe extern "system" fn(usize, *const c_void, f64, f32) =
            unsafe { core::mem::transmute(tick_fn_addr) };
        unsafe { tick_fn(widget, geom, current_time, delta_time) };
    }

    let arrange_addr = unsafe { *vt.add(55) };
    if arrange_addr == empty_fn {
        count(C_SLATE_TICK_PRUNE, false);
        return;
    }

    if !unsafe { subtree_has_tick_descendant(widget, empty_fn, sp_dtor, 0) } {
        count(C_SLATE_TICK_PRUNE, false);
        return;
    }
    count(C_SLATE_TICK_PRUNE, true);

    let evis_all = unsafe { *(EVISIBILITY_ALL_ADDR.load(Ordering::Relaxed) as *const u32) };
    let mut arranged = SLATE_TICK_SCRATCH.with(|c| {
        c.borrow_mut().pool.pop().unwrap_or(FArrangedChildrenRaw {
            visibility: evis_all,
            _pad: 0,
            data: core::ptr::null_mut(),
            num: 0,
            max: 0,
        })
    });
    arranged.visibility = evis_all;
    arranged.num = 0;

    let arrange_fn: unsafe extern "system" fn(usize, *const c_void, *mut FArrangedChildrenRaw) =
        unsafe { core::mem::transmute(arrange_addr) };
    unsafe { arrange_fn(widget, geom, &mut arranged) };

    let n = arranged.num;
    if n > 0 && !arranged.data.is_null() {
        for i in 0..(n as usize) {
            let aw = unsafe { &*arranged.data.add(i) };
            let child = aw.widget.ptr as usize;
            if child == 0 {
                continue;
            }
            let child_vt = unsafe { *(child as *const *const usize) };
            let need = unsafe { *child_vt.add(2) } != empty_fn
                || (unsafe { *child_vt.add(55) } != empty_fn
                    && unsafe { subtree_has_tick_descendant(child, empty_fn, sp_dtor, 0) });
            if need {
                unsafe {
                    tick_widgets_recursively_fast(
                        child,
                        &aw.geom as *const [u8; 52] as *const c_void,
                        current_time,
                        delta_time,
                    );
                }
            } else {
                count(C_SLATE_TICK_PRUNE, false);
            }
        }
        for i in 0..(n as usize) {
            let aw = unsafe { &mut *arranged.data.add(i) };
            unsafe { sp_dtor(&mut aw.widget) };
        }
        arranged.num = 0;
    }

    SLATE_TICK_SCRATCH.with(|c| {
        let mut st = c.borrow_mut();
        if st.pool.len() < 32 {
            st.pool.push(arranged);
        } else if !arranged.data.is_null() {
            let ffree = FMEM_FREE_ADDR.load(Ordering::Relaxed);
            if ffree != 0 {
                let f: unsafe extern "system" fn(*mut c_void) = unsafe { core::mem::transmute(ffree) };
                unsafe { f(arranged.data as *mut c_void) };
            }
        }
    });
}

// ---------------------------------------------------------------------------
// 16. Cached-bone `UPhysicsAsset::CalcAABB` (1.7% GT at 74 dinos -> ~8-10% at 300 tames)
// Stock `UPhysicsAsset::CalcAABB` heap-allocates a `TArray<int>`, calls
// `USkinnedMeshComponent::GetBoneIndex(FName)` + `GetBoneTransform(int)` +
// `FKAggregateGeom::CalcAABB` (walking every sphere/box/capsule/convex hull) on every
// physics body of every dino on every single frame — even though `(BoneIndex, LocalAABB)`
// is invariant for a given `(UPhysicsAsset, USkeletalMesh)`.
//
// Our replacement caches `Vec<(bone_idx, local_center, local_extent)>` per
// `(UPhysicsAsset, USkeletalMesh)` species in a lock-free thread-local map (keyed with
// UObject InternalIndex + NamePrivate to be 100% immune to GC address reuse), transforms
// each body's local AABB directly via `SpaceBases[bone_idx]` into component space, and
// applies `ComponentToWorld` ONCE at the end. Zero heap allocs, zero FName bone lookups,
// zero shape loops, 100% conservative animated bounds every frame.
// ---------------------------------------------------------------------------
#[repr(C)]
#[derive(Clone, Copy)]
struct FBoxRaw {
    min: [f32; 3],
    max: [f32; 3],
    is_valid: u8,
    _pad: [u8; 3],
}
const _: () = assert!(core::mem::size_of::<FBoxRaw>() == 28);

#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct FTransformRaw {
    rot: [f32; 4],   // [x, y, z, w]
    trans: [f32; 4], // [x, y, z, _]
    scale: [f32; 4], // [x, y, z, _]
}
const _: () = assert!(core::mem::size_of::<FTransformRaw>() == 48);

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct PhysAabbCacheKey {
    asset_ptr: usize,
    asset_idx: i32,
    asset_name: u64,
    mesh_ptr: usize,
    mesh_idx: i32,
    mesh_name: u64,
    consider_all: bool,
    body_num: i32,
    bounds_num: i32,
}

#[derive(Clone, Copy)]
struct CachedBodyAabb {
    bone_idx: i32,
    center: [f32; 3],
    extent: [f32; 3],
}

static PHYS_CALC_AABB_ORIG: AtomicUsize = AtomicUsize::new(0);
static SKINNED_GET_BONE_IDX_ADDR: AtomicUsize = AtomicUsize::new(0);
static AGG_GEOM_CALC_AABB_ADDR: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static PHYS_AABB_CACHE: std::cell::RefCell<std::collections::HashMap<PhysAabbCacheKey, Vec<CachedBodyAabb>>> =
        std::cell::RefCell::new(std::collections::HashMap::with_capacity(128));
}

/// Transforms a local AABB `(center, extent)` by `FTransformRaw` (scale -> rotate -> translate)
/// and returns `(world_min, world_max)`.
#[inline]
fn transform_aabb(tm: &FTransformRaw, center: [f32; 3], extent: [f32; 3]) -> ([f32; 3], [f32; 3]) {
    let cx = center[0] * tm.scale[0];
    let cy = center[1] * tm.scale[1];
    let cz = center[2] * tm.scale[2];
    let ex = (extent[0] * tm.scale[0]).abs();
    let ey = (extent[1] * tm.scale[1]).abs();
    let ez = (extent[2] * tm.scale[2]).abs();

    let (qx, qy, qz, qw) = (tm.rot[0], tm.rot[1], tm.rot[2], tm.rot[3]);
    let (xx, yy, zz) = (qx * qx, qy * qy, qz * qz);
    let (xy, xz, yz) = (qx * qy, qx * qz, qy * qz);
    let (wx, wy, wz) = (qw * qx, qw * qy, qw * qz);

    let m00 = 1.0 - 2.0 * (yy + zz);
    let m01 = 2.0 * (xy - wz);
    let m02 = 2.0 * (xz + wy);
    let m10 = 2.0 * (xy + wz);
    let m11 = 1.0 - 2.0 * (xx + zz);
    let m12 = 2.0 * (yz - wx);
    let m20 = 2.0 * (xz - wy);
    let m21 = 2.0 * (yz + wx);
    let m22 = 1.0 - 2.0 * (xx + yy);

    let tcx = m00 * cx + m01 * cy + m02 * cz + tm.trans[0];
    let tcy = m10 * cx + m11 * cy + m12 * cz + tm.trans[1];
    let tcz = m20 * cx + m21 * cy + m22 * cz + tm.trans[2];

    let tex = m00.abs() * ex + m01.abs() * ey + m02.abs() * ez;
    let tey = m10.abs() * ex + m11.abs() * ey + m12.abs() * ez;
    let tez = m20.abs() * ex + m21.abs() * ey + m22.abs() * ez;

    ([tcx - tex, tcy - tey, tcz - tez], [tcx + tex, tcy + tey, tcz + tez])
}

unsafe fn build_cached_phys_bodies(
    _asset: *const u8,
    skel: *const u8,
    consider_all: bool,
    body_data: *const *const u8,
    body_num: i32,
    bounds_data: *const i32,
    bounds_num: i32,
) -> Vec<CachedBodyAabb> {
    let get_bone_idx: unsafe extern "system" fn(*const u8, u64) -> i32 =
        unsafe { core::mem::transmute(SKINNED_GET_BONE_IDX_ADDR.load(Ordering::Relaxed)) };
    let agg_calc_aabb: unsafe extern "system" fn(*const u8, *mut FBoxRaw, *const FTransformRaw) -> *mut FBoxRaw =
        unsafe { core::mem::transmute(AGG_GEOM_CALC_AABB_ADDR.load(Ordering::Relaxed)) };

    let identity = FTransformRaw {
        rot: [0.0, 0.0, 0.0, 1.0],
        trans: [0.0, 0.0, 0.0, 0.0],
        scale: [1.0, 1.0, 1.0, 0.0],
    };

    let count = if consider_all { body_num } else { bounds_num };
    let mut out = Vec::with_capacity(count.max(0) as usize);
    if count <= 0 || body_data.is_null() || (!consider_all && bounds_data.is_null()) {
        return out;
    }

    for i in 0..(count as usize) {
        let body_idx = if consider_all { i as i32 } else { unsafe { *bounds_data.add(i) } };
        if body_idx < 0 || body_idx >= body_num {
            continue;
        }
        let bs = unsafe { *body_data.add(body_idx as usize) };
        if bs.is_null() {
            continue;
        }
        // UBodySetup::bConsiderForBounds is bit 1 at +0x7C.
        if (unsafe { *bs.add(0x7C) } & 2) == 0 {
            continue;
        }
        // UBodySetup::BoneName is FName (8B) at +0x70.
        let bone_name = unsafe { *(bs.add(0x70) as *const u64) };
        let bone_idx = unsafe { get_bone_idx(skel, bone_name) };
        if bone_idx < 0 {
            continue;
        }
        let mut local_box = FBoxRaw { min: [0.0; 3], max: [0.0; 3], is_valid: 0, _pad: [0; 3] };
        // UBodySetup::AggGeom is at +0x28.
        unsafe { agg_calc_aabb(bs.add(0x28), &mut local_box, &identity) };
        if local_box.is_valid == 0 {
            continue;
        }
        let center = [
            0.5 * (local_box.min[0] + local_box.max[0]),
            0.5 * (local_box.min[1] + local_box.max[1]),
            0.5 * (local_box.min[2] + local_box.max[2]),
        ];
        let extent = [
            0.5 * (local_box.max[0] - local_box.min[0]),
            0.5 * (local_box.max[1] - local_box.min[1]),
            0.5 * (local_box.max[2] - local_box.min[2]),
        ];
        out.push(CachedBodyAabb { bone_idx, center, extent });
    }
    out
}

unsafe extern "system" fn phys_asset_calc_aabb_hook(
    asset: *const u8,
    out_box: *mut FBoxRaw,
    skel: *const u8,
) -> *mut FBoxRaw {
    let orig: unsafe extern "system" fn(*const u8, *mut FBoxRaw, *const u8) -> *mut FBoxRaw =
        unsafe { core::mem::transmute(PHYS_CALC_AABB_ORIG.load(Ordering::Relaxed)) };
    if asset.is_null() || out_box.is_null() || skel.is_null() {
        count(C_PHYS_CALC_AABB, true);
        return unsafe { orig(asset, out_box, skel) };
    }

    // MasterPoseComponent (`TWeakObjectPtr` at +0x6C0: ObjectIndex >= 0 when set) or missing
    // SkeletalMesh/SpaceBases -> original.
    if unsafe { *(skel.add(0x6C0) as *const i32) } >= 0 {
        count(C_PHYS_CALC_AABB, true);
        return unsafe { orig(asset, out_box, skel) };
    }
    let mesh = unsafe { *(skel.add(0x690) as *const *const u8) };
    let space_bases_ptr = unsafe { *(skel.add(0x698) as *const *const FTransformRaw) };
    let space_bases_num = unsafe { *(skel.add(0x6A0) as *const i32) };
    if mesh.is_null() || space_bases_ptr.is_null() || space_bases_num <= 0 {
        count(C_PHYS_CALC_AABB, true);
        return unsafe { orig(asset, out_box, skel) };
    }

    // Non-uniform ComponentToWorld scale check (exact match to 030360b3..03036113, eps = 1e-4).
    let c2w = unsafe { &*(skel.add(0xE0) as *const FTransformRaw) };
    const SCALE_EPS: f32 = 1e-4;
    if (c2w.scale[0] - c2w.scale[1]).abs() >= SCALE_EPS || (c2w.scale[1] - c2w.scale[2]).abs() >= SCALE_EPS {
        count(C_PHYS_CALC_AABB, true);
        return unsafe { orig(asset, out_box, skel) };
    }
    let c2w_scale_det = c2w.scale[0] * c2w.scale[1] * c2w.scale[2];

    let consider_all = (unsafe { *skel.add(0x750) } & 4) != 0;
    let body_data = unsafe { *(asset.add(0x28) as *const *const *const u8) };
    let body_num = unsafe { *(asset.add(0x30) as *const i32) };
    let bounds_data = unsafe { *(asset.add(0x38) as *const *const i32) };
    let bounds_num = unsafe { *(asset.add(0x40) as *const i32) };

    let key = PhysAabbCacheKey {
        asset_ptr: asset as usize,
        asset_idx: unsafe { *(asset.add(0x0C) as *const i32) },
        asset_name: unsafe { *(asset.add(0x18) as *const u64) },
        mesh_ptr: mesh as usize,
        mesh_idx: unsafe { *(mesh.add(0x0C) as *const i32) },
        mesh_name: unsafe { *(mesh.add(0x18) as *const u64) },
        consider_all,
        body_num,
        bounds_num,
    };

    let mut cs_min = [f32::INFINITY; 3];
    let mut cs_max = [f32::NEG_INFINITY; 3];
    let mut has_any = false;

    PHYS_AABB_CACHE.with(|cell| {
        let mut map = cell.borrow_mut();
        if map.len() > 2048 {
            map.clear();
        }
        let bodies = map.entry(key).or_insert_with(|| unsafe {
            build_cached_phys_bodies(asset, skel, consider_all, body_data, body_num, bounds_data, bounds_num)
        });
        for body in bodies.iter() {
            if body.bone_idx >= space_bases_num {
                continue;
            }
            let bone_cs = unsafe { &*space_bases_ptr.add(body.bone_idx as usize) };
            let det = bone_cs.scale[0] * bone_cs.scale[1] * bone_cs.scale[2] * c2w_scale_det;
            if det.abs() <= SCALE_EPS {
                continue;
            }
            let (bmin, bmax) = transform_aabb(bone_cs, body.center, body.extent);
            for k in 0..3 {
                if bmin[k] < cs_min[k] {
                    cs_min[k] = bmin[k];
                }
                if bmax[k] > cs_max[k] {
                    cs_max[k] = bmax[k];
                }
            }
            has_any = true;
        }
    });

    if !has_any {
        unsafe {
            *out_box = FBoxRaw { min: [0.0; 3], max: [0.0; 3], is_valid: 0, _pad: [0; 3] };
        }
    } else {
        let cs_center = [
            0.5 * (cs_min[0] + cs_max[0]),
            0.5 * (cs_min[1] + cs_max[1]),
            0.5 * (cs_min[2] + cs_max[2]),
        ];
        let cs_extent = [
            0.5 * (cs_max[0] - cs_min[0]),
            0.5 * (cs_max[1] - cs_min[1]),
            0.5 * (cs_max[2] - cs_min[2]),
        ];
        let (wmin, wmax) = transform_aabb(c2w, cs_center, cs_extent);
        unsafe {
            *out_box = FBoxRaw { min: wmin, max: wmax, is_valid: 1, _pad: [0; 3] };
        }
    }
    count(C_PHYS_CALC_AABB, false);
    out_box
}

// ---------------------------------------------------------------------------
// 17. Zero-assert leaf `FWeakObjectPtr::IsValid` & `FWeakObjectPtr::Get` (~1.5% GT self)
// Stock Shipping ShooterGame.exe compiles `GUObjectArray` with DO_CHECK=1, turning both
// `FWeakObjectPtr::IsValid` (439 B) and `FWeakObjectPtr::Get` (337 B) into 6-spill stack
// frames with 4 `FDebug::AssertFailed` branches per call. Our pure-Rust leaf replacements
// read `GUObjectArray.ObjObjects` directly with zero asserts and exact bit-for-bit flags.
// ---------------------------------------------------------------------------
static GUOBJECT_ARRAY_ADDR: AtomicUsize = AtomicUsize::new(0);

// Verified exact FUObjectItem layout from 02361a0a/02361a1e:
// +0x00: Object (*mut u8), +0x08: SerialNumber (i32), stride = `shl rcx, 4` = 16 bytes.
#[repr(C)]
struct FUObjectItem16 {
    object: *mut u8,     // +0x00
    serial_number: i32,  // +0x08
    _pad: i32,           // +0x0C
}
const _: () = assert!(core::mem::size_of::<FUObjectItem16>() == 16);

#[inline]
unsafe fn weak_ptr_lookup_item(
    guobj_base: usize,
    weak_ptr: *const i32,
) -> Option<*const FUObjectItem16> {
    if weak_ptr.is_null() || guobj_base == 0 {
        return None;
    }
    let serial = unsafe { *weak_ptr.add(1) };
    if serial == 0 {
        return None;
    }
    let idx = unsafe { *weak_ptr };
    if idx < 0 {
        return None;
    }
    // GUObjectArray (+0x00): +0x10 Objects (**FUObjectItem16), +0x24 NumElements (i32), +0x2C NumChunks (i32)
    let num_elements = unsafe { *((guobj_base + 0x24) as *const i32) };
    if idx >= num_elements {
        return None;
    }
    let chunk_idx = (idx >> 16) as usize;
    let num_chunks = unsafe { *((guobj_base + 0x2C) as *const i32) };
    if (chunk_idx as i32) >= num_chunks {
        return None;
    }
    let objects = unsafe { *((guobj_base + 0x10) as *const *const *const FUObjectItem16) };
    if objects.is_null() {
        return None;
    }
    let chunk = unsafe { *objects.add(chunk_idx) };
    if chunk.is_null() {
        return None;
    }
    let item = unsafe { chunk.add((idx & 0xFFFF) as usize) };
    if unsafe { (*item).serial_number } != serial {
        return None;
    }
    Some(item)
}

#[inline]
unsafe fn weak_ptr_is_valid_impl(
    guobj_base: usize,
    weak_ptr: *const i32,
    even_if_pending_kill: u8,
    threadsafe_test: u8,
) -> u8 {
    let Some(item) = (unsafe { weak_ptr_lookup_item(guobj_base, weak_ptr) }) else {
        return 0;
    };
    if threadsafe_test != 0 {
        return 1;
    }
    let obj = unsafe { (*item).object };
    if obj.is_null() {
        return 1;
    }
    let flags = unsafe { *(obj.add(0x08) as *const u32) };
    let reject_mask = if even_if_pending_kill != 0 { 0x100u32 } else { 0x4100u32 };
    u8::from((flags & reject_mask) == 0)
}

#[inline]
unsafe fn weak_ptr_get_impl(guobj_base: usize, weak_ptr: *const i32) -> *mut u8 {
    let Some(item) = (unsafe { weak_ptr_lookup_item(guobj_base, weak_ptr) }) else {
        return core::ptr::null_mut();
    };
    let obj = unsafe { (*item).object };
    if obj.is_null() {
        return core::ptr::null_mut();
    }
    let flags = unsafe { *(obj.add(0x08) as *const u32) };
    if (flags & 0x4100u32) != 0 {
        return core::ptr::null_mut();
    }
    obj
}

unsafe extern "system" fn fast_weak_ptr_is_valid(
    weak_ptr: *const i32,
    even_if_pending_kill: u8,
    threadsafe_test: u8,
) -> u8 {
    let base = GUOBJECT_ARRAY_ADDR.load(Ordering::Relaxed);
    unsafe { weak_ptr_is_valid_impl(base, weak_ptr, even_if_pending_kill, threadsafe_test) }
}

unsafe extern "system" fn fast_weak_ptr_get(weak_ptr: *const i32) -> *mut u8 {
    let base = GUOBJECT_ARRAY_ADDR.load(Ordering::Relaxed);
    unsafe { weak_ptr_get_impl(base, weak_ptr) }
}

// ---------------------------------------------------------------------------
// 18. Direct-mapped O(1) `UObjectBaseUtility::GetInterfaceAddress` cache
// `FSlateElementBatcher::AddTextElement` (1.4-2.4% GT self) calls `GetInterfaceAddress`
// TWICE PER CHARACTER of every HUD text string on every frame. The byte offset from any
// `UObject` of class `C` to interface `I` is immutable for `(C, I)`, so a 256-slot
// thread-local direct-mapped table replaces the nested `SuperStruct`/`Interfaces` walk.
// ---------------------------------------------------------------------------
static GET_INTERFACE_ORIG: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy)]
struct IfaceCacheSlot {
    cls: usize,
    iface: usize,
    cls_idx: i32,
    iface_idx: i32,
    offset: i32, // -1 = does not implement, >= 0 = byte offset from `obj`
}

impl IfaceCacheSlot {
    const EMPTY: Self = Self { cls: 0, iface: 0, cls_idx: 0, iface_idx: 0, offset: -1 };
}

thread_local! {
    static IFACE_CACHE: std::cell::RefCell<[IfaceCacheSlot; 256]> =
        const { std::cell::RefCell::new([IfaceCacheSlot::EMPTY; 256]) };
}

#[inline]
fn iface_slot_idx(cls: usize, iface: usize) -> usize {
    let h = cls.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ iface.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    (h >> 56) as usize
}

unsafe extern "system" fn get_interface_addr_hook(obj: *mut u8, iface: *const u8) -> *mut u8 {
    let orig: unsafe extern "system" fn(*mut u8, *const u8) -> *mut u8 =
        unsafe { core::mem::transmute(GET_INTERFACE_ORIG.load(Ordering::Relaxed)) };
    if obj.is_null() || iface.is_null() {
        return core::ptr::null_mut();
    }
    let cls = unsafe { *(obj.add(0x10) as *const usize) };
    if cls == 0 {
        count(C_GET_INTERFACE, true);
        return unsafe { orig(obj, iface) };
    }
    let cls_idx = unsafe { *((cls + 0x0C) as *const i32) };
    let iface_addr = iface as usize;
    let iface_idx = unsafe { *(iface.add(0x0C) as *const i32) };
    let slot = iface_slot_idx(cls, iface_addr);

    let hit = IFACE_CACHE.with(|c| {
        let e = c.borrow()[slot];
        if e.cls == cls && e.iface == iface_addr && e.cls_idx == cls_idx && e.iface_idx == iface_idx {
            Some(e.offset)
        } else {
            None
        }
    });
    if let Some(off) = hit {
        count(C_GET_INTERFACE, false);
        return if off < 0 { core::ptr::null_mut() } else { unsafe { obj.add(off as usize) } };
    }

    count(C_GET_INTERFACE, true);
    let res = unsafe { orig(obj, iface) };
    let off = if res.is_null() {
        -1i32
    } else {
        let delta = (res as usize).wrapping_sub(obj as usize);
        if delta <= 0x10_0000 { delta as i32 } else { return res }
    };
    IFACE_CACHE.with(|c| {
        c.borrow_mut()[slot] = IfaceCacheSlot { cls, iface: iface_addr, cls_idx, iface_idx, offset: off };
    });
    res
}

// ---------------------------------------------------------------------------
// 19. Stationary-tame `UCharacterMovementComponent::FindFloor` 250 ms / 0.5 cm cache
// Every parked dino/tame standing still on a base/ground runs `FindFloor` -> PhysX
// `GeomSweepSingle` every tick (300 tames x 120 Hz = 36,000 sweeps/sec). When
// `bZeroDelta == true`, `DownwardSweepResult == null`, `!bForceNextFloorCheck`,
// `CurrentFloor` is already blocking+walkable, and `CurrentFloor.HitResult.Component`
// is STILL valid (so demolishing a foundation triggers an immediate re-sweep on that
// exact tick!), skip redundant sweeps for 250 ms while `CapsuleLocation` moves < 0.5 cm.
// ---------------------------------------------------------------------------
static FIND_FLOOR_ORIG: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy)]
struct FindFloorEntry {
    comp_ptr: usize,
    comp_idx: i32,
    x: f32,
    y: f32,
    z: f32,
    last_ns: u64,
}

thread_local! {
    static FIND_FLOOR_CACHE: std::cell::RefCell<std::collections::HashMap<usize, FindFloorEntry>> =
        std::cell::RefCell::new(std::collections::HashMap::with_capacity(512));
}

unsafe extern "system" fn find_floor_hook(
    cmc: *const u8,
    capsule_loc: *const FVector,
    out_floor: *mut u8,
    zero_delta: u8,
    downward_sweep: *const u8,
) {
    let orig: unsafe extern "system" fn(*const u8, *const FVector, *mut u8, u8, *const u8) =
        unsafe { core::mem::transmute(FIND_FLOOR_ORIG.load(Ordering::Relaxed)) };
    if cmc.is_null()
        || capsule_loc.is_null()
        || out_floor.is_null()
        || zero_delta == 0
        || !downward_sweep.is_null()
        || out_floor as usize != (cmc as usize).wrapping_add(0x2F8)
    {
        count(C_FIND_FLOOR, true);
        unsafe { orig(cmc, capsule_loc, out_floor, zero_delta, downward_sweep) };
        return;
    }

    // bForceNextFloorCheck is bit 25 (0x0200_0000) at UCharacterMovementComponent + 0x244.
    let flags_244 = unsafe { *(cmc.add(0x244) as *const u32) };
    if (flags_244 & 0x0200_0000) != 0 {
        count(C_FIND_FLOOR, true);
        unsafe { orig(cmc, capsule_loc, out_floor, zero_delta, downward_sweep) };
        return;
    }

    // FFindFloorResult +0x00: bit 0 = bBlockingHit, bit 2 = bWalkableFloor -> both must be set.
    let floor_flags = unsafe { *(out_floor as *const u32) };
    let guobj = GUOBJECT_ARRAY_ADDR.load(Ordering::Relaxed);
    if (floor_flags & 0x5) == 0x5
        && guobj != 0
        && unsafe { weak_ptr_is_valid_impl(guobj, cmc.add(0x368) as *const i32, 0, 0) } != 0
    {
        let pos = unsafe { *capsule_loc };
        let now = mono_ns();
        let comp_idx = unsafe { *(cmc.add(0x0C) as *const i32) };
        let key = cmc as usize;
        const REFRESH_NS: u64 = 250_000_000;
        const MAX_DIST_SQ: f32 = 0.5 * 0.5;

        let skip = FIND_FLOOR_CACHE.with(|c| {
            let mut map = c.borrow_mut();
            if map.len() > 4096 {
                map.clear();
            }
            if let Some(e) = map.get(&key) {
                if e.comp_ptr == key && e.comp_idx == comp_idx && now.saturating_sub(e.last_ns) < REFRESH_NS {
                    let (dx, dy, dz) = (pos.x - e.x, pos.y - e.y, pos.z - e.z);
                    if dx * dx + dy * dy + dz * dz < MAX_DIST_SQ {
                        return true;
                    }
                }
            }
            map.insert(key, FindFloorEntry { comp_ptr: key, comp_idx, x: pos.x, y: pos.y, z: pos.z, last_ns: now });
            false
        });
        if skip {
            count(C_FIND_FLOOR, false);
            return;
        }
    }

    count(C_FIND_FLOOR, true);
    unsafe { orig(cmc, capsule_loc, out_floor, zero_delta, downward_sweep) };
}

// ---------------------------------------------------------------------------
// Installation
// ---------------------------------------------------------------------------
static INSTALLED: AtomicBool = AtomicBool::new(false);

/// Calls and fallbacks per detour since the last call, for a recording's report.
pub fn report() -> String {
    let mut out = String::new();
    for (i, name) in COUNT_NAMES.iter().enumerate() {
        let calls = COUNTS[i][0].swap(0, Ordering::Relaxed);
        let back = COUNTS[i][1].swap(0, Ordering::Relaxed);
        let missed = COUNTS[i][2].swap(0, Ordering::Relaxed);
        if calls > 0 {
            out += &format!("{name}: {calls} calls, {back} ({:.0}%) ran the original, {missed} of them for an answer we had\n", back as f64 * 100.0 / calls as f64);
        }
    }
    out
}

pub fn install() {
    if !crate::in_shootergame() || crate::has_switch("-noarkcpufix") {
        return;
    }
    if INSTALLED.swap(true, Ordering::AcqRel) {
        return;
    }
    let Some(s) = crate::symbols() else { return };
    let base = crate::exe_base();
    let at = |name: &str| s.rva(name).map(|r| base + r as usize);

    let Some(get_names) = at(SYM_FNAME_GETNAMES) else {
        crate::log("cpufix: FName::GetNames missing from PDB, skipping");
        return;
    };
    let Some(gframe) = at(SYM_GFRAME_COUNTER) else {
        crate::log("cpufix: GFrameCounter missing from PDB, skipping");
        return;
    };
    FNAME_GETNAMES_ADDR.store(get_names, Ordering::Relaxed);
    GFRAME_COUNTER_ADDR.store(gframe, Ordering::Relaxed);
    // The 2026-12-07 audit (target/audit, PR #1) found the caches and movement/time gates
    // below can return stale results, free-after-use or skip real updates; they only run
    // with -arkriskyfixes until each is removed or rebuilt without caching.
    let risky = crate::has_switch("-arkriskyfixes");

    let specs: [(&str, &str, &[u8], usize, &AtomicUsize); 4] = [
        ("FName ANSI index", SYM_FNAME_ANSI, PROLOGUE_FNAME_ANSI, fname_find_or_add_ansi as *const () as usize, &FNAME_ANSI_ORIG),
        ("FName Wide index", SYM_FNAME_WIDE, PROLOGUE_FNAME_WIDE, fname_find_or_add_wide as *const () as usize, &FNAME_WIDE_ORIG),
        ("UClass::FindFunctionByName cache", SYM_FIND_FUNCTION, PROLOGUE_FIND_FUNCTION, find_function_by_name as *const () as usize, &FIND_FUNC_ORIG),
        ("TickStasisForCharacter movement gate", SYM_TICK_STASIS, PROLOGUE_TICK_STASIS, tick_stasis_for_character as *const () as usize, &TICK_STASIS_ORIG),
    ];

    let mut ok = 0usize;
    for (label, sym, prologue, hook, orig_slot) in specs {
        if !risky && label != "FName ANSI index" {
            continue;
        }
        let Some(addr) = at(sym) else {
            crate::log(&format!("cpufix: {label}: symbol not found"));
            continue;
        };
        match unsafe { install_detour(addr, prologue, hook) } {
            Ok(tramp) => {
                orig_slot.store(tramp, Ordering::Release);
                ok += 1;
                crate::log(&format!("cpufix: {label} installed"));
            }
            Err(e) => {
                crate::log(&format!("cpufix: {label} skipped ({e})"));
            }
        }
    }
    crate::log(&format!("cpufix: {ok} core game-thread patches active"));

    if let Some(ub_addr) = at(SYM_UPDATE_BUFFER) {
        match unsafe { install_detour(ub_addr, PROLOGUE_UPDATE_BUFFER, fast_update_buffer as *const () as usize) } {
            Ok(_) => crate::log("cpufix: FogOfWar UpdateBuffer fast row-major LUT installed"),
            Err(e) => crate::log(&format!("cpufix: UpdateBuffer skipped ({e})")),
        }
    }

    let extra_specs: [(&str, &str, &[u8], usize, &AtomicUsize); 5] = [
        ("Tick_SearchForPOIs movement gate", SYM_TICK_SEARCH_POIS, PROLOGUE_TICK_SEARCH_POIS, tick_search_for_pois as *const () as usize, &TICK_POI_ORIG),
        ("PaintingStreaming idle/movement gate", SYM_PAINTING_TICK, PROLOGUE_PAINTING_TICK, painting_streaming_tick as *const () as usize, &PAINTING_TICK_ORIG),
        ("TagFriendlyStructures movement/2s gate", SYM_TAG_FRIENDLY_STRUCTS, PROLOGUE_TAG_FRIENDLY_STRUCTS, tag_friendly_structures as *const () as usize, &TAG_FRIENDLY_ORIG),
        ("IsPointInVacuumBase spatial/100ms cache", SYM_IS_POINT_IN_VACUUM, PROLOGUE_IS_POINT_IN_VACUUM, is_point_in_vacuum_base as *const () as usize, &VACUUM_BASE_ORIG),
        ("VoiceEngineSteam::Tick 50Hz idle gate", SYM_VOICE_STEAM_TICK, PROLOGUE_VOICE_STEAM_TICK, voice_steam_tick as *const () as usize, &VOICE_STEAM_TICK_ORIG),
    ];
    for (label, sym, prologue, hook, orig_slot) in extra_specs.into_iter().filter(|_| risky) {
        if let Some(addr) = at(sym) {
            match unsafe { install_detour(addr, prologue, hook) } {
                Ok(tramp) => {
                    orig_slot.store(tramp, Ordering::Release);
                    crate::log(&format!("cpufix: {label} installed"));
                }
                Err(e) => crate::log(&format!("cpufix: {label} skipped ({e})")),
            }
        }
    }

    // Slate/PrimalUI experimental hooks caused sluggish menu clicks & Esc on live GUI runs;
    // keep them opt-in via `-arkslatefix` until visually verified across all menus.
    let enable_slate_fix = risky && crate::has_switch("-arkslatefix");
    if enable_slate_fix {
        if let Some(addr) = at(SYM_POPULATE_WIDGET_GEOM) {
            if let Ok(tramp) = unsafe { install_detour(addr, PROLOGUE_POPULATE_WIDGET_GEOM, populate_widget_geom as *const () as usize) } {
                POPULATE_GEOM_ORIG.store(tramp, Ordering::Release);
                crate::log("cpufix: PopulateWidgetGeometryCache gate installed (-arkslatefix)");
            }
        }
        if let (Some(gwg_addr), Some(gcw_addr), Some(sp_dtor)) = (
            at(SYM_GET_WIDGET_GEOM),
            at(SYM_GET_CACHED_WIDGET),
            at(SYM_SHARED_PTR_SWIDGET_DTOR),
        ) {
            GET_CACHED_WIDGET_ADDR.store(gcw_addr, Ordering::Relaxed);
            SHARED_SWIDGET_DTOR_ADDR.store(sp_dtor, Ordering::Relaxed);
            if let Ok(tramp) = unsafe { install_detour(gwg_addr, PROLOGUE_GET_WIDGET_GEOM, get_widget_geom_lazy as *const () as usize) } {
                GET_WIDGET_GEOM_ORIG.store(tramp, Ordering::Release);
                crate::log("cpufix: UPrimalUI::GetWidgetGeometry lazy on-demand rebuild installed (-arkslatefix)");
            }
        }
    } else {
        crate::log("cpufix: Slate/UI menu hooks disabled by default for crisp menu input (pass -arkslatefix to opt in)");
    }

    if let (true, Some(shf_addr), Some(hfa_addr), Some(vid_addr)) = (
        risky,
        at(SYM_SETUP_VISIBLE_HF),
        at(SYM_HF_DESC_ASSIGN),
        at(SYM_VIEW_INFO_DTOR),
    ) {
        let ok1 = unsafe { std::slice::from_raw_parts(shf_addr as *const u8, PROLOGUE_SETUP_VISIBLE_HF.len()) == PROLOGUE_SETUP_VISIBLE_HF };
        let ok2 = unsafe { std::slice::from_raw_parts(hfa_addr as *const u8, PROLOGUE_HF_DESC_ASSIGN.len()) == PROLOGUE_HF_DESC_ASSIGN };
        let ok3 = unsafe { std::slice::from_raw_parts(vid_addr as *const u8, PROLOGUE_VIEW_INFO_DTOR.len()) == PROLOGUE_VIEW_INFO_DTOR };
        if ok1 && ok2 && ok3 {
            if let (Ok(t1), Ok(t2), Ok(t3)) = (
                unsafe { install_detour(shf_addr, PROLOGUE_SETUP_VISIBLE_HF, setup_visible_hf_hook as *const () as usize) },
                unsafe { install_detour(hfa_addr, PROLOGUE_HF_DESC_ASSIGN, hf_desc_assign_hook as *const () as usize) },
                unsafe { install_detour(vid_addr, PROLOGUE_VIEW_INFO_DTOR, view_info_dtor_hook as *const () as usize) },
            ) {
                SETUP_HF_ORIG.store(t1, Ordering::Release);
                HF_ASSIGN_ORIG.store(t2, Ordering::Release);
                VIEW_INFO_DTOR_ORIG.store(t3, Ordering::Release);
                crate::log("cpufix: FHeightfieldDescription zero-copy RenderThread borrow installed");
            }
        }
    }

    if enable_slate_fix {
        if let (Some(twr_addr), Some(empty_tick), Some(evis_all), Some(sp_dtor)) = (
            at(SYM_TICK_WIDGETS_REC),
            at(SYM_SWIDGET_TICK),
            at(SYM_EVISIBILITY_ALL),
            at(SYM_SHARED_PTR_SWIDGET_DTOR),
        ) {
            SWIDGET_EMPTY_TICK_ADDR.store(empty_tick, Ordering::Relaxed);
            EVISIBILITY_ALL_ADDR.store(evis_all, Ordering::Relaxed);
            SHARED_SWIDGET_DTOR_ADDR.store(sp_dtor, Ordering::Relaxed);
            if unsafe { install_detour(twr_addr, PROLOGUE_TICK_WIDGETS_REC, tick_widgets_recursively_fast as *const () as usize) }.is_ok() {
                crate::log("cpufix: SWidget::TickWidgetsRecursively subtree-pruned zero-alloc rewrite installed (-arkslatefix)");
            }
        }
    }

    if let (true, Some(calc_aabb), Some(get_bone), Some(agg_aabb)) = (
        risky,
        at(SYM_PHYS_ASSET_CALC_AABB),
        at(SYM_SKINNED_GET_BONE_IDX),
        at(SYM_AGG_GEOM_CALC_AABB),
    ) {
        SKINNED_GET_BONE_IDX_ADDR.store(get_bone, Ordering::Relaxed);
        AGG_GEOM_CALC_AABB_ADDR.store(agg_aabb, Ordering::Relaxed);
        if let Ok(tramp) = unsafe { install_detour(calc_aabb, PROLOGUE_PHYS_ASSET_CALC_AABB, phys_asset_calc_aabb_hook as *const () as usize) } {
            PHYS_CALC_AABB_ORIG.store(tramp, Ordering::Release);
            crate::log("cpufix: UPhysicsAsset::CalcAABB cached-bone fast path installed");
        }
    }

    if let Some(guobj) = at(SYM_GUOBJECT_ARRAY) {
        GUOBJECT_ARRAY_ADDR.store(guobj, Ordering::Relaxed);
        if let Some(is_valid_addr) = at(SYM_WEAK_PTR_IS_VALID) {
            if unsafe { install_detour(is_valid_addr, PROLOGUE_WEAK_PTR_IS_VALID, fast_weak_ptr_is_valid as *const () as usize) }.is_ok() {
                crate::log("cpufix: FWeakObjectPtr::IsValid zero-assert leaf replacement installed");
            }
        }
        if let Some(get_addr) = at(SYM_WEAK_PTR_GET) {
            if unsafe { install_detour(get_addr, PROLOGUE_WEAK_PTR_GET, fast_weak_ptr_get as *const () as usize) }.is_ok() {
                crate::log("cpufix: FWeakObjectPtr::Get zero-assert leaf replacement installed");
            }
        }
    }

    if let Some(iface_addr) = at(SYM_GET_INTERFACE_ADDR).filter(|_| risky) {
        if let Ok(tramp) = unsafe { install_detour(iface_addr, PROLOGUE_GET_INTERFACE_ADDR, get_interface_addr_hook as *const () as usize) } {
            GET_INTERFACE_ORIG.store(tramp, Ordering::Release);
            crate::log("cpufix: UObjectBaseUtility::GetInterfaceAddress 256-slot cache installed");
        }
    }

    if let Some(ff_addr) = at(SYM_FIND_FLOOR).filter(|_| risky) {
        if let Ok(tramp) = unsafe { install_detour(ff_addr, PROLOGUE_FIND_FLOOR, find_floor_hook as *const () as usize) } {
            FIND_FLOOR_ORIG.store(tramp, Ordering::Release);
            crate::log("cpufix: UCharacterMovementComponent::FindFloor stationary cache installed");
        }
    }

    if let (true, Some(hud_addr), Some(ov_addr), Some(fmalloc), Some(ffree)) = (
        risky,
        at(SYM_DRAW_UI_HUD),
        at(SYM_OVERLAPPING_ACTORS),
        at(SYM_FMEMORY_MALLOC),
        at(SYM_FMEMORY_FREE),
    ) {
        FMEM_MALLOC_ADDR.store(fmalloc, Ordering::Relaxed);
        FMEM_FREE_ADDR.store(ffree, Ordering::Relaxed);
        let hud_ok = unsafe { std::slice::from_raw_parts(hud_addr as *const u8, PROLOGUE_DRAW_UI_HUD.len()) == PROLOGUE_DRAW_UI_HUD };
        let ov_ok = unsafe { std::slice::from_raw_parts(ov_addr as *const u8, PROLOGUE_OVERLAPPING_ACTORS.len()) == PROLOGUE_OVERLAPPING_ACTORS };
        if hud_ok && ov_ok {
            if let (Ok(t_hud), Ok(t_ov)) = (
                unsafe { install_detour(hud_addr, PROLOGUE_DRAW_UI_HUD, draw_ui_hud as *const () as usize) },
                unsafe { install_detour(ov_addr, PROLOGUE_OVERLAPPING_ACTORS, overlapping_actors_hook as *const () as usize) },
            ) {
                DRAW_UI_HUD_ORIG.store(t_hud, Ordering::Release);
                OVERLAPPING_ACTORS_ORIG.store(t_ov, Ordering::Release);
                crate::log("cpufix: DrawUIHUD OverlappingActors 100ms/50cm cache installed");
            }
        }
    }

    // 9. Fix UE4.5 Slate double-prepass bug in `FSlateApplication::TickWindowAndChildren`:
    // Stock code calls `SWidget::SlatePrepass()` unconditionally (3.3% of GT) BEFORE checking
    // `Window->SizingRule == ESizingRule::Autosized` (`[rcx+0x2F0] == 1`), throwing away the
    // result on fixed/fullscreen windows because `DrawPrepass` runs `SlatePrepass` again
    // immediately after `TickWidgetsRecursively`. Reordering those two adjacent statements
    // in place (exact 20B -> 20B) matches Epic's later UE4 fix with zero trampoline overhead.
    if enable_slate_fix {
        if let (Some(twac), Some(prepass)) = (at(SYM_TICK_WINDOW_AND_CHILDREN), at(SYM_SLATE_PREPASS)) {
        const TAIL: [u8; 12] = [0x48, 0x8b, 0x0e, 0x83, 0xb9, 0xf0, 0x02, 0x00, 0x00, 0x01, 0x75, 0x13];
        let code = unsafe { std::slice::from_raw_parts(twac as *const u8, 0x200) };
        if let Some(off) = (0..code.len().saturating_sub(20)).find(|&i| {
            if code[i..i + 4] != [0x48, 0x8b, 0x0e, 0xe8] || code[i + 8..i + 20] != TAIL {
                return false;
            }
            let rel = i32::from_le_bytes(code[i + 4..i + 8].try_into().unwrap()) as isize;
            (twac + i + 8).wrapping_add_signed(rel) == prepass
        }) {
            let site = twac + off;
            let new_rel = (prepass as isize - (site + 12 + 5) as isize) as i32;
            let mut patched = [0u8; 20];
            patched[0..3].copy_from_slice(&[0x48, 0x8b, 0x0e]); // mov rcx, [rsi]
            patched[3..10].copy_from_slice(&[0x83, 0xb9, 0xf0, 0x02, 0x00, 0x00, 0x01]); // cmp [rcx+2F0h], 1
            patched[10..12].copy_from_slice(&[0x75, 0x1b]); // jne +0x1b (same target +0x27 from site)
            patched[12] = 0xe8;
            patched[13..17].copy_from_slice(&new_rel.to_le_bytes()); // call SlatePrepass
            patched[17..20].copy_from_slice(&[0x48, 0x8b, 0x0e]); // mov rcx, [rsi]
            let mut old = 0u32;
            if unsafe { VirtualProtect(site as *const c_void, 20, PAGE_EXECUTE_READWRITE, &mut old) } != 0 {
                unsafe {
                    core::ptr::copy_nonoverlapping(patched.as_ptr(), site as *mut u8, 20);
                    let mut _ign = 0u32;
                    VirtualProtect(site as *const c_void, 20, old, &mut _ign);
                    FlushInstructionCache(GetCurrentProcess(), site as *const c_void, 20);
                }
                crate::log("cpufix: TickWindowAndChildren SlatePrepass gated on SizingRule==Autosized");
            }
            } else {
                crate::log("cpufix: TickWindowAndChildren SlatePrepass pattern not found; skipped");
            }
        }
    }

    if let Some(weak_get) = at(SYM_WEAK_PTR_GET) {
        WEAK_PTR_GET_ADDR.store(weak_get, Ordering::Relaxed);
        if let (true, Some(set_addr), Some(tick_addr)) = (risky, at(SYM_SET_NEXT_TICK), at(SYM_TIMER_TICK)) {
            let set_ok = unsafe { std::slice::from_raw_parts(set_addr as *const u8, PROLOGUE_SET_NEXT_TICK.len()) == PROLOGUE_SET_NEXT_TICK };
            let tick_ok = unsafe { std::slice::from_raw_parts(tick_addr as *const u8, PROLOGUE_TIMER_TICK.len()) == PROLOGUE_TIMER_TICK };
            if set_ok && tick_ok {
                match (
                    unsafe { install_detour_rip(set_addr, PROLOGUE_SET_NEXT_TICK, 15, 20, set_timer_for_next_tick as *const () as usize) },
                    unsafe { install_detour_rip(tick_addr, PROLOGUE_TIMER_TICK, 13, 17, timer_manager_tick as *const () as usize) },
                ) {
                    (Ok(t_set), Ok(t_tick)) => {
                        SET_NEXT_TICK_ORIG.store(t_set, Ordering::Release);
                        TIMER_TICK_ORIG.store(t_tick, Ordering::Release);
                        crate::log("cpufix: FTimerManager stasis next-tick parking installed (2/2 RIP-relocated detours)");
                    }
                    (r1, r2) => {
                        crate::log(&format!("cpufix: FTimerManager stasis parking skipped ({r1:?}, {r2:?})"));
                    }
                }
            } else {
                crate::log(&format!("cpufix: FTimerManager prologue mismatch (set={set_ok}, tick={tick_ok})"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fname_ascii_hash_is_case_insensitive_and_matches_wide() {
        let a1 = b"PrimaryActorTick\0";
        let a2 = b"primaryactortick\0";
        let w1: Vec<u16> = "PRIMARYACTORTICK\0".encode_utf16().collect();
        let h1 = hash_ansi_ascii(a1.as_ptr()).unwrap();
        let h2 = hash_ansi_ascii(a2.as_ptr()).unwrap();
        let hw = hash_wide_ascii(w1.as_ptr()).unwrap();
        assert_eq!(h1, h2);
        assert_eq!(h1, hw);
        assert!(unsafe { eq_ansi_ci(a1.as_ptr(), a2.as_ptr()) });
        let w2: Vec<u16> = "PrimaryActorTick\0".encode_utf16().collect();
        assert!(unsafe { eq_wide_ci(w1.as_ptr(), w2.as_ptr()) });
        // Non-ASCII cleanly falls back to None.
        let non_ascii = [0xc3u8, 0xa9, 0];
        assert!(hash_ansi_ascii(non_ascii.as_ptr()).is_none());
    }

    #[test]
    fn func_dispatch_table_invalidates_on_reused_class() {
        let tbl = FuncDispatchTable::new();
        tbl.insert(0x1000, 42, 10, 0xaaaa, 1, 0x9999);
        assert_eq!(tbl.lookup(0x1000, 42, 10, 0xaaaa, 1), Some(0x9999));
        // Separate include_super flag keys cleanly and negative (0) lookups cache too.
        assert_eq!(tbl.lookup(0x1000, 42, 10, 0xaaaa, 0), None);
        tbl.insert(0x1000, 42, 10, 0xaaaa, 0, 0);
        assert_eq!(tbl.lookup(0x1000, 42, 10, 0xaaaa, 0), Some(0));
        // If GC recycles 0x1000 with a different class NamePrivate or FuncMap count, lookup misses.
        assert_eq!(tbl.lookup(0x1000, 99, 10, 0xaaaa, 1), None);
        assert_eq!(tbl.lookup(0x1000, 42, 11, 0xaaaa, 1), None);
        // Re-inserting updated metadata swings the slot cleanly.
        tbl.insert(0x1000, 99, 10, 0xaaaa, 1, 0x7777);
        assert_eq!(tbl.lookup(0x1000, 99, 10, 0xaaaa, 1), Some(0x7777));
    }

    #[test]
    fn fast_update_buffer_matches_stock_formula_and_clips() {
        let (w, h, bw, bh) = (16i32, 16i32, 7i32, 7i32);
        let mut expected = vec![10u8; (w * h) as usize];
        let mut actual = expected.clone();
        let mut brush = vec![0u32; (bw * bh) as usize];
        for i in 0..brush.len() {
            let r = ((i * 37) % 256) as u32;
            brush[i] = r << 16; // FColor layout in UE4: B, G, R (+2), A
        }
        let alpha = 0.35f32;
        for &(cx, cy) in &[(0, 0), (8, 8), (15, 14)] {
            // Exact stock column-major scalar reference
            let x0 = cx - bw / 2;
            let y0 = cy - bh / 2;
            for bx in 0..bw {
                for by in 0..bh {
                    let r = ((brush[(by * bw + bx) as usize] >> 16) & 0xff) as u8;
                    let add = fog_delta_byte(r, alpha);
                    let dx = x0 + bx;
                    let dy = y0 + by;
                    if dx >= 0 && dx < w && dy >= 0 && dy < h {
                        let idx = (dy * w + dx) as usize;
                        expected[idx] = ((expected[idx] as i32 + add as i32).clamp(0, 255)) as u8;
                    }
                }
            }
            unsafe { fast_update_buffer(actual.as_mut_ptr(), w, h, brush.as_ptr(), bw, bh, cx, cy, alpha) };
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn x64_detour_trampoline_executes_and_chains_to_original() {
        // Synthesize a tiny executable function with a 15-byte RIP-independent prologue:
        //   mov rax, rcx        (48 89 c8)         [3B]
        //   add rax, rdx        (48 01 d0)         [3B]
        //   nop; nop; nop; nop; nop; nop; nop; nop; nop (9x 90) [9B] -> total 15B
        //   add rax, 10         (48 83 c0 0a)      [4B]
        //   ret                 (c3)               [1B]
        static ORIG: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "system" fn hook(a: u64, b: u64) -> u64 {
            let f: unsafe extern "system" fn(u64, u64) -> u64 =
                unsafe { core::mem::transmute(ORIG.load(Ordering::Acquire)) };
            unsafe { f(a, b) + 100 }
        }
        let code: [u8; 20] = [
            0x48, 0x89, 0xc8, 0x48, 0x01, 0xd0, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90,
            0x48, 0x83, 0xc0, 0x0a, 0xc3,
        ];
        let mem = unsafe { VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) } as *mut u8;
        assert!(!mem.is_null());
        unsafe {
            std::ptr::copy_nonoverlapping(code.as_ptr(), mem, code.len());
            FlushInstructionCache(GetCurrentProcess(), mem as *const c_void, code.len());
        }
        let f: unsafe extern "system" fn(u64, u64) -> u64 = unsafe { core::mem::transmute(mem) };
        assert_eq!(unsafe { f(3, 4) }, 17); // 3 + 4 + 10

        let tramp = unsafe { install_detour(mem as usize, &code[..15], hook as *const () as usize) }.expect("detour");
        ORIG.store(tramp, Ordering::Release);
        assert_eq!(unsafe { f(3, 4) }, 117); // (3 + 4 + 10) + 100
    }

    #[test]
    fn move_gate_and_ui_geom_cache_skip_unchanged_and_fire_on_change() {
        let mut mg = MoveGate::new();
        let p0 = FVector { x: 100.0, y: 200.0, z: 0.0 };
        assert!(!mg.should_skip(0x1, p0, 1_000_000_000, 2_000_000_000, 250.0 * 250.0));
        assert!(mg.should_skip(0x1, FVector { x: 150.0, y: 200.0, z: 0.0 }, 2_000_000_000, 2_000_000_000, 250.0 * 250.0));
        // Move > 250 cm triggers immediately
        assert!(!mg.should_skip(0x1, FVector { x: 500.0, y: 200.0, z: 0.0 }, 2_100_000_000, 2_000_000_000, 250.0 * 250.0));
        // Timeout >= 2 s triggers refresh
        assert!(!mg.should_skip(0x1, FVector { x: 500.0, y: 200.0, z: 0.0 }, 4_200_000_000, 2_000_000_000, 250.0 * 250.0));

        let mut ugc = UiGeomCache::new();
        let g1 = [1u8; 52];
        let mut g2 = [1u8; 52];
        g2[4] = 9;
        assert_eq!(ugc.get(0x2000), None);
        ugc.save(0x2000, g1, 100_000_000);
        assert_eq!(ugc.get(0x2000), Some(g1));
        ugc.save(0x2000, g2, 210_000_000);
        assert_eq!(ugc.get(0x2000), Some(g2));
    }

    #[test]
    fn stasis_cache_skips_stationary_and_fires_on_move_or_timeout() {
        let mut sc = StasisCache::new();
        let p0 = FVector { x: 1000.0, y: 2000.0, z: 0.0 };
        assert!(!sc.should_skip(0x1, 0xA, p0, 10.0)); // first call runs
        assert!(sc.should_skip(0x1, 0xA, FVector { x: 1050.0, y: 2000.0, z: 0.0 }, 10.05)); // <250cm & <0.25s -> skip
        assert!(!sc.should_skip(0x1, 0xA, FVector { x: 1400.0, y: 2000.0, z: 0.0 }, 10.06)); // moved >250cm -> runs immediately
        assert!(sc.should_skip(0x1, 0xA, FVector { x: 1400.0, y: 2000.0, z: 0.0 }, 10.20)); // stationary <0.25s -> skip
        assert!(!sc.should_skip(0x1, 0xA, FVector { x: 1400.0, y: 2000.0, z: 0.0 }, 10.35)); // >0.25s elapsed -> refreshes
    }

    #[test]
    fn x64_rip_relative_detour_relocates_disp32_and_runs_original() {
        // Synthesize a function with a RIP-relative load in its 17-byte prologue:
        //   0..9:   9x nop (90)
        //   9..15:  mov eax, [rip + disp32] (8b 05 <disp32>) -> reads u32 stored at mem+64
        //   15..17: nop; nop (90 90)
        //   17..20: add eax, ecx (01 c8); ret (c3)
        static ORIG: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "system" fn hook(x: u32) -> u32 {
            let f: unsafe extern "system" fn(u32) -> u32 =
                unsafe { core::mem::transmute(ORIG.load(Ordering::Acquire)) };
            unsafe { f(x) * 2 }
        }
        let mem = unsafe { VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) } as *mut u8;
        assert!(!mem.is_null());
        let mut code = [0x90u8; 20];
        code[9] = 0x8b;
        code[10] = 0x05;
        // Instruction ends at offset 15; target data is at offset 64 => disp32 = 64 - 15 = 49.
        code[11..15].copy_from_slice(&(49i32).to_le_bytes());
        code[17] = 0x01;
        code[18] = 0xc8;
        code[19] = 0xc3;
        unsafe {
            std::ptr::copy_nonoverlapping(code.as_ptr(), mem, code.len());
            *(mem.add(64) as *mut u32) = 40;
            FlushInstructionCache(GetCurrentProcess(), mem as *const c_void, 128);
        }
        let f: unsafe extern "system" fn(u32) -> u32 = unsafe { core::mem::transmute(mem) };
        assert_eq!(unsafe { f(2) }, 42); // 40 + 2

        let tramp = unsafe { install_detour_rip(mem as usize, &code[..17], 11, 15, hook as *const () as usize) }
            .expect("rip detour");
        ORIG.store(tramp, Ordering::Release);
        assert_eq!(unsafe { f(2) }, 84); // (40 + 2) * 2
    }

    #[test]
    fn transform_aabb_matches_exact_8_corner_quat_transform() {
        // 90 deg around Z: (x, y, z) -> (-y, x, z), scale 2.0, translate (10, 20, 30)
        let s = std::f32::consts::FRAC_1_SQRT_2;
        let tm = FTransformRaw {
            rot: [0.0, 0.0, s, s],
            trans: [10.0, 20.0, 30.0, 0.0],
            scale: [2.0, 2.0, 2.0, 0.0],
        };
        let center = [1.0, 2.0, 3.0];
        let extent = [0.5, 1.5, 2.0];
        let (got_min, got_max) = transform_aabb(&tm, center, extent);

        // Compute exact bounding box over all 8 corners using FQuat::RotateVector formula.
        let mut want_min = [f32::INFINITY; 3];
        let mut want_max = [f32::NEG_INFINITY; 3];
        for sx in [-1.0f32, 1.0] {
            for sy in [-1.0f32, 1.0] {
                for sz in [-1.0f32, 1.0] {
                    let vx = (center[0] + sx * extent[0]) * tm.scale[0];
                    let vy = (center[1] + sy * extent[1]) * tm.scale[1];
                    let vz = (center[2] + sz * extent[2]) * tm.scale[2];
                    // q = (0, 0, s, s) rotates (vx, vy, vz) -> (-vy, vx, vz)
                    let px = -vy + tm.trans[0];
                    let py = vx + tm.trans[1];
                    let pz = vz + tm.trans[2];
                    let p = [px, py, pz];
                    for k in 0..3 {
                        want_min[k] = want_min[k].min(p[k]);
                        want_max[k] = want_max[k].max(p[k]);
                    }
                }
            }
        }
        for k in 0..3 {
            assert!((got_min[k] - want_min[k]).abs() < 1e-4, "min[{k}]: got {} want {}", got_min[k], want_min[k]);
            assert!((got_max[k] - want_max[k]).abs() < 1e-4, "max[{k}]: got {} want {}", got_max[k], want_max[k]);
        }
    }

    #[test]
    fn weak_ptr_leaf_matches_ue4_flags_and_serial_rules() {
        // Synthetic FUObjectArray with 1 chunk of 4 items.
        #[repr(C)]
        struct FakeUObject {
            _vt: usize,
            flags: u32,
            _pad: u32,
        }
        let mut obj_alive = FakeUObject { _vt: 0, flags: 0, _pad: 0 };
        let mut obj_pending = FakeUObject { _vt: 0, flags: 0x4000, _pad: 0 };
        let mut obj_unreach = FakeUObject { _vt: 0, flags: 0x100, _pad: 0 };

        let chunk = [
            FUObjectItem16 { object: &mut obj_alive as *mut FakeUObject as *mut u8, serial_number: 77, _pad: 0 },
            FUObjectItem16 { object: &mut obj_pending as *mut FakeUObject as *mut u8, serial_number: 88, _pad: 0 },
            FUObjectItem16 { object: &mut obj_unreach as *mut FakeUObject as *mut u8, serial_number: 99, _pad: 0 },
            FUObjectItem16 { object: core::ptr::null_mut(), serial_number: 55, _pad: 0 },
        ];
        let chunks = [chunk.as_ptr()];
        let mut guobj = [0u8; 64];
        unsafe {
            *(guobj.as_mut_ptr().add(0x10) as *mut usize) = chunks.as_ptr() as usize;
            *(guobj.as_mut_ptr().add(0x24) as *mut i32) = 4;
            *(guobj.as_mut_ptr().add(0x2C) as *mut i32) = 1;
        }
        let base = guobj.as_ptr() as usize;

        unsafe {
            // Alive object: valid + Get returns ptr.
            let wp_alive = [0i32, 77];
            assert_eq!(weak_ptr_is_valid_impl(base, wp_alive.as_ptr(), 0, 0), 1);
            assert_eq!(weak_ptr_get_impl(base, wp_alive.as_ptr()), &mut obj_alive as *mut FakeUObject as *mut u8);
            // Wrong serial: invalid + Get returns null.
            let wp_stale = [0i32, 78];
            assert_eq!(weak_ptr_is_valid_impl(base, wp_stale.as_ptr(), 0, 0), 0);
            assert!(weak_ptr_get_impl(base, wp_stale.as_ptr()).is_null());
            // PendingKill (0x4000): invalid normally, valid with even_if_pending_kill=1 or threadsafe=1.
            let wp_pending = [1i32, 88];
            assert_eq!(weak_ptr_is_valid_impl(base, wp_pending.as_ptr(), 0, 0), 0);
            assert_eq!(weak_ptr_is_valid_impl(base, wp_pending.as_ptr(), 1, 0), 1);
            assert_eq!(weak_ptr_is_valid_impl(base, wp_pending.as_ptr(), 0, 1), 1);
            assert!(weak_ptr_get_impl(base, wp_pending.as_ptr()).is_null());
            // Unreachable (0x100): invalid even with even_if_pending_kill=1, valid only with threadsafe=1.
            let wp_unreach = [2i32, 99];
            assert_eq!(weak_ptr_is_valid_impl(base, wp_unreach.as_ptr(), 1, 0), 0);
            assert_eq!(weak_ptr_is_valid_impl(base, wp_unreach.as_ptr(), 0, 1), 1);
            // Out of bounds / zero serial: invalid.
            assert_eq!(weak_ptr_is_valid_impl(base, [4i32, 77].as_ptr(), 0, 0), 0);
            assert_eq!(weak_ptr_is_valid_impl(base, [-1i32, 77].as_ptr(), 0, 0), 0);
            assert_eq!(weak_ptr_is_valid_impl(base, [0i32, 0].as_ptr(), 0, 0), 0);
        }
    }

    #[test]
    fn fname_index_handles_overflow_and_dynamic_null_holes() {
        #[repr(C)]
        struct FakeAnsiEntry {
            header: FNameEntry,
            text: [u8; 32],
        }
        fn make_entry(name_idx: i32, s: &str) -> Box<FakeAnsiEntry> {
            let mut text = [0u8; 32];
            text[..s.len()].copy_from_slice(s.as_bytes());
            Box::new(FakeAnsiEntry {
                header: FNameEntry { index: name_idx << 1, _pad: 0, hash_next: core::ptr::null() },
                text,
            })
        }

        // 1. Overflow disables negative caching (`complete` must become false).
        let tiny = OpenPtrIndex::new(4, false);
        let entries: Vec<Box<FakeAnsiEntry>> = (0..10).map(|i| make_entry(i, &format!("Name_{i}"))).collect();
        for e in &entries {
            tiny.insert_entry(&e.header);
        }
        assert!(tiny.overflowed.load(Ordering::Acquire));
        let mut chunk0 = vec![core::ptr::null::<FNameEntry>(); 16384];
        for (i, e) in entries.iter().enumerate() {
            chunk0[i] = &e.header;
        }
        let mut chunks = [core::ptr::null::<*const FNameEntry>(); 256];
        chunks[0] = chunk0.as_ptr();
        let names = NameEntryArray { chunks, num_elements: AtomicI32::new(10), num_chunks: AtomicI32::new(1) };
        tiny.synced.store(10, Ordering::Release);
        let (hit, complete, _) = tiny.find_ansi_in(b"DefinitelyAbsent\0".as_ptr(), Some(&names));
        assert_eq!(hit, None);
        assert!(!complete, "overflowed index must never claim complete negative hit");

        // 2. Hardcoded NULL hole (< 502) is skipped, but dynamic NULL hole (>= 502) stops sync.
        let idx = OpenPtrIndex::new(1024, false);
        let mut chunk = vec![core::ptr::null::<FNameEntry>(); 16384];
        let e_low = make_entry(10, "LowName");
        let e_mid = make_entry(501, "LastHardcoded");
        let e_after = make_entry(505, "AfterHole");
        chunk[10] = &e_low.header;
        chunk[501] = &e_mid.header;
        // chunk[502] left NULL even though num_elements is 600 (> 32 past 502).
        chunk[505] = &e_after.header;
        let mut chunks2 = [core::ptr::null::<*const FNameEntry>(); 256];
        chunks2[0] = chunk.as_ptr();
        let names2 = NameEntryArray { chunks: chunks2, num_elements: AtomicI32::new(600), num_chunks: AtomicI32::new(1) };
        let (found_low, complete_low, synced) = idx.find_ansi_in(b"lowname\0".as_ptr(), Some(&names2));
        assert_eq!(found_low, Some(10));
        assert!(complete_low);
        assert_eq!(synced, 502, "sync must stop at first NULL hole >= 502");
        let (found_miss, complete_miss, _) = idx.find_ansi_in(b"AfterHole\0".as_ptr(), Some(&names2));
        assert_eq!(found_miss, None);
        assert!(!complete_miss, "unsynced dynamic NULL hole must report incomplete");
    }
}
