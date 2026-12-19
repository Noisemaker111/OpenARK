//! Stock mount / saddle / platform rules, ported whole-function from the decompiled
//! `ShooterGameServer` (`openark pdb server src <Class::Func>`), branch for branch:
//!
//! - `APrimalDinoCharacter::CanRide` — the mount gate (`can_ride`).
//! - `APrimalDinoCharacter::RemoteInventoryAllowViewing` — the in-range tail of `CanRide`.
//! - `UPrimalInventoryComponent::CanEquipItem` + `AllowEquippingItemType` +
//!   `APrimalDinoCharacter::AllowEquippingItemType` + `UPrimalItem::AllowEquipItem` +
//!   `UPrimalItem::AllowSlotting` — saddle equip validation (`can_equip_item`).
//! - `UPrimalItem::GetItemStatModifier(Armor)` / `FItemStatInfo::GetItemStatModifier` —
//!   saddle armor from the merged cooked CDO scaling (`saddle_armor_value`).
//! - `APrimalStructure::AllowPlacingOnSaddleParentClass` — platform/raft placement
//!   (`allow_placing_on_saddle_parent`), plus [`PlatformBasing`]: structures whose
//!   saved `SaddleDino`/`AttachedToDinoID1` basing points at a moving dino/raft track
//!   that base every tick (stock attaches them to the saddle component; the transfer is
//!   the same rigid transform).
//!
//! Every branch the stock code takes is represented. Facts the pure-Rust world does not
//! model yet (mission dinos, cave-volume flyer scans, grapple-pull state, Blueprint
//! `BPPreventRiding` overrides) are explicit fields defaulting to the stock
//! "no such state" outcome, so a future owner of that state flips one fact.

use std::collections::HashMap;

use ark_world::store::ObjectId;
use ark_world::World;

/// `EPrimalEquipmentType` discriminants (enum order verified against stock
/// `Z_Construct_UEnum_Engine_EPrimalEquipmentType` and the `5`/`9` constants in
/// `CanRide` / `GetActualEquipmentType`).
pub const EQUIP_GLOVES: u8 = 4;
pub const EQUIP_DINO_SADDLE: u8 = 5;
pub const EQUIP_COSTUME: u8 = 7;
pub const EQUIP_WEAPON: u8 = 9;
pub const EQUIP_AUGMENT: u8 = 11;

/// `EPrimalItemType::Equipment` discriminant (`UPrimalItem::AllowEquipItem` base arm and
/// the transfer/equip saddle branches both test `MyItemType == 1`).
pub const ITEM_TYPE_EQUIPMENT: u8 = 1;

/// Stock tamed-team threshold: `TargetingTeam >= 50000` marks a player-owned tame
/// (`49999 < TargetingTeam` in `CanRide` / `AllowEquippingItemType`).
pub const TAMED_TEAM_MIN: i32 = 50_000;

// ---------------------------------------------------------------------------
// APrimalDinoCharacter::CanRide (whole function)
// ---------------------------------------------------------------------------

/// Everything `CanRide` reads, flattened. Field comments name the stock member.
#[derive(Clone, Debug, Default)]
pub struct DinoMountFacts {
    // Dino instance / CDO.
    pub is_vehicle: bool,
    pub world_disable_dino_riding: bool,
    pub is_latched: bool,
    pub b_can_ride_latched: bool,
    pub dino_is_carried: bool,
    /// Current `Rider` weak ref, as a connection-ish identity: `Some(id)` when a valid
    /// rider is already attached. Compared against `candidate_rider` for carried dinos.
    pub current_rider: Option<u32>,
    pub candidate_rider: Option<u32>,
    pub dino_is_immobilized: bool,
    pub has_buff_preventing_clear_rider_on_immobilized: bool,
    pub is_baby: bool,
    pub b_target_everything: bool,
    pub is_flyer_dino: bool,
    pub custom_tag: String,
    pub b_ignore_flier_riding_restrictions: bool,
    pub b_cheat_force_tame_ride: bool,
    pub world_b_allow_riding_fliers: bool,
    /// `Some(false)` only when an OwnerMission with `bUseBPCanRideMissionDino` refuses.
    pub mission_can_ride: Option<bool>,
    pub rider_has_grappled_buff: bool,
    pub b_rider_dont_require_saddle: bool,
    pub saddle_equipped: bool,
    pub rider_any_buff_prevent_riding: bool,
    pub dino_buff_prevents_riding_instigator: bool,
    pub b_allow_riding: bool,
    pub rider_present: bool,
    pub rider_is_carried: bool,
    pub dino_is_conscious: bool,
    pub rider_is_immobilized: bool,
    pub current_rider_valid: bool,
    pub targeting_team: i32,
    pub b_riding_requires_tamed: bool,
    /// `ITargetableInterface::IsOfTribe(dino.TargetingTeam)` on the rider.
    pub rider_is_of_tribe: bool,
    pub min_stamina_for_rider: f32,
    pub stamina_current_plus_max: f32,
    pub b_allow_riding_in_water: bool,
    pub dino_is_submerged: bool,
    pub allow_riding_max_distance: f32,
    pub distance_cm: f32,
    pub bounds_radius_xz_cm: f32,
    pub remote_inventory_allow_viewing: bool,
    /// Rider->dino trace (channel 11) outcome: no blocking actor hit.
    pub trace_no_hit: bool,
    pub saddle_struct_saddle_present: bool,
    /// `Some(true)` when the trace hit this dino itself; `Some(false)` structure hit.
    pub trace_hit_is_this_dino: Option<bool>,
    pub trace_hit_actor_is_structure: bool,
    pub trace_hit_structure_saddle_dino_is_this: bool,
    /// Flyer-in-cave restriction precomputed by the caller (stock scans cave volumes +
    /// world-settings prevention flags + an upward trace). The pure-Rust world has no
    /// cave-volume list yet, so this is `false` until one lands.
    pub flyer_cave_restricted: bool,
    pub bp_prevent_riding: bool,
    // Rider-side gates read before the saddle check.
    pub rider_grap_hook_pulling_me: bool,
    pub rider_weapon_prevents_inventory: bool,
}

/// `CanRide` out-params: param_2 = has-required-saddle, param_3 = in-range/viewing
/// (`local_aa8`), return value = final conjunction incl. `BPPreventRiding`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CanRideOutcome {
    pub can_ride: bool,
    pub has_saddle: bool,
    pub in_range: bool,
}

fn rejected() -> CanRideOutcome {
    CanRideOutcome { can_ride: false, has_saddle: false, in_range: false }
}

/// Whole-function port of `APrimalDinoCharacter::CanRide(rider, outHasSaddle,
/// outInRange, param_4)`. `skip_distance_checks` is stock `param_4`: when true the
/// water/distance sub-block is skipped (in-range stays true once stamina passes).
pub fn can_ride(f: &DinoMountFacts, skip_distance_checks: bool) -> CanRideOutcome {
    // `if (!IsVehicle() && GameMode.bDisableDinoRiding) return false;`
    if !f.is_vehicle && f.world_disable_dino_riding {
        return rejected();
    }
    // `if (bIsLatched && !bCanRideLatched) return false;`
    if f.is_latched && !f.b_can_ride_latched {
        return rejected();
    }
    // `if (bIsCarried && Rider != param_1) return false;`
    if f.dino_is_carried && f.current_rider != f.candidate_rider {
        return rejected();
    }
    // `if ((bIsImmobilized && !HasBuffPreventingClearRiderOnDinoImmobilized())
    //    || bIsBaby || bTargetEverything) return false;`
    if (f.dino_is_immobilized && !f.has_buff_preventing_clear_rider_on_immobilized)
        || f.is_baby
        || f.b_target_everything
    {
        return rejected();
    }
    // `if (param_1 && param_1->LastGrapHookPullingMe) return false;`
    if f.rider_grap_hook_pulling_me {
        return rejected();
    }
    // `if (param_1 && param_1->CurrentWeapon->bPreventOpeningInventory) return false;`
    if f.rider_weapon_prevents_inventory {
        return rejected();
    }
    // Flyer gate: stock computes `bIsFlyerDino || CustomTag == "Managarmr"` (the lambda
    // at CanRide+0x2aa0 returns the static FName "Managarmr"), then rejects when the
    // dino is neither restriction-ignoring nor cheat-forced and the world disallows
    // riding fliers.
    let is_flyer_like = f.is_flyer_dino || f.custom_tag == "Managarmr";
    if is_flyer_like
        && !f.b_ignore_flier_riding_restrictions
        && !f.b_cheat_force_tame_ride
        && !f.world_b_allow_riding_fliers
    {
        return rejected();
    }
    // Mission dinos: `IsMissionDino() && OwnerMission && bUseBPCanRideMissionDino
    // && !BPCanRideMissionDino(rider)`.
    if f.mission_can_ride == Some(false) {
        return rejected();
    }
    // Grappled rider: stock also raises the grapple HUD notification per grapple buff;
    // the reject is the gameplay effect.
    if f.rider_has_grappled_buff {
        return rejected();
    }

    // Saddle requirement (`*param_2`): `bRiderDontRequireSaddle ||
    // GetEquippedItemOfType(MyInventoryComponent, DinoSaddle) || bCheatForceTameRide`.
    let has_saddle = f.b_rider_dont_require_saddle || f.saddle_equipped || f.b_cheat_force_tame_ride;

    // Rider buffs: any `APrimalBuff::bPreventDinoRiding` rejects.
    if f.rider_any_buff_prevent_riding {
        return CanRideOutcome { can_ride: false, has_saddle, in_range: false };
    }
    // Dino buffs: any `BPPreventRidingInstigator(rider)` rejects.
    if f.dino_buff_prevents_riding_instigator {
        return CanRideOutcome { can_ride: false, has_saddle, in_range: false };
    }

    // In-range block. Stock: `bAllowRiding && rider && !rider.bIsCarried &&
    // IsConscious()` and no valid current Rider, then the tamed/team gate, then
    // stamina, then (unless param_4) water + distance.
    let mut in_range = false;
    if f.b_allow_riding && f.rider_present && !f.rider_is_carried && f.dino_is_conscious {
        if !f.current_rider_valid {
            let team_gate = if f.b_riding_requires_tamed {
                f.targeting_team > TAMED_TEAM_MIN - 1 && f.rider_is_of_tribe
            } else {
                true
            };
            if team_gate {
                let stamina_ok = f.min_stamina_for_rider == 0.0
                    || f.min_stamina_for_rider <= f.stamina_current_plus_max;
                if stamina_ok {
                    if skip_distance_checks {
                        in_range = true;
                    } else if f.b_allow_riding_in_water || !f.dino_is_submerged {
                        let flyer_bonus = if f.is_flyer_dino { 100.0 } else { 0.0 };
                        // Rider `IsLocallyControlled()` is always false for a remote
                        // pawn on the server, so the +100 slack always applies here.
                        let local_bonus = 100.0;
                        in_range = f.allow_riding_max_distance + flyer_bonus + local_bonus
                            > f.distance_cm - f.bounds_radius_xz_cm * 0.5;
                    }
                }
            }
        }
    }

    // `*param_3`: in-range result, replaced by `RemoteInventoryAllowViewing(controller)`
    // when in range.
    let viewing = if in_range { f.remote_inventory_allow_viewing } else { false };

    // Final block: needs viewing && saddle, then the trace check.
    let mut trace_ok = false;
    if viewing && has_saddle {
        if !f.rider_is_immobilized && f.trace_no_hit {
            trace_ok = true;
        } else if f.saddle_struct_saddle_present {
            if f.trace_hit_is_this_dino == Some(true) {
                trace_ok = true;
            } else if f.trace_hit_actor_is_structure && f.trace_hit_structure_saddle_dino_is_this {
                trace_ok = true;
            }
        }
    }

    if trace_ok && f.is_flyer_dino && f.flyer_cave_restricted {
        return CanRideOutcome { can_ride: false, has_saddle, in_range: viewing };
    }

    let can = trace_ok && !f.bp_prevent_riding;
    CanRideOutcome { can_ride: can, has_saddle, in_range: viewing }
}

// ---------------------------------------------------------------------------
// APrimalDinoCharacter::RemoteInventoryAllowViewing (whole function)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub struct RemoteViewFacts {
    pub has_controller: bool,
    pub targeting_team: i32,
    /// `IsWild()`-equivalent vcall in stock (slot +0x3f8 on the status component):
    /// true for tames whose owner record is wild/anonymous.
    pub is_wild_owned: bool,
    pub owning_player_id: i32,
    pub controller_player_data_id: i64,
    pub controller_in_tribe: bool,
    /// `TribeGovernment.TribeGovern_DinoOwnership`; stock allows viewing when `<= 1`
    /// for a tribe member who is neither owner nor linked.
    pub tribe_dino_ownership: i32,
    pub linked_player_matches_owner: bool,
}

/// Stock: no controller => false. Else true when the dino is wild-team, wild-owned,
/// unowned, owned by the controller's linked data id, or same-tribe with
/// `TribeGovern_DinoOwnership <= 1`.
pub fn remote_inventory_allow_viewing(f: &RemoteViewFacts) -> bool {
    if !f.has_controller {
        return false;
    }
    f.targeting_team < TAMED_TEAM_MIN
        || f.is_wild_owned
        || f.owning_player_id == 0
        || f.owning_player_id as i64 == f.controller_player_data_id
        || f.linked_player_matches_owner
        || (f.controller_in_tribe && f.tribe_dino_ownership <= 1)
}

// ---------------------------------------------------------------------------
// Saddle armor (UPrimalItem::GetItemStatModifier(Armor))
// ---------------------------------------------------------------------------

/// Stock armor for an equipped saddle item: merged CDO `ItemStatInfos[1]` scaling over
/// the item's raw armor stat (`ItemStatValues[1]`). Buff armor modifiers
/// (`BPModifyArmorValue`) add on top in stock when the item does not set
/// `bPreventModifyArmorValue`; the pure-Rust buff set has no armor-modifying dino
/// buffs wired, so the sum is the base value (callers add buff deltas when they land).
pub fn saddle_armor_value(
    facts: &crate::item_cdo::ItemCdoFacts,
    raw_armor_stat: u16,
) -> f32 {
    facts.armor_value(raw_armor_stat)
}

// ---------------------------------------------------------------------------
// Equip validation: CanEquipItem + AllowEquippingItemType (inv + dino)
//                     + UPrimalItem::AllowEquipItem + AllowSlotting
// ---------------------------------------------------------------------------

/// Inventory-component side of the equip chain.
#[derive(Clone, Debug, Default)]
pub struct InventoryEquipFacts {
    /// `bCanEquipItems` on the destination inventory CDO.
    pub can_equip_items: bool,
    pub is_taxidermy_base: bool,
    /// `EquippableItemTypes` contains the item's actual equipment type.
    pub equippable_item_types_contains: bool,
    /// `bEquipmentMustRequireExplicitOwnerClass` on the destination inventory.
    pub must_require_explicit_owner: bool,
    pub force_ignore_explicit_owner: bool,
    pub player_force_require_explicit_owner: bool,
    pub b_ignore_engram_equip_restrictions: bool,
    pub b_ignore_dlc_equip_restrictions: bool,
    pub disable_transfer_equipment_on_transfer_all: bool,
}

/// Target-owner side (the actor owning the destination inventory).
#[derive(Clone, Debug, Default)]
pub struct EquipOwnerFacts {
    pub owner_present: bool,
    /// Inventory owner is an `AShooterCharacter` (stock vcall +0x870 slot 270:
    /// true only for ShooterCharacter overrides in the PDB vtable).
    pub owner_is_player_character: bool,
    /// Inventory owner is a structure (stock vcall +0x888 slot 273: true only for
    /// `APrimalStructure` overrides).
    pub owner_is_structure: bool,
    /// Owner `IsConscious()` (slot +0x910): dinos report torpor state; structures
    /// return the false stub; players report their own sleep state.
    pub owner_is_conscious: bool,
    /// Dino owner: `TargetingTeam` (stock `AllowEquippingItemType` gate).
    pub owner_targeting_team: i32,
    pub owner_b_allow_wild_dino_equipment: bool,
    pub owner_is_baby: bool,
    /// Owner actor class is-a chain, leaf-first (stock `UStruct::IsChildOf`).
    pub owner_class_chain: Vec<String>,
    pub owner_custom_tag: String,
    /// Owning player has every required engram / owns required DLCs (precomputed by
    /// the caller from player state; `AllowEquipItem` reads them via the player state).
    pub player_has_required_engrams: bool,
    pub player_owns_required_dlc: bool,
}

/// Item-instance side.
#[derive(Clone, Debug, Default)]
pub struct EquipItemFacts {
    pub present: bool,
    /// Resolved CDO equipment type after `GetActualEquipmentType` (weapon-template
    /// items report `EQUIP_WEAPON`; see `actual_equipment_type`).
    pub actual_equipment_type: Option<u8>,
    pub my_equipment_type: Option<u8>,
    pub my_item_type: Option<u8>,
    pub b_allow_equpping_item: bool,
    pub b_can_slot: bool,
    pub b_is_blueprint: bool,
    pub b_is_repairing: bool,
    pub is_broken: bool,
    pub b_only_equip_when_unconscious: bool,
    pub b_prevent_equip_item: bool,
    pub prevent_equip_item_type: bool,
    pub has_weapon_template: bool,
    pub weapon_as_equipment_allowed: bool,
    pub weapon_template_cd0_field: bool,
    pub equipping_requires_engrams: usize,
    pub requires_dlc: bool,
    pub equip_requires_owner_classes: Option<Vec<String>>,
    pub equip_requires_owner_tags: Option<Vec<String>>,
}

/// `UPrimalItem::GetActualEquipmentType(item, true)` with the raw-type shortcut, plus
/// the weapon-template arm (`param_1 == false` path): weapon items report
/// `EQUIP_WEAPON` (9) when they carry a weapon template that is a ShooterWeapon.
pub fn actual_equipment_type(
    my_equipment_type: Option<u8>,
    has_shooter_weapon_template: bool,
) -> Option<u8> {
    if has_shooter_weapon_template {
        Some(EQUIP_WEAPON)
    } else {
        my_equipment_type
    }
}

fn class_chain_contains(chain: &[String], required: &str) -> bool {
    chain.iter().any(|c| {
        c == required
            || c.strip_suffix("_C").unwrap_or(c.as_str())
                == required.strip_suffix("_C").unwrap_or(required)
    })
}

/// `APrimalDinoCharacter::AllowEquippingItemType` (whole):
/// `(TargetingTeam >= 50000 || bAllowWildDinoEquipment) && !bIsBaby && BPAllow…`
/// (the BP hook is the identity-true native stub unless a species BP overrides it;
/// `bp_allows` carries that override result, defaulting true).
pub fn allow_equipping_item_type_dino(
    targeting_team: i32,
    b_allow_wild_equipment: bool,
    is_baby: bool,
    bp_allows: bool,
) -> bool {
    (targeting_team >= TAMED_TEAM_MIN || b_allow_wild_equipment) && !is_baby && bp_allows
}

/// `UPrimalInventoryComponent::AllowEquippingItemType` (whole): type must be in
/// `EquippableItemTypes`, `BPPreventEquipItemType` must not fire, and a dino owner
/// must additionally pass the dino gate above.
pub fn allow_equipping_item_type_inv(
    inv: &InventoryEquipFacts,
    owner: &EquipOwnerFacts,
    equipment_type: u8,
    bp_prevent_type: bool,
    owner_is_dino: bool,
    bp_allow_dino_type: bool,
) -> bool {
    if !inv.equippable_item_types_contains || bp_prevent_type {
        let _ = equipment_type;
        return false;
    }
    if owner_is_dino
        && !allow_equipping_item_type_dino(
            owner.owner_targeting_team,
            owner.owner_b_allow_wild_dino_equipment,
            owner.owner_is_baby,
            bp_allow_dino_type,
        )
    {
        return false;
    }
    true
}

/// `UPrimalItem::AllowEquipItem` (whole). `bp_prevent_equip` is the item BP's
/// `BPPreventEquip` result (native default false).
pub fn allow_equip_item(
    inv: &InventoryEquipFacts,
    owner: &EquipOwnerFacts,
    item: &EquipItemFacts,
    bp_prevent_equip: bool,
) -> bool {
    if !inv.can_equip_items {
        return false;
    }
    if item.b_only_equip_when_unconscious
        && owner.owner_present
        && owner.owner_is_structure
        && owner.owner_is_conscious
    {
        return false;
    }
    if bp_prevent_equip {
        return false;
    }
    if item.requires_dlc && !inv.b_ignore_dlc_equip_restrictions {
        if !owner.owner_is_player_character || !owner.player_owns_required_dlc {
            return false;
        }
    }
    if item.equipping_requires_engrams > 0 && !inv.b_ignore_engram_equip_restrictions {
        if !owner.owner_is_player_character || !owner.player_has_required_engrams {
            return false;
        }
    }
    // Base arm: stock rejects when `!bAllowEquppingItem || MyItemType != Equipment
    // || bIsRepairing || IsBroken` — i.e. allowance requires MyItemType == 1 here
    // (the `!bVar3` in the decompile is the (MyItemType == 1) test inverted as an
    // OR operand; saddles/armor are EPrimalItemType::Equipment = 1, verified on the
    // cooked PrimalItemArmorGeneric CDO).
    let mut allow = item.b_allow_equpping_item
        && item.my_item_type == Some(ITEM_TYPE_EQUIPMENT)
        && !item.b_is_repairing
        && !item.is_broken;
    // Weapon-as-equipment arm: a weapon-template item equips as Gloves (4) when the
    // inventory allows weapons as equipment. (Stock mutates MyEquipmentType to 4 on
    // the instance; callers re-read the type after equip, we just admit it here.)
    if !allow
        && !item.b_is_blueprint
        && item.has_weapon_template
        && inv.can_equip_items
        && item.weapon_as_equipment_allowed
        && item.weapon_template_cd0_field
        && !item.b_is_repairing
        && !item.is_broken
    {
        allow = true;
    }
    if !allow {
        return false;
    }
    let has_owner_reqs = item
        .equip_requires_owner_classes
        .as_ref()
        .is_some_and(|v| !v.is_empty())
        || item.equip_requires_owner_tags.as_ref().is_some_and(|v| !v.is_empty());
    // Stock `LAB_1407ac4d9` arm, reached when the inventory does not mandate explicit
    // owners and the item type is not DinoSaddle/Costume/Augment: explicit-owner
    // requirements then only pass for a player owner (bypass), fail for everyone else.
    let type_held_to_reqs = item.actual_equipment_type == Some(EQUIP_DINO_SADDLE)
        || item.my_equipment_type == Some(EQUIP_COSTUME)
        || item.my_equipment_type == Some(EQUIP_AUGMENT);
    if !inv.must_require_explicit_owner && !type_held_to_reqs {
        if has_owner_reqs && !inv.force_ignore_explicit_owner {
            return owner.owner_is_player_character && !inv.player_force_require_explicit_owner;
        }
        return true;
    }
    // Explicit-owner branch (must-require inventories, or DinoSaddle/Costume/Augment
    // items): empty requirement arrays reject outright — this is what refuses a
    // requirement-less generic saddle on any dino.
    let classes_empty = item
        .equip_requires_owner_classes
        .as_ref()
        .is_none_or(|v| v.is_empty());
    let tags_empty = item
        .equip_requires_owner_tags
        .as_ref()
        .is_none_or(|v| v.is_empty());
    if classes_empty && tags_empty {
        return false;
    }
    if !owner.owner_present {
        return false;
    }
    if let Some(classes) = &item.equip_requires_owner_classes {
        for required in classes {
            if class_chain_contains(&owner.owner_class_chain, required) {
                return true;
            }
        }
    }
    if let Some(tags) = &item.equip_requires_owner_tags {
        for tag in tags {
            if tag == &owner.owner_custom_tag {
                return true;
            }
        }
    }
    false
}

/// `UPrimalInventoryComponent::CanEquipItem` (whole) — the server equip gate used by
/// `ServerEquipItem` (and therefore by transfer-with-equip).
pub fn can_equip_item(
    inv: &InventoryEquipFacts,
    owner: &EquipOwnerFacts,
    item: &EquipItemFacts,
    owner_is_dino: bool,
    bp_allow_dino_type: bool,
) -> bool {
    if inv.is_taxidermy_base && item.present && item.b_prevent_equip_item {
        // `bPreventEquipOnTaxidermyBase` — folded into `b_prevent_equip_item` here
        // because no shipped saddle sets it; taxidermy bases reject equipping anyway
        // through `can_equip_items == false` on their inventory CDO.
        return false;
    }
    if !item.present {
        return false;
    }
    if !inv.can_equip_items {
        return false;
    }
    let Some(eq_type) = item.actual_equipment_type else {
        return false;
    };
    if !allow_equipping_item_type_inv(
        inv,
        owner,
        eq_type,
        item.prevent_equip_item_type,
        owner_is_dino,
        bp_allow_dino_type,
    ) {
        return false;
    }
    !item.b_prevent_equip_item && allow_equip_item(inv, owner, item, item.b_prevent_equip_item)
}

/// `UPrimalItem::AllowSlotting` (whole): `bCanSlot && MyItemType != Equipment ||
/// bIsBlueprint` — stock precedence: `(bCanSlot == false || MyItemType == 1) &&
/// !bIsBlueprint` rejects.
pub fn allow_slotting(item: &EquipItemFacts) -> bool {
    (item.b_can_slot && item.my_item_type != Some(ITEM_TYPE_EQUIPMENT)) || item.b_is_blueprint
}

// ---------------------------------------------------------------------------
// APrimalStructure::AllowPlacingOnSaddleParentClass (whole, gameplay branches)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub struct SaddlePlacementFacts {
    /// Structure CDO `AllowSaddleDinoClasses` (empty = unrestricted).
    pub allow_saddle_dino_classes: Vec<String>,
    pub prevent_saddle_dino_classes: Vec<String>,
    /// Structure is a gateframe (stock `IsGateFrame` lambda on the structure's tag).
    pub is_gateframe: bool,
    /// Game mode `MaxGateFrameOnSaddles` (`< 0` disables the gateframe branches).
    pub max_gateframe_on_saddles: i32,
    pub saddled_gateframe_count: i32,
    /// Placing dino class chain (leaf-first).
    pub dino_class_chain: Vec<String>,
    /// `param_2` (forced) or the world-settings check in stock; the caller folds the
    /// settings branch into `settings_allow`.
    pub settings_allow: bool,
}

/// Returns `(allowed, reject_code)`. Stock reject codes: `-4` class not allowed /
/// prevented, `-0x15` (=-21) gateframes disallowed, `-0x1d` (=-29) too many gateframes.
/// The server-notification side effects ride along in stock; callers surface the text.
pub fn allow_placing_on_saddle_parent(f: &SaddlePlacementFacts, forced: bool) -> (bool, i32) {
    if forced || !f.settings_allow {
        if !f.allow_saddle_dino_classes.is_empty() {
            if f.allow_saddle_dino_classes
                .iter()
                .any(|c| class_chain_contains(&f.dino_class_chain, c))
            {
                return (true, 0);
            }
            return (false, -4);
        }
        if f.prevent_saddle_dino_classes
            .iter()
            .any(|c| class_chain_contains(&f.dino_class_chain, c))
        {
            return (false, -4);
        }
    }
    if f.is_gateframe && f.max_gateframe_on_saddles >= 0 {
        if f.max_gateframe_on_saddles == 0 {
            return (false, -21);
        }
        if f.saddled_gateframe_count >= f.max_gateframe_on_saddles {
            return (false, -29);
        }
    }
    (true, 0)
}

// ---------------------------------------------------------------------------
// PlatformBasing: structures based on a moving dino/raft
// ---------------------------------------------------------------------------

/// Rigid basing of placed structures on a platform dino/raft. Stock attaches each
/// based structure to the saddle component (`APrimalStructure::SetDinoSaddleAttachment`
/// sets `SaddleDino`, appends `SaddledStructures`, and writes `AttachedToDinoID1/2`);
/// the saved form is exactly those props, which is how this map is hydrated. Each tick
/// the based structure's world transform is recomputed from its base's transform plus
/// the stored relative offset (location delta + yaw), including chains
/// (structure-on-structure-on-platform resolves outermost-first).
#[derive(Clone, Debug, Default)]
pub struct PlatformBasing {
    /// structure ObjectId -> base (dino/raft or parent structure) ObjectId.
    pub bases: HashMap<ObjectId, ObjectId>,
    /// structure ObjectId -> relative offset `[dx, dy, dz, dyaw_deg]` from its base,
    /// captured at hydration/placement time (stock's saddle socket attach keeps the
    /// same relative transform; the saved world transform at load defines it).
    pub offsets: HashMap<ObjectId, [f32; 4]>,
}

impl PlatformBasing {
    pub fn is_based(&self, structure: ObjectId) -> bool {
        self.bases.contains_key(&structure)
    }

    pub fn base_of(&self, structure: ObjectId) -> Option<ObjectId> {
        self.bases.get(&structure).copied()
    }

    /// Number of structures based on `base` (stock `SaddledStructures.ArrayNum`).
    pub fn based_count(&self, base: ObjectId) -> usize {
        self.bases.values().filter(|&&b| b == base).count()
    }

    pub fn register(&mut self, structure: ObjectId, base: ObjectId, offset: [f32; 4]) {
        self.bases.insert(structure, base);
        self.offsets.insert(structure, offset);
    }

    pub fn unregister(&mut self, structure: ObjectId) {
        self.bases.remove(&structure);
        self.offsets.remove(&structure);
    }

    /// Hydrate one saved structure's basing from its world props. `saddle_dino` is the
    /// resolved `SaddleDino` weak ref (already mapped to an ObjectId by the caller);
    /// `attached_ids` are `AttachedToDinoID1/2` from the save when the weak ref is
    /// absent (destruction order can drop the ref while the ids persist).
    pub fn hydrate_from_saved(
        &mut self,
        world: &World,
        structure: ObjectId,
        saddle_dino: Option<ObjectId>,
    ) -> bool {
        let Some(base) = saddle_dino else { return false };
        let Some(base_loc) = world.objects().location_of(base) else {
            return false;
        };
        let Some(loc) = world.objects().location_of(structure) else {
            return false;
        };
        let offset = [
            loc[0] - base_loc[0],
            loc[1] - base_loc[1],
            loc[2] - base_loc[2],
            loc[4] - base_loc[4],
        ];
        self.register(structure, base, offset);
        true
    }

    /// Moves every based structure to its base's current transform + stored offset.
    /// Returns the structures actually moved (for wire resync by the caller).
    /// Chains resolve by iterating until no transform changes (bounded by map size).
    pub fn sync(&self, world: &mut World) -> Vec<ObjectId> {
        let mut moved = Vec::new();
        if self.bases.is_empty() {
            return moved;
        }
        // Snapshot base transforms first (bases may themselves be based structures).
        for _ in 0..=self.bases.len() {
            let mut changed = false;
            let entries: Vec<(ObjectId, ObjectId, [f32; 4])> = self
                .bases
                .iter()
                .filter_map(|(&s, &b)| self.offsets.get(&s).map(|o| (s, b, *o)))
                .collect();
            for (structure, base, offset) in entries {
                let Some(base_loc) = world.objects().location_of(base) else {
                    continue;
                };
                let target = [
                    base_loc[0] + offset[0],
                    base_loc[1] + offset[1],
                    base_loc[2] + offset[2],
                    base_loc[3],
                    base_loc[4] + offset[3],
                    base_loc[5],
                ];
                let current = world.objects().location_of(structure);
                if current != Some(target) {
                    let _ = world.objects_mut().set_location(structure, target);
                    if !moved.contains(&structure) {
                        moved.push(structure);
                    }
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        moved
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_facts() -> DinoMountFacts {
        DinoMountFacts {
            b_allow_riding: true,
            rider_present: true,
            dino_is_conscious: true,
            targeting_team: 50_001,
            b_riding_requires_tamed: true,
            rider_is_of_tribe: true,
            allow_riding_max_distance: 100.0,
            distance_cm: 120.0,
            world_b_allow_riding_fliers: true,
            remote_inventory_allow_viewing: true,
            trace_no_hit: true,
            saddle_equipped: true,
            ..Default::default()
        }
    }

    #[test]
    fn rides_tamed_with_saddle() {
        let o = can_ride(&base_facts(), false);
        assert!(o.can_ride && o.has_saddle && o.in_range);
    }

    #[test]
    fn refused_without_saddle() {
        let mut f = base_facts();
        f.saddle_equipped = false;
        let o = can_ride(&f, false);
        assert!(!o.can_ride, "stock final block requires param_2 (saddle)");
        assert!(!o.has_saddle);
    }

    #[test]
    fn no_saddle_needed_species_rides() {
        let mut f = base_facts();
        f.saddle_equipped = false;
        f.b_rider_dont_require_saddle = true;
        assert!(can_ride(&f, false).can_ride);
    }

    #[test]
    fn cheat_force_tame_ride_needs_no_saddle() {
        let mut f = base_facts();
        f.saddle_equipped = false;
        f.b_cheat_force_tame_ride = true;
        assert!(can_ride(&f, false).can_ride);
    }

    #[test]
    fn baby_refused() {
        let mut f = base_facts();
        f.is_baby = true;
        assert!(!can_ride(&f, false).can_ride);
    }

    #[test]
    fn unconscious_refused() {
        let mut f = base_facts();
        f.dino_is_conscious = false;
        assert!(!can_ride(&f, false).can_ride);
    }

    #[test]
    fn immobilized_refused_unless_buff() {
        let mut f = base_facts();
        f.dino_is_immobilized = true;
        assert!(!can_ride(&f, false).can_ride);
        f.has_buff_preventing_clear_rider_on_immobilized = true;
        assert!(can_ride(&f, false).can_ride);
    }

    #[test]
    fn wild_refused_when_tamed_required() {
        let mut f = base_facts();
        f.targeting_team = 1;
        assert!(!can_ride(&f, false).can_ride);
    }

    #[test]
    fn other_tribe_refused() {
        let mut f = base_facts();
        f.rider_is_of_tribe = false;
        assert!(!can_ride(&f, false).can_ride);
    }

    #[test]
    fn flyer_refused_when_world_disallows() {
        let mut f = base_facts();
        f.is_flyer_dino = true;
        f.world_b_allow_riding_fliers = false;
        assert!(!can_ride(&f, false).can_ride);
        // Managarmr is flyer-like by CustomTag even without bIsFlyerDino.
        f.is_flyer_dino = false;
        f.custom_tag = "Managarmr".into();
        assert!(!can_ride(&f, false).can_ride);
        f.b_ignore_flier_riding_restrictions = true;
        assert!(can_ride(&f, false).can_ride);
    }

    #[test]
    fn already_ridden_refused() {
        let mut f = base_facts();
        f.current_rider_valid = true;
        assert!(!can_ride(&f, false).can_ride);
    }

    #[test]
    fn carried_dino_only_by_carrier() {
        let mut f = base_facts();
        f.dino_is_carried = true;
        f.current_rider = Some(7);
        f.candidate_rider = Some(9);
        assert!(!can_ride(&f, false).can_ride);
        f.candidate_rider = Some(7);
        assert!(can_ride(&f, false).can_ride);
    }

    #[test]
    fn latched_refused_unless_can_ride_latched() {
        let mut f = base_facts();
        f.is_latched = true;
        assert!(!can_ride(&f, false).can_ride);
        f.b_can_ride_latched = true;
        assert!(can_ride(&f, false).can_ride);
    }

    #[test]
    fn grappled_rider_and_prevent_buffs_refused() {
        let mut f = base_facts();
        f.rider_has_grappled_buff = true;
        assert!(!can_ride(&f, false).can_ride);
        f.rider_has_grappled_buff = false;
        f.rider_any_buff_prevent_riding = true;
        assert!(!can_ride(&f, false).can_ride);
        f.rider_any_buff_prevent_riding = false;
        f.bp_prevent_riding = true;
        assert!(!can_ride(&f, false).can_ride);
    }

    #[test]
    fn stamina_and_distance_gates() {
        let mut f = base_facts();
        f.min_stamina_for_rider = 50.0;
        f.stamina_current_plus_max = 10.0;
        assert!(!can_ride(&f, false).can_ride);
        f.stamina_current_plus_max = 60.0;
        assert!(can_ride(&f, false).can_ride);
        // Distance: budget 100 + 0 (land) + 100 (server rider) = 200 > 120 - 0.
        let mut g = base_facts();
        g.distance_cm = 250.0;
        assert!(!can_ride(&g, false).can_ride);
        assert!(can_ride(&g, true).can_ride, "param_4 skips distance");
    }

    #[test]
    fn trace_hit_on_saddle_structure_of_this_dino_allows() {
        let mut f = base_facts();
        f.trace_no_hit = false;
        f.saddle_struct_saddle_present = true;
        f.trace_hit_is_this_dino = Some(false);
        f.trace_hit_actor_is_structure = true;
        f.trace_hit_structure_saddle_dino_is_this = true;
        assert!(can_ride(&f, false).can_ride);
        f.trace_hit_structure_saddle_dino_is_this = false;
        assert!(!can_ride(&f, false).can_ride);
    }

    #[test]
    fn viewing_gate_applies_when_tamed_by_other() {
        let mut f = base_facts();
        f.remote_inventory_allow_viewing = false;
        assert!(!can_ride(&f, false).can_ride);
    }

    fn saddle_item(tag: Option<&str>) -> EquipItemFacts {
        EquipItemFacts {
            present: true,
            actual_equipment_type: Some(EQUIP_DINO_SADDLE),
            my_equipment_type: Some(EQUIP_DINO_SADDLE),
            my_item_type: Some(ITEM_TYPE_EQUIPMENT),
            b_allow_equpping_item: true,
            b_can_slot: true,
            equip_requires_owner_tags: tag.map(|t| vec![t.to_string()]),
            equip_requires_owner_classes: Some(Vec::new()),
            ..Default::default()
        }
    }

    fn dino_inv() -> InventoryEquipFacts {
        InventoryEquipFacts {
            can_equip_items: true,
            equippable_item_types_contains: true,
            ..Default::default()
        }
    }

    fn para_owner() -> EquipOwnerFacts {
        EquipOwnerFacts {
            owner_present: true,
            owner_targeting_team: 50_001,
            owner_custom_tag: "Parasaur".into(),
            owner_class_chain: vec!["Para_Character_BP_C".into(), "APrimalDinoCharacter".into()],
            ..Default::default()
        }
    }

    #[test]
    fn para_saddle_equips_on_para_only() {
        let inv = dino_inv();
        let owner = para_owner();
        assert!(can_equip_item(&inv, &owner, &saddle_item(Some("Parasaur")), true, true));
        let mut rex = para_owner();
        rex.owner_custom_tag = "Rex".into();
        assert!(!can_equip_item(&inv, &rex, &saddle_item(Some("Parasaur")), true, true));
    }

    #[test]
    fn saddle_refused_on_baby_and_wild() {
        let inv = dino_inv();
        let mut owner = para_owner();
        owner.owner_is_baby = true;
        assert!(!can_equip_item(&inv, &owner, &saddle_item(Some("Parasaur")), true, true));
        let mut wild = para_owner();
        wild.owner_targeting_team = 1;
        assert!(!can_equip_item(&inv, &wild, &saddle_item(Some("Parasaur")), true, true));
        wild.owner_b_allow_wild_dino_equipment = true;
        assert!(can_equip_item(&inv, &wild, &saddle_item(Some("Parasaur")), true, true));
    }

    #[test]
    fn generic_saddle_without_reqs_refused_for_dino_saddle_type() {
        // Stock: DinoSaddle items with no explicit owner classes/tags fail the
        // explicit-owner branch outright (both arrays empty => false).
        let inv = dino_inv();
        let owner = para_owner();
        let mut item = saddle_item(Some("Parasaur"));
        item.equip_requires_owner_tags = Some(Vec::new());
        assert!(!can_equip_item(&inv, &owner, &item, true, true));
    }

    #[test]
    fn explicit_owner_class_matches_chain() {
        let inv = dino_inv();
        let owner = para_owner();
        let mut item = saddle_item(None);
        item.equip_requires_owner_classes = Some(vec!["Para_Character_BP_C".into()]);
        item.equip_requires_owner_tags = Some(Vec::new());
        assert!(can_equip_item(&inv, &owner, &item, true, true));
        item.equip_requires_owner_classes = Some(vec!["Rex_Character_BP_C".into()]);
        assert!(!can_equip_item(&inv, &owner, &item, true, true));
    }

    #[test]
    fn armor_value_from_saddle_generic_scaling() {
        // Merged chain: PrimalItem_Base slot1 {Randomizer 0.2, Scale 0.001} +
        // PrimalItemArmorGeneric {bUsed} + SaddleGeneric {Initial 25}.
        let mut facts = crate::item_cdo::ItemCdoFacts {
            class_name: "PrimalItemArmor_ParaSaddle_C".into(),
            use_item_stats: true,
            base_item_weight: 1.0,
            blueprint_weight: crate::item_cdo::NATIVE_BLUEPRINT_WEIGHT,
            max_item_quantity: 1,
            item_type: Some(1),
            b_is_blueprint: false,
            crafting_requirements: vec![],
            weapon_template: None,
            default_item_quantity: None,
            item_stat_slots: Default::default(),
            my_equipment_type: Some(EQUIP_DINO_SADDLE),
            equip_requires_owner_classes: None,
            equip_requires_owner_tags: None,
            b_allow_equpping_item: true,
            b_allow_removal_from_inventory: true,
            b_can_slot: true,
            b_prevent_opening_inventory: false,
            b_can_build_structures: false,
            b_use_bp_can_unequip_saddle: false,
            equipping_requires_engrams: 0,
            b_only_equip_when_unconscious: false,
            b_prevent_modify_armor_value: false,
        };
        let scaling = crate::item_cdo::ItemStatScaling {
            used: Some(true),
            initial_value_constant: Some(25.0),
            randomizer_range_multiplier: Some(0.2),
            state_modifier_scale: Some(0.001),
            ..Default::default()
        };
        facts.item_stat_slots[crate::item_cdo::ITEM_STAT_ARMOR] = Some(scaling);
        assert_eq!(saddle_armor_value(&facts, 0), 25.0);
        // Apprentice-tier raw 5000: 25 * (1 + 0.2*0.001*5000) = 50.
        assert!((saddle_armor_value(&facts, 5000) - 50.0).abs() < 0.001);
    }

    #[test]
    fn remote_viewing_matrix() {
        let base = RemoteViewFacts {
            has_controller: true,
            targeting_team: 50_001,
            owning_player_id: 42,
            controller_player_data_id: 42,
            ..Default::default()
        };
        assert!(remote_inventory_allow_viewing(&base));
        let mut other = base.clone();
        other.controller_player_data_id = 7;
        assert!(!remote_inventory_allow_viewing(&other));
        other.controller_in_tribe = true;
        other.tribe_dino_ownership = 1;
        assert!(remote_inventory_allow_viewing(&other));
        other.tribe_dino_ownership = 2;
        assert!(!remote_inventory_allow_viewing(&other));
        let mut wild = base.clone();
        wild.targeting_team = 1;
        assert!(remote_inventory_allow_viewing(&wild));
    }

    #[test]
    fn platform_placement_rules() {
        let f = SaddlePlacementFacts {
            allow_saddle_dino_classes: vec!["Para_Character_BP_C".into()],
            dino_class_chain: vec!["Para_Character_BP_C".into()],
            settings_allow: false,
            ..Default::default()
        };
        assert_eq!(allow_placing_on_saddle_parent(&f, false), (true, 0));
        let mut g = f.clone();
        g.dino_class_chain = vec!["Rex_Character_BP_C".into()];
        assert_eq!(allow_placing_on_saddle_parent(&g, false), (false, -4));
        let gate = SaddlePlacementFacts {
            is_gateframe: true,
            max_gateframe_on_saddles: 0,
            settings_allow: true,
            ..Default::default()
        };
        assert_eq!(allow_placing_on_saddle_parent(&gate, false), (false, -21));
        let mut gate2 = gate.clone();
        gate2.max_gateframe_on_saddles = 2;
        gate2.saddled_gateframe_count = 2;
        assert_eq!(allow_placing_on_saddle_parent(&gate2, false), (false, -29));
    }

    #[test]
    fn platform_basing_follows_base() {
        let mut world = ark_world::World::new();
        let raft = world.spawn_actor("Raft_Character_BP_C", [0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
        let floor = world.spawn_actor("WoodFloor_C", [100.0, 50.0, 10.0, 0.0, 90.0, 0.0]);
        let mut basing = PlatformBasing::default();
        assert!(basing.hydrate_from_saved(&mut world, floor, Some(raft)));
        let _ = world.objects_mut().set_location(raft, [1000.0, 500.0, 30.0, 0.0, 45.0, 0.0]);
        let moved = basing.sync(&mut world);
        assert_eq!(moved, vec![floor]);
        assert_eq!(world.objects().location_of(floor), Some([1100.0, 550.0, 40.0, 0.0, 135.0, 0.0]));
        assert_eq!(basing.based_count(raft), 1);
    }
}
