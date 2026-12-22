//! A whole dino as bytes, through the engine's own cryopod path. `GetDinoData` runs the actor
//! through the world-save serializer (stats, colours, imprint, inventory, saddle) and
//! `SpawnFromDinoDataEx` rebuilds it. Game thread only.

use crate::reflect;
use crate::reflect_call::call_raw;
use crate::ue::{free_ue_fstring, is_canonical_ptr, read_fstring, write_ue_bytes, write_ue_fstring};
use crate::world::class_cdo;

/// `FARKDinoData`: `DinoClass` +0, `DinoData` +8, `DinoNameInMap` +0x18, `DinoName` +0x28,
/// `bNetInfoFromClient` +0x38 (stays false).
const STRUCT_SIZE: usize = 0x40;
const BYTES: usize = 0x08;
const NAME_IN_MAP: usize = 0x18;
const NAME: usize = 0x28;
/// A dino with a full inventory is well under this; anything larger is a misread.
const MAX_BYTES: usize = 32 << 20;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DinoData {
    pub bytes: Vec<u8>,
    pub name_in_map: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpawnError {
    /// The engine found this dino's ID already alive in the world and removed the new one.
    Duplicate,
    Failed(String),
}

/// Owner of the engine allocations inside one `FARKDinoData` block.
unsafe fn free(at: usize) {
    unsafe {
        // `free_ue_fstring` frees any engine array header: data pointer, count, capacity.
        free_ue_fstring(at + BYTES);
        free_ue_fstring(at + NAME_IN_MAP);
        free_ue_fstring(at + NAME);
    }
}

/// # Safety
/// `dino` is a live `APrimalDinoCharacter` on the game thread.
pub unsafe fn capture(dino: usize) -> Result<DinoData, String> {
    let data = call_raw(dino, "GetDinoData", &[STRUCT_SIZE], |_, _| Ok(()), |at, base| unsafe {
        let s = base as usize + at[0];
        let ptr = *((s + BYTES) as *const usize);
        let len = *((s + BYTES + 8) as *const i32);
        let out = (is_canonical_ptr(ptr) && len > 0 && len as usize <= MAX_BYTES).then(|| DinoData {
            bytes: std::slice::from_raw_parts(ptr as *const u8, len as usize).to_vec(),
            name_in_map: read_fstring(s + NAME_IN_MAP),
            name: read_fstring(s + NAME),
        });
        free(s);
        out
    })?;
    data.ok_or_else(|| "GetDinoData returned no data".into())
}

/// Spawns the dino at `pos` for `team`, keeping its ID so the engine can refuse a duplicate.
/// `pc` is the summoning player's controller (required for tribe teams).
///
/// # Safety
/// `class`, `world` and `pc` are live objects on the game thread.
pub unsafe fn spawn(
    data: &DinoData,
    class: usize,
    world: usize,
    pos: [f32; 3],
    yaw_deg: f32,
    team: i32,
    pc: usize,
) -> Result<usize, SpawnError> {
    let fail = SpawnError::Failed;
    let cdo = class_cdo(class);
    if cdo == 0 || data.bytes.is_empty() || data.bytes.len() > MAX_BYTES || !reflect::is_a(cdo, "PrimalDinoCharacter") {
        return Err(fail("not a stored dino of a loaded dino class".into()));
    }
    // FARKDinoData&, UWorld*, FVector, FRotator, bool& duped, ForTeam, bNewID, PC, bBeginPlay, return.
    let sizes = [STRUCT_SIZE, 8, 12, 12, 1, 4, 1, 8, 1, 8];
    let (spawned, duplicate) = call_raw(
        cdo,
        "SpawnFromDinoDataEx",
        &sizes,
        |at, base| unsafe {
            let s = base.add(at[0]) as usize;
            *(s as *mut usize) = class;
            write_ue_bytes(s + BYTES, &data.bytes)?;
            write_ue_fstring(s + NAME_IN_MAP, &data.name_in_map)?;
            write_ue_fstring(s + NAME, &data.name)?;
            *(base.add(at[1]) as *mut usize) = world;
            std::ptr::write_unaligned(base.add(at[2]).cast::<[f32; 3]>(), pos);
            std::ptr::write_unaligned(base.add(at[3]).cast::<[f32; 3]>(), [0.0, yaw_deg, 0.0]);
            std::ptr::write_unaligned(base.add(at[5]).cast::<i32>(), team);
            *base.add(at[6]) = 0;
            std::ptr::write_unaligned(base.add(at[7]).cast::<usize>(), pc);
            *base.add(at[8]) = 1;
            Ok(())
        },
        |at, base| unsafe {
            free(base.add(at[0]) as usize);
            (std::ptr::read_unaligned(base.add(at[9]).cast::<usize>()), *base.add(at[4]) != 0)
        },
    )
    .map_err(fail)?;
    if duplicate {
        return Err(SpawnError::Duplicate);
    }
    if !is_canonical_ptr(spawned) {
        return Err(fail("the engine refused to spawn it".into()));
    }
    Ok(spawned)
}
