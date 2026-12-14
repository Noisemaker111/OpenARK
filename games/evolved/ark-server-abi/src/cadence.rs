//! Stock game rules that count frames, not seconds, on the Linux server (ShooterGameServer, the
//! build `offsets.rs` names). At the default `NetServerMaxTickRate` of 30 each runs 30 times a
//! world second; at 120 it runs 120 times, so the world fills, regrows and loses things faster.
//! arkfix `stock_cadence.rs` steps each at stock-30 pace per world second. Found by reading
//! `AShooterGameMode::Tick` (Linux 0xe7e1e0, Win 0xcfb7a0) and every reader of
//! `UWorld::FrameCounter` and `UCharacterMovementComponent::BadFloorPenetrationCount`
//! (`openark pdb server field ...`), 2026-12-14.
//!
//! In `AShooterGameMode::Tick`, once per frame (r14 = game mode, r13 = `GetWorldSettings()`):
//! - 0xe7ea70: `PendingStructureDestroys` (`+0x660`): destroys the one at `FrameCounter % Num`.
//! - 0xe7ebeb: `NPCZoneManagerMod` (`+0xc10`) = (+1) % zone managers (`ActorLists[7]`), then
//!   `ANPCZoneManager::UpdateZone` on that one: each zone's spawn refill and auto-kill check
//!   comes round every `zones / fps` seconds (the refill itself is time-gated inside).
//! - 0xe7ec1c: `TagFriendlyStructures` on the character of player controller
//!   `ActorLists[8][FrameCounter % Num]` (keeps structures near players from decaying).
//! - 0xe7ed57: `CheckForRepopulation`: the next 50 `HiddenHarvestingComponents` (harvested trees,
//!   rocks) check whether to grow back.
//!
//! In `UCharacterMovementComponent::PhysWalking`: `BadFloorPenetrationCount` goes up once per
//! frame a character is inside its floor (Win 0x24cc6ac) and resets on a walkable floor; in
//! `UShooterCharacterMovement::ResolvePenetrationImpl` (`removal::RESOLVE_PENETRATION`) an awake
//! wild dino past 10 is destroyed (`removal::BAD_FLOOR_PENETRATION_LIMIT`): 367 ms inside a rock
//! at 30 Hz, 92 ms at 120.

/// Stock `NetServerMaxTickRate`: the rate every rule above was tuned at.
pub const STOCK_HZ: f32 = 30.0;

/// `cmp dword ptr [r14+0x668], 0` (`PendingStructureDestroys.Num`), the first instruction of the
/// once-a-frame block (structure destroy, then zone update). Reached only by falling through the
/// `FrameCounter >= 2` check right after a call: caller-saved registers are dead, rsp aligned.
pub const DESTROY_BLOCK_SITE: usize = 0xe7ea70;
pub const DESTROY_BLOCK_BYTES: [u8; 8] = [0x41, 0x83, 0xbe, 0x68, 0x06, 0x00, 0x00, 0x00];
/// The `je` after the replaced compare.
pub const DESTROY_BLOCK_RESUME: usize = DESTROY_BLOCK_SITE + DESTROY_BLOCK_BYTES.len();
/// Past the zone update, where the friendly-tag block starts (`TAG_BLOCK_SITE`).
pub const DESTROY_BLOCK_SKIP: usize = TAG_BLOCK_SITE;

/// `cmp dword ptr [r13+0x5f8], 0` (`ActorLists[8].Num`), the first instruction of the
/// friendly-tag block. Its predecessors are a `jl`, a `je` and the return of `UpdateZone`:
/// caller-saved registers are dead, rsp aligned.
pub const TAG_BLOCK_SITE: usize = 0xe7ec1c;
pub const TAG_BLOCK_BYTES: [u8; 8] = [0x41, 0x83, 0xbd, 0xf8, 0x05, 0x00, 0x00, 0x00];
pub const TAG_BLOCK_RESUME: usize = TAG_BLOCK_SITE + TAG_BLOCK_BYTES.len();
/// The first instruction after the block (`cmp byte ptr [r14+0xe10], 0`).
pub const TAG_BLOCK_END: usize = 0xe7ec99;

/// `AWorldSettings::ActorLists` (`TArray<AActor*>[34]`, Win +0x578), 16 bytes a list.
pub const WS_ACTOR_LISTS: usize = 0x570;
/// `ActorLists` index of the player controllers the tag block walks.
pub const ACTOR_LIST_PLAYER_CONTROLLERS: usize = 8;
/// `AController::Character` (Win +0x498), read by the tag block.
pub const CONTROLLER_CHARACTER: usize = 0x490;
/// `AShooterPlayerController::StaticClass` and `APrimalCharacter::StaticClass` getters the tag block
/// calls with `SCRIPT_PACKAGE` (Linux names them `Cast<...>`), and `UObject::IsA(UClass*)`.
pub const SHOOTER_PLAYER_CONTROLLER_CLASS: usize = 0x136b150;
pub const PRIMAL_CHARACTER_CLASS: usize = 0x139df20;
pub const SCRIPT_PACKAGE: usize = 0x3f63b7c;
pub const UOBJECT_IS_A: usize = 0x1d4b2c0;

/// `AShooterGameMode::CheckForRepopulation` (Win 0xcf4ad0), already hooked by arkfix platform.rs.
pub const CHECK_FOR_REPOPULATION: usize = 0xe7adb0;
