//! Eliminates synchronous 120–160 ms gameplay Garbage Collection hitches by routing
//! gameplay `FORCEGCHEAVY` / `FullPurgeTriggered` calls through UE4's built-in incremental
//! 2 ms-budget purge (`IncrementalPurgeGarbage(true, 0.002f)`) and removing unscheduled
//! `FORCEGC` stalls on UI hub closes (`UUI_Hub::RemoveFromViewport`) and dino hibernation
//! (`AHibernationManager::Hibernate`). Map transitions (`LoadMap`/`Browse`/`CommitMapChange`)
//! are untouched and continue to run full synchronous GC between levels.

const SYM_UENGINE_EXEC: &str =
    "?Exec@UEngine@@UEAA_NPEAVUWorld@@PEB_WAEAVFOutputDevice@@@Z";
const SYM_UWORLD_TICK: &str =
    "?Tick@UWorld@@QEAAXW4ELevelTick@@M@Z";
const SYM_UUI_HUB_REMOVE: &str =
    "?RemoveFromViewport@UUI_Hub@@UEAAXXZ";
const SYM_HIBERNATE: &str =
    "?Hibernate@AHibernationManager@@QEAA_NPEAVAActor@@@Z";

/// Verified gameplay `CollectGarbage` & `FORCEGC` patch sites in `ShooterGame.exe` (build 21291776):
///
/// 1. `UEngine::Exec +0x355` (`02d6e6a5`, `FORCEGCHEAVY`):
///    `b2 01 b9 04 00 00 00` (`mov dl, 1; mov ecx, 4`) -> `b2 00` (`bPerformFullPurge = false`).
/// 2. `UWorld::Tick +0x1086` (`02b92896`, `FullPurgeTriggered`):
///    `b2 01 b9 04 00 00 00` (`mov dl, 1; mov ecx, 4`) -> `b2 00` (`bPerformFullPurge = false`).
/// 3. `AHibernationManager::Hibernate +0x1d6c` (`0024f5fc`):
///    `b2 01 8b 8c 24 00 01 00 00` (`mov dl, 1; mov ecx, [rsp+100h]`) -> `b2 00`.
/// 4. `AHibernationManager::Hibernate +0x1d7f` (`0024f60f`):
///    `48 8b 84 24 90 08 00 00` -> `e9 49 04 00 00 90 90 90` (`jmp +0x449` to `0024fa5d`),
///    skipping per-hibernation `FORCEGCHEAVY`/`FORCEGC` queuing (letting `UWorld::Tick`'s
///    periodic incremental GC handle collection without 18x/15s stalls).
/// 5. `UUI_Hub::RemoveFromViewport +0xa02` (`014da532`):
///    `0f 8e 12 02 00 00` (`jle +0x212` to epilogue `014da74a`) -> `90 e9 12 02 00 00`
///    (`nop; jmp +0x212`), stopping every Inventory/Crafting/Engrams close from queuing `FORCEGC`.
struct BytePatch {
    label: &'static str,
    symbol: &'static str,
    offset: usize,
    expected: &'static [u8],
    replacement: &'static [u8],
}

const PATCHES: &[BytePatch] = &[
    BytePatch {
        label: "UEngine::Exec FORCEGCHEAVY -> incremental purge",
        symbol: SYM_UENGINE_EXEC,
        offset: 0x0355,
        expected: &[0xb2, 0x01, 0xb9, 0x04, 0x00, 0x00, 0x00],
        replacement: &[0xb2, 0x00, 0xb9, 0x04, 0x00, 0x00, 0x00],
    },
    BytePatch {
        label: "UWorld::Tick FullPurgeTriggered -> incremental purge",
        symbol: SYM_UWORLD_TICK,
        offset: 0x1086,
        expected: &[0xb2, 0x01, 0xb9, 0x04, 0x00, 0x00, 0x00],
        replacement: &[0xb2, 0x00, 0xb9, 0x04, 0x00, 0x00, 0x00],
    },
    BytePatch {
        label: "AHibernationManager::Hibernate direct GC -> incremental purge",
        symbol: SYM_HIBERNATE,
        offset: 0x1d6c,
        expected: &[0xb2, 0x01, 0x8b, 0x8c, 0x24, 0x00, 0x01, 0x00, 0x00],
        replacement: &[0xb2, 0x00, 0x8b, 0x8c, 0x24, 0x00, 0x01, 0x00, 0x00],
    },
    BytePatch {
        label: "AHibernationManager::Hibernate skip per-dino FORCEGC spam",
        symbol: SYM_HIBERNATE,
        offset: 0x1d7f,
        expected: &[0x48, 0x8b, 0x84, 0x24, 0x90, 0x08, 0x00, 0x00],
        replacement: &[0xe9, 0x49, 0x04, 0x00, 0x00, 0x90, 0x90, 0x90],
    },
    BytePatch {
        label: "UUI_Hub::RemoveFromViewport skip menu-close FORCEGC",
        symbol: SYM_UUI_HUB_REMOVE,
        offset: 0x0a02,
        expected: &[0x0f, 0x8e, 0x12, 0x02, 0x00, 0x00],
        replacement: &[0x90, 0xe9, 0x12, 0x02, 0x00, 0x00],
    },
];

#[inline]
pub(super) fn should_install_with(no_gc_switch: bool, opt_enabled: bool) -> bool {
    !no_gc_switch && opt_enabled
}

pub(super) fn install(at: &dyn Fn(&str) -> Option<usize>) {
    if !should_install_with(
        crate::has_switch("-noarkgcfix"),
        crate::opt_registry::is_enabled(crate::opt_registry::ids::CPUFIX_GC_INCREMENTAL_PURGE),
    ) {
        crate::log("cpufix/gc: skipped (disabled by -noarkgcfix or opt_registry cpufix.gc_incremental_purge)");
        return;
    }
    let mut applied = 0usize;
    for p in PATCHES {
        let Some(base) = at(p.symbol) else {
            continue;
        };
        let addr = base + p.offset;
        if unsafe { crate::host::patch_bytes_once(addr, p.expected, p.replacement) }.is_ok() {
            applied += 1;
        } else {
            crate::log(&format!("cpufix/gc: skipped '{}' (bytes did not match)", p.label));
        }
    }
    if applied > 0 {
        crate::log(&format!(
            "cpufix/gc: incremental gameplay GC active ({applied}/{} sites patched)",
            PATCHES.len()
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_table_has_matching_byte_lengths_and_valid_jmp_targets() {
        for p in PATCHES {
            assert_eq!(p.expected.len(), p.replacement.len(), "length mismatch in {}", p.label);
            assert_ne!(p.expected, p.replacement, "no-op patch in {}", p.label);
        }
        // Hibernate jump at +0x1d7f: 0x0024f60f + 5 + 0x0449 == 0x0024fa5d.
        let hib = &PATCHES[3];
        let rel = i32::from_le_bytes(hib.replacement[1..5].try_into().unwrap());
        assert_eq!(0x0024_f60fi64 + 5 + rel as i64, 0x0024_fa5d);

        // UUI_Hub::RemoveFromViewport jump at +0xa02: 0x014da532 + 1 + 5 + 0x0212 == 0x014da74a.
        let hub = &PATCHES[4];
        let hub_rel = i32::from_le_bytes(hub.replacement[2..6].try_into().unwrap());
        assert_eq!(0x014d_a532i64 + 1 + 5 + hub_rel as i64, 0x014d_a74a);
    }
}
