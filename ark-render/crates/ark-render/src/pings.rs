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
    FString, TArray, actor_location, ark_has_focus, is_key_down, pawn_of, player_location, read,
    read_fstring, sym,
};
use core::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

const SYM_GET_VIEW_POINT: &str =
    "?GetPlayerViewPoint@AShooterPlayerController@@UEBAXAEAVFVector@@AEAVFRotator@@@Z";
const SYM_GET_PLAYER_CHAR: &str =
    "?GetPlayerCharacter@AShooterPlayerController@@QEBAPEAVAShooterCharacter@@XZ";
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
/// `APrimalDinoCharacter::bForceDisablingTaming` (`+0x1500` bit 30, verified in `FDetermineBitMask_APrimalDinoCharacter_bForceDisablingTaming` & `CanTame`).
const DINO_B_FORCE_DISABLE_TAMING_OFF: usize = 0x1500;
const DINO_B_FORCE_DISABLE_TAMING_MASK: u32 = 1 << 30;
/// Standard 100% ARK weapon torpor values (matching Dododex & `crates/panel/src/bob.rs`).
pub const TORPOR_BOW_ARROW: f32 = 90.0;
pub const TORPOR_XBOW_ARROW: f32 = 157.5;
pub const TORPOR_TRANQ_DART: f32 = 221.0;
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

/// Pure knockout-tameability check: false for Alphas, Bosses, untameables, and passive-only tames.
pub fn is_dino_knockout_tameable(
    can_be_tamed: bool,
    force_disable_taming: bool,
    prevent_sleeping_tame: bool,
    is_boss: bool,
    kind: CreatureKind,
) -> bool {
    can_be_tamed
        && !force_disable_taming
        && !prevent_sleeping_tame
        && !is_boss
        && kind != CreatureKind::Alpha
}

/// Exact tranq shots remaining for 100% primitive Bow, Crossbow, and Longneck Tranq Dart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TranqShots {
    pub bow: u32,
    pub xbow: u32,
    pub dart: u32,
}

/// Computes live tranq shots remaining from current & max torpor using standard 100% ARK values:
/// Bow (Tranq Arrow) = 90.0, Crossbow (Tranq Arrow) = 157.5, Longneck (Tranq Dart) = 221.0.
pub fn compute_tranq_shots(cur_torpor: f32, max_torpor: f32) -> TranqShots {
    if !max_torpor.is_finite() || max_torpor <= 0.0 {
        return TranqShots { bow: 0, xbow: 0, dart: 0 };
    }
    let cur = if cur_torpor.is_finite() { cur_torpor.max(0.0) } else { 0.0 };
    let remaining = (max_torpor - cur).max(0.0);
    if remaining <= 0.0 {
        return TranqShots { bow: 0, xbow: 0, dart: 0 };
    }
    let shots = |per: f32| ((remaining / per).ceil() as u32).max(1);
    TranqShots {
        bow: shots(TORPOR_BOW_ARROW),
        xbow: shots(TORPOR_XBOW_ARROW),
        dart: shots(TORPOR_TRANQ_DART),
    }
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
            let default_tameable =
                !matches!(kind, CreatureKind::Alpha | CreatureKind::Tamed | CreatureKind::Ally | CreatureKind::Enemy);
            let tameable = parts
                .get(idx + 5)
                .map(|s| match s.trim().to_ascii_lowercase().as_str() {
                    "1" | "true" | "t" | "yes" => true,
                    "0" | "false" | "f" | "no" => false,
                    _ => default_tameable,
                })
                .unwrap_or(default_tameable);
            Some(CreatureTag {
                dino_id1,
                dino_id2,
                label,
                kind,
                sex,
                cur_torpor: 0.0,
                max_torpor,
                tameable,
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
/// (`ping x y z rrggbb dur_s dino=id1:id2:kind:lv:name:sex:max_torpor:tameable`).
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
    let tame_flag = if tameable { 1 } else { 0 };
    format!("{base}:{}:{torpor_int}:{tame_flag}", sex.wire())
}

/// Cleans a UE4 dino Blueprint class name (e.g. `Rex_Character_BP_C`, `MegaRaptor_Character_BP_C`)
/// into a readable species name (`Rex`, `Alpha Raptor`).
pub fn clean_species_name(raw: &str) -> String {
    let mut s = raw.trim();
    for suffix in ["_Character_BP_C", "_Character_BP", "Character_BP_C", "_BP_C", "_C"] {
        if let Some(stripped) = s.strip_suffix(suffix) {
            s = stripped;
            break;
        }
    }
    let alpha_prefix = s
        .strip_prefix("Mega")
        .filter(|rest| rest.chars().next().is_some_and(|c| c.is_ascii_uppercase()));
    let owned = if let Some(rest) = alpha_prefix {
        format!("Alpha {rest}")
    } else {
        s.to_string()
    };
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

    // 3. Wild Alpha / Boss creatures.
    let desc_lo = input.descriptive.to_ascii_lowercase();
    let cls_lo = input.class_name.to_ascii_lowercase();
    if input.is_boss
        || desc_lo.contains("alpha")
        || cls_lo.starts_with("mega")
        || cls_lo.contains("alpha")
        || cls_lo.contains("boss")
    {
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
pub fn collect_trace_ignore_actors(pawn: usize, survivor: usize, riding_dino: usize) -> Vec<usize> {
    let mut out = Vec::with_capacity(3);
    for a in [pawn, survivor, riding_dino] {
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

/// Pure UI/input gate for pinging. Deliberately allows riding flyers and dinos!
#[derive(Clone, Copy, Debug, Default)]
pub struct PingGateState {
    pub enabled: bool,
    pub pawn_present: bool,
    pub show_mouse_cursor: bool,
    pub opened_inventory: bool,
    pub opened_hub_ui: bool,
    pub radial_selector: bool,
    pub ui_consuming_input: bool,
    pub map_interactive_open: bool,
}

pub fn is_ping_blocked(g: PingGateState) -> Option<&'static str> {
    if !g.enabled {
        return Some("pings disabled in settings");
    }
    if !g.pawn_present {
        return Some("no active pawn");
    }
    if g.map_interactive_open {
        return Some("interactive map cursor open");
    }
    if g.ui_consuming_input {
        return Some("ARK UI is consuming input");
    }
    if g.show_mouse_cursor {
        return Some("mouse cursor is showing");
    }
    if g.opened_inventory {
        return Some("inventory is open");
    }
    if g.opened_hub_ui {
        return Some("hub UI is open");
    }
    if g.radial_selector {
        return Some("radial menu is open");
    }
    None
}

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
type GetPlayerCharFn = unsafe extern "system" fn(*const c_void) -> *mut c_void;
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
    get_player_char: Option<GetPlayerCharFn>,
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
    born: Instant,
}

struct State {
    pings: Vec<LivePingEntry>,
    /// Weak pointers (`[ObjectIndex, ObjectSerialNumber]`) to `USkeletalMeshComponent`s we enabled
    /// CustomDepth on, so we cleanly restore `SetRenderCustomDepth(false)` on expiry/replace/hot-swap.
    outlined_meshes: Vec<[i32; 2]>,
    key_down: bool,
    last_press_at: Option<Instant>,
    queued_map_pings: Vec<[f32; 3]>,
}

const DOUBLE_MIDDLE_CLICK_WP_MS: u128 = 360;

static STATE: Mutex<State> = Mutex::new(State {
    pings: Vec::new(),
    outlined_meshes: Vec::new(),
    key_down: false,
    last_press_at: None,
    queued_map_pings: Vec::new(),
});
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
        .find(|e| e.ping.id == ping_id)
        .and_then(|e| e.creature.as_ref().map(|c| (c.label.clone(), c.kind)))
}

fn active_render_pings() -> Vec<RenderPing> {
    let Ok(st) = STATE.try_lock() else {
        return Vec::new();
    };
    st.pings
        .iter()
        .filter_map(|e| {
            let age = e.born.elapsed().as_secs_f32();
            (age <= e.ping.duration_s).then(|| RenderPing {
                active: ActivePing { ping: e.ping.clone(), age_s: age },
                creature: e.creature.clone(),
                bounds: e.bounds,
            })
        })
        .collect()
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
            get_player_char: sym(SYM_GET_PLAYER_CHAR).map(|p| std::mem::transmute(p)),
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

/// Draws the compact, restraint-first ARK glass taming card right beside a pinged dino's brackets.
#[allow(clippy::too_many_arguments)]
fn draw_creature_taming_card(
    list: &mut DrawList,
    bracket: CreatureBracket,
    creature: &CreatureTag,
    dist_text: &str,
    accent: Color,
    fade: f32,
    scale: f32,
) {
    let title = format_card_title(&creature.label);
    let sex_lbl = creature.sex.badge_label();
    let chip = creature.kind.card_chip_label();
    let text_scale = 0.78 * scale;
    let sub_scale = 0.74 * scale;

    enum Row2Kind {
        Tranq(String),
        Unconscious(String),
        Untameable,
    }

    let (row2, torpor_ratio): (Option<Row2Kind>, Option<f32>) = if creature.kind == CreatureKind::Unconscious {
        let text = if creature.max_torpor > 0.5 {
            format!(
                "UNCONSCIOUS  Torpor {:.0} / {:.0}",
                creature.cur_torpor.max(0.0),
                creature.max_torpor
            )
        } else {
            "UNCONSCIOUS".to_string()
        };
        let ratio = (creature.max_torpor > 0.5).then(|| (creature.cur_torpor / creature.max_torpor).clamp(0.0, 1.0));
        (Some(Row2Kind::Unconscious(text)), ratio)
    } else if matches!(creature.kind, CreatureKind::Hostile | CreatureKind::Passive)
        && creature.tameable
        && creature.max_torpor > 0.5
    {
        let shots = compute_tranq_shots(creature.cur_torpor, creature.max_torpor);
        let text = format!("Bow {}  |  Xbow {}  |  Dart {}", shots.bow, shots.xbow, shots.dart);
        let ratio = (creature.cur_torpor > 1.0).then(|| (creature.cur_torpor / creature.max_torpor).clamp(0.0, 1.0));
        (Some(Row2Kind::Tranq(text)), ratio)
    } else if creature.kind == CreatureKind::Alpha
        || (matches!(creature.kind, CreatureKind::Hostile | CreatureKind::Passive) && !creature.tameable)
    {
        (Some(Row2Kind::Untameable), None)
    } else {
        (None, None)
    };

    let (title_w, _) = list.measure_text(&title, FontKind::Small, text_scale);
    let sex_slot_w = if sex_lbl.is_some() { 20.0 * scale } else { 0.0 };
    let (chip_w, _) = list.measure_text(chip, FontKind::Small, 0.70 * scale);
    let (dist_w, _) = list.measure_text(dist_text, FontKind::Small, 0.70 * scale);
    let row1_w = title_w + sex_slot_w + chip_w + dist_w + 26.0 * scale;

    let row2_str = match &row2 {
        Some(Row2Kind::Tranq(s)) | Some(Row2Kind::Unconscious(s)) => Some(s.as_str()),
        Some(Row2Kind::Untameable) => Some("Untameable"),
        None => None,
    };
    let row2_w = row2_str.map_or(0.0, |s| list.measure_text(s, FontKind::Small, sub_scale).0 + 8.0 * scale);

    let pad_x = 10.0 * scale;
    let card_w = (row1_w.max(row2_w) + pad_x * 2.0).clamp(138.0 * scale, (list.clip_x * 0.42).max(160.0));
    let has_bar = torpor_ratio.is_some();
    let card_h = if row2.is_some() {
        (if has_bar { 44.0 } else { 40.0 }) * scale
    } else {
        24.0 * scale
    };

    let (cx, cy) = layout_taming_card(bracket, card_w, card_h, list.clip_x, list.clip_y);

    // Compact dark translucent ARK glass panel + crisp rim + 2 px status-colored left accent bar.
    list.fill_rect(cx, cy, card_w, card_h, Color::hex(0x031822, 0.84 * fade));
    list.stroke_rect(cx, cy, card_w, card_h, 1.0, palette::ARK_RIM.with_alpha(0.62 * fade));
    list.fill_rect(cx, cy, 2.5 * scale, card_h, accent.with_alpha(0.96 * fade));

    // Row 1: Title + optional crisp M/F badge + status chip + distance.
    let row1_y = cy + 12.0 * scale;
    let mut cur_x = cx + pad_x;
    list.draw_styled_text(
        cur_x,
        row1_y,
        &title,
        TextStyle::UiSemiBold,
        FontKind::Small,
        text_scale,
        palette::ARK_UI_TEXT.with_alpha(0.98 * fade),
        TextAlign::Left,
        true,
    );
    cur_x += title_w + 6.0 * scale;

    if let Some(sex_txt) = sex_lbl {
        let sex_col = creature.sex.badge_color(0.98 * fade);
        let bw = 15.0 * scale;
        let bh = 14.0 * scale;
        list.fill_rect(cur_x, row1_y - bh * 0.5, bw, bh, sex_col.with_alpha(0.18 * fade));
        list.stroke_rect(cur_x, row1_y - bh * 0.5, bw, bh, 1.0, sex_col.with_alpha(0.75 * fade));
        list.draw_styled_text(
            cur_x + bw * 0.5,
            row1_y,
            sex_txt,
            TextStyle::UiSemiBold,
            FontKind::Small,
            0.72 * scale,
            sex_col,
            TextAlign::Center,
            true,
        );
        cur_x += bw + 6.0 * scale;
    }

    list.draw_styled_text(
        cur_x,
        row1_y,
        chip,
        TextStyle::UiSemiBold,
        FontKind::Small,
        0.70 * scale,
        accent.with_alpha(0.96 * fade),
        TextAlign::Left,
        true,
    );
    cur_x += chip_w + 7.0 * scale;

    list.draw_styled_text(
        cur_x,
        row1_y,
        dist_text,
        TextStyle::HudShadowed,
        FontKind::Small,
        0.70 * scale,
        palette::TEXT_MUTED.with_alpha(0.90 * fade),
        TextAlign::Left,
        true,
    );

    // Row 2: Live tranq shot counts / Unconscious torpor / Untameable.
    if let Some(r2) = row2 {
        let row2_y = cy + 29.0 * scale;
        let (txt, col) = match &r2 {
            Row2Kind::Tranq(s) => (s.as_str(), Color::hex(0xFFE0A3, 0.96 * fade)),
            Row2Kind::Unconscious(s) => (s.as_str(), Color::hex(0xD8A8FF, 0.96 * fade)),
            Row2Kind::Untameable => ("Untameable", palette::TEXT_MUTED.with_alpha(0.86 * fade)),
        };
        list.draw_styled_text(
            cx + pad_x,
            row2_y,
            txt,
            TextStyle::StatValue,
            FontKind::Small,
            sub_scale,
            col,
            TextAlign::Left,
            true,
        );
    }

    // Subtle thin purple torpor progress bar along the bottom edge once torpor is active.
    if let Some(ratio) = torpor_ratio {
        let bar_h = 3.0 * scale;
        let bar_x = cx + 2.5 * scale;
        let bar_w = (card_w - 2.5 * scale).max(1.0);
        let bar_y = cy + card_h - bar_h;
        list.fill_rect(bar_x, bar_y, bar_w, bar_h, Color::hex(0x1E1033, 0.78 * fade));
        let fill_w = (bar_w * ratio).clamp(0.0, bar_w);
        if fill_w > 0.5 {
            list.fill_rect(bar_x, bar_y, fill_w, bar_h, Color::hex(0xB56BFF, 0.92 * fade));
        }
    }
}

/// Pure platform-independent ping renderer emitting `DrawCmd` primitives into `DrawList`
/// (shared identically between live UE4 `AShooterHUD::DrawHUD` and offline tests).
/// Ground pings render a crisp downward chevron; creature pings render restrained ARK-native
/// target corner brackets + compact downward chevron + side taming card (ZERO `CircleGlow`,
/// card positioned strictly outside the brackets).
pub fn draw_render_pings_to_list(
    list: &mut DrawList,
    pings: &[RenderPing],
    vp: &[[f32; 4]; 4],
    player_pos: Option<[f32; 3]>,
    cfg: &PingSettings,
) -> Vec<(Ping, f32, f32, String)> {
    let mut drawn = Vec::new();
    let scale = cfg.scale.clamp(0.6, 2.0);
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

        match proj {
            ProjectedPing::OnScreen { x, y } => {
                if let Some(creature) = &rp.creature {
                    let bracket = project_creature_bracket(p.pos, rp.bounds, vp, list.clip_x, list.clip_y)
                        .unwrap_or(CreatureBracket { cx: x, cy: y, half_w: 18.0, half_h: 18.0 });
                    draw_corner_brackets(
                        list,
                        bracket,
                        fill.with_alpha(0.88 * fade),
                        Color::hex(0x00080D, 0.62 * fade),
                    );
                    let bob = (age * 3.8).sin().abs() * 2.5 * scale;
                    let top_y = bracket.cy - bracket.half_h;
                    list.draw_ping_arrow(bracket.cx, top_y - 3.0 - bob, 0.78 * scale, fill, outline);
                    draw_creature_taming_card(list, bracket, creature, &dist_text, fill, fade, scale);
                    if !p.by.is_empty() {
                        list.draw_styled_text(
                            bracket.cx,
                            bracket.cy + bracket.half_h + 11.0 * scale,
                            &p.by,
                            TextStyle::HudShadowed,
                            FontKind::Small,
                            0.68 * scale,
                            dist_col,
                            TextAlign::Center,
                            true,
                        );
                    }
                    drawn.push((p.clone(), bracket.cx, bracket.cy, dist_text));
                } else {
                    let bob = (age * 4.5).sin().abs() * 3.5 * scale;
                    // Crisp vector ping downward chevron + shadowed text ONLY (ZERO CircleGlow green box!).
                    list.draw_ping_arrow(x, y - bob, scale, fill, outline);

                    let arrow_top_y = y - bob - 24.0 * scale;
                    if !p.by.is_empty() {
                        list.draw_styled_text(
                            x,
                            arrow_top_y - 9.0 * scale,
                            &p.by,
                            TextStyle::UiSemiBold,
                            FontKind::Normal,
                            0.84 * scale,
                            text_col,
                            TextAlign::Center,
                            true,
                        );
                    }

                    list.draw_styled_text(
                        x,
                        y + 13.0 * scale,
                        &dist_text,
                        TextStyle::HudShadowed,
                        FontKind::Small,
                        0.80 * scale,
                        dist_col,
                        TextAlign::Center,
                        true,
                    );
                    drawn.push((p.clone(), x, y, dist_text));
                }
            }
            ProjectedPing::OffScreenEdge { x, y, angle_rad } => {
                if cfg.show_offscreen_edge {
                    list.draw_chevron(x, y, angle_rad, 9.0 * scale, fill, outline);
                    let nudge_x = (list.clip_x * 0.5 - x).signum() * 34.0;
                    let nudge_y = (list.clip_y * 0.5 - y).signum() * 14.0;
                    let lx = (x + nudge_x).clamp(48.0, list.clip_x - 48.0);
                    let ly = (y + nudge_y).clamp(24.0, list.clip_y - 24.0);
                    let edge_lbl = if let Some(creature) = &rp.creature {
                        format!("{}  {}", creature.label, dist_text)
                    } else if p.by.is_empty() {
                        dist_text.clone()
                    } else {
                        format!("{}  {}", p.by, dist_text)
                    };
                    list.draw_styled_text(
                        lx,
                        ly,
                        &edge_lbl,
                        TextStyle::UiSemiBold,
                        FontKind::Small,
                        0.78 * scale,
                        text_col,
                        TextAlign::Center,
                        true,
                    );
                }
                drawn.push((p.clone(), x, y, dist_text));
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
    draw_render_pings_to_list(list, &wrapped, vp, player_pos, cfg)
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
unsafe fn sync_live_creatures(pc: *mut c_void) {
    let (has_creatures, prev_outlined) = {
        let Ok(st) = STATE.try_lock() else {
            return;
        };
        let has_c = st.pings.iter().any(|e| e.creature.is_some());
        if !has_c && st.outlined_meshes.is_empty() {
            return;
        }
        (has_c, st.outlined_meshes.clone())
    };
    if (pc as usize) < 0x10000 {
        return;
    }
    let Some(f) = FNS.get() else { return };

    // If all creature pings expired or were unpinged, cleanly turn off any previously outlined meshes.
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

    let (Some(dino_cls_fn), Some(get_all), Some(free_fn)) = (f.dino_class, f.get_all_actors, f.free) else {
        return;
    };
    let world = unsafe { (f.get_world)(pc) };
    if (world as usize) < 0x10000 {
        return;
    }
    let cls = unsafe { dino_cls_fn() };
    if (cls as usize) < 0x10000 {
        return;
    }

    let mut arr = TArray::<*mut c_void>::empty();
    unsafe { get_all(world, cls, &mut arr) };
    if (arr.data as usize) < 0x10000 || arr.num <= 0 || arr.num > 4096 {
        if (arr.data as usize) >= 0x10000 {
            unsafe { free_fn(arr.data.cast()) };
        }
        // Still clear any previously outlined meshes if all dinos left replication range.
        if !prev_outlined.is_empty() {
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
        }
        return;
    }

    struct LiveDino {
        id1: u32,
        id2: u32,
        pos: [f32; 3],
        bounds: CreatureBounds,
        mesh: *mut c_void,
        dead: bool,
        team: i32,
        is_sleeping: bool,
        is_boss: bool,
        is_carnivore: bool,
        cur_torpor: f32,
        max_torpor: f32,
        sex: DinoSex,
        can_be_tamed: bool,
        force_disable_taming: bool,
        prevent_sleeping_tame: bool,
        level: u32,
    }

    let mut dinos = Vec::with_capacity(arr.num as usize);
    for i in 0..arr.num as usize {
        let actor = unsafe { *arr.data.add(i) };
        if (actor as usize) < 0x10000 {
            continue;
        }
        let Some(pos) = actor_location(actor).filter(|p| p.iter().all(|v| v.is_finite())) else {
            continue;
        };
        let id1 = unsafe { read::<i32>(actor, APrimalDinoCharacter_DinoID1) } as u32;
        let id2 = unsafe { read::<i32>(actor, APrimalDinoCharacter_DinoID2) } as u32;
        let dead = (unsafe { read::<u8>(actor, APRIMAL_CHAR_B_IS_DEAD_OFF) } & APRIMAL_CHAR_B_IS_DEAD_MASK) != 0;
        let team: i32 = unsafe { read(actor, AActor_TargetingTeam) };
        let is_sleeping =
            (unsafe { read::<u8>(actor, APRIMAL_CHAR_B_IS_SLEEPING_OFF) } & APRIMAL_CHAR_B_IS_SLEEPING_MASK) != 0;
        let cur_torpor: f32 = unsafe { read(actor, APRIMAL_CHAR_REP_TORPOR_OFF) };
        let max_torpor: f32 = unsafe { read(actor, APRIMAL_CHAR_REP_MAX_TORPOR_OFF) };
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
        let force_disable_taming = (flags_1500 & DINO_B_FORCE_DISABLE_TAMING_MASK) != 0;
        let sex = classify_dino_sex(uses_gender, is_female);
        let status: *const c_void = unsafe { read(actor, APrimalDinoCharacter_MyCharacterStatusComponent) };
        let level = if (status as usize) >= 0x10000 {
            let base = unsafe { read::<i32>(status, UPrimalCharacterStatusComponent_BaseCharacterLevel) }.max(0) as u32;
            let extra = unsafe { read::<u16>(status, UPrimalCharacterStatusComponent_ExtraCharacterLevel) } as u32;
            base.saturating_add(extra)
        } else {
            0
        };
        let bounds = unsafe { read_actor_bounds(actor) };
        let mesh: *mut c_void = unsafe { read(actor, ACharacter_Mesh) };
        dinos.push(LiveDino {
            id1,
            id2,
            pos,
            bounds,
            mesh,
            dead,
            team,
            is_sleeping,
            is_boss,
            is_carnivore,
            cur_torpor,
            max_torpor,
            sex,
            can_be_tamed,
            force_disable_taming,
            prevent_sleeping_tame,
            level,
        });
    }
    unsafe { free_fn(arr.data.cast()) };

    let mut wanted_meshes: Vec<(*mut c_void, i32)> = Vec::new();
    if let Ok(mut st) = STATE.lock() {
        st.pings.retain_mut(|entry| {
            let expired = entry.born.elapsed().as_secs_f32() > entry.ping.duration_s;
            let Some(tag) = entry.creature.as_mut() else {
                return !expired;
            };
            if expired {
                return false;
            }
            let matched = if tag.dino_id1 != 0 || tag.dino_id2 != 0 {
                dinos.iter().find(|d| d.id1 == tag.dino_id1 && d.id2 == tag.dino_id2)
            } else {
                dinos
                    .iter()
                    .filter(|d| !d.dead)
                    .min_by(|a, b| {
                        let da = (a.pos[0] - entry.ping.pos[0]).powi(2)
                            + (a.pos[1] - entry.ping.pos[1]).powi(2)
                            + (a.pos[2] - entry.ping.pos[2]).powi(2);
                        let db = (b.pos[0] - entry.ping.pos[0]).powi(2)
                            + (b.pos[1] - entry.ping.pos[1]).powi(2)
                            + (b.pos[2] - entry.ping.pos[2]).powi(2);
                        da.total_cmp(&db)
                    })
                    .filter(|d| {
                        let d2 = (d.pos[0] - entry.ping.pos[0]).powi(2)
                            + (d.pos[1] - entry.ping.pos[1]).powi(2)
                            + (d.pos[2] - entry.ping.pos[2]).powi(2);
                        d2 <= 650.0 * 650.0
                    })
            };
            if let Some(d) = matched {
                if d.dead {
                    return false;
                }
                apply_live_creature_position(&mut entry.ping, Some(d.pos));
                entry.bounds = d.bounds;
                if d.cur_torpor.is_finite() && d.cur_torpor >= 0.0 {
                    tag.cur_torpor = d.cur_torpor;
                }
                if d.max_torpor.is_finite() && d.max_torpor > 0.0 {
                    tag.max_torpor = d.max_torpor;
                }
                tag.sex = d.sex;
                update_label_level(&mut tag.label, d.level);
                let torpor_ratio = if d.cur_torpor.is_finite() && d.max_torpor.is_finite() && d.max_torpor > 1.0 {
                    (d.cur_torpor / d.max_torpor).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                if d.is_sleeping && (d.team < WILD_TEAM_MAX || torpor_ratio >= 0.05) {
                    tag.kind = CreatureKind::Unconscious;
                } else if d.team >= WILD_TEAM_MAX {
                    if matches!(tag.kind, CreatureKind::Unconscious | CreatureKind::Hostile | CreatureKind::Passive) {
                        tag.kind = CreatureKind::Tamed;
                    }
                } else if tag.kind == CreatureKind::Unconscious && !d.is_sleeping {
                    tag.kind = if d.is_boss {
                        CreatureKind::Alpha
                    } else if d.is_carnivore {
                        CreatureKind::Hostile
                    } else {
                        CreatureKind::Passive
                    };
                }
                tag.tameable = is_dino_knockout_tameable(
                    d.can_be_tamed,
                    d.force_disable_taming,
                    d.prevent_sleeping_tame,
                    d.is_boss,
                    tag.kind,
                );
                if (d.mesh as usize) >= 0x10000 {
                    wanted_meshes.push((d.mesh, tag.kind.stencil_value()));
                }
            }
            true
        });
    }

    // Clear CustomDepth on any mesh that is no longer actively pinged.
    if let Some(wg) = f.weak_get {
        for weak in &prev_outlined {
            let mesh = unsafe { wg(weak.as_ptr().cast()) };
            if (mesh as usize) >= 0x10000 && !wanted_meshes.iter().any(|&(m, _)| m == mesh) {
                unsafe { apply_custom_depth_outline(f, mesh, false, 0) };
            }
        }
    }

    // Enable CustomDepth + status-colored stencil on all currently pinged dino meshes.
    let mut next_outlined: Vec<[i32; 2]> = Vec::with_capacity(wanted_meshes.len());
    for (mesh, stencil) in wanted_meshes {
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
    unsafe { sync_live_creatures(pc) };
    let pings = active_render_pings();
    if pings.is_empty() {
        return;
    }
    let Some(vp) = ctx.view_projection_matrix() else {
        return;
    };
    let me = player_location(pc);
    let mut list = DrawList::new(ctx.clip_x, ctx.clip_y);
    let drawn = draw_render_pings_to_list(&mut list, &pings, &vp, me, &cfg);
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

/// Handles server `pinged` / `unping` messages on the game thread.
pub fn on_message(verb: &str, arg: &str) {
    let mut st = STATE.lock().unwrap();
    match verb {
        "pinged" => {
            let Some(dp) = decode_full(arg) else {
                crate::log(&format!("pings: unreadable ping '{arg}'"));
                return;
            };
            // In-place update for server creature position refreshes (keeps original expiry timer
            // and preserves live client-refreshed torpor/status for the same dino!).
            if let Some(existing) = st.pings.iter_mut().find(|e| e.ping.id == dp.ping.id) {
                existing.ping.pos = dp.ping.pos;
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
                        if prev.kind == CreatureKind::Unconscious {
                            incoming.kind = prev.kind;
                        }
                    }
                    existing.creature = Some(incoming);
                }
                return;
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
                born: Instant::now(),
            });
        }
        "unping" => {
            if let Ok(id) = arg.trim().parse::<u32>() {
                st.pings.retain(|e| e.ping.id != id);
            }
        }
        _ => {}
    }
}

/// Why a wheel may not open now (the same UI rules as pinging), None when it may. Game thread.
pub fn wheel_blocked(pc: *mut c_void) -> Option<&'static str> {
    let Some(f) = FNS.get().filter(|_| game_toolkit::ptr::GamePtr::<c_void>::from_ptr(pc).is_some()) else {
        return Some("no crosshair trace or player controller");
    };
    is_ping_blocked(unsafe { read_gate_state(f, pc, true) })
}

unsafe fn read_gate_state(f: &TraceFns, pc: *mut c_void, enabled: bool) -> PingGateState {
    let pawn = pawn_of(pc);
    let cursor: u32 = unsafe { read(pc, APlayerController_bShowMouseCursor) };
    let mut state = PingGateState {
        enabled,
        pawn_present: (pawn as usize) >= 0x10000,
        show_mouse_cursor: (cursor & APlayerController_bShowMouseCursor_MASK) != 0,
        ui_consuming_input: unsafe { crate::map::is_ark_ui_consuming_input(pc) },
        map_interactive_open: crate::map::is_interactive_open(),
        ..Default::default()
    };
    if let Some(get_hud) = f.get_shooter_hud {
        let hud = unsafe { get_hud(pc) };
        if (hud as usize) >= 0x10000 {
            let inv: usize = unsafe { read(hud, AShooterHUD_CurrentOpenedInventory) };
            let hub: usize = unsafe { read(hud, AShooterHUD_CurrentlyOpenedHubUI) };
            let radial: usize = unsafe { read(hud, AShooterHUD_CurrentRadialSelector) };
            state.opened_inventory = inv >= 0x10000;
            state.opened_hub_ui = hub >= 0x10000;
            state.radial_selector = radial >= 0x10000;
        }
    }
    state
}

struct TracedCreature {
    dino_id1: u32,
    dino_id2: u32,
    kind: CreatureKind,
    level: u32,
    display: String,
    sex: DinoSex,
    max_torpor: f32,
    tameable: bool,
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
    let cur_torpor: f32 = unsafe { read(actor, APRIMAL_CHAR_REP_TORPOR_OFF) };
    let max_torpor: f32 = unsafe { read(actor, APRIMAL_CHAR_REP_MAX_TORPOR_OFF) };
    let torpor_ratio = if cur_torpor.is_finite() && max_torpor.is_finite() && max_torpor > 1.0 {
        (cur_torpor / max_torpor).clamp(0.0, 1.0)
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

    let status: *const c_void = unsafe { read(actor, APrimalDinoCharacter_MyCharacterStatusComponent) };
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
    let tameable = is_dino_knockout_tameable(
        can_be_tamed,
        force_disable_taming,
        prevent_sleeping_tame,
        is_boss,
        kind,
    );
    let clean_max_torpor = if max_torpor.is_finite() && max_torpor > 0.0 { max_torpor } else { 0.0 };

    Some(TracedCreature {
        dino_id1,
        dino_id2,
        kind,
        level,
        display,
        sex,
        max_torpor: clean_max_torpor,
        tameable,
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

    let mut actors: Vec<*mut c_void> = Vec::with_capacity(arr.num as usize);
    let mut cands: Vec<DinoRayCandidate> = Vec::with_capacity(arr.num as usize);
    for i in 0..arr.num as usize {
        let actor = unsafe { *arr.data.add(i) };
        let addr = actor as usize;
        if addr < 0x10000 || ignores.contains(&addr) {
            continue;
        }
        if (unsafe { read::<u8>(actor, APRIMAL_CHAR_B_IS_DEAD_OFF) } & APRIMAL_CHAR_B_IS_DEAD_MASK) != 0 {
            continue;
        }
        let Some(center) = actor_location(actor).filter(|p| p.iter().all(|v| v.is_finite())) else {
            continue;
        };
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
    let end = trace_end(view_loc, view_rot[0], view_rot[1], TRACE_DIST_CM);

    let pawn = pawn_of(pc) as usize;
    let survivor = f.get_player_char.map(|g| unsafe { g(pc) } as usize).unwrap_or(0);
    let riding_dino = if survivor >= 0x10000 {
        f.weak_get
            .map(|wg| unsafe { wg((survivor + AShooterCharacter_RidingDino) as *const c_void) } as usize)
            .unwrap_or(0)
    } else {
        0
    };
    let ignores = collect_trace_ignore_actors(pawn, survivor, riding_dino);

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
    let world_dist = world_pt.map(dist_from_view).unwrap_or(TRACE_DIST_CM);

    // 2. Direct dino mesh channel (`ECC_PawnMeshTrace = 20`, same channel `TryCallFollowOne` uses).
    if let Some((hit, pt)) = unsafe { run_single_trace(f, world, &view_loc, &end, ECC_PAWN_MESH_TRACE, &ignores) } {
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

    // With the wheel on it owns the key: a tap pings on release, a hold opens the wheel, and its
    // Ping slice asks for one ping that never counts toward a double click.
    let down = !crate::wheel::owns_ping_key() && cfg.enabled && cfg.key_vk > 0 && is_key_down(cfg.key_vk);
    let (wheel_tap, wheel_ping) = (crate::wheel::take_ping_tap(), crate::wheel::take_ping_order());
    let (pressed, is_double_click) = {
        let mut st = STATE.lock().unwrap();
        let was = std::mem::replace(&mut st.key_down, down);
        let p = (down && !was) || (wheel_tap && cfg.enabled);
        let mut dbl = false;
        if p {
            let now = Instant::now();
            if st
                .last_press_at
                .is_some_and(|prev| now.duration_since(prev).as_millis() <= DOUBLE_MIDDLE_CLICK_WP_MS)
            {
                dbl = true;
                st.last_press_at = None;
            } else {
                st.last_press_at = Some(now);
            }
        }
        (p || (wheel_ping && cfg.enabled), dbl)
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
    if !pressed && !bench_req {
        return;
    }
    if !bench_req && !ark_has_focus() {
        return;
    }

    let gate = unsafe { read_gate_state(f, pc, cfg.enabled || bench_req) };
    if let Some(why) = is_ping_blocked(gate) {
        crate::log(&format!("pings: ping ignored: {why}"));
        if bench_req {
            BENCH_TRIGGER.store(true, Relaxed);
        }
        return;
    }

    let (hit, creature) = unsafe { trace_crosshair(f, pc) };
    if is_double_click && !bench_req {
        let fallback = player_location(pc);
        let wp_pos_and_name = if let Some(c) = &creature {
            Some((c.center, format!("{} Lv{}", c.display, c.level)))
        } else {
            resolve_ping_position(hit, fallback).map(|(pos, _)| (pos, String::new()))
        };
        if let Some((pos, def_name)) = wp_pos_and_name {
            crate::log(&format!(
                "pings: double middle-click -> opening quick shared waypoint at {:.0} {:.0} {:.0}",
                pos[0], pos[1], pos[2]
            ));
            crate::map::open_quick_waypoint_at(pos, &def_name);
            return;
        }
    }
    if let Some(c) = creature {
        crate::log(&format!(
            "pings: creature ping Lv {} {} (status={}, color=#{}, via {}) dino={}:{} at {:.0} {:.0} {:.0}",
            c.level,
            c.display,
            c.kind.wire(),
            c.kind.accent_hex(),
            c.source,
            c.dino_id1,
            c.dino_id2,
            c.center[0],
            c.center[1],
            c.center[2],
        ));
        if bench_req {
            if let Ok(mut sent) = BENCH_SENT_AT.lock() {
                *sent = Some(Instant::now());
            }
        }
        send(&encode_creature_send_cmd_with_taming(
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
            c.tameable,
        ));
        return;
    }

    let fallback = player_location(pc);
    if let Some((pos, from_trace)) = resolve_ping_position(hit, fallback) {
        crate::log(&format!(
            "pings: ping at {:.0} {:.0} {:.0} ({})",
            pos[0],
            pos[1],
            pos[2],
            if from_trace { "crosshair trace" } else { "sky fallback" }
        ));
        if bench_req {
            if let Ok(mut sent) = BENCH_SENT_AT.lock() {
                *sent = Some(Instant::now());
            }
        }
        send(&encode_send_cmd(pos, &cfg.color_hex, cfg.duration_s));
    }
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
    let outlined = if let Ok(mut st) = STATE.lock() {
        st.pings.clear();
        st.queued_map_pings.clear();
        st.key_down = false;
        st.last_press_at = None;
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
mod tests {
    use super::*;

    #[test]
    fn decodes_legacy_five_field_and_extended_seven_field_pings() {
        assert_eq!(
            decode("7|80000|-40000|100|Jon"),
            Some(Ping {
                id: 7,
                pos: [80000.0, -40000.0, 100.0],
                by: "Jon".into(),
                color_hex: "FFB020".into(),
                duration_s: 20.0,
            })
        );
        assert_eq!(
            decode("9|100|200|300|Sam|3da66b|45"),
            Some(Ping {
                id: 9,
                pos: [100.0, 200.0, 300.0],
                by: "Sam".into(),
                color_hex: "3DA66B".into(),
                duration_s: 45.0,
            })
        );
        assert!(decode("7|1|2").is_none());
        assert_eq!(encode_send_cmd([10.4, -20.6, 5.0], "#3DA66B", 30), "ping 10 -21 5 3da66b 30");
        assert_eq!(format_distance(48.2), "48 m");
        assert_eq!(format_distance(1420.0), "1.4 km");
    }

    #[test]
    fn raytrace_ignores_rider_and_mount_and_only_falls_back_on_sky_miss() {
        let ignores = collect_trace_ignore_actors(0x20000, 0x30000, 0x20000);
        assert_eq!(ignores, vec![0x20000, 0x30000]);
        assert!(collect_trace_ignore_actors(0, 0x10, 0).is_empty());

        let fwd = forward_from_rotator(0.0, 90.0);
        assert!(fwd[0].abs() < 1e-5 && (fwd[1] - 1.0).abs() < 1e-5 && fwd[2].abs() < 1e-5);
        let end = trace_end([10.0, 20.0, 30.0], 0.0, 0.0, 1000.0);
        assert!((end[0] - 1010.0).abs() < 1e-3 && (end[1] - 20.0).abs() < 1e-3);

        // Hit wins over player position; miss falls back to player position.
        assert_eq!(
            resolve_ping_position(Some([500.0, 600.0, 700.0]), Some([1.0, 2.0, 3.0])),
            Some(([500.0, 600.0, 700.0], true))
        );
        assert_eq!(
            resolve_ping_position(None, Some([1.0, 2.0, 3.0])),
            Some(([1.0, 2.0, 3.0], false))
        );
    }

    #[test]
    fn gate_allows_riding_and_blocks_open_ui_only() {
        let riding_ok = PingGateState {
            enabled: true,
            pawn_present: true,
            ..Default::default()
        };
        assert_eq!(is_ping_blocked(riding_ok), None);
        assert!(is_ping_blocked(PingGateState { opened_inventory: true, ..riding_ok }).is_some());
        // DEAD-END: AShooterHUD::bChatVisible is true whenever the chat box shows history, not only while typing;
        // gating on it dropped every middle-mouse ping live (Dec 13). Typing is caught by ui_consuming_input.
        assert!(is_ping_blocked(PingGateState { map_interactive_open: true, ..riding_ok }).is_some());
        assert!(is_ping_blocked(PingGateState { radial_selector: true, ..riding_ok }).is_some());
        assert!(is_ping_blocked(PingGateState { ui_consuming_input: true, ..riding_ok }).is_some());
    }

    #[test]
    fn ping_draw_emits_no_circle_glow_bloom_command() {
        use crate::hud::ark_ui::ArkUiTex;
        use crate::hud::draw_cmd::{DrawCmd, DrawList};

        let vp = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 1.0],
            [0.0, 0.0, 0.0, 0.0],
        ];
        let ping = ActivePing {
            ping: Ping {
                id: 1,
                pos: [0.0, 0.0, 500.0],
                by: "Jon".into(),
                color_hex: "FFB020".into(),
                duration_s: 20.0,
            },
            age_s: 1.0,
        };
        let mut list = DrawList::new(1920.0, 1080.0);
        let cfg = crate::map::settings::PingSettings::default();
        let drawn = draw_pings_to_list(&mut list, &[ping], &vp, Some([0.0, 0.0, 0.0]), &cfg);
        assert_eq!(drawn.len(), 1);
        assert!(!list.cmds.is_empty(), "ping should draw marker + label");
        for cmd in &list.cmds {
            match cmd {
                DrawCmd::TexturedQuad { tex, .. }
                | DrawCmd::NineSlice { tex, .. }
                | DrawCmd::Triangle { tex, .. } => {
                    assert_ne!(
                        tex.ark_tex(),
                        Some(ArkUiTex::CircleGlow),
                        "CircleGlow bloom texture must never be emitted for pings"
                    );
                }
                _ => {}
            }
        }
    }

    #[test]
    fn projection_clamps_near_plane_and_behind_camera_without_blowup() {
        // Simple perspective-like VP matrix: cx = x, cy = y, cw = z.
        let vp = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 1.0],
            [0.0, 0.0, 0.0, 0.0],
        ];
        // Center point in front of camera (z = 100) -> exact screen center.
        let on = project_world_point([0.0, 0.0, 100.0], &vp, 1920.0, 1080.0, 40.0).unwrap();
        assert_eq!(on, ProjectedPing::OnScreen { x: 960.0, y: 540.0 });

        // Grazing near-plane point (z = 0.005, x = 500) -> previously exploded to +155,000 px!
        let grazing = project_world_point([500.0, 0.0, 0.005], &vp, 1920.0, 1080.0, 40.0).unwrap();
        match grazing {
            ProjectedPing::OffScreenEdge { x, y, .. } => {
                assert!((40.0..=1880.0).contains(&x), "x={x} must clamp inside viewport");
                assert!((40.0..=1040.0).contains(&y), "y={y} must clamp inside viewport");
            }
            other => panic!("expected clamped edge, got {other:?}"),
        }

        // Behind-camera point to the right (x = +100, z = -50) -> clamps to left/right edge without NaN.
        let behind = project_world_point([100.0, 0.0, -50.0], &vp, 1920.0, 1080.0, 40.0).unwrap();
        match behind {
            ProjectedPing::OffScreenEdge { x, y, angle_rad } => {
                assert!((40.0..=1880.0).contains(&x));
                assert!((40.0..=1040.0).contains(&y));
                assert!(angle_rad.is_finite());
            }
            other => panic!("expected OffScreenEdge for behind-camera point, got {other:?}"),
        }
    }

    #[test]
    fn creature_ping_wire_codec_species_clean_and_live_follow_override() {
        // Backward-compatible plain ground ping still decodes with `creature: None`.
        let ground = decode_full("5|100|200|300|Jon|ffb020|20|76561198000000001|default").unwrap();
        assert_eq!(ground.ping.id, 5);
        assert!(ground.creature.is_none());

        // Creature ping decodes DinoID1/DinoID2, label, and status cleanly (including legacy `wild`).
        let wild_wire = "12|8400|-2100|310|Jon|f2b84b|25|76561198000000001|creature|dino=111222:333444|Lv 145 Rex|hostile";
        let decoded = decode_full(wild_wire).unwrap();
        assert_eq!(decoded.ping.id, 12);
        assert_eq!(decoded.ping.pos, [8400.0, -2100.0, 310.0]);
        assert_eq!(
            decoded.creature,
            Some(CreatureTag {
                dino_id1: 111222,
                dino_id2: 333444,
                label: "Lv 145 Rex".into(),
                kind: CreatureKind::Hostile,
                sex: DinoSex::None,
                cur_torpor: 0.0,
                max_torpor: 0.0,
                tameable: true,
            })
        );

        // Client -> server command encoding preserves spaces and strips unsafe delimiters.
        let cmd = encode_creature_send_cmd(
            [8400.4, -2100.6, 310.0],
            CreatureKind::Alpha.accent_hex(),
            25,
            111222,
            333444,
            CreatureKind::Alpha,
            150,
            "Alpha: Rex|\"bad",
        );
        assert_eq!(cmd, "ping 8400 -2101 310 ff7a26 25 dino=111222:333444:alpha:150:Alpha  Rexbad");

        // Species cleanup & legacy classification wrapper.
        assert_eq!(clean_species_name("Rex_Character_BP_C"), "Rex");
        assert_eq!(clean_species_name("MegaRaptor_Character_BP_C"), "Alpha Raptor");
        assert_eq!(clean_species_name("Direbear_Character_BP_C"), "Direbear");
        assert_eq!(classify_creature_kind(0, "Trike", "Trike_Character_BP_C"), CreatureKind::Passive);
        assert_eq!(classify_creature_kind(50_001, "Rex", "Rex_Character_BP_C"), CreatureKind::Tamed);
        assert_eq!(classify_creature_kind(0, "Alpha Raptor", "MegaRaptor_Character_BP_C"), CreatureKind::Alpha);
        assert_eq!(format_creature_display("Fluffy", "Rex", "Rex", "Rex_Character_BP_C"), "Fluffy (Rex)");
        assert_eq!(format_creature_display("", "Pteranodon", "Ptero", "Ptero_Character_BP_C"), "Pteranodon");

        // Live actor position follow override moves ping cleanly and rejects NaN.
        let mut live_ping = decoded.ping.clone();
        assert!(apply_live_creature_position(&mut live_ping, Some([9100.0, -1800.0, 420.0])));
        assert_eq!(live_ping.pos, [9100.0, -1800.0, 420.0]);
        assert!(!apply_live_creature_position(&mut live_ping, Some([f32::NAN, 0.0, 0.0])));
        assert_eq!(live_ping.pos, [9100.0, -1800.0, 420.0]);
    }

    #[test]
    fn all_seven_dino_statuses_classify_color_stencil_and_wire_roundtrip() {
        // 1. Tribe tame -> green (#48D67C)
        let tribe = classify_creature_status(DinoStatusInput {
            targeting_team: 1_000_042,
            local_tribe_id: 1_000_042,
            descriptive: "Rex",
            class_name: "Rex_Character_BP_C",
            ..Default::default()
        });
        assert_eq!(tribe, CreatureKind::Tamed);
        assert_eq!(tribe.accent_hex(), "48D67C");
        assert_eq!(tribe.stencil_value() & 0x07, 1);

        // 2. Ally tame -> sky cyan (#46C8F5)
        let ally = classify_creature_status(DinoStatusInput {
            targeting_team: 1_000_099,
            local_tribe_id: 1_000_042,
            is_allied: true,
            descriptive: "Giganotosaurus",
            class_name: "Gigant_Character_BP_C",
            ..Default::default()
        });
        assert_eq!(ally, CreatureKind::Ally);
        assert_eq!(ally.accent_hex(), "46C8F5");
        assert_eq!(ally.stencil_value() & 0x07, 5);

        // 3. Enemy tame -> hot magenta/red (#F04E5A)
        let enemy = classify_creature_status(DinoStatusInput {
            targeting_team: 1_000_777,
            local_tribe_id: 1_000_042,
            is_allied: false,
            descriptive: "Wyvern",
            class_name: "Wyvern_Character_BP_Fire_C",
            ..Default::default()
        });
        assert_eq!(enemy, CreatureKind::Enemy);
        assert_eq!(enemy.accent_hex(), "F04E5A");
        assert_eq!(enemy.stencil_value() & 0x07, 4);

        // 4. Unconscious / knocked out -> violet/purple (#B56BFF)
        let ko = classify_creature_status(DinoStatusInput {
            targeting_team: 0,
            is_sleeping: true,
            torpor_ratio: 0.85,
            is_carnivore: true,
            descriptive: "Rex",
            class_name: "Rex_Character_BP_C",
            ..Default::default()
        });
        assert_eq!(ko, CreatureKind::Unconscious);
        assert_eq!(ko.accent_hex(), "B56BFF");
        assert_eq!(ko.stencil_value() & 0x07, 2);

        // 5. Wild Alpha / Boss -> fiery orange (#FF7A26)
        let alpha = classify_creature_status(DinoStatusInput {
            targeting_team: 0,
            is_carnivore: true,
            descriptive: "Alpha Raptor",
            class_name: "MegaRaptor_Character_BP_C",
            ..Default::default()
        });
        assert_eq!(alpha, CreatureKind::Alpha);
        assert_eq!(alpha.accent_hex(), "FF7A26");
        let boss = classify_creature_status(DinoStatusInput {
            targeting_team: 0,
            is_boss: true,
            descriptive: "Broodmother Lysrix",
            class_name: "SpiderL_Character_BP_C",
            ..Default::default()
        });
        assert_eq!(boss, CreatureKind::Alpha);

        // 6. Wild Hostile / Carnivore (or aggroed herbivore) -> crimson red (#E84D4D)
        let hostile = classify_creature_status(DinoStatusInput {
            targeting_team: 0,
            is_carnivore: true,
            descriptive: "Raptor",
            class_name: "Raptor_Character_BP_C",
            ..Default::default()
        });
        assert_eq!(hostile, CreatureKind::Hostile);
        assert_eq!(hostile.accent_hex(), "E84D4D");
        let aggro_trike = classify_creature_status(DinoStatusInput {
            targeting_team: 0,
            is_carnivore: false,
            is_aggroed: true,
            descriptive: "Trike",
            class_name: "Trike_Character_BP_C",
            ..Default::default()
        });
        assert_eq!(aggro_trike, CreatureKind::Hostile);

        // 7. Wild Passive / Herbivore -> warm gold/amber (#F2B84B)
        let passive = classify_creature_status(DinoStatusInput {
            targeting_team: 0,
            is_carnivore: false,
            descriptive: "Trike",
            class_name: "Trike_Character_BP_C",
            ..Default::default()
        });
        assert_eq!(passive, CreatureKind::Passive);
        assert_eq!(passive.accent_hex(), "F2B84B");
        assert_eq!(passive.stencil_value() & 0x07, 3);

        // Full wire round-trip for every status (both bare and `status=` prefixed).
        for kind in [
            CreatureKind::Tamed,
            CreatureKind::Ally,
            CreatureKind::Enemy,
            CreatureKind::Unconscious,
            CreatureKind::Alpha,
            CreatureKind::Hostile,
            CreatureKind::Passive,
        ] {
            let wire = format!(
                "99|1000|2000|300|Jon|{}|25|76561198000000001|creature|dino=11:22|Lv 120 Dino|{}",
                kind.accent_hex().to_ascii_lowercase(),
                kind.wire()
            );
            let dp = decode_full(&wire).expect("decode status ping");
            assert_eq!(dp.creature.as_ref().unwrap().kind, kind);
            assert_eq!(CreatureKind::parse(&format!("status={}", kind.wire())), kind);
        }
        // Legacy `wild` wire tag maps cleanly to Passive.
        assert_eq!(CreatureKind::parse("wild"), CreatureKind::Passive);
    }

    #[test]
    fn crosshair_ray_vs_capsule_picks_tiny_dodos_flyers_and_respects_occlusion() {
        let origin = [0.0, 0.0, 100.0];
        let dir = [1.0, 0.0, 0.0]; // aiming straight +X

        // Tiny Dodo 25 m ahead slightly off-center (within 1.8° cone) -> picked!
        let tiny_dodo = DinoRayCandidate {
            index: 0,
            center: [2500.0, 55.0, 95.0],
            bounds: CreatureBounds { radius_uu: 30.0, half_height_uu: 35.0 },
        };
        assert_eq!(
            pick_crosshair_dino(origin, dir, 5000.0, &[tiny_dodo], CROSSHAIR_CONE_DEG),
            Some(0)
        );

        // Dino hidden behind a cliff/ground hit at 15 m (dino is at 30 m) -> rejected!
        let behind_cliff = DinoRayCandidate {
            index: 1,
            center: [3000.0, 0.0, 100.0],
            bounds: CreatureBounds { radius_uu: 120.0, half_height_uu: 150.0 },
        };
        assert_eq!(
            pick_crosshair_dino(origin, dir, 1500.0, &[behind_cliff], CROSSHAIR_CONE_DEG),
            None
        );

        // Dino standing right on ground where terrain trace hit 60 cm behind its center -> still picked!
        assert_eq!(
            pick_crosshair_dino(origin, dir, 2940.0, &[behind_cliff], CROSSHAIR_CONE_DEG),
            Some(1)
        );

        // Closer dino directly on crosshair beats farther dino behind it.
        let near_ptero = DinoRayCandidate {
            index: 2,
            center: [1200.0, 10.0, 110.0],
            bounds: CreatureBounds { radius_uu: 65.0, half_height_uu: 70.0 },
        };
        let far_rex = DinoRayCandidate {
            index: 3,
            center: [4500.0, 0.0, 100.0],
            bounds: CreatureBounds { radius_uu: 180.0, half_height_uu: 240.0 },
        };
        assert_eq!(
            pick_crosshair_dino(origin, dir, 10_000.0, &[far_rex, near_ptero], CROSSHAIR_CONE_DEG),
            Some(2)
        );

        // Dino way off to the side (> 1.8° cone) -> rejected so ground ping wins!
        let far_side = DinoRayCandidate {
            index: 4,
            center: [2000.0, 600.0, 100.0],
            bounds: CreatureBounds { radius_uu: 80.0, half_height_uu: 100.0 },
        };
        assert_eq!(
            pick_crosshair_dino(origin, dir, 10_000.0, &[far_side], CROSSHAIR_CONE_DEG),
            None
        );
    }

    #[test]
    fn creature_corner_brackets_clamp_bounds_and_emit_zero_solid_boxes_or_circle_glow() {
        use crate::hud::ark_ui::ArkUiTex;
        use crate::hud::draw_cmd::{DrawCmd, DrawList};

        // Pinhole VP: +X forward, +Y right, +Z up (same convention as UE4 / beacons::tests::mock_vp).
        let f = 1.0f32;
        let fy = 16.0 / 9.0;
        let vp = [
            [0.0, 0.0, 0.0, 1.0],
            [f, 0.0, 0.0, 0.0],
            [0.0, fy, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
        ];

        // Very close giant dino -> clamped strictly to <= BRACKET_MAX_PX (140 px).
        let huge = project_creature_bracket(
            [150.0, 0.0, 0.0],
            CreatureBounds { radius_uu: 400.0, half_height_uu: 500.0 },
            &vp,
            1920.0,
            1080.0,
        )
        .unwrap();
        assert!(huge.half_w * 2.0 <= BRACKET_MAX_PX + 1e-3);
        assert!(huge.half_h * 2.0 <= BRACKET_MAX_PX + 1e-3);
        assert!(huge.half_w * 2.0 >= BRACKET_MIN_PX - 1e-3);
        assert!(huge.half_h * 2.0 >= BRACKET_MIN_PX - 1e-3);

        // Very far tiny dino -> clamped strictly to >= BRACKET_MIN_PX (22 px).
        let tiny = project_creature_bracket(
            [80_000.0, 0.0, 0.0],
            CreatureBounds { radius_uu: 30.0, half_height_uu: 30.0 },
            &vp,
            1920.0,
            1080.0,
        )
        .unwrap();
        assert!((tiny.half_w * 2.0 - BRACKET_MIN_PX).abs() < 1e-3);
        assert!((tiny.half_h * 2.0 - BRACKET_MIN_PX).abs() < 1e-3);

        // Rendering a creature ping emits crisp corner bracket lines + chevron + side taming card
        // positioned strictly outside the dino's corner brackets, and ZERO CircleGlow textures!
        let rp = RenderPing {
            active: ActivePing {
                ping: Ping {
                    id: 42,
                    pos: [8000.0, 200.0, 100.0],
                    by: "Jon".into(),
                    color_hex: "E84D4D".into(),
                    duration_s: 25.0,
                },
                age_s: 1.0,
            },
            creature: Some(CreatureTag {
                dino_id1: 10,
                dino_id2: 20,
                label: "Lv 145 Rex".into(),
                kind: CreatureKind::Hostile,
                sex: DinoSex::Female,
                cur_torpor: 315.0,
                max_torpor: 14_560.0,
                tameable: true,
            }),
            bounds: CreatureBounds { radius_uu: 180.0, half_height_uu: 220.0 },
        };
        let mut list = DrawList::new(1920.0, 1080.0);
        let cfg = crate::map::settings::PingSettings::default();
        let bracket = project_creature_bracket(rp.active.ping.pos, rp.bounds, &vp, 1920.0, 1080.0).unwrap();
        let drawn = draw_render_pings_to_list(&mut list, &[rp], &vp, Some([0.0, 0.0, 0.0]), &cfg);
        assert_eq!(drawn.len(), 1);
        let line_count = list.cmds.iter().filter(|c| matches!(c, DrawCmd::Line { .. })).count();
        assert_eq!(line_count, 16, "4 corner brackets = 8 shadow lines + 8 crisp accent lines");
        assert!(
            list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Rex  Lv 145")),
            "creature title must be drawn in taming card"
        );
        assert!(
            list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "F")),
            "female sex badge must be drawn"
        );
        assert!(
            list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text.contains("Bow 159") && text.contains("Xbow 91") && text.contains("Dart 65"))),
            "live remaining tranq shots must be drawn in taming card"
        );
        for cmd in &list.cmds {
            if let DrawCmd::Rect { x, y, w, h, .. } = cmd {
                let outside_right = *x >= bracket.cx + bracket.half_w;
                let outside_above = *y + *h <= bracket.cy - bracket.half_h;
                assert!(
                    outside_right || outside_above,
                    "taming card rect ({x},{y},{w}x{h}) must NEVER overlap dino bracket"
                );
            }
            if let DrawCmd::TexturedQuad { tex, .. } | DrawCmd::NineSlice { tex, .. } | DrawCmd::Triangle { tex, .. } = cmd {
                assert_ne!(tex.ark_tex(), Some(ArkUiTex::CircleGlow), "CircleGlow must NEVER be emitted");
            }
        }
    }

    #[test]
    fn tranq_shots_math_live_countdown_and_wire_gender_tameable_roundtrip() {
        // Exact Dododex / 100% weapon torpor math: Bow=90, Xbow=157.5, Dart=221.
        // Full 1800 torpor: 1800/90=20, 1800/157.5=11.428->12, 1800/221=8.144->9.
        assert_eq!(compute_tranq_shots(0.0, 1800.0), TranqShots { bow: 20, xbow: 12, dart: 9 });

        // Partially tranqed live countdown (1000 / 1800 -> 800 remaining):
        // 800/90=8.88->9, 800/157.5=5.079->6, 800/221=3.619->4.
        assert_eq!(compute_tranq_shots(1000.0, 1800.0), TranqShots { bow: 9, xbow: 6, dart: 4 });

        // Tiny sliver remaining (0.5 torpor) -> always at least 1 shot.
        assert_eq!(compute_tranq_shots(1799.5, 1800.0), TranqShots { bow: 1, xbow: 1, dart: 1 });

        // Zero or negative remaining (already at max torpor or invalid inputs) -> 0 shots.
        assert_eq!(compute_tranq_shots(1800.0, 1800.0), TranqShots { bow: 0, xbow: 0, dart: 0 });
        assert_eq!(compute_tranq_shots(2200.0, 1800.0), TranqShots { bow: 0, xbow: 0, dart: 0 });
        assert_eq!(compute_tranq_shots(0.0, 0.0), TranqShots { bow: 0, xbow: 0, dart: 0 });
        assert_eq!(compute_tranq_shots(f32::NAN, 1800.0), TranqShots { bow: 20, xbow: 12, dart: 9 });
        assert_eq!(compute_tranq_shots(0.0, f32::NAN), TranqShots { bow: 0, xbow: 0, dart: 0 });

        // Gender classification respects bUsesGender (genderless Wyvern/Reaper -> DinoSex::None).
        assert_eq!(classify_dino_sex(false, true), DinoSex::None);
        assert_eq!(classify_dino_sex(false, false), DinoSex::None);
        assert_eq!(classify_dino_sex(true, false), DinoSex::Male);
        assert_eq!(classify_dino_sex(true, true), DinoSex::Female);

        // Knockout tameability excludes Alphas, Bosses, force-disabled, and passive-only tames.
        assert!(is_dino_knockout_tameable(true, false, false, false, CreatureKind::Hostile));
        assert!(!is_dino_knockout_tameable(true, false, false, true, CreatureKind::Hostile));
        assert!(!is_dino_knockout_tameable(true, false, false, false, CreatureKind::Alpha));
        assert!(!is_dino_knockout_tameable(false, false, false, false, CreatureKind::Passive));
        assert!(!is_dino_knockout_tameable(true, true, false, false, CreatureKind::Passive));
        assert!(!is_dino_knockout_tameable(true, false, true, false, CreatureKind::Passive));

        // Extended client -> server command and server -> client wire decoding round-trip cleanly.
        let cmd = encode_creature_send_cmd_with_taming(
            [1000.0, -2000.0, 300.0],
            CreatureKind::Hostile.accent_hex(),
            20,
            111,
            222,
            CreatureKind::Hostile,
            150,
            "Rex",
            DinoSex::Male,
            15_120.4,
            true,
        );
        assert_eq!(cmd, "ping 1000 -2000 300 e84d4d 20 dino=111:222:hostile:150:Rex:M:15120:1");

        let wire = "77|1000|-2000|300|Shane|e84d4d|20|76561198000000002|creature|dino=111:222|Lv 150 Rex|hostile|M|15120|1";
        let dp = decode_full(wire).expect("decode extended creature ping");
        let tag = dp.creature.expect("creature tag");
        assert_eq!(tag.sex, DinoSex::Male);
        assert_eq!(tag.max_torpor, 15_120.0);
        assert!(tag.tameable);

        // Genderless Alpha wire round-trip omits bogus gender & marks untameable.
        let alpha_wire = "78|1000|-2000|300|Shane|ff7a26|20|76561198000000002|creature|dino=333:444|Lv 120 Alpha Rex|alpha|-|0|0";
        let alpha_tag = decode_full(alpha_wire).unwrap().creature.unwrap();
        assert_eq!(alpha_tag.sex, DinoSex::None);
        assert_eq!(alpha_tag.max_torpor, 0.0);
        assert!(!alpha_tag.tameable);

        // Layout shifts card neatly above bracket when near the right viewport edge.
        let near_right = CreatureBracket { cx: 1860.0, cy: 500.0, half_w: 30.0, half_h: 40.0 };
        let (ax, ay) = layout_taming_card(near_right, 220.0, 44.0, 1920.0, 1080.0);
        assert!(ax + 220.0 <= 1908.5);
        assert!(ay + 44.0 <= near_right.cy - near_right.half_h);
    }

    #[test]
    fn multi_ping_draw_logs_each_ping_exactly_once_and_bounds_seen_ring() {
        let mut seen = Vec::new();
        let mut logged = 0usize;
        // Two simultaneous active pings rendered across 100 frames must log exactly once each (2 total, not 200!).
        for _frame in 0..100 {
            if mark_ping_logged_once(&mut seen, 10) {
                logged += 1;
            }
            if mark_ping_logged_once(&mut seen, 11) {
                logged += 1;
            }
        }
        assert_eq!(logged, 2);
        assert_eq!(seen, vec![10, 11]);

        // Ring stays bounded at MAX_LOGGED_DRAWN_IDS (64) and evicts oldest IDs cleanly.
        let mut ring = Vec::new();
        for id in 0..80u64 {
            assert!(mark_ping_logged_once(&mut ring, id));
        }
        assert_eq!(ring.len(), MAX_LOGGED_DRAWN_IDS);
        assert!(!mark_ping_logged_once(&mut ring, 79));
        assert!(!ring.contains(&0));
        assert!(ring.contains(&79));
    }
}
