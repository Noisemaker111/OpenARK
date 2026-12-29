//! Crosshair world & live creature pings: multi-channel raytrace (`GetPlayerViewPoint` +
//! `UWorld::LineTraceSingle` on `ECC_Weapon` / `ECC_PawnMeshTrace` / `ECC_Visibility`) plus
//! crosshair ray-vs-capsule fallback (works on foot, mounts, flyers, tiny Dodos/Compys, and
//! airborne dinos), live 7-status creature classification (`tamed`, `ally`, `enemy`,
//! `unconscious`, `alpha`, `hostile`, `passive`), CustomDepth 3D mesh outline with clean
//! restore, 60–144 Hz live actor following, frustum-safe `SceneView` projection with
//! screen-edge clamping, and crisp status-colored corner brackets + downward chevron markers.

use crate::game::field::*;
use crate::hud::canvas::{CanvasCtx, Color, FontKind, palette, parse_hex_color};
use crate::hud::draw_cmd::{DrawList, TextAlign, TextStyle};
use crate::map::settings::{self, PingSettings};
use crate::ue::{
    FString, TArray, actor_location, ark_has_focus, gframe_counter, is_key_down, pawn_of,
    player_location, read, read_fstring, sym,
};
use ark_ui::tame_card::{self, Card, CaptureFacts, HotbarWeapon, Row, TranqWeapon};
use ark_ui::tame_data::{self, TamingRates};
use core::ffi::c_void;
use game_toolkit::call::GameFn;
use game_toolkit::ptr::GamePtr;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

const SYM_GET_VIEW_POINT: &str =
    "?GetPlayerViewPoint@AShooterPlayerController@@UEBAXAEAVFVector@@AEAVFRotator@@@Z";
const SYM_GET_WORLD: &str = "?GetWorld@AActor@@UEBAPEAVUWorld@@XZ";
const SYM_LINE_TRACE: &str =
    "?LineTraceSingle@UWorld@@QEBA_NAEAUFHitResult@@AEBVFVector@@1W4ECollisionChannel@@AEBUFCollisionQueryParams@@AEBUFCollisionResponseParams@@_NM@Z";
const SYM_QUERY_PARAMS_CTOR: &str = "??0FCollisionQueryParams@@QEAA@VFName@@_NPEBVAActor@@@Z";
const SYM_QUERY_PARAMS_ADD: &str =
    "?AddIgnoredActor@FCollisionQueryParams@@QEAAXPEBVAActor@@@Z";
const SYM_QUERY_PARAMS_DTOR: &str = "??1FCollisionQueryParams@@QEAA@XZ";
const SYM_DEFAULT_RESPONSE: &str = "?DefaultResponseParam@FCollisionResponseParams@@2U1@A";
const SYM_WEAK_PTR_GET: &str = "?Get@FWeakObjectPtr@@QEBAPEAVUObject@@XZ";
const SYM_WEAK_PTR_ASSIGN: &str = "??4FWeakObjectPtr@@QEAAXPEBVUObject@@@Z";
const SYM_GET_SHOOTER_HUD: &str = "?GetShooterHUD@AShooterPlayerController@@QEBAPEAVAShooterHUD@@XZ";
const SYM_HIT_GET_ACTOR: &str = "?GetActor@FHitResult@@QEBAPEAVAActor@@XZ";
const SYM_COMP_GET_OWNER: &str = "?GetOwner@UActorComponent@@QEBAPEAVAActor@@XZ";
const SYM_DINO_CLASS: &str = "?StaticClass@APrimalDinoCharacter@@SAPEAVUClass@@XZ";
const SYM_DINO_AI_CLASS: &str = "?StaticClass@APrimalDinoAIController@@SAPEAVUClass@@XZ";
const SYM_IS_A: &str = "?IsA@UObjectBaseUtility@@QEBA_NPEBVUClass@@@Z";
const SYM_IS_CHILD_OF: &str = "?IsChildOf@UStruct@@QEBA_NPEBV1@@Z";
const SYM_IS_IN_TRIBE: &str = "?IsInTribe@AShooterPlayerController@@QEAA_NXZ";
const SYM_IS_TRIBE_ALLIED: &str = "?IsTribeAlliedWith@FTribeData@@QEAA_NI@Z";
const SYM_SET_RENDER_CUSTOM_DEPTH: &str = "?SetRenderCustomDepth@UPrimitiveComponent@@QEAAX_N@Z";
const SYM_SET_CUSTOM_DEPTH_STENCIL: &str = "?SetCustomDepthStencilValue@UPrimitiveComponent@@QEAAXH@Z";
const SYM_NAME_TO_STRING: &str = "?ToString@FName@@QEBAXAEAVFString@@@Z";
const SYM_FREE: &str = "?Free@FMemory@@SAXPEAX@Z";
const SYM_GET_ALL_ACTORS: &str = "?GetAllActorsOfClass@UGameplayStatics@@SAXPEAVUObject@@V?$TSubclassOf@VAActor@@@@AEAV?$TArray@PEAVAActor@@V?$TSizedDefaultAllocator@$0CA@@@@@@Z";

/// `ECollisionChannel::ECC_Visibility` = 2 in ARK's UE4.5 fork (ignored by all `DinoPawn*` profiles!).
const ECC_VISIBILITY: i32 = 2;
/// `ECollisionChannel::ECC_GameTraceChannel1` (`"Weapon"`) = 5: blocks world geometry, structures, AND `DinoPawnMesh`!
const ECC_WEAPON: i32 = 5;
/// `ECollisionChannel::ECC_GameTraceChannel16` (`"PawnMeshTrace"`) = 20: hits `DinoPawnMesh` directly (used by `TryCallFollowOne`).
const ECC_PAWN_MESH_TRACE: i32 = 20;
/// 1 km max crosshair raytrace distance in UE4 cm.
const TRACE_DIST_CM: f32 = 100_000.0;
/// How much farther a ping reaches with the Tek Dino Book in hand.
const TEK_BOOK_REACH: f32 = 2.0;
/// Angular cone tolerance (degrees) around the crosshair ray for picking small/distant dinos.
pub const CROSSHAIR_CONE_DEG: f32 = 1.8;
/// Default ping lifetime in seconds when the server doesn't send an explicit duration.
const DEFAULT_PING_SECS: f32 = 20.0;
/// `FHitResult::ImpactPoint` byte offset (verified in ShooterGame.pdb & `hitreg.rs`).
const HIT_IMPACT_POINT_OFF: usize = 0x20;
/// `FHitResult::Actor` (`TWeakObjectPtr<AActor>`) byte offset (verified in ShooterGame.pdb).
const HIT_ACTOR_WEAK_OFF: usize = 0x60;
/// `FHitResult::Component` (`TWeakObjectPtr<UPrimitiveComponent>`) byte offset (verified in ShooterGame.pdb).
const HIT_COMPONENT_WEAK_OFF: usize = 0x68;
/// `APawn::AIControllerClass` (`TSubclassOf<AController>`) byte offset (verified in ShooterGame.pdb).
const APAWN_AI_CONTROLLER_CLASS_OFF: usize = 0x0490;
/// `UClass::ClassDefaultObject` byte offset (verified in ShooterGame.pdb).
const UCLASS_CDO_OFF: usize = 0x00f8;
/// `APrimalDinoAIController::HasEnemyTree` / `FleeFromAttackTree` offsets (verified in ShooterGame.pdb).
const DINO_AI_HAS_ENEMY_TREE_OFF: usize = 0x0790;
const DINO_AI_FLEE_TREE_OFF: usize = 0x07b0;
/// `APrimalCharacter::bIsSleeping` (`UChar:1@bit0`, verified in ShooterGame.pdb & `IsConscious`).
const APRIMAL_CHAR_B_IS_SLEEPING_OFF: usize = 0x08a4;
const APRIMAL_CHAR_B_IS_SLEEPING_MASK: u8 = 0x01;
/// `APrimalCharacter::bIsDead` (`UChar:1@bit5`, mask `0x20`, verified in ShooterGame.pdb & `widgets.rs`).
const APRIMAL_CHAR_B_IS_DEAD_OFF: usize = 0x08b8;
const APRIMAL_CHAR_B_IS_DEAD_MASK: u8 = 0x20;
/// `APrimalCharacter::ReplicatedCurrentTorpor` & `ReplicatedMaxTorpor` (verified in ShooterGame.pdb).
const APRIMAL_CHAR_REP_TORPOR_OFF: usize = 0x0954;
const APRIMAL_CHAR_REP_MAX_TORPOR_OFF: usize = 0x0958;
/// `APrimalDinoCharacter::bIsCarnivore` (`+0x14f0` bit 8, verified in `FDetermineBitMask_APrimalDinoCharacter_bIsCarnivore`).
const DINO_B_IS_CARNIVORE_MASK: u32 = 1 << 8;
/// `APrimalDinoCharacter::bUsesGender` (`+0x14f0` bit 10, verified in `FDetermineBitMask_APrimalDinoCharacter_bUsesGender` & `GetDinoDescriptiveName`).
const DINO_B_USES_GENDER_OFF: usize = 0x14f0;
const DINO_B_USES_GENDER_MASK: u32 = 1 << 10;
/// `APrimalDinoCharacter::bIsFemale` (`+0x14e4` bit 21, verified in `FDetermineBitMask_APrimalDinoCharacter_bIsFemale` & `GetDinoDescriptiveName`).
const DINO_B_IS_FEMALE_OFF: usize = 0x14e4;
const DINO_B_IS_FEMALE_MASK: u32 = 1 << 21;
/// `APrimalDinoCharacter::bCanBeTamed` (`+0x14e4` bit 23, verified in `FDetermineBitMask_APrimalDinoCharacter_bCanBeTamed` & `CanTame`).
const DINO_B_CAN_BE_TAMED_MASK: u32 = 1 << 23;
/// `APrimalDinoCharacter::bPreventSleepingTame` (`+0x14f8` bit 9, verified in `FDetermineBitMask_APrimalDinoCharacter_bPreventSleepingTame` & `CanTame`).
const DINO_B_PREVENT_SLEEPING_TAME_OFF: usize = 0x14f8;
const DINO_B_PREVENT_SLEEPING_TAME_MASK: u32 = 1 << 9;
/// `APrimalDinoCharacter::bSupportWakingTame` (`+0x14f8` bit 4, verified in `FDetermineBitMask_APrimalDinoCharacter_bSupportWakingTame`).
const DINO_B_SUPPORT_WAKING_TAME_MASK: u32 = 1 << 4;
/// `APrimalDinoCharacter::bForceDisablingTaming` (`+0x1500` bit 30, verified in `FDetermineBitMask_APrimalDinoCharacter_bForceDisablingTaming` & `CanTame`).
const DINO_B_FORCE_DISABLE_TAMING_OFF: usize = 0x1500;
const DINO_B_FORCE_DISABLE_TAMING_MASK: u32 = 1 << 30;
/// `APrimalDinoCharacter::Target` (`TWeakObjectPtr<AActor>`, verified in `Z_Construct_UClass_APrimalDinoCharacter` & `UpdateStencilValues`).
const DINO_TARGET_WEAK_OFF: usize = 0x1658;
/// `APrimalDinoCharacter::TamingTeamID` (`i32`, verified in `Z_Construct_UClass_APrimalDinoCharacter`).
const DINO_TAMING_TEAM_ID_OFF: usize = 0x1818;
/// `APrimalDinoCharacter::bIsBossDino` (`+0x1ef8` bit 16, verified in `APrimalDinoCharacter::IsBossDino`).
const DINO_B_IS_BOSS_OFF: usize = 0x1ef8;
const DINO_B_IS_BOSS_MASK: u32 = 1 << 16;
/// `UPrimitiveComponent::bRenderCustomDepth` (`+0x01f4` bit 19) & `CustomDepthStencilValue` (`+0x01f8`).
const PRIM_COMP_RENDER_CUSTOM_DEPTH_OFF: usize = 0x01f4;
const PRIM_COMP_RENDER_CUSTOM_DEPTH_MASK: u32 = 1 << 19;
const PRIM_COMP_CUSTOM_DEPTH_STENCIL_OFF: usize = 0x01f8;
/// Teams below this are wild creatures (ARK's split: tribes and players are >= 50,000).
const WILD_TEAM_MAX: i32 = 50_000;
/// Min/max screen-space target corner bracket side length in pixels.
pub const BRACKET_MIN_PX: f32 = 22.0;
pub const BRACKET_MAX_PX: f32 = 140.0;
/// High bit marking optimistic client-local ping IDs before the server echoes its authoritative ID.
pub const LOCAL_PING_ID_BIT: u32 = 0x8000_0000;
/// Maximum simultaneous pings rendered in one HUD frame (keeps crowded bases cheap).
pub const MAX_VISIBLE_PINGS: usize = 32;
/// Maximum simultaneous creature pings with UE4 CustomDepth 3D outlines (caps extra GPU skinning passes).
pub const MAX_CUSTOM_DEPTH_OUTLINES: usize = 8;
/// When more than this many creature pings are on screen, only the closest few / nearby draw full knockout cards.
pub const CROWDED_CREATURE_THRESHOLD: usize = 4;
pub const MAX_FULL_CARDS_WHEN_CROWDED: usize = 3;
pub const FULL_CARD_CROWDED_DIST_M: f32 = 120.0;
/// Cache TTLs that keep idle frames free of `FName::ToString` / `FMemory::Free` churn.
pub const ACTION_MAPPINGS_TTL_MS: u64 = 2_000;
pub const HOTBAR_CACHE_TTL_MS: u64 = 250;
/// Backoff for resolving an out-of-replication-range creature ping's `FWeakObjectPtr`.
pub const RESOLVE_BACKOFF_BASE_MS: u64 = 500;
pub const RESOLVE_BACKOFF_MAX_MS: u64 = 4_000;
const MAX_IN_FLIGHT_PINGS: usize = 16;

#[inline]
pub fn is_local_ping_id(id: u32) -> bool {
    (id & LOCAL_PING_ID_BIT) != 0
}

/// Extracts the Steam64 field (index 7) from a server `pinged` payload without allocating.
pub fn extract_steam64(arg: &str) -> u64 {
    arg.split('|')
        .nth(7)
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0)
}

/// Extracts `(dino_id1, dino_id2)` from a decoded optional creature tag.
fn creature_ids(c: Option<&CreatureTag>) -> Option<(u32, u32)> {
    c.map(|t| (t.dino_id1, t.dino_id2))
}

/// True when an incoming server `pinged` echo originated from the local player.
pub fn is_own_ping_echo(local_steam64: u64, local_name: &str, msg_steam64: u64, msg_by: &str) -> bool {
    if local_steam64 != 0 && msg_steam64 != 0 {
        return local_steam64 == msg_steam64;
    }
    !local_name.is_empty() && msg_by.eq_ignore_ascii_case(local_name)
}

/// In-flight optimistic ping awaiting the server's FIFO-ordered `pinged` confirmation.
#[derive(Clone, Debug)]
pub struct LocalPingCommit {
    pub local_id: u32,
    pub sent_at: Instant,
    pub pos: [f32; 3],
    pub dino_ids: Option<(u32, u32)>,
}

/// Outcome of reconciling an incoming echo of our own ping against `in_flight`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EchoAction {
    /// An echo for an earlier click arrived while a newer optimistic click is still in flight; drop it so we never snap back.
    IgnoreStale,
    /// Promote this optimistic local ping in-place to `server_id` (zero pop, zero duplicate draw log).
    Promote { local_id: u32, rtt_ms: u64 },
    /// No matching in-flight local click (e.g. from another client or before a hot-swap); insert/update normally.
    UpsertExternal,
}

/// Reconciles one FIFO-ordered echo of our own ping against our queued local commits.
pub fn reconcile_echo_in_flight(
    in_flight: &mut VecDeque<LocalPingCommit>,
    pos: [f32; 3],
    dino_ids: Option<(u32, u32)>,
    now: Instant,
) -> EchoAction {
    if in_flight.is_empty() {
        return EchoAction::UpsertExternal;
    }
    let matched_idx = in_flight.iter().position(|c| match (c.dino_ids, dino_ids) {
        (Some(a), Some(b)) if (a.0 != 0 || a.1 != 0) && a == b => true,
        (None, None) => {
            let d2 = (c.pos[0] - pos[0]).powi(2) + (c.pos[1] - pos[1]).powi(2) + (c.pos[2] - pos[2]).powi(2);
            d2 <= 250.0 * 250.0
        }
        _ => false,
    }).unwrap_or(0);
    let is_latest = matched_idx + 1 == in_flight.len();
    let mut popped = None;
    for _ in 0..=matched_idx {
        popped = in_flight.pop_front();
    }
    if !is_latest {
        return EchoAction::IgnoreStale;
    }
    match popped {
        Some(c) => EchoAction::Promote {
            local_id: c.local_id,
            rtt_ms: now.saturating_duration_since(c.sent_at).as_millis() as u64,
        },
        None => EchoAction::UpsertExternal,
    }
}

/// Exponential backoff (500 ms -> 1 s -> 2 s -> 4 s cap) for retrying out-of-range creature lookup.
pub fn next_resolve_backoff_ms(attempts: u8) -> u64 {
    let shift = attempts.min(3);
    (RESOLVE_BACKOFF_BASE_MS << shift).min(RESOLVE_BACKOFF_MAX_MS)
}

/// Fast ray-vs-bounding-sphere pre-filter run on every dino's location BEFORE chasing
/// `bIsDead`, `CapsuleComponent`, or `RelativeScale3D`.
pub fn rough_ray_sphere_hit(
    ray_origin: [f32; 3],
    ray_dir: [f32; 3],
    max_dist_cm: f32,
    center: [f32; 3],
    max_radius_cm: f32,
    max_cone_deg: f32,
) -> bool {
    if !center.iter().all(|v| v.is_finite()) {
        return false;
    }
    let dx = center[0] - ray_origin[0];
    let dy = center[1] - ray_origin[1];
    let dz = center[2] - ray_origin[2];
    let t = dx * ray_dir[0] + dy * ray_dir[1] + dz * ray_dir[2];
    if !t.is_finite() || t <= 10.0 - max_radius_cm || t > max_dist_cm + max_radius_cm {
        return false;
    }
    let t_clamped = t.max(0.0);
    let rx = dx - ray_dir[0] * t_clamped;
    let ry = dy - ray_dir[1] * t_clamped;
    let rz = dz - ray_dir[2] * t_clamped;
    let perp_sq = rx * rx + ry * ry + rz * rz;
    let cone_rad = max_cone_deg.clamp(0.1, 15.0).to_radians();
    let slack = max_radius_cm + t_clamped * cone_rad.tan();
    perp_sq <= slack * slack
}

/// Crowded-base LOD: always show full knockout cards when `<= 4` creature pings exist,
/// otherwise keep full cards for the closest 3 or any creature within 120 m.
pub fn should_show_full_card(rank_by_dist: usize, total_creatures: usize, dist_m: f32) -> bool {
    total_creatures <= CROWDED_CREATURE_THRESHOLD
        || rank_by_dist < MAX_FULL_CARDS_WHEN_CROWDED
        || dist_m <= FULL_CARD_CROWDED_DIST_M
}

/// Keeps at most `max_count` visible pings, always preserving local optimistic pings and newest entries.
pub fn select_visible_pings(pings: &mut Vec<RenderPing>, max_count: usize) {
    if pings.len() <= max_count {
        return;
    }
    pings.sort_by(|a, b| {
        let a_loc = is_local_ping_id(a.active.ping.id);
        let b_loc = is_local_ping_id(b.active.ping.id);
        b_loc
            .cmp(&a_loc)
            .then_with(|| a.active.age_s.total_cmp(&b.active.age_s))
    });
    pings.truncate(max_count);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CreatureKind {
    /// Tribe tame — crisp green (`#48D67C`).
    Tamed,
    /// Allied tribe tame — sky cyan (`#46C8F5`).
    Ally,
    /// Enemy tribe tame — hot magenta/red (`#F04E5A`).
    Enemy,
    /// Unconscious / knocked-out creature — violet/purple (`#B56BFF`).
    Unconscious,
    /// Wild alpha or boss creature — fiery orange (`#FF7A26`).
    Alpha,
    /// Wild hostile / carnivore (or currently aggroed) — crimson red (`#E84D4D`).
    Hostile,
    /// Wild passive / herbivore — warm gold/amber (`#F2B84B`).
    Passive,
}

impl CreatureKind {
    pub fn wire(self) -> &'static str {
        match self {
            Self::Tamed => "tamed",
            Self::Ally => "ally",
            Self::Enemy => "enemy",
            Self::Unconscious => "unconscious",
            Self::Alpha => "alpha",
            Self::Hostile => "hostile",
            Self::Passive => "passive",
        }
    }

    pub fn parse(raw: &str) -> Self {
        let trimmed = raw.trim();
        let stripped = trimmed
            .strip_prefix("status=")
            .or_else(|| trimmed.strip_prefix("STATUS="))
            .unwrap_or(trimmed);
        match stripped.trim().to_ascii_lowercase().as_str() {
            "tamed" | "tribe" => Self::Tamed,
            "ally" | "allied" => Self::Ally,
            "enemy" => Self::Enemy,
            "unconscious" | "ko" | "sleeping" | "knocked_out" => Self::Unconscious,
            "alpha" | "boss" => Self::Alpha,
            "hostile" | "carnivore" | "aggro" => Self::Hostile,
            _ => Self::Passive,
        }
    }

    /// Status-coded accent hex matching the dino's live allegiance/state.
    pub fn accent_hex(self) -> &'static str {
        match self {
            Self::Tamed => "48D67C",
            Self::Ally => "46C8F5",
            Self::Enemy => "F04E5A",
            Self::Unconscious => "B56BFF",
            Self::Alpha => "FF7A26",
            Self::Hostile => "E84D4D",
            Self::Passive => "F2B84B",
        }
    }

    /// Status chip label shown in the creature taming card header.
    pub fn card_chip_label(self) -> &'static str {
        match self {
            Self::Tamed => "TAMED",
            Self::Ally => "ALLY",
            Self::Enemy => "ENEMY",
            Self::Unconscious => "UNCONSCIOUS",
            Self::Alpha => "ALPHA",
            Self::Hostile => "HOSTILE",
            Self::Passive => "PASSIVE",
        }
    }

    /// Encodes `AShooterPlayerCameraManager::GetColorCodedStencil(EStencilAlliance, 1.0)`
    /// (`(31 << 3) | (alliance & 7)`) for vanilla `ESPMaterialOutline` / Awesome Spyglass `PP_OutlineEffect`:
    /// `1` = Green (Tribe), `5` = Cyan (Ally), `4` = Red (Enemy/Hostile/Alpha), `3` = Yellow (Passive), `2` = White (KO).
    pub fn stencil_value(self) -> i32 {
        let alliance = match self {
            Self::Tamed => 1,
            Self::Ally => 5,
            Self::Enemy | Self::Alpha | Self::Hostile => 4,
            Self::Passive => 3,
            Self::Unconscious => 2,
        };
        0xF8 | (alliance & 0x07)
    }
}

/// Creature sex read from `APrimalDinoCharacter::bUsesGender` / `bIsFemale` (genderless creatures
/// such as Wyverns, Reapers, Enforcers, and Tek/Karkinos report `DinoSex::None`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DinoSex {
    #[default]
    None,
    Male,
    Female,
}

impl DinoSex {
    pub fn wire(self) -> &'static str {
        match self {
            Self::Male => "M",
            Self::Female => "F",
            Self::None => "-",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "m" | "male" => Self::Male,
            "f" | "female" => Self::Female,
            _ => Self::None,
        }
    }

    pub fn badge_label(self) -> Option<&'static str> {
        match self {
            Self::Male => Some("M"),
            Self::Female => Some("F"),
            Self::None => None,
        }
    }

    pub fn badge_color(self, alpha: f32) -> Color {
        match self {
            Self::Male => Color::hex(0x7CC4FF, alpha),
            Self::Female => Color::hex(0xFF8FC7, alpha),
            Self::None => palette::TEXT_MUTED.with_alpha(alpha),
        }
    }
}

/// Pure classifier combining `bUsesGender` and `bIsFemale`.
pub fn classify_dino_sex(uses_gender: bool, is_female: bool) -> DinoSex {
    if !uses_gender {
        DinoSex::None
    } else if is_female {
        DinoSex::Female
    } else {
        DinoSex::Male
    }
}

/// How a wild creature is tamed, derived directly from `APrimalDinoCharacter` flags.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TameMethod {
    #[default]
    Knockout,
    Passive,
    Special,
    Untameable,
}

impl TameMethod {
    pub fn wire(self) -> u8 {
        match self {
            Self::Untameable => 0,
            Self::Knockout => 1,
            Self::Passive => 2,
            Self::Special => 3,
        }
    }

    pub fn parse(raw: &str, default_method: Self) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "t" | "yes" | "ko" | "knockout" => Self::Knockout,
            "2" | "passive" | "waking" => Self::Passive,
            "3" | "special" => Self::Special,
            "0" | "false" | "f" | "no" | "none" => Self::Untameable,
            _ => default_method,
        }
    }
}

/// Classifies a dino's taming method from its real `APrimalDinoCharacter` flags so passive tames
/// (`bSupportWakingTame`) and special tames are never falsely labeled `"Untameable"`.
pub fn classify_tame_method(
    can_be_tamed: bool,
    force_disable_taming: bool,
    prevent_sleeping_tame: bool,
    support_waking_tame: bool,
    is_boss: bool,
    kind: CreatureKind,
) -> TameMethod {
    if !can_be_tamed || force_disable_taming || is_boss || kind == CreatureKind::Alpha {
        return TameMethod::Untameable;
    }
    if !prevent_sleeping_tame {
        TameMethod::Knockout
    } else if support_waking_tame {
        TameMethod::Passive
    } else {
        TameMethod::Special
    }
}

/// Pure knockout-tameability check: false for Alphas, Bosses, untameables, and passive-only tames.
#[cfg(test)]
pub fn is_dino_knockout_tameable(
    can_be_tamed: bool,
    force_disable_taming: bool,
    prevent_sleeping_tame: bool,
    is_boss: bool,
    kind: CreatureKind,
) -> bool {
    classify_tame_method(can_be_tamed, force_disable_taming, prevent_sleeping_tame, false, is_boss, kind)
        == TameMethod::Knockout
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreatureTag {
    pub dino_id1: u32,
    pub dino_id2: u32,
    pub label: String,
    pub kind: CreatureKind,
    pub sex: DinoSex,
    pub cur_torpor: f32,
    pub max_torpor: f32,
    pub tameable: bool,
    pub tame_method: TameMethod,
    /// Live `ReplicatedCurrentHealth` / `ReplicatedMaxHealth` (or `StatusComponent` fallback).
    pub cur_health: f32,
    pub max_health: f32,
    /// What decides bola, net and trap holds, read live (None until the dino is in range).
    pub capture: Option<CaptureFacts>,
    /// Live `UClass` name (e.g. `BionicRex_Character_BP_C`) for data-driven food/kibble lookup.
    pub class_name: String,
    /// Live `APrimalDinoCharacter::bIsCarnivore` for modded/unlisted creature diet fallback.
    pub is_carnivore: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CreatureBounds {
    pub radius_uu: f32,
    pub half_height_uu: f32,
}

impl Default for CreatureBounds {
    fn default() -> Self {
        Self { radius_uu: 85.0, half_height_uu: 95.0 }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Ping {
    pub id: u32,
    pub pos: [f32; 3],
    pub by: String,
    pub color_hex: String,
    pub duration_s: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DecodedPing {
    pub ping: Ping,
    pub creature: Option<CreatureTag>,
}

#[derive(Clone, Debug)]
pub struct ActivePing {
    pub ping: Ping,
    pub age_s: f32,
}

#[derive(Clone, Debug)]
pub struct RenderPing {
    pub active: ActivePing,
    pub creature: Option<CreatureTag>,
    pub bounds: CreatureBounds,
}

/// Decodes either the legacy 5-field (`id|x|y|z|by`), extended 7–9 field, or creature-tagged
/// (`...|dino=<id1>:<id2>|<label>|<wild|tamed|alpha>`) server ping payload.
pub fn decode_full(arg: &str) -> Option<DecodedPing> {
    let parts: Vec<&str> = arg.split('|').collect();
    if parts.len() < 5 {
        return None;
    }
    let id = parts[0].trim().parse().ok()?;
    let x = parts[1].trim().parse::<f32>().ok()?;
    let y = parts[2].trim().parse::<f32>().ok()?;
    let z = parts[3].trim().parse::<f32>().ok()?;
    if !x.is_finite() || !y.is_finite() || !z.is_finite() {
        return None;
    }
    let by = parts[4].trim().to_string();
    let color_hex = parts
        .get(5)
        .map(|s| s.trim().trim_start_matches('#'))
        .filter(|s| s.len() == 6 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .unwrap_or("FFB020")
        .to_ascii_uppercase();
    let duration_s = parts
        .get(6)
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|d| d.is_finite())
        .map(|d| d.clamp(5.0, 60.0))
        .unwrap_or(DEFAULT_PING_SECS);

    let creature = parts
        .iter()
        .enumerate()
        .skip(5)
        .find_map(|(idx, field)| {
            let ids = field.trim().strip_prefix("dino=")?;
            let (s1, s2) = ids.split_once(':')?;
            let dino_id1 = s1.trim().parse::<u32>().ok()?;
            let dino_id2 = s2.trim().parse::<u32>().ok()?;
            let label = parts
                .get(idx + 1)
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .unwrap_or("Creature")
                .chars()
                .take(48)
                .collect::<String>();
            let kind = parts
                .get(idx + 2)
                .map(|s| CreatureKind::parse(s))
                .unwrap_or(CreatureKind::Passive);
            let sex = parts
                .get(idx + 3)
                .map(|s| DinoSex::parse(s))
                .unwrap_or(DinoSex::None);
            let max_torpor = parts
                .get(idx + 4)
                .and_then(|s| s.trim().parse::<f32>().ok())
                .filter(|v| v.is_finite() && *v >= 0.0)
                .unwrap_or(0.0);
            let default_method = if matches!(
                kind,
                CreatureKind::Alpha | CreatureKind::Tamed | CreatureKind::Ally | CreatureKind::Enemy
            ) {
                TameMethod::Untameable
            } else {
                TameMethod::Knockout
            };
            let tame_method = parts
                .get(idx + 5)
                .map(|s| TameMethod::parse(s, default_method))
                .unwrap_or(default_method);
            let tameable = tame_method == TameMethod::Knockout;
            Some(CreatureTag {
                dino_id1,
                dino_id2,
                label,
                kind,
                sex,
                cur_torpor: 0.0,
                max_torpor,
                tameable,
                tame_method,
                cur_health: 0.0,
                max_health: 0.0,
                capture: None,
                class_name: String::new(),
                is_carnivore: kind == CreatureKind::Hostile,
            })
        });

    Some(DecodedPing {
        ping: Ping { id, pos: [x, y, z], by, color_hex, duration_s },
        creature,
    })
}

/// Decodes either the legacy 5-field (`id|x|y|z|by`) or extended 7-field
/// (`id|x|y|z|by|rrggbb|dur_s`) server ping payload.
#[allow(dead_code)]
pub fn decode(arg: &str) -> Option<Ping> {
    decode_full(arg).map(|d| d.ping)
}

/// Formats `arkmods` client->server ping command (`ping x y z rrggbb dur_s`).
pub fn encode_send_cmd(pos: [f32; 3], color_hex: &str, duration_s: u32) -> String {
    let clean_hex = color_hex.trim().trim_start_matches('#');
    let hex = if clean_hex.len() == 6 && clean_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        clean_hex.to_ascii_lowercase()
    } else {
        "ffb020".to_string()
    };
    let dur = duration_s.clamp(5, 60);
    format!("ping {:.0} {:.0} {:.0} {hex} {dur}", pos[0], pos[1], pos[2])
}

/// Formats a backward-compatible creature ping command (`ping x y z rrggbb dur_s dino=id1:id2:kind:lv:name`).
#[allow(clippy::too_many_arguments)]
pub fn encode_creature_send_cmd(
    pos: [f32; 3],
    color_hex: &str,
    duration_s: u32,
    dino_id1: u32,
    dino_id2: u32,
    kind: CreatureKind,
    level: u32,
    display_name: &str,
) -> String {
    let base = encode_send_cmd(pos, color_hex, duration_s);
    let clean_name: String = display_name
        .chars()
        .map(|c| if c == ':' { ' ' } else { c })
        .filter(|c| !matches!(c, '"' | '|' | '\\' | '\t' | '\n' | '\r'))
        .collect::<String>()
        .trim()
        .chars()
        .take(36)
        .collect();
    let final_name = if clean_name.is_empty() { "Creature" } else { clean_name.as_str() };
    format!("{base} dino={dino_id1}:{dino_id2}:{}:{level}:{final_name}", kind.wire())
}

/// Formats a creature ping command with optional trailing taming metadata
/// (`ping x y z rrggbb dur_s dino=id1:id2:kind:lv:name:sex:max_torpor:tame_mode`).
#[allow(clippy::too_many_arguments)]
pub fn encode_creature_send_cmd_with_mode(
    pos: [f32; 3],
    color_hex: &str,
    duration_s: u32,
    dino_id1: u32,
    dino_id2: u32,
    kind: CreatureKind,
    level: u32,
    display_name: &str,
    sex: DinoSex,
    max_torpor: f32,
    tame_method: TameMethod,
) -> String {
    let base = encode_creature_send_cmd(
        pos,
        color_hex,
        duration_s,
        dino_id1,
        dino_id2,
        kind,
        level,
        display_name,
    );
    let torpor_int = if max_torpor.is_finite() && max_torpor > 0.0 {
        max_torpor.round().clamp(0.0, 10_000_000.0) as u32
    } else {
        0
    };
    format!("{base}:{}:{torpor_int}:{}", sex.wire(), tame_method.wire())
}

/// Formats a creature ping command with optional trailing taming metadata
/// (`ping x y z rrggbb dur_s dino=id1:id2:kind:lv:name:sex:max_torpor:tameable`).
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn encode_creature_send_cmd_with_taming(
    pos: [f32; 3],
    color_hex: &str,
    duration_s: u32,
    dino_id1: u32,
    dino_id2: u32,
    kind: CreatureKind,
    level: u32,
    display_name: &str,
    sex: DinoSex,
    max_torpor: f32,
    tameable: bool,
) -> String {
    encode_creature_send_cmd_with_mode(
        pos,
        color_hex,
        duration_s,
        dino_id1,
        dino_id2,
        kind,
        level,
        display_name,
        sex,
        max_torpor,
        if tameable { TameMethod::Knockout } else { TameMethod::Untameable },
    )
}

/// True ONLY for real ARK Alpha/Boss Blueprint class names (`MegaRaptor`, `MegaRex`,
/// `MegaMegalodon`, `*Alpha*`, `*Boss*`), never for normal tameable `Mega*` species
/// (`Megalodon`, `Megatherium`, `Megalosaurus`, `Megaloceros`, `Megalania`, `Megachelon`).
pub fn is_alpha_class_name(class_name: &str) -> bool {
    let stem = class_name
        .trim()
        .rsplit('/')
        .next()
        .unwrap_or(class_name.trim());
    let stem = stem.rsplit('.').next().unwrap_or(stem);
    let mega_alpha = stem
        .strip_prefix("Mega")
        .is_some_and(|rest| rest.chars().next().is_some_and(|c| c.is_ascii_uppercase()));
    let lo = stem.to_ascii_lowercase();
    mega_alpha || lo.contains("alpha") || lo.contains("boss")
}

/// Cleans a UE4 dino Blueprint class name (e.g. `Rex_Character_BP_C`, `MegaRaptor_Character_BP_C`,
/// `BionicRex_Character_BP_C`, `Raptor_Character_BP_AB_C`, `Rex_Character_BP_Volcano_C`,
/// `Para_Character_BP_Eden_C`) into a readable species name (`Rex`, `Alpha Raptor`, `Tek Rex`,
/// `Aberrant Raptor`, `X-Rex`, `R-Para`).
pub fn clean_species_name(raw: &str) -> String {
    let mut s = raw.trim();
    if let Some(after_slash) = s.rsplit('/').next() {
        s = after_slash;
    }
    if let Some(after_dot) = s.rsplit('.').next() {
        s = after_dot;
    }
    s = s.strip_suffix("_C").unwrap_or(s);
    let (base, variant) = if let Some(idx) = s.find("_Character_BP") {
        let rest = s[idx + "_Character_BP".len()..].trim_matches('_');
        (&s[..idx], rest)
    } else if let Some(idx) = s.find("Character_BP") {
        let rest = s[idx + "Character_BP".len()..].trim_matches('_');
        (&s[..idx], rest)
    } else {
        (s.strip_suffix("_BP").unwrap_or(s), "")
    };

    let (prefix, core) = if let Some(rest) = base
        .strip_prefix("Mega")
        .filter(|r| r.chars().next().is_some_and(|c| c.is_ascii_uppercase()))
    {
        ("Alpha ", rest)
    } else if let Some(rest) = base
        .strip_prefix("Bionic")
        .filter(|r| r.chars().next().is_some_and(|c| c.is_ascii_uppercase()))
    {
        ("Tek ", rest)
    } else {
        ("", base)
    };

    let var_prefix = match variant.to_ascii_lowercase().as_str() {
        "" => "",
        "ab" | "aberrant" => "Aberrant ",
        "bog" | "ocean" | "volcano" | "snow" | "lunar" => "X-",
        "eden" | "rockwell" | "gen2" => "R-",
        "corrupt" | "corrupted" => "Corrupted ",
        "fire" => "Fire ",
        "ice" => "Ice ",
        "poison" => "Poison ",
        "lightning" => "Lightning ",
        _ => "",
    };

    let owned = format!("{var_prefix}{prefix}{core}");
    owned
        .replace('_', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Inputs read from `ShooterGame.pdb`-verified fields on `APrimalDinoCharacter` and
/// `AShooterPlayerController` to classify a pinged dino into one of the 7 status colors.
#[derive(Clone, Copy, Debug, Default)]
pub struct DinoStatusInput<'a> {
    pub targeting_team: i32,
    #[allow(dead_code)]
    pub taming_team_id: i32,
    pub local_tribe_id: i32,
    pub is_allied: bool,
    pub is_sleeping: bool,
    pub torpor_ratio: f32,
    pub is_boss: bool,
    pub is_carnivore: bool,
    pub is_aggroed: bool,
    pub flees_on_attack: bool,
    pub descriptive: &'a str,
    pub class_name: &'a str,
}

/// Classifies a dino into its exact live status (`Tamed`, `Ally`, `Enemy`, `Unconscious`,
/// `Alpha`, `Hostile`, or `Passive`).
pub fn classify_creature_status(input: DinoStatusInput<'_>) -> CreatureKind {
    // 1. Knocked-out / unconscious dinos always highlight violet (wild KO or torpor-KO'd tame).
    if input.is_sleeping && (input.targeting_team < WILD_TEAM_MAX || input.torpor_ratio >= 0.05) {
        return CreatureKind::Unconscious;
    }

    // 2. Tamed creatures: distinguish Tribe vs Ally vs Enemy against the local player's team.
    if input.targeting_team >= WILD_TEAM_MAX {
        if input.local_tribe_id >= WILD_TEAM_MAX {
            if input.targeting_team == input.local_tribe_id {
                return CreatureKind::Tamed;
            }
            if input.is_allied {
                return CreatureKind::Ally;
            }
            return CreatureKind::Enemy;
        }
        return if input.is_allied { CreatureKind::Ally } else { CreatureKind::Tamed };
    }

    // 3. Wild Alpha / Boss creatures (never match normal tameable `Megalodon` / `Megatherium` / etc.).
    let desc_lo = input.descriptive.to_ascii_lowercase();
    if input.is_boss || desc_lo.contains("alpha") || is_alpha_class_name(input.class_name) {
        return CreatureKind::Alpha;
    }

    // 4. Wild Hostile / Carnivore (or any wild creature currently aggroed onto a target).
    if input.is_aggroed || (input.is_carnivore && !input.flees_on_attack) {
        return CreatureKind::Hostile;
    }

    // 5. Wild Passive / Herbivore.
    CreatureKind::Passive
}

/// Convenience wrapper classifying a dino from `TargetingTeam` + species text alone.
#[allow(dead_code)]
pub fn classify_creature_kind(targeting_team: i32, descriptive: &str, class_name: &str) -> CreatureKind {
    classify_creature_status(DinoStatusInput {
        targeting_team,
        descriptive,
        class_name,
        ..Default::default()
    })
}

/// Candidate dino capsule evaluated by [`pick_crosshair_dino`].
#[derive(Clone, Copy, Debug)]
pub struct DinoRayCandidate {
    pub index: usize,
    pub center: [f32; 3],
    pub bounds: CreatureBounds,
}

/// Exact crosshair ray-vs-vertical-capsule + tight-cone dino picker.
/// Guarantees middle-mouse on ANY dino (tiny Dodos/Compys, flyers, or dinos standing near
/// terrain/foliage) selects the intended dino while respecting solid geometry occlusion
/// (`max_dist_cm`).
pub fn pick_crosshair_dino(
    ray_origin: [f32; 3],
    ray_dir: [f32; 3],
    max_dist_cm: f32,
    candidates: &[DinoRayCandidate],
    max_cone_deg: f32,
) -> Option<usize> {
    if !ray_origin.iter().all(|v| v.is_finite()) || !ray_dir.iter().all(|v| v.is_finite()) {
        return None;
    }
    let dir_len = (ray_dir[0] * ray_dir[0] + ray_dir[1] * ray_dir[1] + ray_dir[2] * ray_dir[2]).sqrt();
    if !dir_len.is_finite() || dir_len < 1e-6 {
        return None;
    }
    let d = [ray_dir[0] / dir_len, ray_dir[1] / dir_len, ray_dir[2] / dir_len];
    let cone_limit = max_cone_deg.clamp(0.1, 15.0);

    // Best match tuple: (is_cone_only, primary_metric, along_t, candidate_index).
    // Direct capsule hits (is_cone_only == false) always beat cone-margin hits and rank by
    // frontmost `along_t`; cone-only hits rank by smallest angular separation.
    let mut best: Option<(bool, f32, f32, usize)> = None;

    for cand in candidates {
        if !cand.center.iter().all(|v| v.is_finite()) {
            continue;
        }
        let eff_r = cand.bounds.radius_uu.clamp(40.0, 600.0);
        let seg_half = (cand.bounds.half_height_uu - cand.bounds.radius_uu).clamp(0.0, 500.0);

        let w = [
            ray_origin[0] - cand.center[0],
            ray_origin[1] - cand.center[1],
            ray_origin[2] - cand.center[2],
        ];
        let b = d[2];
        let dot_dw = d[0] * w[0] + d[1] * w[1] + d[2] * w[2];
        let e = w[2];
        let denom = 1.0 - b * b;

        let (t, u) = if denom > 1e-6 {
            let mut u0 = ((e - b * dot_dw) / denom).clamp(-seg_half, seg_half);
            let t0 = (u0 * b - dot_dw).max(0.0);
            if t0 <= 0.0 {
                u0 = e.clamp(-seg_half, seg_half);
            }
            (t0, u0)
        } else {
            // Ray nearly vertical: test bottom & top capsule endpoints and keep the closer forward one.
            let mut best_end = (0.0f32, 0.0f32, f32::INFINITY);
            for u_try in [-seg_half, seg_half] {
                let t_try = (u_try * b - dot_dw).max(0.0);
                let dx = w[0] + t_try * d[0];
                let dy = w[1] + t_try * d[1];
                let dz = w[2] + t_try * d[2] - u_try;
                let dist_sq = dx * dx + dy * dy + dz * dz;
                if t_try > 10.0 && dist_sq < best_end.2 {
                    best_end = (t_try, u_try, dist_sq);
                }
            }
            (best_end.0, best_end.1)
        };

        if !t.is_finite() || t <= 10.0 {
            continue;
        }
        // Respect world/ground hit occlusion while still allowing dinos standing right on the
        // ground surface where the terrain trace terminated slightly behind their capsule center.
        if t > max_dist_cm + eff_r.max(120.0) {
            continue;
        }

        let rx = w[0] + t * d[0];
        let ry = w[1] + t * d[1];
        let rz = w[2] + t * d[2] - u;
        let perp_dist = (rx * rx + ry * ry + rz * rz).sqrt();
        if !perp_dist.is_finite() {
            continue;
        }

        let direct = perp_dist <= eff_r * 1.15;
        let surface_gap = (perp_dist - eff_r).max(0.0);
        let surface_angle_deg = surface_gap.atan2(t).to_degrees();
        let center_angle_deg = perp_dist.atan2(t).to_degrees();

        if !direct && (surface_angle_deg > cone_limit || center_angle_deg > 20.0) {
            continue;
        }

        let entry = if direct {
            (false, t, t, cand.index)
        } else {
            (true, surface_angle_deg, t, cand.index)
        };
        let is_better = match best {
            None => true,
            Some(cur) => match (entry.0, cur.0) {
                (false, true) => true,
                (true, false) => false,
                _ => {
                    entry.1 < cur.1 - 1e-4
                        || ((entry.1 - cur.1).abs() <= 1e-4 && entry.2 < cur.2)
                }
            },
        };
        if is_better {
            best = Some(entry);
        }
    }

    best.map(|(_, _, _, idx)| idx)
}

/// Builds a concise creature display name (preferring `DescriptiveName`, appending species when a
/// tamed dino has a custom nickname).
pub fn format_creature_display(
    tamed_name: &str,
    descriptive: &str,
    name_tag: &str,
    class_name: &str,
) -> String {
    let species = [descriptive.trim(), name_tag.trim()]
        .into_iter()
        .find(|s| !s.is_empty() && !s.eq_ignore_ascii_case("none"))
        .map(str::to_string)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let cleaned = clean_species_name(class_name);
            (!cleaned.is_empty()).then_some(cleaned)
        })
        .unwrap_or_else(|| "Creature".into());
    let tamed = tamed_name.trim();
    if !tamed.is_empty() && !tamed.eq_ignore_ascii_case(&species) {
        format!("{tamed} ({species})")
    } else {
        species
    }
}

/// Updates a tracked ping's world position from a live actor location when finite.
pub fn apply_live_creature_position(ping: &mut Ping, live_pos: Option<[f32; 3]>) -> bool {
    if let Some(pos) = live_pos.filter(|p| p.iter().all(|v| v.is_finite())) {
        ping.pos = pos;
        true
    } else {
        false
    }
}

/// Projected screen-space bounding box for subtle ARK-native target corner brackets.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CreatureBracket {
    pub cx: f32,
    pub cy: f32,
    pub half_w: f32,
    pub half_h: f32,
}

/// Projects a creature's 3D capsule bounds through `ViewProjectionMatrix` into a screen-space
/// corner-bracket box clamped to `[BRACKET_MIN_PX, BRACKET_MAX_PX]` (`22..140 px`) per axis.
pub fn project_creature_bracket(
    world_center: [f32; 3],
    bounds: CreatureBounds,
    vp: &[[f32; 4]; 4],
    clip_x: f32,
    clip_y: f32,
) -> Option<CreatureBracket> {
    if clip_x < 64.0 || clip_y < 64.0 || !world_center.iter().all(|v| v.is_finite()) {
        return None;
    }
    let project_pt = |p: [f32; 3]| -> Option<[f32; 2]> {
        let cx = p[0] * vp[0][0] + p[1] * vp[1][0] + p[2] * vp[2][0] + vp[3][0];
        let cy = p[0] * vp[0][1] + p[1] * vp[1][1] + p[2] * vp[2][1] + vp[3][1];
        let cw = p[0] * vp[0][3] + p[1] * vp[1][3] + p[2] * vp[2][3] + vp[3][3];
        if !cx.is_finite() || !cy.is_finite() || !cw.is_finite() || cw <= 1.0 {
            return None;
        }
        let sx = ((cx / cw) * 0.5 + 0.5) * clip_x;
        let sy = (0.5 - (cy / cw) * 0.5) * clip_y;
        (sx.is_finite() && sy.is_finite()).then_some([sx, sy])
    };

    let [scx, scy] = project_pt(world_center)?;
    let r = bounds.radius_uu.clamp(25.0, 600.0);
    let hh = bounds.half_height_uu.clamp(25.0, 600.0);
    let samples = [
        [world_center[0] + r, world_center[1], world_center[2]],
        [world_center[0] - r, world_center[1], world_center[2]],
        [world_center[0], world_center[1] + r, world_center[2]],
        [world_center[0], world_center[1] - r, world_center[2]],
        [world_center[0], world_center[1], world_center[2] + hh],
        [world_center[0], world_center[1], world_center[2] - hh],
    ];
    let mut min_x = scx;
    let mut max_x = scx;
    let mut min_y = scy;
    let mut max_y = scy;
    for s in samples {
        if let Some([px, py]) = project_pt(s) {
            min_x = min_x.min(px);
            max_x = max_x.max(px);
            min_y = min_y.min(py);
            max_y = max_y.max(py);
        }
    }
    let w = (max_x - min_x).clamp(BRACKET_MIN_PX, BRACKET_MAX_PX);
    let h = (max_y - min_y).clamp(BRACKET_MIN_PX, BRACKET_MAX_PX);
    Some(CreatureBracket { cx: scx, cy: scy, half_w: w * 0.5, half_h: h * 0.5 })
}

/// Draws 4 restrained ARK-native L-shaped target corner brackets (hairline `DrawCmd::Line` ONLY —
/// ZERO solid boxes, ZERO `CircleGlow`).
fn draw_corner_brackets(list: &mut DrawList, b: CreatureBracket, col: Color, shadow: Color) {
    let arm = (b.half_w.min(b.half_h) * 0.48).clamp(5.0, 16.0);
    let x0 = b.cx - b.half_w;
    let x1 = b.cx + b.half_w;
    let y0 = b.cy - b.half_h;
    let y1 = b.cy + b.half_h;
    let segs = [
        // Top-left
        (x0, y0, x0 + arm, y0),
        (x0, y0, x0, y0 + arm),
        // Top-right
        (x1, y0, x1 - arm, y0),
        (x1, y0, x1, y0 + arm),
        // Bottom-left
        (x0, y1, x0 + arm, y1),
        (x0, y1, x0, y1 - arm),
        // Bottom-right
        (x1, y1, x1 - arm, y1),
        (x1, y1, x1, y1 - arm),
    ];
    for &(ax, ay, bx, by) in &segs {
        list.draw_line(ax + 1.0, ay + 1.0, bx + 1.0, by + 1.0, 2.0, shadow);
    }
    for &(ax, ay, bx, by) in &segs {
        list.draw_line(ax, ay, bx, by, 1.6, col);
    }
}

/// Compact distance readout placed beneath the ping chevron (`"48 m"` or `"1.4 km"`).
pub fn format_distance(metres: f32) -> String {
    let m = metres.max(0.0);
    if m >= 1000.0 {
        format!("{:.1} km", m / 1000.0)
    } else {
        format!("{:.0} m", m)
    }
}

/// Computes unit forward vector from UE4 `FRotator(pitch_deg, yaw_deg, roll_deg)`.
pub fn forward_from_rotator(pitch_deg: f32, yaw_deg: f32) -> [f32; 3] {
    let (sp, cp) = pitch_deg.to_radians().sin_cos();
    let (sy, cy) = yaw_deg.to_radians().sin_cos();
    [cp * cy, cp * sy, sp]
}

/// Computes the raytrace end point `max_dist` cm ahead of `start` along `(pitch_deg, yaw_deg)`.
pub fn trace_end(start: [f32; 3], pitch_deg: f32, yaw_deg: f32, max_dist: f32) -> [f32; 3] {
    let f = forward_from_rotator(pitch_deg, yaw_deg);
    [start[0] + f[0] * max_dist, start[1] + f[1] * max_dist, start[2] + f[2] * max_dist]
}

/// Deduplicates non-null actors to ignore during the crosshair ping trace so neither the
/// survivor nor a ridden mount/flyer intercepts the player's own ping ray.
/// Deduplicates non-null actor addresses ignored by the crosshair raytrace (possessed pawn,
/// survivor, driven mount, shoulder pet, and passenger attach-parent mount/seat).
pub fn collect_trace_ignore_list(actors: &[usize]) -> Vec<usize> {
    let mut out = Vec::with_capacity(actors.len());
    for &a in actors {
        if a >= 0x10000 && !out.contains(&a) {
            out.push(a);
        }
    }
    out
}

/// Chooses the final ping world coordinate: uses the raytrace hit when present, and falls back
/// to `player_pos` ONLY when aiming at empty sky with no hit.
pub fn resolve_ping_position(
    trace_hit: Option<[f32; 3]>,
    player_pos: Option<[f32; 3]>,
) -> Option<([f32; 3], bool)> {
    if let Some(p) = trace_hit.filter(|p| p.iter().all(|v| v.is_finite())) {
        return Some((p, true));
    }
    player_pos.filter(|p| p.iter().all(|v| v.is_finite())).map(|p| (p, false))
}

pub use ark_ui::wheel::gate::{
    ActionBinding, MiddleAction, PingGateState, is_ammo_wheel_blocked, is_ping_blocked,
    key_claimed_by_game_binding, resolve_middle_action, resolve_reload_vk,
};

/// Result of projecting a 3D world point through `FSceneView::ViewProjectionMatrix`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ProjectedPing {
    OnScreen { x: f32, y: f32 },
    OffScreenEdge { x: f32, y: f32, angle_rad: f32 },
}

/// Frustum-safe projection using `ViewProjectionMatrix`, preventing the near-plane `±155,000 px`
/// coordinate blowup (`w <= 1.0`) and cleanly clamping off-screen or behind-camera pings onto
/// an inner viewport border with an accurate turn direction angle.
pub fn project_world_point(
    world: [f32; 3],
    vp: &[[f32; 4]; 4],
    clip_x: f32,
    clip_y: f32,
    edge_margin: f32,
) -> Option<ProjectedPing> {
    if clip_x < 64.0 || clip_y < 64.0 || !world.iter().all(|v| v.is_finite()) {
        return None;
    }
    let [x, y, z] = world;
    let cx = x * vp[0][0] + y * vp[1][0] + z * vp[2][0] + vp[3][0];
    let cy = x * vp[0][1] + y * vp[1][1] + z * vp[2][1] + vp[3][1];
    let cw = x * vp[0][3] + y * vp[1][3] + z * vp[2][3] + vp[3][3];
    if !cx.is_finite() || !cy.is_finite() || !cw.is_finite() {
        return None;
    }

    let margin = edge_margin.clamp(16.0, (clip_x.min(clip_y) * 0.4).max(16.0));
    let half_w = clip_x * 0.5;
    let half_h = clip_y * 0.5;

    if cw > 1.0 {
        let ndc_x = cx / cw;
        let ndc_y = cy / cw;
        let sx = (ndc_x * 0.5 + 0.5) * clip_x;
        let sy = (0.5 - ndc_y * 0.5) * clip_y;
        if sx >= margin && sx <= clip_x - margin && sy >= margin && sy <= clip_y - margin {
            return Some(ProjectedPing::OnScreen { x: sx, y: sy });
        }
    }

    // Off-screen or behind camera (`cw <= 1.0`): project direction from screen center onto edge box.
    let (mut dx, mut dy) = if cw > 0.01 {
        (cx / cw, -(cy / cw))
    } else {
        // Invert direction when behind the camera plane so the edge chevron points the turn direction.
        (-cx, cy)
    };
    let len = (dx * dx + dy * dy).sqrt();
    if !len.is_finite() || len < 1e-5 {
        dx = 0.0;
        dy = 1.0;
    } else {
        dx /= len;
        dy /= len;
    }

    let max_x = (half_w - margin).max(1.0);
    let max_y = (half_h - margin).max(1.0);
    let tx = if dx.abs() > 1e-5 { max_x / dx.abs() } else { f32::INFINITY };
    let ty = if dy.abs() > 1e-5 { max_y / dy.abs() } else { f32::INFINITY };
    let t = tx.min(ty);
    let ex = (half_w + dx * t).clamp(margin, clip_x - margin);
    let ey = (half_h + dy * t).clamp(margin, clip_y - margin);
    Some(ProjectedPing::OffScreenEdge { x: ex, y: ey, angle_rad: dy.atan2(dx) })
}

type GetViewPointFn = unsafe extern "system" fn(*const c_void, *mut [f32; 3], *mut [f32; 3]);
type GetWorldFn = unsafe extern "system" fn(*const c_void) -> *mut c_void;
type LineTraceFn = unsafe extern "system" fn(
    *const c_void,
    *mut u8,
    *const [f32; 3],
    *const [f32; 3],
    i32,
    *const u8,
    *const c_void,
    u8,
    f32,
) -> bool;
type QueryParamsCtorFn = unsafe extern "system" fn(*mut u8, u64, bool, *const c_void) -> *mut u8;
type QueryParamsAddFn = unsafe extern "system" fn(*mut u8, *const c_void);
type QueryParamsDtorFn = unsafe extern "system" fn(*mut u8);
type WeakPtrGetFn = unsafe extern "system" fn(*const c_void) -> *mut c_void;
type WeakPtrAssignFn = unsafe extern "system" fn(*mut [i32; 2], *const c_void);
type GetShooterHudFn = unsafe extern "system" fn(*const c_void) -> *mut c_void;
type HitGetActorFn = unsafe extern "system" fn(*const u8) -> *mut c_void;
type CompGetOwnerFn = unsafe extern "system" fn(*const c_void) -> *mut c_void;
type StaticClassFn = unsafe extern "system" fn() -> *mut c_void;
type IsAFn = unsafe extern "system" fn(*const c_void, *const c_void) -> bool;
type IsChildOfFn = unsafe extern "system" fn(*const c_void, *const c_void) -> bool;
type IsInTribeFn = unsafe extern "system" fn(*mut c_void) -> bool;
type IsTribeAlliedFn = unsafe extern "system" fn(*const c_void, u32) -> bool;
type SetRenderCustomDepthFn = unsafe extern "system" fn(*mut c_void, bool);
type SetCustomDepthStencilFn = unsafe extern "system" fn(*mut c_void, i32);
type NameToStringFn = unsafe extern "system" fn(*const u8, *mut FString);
type FreeFn = unsafe extern "system" fn(*mut c_void);
type GetAllActorsFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut TArray<*mut c_void>);

struct TraceFns {
    get_view_point: GetViewPointFn,
    get_world: GetWorldFn,
    line_trace: LineTraceFn,
    params_ctor: QueryParamsCtorFn,
    params_add: QueryParamsAddFn,
    params_dtor: QueryParamsDtorFn,
    default_response: *const c_void,
    weak_get: Option<WeakPtrGetFn>,
    weak_assign: Option<WeakPtrAssignFn>,
    get_shooter_hud: Option<GetShooterHudFn>,
    hit_get_actor: Option<HitGetActorFn>,
    comp_get_owner: Option<CompGetOwnerFn>,
    dino_class: Option<StaticClassFn>,
    dino_ai_class: Option<StaticClassFn>,
    is_a: Option<IsAFn>,
    is_child_of: Option<IsChildOfFn>,
    is_in_tribe: Option<IsInTribeFn>,
    is_tribe_allied: Option<IsTribeAlliedFn>,
    set_render_custom_depth: Option<SetRenderCustomDepthFn>,
    set_custom_depth_stencil: Option<SetCustomDepthStencilFn>,
    name_to_string: Option<NameToStringFn>,
    free: Option<FreeFn>,
    get_all_actors: Option<GetAllActorsFn>,
}
unsafe impl Send for TraceFns {}
unsafe impl Sync for TraceFns {}

static FNS: OnceLock<TraceFns> = OnceLock::new();

struct LivePingEntry {
    ping: Ping,
    creature: Option<CreatureTag>,
    bounds: CreatureBounds,
    bounds_loaded: bool,
    born: Instant,
    /// True while this entry is an uncommitted press-down preview (hidden when the wheel opens,
    /// dropped silently if the player picks a whistle or cancels).
    is_preview: bool,
    preview_suppressed: bool,
    /// Exact `FWeakObjectPtr` (`[ObjectIndex, ObjectSerialNumber]`) to the live replicated dino,
    /// enabling O(1) 60–144 Hz following with zero `GetAllActorsOfClass` scans per frame.
    weak_actor: Option<[i32; 2]>,
    next_resolve_at: Option<Instant>,
    resolve_attempts: u8,
    /// Local click-to-screen timing metadata (used once on first draw).
    press_at: Option<Instant>,
    trace_us: u64,
    trace_source: &'static str,
    local_drawn_logged: bool,
}

struct State {
    pings: Vec<LivePingEntry>,
    /// Weak pointers (`[ObjectIndex, ObjectSerialNumber]`) to `USkeletalMeshComponent`s we enabled
    /// CustomDepth on, so we cleanly restore `SetRenderCustomDepth(false)` on expiry/replace/hot-swap.
    outlined_meshes: Vec<[i32; 2]>,
    /// Monotonic local ID counter (`LOCAL_PING_ID_BIT | seq`).
    local_seq: u32,
    /// FIFO queue of sent optimistic local pings awaiting the server's `pinged` echo.
    in_flight: VecDeque<LocalPingCommit>,
    /// Active server ID bound to our own latest ping (if echoed).
    own_server_id: Option<u32>,
    /// Cached local player identity for matching server echoes with zero wire change.
    local_ps_ptr: usize,
    local_steam64: u64,
    local_name: String,
    key_down: bool,
    queued_map_pings: Vec<[f32; 3]>,
    taming_rates: TamingRates,
}

static STATE: Mutex<State> = Mutex::new(State {
    pings: Vec::new(),
    outlined_meshes: Vec::new(),
    local_seq: 0,
    in_flight: VecDeque::new(),
    own_server_id: None,
    local_ps_ptr: 0,
    local_steam64: 0,
    local_name: String::new(),
    key_down: false,
    queued_map_pings: Vec::new(),
    taming_rates: TamingRates {
        taming_speed: 1.0,
        dino_food_drain: 1.0,
        wild_food_drain: 1.0,
        wild_torpor_drain: 1.0,
    },
});

struct ActionMappingsCache {
    pi_ptr: usize,
    data_ptr: usize,
    num: i32,
    fetched_at: Instant,
    bindings: Vec<ActionBinding>,
}

struct FrameGateCache {
    frame: u32,
    pc: usize,
    key_vk: i32,
    gate: PingGateState,
}

struct HotbarCache {
    pc: usize,
    inv_ptr: usize,
    slot_ptrs: [usize; 10],
    fetched_at: Instant,
    weapons: Vec<HotbarWeapon>,
}

static ACTION_MAPPINGS_CACHE: Mutex<Option<ActionMappingsCache>> = Mutex::new(None);
static FRAME_GATE_CACHE: Mutex<Option<FrameGateCache>> = Mutex::new(None);
static HOTBAR_CACHE: Mutex<Option<HotbarCache>> = Mutex::new(None);
static BENCH_TRIGGER: AtomicBool = AtomicBool::new(false);
static LAST_DRAWN_ID: AtomicU32 = AtomicU32::new(0);
static LOGGED_DRAWN_IDS: Mutex<Vec<u64>> = Mutex::new(Vec::new());
static HUD_FRAMES_UNPROJECTED: AtomicU32 = AtomicU32::new(0);
static BENCH_SENT_AT: Mutex<Option<Instant>> = Mutex::new(None);
static PING_RECEIVED_AT: Mutex<Option<(u32, Instant)>> = Mutex::new(None);

const MAX_LOGGED_DRAWN_IDS: usize = 64;

/// Records `id` in the bounded ring of already-logged drawn pings and returns `true`
/// ONLY the first time `id` is seen, preventing multi-ping per-frame log/telemetry spam.
fn mark_ping_logged_once(seen: &mut Vec<u64>, id: u64) -> bool {
    if seen.contains(&id) {
        return false;
    }
    if seen.len() >= MAX_LOGGED_DRAWN_IDS {
        seen.remove(0);
    }
    seen.push(id);
    true
}

fn ping_was_logged_drawn(id: u32) -> bool {
    if LAST_DRAWN_ID.load(Relaxed) == id {
        return true;
    }
    LOGGED_DRAWN_IDS
        .try_lock()
        .is_ok_and(|seen| seen.contains(&u64::from(id)))
}

/// Queues a single ping from a bench script (`ping` step).
pub fn request_bench_ping() {
    BENCH_TRIGGER.store(true, Relaxed);
}

/// Queues a world-coordinate ping clicked inside the interactive full map.
pub fn queue_world_ping(pos: [f32; 3]) {
    if pos.iter().all(|v| v.is_finite()) {
        if let Ok(mut st) = STATE.lock() {
            st.queued_map_pings.push(pos);
        }
    }
}

/// Snapshot of active non-expired pings for rendering on the minimap and full map
/// (creature pings already carry their live 60–144 Hz actor world coordinates).
pub fn active_pings() -> Vec<ActivePing> {
    let Ok(st) = STATE.try_lock() else {
        return Vec::new();
    };
    st.pings
        .iter()
        .filter_map(|e| {
            if e.preview_suppressed {
                return None;
            }
            let age = e.born.elapsed().as_secs_f32();
            (age <= e.ping.duration_s).then(|| ActivePing { ping: e.ping.clone(), age_s: age })
        })
        .collect()
}

/// Looks up optional `(label, kind)` metadata for a creature ping ID (used by minimap & full map).
pub fn creature_summary(ping_id: u32) -> Option<(String, CreatureKind)> {
    let st = STATE.try_lock().ok()?;
    st.pings
        .iter()
        .find(|e| e.ping.id == ping_id && !e.preview_suppressed)
        .and_then(|e| e.creature.as_ref().map(|c| (c.label.clone(), c.kind)))
}

fn active_render_pings() -> Vec<RenderPing> {
    let Ok(st) = STATE.try_lock() else {
        return Vec::new();
    };
    let mut out: Vec<RenderPing> = st
        .pings
        .iter()
        .filter_map(|e| {
            if e.preview_suppressed {
                return None;
            }
            let age = e.born.elapsed().as_secs_f32();
            (age <= e.ping.duration_s).then(|| RenderPing {
                active: ActivePing { ping: e.ping.clone(), age_s: age },
                creature: e.creature.clone(),
                bounds: e.bounds,
            })
        })
        .collect();
    select_visible_pings(&mut out, MAX_VISIBLE_PINGS);
    out
}

/// Resolves the PDB symbols needed for crosshair world & creature raytracing.
/// HUD drawing itself is owned by `crate::hud::install()`.
pub fn install() {
    let req = [
        SYM_GET_VIEW_POINT,
        SYM_GET_WORLD,
        SYM_LINE_TRACE,
        SYM_QUERY_PARAMS_CTOR,
        SYM_QUERY_PARAMS_ADD,
        SYM_QUERY_PARAMS_DTOR,
        SYM_DEFAULT_RESPONSE,
    ];
    let got: Vec<Option<usize>> = req.iter().map(|n| sym(n)).collect();
    if let Some(i) = got.iter().position(Option::is_none) {
        crate::log(&format!("pings: trace symbol missing: {}", req[i]));
        return;
    }
    let a: Vec<usize> = got.into_iter().map(Option::unwrap).collect();
    let _ = FNS.set(unsafe {
        TraceFns {
            get_view_point: std::mem::transmute(a[0]),
            get_world: std::mem::transmute(a[1]),
            line_trace: std::mem::transmute(a[2]),
            params_ctor: std::mem::transmute(a[3]),
            params_add: std::mem::transmute(a[4]),
            params_dtor: std::mem::transmute(a[5]),
            default_response: a[6] as *const c_void,
            weak_get: sym(SYM_WEAK_PTR_GET).map(|p| std::mem::transmute(p)),
            weak_assign: sym(SYM_WEAK_PTR_ASSIGN).map(|p| std::mem::transmute(p)),
            get_shooter_hud: sym(SYM_GET_SHOOTER_HUD).map(|p| std::mem::transmute(p)),
            hit_get_actor: sym(SYM_HIT_GET_ACTOR).map(|p| std::mem::transmute(p)),
            comp_get_owner: sym(SYM_COMP_GET_OWNER).map(|p| std::mem::transmute(p)),
            dino_class: sym(SYM_DINO_CLASS).map(|p| std::mem::transmute(p)),
            dino_ai_class: sym(SYM_DINO_AI_CLASS).map(|p| std::mem::transmute(p)),
            is_a: sym(SYM_IS_A).map(|p| std::mem::transmute(p)),
            is_child_of: sym(SYM_IS_CHILD_OF).map(|p| std::mem::transmute(p)),
            is_in_tribe: sym(SYM_IS_IN_TRIBE).map(|p| std::mem::transmute(p)),
            is_tribe_allied: sym(SYM_IS_TRIBE_ALLIED).map(|p| std::mem::transmute(p)),
            set_render_custom_depth: sym(SYM_SET_RENDER_CUSTOM_DEPTH).map(|p| std::mem::transmute(p)),
            set_custom_depth_stencil: sym(SYM_SET_CUSTOM_DEPTH_STENCIL).map(|p| std::mem::transmute(p)),
            name_to_string: sym(SYM_NAME_TO_STRING).map(|p| std::mem::transmute(p)),
            free: sym(SYM_FREE).map(|p| std::mem::transmute(p)),
            get_all_actors: sym(SYM_GET_ALL_ACTORS).map(|p| std::mem::transmute(p)),
        }
    });
    crate::log("pings: crosshair Weapon/PawnMesh/capsule dino detection + status-colored 3D CustomDepth & HUD brackets ready");
}

/// Converts `"Lv 145 Rex"` into `"Rex  Lv 145"` for crisp taming card headers while preserving
/// custom labels that do not begin with `"Lv "`.
pub fn format_card_title(label: &str) -> String {
    let trimmed = label.trim();
    if let Some(rest) = trimmed.strip_prefix("Lv ") {
        if let Some((lv, species)) = rest.split_once(' ') {
            if !lv.is_empty() && lv.bytes().all(|b| b.is_ascii_digit()) && !species.trim().is_empty() {
                return format!("{}  Lv {lv}", species.trim());
            }
        }
    }
    if trimmed.is_empty() {
        "Creature".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Extracts `(level, species_display)` from a ping label such as `"Lv 145 Tek Rex"`.
fn parse_label_level_and_species(label: &str) -> (u32, &str) {
    let trimmed = label.trim();
    if let Some(rest) = trimmed.strip_prefix("Lv ")
        && let Some((lv_s, species)) = rest.split_once(' ')
        && let Ok(lv) = lv_s.parse::<u32>()
    {
        return (lv, species.trim());
    }
    (0, trimmed)
}

/// Replaces the `"Lv <N>"` prefix in `label` if the creature's live level changed (e.g. post-tame).
fn update_label_level(label: &mut String, live_level: u32) {
    if live_level == 0 {
        return;
    }
    if let Some(rest) = label.strip_prefix("Lv ") {
        if let Some((old_lv, species)) = rest.split_once(' ') {
            if old_lv.bytes().all(|b| b.is_ascii_digit()) && old_lv.parse::<u32>().ok() != Some(live_level) {
                *label = format!("Lv {live_level} {species}");
            }
        }
    }
}

/// Positions the compact dino taming card cleanly to the right of the dino's corner brackets
/// (or neatly above when near the right viewport edge) so it NEVER covers the dino body or crosshair.
pub fn layout_taming_card(
    bracket: CreatureBracket,
    card_w: f32,
    card_h: f32,
    clip_x: f32,
    clip_y: f32,
) -> (f32, f32) {
    let margin = 12.0;
    let right_x = bracket.cx + bracket.half_w + 10.0;
    if right_x + card_w + margin <= clip_x {
        let y = (bracket.cy - card_h * 0.5).clamp(margin, (clip_y - card_h - margin).max(margin));
        (right_x, y)
    } else {
        let x = (bracket.cx - card_w * 0.5).clamp(margin, (clip_x - card_w - margin).max(margin));
        let above_y = bracket.cy - bracket.half_h - card_h - 24.0;
        let y = if above_y >= margin {
            above_y
        } else {
            (bracket.cy + bracket.half_h + 10.0).min((clip_y - card_h - margin).max(margin))
        };
        (x, y)
    }
}

/// Builds the card beside a pinged dino (`ark_ui::tame_card`) from what the ping and the live
/// actor read say, including knockout shots / passive-tame indicator, captures, and preferred food/kibble.
pub fn creature_card(
    creature: &CreatureTag,
    dist_text: &str,
    accent: Color,
    hotbar: &[HotbarWeapon],
    rates: TamingRates,
) -> Card {
    let wild = matches!(creature.kind, CreatureKind::Hostile | CreatureKind::Passive);
    let holds = || creature.capture.as_ref().map(tame_card::captures).unwrap_or_default();
    let (level, species_display) = parse_label_level_and_species(&creature.label);

    let effective_method = if creature.kind == CreatureKind::Alpha {
        TameMethod::Untameable
    } else if creature.tame_method == TameMethod::Knockout && !creature.tameable {
        TameMethod::Untameable
    } else {
        creature.tame_method
    };

    let row = if creature.kind == CreatureKind::Unconscious {
        Some(Row::Unconscious(if creature.max_torpor > 0.5 {
            format!("UNCONSCIOUS  Torpor {:.0} / {:.0}", creature.cur_torpor.max(0.0), creature.max_torpor)
        } else {
            "UNCONSCIOUS".to_string()
        }))
    } else if wild {
        match effective_method {
            TameMethod::Knockout => Some(Row::Tranq {
                shots: tame_card::tranq_shots(creature.cur_torpor, creature.max_torpor, hotbar),
                captures: holds(),
            }),
            TameMethod::Passive => Some(Row::Passive { captures: holds() }),
            TameMethod::Special => Some(Row::Special { captures: holds() }),
            TameMethod::Untameable => Some(Row::Untameable { captures: holds() }),
        }
    } else if creature.kind == CreatureKind::Alpha {
        Some(Row::Untameable { captures: holds() })
    } else {
        None
    };

    let show_food = (creature.kind == CreatureKind::Unconscious && effective_method != TameMethod::Untameable)
        || (wild && matches!(effective_method, TameMethod::Knockout | TameMethod::Passive));
    let tame_line = if show_food {
        let summary = tame_data::estimate_taming(
            &creature.class_name,
            species_display,
            level.max(1),
            creature.is_carnivore,
            creature.max_torpor,
            rates,
        );
        Some(summary.format_line(effective_method == TameMethod::Passive))
    } else {
        None
    };

    let ratio = |cur: f32, max: f32| (max.is_finite() && max > 0.5 && cur.is_finite()).then(|| (cur / max).clamp(0.0, 1.0));
    Card {
        title: format_card_title(&creature.label),
        sex: creature.sex.badge_label().map(|l| (l, creature.sex.badge_color(1.0))),
        chip: creature.kind.card_chip_label(),
        accent,
        dist: dist_text.to_string(),
        row,
        tame_line,
        health: ratio(creature.cur_health, creature.max_health),
        torpor: ratio(creature.cur_torpor, creature.max_torpor),
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_creature_taming_card(
    list: &mut DrawList,
    bracket: CreatureBracket,
    creature: &CreatureTag,
    dist_text: &str,
    accent: Color,
    fade: f32,
    scale: f32,
    hotbar: &[HotbarWeapon],
    rates: TamingRates,
) {
    let card = creature_card(creature, dist_text, accent, hotbar, rates);
    let (w, h) = tame_card::size(list, &card, scale);
    let (x, y) = layout_taming_card(bracket, w, h, list.clip_x, list.clip_y);
    tame_card::draw(list, &card, x, y, w, h, fade, scale);
}

/// Pure platform-independent ping renderer emitting `DrawCmd` primitives into `DrawList`
/// (shared identically between live UE4 `AShooterHUD::DrawHUD` and offline tests).
///
/// Batched in two passes so 32 simultaneous ground pings collapse into **1** `FCanvas` geometry
/// batch instead of 32 separate draw calls:
///   - Pass 1: all ground chevrons + creature corner brackets + creature chevrons (all `White` translucent tris).
///   - Pass 2: all text labels, crowded-base-LOD taming cards, and off-screen edge indicators.
pub fn draw_render_pings_to_list(
    list: &mut DrawList,
    pings: &[RenderPing],
    vp: &[[f32; 4]; 4],
    player_pos: Option<[f32; 3]>,
    cfg: &PingSettings,
    hotbar: &[HotbarWeapon],
    rates: TamingRates,
) -> Vec<(Ping, f32, f32, String)> {
    if pings.is_empty() {
        return Vec::new();
    }
    struct Prepared<'a> {
        rp: &'a RenderPing,
        proj: ProjectedPing,
        bracket: Option<CreatureBracket>,
        metres: f32,
        dist_text: String,
        fade: f32,
        fill: Color,
        outline: Color,
        text_col: Color,
        dist_col: Color,
    }
    let scale = cfg.scale.clamp(0.6, 2.0);
    let mut prepared: Vec<Prepared<'_>> = Vec::with_capacity(pings.len());
    let mut creature_dists: Vec<(usize, f32)> = Vec::new();

    for rp in pings {
        let p = &rp.active.ping;
        let age = rp.active.age_s;
        let fade = if p.duration_s - age < 1.5 {
            ((p.duration_s - age) / 1.5).clamp(0.0, 1.0)
        } else {
            1.0
        };
        if fade <= 0.01 {
            continue;
        }
        let Some(proj) = project_world_point(p.pos, vp, list.clip_x, list.clip_y, 38.0) else {
            continue;
        };
        let metres = player_pos.map_or(0.0, |m| {
            ((m[0] - p.pos[0]).powi(2) + (m[1] - p.pos[1]).powi(2) + (m[2] - p.pos[2]).powi(2))
                .sqrt()
                / 100.0
        });
        let dist_text = format_distance(metres);
        let accent_hex = rp
            .creature
            .as_ref()
            .map_or(p.color_hex.as_str(), |c| c.kind.accent_hex());
        let fill = parse_hex_color(accent_hex, 0.94 * fade)
            .unwrap_or_else(|| palette::ACCENT_AMBER.with_alpha(0.94 * fade));
        let outline = palette::OUTLINE_DARK.with_alpha(0.85 * fade);
        let text_col = palette::TEXT_PRIMARY.with_alpha(0.96 * fade);
        let dist_col = palette::TEXT_MUTED.with_alpha(0.92 * fade);
        let bracket = match proj {
            ProjectedPing::OnScreen { x, y } if rp.creature.is_some() => Some(
                project_creature_bracket(p.pos, rp.bounds, vp, list.clip_x, list.clip_y)
                    .unwrap_or(CreatureBracket { cx: x, cy: y, half_w: 18.0, half_h: 18.0 }),
            ),
            _ => None,
        };
        if matches!(proj, ProjectedPing::OnScreen { .. }) && rp.creature.is_some() {
            creature_dists.push((prepared.len(), metres));
        }
        prepared.push(Prepared {
            rp,
            proj,
            bracket,
            metres,
            dist_text,
            fade,
            fill,
            outline,
            text_col,
            dist_col,
        });
    }
    if prepared.is_empty() {
        return Vec::new();
    }

    // Rank on-screen creature pings by distance so crowded bases only render the closest few full cards.
    creature_dists.sort_by(|a, b| a.1.total_cmp(&b.1));
    let total_creatures = creature_dists.len();
    let mut dist_rank = vec![usize::MAX; prepared.len()];
    for (rank, (idx, _)) in creature_dists.iter().enumerate() {
        dist_rank[*idx] = rank;
    }

    list.cmds.reserve(prepared.len() * 6);
    let mut drawn = Vec::with_capacity(prepared.len());

    // Pass 1: all world geometry (corner brackets + chevrons + off-screen edge chevrons) -> ONE Tris batch.
    for pr in &prepared {
        let age = pr.rp.active.age_s;
        match pr.proj {
            ProjectedPing::OnScreen { x, y } => {
                if let Some(bracket) = pr.bracket {
                    draw_corner_brackets(
                        list,
                        bracket,
                        pr.fill.with_alpha(0.88 * pr.fade),
                        Color::hex(0x00080D, 0.62 * pr.fade),
                    );
                    let bob = (age * 3.8).sin().abs() * 2.5 * scale;
                    let top_y = bracket.cy - bracket.half_h;
                    list.draw_ping_arrow(bracket.cx, top_y - 3.0 - bob, 0.78 * scale, pr.fill, pr.outline);
                } else {
                    let bob = (age * 4.5).sin().abs() * 3.5 * scale;
                    list.draw_ping_arrow(x, y - bob, scale, pr.fill, pr.outline);
                }
            }
            ProjectedPing::OffScreenEdge { x, y, angle_rad } => {
                if cfg.show_offscreen_edge {
                    list.draw_chevron(x, y, angle_rad, 9.0 * scale, pr.fill, pr.outline);
                }
            }
        }
    }

    // Pass 2: text labels, knockout/taming cards (LOD-gated when crowded), and off-screen edge captions.
    for (i, pr) in prepared.iter().enumerate() {
        let p = &pr.rp.active.ping;
        let age = pr.rp.active.age_s;
        match pr.proj {
            ProjectedPing::OnScreen { x, y } => {
                if let (Some(creature), Some(bracket)) = (&pr.rp.creature, pr.bracket) {
                    if should_show_full_card(dist_rank[i], total_creatures, pr.metres) {
                        draw_creature_taming_card(
                            list,
                            bracket,
                            creature,
                            &pr.dist_text,
                            pr.fill,
                            pr.fade,
                            scale,
                            hotbar,
                            rates,
                        );
                    } else {
                        let compact = format!("{}  {}", creature.label, pr.dist_text);
                        list.draw_styled_text(
                            bracket.cx,
                            bracket.cy - bracket.half_h - 20.0 * scale,
                            &compact,
                            TextStyle::UiSemiBold,
                            FontKind::Small,
                            0.74 * scale,
                            pr.text_col,
                            TextAlign::Center,
                            true,
                        );
                    }
                    if !p.by.is_empty() {
                        list.draw_styled_text(
                            bracket.cx,
                            bracket.cy + bracket.half_h + 11.0 * scale,
                            &p.by,
                            TextStyle::HudShadowed,
                            FontKind::Small,
                            0.68 * scale,
                            pr.dist_col,
                            TextAlign::Center,
                            true,
                        );
                    }
                    drawn.push((p.clone(), bracket.cx, bracket.cy, pr.dist_text.clone()));
                } else {
                    let bob = (age * 4.5).sin().abs() * 3.5 * scale;
                    let arrow_top_y = y - bob - 24.0 * scale;
                    if !p.by.is_empty() {
                        list.draw_styled_text(
                            x,
                            arrow_top_y - 9.0 * scale,
                            &p.by,
                            TextStyle::UiSemiBold,
                            FontKind::Normal,
                            0.84 * scale,
                            pr.text_col,
                            TextAlign::Center,
                            true,
                        );
                    }
                    list.draw_styled_text(
                        x,
                        y + 13.0 * scale,
                        &pr.dist_text,
                        TextStyle::HudShadowed,
                        FontKind::Small,
                        0.80 * scale,
                        pr.dist_col,
                        TextAlign::Center,
                        true,
                    );
                    drawn.push((p.clone(), x, y, pr.dist_text.clone()));
                }
            }
            ProjectedPing::OffScreenEdge { x, y, .. } => {
                if cfg.show_offscreen_edge {
                    let nudge_x = (list.clip_x * 0.5 - x).signum() * 34.0;
                    let nudge_y = (list.clip_y * 0.5 - y).signum() * 14.0;
                    let lx = (x + nudge_x).clamp(48.0, list.clip_x - 48.0);
                    let ly = (y + nudge_y).clamp(24.0, list.clip_y - 24.0);
                    let edge_lbl = if let Some(creature) = &pr.rp.creature {
                        format!("{}  {}", creature.label, pr.dist_text)
                    } else if p.by.is_empty() {
                        pr.dist_text.clone()
                    } else {
                        format!("{}  {}", p.by, pr.dist_text)
                    };
                    list.draw_styled_text(
                        lx,
                        ly,
                        &edge_lbl,
                        TextStyle::UiSemiBold,
                        FontKind::Small,
                        0.78 * scale,
                        pr.text_col,
                        TextAlign::Center,
                        true,
                    );
                }
                drawn.push((p.clone(), x, y, pr.dist_text.clone()));
            }
        }
    }
    drawn
}

/// Backward-compatible wrapper rendering plain `ActivePing` slices into `DrawList`.
#[allow(dead_code)]
pub fn draw_pings_to_list(
    list: &mut DrawList,
    pings: &[ActivePing],
    vp: &[[f32; 4]; 4],
    player_pos: Option<[f32; 3]>,
    cfg: &PingSettings,
) -> Vec<(Ping, f32, f32, String)> {
    let wrapped: Vec<RenderPing> = pings
        .iter()
        .map(|ap| RenderPing {
            active: ap.clone(),
            creature: None,
            bounds: CreatureBounds::default(),
        })
        .collect();
    draw_render_pings_to_list(list, &wrapped, vp, player_pos, cfg, &[], TamingRates::default())
}

unsafe fn read_actor_bounds(actor: *const c_void) -> CreatureBounds {
    let mut bounds = CreatureBounds::default();
    if (actor as usize) < 0x10000 {
        return bounds;
    }
    let cap: *const c_void = unsafe { read(actor, ACharacter_CapsuleComponent) };
    if (cap as usize) >= 0x10000 {
        let r: f32 = unsafe { read(cap, UCapsuleComponent_CapsuleRadius) };
        let hh: f32 = unsafe { read(cap, UCapsuleComponent_CapsuleHalfHeight) };
        let scale: [f32; 3] = unsafe { read(cap, USceneComponent_RelativeScale3D) };
        let sx = if scale[0].is_finite() { scale[0].abs().clamp(0.1, 10.0) } else { 1.0 };
        let sz = if scale[2].is_finite() { scale[2].abs().clamp(0.1, 10.0) } else { 1.0 };
        if r.is_finite() && r > 1.0 {
            bounds.radius_uu = (r * sx).clamp(25.0, 600.0);
        }
        if hh.is_finite() && hh > 1.0 {
            bounds.half_height_uu = (hh * sz).clamp(25.0, 600.0);
        }
    }
    bounds
}

/// Applies or clears UE4 CustomDepth + status-colored stencil on a dino's `USkeletalMeshComponent`,
/// skipping redundant calls so `MarkForNeededEndOfFrameRecreate` only runs on real state changes.
unsafe fn apply_custom_depth_outline(f: &TraceFns, mesh: *mut c_void, enable: bool, stencil: i32) {
    if (mesh as usize) < 0x10000 {
        return;
    }
    let (Some(set_depth), Some(set_stencil)) = (f.set_render_custom_depth, f.set_custom_depth_stencil) else {
        return;
    };
    let flags: u32 = unsafe { read(mesh, PRIM_COMP_RENDER_CUSTOM_DEPTH_OFF) };
    let cur_on = (flags & PRIM_COMP_RENDER_CUSTOM_DEPTH_MASK) != 0;
    let cur_stencil: i32 = unsafe { read(mesh, PRIM_COMP_CUSTOM_DEPTH_STENCIL_OFF) };
    if enable {
        if cur_stencil != stencil {
            unsafe { set_stencil(mesh, stencil) };
        }
        if !cur_on {
            unsafe { set_depth(mesh, true) };
        }
    } else {
        if cur_on {
            unsafe { set_depth(mesh, false) };
        }
        if cur_stencil != 0 {
            unsafe { set_stencil(mesh, 0) };
        }
    }
}

/// Game-thread 60–144 Hz creature position, bounds, and 3D CustomDepth stencil outline sync:
/// updates EVERY active creature ping straight from the matching live replicated
/// `APrimalDinoCharacter` in `UWorld` (zero work when no creature ping or outline is active,
/// zero cached raw actor pointers across frames).
/// What decides a bola, net or trap hold on `actor` (see `ark_ui::tame_card::captures`).
fn read_capture_facts(actor: *mut c_void, is_boss: bool) -> CaptureFacts {
    use crate::wheel::game::obj;
    let Some(a) = obj(actor as usize) else { return CaptureFacts::default() };
    let bit = |off: usize, mask: u32| a.read_at::<u8>(off).is_some_and(|b| u32::from(b) & mask != 0);
    let finite = |v: Option<f32>| v.filter(|v| v.is_finite()).unwrap_or(0.0);
    let movement = a.read_at::<usize>(ACharacter_CharacterMovement).and_then(obj);
    CaptureFacts {
        drag_weight: finite(a.read_at(APrimalCharacter_DragWeight)),
        movement_mass: finite(movement.and_then(|m| m.read_at(UCharacterMovementComponent_Mass))),
        is_boss,
        prevents_all_buffs: bit(APrimalCharacter_bPreventAllBuffs, APrimalCharacter_bPreventAllBuffs_MASK),
        ignores_traps: bit(APrimalCharacter_bIgnoreAllImmobilizationTraps, APrimalCharacter_bIgnoreAllImmobilizationTraps_MASK)
            || bit(APrimalCharacter_bPreventImmobilization, APrimalCharacter_bPreventImmobilization_MASK),
    }
}

/// Reads `(cur_torpor, max_torpor, cur_health, max_health)` from replicated fields on `actor`,
/// falling back to `MyCharacterStatusComponent::CurrentStatusValues` / `MaxStatusValues`
/// (index 0 = Health, index 2 = Torpidity) when replicated values are 0 or unpopulated.
unsafe fn read_torpor_and_health(actor: *const c_void, status: *const c_void) -> (f32, f32, f32, f32) {
    let mut cur_torpor: f32 = unsafe { read(actor, APRIMAL_CHAR_REP_TORPOR_OFF) };
    let mut max_torpor: f32 = unsafe { read(actor, APRIMAL_CHAR_REP_MAX_TORPOR_OFF) };
    let mut cur_health: f32 = unsafe { read(actor, APrimalCharacter_ReplicatedCurrentHealth) };
    let mut max_health: f32 = unsafe { read(actor, APrimalCharacter_ReplicatedMaxHealth) };
    if GamePtr::<c_void>::from_ptr(status).is_some() {
        let need_torpor = !max_torpor.is_finite() || max_torpor <= 0.5;
        let need_health = !max_health.is_finite() || max_health <= 0.5;
        if need_torpor || need_health {
            let max_vals: [f32; 12] = unsafe { read(status, UPrimalCharacterStatusComponent_MaxStatusValues) };
            let cur_vals: [f32; 12] = unsafe { read(status, UPrimalCharacterStatusComponent_CurrentStatusValues) };
            if need_torpor && max_vals[2].is_finite() && max_vals[2] > 0.5 {
                max_torpor = max_vals[2];
                if (!cur_torpor.is_finite() || cur_torpor <= 0.0) && cur_vals[2].is_finite() && cur_vals[2] >= 0.0 {
                    cur_torpor = cur_vals[2];
                }
            }
            if need_health && max_vals[0].is_finite() && max_vals[0] > 0.5 {
                max_health = max_vals[0];
                if (!cur_health.is_finite() || cur_health <= 0.0) && cur_vals[0].is_finite() && cur_vals[0] >= 0.0 {
                    cur_health = cur_vals[0];
                }
            }
        }
    }
    let clean = |v: f32| if v.is_finite() && v > 0.0 { v } else { 0.0 };
    (clean(cur_torpor), clean(max_torpor), clean(cur_health), clean(max_health))
}

/// `EPrimalItemStat::WeaponDamagePercent`, the stat `AShooterWeapon::GetWeaponDamageMultiplier`
/// asks `UPrimalItem::GetItemStatModifier` for.
const ITEM_STAT_WEAPON_DAMAGE: i32 = 3;
/// Hotbar slots (`UPrimalInventoryComponent::ItemSlots`, keys 1..0).
const HOTBAR_SLOTS: i32 = 10;
type ItemStatModifierFn = unsafe extern "system" fn(*mut c_void, i32) -> f32;

/// The bows, crossbows and longnecks on the local player's hotbar, with their damage multiplier
/// and quality (game thread). Cached for `HOTBAR_CACHE_TTL_MS` or until any hotbar slot pointer changes
/// so creature pings never call `FName::ToString` + `FMemory::Free` 10× per frame.
unsafe fn hotbar_tranq_weapons(f: &TraceFns, pc: *mut c_void) -> Vec<HotbarWeapon> {
    use crate::wheel::game::{class_of, obj, player_character, read_tarray};
    let Some(inv) = player_character(pc)
        .and_then(|ch| ch.read_at::<usize>(AShooterCharacter_MyInventoryComponent))
        .and_then(obj)
    else {
        return Vec::new();
    };
    let Some((data, num)) = read_tarray(inv, UPrimalInventoryComponent_ItemSlots, HOTBAR_SLOTS) else {
        return Vec::new();
    };
    let mut slot_ptrs = [0usize; 10];
    for (i, slot) in slot_ptrs.iter_mut().take((num as usize).min(10)).enumerate() {
        *slot = obj(data + i * 8).and_then(|p| p.read_at::<usize>(0)).unwrap_or(0);
    }
    let now = Instant::now();
    if let Ok(cache) = HOTBAR_CACHE.try_lock()
        && let Some(c) = cache.as_ref()
        && c.pc == (pc as usize)
        && c.inv_ptr == inv.addr()
        && c.slot_ptrs == slot_ptrs
        && now.saturating_duration_since(c.fetched_at).as_millis() as u64 <= HOTBAR_CACHE_TTL_MS
    {
        return c.weapons.clone();
    }
    let mut out = Vec::new();
    for &item_addr in slot_ptrs.iter().take((num as usize).min(10)) {
        let Some(item) = obj(item_addr) else {
            continue;
        };
        let Some(class) = obj(class_of(item)) else { continue };
        let Some(fname) = GamePtr::<u8>::new(class.addr() + UObjectBase_Name) else { continue };
        let name = unsafe { read_fname(f, fname.as_ptr()) };
        let Some(weapon) = TranqWeapon::from_item_class(&name) else { continue };
        let Some(stat) = item
            .vcall::<usize>(crate::game::slot::UPrimalItem_GetItemStatModifier * 8)
            .and_then(GameFn::<ItemStatModifierFn>::from_addr)
            .map(GameFn::as_fn)
        else {
            continue;
        };
        let damage_mult = unsafe { stat(item.as_mut_ptr().cast(), ITEM_STAT_WEAPON_DAMAGE) };
        let quality = item.read_at::<u8>(UPrimalItem_ItemQualityIndex).unwrap_or(0);
        out.push(HotbarWeapon { weapon, damage_mult, quality });
    }
    if let Ok(mut cache) = HOTBAR_CACHE.try_lock() {
        *cache = Some(HotbarCache {
            pc: pc as usize,
            inv_ptr: inv.addr(),
            slot_ptrs,
            fetched_at: now,
            weapons: out.clone(),
        });
    }
    out
}

/// One-shot lookup returning the `FWeakObjectPtr` (`[ObjectIndex, ObjectSerialNumber]`) of a
/// live dino matching `(dino_id1, dino_id2)` (or closest alive within 6.5 m if IDs are 0).
/// Only called once when a *remote* creature ping arrives (or on exponential backoff when out of
/// replication range) — NEVER on every frame!
unsafe fn resolve_dino_weak_ptr(
    f: &TraceFns,
    world: *mut c_void,
    dino_id1: u32,
    dino_id2: u32,
    hint_pos: [f32; 3],
) -> Option<[i32; 2]> {
    let (Some(dino_cls_fn), Some(get_all), Some(free_fn), Some(wa)) =
        (f.dino_class, f.get_all_actors, f.free, f.weak_assign)
    else {
        return None;
    };
    let cls = unsafe { dino_cls_fn() };
    if (cls as usize) < 0x10000 {
        return None;
    }
    let mut arr = TArray::<*mut c_void>::empty();
    unsafe { get_all(world, cls, &mut arr) };
    let mut picked: Option<(f32, *mut c_void)> = None;
    if (arr.data as usize) >= 0x10000 && arr.num > 0 && arr.num <= 4096 {
        let want_ids = dino_id1 != 0 || dino_id2 != 0;
        for i in 0..arr.num as usize {
            let actor = unsafe { *arr.data.add(i) };
            if (actor as usize) < 0x10000 {
                continue;
            }
            if want_ids {
                let id1 = unsafe { read::<i32>(actor, APrimalDinoCharacter_DinoID1) } as u32;
                let id2 = unsafe { read::<i32>(actor, APrimalDinoCharacter_DinoID2) } as u32;
                if id1 == dino_id1 && id2 == dino_id2 {
                    picked = Some((0.0, actor));
                    break;
                }
            } else {
                let dead = (unsafe { read::<u8>(actor, APRIMAL_CHAR_B_IS_DEAD_OFF) } & APRIMAL_CHAR_B_IS_DEAD_MASK) != 0;
                if dead {
                    continue;
                }
                if let Some(pos) = actor_location(actor).filter(|p| p.iter().all(|v| v.is_finite())) {
                    let d2 = (pos[0] - hint_pos[0]).powi(2)
                        + (pos[1] - hint_pos[1]).powi(2)
                        + (pos[2] - hint_pos[2]).powi(2);
                    if d2 <= 650.0 * 650.0 && picked.is_none_or(|(bd, _)| d2 < bd) {
                        picked = Some((d2, actor));
                    }
                }
            }
        }
    }
    if (arr.data as usize) >= 0x10000 {
        unsafe { free_fn(arr.data.cast()) };
    }
    let (_, actor) = picked?;
    let mut weak = [-1i32, 0i32];
    unsafe { wa(&mut weak, actor) };
    (weak[0] >= 0).then_some(weak)
}

/// Where this client's ping of dino `key` marks it, while the ping lives.
pub(crate) fn dino_ping_pos(key: u64) -> Option<[f32; 3]> {
    let st = STATE.lock().ok()?;
    st.pings.iter().rev().find(|e| creature_ids(e.creature.as_ref()).is_some_and(|(a, b)| u64::from(a) << 32 | u64::from(b) == key)).map(|e| e.ping.pos)
}

/// Where dino `key` stands now: its middle, capsule radius and half height. `found` keeps the actor
/// between frames so the world is searched once; `None` while this client does not have the dino.
pub(crate) fn dino_body(pc: *mut c_void, key: u64, found: &mut Option<[i32; 2]>, hint: [f32; 3]) -> Option<([f32; 3], f32, f32)> {
    let actor = dino_actor(pc, key, found, hint)?;
    let at = actor_location(actor).filter(|p| p.iter().all(|v| v.is_finite()))?;
    let bounds = unsafe { read_actor_bounds(actor) };
    Some((at, bounds.radius_uu, bounds.half_height_uu))
}

/// The world `pc` is in.
pub(crate) fn world_of(pc: *mut c_void) -> Option<GamePtr<c_void>> {
    GamePtr::<c_void>::from_ptr(pc)?;
    GamePtr::from_ptr(unsafe { (FNS.get()?.get_world)(pc) })
}

/// The dino `key` as this client has it now; `found` keeps it between calls.
pub(crate) fn dino_actor(pc: *mut c_void, key: u64, found: &mut Option<[i32; 2]>, hint: [f32; 3]) -> Option<*mut c_void> {
    let f = FNS.get()?;
    let get = f.weak_get?;
    GamePtr::<c_void>::from_ptr(pc)?;
    if found.is_none() {
        let world = GamePtr::<c_void>::from_ptr(unsafe { (f.get_world)(pc) })?;
        *found = unsafe { resolve_dino_weak_ptr(f, world.as_ptr().cast_mut(), (key >> 32) as u32, key as u32, hint) };
    }
    let mut weak = (*found)?;
    Some(GamePtr::<c_void>::from_ptr(unsafe { get(weak.as_mut_ptr().cast()) })?.as_ptr().cast_mut())
}

/// Reads the live fields of ONE tracked `APrimalDinoCharacter` actor in O(1) (~200 ns).
unsafe fn refresh_single_creature_entry(
    entry: &mut LivePingEntry,
    actor: *mut c_void,
) -> Option<(*mut c_void, i32)> {
    let dead = (unsafe { read::<u8>(actor, APRIMAL_CHAR_B_IS_DEAD_OFF) } & APRIMAL_CHAR_B_IS_DEAD_MASK) != 0;
    if dead {
        return None;
    }
    let tag = entry.creature.as_mut()?;
    let pos = actor_location(actor).filter(|p| p.iter().all(|v| v.is_finite()));
    apply_live_creature_position(&mut entry.ping, pos);
    if !entry.bounds_loaded {
        entry.bounds = unsafe { read_actor_bounds(actor) };
        entry.bounds_loaded = true;
    }
    let team: i32 = unsafe { read(actor, AActor_TargetingTeam) };
    let is_sleeping =
        (unsafe { read::<u8>(actor, APRIMAL_CHAR_B_IS_SLEEPING_OFF) } & APRIMAL_CHAR_B_IS_SLEEPING_MASK) != 0;
    let status: *const c_void = unsafe { read(actor, APrimalDinoCharacter_MyCharacterStatusComponent) };
    let (cur_torpor, max_torpor, cur_health, max_health) = unsafe { read_torpor_and_health(actor, status) };
    let flags_14e4: u32 = unsafe { read(actor, DINO_B_IS_FEMALE_OFF) };
    let flags_14f0: u32 = unsafe { read(actor, DINO_B_USES_GENDER_OFF) };
    let flags_14f8: u32 = unsafe { read(actor, DINO_B_PREVENT_SLEEPING_TAME_OFF) };
    let flags_1500: u32 = unsafe { read(actor, DINO_B_FORCE_DISABLE_TAMING_OFF) };
    let is_boss = (unsafe { read::<u32>(actor, DINO_B_IS_BOSS_OFF) } & DINO_B_IS_BOSS_MASK) != 0;
    let is_carnivore = (flags_14f0 & DINO_B_IS_CARNIVORE_MASK) != 0;
    let uses_gender = (flags_14f0 & DINO_B_USES_GENDER_MASK) != 0;
    let is_female = (flags_14e4 & DINO_B_IS_FEMALE_MASK) != 0;
    let can_be_tamed = (flags_14e4 & DINO_B_CAN_BE_TAMED_MASK) != 0;
    let prevent_sleeping_tame = (flags_14f8 & DINO_B_PREVENT_SLEEPING_TAME_MASK) != 0;
    let support_waking_tame = (flags_14f8 & DINO_B_SUPPORT_WAKING_TAME_MASK) != 0;
    let force_disable_taming = (flags_1500 & DINO_B_FORCE_DISABLE_TAMING_MASK) != 0;
    let level = if (status as usize) >= 0x10000 {
        let base = unsafe { read::<i32>(status, UPrimalCharacterStatusComponent_BaseCharacterLevel) }.max(0) as u32;
        let extra = unsafe { read::<u16>(status, UPrimalCharacterStatusComponent_ExtraCharacterLevel) } as u32;
        base.saturating_add(extra)
    } else {
        0
    };
    if cur_torpor.is_finite() && cur_torpor >= 0.0 {
        tag.cur_torpor = cur_torpor;
    }
    if max_torpor.is_finite() && max_torpor > 0.0 {
        tag.max_torpor = max_torpor;
    }
    if cur_health.is_finite() && max_health.is_finite() && max_health > 0.0 {
        tag.cur_health = cur_health.max(0.0);
        tag.max_health = max_health;
    }
    tag.is_carnivore = is_carnivore;
    tag.sex = classify_dino_sex(uses_gender, is_female);
    tag.capture = Some(read_capture_facts(actor, is_boss));
    if tag.class_name.is_empty()
        && let Some(f) = FNS.get()
        && let Some(a_obj) = crate::wheel::game::obj(actor as usize)
        && let Some(cls) = crate::wheel::game::obj(crate::wheel::game::class_of(a_obj))
        && let Some(fname) = GamePtr::<u8>::new(cls.addr() + UObjectBase_Name)
    {
        tag.class_name = unsafe { read_fname(f, fname.as_ptr()) };
    }
    update_label_level(&mut tag.label, level);
    let torpor_ratio = if cur_torpor.is_finite() && max_torpor.is_finite() && max_torpor > 1.0 {
        (cur_torpor / max_torpor).clamp(0.0, 1.0)
    } else {
        0.0
    };
    if is_sleeping && (team < WILD_TEAM_MAX || torpor_ratio >= 0.05) {
        tag.kind = CreatureKind::Unconscious;
    } else if team >= WILD_TEAM_MAX {
        if matches!(tag.kind, CreatureKind::Unconscious | CreatureKind::Hostile | CreatureKind::Passive) {
            tag.kind = CreatureKind::Tamed;
        }
    } else if tag.kind == CreatureKind::Unconscious && !is_sleeping {
        tag.kind = if is_boss {
            CreatureKind::Alpha
        } else if is_carnivore {
            CreatureKind::Hostile
        } else {
            CreatureKind::Passive
        };
    }
    tag.tame_method = classify_tame_method(
        can_be_tamed,
        force_disable_taming,
        prevent_sleeping_tame,
        support_waking_tame,
        is_boss,
        tag.kind,
    );
    tag.tameable = tag.tame_method == TameMethod::Knockout;
    let mesh: *mut c_void = unsafe { read(actor, ACharacter_Mesh) };
    ((mesh as usize) >= 0x10000).then_some((mesh, tag.kind.stencil_value()))
}

unsafe fn sync_live_creatures(pc: *mut c_void) {
    let now = Instant::now();
    let (has_creatures, need_resolve, prev_outlined) = {
        let Ok(st) = STATE.try_lock() else {
            return;
        };
        let has_c = st.pings.iter().any(|e| e.creature.is_some());
        if !has_c && st.outlined_meshes.is_empty() {
            return;
        }
        let resolves: Vec<(u32, u32, u32, [f32; 3])> = st
            .pings
            .iter()
            .filter_map(|e| {
                let tag = e.creature.as_ref()?;
                if e.weak_actor.is_some() {
                    return None;
                }
                if e.next_resolve_at.is_some_and(|t| now < t) {
                    return None;
                }
                Some((e.ping.id, tag.dino_id1, tag.dino_id2, e.ping.pos))
            })
            .collect();
        (has_c, resolves, st.outlined_meshes.clone())
    };
    if (pc as usize) < 0x10000 {
        return;
    }
    let Some(f) = FNS.get() else { return };

    // Cleanly restore any previously outlined meshes if no creature pings remain.
    if !has_creatures {
        if let Some(wg) = f.weak_get {
            for weak in &prev_outlined {
                let mesh = unsafe { wg(weak.as_ptr().cast()) };
                if (mesh as usize) >= 0x10000 {
                    unsafe { apply_custom_depth_outline(f, mesh, false, 0) };
                }
            }
        }
        if let Ok(mut st) = STATE.lock() {
            st.outlined_meshes.clear();
        }
        return;
    }

    // One-shot lazy `FWeakObjectPtr` resolution only for remote creature pings not yet bound (with backoff).
    let mut resolved_now: Vec<(u32, Option<[i32; 2]>)> = Vec::new();
    if !need_resolve.is_empty() {
        let world = unsafe { (f.get_world)(pc) };
        if (world as usize) >= 0x10000 {
            for (ping_id, id1, id2, pos) in need_resolve {
                let wk = unsafe { resolve_dino_weak_ptr(f, world, id1, id2, pos) };
                resolved_now.push((ping_id, wk));
            }
        }
    }

    let me = player_location(pc);
    let mut wanted_meshes: Vec<(f32, bool, *mut c_void, i32)> = Vec::new();
    if let Ok(mut st) = STATE.lock() {
        for (ping_id, wk) in resolved_now {
            if let Some(e) = st.pings.iter_mut().find(|p| p.ping.id == ping_id) {
                if let Some(w) = wk {
                    e.weak_actor = Some(w);
                    e.next_resolve_at = None;
                    e.resolve_attempts = 0;
                } else {
                    let wait_ms = next_resolve_backoff_ms(e.resolve_attempts);
                    e.resolve_attempts = e.resolve_attempts.saturating_add(1);
                    e.next_resolve_at = Some(now + std::time::Duration::from_millis(wait_ms));
                }
            }
        }
        let wg = f.weak_get;
        st.pings.retain_mut(|entry| {
            if entry.born.elapsed().as_secs_f32() > entry.ping.duration_s {
                return false;
            }
            if entry.creature.is_none() || entry.preview_suppressed {
                return true;
            }
            let Some(wk) = entry.weak_actor else {
                return true;
            };
            let actor = wg
                .map(|g| unsafe { g(wk.as_ptr().cast()) })
                .unwrap_or(std::ptr::null_mut());
            if (actor as usize) < 0x10000 {
                // Out of replication range / stasis: drop weak ref and retry on backoff.
                entry.weak_actor = None;
                entry.next_resolve_at = Some(now + std::time::Duration::from_millis(RESOLVE_BACKOFF_BASE_MS));
                return true;
            }
            let dead = (unsafe { read::<u8>(actor, APRIMAL_CHAR_B_IS_DEAD_OFF) } & APRIMAL_CHAR_B_IS_DEAD_MASK) != 0;
            if dead {
                return false;
            }
            if let Some((mesh, stencil)) = unsafe { refresh_single_creature_entry(entry, actor) } {
                let d2 = me.map_or(0.0, |m| {
                    (m[0] - entry.ping.pos[0]).powi(2)
                        + (m[1] - entry.ping.pos[1]).powi(2)
                        + (m[2] - entry.ping.pos[2]).powi(2)
                });
                wanted_meshes.push((d2, is_local_ping_id(entry.ping.id), mesh, stencil));
            }
            true
        });
    }

    // Cap CustomDepth outlines in crowded bases (always prioritize local player's ping, then closest).
    if wanted_meshes.len() > MAX_CUSTOM_DEPTH_OUTLINES {
        wanted_meshes.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.total_cmp(&b.0)));
        wanted_meshes.truncate(MAX_CUSTOM_DEPTH_OUTLINES);
    }

    // Clear CustomDepth on any mesh no longer in the capped outline set.
    if let Some(wg) = f.weak_get {
        for weak in &prev_outlined {
            let mesh = unsafe { wg(weak.as_ptr().cast()) };
            if (mesh as usize) >= 0x10000 && !wanted_meshes.iter().any(|&(_, _, m, _)| m == mesh) {
                unsafe { apply_custom_depth_outline(f, mesh, false, 0) };
            }
        }
    }

    let mut next_outlined: Vec<[i32; 2]> = Vec::with_capacity(wanted_meshes.len());
    for (_, _, mesh, stencil) in wanted_meshes {
        unsafe { apply_custom_depth_outline(f, mesh, true, stencil) };
        if let Some(wa) = f.weak_assign {
            let mut weak = [-1i32, 0i32];
            unsafe { wa(&mut weak, mesh) };
            if weak[0] >= 0 && !next_outlined.contains(&weak) {
                next_outlined.push(weak);
            }
        }
    }
    if let Ok(mut st) = STATE.lock() {
        st.outlined_meshes = next_outlined;
    }
}

/// Caches the local player's Steam64 ID and display name once per `APlayerState` pointer.
unsafe fn ensure_local_identity(pc: *mut c_void) {
    let ps_ptr = GamePtr::<u8>::from_ptr(pc.cast())
        .and_then(|p| p.read_at::<usize>(AController_PlayerState))
        .unwrap_or(0);
    if ps_ptr < 0x10000 {
        return;
    }
    if let Ok(st) = STATE.try_lock()
        && st.local_ps_ptr == ps_ptr
        && st.local_steam64 != 0
    {
        return;
    }
    let steam64 = GamePtr::<u8>::new(ps_ptr)
        .and_then(|ps| ps.read_at::<usize>(APlayerState_UniqueId))
        .and_then(GamePtr::<u8>::new)
        .and_then(|uid| uid.read_at::<u64>(FUniqueNetIdSteamOrEOS_UniqueIdAsUint64))
        .unwrap_or(0);
    let name = GamePtr::<u8>::new(ps_ptr)
        .map(|ps| unsafe { read_safe_fstring(ps.as_ptr().cast(), APlayerState_PlayerName) })
        .unwrap_or_default();
    if let Ok(mut st) = STATE.lock() {
        st.local_ps_ptr = ps_ptr;
        st.local_steam64 = steam64;
        if !name.is_empty() {
            st.local_name = name;
        }
    }
}

/// Renders all active world & creature pings cleanly onto the active HUD canvas.
///
/// # Safety
/// Called on the Game Thread from `crate::hud::draw_hud_hook`.
pub unsafe fn draw_on_hud(ctx: &CanvasCtx) {
    let cfg = settings::snapshot().ping;
    if !cfg.enabled {
        return;
    }
    let pc: *mut c_void = unsafe { read(ctx.hud, AHUD_PlayerOwner) };
    if (pc as usize) < 0x10000 {
        return;
    }
    unsafe { ensure_local_identity(pc) };
    unsafe { sync_live_creatures(pc) };
    let pings = active_render_pings();
    if pings.is_empty() {
        return;
    }
    let Some(vp) = ctx.view_projection_matrix() else {
        return;
    };
    let me = player_location(pc);
    let hotbar = match FNS.get() {
        Some(f) if pings.iter().any(|p| p.creature.is_some()) => unsafe { hotbar_tranq_weapons(f, pc) },
        _ => Vec::new(),
    };
    let rates = STATE.try_lock().map_or_else(|_| TamingRates::default(), |st| st.taming_rates);
    let mut list = DrawList::new(ctx.clip_x, ctx.clip_y);
    let drawn = draw_render_pings_to_list(&mut list, &pings, &vp, me, &cfg, &hotbar, rates);
    ctx.submit_draw_list(&list);

    if !drawn.is_empty() {
        HUD_FRAMES_UNPROJECTED.store(0, Relaxed);
        for (p, x, y, dist_text) in &drawn {
            record_drawn_if_new(p, *x, *y, dist_text);
        }
    } else {
        let newest = pings.last().map(|ap| ap.active.ping.id).unwrap_or(0);
        if newest != 0
            && !ping_was_logged_drawn(newest)
            && HUD_FRAMES_UNPROJECTED.fetch_add(1, Relaxed) + 1 == 60
        {
            crate::log("pings: ping received from server but never projected on HUD after 60 frames");
            crate::diag::event("ping_failed", "ping received from server but never projected on HUD", "");
        }
    }
}

fn record_drawn_if_new(p: &Ping, x: f32, y: f32, dist: &str) {
    if is_local_ping_id(p.id) {
        let local_info = STATE.try_lock().ok().and_then(|mut st| {
            let e = st.pings.iter_mut().find(|q| q.ping.id == p.id)?;
            if e.local_drawn_logged {
                return None;
            }
            e.local_drawn_logged = true;
            let press_to_draw_us = e.press_at.map_or(0, |t| t.elapsed().as_micros() as u64);
            let kind = if e.creature.is_some() { "creature" } else { "ground" };
            Some((press_to_draw_us, e.trace_us, e.trace_source, kind))
        });
        if let Some((press_to_draw_us, trace_us, via, kind)) = local_info {
            LAST_DRAWN_ID.store(p.id, Relaxed);
            HUD_FRAMES_UNPROJECTED.store(0, Relaxed);
            crate::log(&format!(
                "pings: local_drawn id={} kind={kind} via={via} ({dist}) at ({x:.0}, {y:.0}) press_to_draw_us={press_to_draw_us} trace_us={trace_us}",
                p.id
            ));
            crate::diag::event(
                "ping_drawn",
                &format!("{} {dist}", p.by),
                &format!("\"id\":{},\"local\":true,\"press_to_draw_us\":{press_to_draw_us},\"trace_us\":{trace_us},\"x\":{x:.0},\"y\":{y:.0}", p.id),
            );
        }
        return;
    }
    LAST_DRAWN_ID.store(p.id, Relaxed);
    let is_new = LOGGED_DRAWN_IDS
        .try_lock()
        .is_ok_and(|mut seen| mark_ping_logged_once(&mut seen, u64::from(p.id)));
    if is_new {
        HUD_FRAMES_UNPROJECTED.store(0, Relaxed);
        if let Ok(mut rx) = PING_RECEIVED_AT.try_lock() {
            *rx = None;
        }
        crate::log(&format!("pings: drew '{}' ({dist}) at ({x:.0}, {y:.0})", p.by));
        crate::diag::event(
            "ping_drawn",
            &format!("{} {dist}", p.by),
            &format!("\"id\":{},\"x\":{x:.0},\"y\":{y:.0}", p.id),
        );
    }
}

/// Handles server `pinged` / `unping` messages on the game thread with FIFO-ordered optimistic
/// reconciliation (100% compatible with old servers and old clients).
pub fn on_message(verb: &str, arg: &str) {
    let mut st = STATE.lock().unwrap();
    match verb {
        "pinged" => {
            let Some(dp) = decode_full(arg) else {
                crate::log(&format!("pings: unreadable ping '{arg}'"));
                return;
            };
            let msg_steam64 = extract_steam64(arg);
            let is_own = is_own_ping_echo(st.local_steam64, &st.local_name, msg_steam64, &dp.ping.by);

            // In-place update for server position refreshes on an already-known ping ID.
            if let Some(existing) = st.pings.iter_mut().find(|e| e.ping.id == dp.ping.id) {
                // While we track a live replicated dino via FWeakObjectPtr, never let a stale 2 Hz
                // server position overwrite our smooth 60-144 Hz local position.
                if existing.weak_actor.is_none() {
                    existing.ping.pos = dp.ping.pos;
                }
                existing.ping.color_hex = dp.ping.color_hex;
                existing.ping.duration_s = dp.ping.duration_s;
                if let Some(mut incoming) = dp.creature {
                    if let Some(prev) = &existing.creature
                        && prev.dino_id1 == incoming.dino_id1
                        && prev.dino_id2 == incoming.dino_id2
                    {
                        if incoming.cur_torpor <= 0.0 && prev.cur_torpor > 0.0 {
                            incoming.cur_torpor = prev.cur_torpor;
                        }
                        if incoming.max_torpor <= 0.0 && prev.max_torpor > 0.0 {
                            incoming.max_torpor = prev.max_torpor;
                        }
                        if incoming.sex == DinoSex::None && prev.sex != DinoSex::None {
                            incoming.sex = prev.sex;
                        }
                        if incoming.cur_health <= 0.0 && prev.cur_health > 0.0 {
                            incoming.cur_health = prev.cur_health;
                            incoming.max_health = prev.max_health;
                        }
                        if incoming.capture.is_none() {
                            incoming.capture = prev.capture;
                        }
                        if incoming.class_name.is_empty() && !prev.class_name.is_empty() {
                            incoming.class_name = prev.class_name.clone();
                            incoming.is_carnivore = prev.is_carnivore;
                        }
                        if prev.kind == CreatureKind::Unconscious {
                            incoming.kind = prev.kind;
                        }
                    }
                    existing.creature = Some(incoming);
                }
                return;
            }

            if is_own {
                let now = Instant::now();
                let incoming_ids = creature_ids(dp.creature.as_ref());
                match reconcile_echo_in_flight(&mut st.in_flight, dp.ping.pos, incoming_ids, now) {
                    EchoAction::IgnoreStale => {
                        if let Ok(mut s) = BENCH_SENT_AT.lock() {
                            *s = None;
                        }
                        return;
                    }
                    EchoAction::Promote { local_id, rtt_ms } => {
                        let server_id = dp.ping.id;
                        if let Some(existing) = st.pings.iter_mut().find(|e| e.ping.id == local_id) {
                            let local_to_ack_ms = existing.born.elapsed().as_millis() as u64;
                            existing.ping.id = server_id;
                            existing.is_preview = false;
                            if existing.weak_actor.is_none() {
                                existing.ping.pos = dp.ping.pos;
                            }
                            existing.ping.color_hex = dp.ping.color_hex;
                            existing.ping.duration_s = dp.ping.duration_s;
                            let was_drawn = existing.local_drawn_logged;
                            st.own_server_id = Some(server_id);
                            if was_drawn {
                                LAST_DRAWN_ID.store(server_id, Relaxed);
                                if let Ok(mut seen) = LOGGED_DRAWN_IDS.try_lock() {
                                    let _ = mark_ping_logged_once(&mut seen, u64::from(server_id));
                                }
                            }
                            if let Ok(mut s) = BENCH_SENT_AT.lock() {
                                *s = None;
                            }
                            crate::log(&format!(
                                "pings: ack id={server_id} rtt={rtt_ms}ms local_to_ack={local_to_ack_ms}ms"
                            ));
                            return;
                        }
                    }
                    EchoAction::UpsertExternal => {}
                }
                st.own_server_id = Some(dp.ping.id);
            }

            crate::diag::event("ping", &dp.ping.by, "");
            if let Ok(mut s) = BENCH_SENT_AT.lock() {
                *s = None;
            }
            HUD_FRAMES_UNPROJECTED.store(0, Relaxed);
            if let Ok(mut rx) = PING_RECEIVED_AT.lock() {
                *rx = Some((dp.ping.id, Instant::now()));
            }
            st.pings.push(LivePingEntry {
                ping: dp.ping,
                creature: dp.creature,
                bounds: CreatureBounds::default(),
                bounds_loaded: false,
                born: Instant::now(),
                is_preview: false,
                preview_suppressed: false,
                weak_actor: None,
                next_resolve_at: None,
                resolve_attempts: 0,
                press_at: None,
                trace_us: 0,
                trace_source: "remote",
                local_drawn_logged: false,
            });
        }
        "unping" => {
            if let Ok(id) = arg.trim().parse::<u32>() {
                if st.own_server_id == Some(id) {
                    st.own_server_id = None;
                }
                st.pings.retain(|e| e.ping.id != id);
            }
        }
        "ping_rates" => {
            if let Some(rates) = decode_rates(arg) {
                st.taming_rates = rates;
            }
        }
        _ => {}
    }
}

/// Decodes server `ping_rates <tame>|<food>|<wild_food>|<wild_torpor>` payload.
pub fn decode_rates(arg: &str) -> Option<TamingRates> {
    let mut parts = arg.trim().split('|');
    let taming_speed = parts.next()?.trim().parse::<f32>().ok()?;
    let dino_food_drain = parts.next()?.trim().parse::<f32>().ok()?;
    let wild_food_drain = parts.next()?.trim().parse::<f32>().ok()?;
    let wild_torpor_drain = parts.next()?.trim().parse::<f32>().ok()?;
    if !taming_speed.is_finite() || taming_speed <= 0.0 {
        return None;
    }
    Some(
        TamingRates {
            taming_speed,
            dino_food_drain,
            wild_food_drain,
            wild_torpor_drain,
        }
        .sanitized(),
    )
}

/// Why the middle-mouse hold wheel may not open now, None when it may. Game thread.
pub fn wheel_blocked(pc: *mut c_void) -> Option<&'static str> {
    let Some(f) = FNS.get().filter(|_| game_toolkit::ptr::GamePtr::<c_void>::from_ptr(pc).is_some()) else {
        return Some("no crosshair trace or player controller");
    };
    let key_vk = settings::snapshot().ping.key_vk;
    is_ping_blocked(unsafe { read_gate_state(f, pc, true, key_vk) })
}

/// Why the hold-R ammo wheel may not open now (allows aiming, riding, and mid-reload). Game thread.
pub fn ammo_wheel_blocked(pc: *mut c_void) -> Option<&'static str> {
    let Some(f) = FNS.get().filter(|_| game_toolkit::ptr::GamePtr::<c_void>::from_ptr(pc).is_some()) else {
        return Some("no crosshair trace or player controller");
    };
    is_ammo_wheel_blocked(unsafe { read_gate_state(f, pc, true, 0) })
}

/// True when `key_vk` is currently claimed by a game or mod action in `UPlayerInput::ActionMappings`.
pub fn is_key_claimed_by_game(pc: *mut c_void, key_vk: i32) -> bool {
    let Some(f) = FNS.get().filter(|_| game_toolkit::ptr::GamePtr::<c_void>::from_ptr(pc).is_some()) else {
        return false;
    };
    let riding = unsafe { is_riding_mount(f, pc) };
    let spectating = unsafe { is_spectating(pc) };
    let bindings = unsafe { read_action_mappings(f, pc) };
    key_claimed_by_game_binding(key_vk, riding, spectating, &bindings).is_some()
}

/// Resolves the player's current keyboard `Reload` key from `UPlayerInput::ActionMappings`.
pub fn reload_key_vk(pc: *mut c_void) -> usize {
    let Some(f) = FNS.get().filter(|_| game_toolkit::ptr::GamePtr::<c_void>::from_ptr(pc).is_some()) else {
        return crate::wheel::input::VK_R;
    };
    resolve_reload_vk(&unsafe { read_action_mappings(f, pc) })
}

/// Aim target captured at the instant the player pressed middle mouse, before they flicked the
/// mouse to pick Waypoint or Ping in the hold wheel.
#[derive(Clone, Debug)]
pub struct CapturedAim {
    hit: Option<[f32; 3]>,
    creature: Option<TracedCreature>,
    fallback: Option<[f32; 3]>,
    press_at: Instant,
    trace_us: u64,
    local_id: Option<u32>,
}

/// Captures the crosshair target right now (game thread, called once on middle-mouse press).
pub fn capture_crosshair(pc: *mut c_void) -> Option<CapturedAim> {
    let f = FNS.get()?;
    let pcp = GamePtr::<c_void>::from_ptr(pc)?;
    let t0 = Instant::now();
    let (hit, creature) = unsafe { trace_crosshair(f, pcp.as_mut_ptr()) };
    let trace_us = t0.elapsed().as_micros() as u64;
    let fallback = player_location(pcp.as_mut_ptr());
    Some(CapturedAim { hit, creature, fallback, press_at: t0, trace_us, local_id: None })
}

/// Builds an optimistic `LivePingEntry` straight from a `CapturedAim` (zero network wait!).
fn build_optimistic_entry(
    local_id: u32,
    by: String,
    aim: &CapturedAim,
    cfg: &PingSettings,
    is_preview: bool,
) -> Option<LivePingEntry> {
    let (pos, creature, weak_actor, bounds, bounds_loaded, trace_source) = if let Some(c) = &aim.creature {
        let tag = CreatureTag {
            dino_id1: c.dino_id1,
            dino_id2: c.dino_id2,
            label: if c.level > 0 && !c.display.starts_with("Lv ") {
                format!("Lv {} {}", c.level, c.display)
            } else {
                c.display.clone()
            },
            kind: c.kind,
            sex: c.sex,
            cur_torpor: c.cur_torpor,
            max_torpor: c.max_torpor,
            tameable: c.tame_method == TameMethod::Knockout,
            tame_method: c.tame_method,
            cur_health: c.cur_health,
            max_health: c.max_health,
            capture: Some(c.capture),
            class_name: c.class_name.clone(),
            is_carnivore: c.is_carnivore,
        };
        (c.center, Some(tag), c.weak_actor, c.bounds, true, c.source)
    } else {
        let (pos, from_trace) = resolve_ping_position(aim.hit, aim.fallback)?;
        (
            pos,
            None,
            None,
            CreatureBounds::default(),
            false,
            if from_trace { "crosshair trace" } else { "sky fallback" },
        )
    };
    let color_hex = creature
        .as_ref()
        .map_or_else(|| cfg.color_hex.trim().trim_start_matches('#').to_ascii_uppercase(), |t| t.kind.accent_hex().to_string());
    Some(LivePingEntry {
        ping: Ping {
            id: local_id,
            pos,
            by,
            color_hex,
            duration_s: cfg.duration_s as f32,
        },
        creature,
        bounds,
        bounds_loaded,
        born: Instant::now(),
        is_preview,
        preview_suppressed: false,
        weak_actor,
        next_resolve_at: None,
        resolve_attempts: 0,
        press_at: Some(aim.press_at),
        trace_us: aim.trace_us,
        trace_source,
        local_drawn_logged: false,
    })
}

fn encode_aim_send_cmd(aim: &CapturedAim, cfg: &PingSettings) -> Option<(String, Option<(u32, u32)>, [f32; 3], &'static str)> {
    if let Some(c) = &aim.creature {
        Some((
            encode_creature_send_cmd_with_mode(
                c.center,
                c.kind.accent_hex(),
                cfg.duration_s,
                c.dino_id1,
                c.dino_id2,
                c.kind,
                c.level,
                &c.display,
                c.sex,
                c.max_torpor,
                c.tame_method,
            ),
            Some((c.dino_id1, c.dino_id2)),
            c.center,
            c.source,
        ))
    } else {
        let (pos, from_trace) = resolve_ping_position(aim.hit, aim.fallback)?;
        Some((
            encode_send_cmd(pos, &cfg.color_hex, cfg.duration_s),
            None,
            pos,
            if from_trace { "crosshair trace" } else { "sky fallback" },
        ))
    }
}

/// Immediately shows an optimistic local ping on middle-mouse press-down (frame 0, 0 RTT wait)
/// without transmitting yet, so quick clicks appear instantly and holds into the wheel cancel silently.
pub fn begin_local_preview(pc: *mut c_void, press_at: Instant, cfg: &PingSettings) -> Option<CapturedAim> {
    if !cfg.enabled {
        return None;
    }
    unsafe { ensure_local_identity(pc) };
    let mut aim = capture_crosshair(pc)?;
    aim.press_at = press_at;
    let mut st = STATE.lock().ok()?;
    // Remove any prior preview or our own prior ping so rapid clicks never stack duplicates.
    let old_own = st.own_server_id.take();
    st.pings.retain(|e| {
        if e.is_preview || is_local_ping_id(e.ping.id) {
            return false;
        }
        old_own.is_none_or(|oid| e.ping.id != oid)
    });
    st.local_seq = st.local_seq.wrapping_add(1).max(1);
    let local_id = LOCAL_PING_ID_BIT | (st.local_seq & !LOCAL_PING_ID_BIT);
    let entry = build_optimistic_entry(local_id, st.local_name.clone(), &aim, cfg, true)?;
    st.pings.push(entry);
    aim.local_id = Some(local_id);
    Some(aim)
}

/// Hides or reveals the active press-down preview (suppressed while command/tame wheel is open).
pub fn suppress_local_preview(suppress: bool) {
    if let Ok(mut st) = STATE.lock() {
        for e in &mut st.pings {
            if e.is_preview {
                e.preview_suppressed = suppress;
            }
        }
    }
}

/// Drops an uncommitted press-down preview silently (zero network packet sent).
pub fn cancel_local_preview() {
    if let Ok(mut st) = STATE.lock() {
        st.pings.retain(|e| !e.is_preview);
    }
}

/// Promotes the already-drawn local preview (or creates a committed local ping when none exists)
/// and transmits `arkmods ping ...` immediately on the same frame.
pub fn commit_local_preview(
    pc: *mut c_void,
    aim: Option<CapturedAim>,
    cfg: &PingSettings,
    send: impl Fn(&str) -> Option<(&'static str, u64, u64)>,
) {
    let aim = match aim.or_else(|| capture_crosshair(pc)) {
        Some(a) => a,
        None => return,
    };
    let Some((cmd, dino_ids, pos, source)) = encode_aim_send_cmd(&aim, cfg) else {
        cancel_local_preview();
        return;
    };
    let local_id = {
        let Ok(mut st) = STATE.lock() else { return };
        if let Some(lid) = aim.local_id
            && let Some(e) = st.pings.iter_mut().find(|q| q.ping.id == lid)
        {
            e.is_preview = false;
            e.preview_suppressed = false;
            lid
        } else {
            let old_own = st.own_server_id.take();
            st.pings.retain(|e| {
                if e.is_preview || is_local_ping_id(e.ping.id) {
                    return false;
                }
                old_own.is_none_or(|oid| e.ping.id != oid)
            });
            st.local_seq = st.local_seq.wrapping_add(1).max(1);
            let lid = LOCAL_PING_ID_BIT | (st.local_seq & !LOCAL_PING_ID_BIT);
            if let Some(entry) = build_optimistic_entry(lid, st.local_name.clone(), &aim, cfg, false) {
                st.pings.push(entry);
            }
            lid
        }
    };
    let sent_at = Instant::now();
    let rpc_stats = send(&cmd);
    // With a book in hand the server reads the dino into it; learned already, it sends its panel.
    if let Some((id1, id2)) = dino_ids
        && crate::spell_book::books_on()
    {
        send(&ark_contracts::spell_book::encode_client_ping(u64::from(id1) << 32 | u64::from(id2)));
    }
    if let Ok(mut st) = STATE.lock() {
        while st.in_flight.len() >= MAX_IN_FLIGHT_PINGS {
            st.in_flight.pop_front();
        }
        st.in_flight.push_back(LocalPingCommit { local_id, sent_at, pos, dino_ids });
    }
    if let Some((rpc_name, rpc_us, log_us)) = rpc_stats {
        crate::log(&format!(
            "pings: sent id={local_id} via={source} trace_us={} rpc_us={rpc_us} log_us={log_us} via_rpc={rpc_name}",
            aim.trace_us
        ));
    }
}

unsafe fn is_spectating(pc: *mut c_void) -> bool {
    GamePtr::<u8>::from_ptr(pc.cast())
        .and_then(|p| p.read_at::<usize>(APlayerController_SpectatorPawn))
        .and_then(GamePtr::<u8>::new)
        .is_some()
}

unsafe fn is_riding_mount(f: &TraceFns, pc: *mut c_void) -> bool {
    let Some(wg) = f.weak_get else {
        return false;
    };
    let Some(survivor) = crate::ue::player_character(pc).and_then(|s| GamePtr::<u8>::from_ptr(s.ptr().cast())) else {
        return false;
    };
    let weak_ptr = survivor.addr() + AShooterCharacter_RidingDino;
    GamePtr::<u8>::new(weak_ptr)
        .and_then(|wp| GamePtr::<u8>::from_ptr(unsafe { wg(wp.as_ptr().cast()) }.cast()))
        .is_some()
}

unsafe fn is_placing_structure(f: &TraceFns, weapon: Option<GamePtr<u8>>) -> bool {
    let Some(weapon) = weapon else {
        return false;
    };
    let mut cls = weapon.read_at::<usize>(UObjectBase_Class).and_then(GamePtr::<u8>::new);
    let mut steps = 0;
    while let Some(c) = cls
        && steps < 16
    {
        let name = unsafe { read_fname(f, c.as_ptr().add(0x18)) };
        if name == "ShooterWeapon_Placer" {
            return true;
        }
        cls = c.read_at::<usize>(UStruct_SuperStruct).and_then(GamePtr::<u8>::new);
        steps += 1;
    }
    false
}

unsafe fn is_aiming_or_scoped(f: &TraceFns, ch: Option<GamePtr<u8>>, weapon: Option<GamePtr<u8>>) -> bool {
    if let Some(c) = ch
        && c.read_at::<u32>(AShooterCharacter_bIsTargeting)
            .is_some_and(|b| (b & AShooterCharacter_bIsTargeting_MASK) != 0)
    {
        return true;
    }
    if let (Some(w), Some(wg)) = (weapon, f.weak_get)
        && let Some(wp) = GamePtr::<u8>::new(w.addr() + AShooterWeapon_MyScopedBuff)
        && GamePtr::<u8>::from_ptr(unsafe { wg(wp.as_ptr().cast()) }.cast()).is_some()
    {
        return true;
    }
    false
}

unsafe fn read_action_mappings(f: &TraceFns, pc: *mut c_void) -> Vec<ActionBinding> {
    let Some(pi) = GamePtr::<u8>::from_ptr(pc.cast())
        .and_then(|p| p.read_at::<usize>(APlayerController_PlayerInput))
        .and_then(GamePtr::<u8>::new)
    else {
        return Vec::new();
    };
    let Some(data) = pi.read_at::<usize>(UPlayerInput_ActionMappings).and_then(GamePtr::<u8>::new) else {
        return Vec::new();
    };
    let Some(num) = pi.read_at::<i32>(UPlayerInput_ActionMappings + 8) else {
        return Vec::new();
    };
    if num <= 0 || num > 1024 {
        return Vec::new();
    }
    let now = Instant::now();
    if let Ok(cache) = ACTION_MAPPINGS_CACHE.try_lock()
        && let Some(c) = cache.as_ref()
        && c.pi_ptr == pi.addr()
        && c.data_ptr == data.addr()
        && c.num == num
        && now.saturating_duration_since(c.fetched_at).as_millis() as u64 <= ACTION_MAPPINGS_TTL_MS
    {
        return c.bindings.clone();
    }
    let elem_size = crate::game::size::FInputActionKeyMapping;
    let mut out = Vec::with_capacity(num as usize);
    for i in 0..num as usize {
        let Some(base) = GamePtr::<u8>::new(data.addr() + i * elem_size) else {
            continue;
        };
        let action_name = unsafe { read_fname(f, base.as_ptr().add(FInputActionKeyMapping_ActionName)) };
        let key_name = unsafe { read_fname(f, base.as_ptr().add(FInputActionKeyMapping_Key + FKey_KeyName)) };
        let flag = |off: usize, mask: u32| base.read_at::<u32>(off).is_some_and(|b| (b & mask) != 0);
        let shift = flag(FInputActionKeyMapping_bShift, FInputActionKeyMapping_bShift_MASK);
        let ctrl = flag(FInputActionKeyMapping_bCtrl, FInputActionKeyMapping_bCtrl_MASK);
        let alt = flag(FInputActionKeyMapping_bAlt, FInputActionKeyMapping_bAlt_MASK);
        let cmd = flag(FInputActionKeyMapping_bCmd, FInputActionKeyMapping_bCmd_MASK);
        if !action_name.is_empty() && !key_name.is_empty() {
            out.push(ActionBinding { action_name, key_name, shift, ctrl, alt, cmd });
        }
    }
    if let Ok(mut cache) = ACTION_MAPPINGS_CACHE.try_lock() {
        *cache = Some(ActionMappingsCache {
            pi_ptr: pi.addr(),
            data_ptr: data.addr(),
            num,
            fetched_at: now,
            bindings: out.clone(),
        });
    }
    out
}

unsafe fn read_gate_state(f: &TraceFns, pc: *mut c_void, enabled: bool, key_vk: i32) -> PingGateState {
    let frame = gframe_counter();
    if let Ok(cache) = FRAME_GATE_CACHE.try_lock()
        && let Some(c) = cache.as_ref()
        && c.frame == frame
        && c.pc == (pc as usize)
        && c.key_vk == key_vk
    {
        return PingGateState { enabled, ..c.gate };
    }
    let pawn = GamePtr::<c_void>::from_ptr(pawn_of(pc));
    let cursor = GamePtr::<u8>::from_ptr(pc.cast())
        .and_then(|p| p.read_at::<u32>(APlayerController_bShowMouseCursor))
        .unwrap_or(0);
    let spectating = unsafe { is_spectating(pc) };
    let riding = unsafe { is_riding_mount(f, pc) };
    let ch = crate::ue::player_character(pc).and_then(|s| GamePtr::<u8>::from_ptr(s.ptr().cast()));
    let weapon = ch
        .and_then(|c| c.read_at::<usize>(AShooterCharacter_CurrentWeapon))
        .and_then(GamePtr::<u8>::new);
    let placing_structure = unsafe { is_placing_structure(f, weapon) };
    let aiming_or_scoped = unsafe { is_aiming_or_scoped(f, ch, weapon) };
    let key_claimed_by_game = if key_vk > 0 {
        let bindings = unsafe { read_action_mappings(f, pc) };
        key_claimed_by_game_binding(key_vk, riding, spectating, &bindings).is_some()
    } else {
        false
    };
    let mut state = PingGateState {
        enabled,
        pawn_present: pawn.is_some(),
        show_mouse_cursor: (cursor & APlayerController_bShowMouseCursor_MASK) != 0,
        ui_consuming_input: unsafe { crate::map::is_ark_ui_consuming_input(pc) },
        map_interactive_open: crate::map::is_interactive_open(),
        chat_open: crate::chat::is_input_open(),
        phone_open: crate::phone::is_open(),
        placing_structure,
        aiming_or_scoped,
        spectating,
        key_claimed_by_game,
        ..Default::default()
    };
    if let Some(get_hud) = f.get_shooter_hud
        && let Some(hud) = GamePtr::<u8>::from_ptr(unsafe { get_hud(pc) }.cast())
    {
        state.opened_inventory = hud.read_at::<usize>(AShooterHUD_CurrentOpenedInventory).and_then(GamePtr::<u8>::new).is_some();
        state.opened_hub_ui = hud.read_at::<usize>(AShooterHUD_CurrentlyOpenedHubUI).and_then(GamePtr::<u8>::new).is_some();
        state.radial_selector = hud.read_at::<usize>(AShooterHUD_CurrentRadialSelector).and_then(GamePtr::<u8>::new).is_some();
    }
    if let Ok(mut cache) = FRAME_GATE_CACHE.try_lock() {
        *cache = Some(FrameGateCache { frame, pc: pc as usize, key_vk, gate: state });
    }
    state
}

#[derive(Clone, Debug)]
struct TracedCreature {
    dino_id1: u32,
    dino_id2: u32,
    kind: CreatureKind,
    level: u32,
    display: String,
    class_name: String,
    is_carnivore: bool,
    sex: DinoSex,
    cur_torpor: f32,
    max_torpor: f32,
    cur_health: f32,
    max_health: f32,
    capture: CaptureFacts,
    bounds: CreatureBounds,
    weak_actor: Option<[i32; 2]>,
    tame_method: TameMethod,
    center: [f32; 3],
    source: &'static str,
}

unsafe fn read_safe_fstring(base: *const c_void, off: usize) -> String {
    let fs = unsafe { &*((base as *const u8).add(off) as *const FString) };
    if (fs.data as usize) >= 0x10000 && fs.num > 1 && fs.num <= 128 && fs.max >= fs.num && fs.max <= 512 {
        read_fstring(fs)
    } else {
        String::new()
    }
}

unsafe fn read_fname(f: &TraceFns, fname: *const u8) -> String {
    let (Some(to_str), Some(free_fn)) = (f.name_to_string, f.free) else {
        return String::new();
    };
    let mut out = FString::empty();
    unsafe { to_str(fname, &mut out) };
    let s = read_fstring(&out);
    if !out.data.is_null() {
        unsafe { free_fn(out.data.cast()) };
    }
    s
}

unsafe fn is_actor_dino(f: &TraceFns, actor: *const c_void, dino_cls: *const c_void) -> bool {
    if (actor as usize) < 0x10000 || (dino_cls as usize) < 0x10000 {
        return false;
    }
    if let Some(is_a) = f.is_a {
        return unsafe { is_a(actor, dino_cls) };
    }
    if let Some(is_child_of) = f.is_child_of {
        let obj_cls: *const c_void = unsafe { read(actor, 0x10) };
        if (obj_cls as usize) >= 0x10000 {
            return unsafe { is_child_of(obj_cls, dino_cls) };
        }
    }
    false
}

unsafe fn read_local_team_and_allied(f: &TraceFns, pc: *mut c_void, other_team: i32) -> (i32, bool) {
    if (pc as usize) < 0x10000 {
        return (0, false);
    }
    let mut local_team: i32 = unsafe { read(pc, AActor_TargetingTeam) };
    let ps: *const c_void = unsafe { read(pc, AController_PlayerState) };
    if local_team < WILD_TEAM_MAX && (ps as usize) >= 0x10000 {
        let tribe_id: i32 = unsafe { read(ps, AShooterPlayerState_MyTribeData + FTribeData_TribeID) };
        if tribe_id >= WILD_TEAM_MAX {
            local_team = tribe_id;
        }
    }
    let mut allied = false;
    if other_team >= WILD_TEAM_MAX
        && other_team != local_team
        && (ps as usize) >= 0x10000
        && let (Some(is_in_tribe), Some(is_tribe_allied)) = (f.is_in_tribe, f.is_tribe_allied)
        && unsafe { is_in_tribe(pc) }
    {
        let tribe_data = unsafe { (ps as *const u8).add(AShooterPlayerState_MyTribeData).cast::<c_void>() };
        allied = unsafe { is_tribe_allied(tribe_data, other_team as u32) };
    }
    (local_team, allied)
}

unsafe fn extract_hit_actor(f: &TraceFns, hit_buf: *const u8) -> *mut c_void {
    if let Some(get_actor) = f.hit_get_actor {
        let a = unsafe { get_actor(hit_buf) };
        if (a as usize) >= 0x10000 {
            return a;
        }
    }
    if let Some(wg) = f.weak_get {
        let a = unsafe { wg(hit_buf.add(HIT_ACTOR_WEAK_OFF).cast()) };
        if (a as usize) >= 0x10000 {
            return a;
        }
        if let Some(get_owner) = f.comp_get_owner {
            let comp = unsafe { wg(hit_buf.add(HIT_COMPONENT_WEAK_OFF).cast()) };
            if (comp as usize) >= 0x10000 {
                let owner = unsafe { get_owner(comp) };
                if (owner as usize) >= 0x10000 {
                    return owner;
                }
            }
        }
    }
    std::ptr::null_mut()
}

unsafe fn inspect_dino_actor(
    f: &TraceFns,
    pc: *mut c_void,
    actor: *const c_void,
    fallback_pos: [f32; 3],
    source: &'static str,
) -> Option<TracedCreature> {
    let dino_cls = unsafe { (f.dino_class?)() };
    if !unsafe { is_actor_dino(f, actor, dino_cls) } {
        return None;
    }
    // Never lock onto an already-dead corpse.
    if (unsafe { read::<u8>(actor, APRIMAL_CHAR_B_IS_DEAD_OFF) } & APRIMAL_CHAR_B_IS_DEAD_MASK) != 0 {
        return None;
    }
    let dino_id1 = unsafe { read::<i32>(actor, APrimalDinoCharacter_DinoID1) } as u32;
    let dino_id2 = unsafe { read::<i32>(actor, APrimalDinoCharacter_DinoID2) } as u32;
    let team: i32 = unsafe { read(actor, AActor_TargetingTeam) };
    let taming_team_id: i32 = unsafe { read(actor, DINO_TAMING_TEAM_ID_OFF) };
    let (local_tribe_id, is_allied) = unsafe { read_local_team_and_allied(f, pc, team) };

    let is_sleeping =
        (unsafe { read::<u8>(actor, APRIMAL_CHAR_B_IS_SLEEPING_OFF) } & APRIMAL_CHAR_B_IS_SLEEPING_MASK) != 0;
    let status: *const c_void = unsafe { read(actor, APrimalDinoCharacter_MyCharacterStatusComponent) };
    let (clean_cur_torpor, clean_max_torpor, clean_cur_hp, clean_max_hp) =
        unsafe { read_torpor_and_health(actor, status) };
    let torpor_ratio = if clean_cur_torpor.is_finite() && clean_max_torpor.is_finite() && clean_max_torpor > 1.0 {
        (clean_cur_torpor / clean_max_torpor).clamp(0.0, 1.0)
    } else {
        0.0
    };

    let flags_14e4: u32 = unsafe { read(actor, DINO_B_IS_FEMALE_OFF) };
    let flags_14f0: u32 = unsafe { read(actor, DINO_B_USES_GENDER_OFF) };
    let flags_14f8: u32 = unsafe { read(actor, DINO_B_PREVENT_SLEEPING_TAME_OFF) };
    let flags_1500: u32 = unsafe { read(actor, DINO_B_FORCE_DISABLE_TAMING_OFF) };
    let is_boss = (unsafe { read::<u32>(actor, DINO_B_IS_BOSS_OFF) } & DINO_B_IS_BOSS_MASK) != 0;
    let is_carnivore = (flags_14f0 & DINO_B_IS_CARNIVORE_MASK) != 0;
    let uses_gender = (flags_14f0 & DINO_B_USES_GENDER_MASK) != 0;
    let is_female = (flags_14e4 & DINO_B_IS_FEMALE_MASK) != 0;
    let can_be_tamed = (flags_14e4 & DINO_B_CAN_BE_TAMED_MASK) != 0;
    let prevent_sleeping_tame = (flags_14f8 & DINO_B_PREVENT_SLEEPING_TAME_MASK) != 0;
    let support_waking_tame = (flags_14f8 & DINO_B_SUPPORT_WAKING_TAME_MASK) != 0;
    let force_disable_taming = (flags_1500 & DINO_B_FORCE_DISABLE_TAMING_MASK) != 0;
    let sex = classify_dino_sex(uses_gender, is_female);
    let is_aggroed = f
        .weak_get
        .is_some_and(|wg| (unsafe { wg((actor as *const u8).add(DINO_TARGET_WEAK_OFF).cast()) } as usize) >= 0x10000);

    // Check APrimalDinoAIController CDO (HasEnemyTree == FleeFromAttackTree => flees on attack,
    // identical to APrimalCharacter::UpdateStencilValues).
    let mut flees_on_attack = false;
    let ai_cls: *const c_void = unsafe { read(actor, APAWN_AI_CONTROLLER_CLASS_OFF) };
    if (ai_cls as usize) >= 0x10000
        && let (Some(ai_base_fn), Some(is_child_of)) = (f.dino_ai_class, f.is_child_of)
    {
        let ai_base = unsafe { ai_base_fn() };
        if (ai_base as usize) >= 0x10000 && unsafe { is_child_of(ai_cls, ai_base) } {
            let ai_cdo: *const c_void = unsafe { read(ai_cls, UCLASS_CDO_OFF) };
            if (ai_cdo as usize) >= 0x10000 {
                let has_enemy: usize = unsafe { read(ai_cdo, DINO_AI_HAS_ENEMY_TREE_OFF) };
                let flee_tree: usize = unsafe { read(ai_cdo, DINO_AI_FLEE_TREE_OFF) };
                if flee_tree >= 0x10000 && has_enemy == flee_tree {
                    flees_on_attack = true;
                }
            }
        }
    }

    let desc = unsafe { read_safe_fstring(actor, APrimalCharacter_DescriptiveName) };
    let tamed_name = if team >= WILD_TEAM_MAX {
        unsafe { read_safe_fstring(actor, APrimalDinoCharacter_TamedName) }
    } else {
        String::new()
    };
    let name_tag = unsafe { read_fname(f, (actor as *const u8).add(APrimalDinoCharacter_DinoNameTag)) };
    let class_ptr: *const u8 = unsafe { read(actor, 0x10) };
    let class_name = if (class_ptr as usize) >= 0x10000 {
        unsafe { read_fname(f, class_ptr.add(0x18)) }
    } else {
        String::new()
    };
    let kind = classify_creature_status(DinoStatusInput {
        targeting_team: team,
        taming_team_id,
        local_tribe_id,
        is_allied,
        is_sleeping,
        torpor_ratio,
        is_boss,
        is_carnivore,
        is_aggroed,
        flees_on_attack,
        descriptive: &desc,
        class_name: &class_name,
    });
    let display = format_creature_display(&tamed_name, &desc, &name_tag, &class_name);

    let level = if (status as usize) >= 0x10000 {
        let base = unsafe { read::<i32>(status, UPrimalCharacterStatusComponent_BaseCharacterLevel) }.max(0) as u32;
        let extra = unsafe { read::<u16>(status, UPrimalCharacterStatusComponent_ExtraCharacterLevel) } as u32;
        base.saturating_add(extra)
    } else {
        0
    };
    let center = actor_location(actor)
        .filter(|p| p.iter().all(|v| v.is_finite()))
        .unwrap_or(fallback_pos);
    let tame_method = classify_tame_method(
        can_be_tamed,
        force_disable_taming,
        prevent_sleeping_tame,
        support_waking_tame,
        is_boss,
        kind,
    );
    let bounds = unsafe { read_actor_bounds(actor) };
    let capture = read_capture_facts(actor.cast_mut(), is_boss);
    let weak_actor = f.weak_assign.and_then(|wa| {
        let mut wk = [-1i32, 0i32];
        unsafe { wa(&mut wk, actor) };
        (wk[0] >= 0).then_some(wk)
    });

    Some(TracedCreature {
        dino_id1,
        dino_id2,
        kind,
        level,
        display,
        class_name,
        is_carnivore,
        sex,
        cur_torpor: clean_cur_torpor,
        max_torpor: clean_max_torpor,
        cur_health: clean_cur_hp,
        max_health: clean_max_hp,
        capture,
        bounds,
        weak_actor,
        tame_method,
        center,
        source,
    })
}

#[repr(C, align(16))]
struct HitBuf([u8; 160]);

unsafe fn run_single_trace(
    f: &TraceFns,
    world: *mut c_void,
    start: &[f32; 3],
    end: &[f32; 3],
    channel: i32,
    ignores: &[usize],
) -> Option<(HitBuf, [f32; 3])> {
    #[repr(C, align(16))]
    struct ParamsBuf([u8; 128]);
    let mut params = ParamsBuf([0u8; 128]);
    let mut hit = HitBuf([0u8; 160]);

    let first_ignore = ignores.first().copied().unwrap_or(0) as *const c_void;
    unsafe { (f.params_ctor)(params.0.as_mut_ptr(), 0, false, first_ignore) };
    for &extra in ignores.iter().skip(1) {
        unsafe { (f.params_add)(params.0.as_mut_ptr(), extra as *const c_void) };
    }
    let hit_ok = unsafe {
        (f.line_trace)(
            world,
            hit.0.as_mut_ptr(),
            start,
            end,
            channel,
            params.0.as_ptr(),
            f.default_response,
            0,
            0.0,
        )
    };
    unsafe { (f.params_dtor)(params.0.as_mut_ptr()) };

    if hit_ok {
        let pt: [f32; 3] = unsafe { *(hit.0.as_ptr().add(HIT_IMPACT_POINT_OFF) as *const [f32; 3]) };
        pt.iter().all(|v| v.is_finite()).then_some((hit, pt))
    } else {
        None
    }
}

unsafe fn find_dino_by_capsule_cone(
    f: &TraceFns,
    world: *mut c_void,
    pc: *mut c_void,
    ray_origin: [f32; 3],
    ray_dir: [f32; 3],
    max_dist_cm: f32,
    ignores: &[usize],
) -> Option<TracedCreature> {
    let (Some(dino_cls_fn), Some(get_all), Some(free_fn)) = (f.dino_class, f.get_all_actors, f.free) else {
        return None;
    };
    let cls = unsafe { dino_cls_fn() };
    if (cls as usize) < 0x10000 {
        return None;
    }
    let mut arr = TArray::<*mut c_void>::empty();
    unsafe { get_all(world, cls, &mut arr) };
    if (arr.data as usize) < 0x10000 || arr.num <= 0 || arr.num > 4096 {
        if (arr.data as usize) >= 0x10000 {
            unsafe { free_fn(arr.data.cast()) };
        }
        return None;
    }

    let mut actors: Vec<*mut c_void> = Vec::with_capacity(64);
    let mut cands: Vec<DinoRayCandidate> = Vec::with_capacity(64);
    for i in 0..arr.num as usize {
        let actor = unsafe { *arr.data.add(i) };
        let addr = actor as usize;
        if addr < 0x10000 || ignores.contains(&addr) {
            continue;
        }
        let Some(center) = actor_location(actor).filter(|p| p.iter().all(|v| v.is_finite())) else {
            continue;
        };
        // Fast bounding-sphere pre-filter skips >99% of dinos before chasing bIsDead or CapsuleComponent.
        if !rough_ray_sphere_hit(ray_origin, ray_dir, max_dist_cm, center, 1200.0, CROSSHAIR_CONE_DEG) {
            continue;
        }
        if (unsafe { read::<u8>(actor, APRIMAL_CHAR_B_IS_DEAD_OFF) } & APRIMAL_CHAR_B_IS_DEAD_MASK) != 0 {
            continue;
        }
        let bounds = unsafe { read_actor_bounds(actor) };
        let idx = actors.len();
        actors.push(actor);
        cands.push(DinoRayCandidate { index: idx, center, bounds });
    }
    unsafe { free_fn(arr.data.cast()) };

    let picked = pick_crosshair_dino(ray_origin, ray_dir, max_dist_cm, &cands, CROSSHAIR_CONE_DEG)?;
    let actor = actors[picked];
    let center = cands[picked].center;
    unsafe { inspect_dino_actor(f, pc, actor, center, "capsule cone") }
}

/// Whether the player's eye sees a world point: no terrain, structure or creature in the way. `None`
/// until the game's trace calls are resolved.
pub(crate) fn sight(pc: *mut c_void) -> Option<impl Fn([f32; 3]) -> bool> {
    let f = FNS.get()?;
    GamePtr::<c_void>::from_ptr(pc)?;
    let world = unsafe { (f.get_world)(pc) };
    if (world as usize) < 0x10000 {
        return None;
    }
    let mut eye = [0f32; 3];
    let mut rot = [0f32; 3];
    unsafe { (f.get_view_point)(pc, &mut eye, &mut rot) };
    let survivor = crate::ue::player_character(pc).map_or(0, |s| s.ptr() as usize);
    let ignores = collect_trace_ignore_list(&[pawn_of(pc) as usize, survivor]);
    let apart = move |a: [f32; 3], b: [f32; 3]| (0..3).map(|i| (a[i] - b[i]) * (a[i] - b[i])).sum::<f32>().sqrt();
    Some(move |point: [f32; 3]| {
        // What is struck right beside the point is the ground or body the light sits on.
        let reach = apart(eye, point) - 40.0;
        eye.iter().all(|v| v.is_finite())
            && [ECC_VISIBILITY, ECC_PAWN_MESH_TRACE].into_iter().all(|channel| {
                unsafe { run_single_trace(f, world, &eye, &point, channel, &ignores) }.is_none_or(|(_, hit)| apart(eye, hit) >= reach)
            })
    })
}

/// Runs `GetPlayerViewPoint` + `UWorld::LineTraceSingle` (`ECC_Weapon` = 5, which hits BOTH
/// `DinoPawnMesh` and terrain/structures, plus `ECC_PawnMeshTrace` = 20 and `ECC_Visibility` = 2
/// fallback) AND crosshair ray-vs-capsule fallback over `APrimalDinoCharacter` so middle-mouse
/// pings ALWAYS detect dinos cleanly.
unsafe fn trace_crosshair(f: &TraceFns, pc: *mut c_void) -> (Option<[f32; 3]>, Option<TracedCreature>) {
    let world = unsafe { (f.get_world)(pc) };
    if (world as usize) < 0x10000 {
        return (None, None);
    }
    let mut view_loc = [0f32; 3];
    let mut view_rot = [0f32; 3];
    unsafe { (f.get_view_point)(pc, &mut view_loc, &mut view_rot) };
    if !view_loc.iter().all(|v| v.is_finite()) || !view_rot.iter().all(|v| v.is_finite()) {
        return (None, None);
    }
    let ray_dir = forward_from_rotator(view_rot[0], view_rot[1]);
    let reach = TRACE_DIST_CM * if crate::spell_book::held_tier() >= 3 { TEK_BOOK_REACH } else { 1.0 };
    let end = trace_end(view_loc, view_rot[0], view_rot[1], reach);

    let pawn = pawn_of(pc) as usize;
    let survivor = crate::ue::player_character(pc).map_or(0, |s| s.ptr() as usize);
    let weak_dino = |off: usize| -> usize {
        GamePtr::<u8>::new(survivor)
            .and_then(|s| GamePtr::<u8>::new(s.addr() + off))
            .zip(f.weak_get)
            .map(|(wp, wg)| unsafe { wg(wp.as_ptr().cast()) } as usize)
            .unwrap_or(0)
    };
    let riding_dino = weak_dino(AShooterCharacter_RidingDino);
    let mounted_dino = weak_dino(APrimalCharacter_MountedDino);
    // Walk RootComponent->AttachParent->GetOwner() up to 2 hops so passengers seated on a
    // multi-seat dino or platform-saddle seat never accidentally ping their own mount.
    let mut attach_ancestors = [0usize; 2];
    if let (Some(mut cur), Some(get_owner)) = (GamePtr::<u8>::new(survivor), f.comp_get_owner) {
        for slot in &mut attach_ancestors {
            let Some(root) = cur.read_at::<usize>(AActor_RootComponent).and_then(GamePtr::<u8>::new) else {
                break;
            };
            let Some(parent_comp) = root.read_at::<usize>(USceneComponent_AttachParent).and_then(GamePtr::<u8>::new) else {
                break;
            };
            let Some(owner) = GamePtr::<u8>::from_ptr(unsafe { get_owner(parent_comp.as_ptr().cast()) }.cast()) else {
                break;
            };
            if owner.addr() == cur.addr() {
                break;
            }
            *slot = owner.addr();
            cur = owner;
        }
    }
    let ignores = collect_trace_ignore_list(&[
        pawn,
        survivor,
        riding_dino,
        mounted_dino,
        attach_ancestors[0],
        attach_ancestors[1],
    ]);

    let dist_from_view = |p: [f32; 3]| -> f32 {
        let dx = p[0] - view_loc[0];
        let dy = p[1] - view_loc[1];
        let dz = p[2] - view_loc[2];
        (dx * dx + dy * dy + dz * dz).sqrt()
    };

    // 1. Primary trace on `ECC_Weapon (5)` — blocks both dino meshes AND terrain/structures.
    let weapon_hit = unsafe { run_single_trace(f, world, &view_loc, &end, ECC_WEAPON, &ignores) };
    if let Some((ref hit, pt)) = weapon_hit {
        let actor = unsafe { extract_hit_actor(f, hit.0.as_ptr()) };
        if let Some(c) = unsafe { inspect_dino_actor(f, pc, actor, pt, "weapon trace") } {
            return (Some(pt), Some(c));
        }
    }

    // Determine closest world geometry hit (preferring `ECC_Weapon`, falling back to `ECC_Visibility`).
    let world_pt = weapon_hit.map(|(_, pt)| pt).or_else(|| {
        unsafe { run_single_trace(f, world, &view_loc, &end, ECC_VISIBILITY, &ignores) }.map(|(_, pt)| pt)
    });
    let world_dist = world_pt.map(dist_from_view).unwrap_or(reach);

    // 2. Direct dino mesh channel (`ECC_PawnMeshTrace = 20`, clipped to `world_dist + 150 cm`).
    let pawn_end = trace_end(view_loc, view_rot[0], view_rot[1], (world_dist + 150.0).min(reach));
    if let Some((hit, pt)) = unsafe { run_single_trace(f, world, &view_loc, &pawn_end, ECC_PAWN_MESH_TRACE, &ignores) } {
        if dist_from_view(pt) <= world_dist + 150.0 {
            let actor = unsafe { extract_hit_actor(f, hit.0.as_ptr()) };
            if let Some(c) = unsafe { inspect_dino_actor(f, pc, actor, pt, "pawn-mesh trace") } {
                return (Some(pt), Some(c));
            }
        }
    }

    // 3. Crosshair ray-vs-capsule + 1.8° cone fallback (catches tiny Dodos/Compys, flyers, and
    //    dinos partially behind foliage/grass while respecting solid world occlusion).
    if let Some(c) = unsafe {
        find_dino_by_capsule_cone(f, world, pc, view_loc, ray_dir, world_dist, &ignores)
    } {
        return (Some(c.center), Some(c));
    }

    (world_pt, None)
}

/// What a player holding a Dino Book is aiming at right now.
#[derive(Clone, Debug)]
pub(crate) enum BookAimHit {
    Dino {
        dino_key: u64,
        pos: [f32; 3],
        normal: [f32; 3],
        yaw_deg: f32,
        species_class: String,
        level: u16,
        is_shiny: bool,
        is_tribe_or_own: bool,
    },
    Ground {
        pos: [f32; 3],
        normal: [f32; 3],
        yaw_deg: f32,
    },
}

fn hit_normal(hit: &HitBuf) -> [f32; 3] {
    let off = crate::game::field::FHitResult_ImpactNormal;
    let f = |i: usize| f32::from_le_bytes([hit.0[off + i], hit.0[off + i + 1], hit.0[off + i + 2], hit.0[off + i + 3]]);
    let n = [f(0), f(4), f(8)];
    if n.iter().all(|v| v.is_finite()) && (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]) > 0.25 {
        n
    } else {
        [0.0, 0.0, 1.0]
    }
}

/// Reuses the crosshair trace so Dino Books share exact UE4 ray/capsule hit detection with pings.
pub(crate) fn trace_book_aim(pc: *mut c_void, max_dist_cm: f32) -> Option<BookAimHit> {
    let f = FNS.get()?;
    let (pt_opt, creature_opt) = unsafe { trace_crosshair(f, pc) };
    let mut view_loc = [0f32; 3];
    let mut view_rot = [0f32; 3];
    unsafe { (f.get_view_point)(pc, &mut view_loc, &mut view_rot) };
    let facing = if view_rot[1].is_finite() { view_rot[1] } else { 0.0 };
    if let Some(c) = creature_opt {
        let dist = (0..3).map(|i| (c.center[i] - view_loc[i]).powi(2)).sum::<f32>().sqrt();
        if dist <= max_dist_cm && (c.dino_id1 != 0 || c.dino_id2 != 0) {
            let mut actor = 0usize;
            if let (Some(wa), Some(wg)) = (c.weak_actor, f.weak_get) {
                actor = unsafe { wg(wa.as_ptr().cast()) } as usize;
            }
            let species_class = if actor >= 0x10000 { crate::agent::ui::class_name(actor) } else { c.display.clone() };
            let mut buff_classes = Vec::new();
            if actor >= 0x10000
                && let Some(actor_ptr) = GamePtr::<u8>::new(actor)
                && let Some(data_addr) = actor_ptr.read_at::<usize>(crate::game::field::APrimalCharacter_Buffs)
                && let Some(num) = actor_ptr.read_at::<i32>(crate::game::field::APrimalCharacter_Buffs + 8)
                && num > 0
                && num <= 128
                && let Some(data) = GamePtr::<usize>::new(data_addr)
            {
                for i in 0..num as usize {
                    if let Some(buff) = data.read_at::<usize>(i * 8).filter(|&b| GamePtr::<c_void>::new(b).is_some()) {
                        buff_classes.push(crate::agent::ui::class_name(buff));
                    }
                }
            }
            let buff_refs: Vec<&str> = buff_classes.iter().map(String::as_str).collect();
            let is_shiny = ark_contracts::spell_book::is_shiny_markers(&buff_refs, &[c.display.as_str()], &species_class);
            let dino_key = (u64::from(c.dino_id1) << 32) | u64::from(c.dino_id2);
            let fallback_ground = if c.bounds.half_height_uu > 0.0 {
                [c.center[0], c.center[1], c.center[2] - c.bounds.half_height_uu]
            } else {
                pt_opt.unwrap_or(c.center)
            };
            let world = unsafe { (f.get_world)(pc) };
            let pawn = pawn_of(pc) as usize;
            let mut ignores = collect_trace_ignore_list(&[pawn]);
            if actor >= 0x10000 {
                ignores.push(actor);
            }
            let down_start = [c.center[0], c.center[1], c.center[2] + 40.0];
            let down_end = [c.center[0], c.center[1], c.center[2] - c.bounds.half_height_uu.max(80.0) - 220.0];
            let (ground_pos, normal) = unsafe { run_single_trace(f, world, &down_start, &down_end, ECC_WEAPON, &ignores) }
                .map(|(hit, loc)| {
                    let ok_loc = if loc.iter().all(|v| v.is_finite()) { loc } else { fallback_ground };
                    (ok_loc, hit_normal(&hit))
                })
                .unwrap_or((fallback_ground, [0.0, 0.0, 1.0]));
            return Some(BookAimHit::Dino {
                dino_key,
                pos: ground_pos,
                normal,
                yaw_deg: facing,
                species_class,
                level: c.level.min(u32::from(u16::MAX)) as u16,
                is_shiny,
                is_tribe_or_own: matches!(c.kind, CreatureKind::Tamed),
            });
        }
    }
    let pos = pt_opt?;
    let dist = (0..3).map(|i| (pos[i] - view_loc[i]).powi(2)).sum::<f32>().sqrt();
    if !dist.is_finite() || dist > max_dist_cm {
        return None;
    }
    let world = unsafe { (f.get_world)(pc) };
    let end = trace_end(view_loc, view_rot[0], view_rot[1], (dist + 60.0).min(max_dist_cm));
    let pawn = pawn_of(pc) as usize;
    let ignores = collect_trace_ignore_list(&[pawn]);
    let normal = unsafe { run_single_trace(f, world, &view_loc, &end, ECC_WEAPON, &ignores) }
        .map(|(hit, _)| hit_normal(&hit))
        .unwrap_or([0.0, 0.0, 1.0]);
    Some(BookAimHit::Ground { pos, normal, yaw_deg: facing })
}

/// Game thread, every tick while joined to a server speaking our `arkmods` channel.
pub fn tick(pc: *mut c_void, send: impl Fn(&str)) {
    let Some(f) = FNS.get() else { return };
    let cfg = settings::snapshot().ping;

    // Drain any pings clicked inside our interactive full map first.
    let map_pings = {
        let mut st = STATE.lock().unwrap();
        st.pings.retain(|e| e.born.elapsed().as_secs_f32() <= e.ping.duration_s + 1.0);
        std::mem::take(&mut st.queued_map_pings)
    };
    for pos in map_pings {
        send(&encode_send_cmd(pos, &cfg.color_hex, cfg.duration_s));
    }

    // Quick middle click ALWAYS pings what you're looking at (a dino or the ground;
    // never drops a waypoint) whether the hold wheel opt is on or off. Hold middle mouse opens the
    // command wheel with Waypoint and Ping side by side.
    let wheel_owns = crate::wheel::owns_ping_key();
    let modifiers_held = is_key_down(0x10) || is_key_down(0x11) || is_key_down(0x12);
    let down = !wheel_owns && cfg.enabled && cfg.key_vk > 0 && !modifiers_held && is_key_down(cfg.key_vk);
    let direct_click = {
        let mut st = STATE.lock().unwrap();
        let was = std::mem::replace(&mut st.key_down, down);
        down && !was
    };
    let wheel_quick_ping = crate::wheel::take_quick_ping();
    let wheel_waypoint = crate::wheel::take_waypoint_order();
    let wheel_ping = crate::wheel::take_ping_order();
    let action = resolve_middle_action(
        cfg.enabled,
        wheel_owns,
        direct_click,
        wheel_quick_ping.is_some(),
        wheel_ping.is_some(),
        wheel_waypoint.is_some(),
    );
    let captured = match action {
        Some(MiddleAction::Ping) => wheel_ping.or(wheel_quick_ping).flatten(),
        Some(MiddleAction::Waypoint) => wheel_waypoint.flatten(),
        None => None,
    };

    if let Ok(mut sent) = BENCH_SENT_AT.try_lock() {
        if sent.is_some_and(|t| t.elapsed().as_secs() >= 10) {
            *sent = None;
            crate::log("pings: server did not relay ping within 10 s (ping relay not loaded on server?)");
            crate::diag::event(
                "ping_failed",
                "server did not relay ping within 10 s (ping relay not loaded on server?)",
                "",
            );
        }
    }
    if let Ok(mut rx) = PING_RECEIVED_AT.try_lock() {
        if rx.is_some_and(|(id, t)| !ping_was_logged_drawn(id) && t.elapsed().as_secs() >= 10) {
            *rx = None;
            crate::log("pings: ping received from server but AShooterHUD::DrawHUD did not draw it within 10 s");
            crate::diag::event("ping_failed", "ping received from server but HUD did not draw it within 10 s", "");
        }
    }

    let bench_req = BENCH_TRIGGER.swap(false, Relaxed);
    if action.is_none() && !bench_req {
        return;
    }
    if !bench_req && !ark_has_focus() {
        return;
    }

    let gate = unsafe { read_gate_state(f, pc, cfg.enabled || bench_req, if bench_req { 0 } else { cfg.key_vk }) };
    if let Some(why) = is_ping_blocked(gate) {
        crate::log(&format!("pings: ping ignored: {why}"));
        if bench_req {
            BENCH_TRIGGER.store(true, Relaxed);
        }
        return;
    }

    let aim = if let Some(cap) = captured {
        cap
    } else {
        let (hit, creature) = unsafe { trace_crosshair(f, pc) };
        CapturedAim {
            hit,
            creature,
            fallback: player_location(pc),
            press_at: Instant::now(),
            trace_us: 0,
            local_id: None,
        }
    };
    if action == Some(MiddleAction::Waypoint) && !bench_req {
        let wp_pos_and_name = if let Some(c) = &aim.creature {
            Some((c.center, format!("{} Lv{}", c.display, c.level)))
        } else {
            resolve_ping_position(aim.hit, aim.fallback).map(|(pos, _)| (pos, String::new()))
        };
        if let Some((pos, def_name)) = wp_pos_and_name
            && crate::map::open_quick_waypoint_at(pos, &def_name)
        {
            crate::log(&format!(
                "pings: command wheel Waypoint -> shared waypoint at {:.0} {:.0} {:.0}",
                pos[0], pos[1], pos[2]
            ));
            return;
        }
        // No spot to pin or the custom map UI is off: fall back to a ping.
    }
    if bench_req {
        if let Ok(mut sent) = BENCH_SENT_AT.lock() {
            *sent = Some(Instant::now());
        }
    }
    commit_local_preview(pc, Some(aim), &cfg, |cmd| {
        send(cmd);
        None
    });
}

/// Clears session pings and restores any active CustomDepth 3D dino outlines when
/// disconnecting from a server or deactivating for hot-swap.
pub fn forget() {
    LAST_DRAWN_ID.store(0, Relaxed);
    if let Ok(mut seen) = LOGGED_DRAWN_IDS.lock() {
        seen.clear();
    }
    HUD_FRAMES_UNPROJECTED.store(0, Relaxed);
    if let Ok(mut s) = BENCH_SENT_AT.lock() {
        *s = None;
    }
    if let Ok(mut rx) = PING_RECEIVED_AT.lock() {
        *rx = None;
    }
    if let Ok(mut c) = ACTION_MAPPINGS_CACHE.lock() {
        *c = None;
    }
    if let Ok(mut c) = FRAME_GATE_CACHE.lock() {
        *c = None;
    }
    if let Ok(mut c) = HOTBAR_CACHE.lock() {
        *c = None;
    }
    let outlined = if let Ok(mut st) = STATE.lock() {
        st.pings.clear();
        st.queued_map_pings.clear();
        st.in_flight.clear();
        st.own_server_id = None;
        st.local_ps_ptr = 0;
        st.key_down = false;
        st.taming_rates = TamingRates::default();
        std::mem::take(&mut st.outlined_meshes)
    } else {
        Vec::new()
    };
    if !outlined.is_empty()
        && let Some(f) = FNS.get()
        && let Some(wg) = f.weak_get
    {
        for weak in &outlined {
            let mesh = unsafe { wg(weak.as_ptr().cast()) };
            if (mesh as usize) >= 0x10000 {
                unsafe { apply_custom_depth_outline(f, mesh, false, 0) };
            }
        }
    }
}

#[cfg(test)]
mod tests;
