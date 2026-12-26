//! Auto-generated complete stock ARK: Survival Evolved v361.7 (UE 4.5, Linux
//! `ShooterGameServer`) `FRepLayout` field tables + `FClassNetCache` RPC tables.
//!
//! GENERATED from the live in-memory dump in
//! `2026-12-15-native-post-join-replication/raw-stock-netlayout.txt` (38 classes,
//! 591 own RPC entries, 445 own replicated fields) merged with
//! `stock-layouts-summary.txt` (top-level `FRepLayout` handles for 14 classes and
//! typed RPC parameters for 577 `(owner, function)` pairs) and the hand-verified
//! parameter tables already in [`super::stock_layouts`] (priority where both exist;
//! they cover the 11 `UCharacterMovementComponent` RPCs the summary omits).
//!
//! Counting (matches the Stage 88.41 brief):
//! - All 38 dumped classes are generated below. 24 carry own net fields
//!   (`field_count > 0`); the other 14 (`Object`, `Info`, inherited-only Blueprint
//!   classes such as `Dino_Character_BP_C`, ...) resolve their full cache through
//!   their parent chain via `build_all_stock_net_caches`. (The summary header
//!   reports 30 captured class RepLayouts; the raw dump lists 38 net caches —
//!   this module covers the superset rather than guessing which 30 were meant.)
//! - 242 unique `Client*`/`Multi*` RPC names (221 `Client*` + 21 `Multi*`),
//!   including the PDB-verified `PrimalBuff::ClientReceiveRelatedMissionData`
//!   and `Multi_SyncBuffLifetime` added after the dump merge.
//! - 252 reachable server RPC names: 246 `Server*`-prefixed stock entries + 5
//!   server-flagged entries whose names do not start with `Server`
//!   (`CheckCheatsPassword`, `CheckRequestSpectator`, `InitCharacterPainting`,
//!   `PlayEmoteAnimation`, `SetCarriedPitchYaw`) + the `ServerExec` alias of
//!   `ServerCheat` (idx 116) that `stock_layouts` registers for client compat.
//! - 3 RPCs have no parameter detail in either dump source and are generated
//!   with an empty parameter list: `ClientAdjustRootMotionPosition`,
//!   `ClientDrawDebugSphere`, `ServerJumpOutOfWater` (all on
//!   `CharacterMovementComponent`). Their indices/flags are exact.
//!
//! Regenerate by re-running the parsing recipe in the Stage 88.41 handoff report;
//! do not hand-edit the generated tables — fix the dump merge instead.

use crate::bitstream::VectorQuantize;
use crate::replayout::{ClassNetCache, PropType, RpcFunctionDef, RpcDirection};
pub use crate::gen_replicated_classes::{
    EXTRA_REPLICATED_CLASSES, PDB_REPLICATED_CLASSES, all_pdb_replicated_layouts,
    find_pdb_replicated_class,
};

/// One generated RPC parameter (`UProperty` name/class/detail + optional struct subfields).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GenParam {
    pub name: &'static str,
    pub prop_class: &'static str,
    /// `"-"`, a struct/enum detail (`"Vector"`, `"6:EChatSendMode"`), or for
    /// `ArrayProperty` the inner spec (`"FloatProperty"`, `"StructProperty(DataSet)"`).
    pub detail: &'static str,
    pub sub_fields: &'static [GenSubField],
}

/// One flattened subfield of a struct-typed generated RPC parameter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GenSubField {
    pub name: &'static str,
    pub prop_class: &'static str,
    pub detail: &'static str,
}

/// One generated `FClassNetCache` RPC entry (exact stock `FieldNetIndex` + `UFunction` flags).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GenRpc {
    pub field_net_index: u32,
    pub name: &'static str,
    pub flags: u32,
    pub params: &'static [GenParam],
}

/// One generated replicated-field entry. For the 14 classes detailed in the summary
/// dump this is a top-level `FRepLayout` handle (inherited + own, flattened); for the
/// other classes it is an own-class field from the raw dump with `handle = 0` (unknown)
/// and `prop_class = "-"` when the dump carries no property-class detail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GenField {
    pub handle: u16,
    pub name: &'static str,
    pub prop_class: &'static str,
    pub detail: &'static str,
    pub array_index: u32,
    pub condition: i32,
    pub flags: u32,
}

/// One generated stock class: exact `FieldsBase`/`FieldCount`/`MaxIndex` plus its
/// own RPCs and replicated fields.
#[derive(Clone, Copy, Debug)]
pub struct GenClassSpec {
    pub class_path: &'static str,
    pub short_name: &'static str,
    pub super_class: Option<&'static str>,
    pub fields_base: u32,
    pub field_count: u32,
    pub max_field_index: u32,
    pub rpcs: &'static [GenRpc],
    pub fields: &'static [GenField],
}

const P_ACTOR_ACTORPLAYSOUND: &[GenParam] = &[
    GenParam { name: "SoundAsset", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bAttach", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "BoneName", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "LocOffset", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
];
const P_ACTOR_ACTORPLAYSOUNDUNRELIABLE: &[GenParam] = &[
    GenParam { name: "SoundAsset", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bAttach", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "BoneName", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "LocOffset", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
];
const P_ACTOR_MULTICASTDRAWDEBUGARROW: &[GenParam] = &[
    GenParam { name: "LineStart", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "LineEnd", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "ArrowSize", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "LineColor", prop_class: "StructProperty", detail: "LinearColor", sub_fields: &[] },
    GenParam { name: "Duration", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "enableInShipping", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_ACTOR_MULTICASTDRAWDEBUGBOX: &[GenParam] = &[
    GenParam { name: "Center", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "Extent", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "LineColor", prop_class: "StructProperty", detail: "LinearColor", sub_fields: &[] },
    GenParam { name: "Rotation", prop_class: "StructProperty", detail: "Rotator", sub_fields: &[] },
    GenParam { name: "Duration", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "enableInShipping", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_ACTOR_MULTICASTDRAWDEBUGCAMERA: &[GenParam] = &[
    GenParam { name: "CameraActor", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "CameraColor", prop_class: "StructProperty", detail: "LinearColor", sub_fields: &[] },
    GenParam { name: "Duration", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "enableInShipping", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_ACTOR_MULTICASTDRAWDEBUGCAPSULE: &[GenParam] = &[
    GenParam { name: "Center", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "HalfHeight", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Radius", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Rotation", prop_class: "StructProperty", detail: "Rotator", sub_fields: &[] },
    GenParam { name: "LineColor", prop_class: "StructProperty", detail: "LinearColor", sub_fields: &[] },
    GenParam { name: "Duration", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "enableInShipping", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_ACTOR_MULTICASTDRAWDEBUGCAPSULEWITHEXTENTS: &[GenParam] = &[
    GenParam { name: "Top", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "Bottom", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "Radius", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "LineColor", prop_class: "StructProperty", detail: "LinearColor", sub_fields: &[] },
    GenParam { name: "Duration", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bPersistent", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "enableInShipping", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_ACTOR_MULTICASTDRAWDEBUGCOORDINATESYSTEM: &[GenParam] = &[
    GenParam { name: "AxisLoc", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "AxisRot", prop_class: "StructProperty", detail: "Rotator", sub_fields: &[] },
    GenParam { name: "Scale", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Duration", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Thickness", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "enableInShipping", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_ACTOR_MULTICASTDRAWDEBUGCYLINDER: &[GenParam] = &[
    GenParam { name: "Start", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "End", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "Radius", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Segments", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "LineColor", prop_class: "StructProperty", detail: "LinearColor", sub_fields: &[] },
    GenParam { name: "Duration", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "enableInShipping", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_ACTOR_MULTICASTDRAWDEBUGLINE: &[GenParam] = &[
    GenParam { name: "LineStart", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "LineEnd", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "LineColor", prop_class: "StructProperty", detail: "LinearColor", sub_fields: &[] },
    GenParam { name: "Duration", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Thickness", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "enableInShipping", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_ACTOR_MULTICASTDRAWDEBUGLINETRACEHITRESULT: &[GenParam] = &[
    GenParam { name: "Hit", prop_class: "StructProperty", detail: "HitResult", sub_fields: &[] },
    GenParam { name: "TraceStart", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "TraceEnd", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "StartColor", prop_class: "StructProperty", detail: "LinearColor", sub_fields: &[] },
    GenParam { name: "HitColor", prop_class: "StructProperty", detail: "LinearColor", sub_fields: &[] },
    GenParam { name: "LineThickness", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "HitSize", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bDrawHitNormal", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "HitNormalColor", prop_class: "StructProperty", detail: "LinearColor", sub_fields: &[] },
    GenParam { name: "HitNormalLength", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Duration", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "enableInShipping", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_ACTOR_MULTICASTDRAWDEBUGPLANE: &[GenParam] = &[
    GenParam { name: "PlaneCoordinates", prop_class: "StructProperty", detail: "Plane", sub_fields: &[] },
    GenParam { name: "Location", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "Size", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "PlaneColor", prop_class: "StructProperty", detail: "LinearColor", sub_fields: &[] },
    GenParam { name: "Duration", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "enableInShipping", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_ACTOR_MULTICASTDRAWDEBUGPOINT: &[GenParam] = &[
    GenParam { name: "Position", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "Size", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "PointColor", prop_class: "StructProperty", detail: "LinearColor", sub_fields: &[] },
    GenParam { name: "Duration", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "enableInShipping", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_ACTOR_MULTICASTDRAWDEBUGSPHERE: &[GenParam] = &[
    GenParam { name: "Center", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "Radius", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Segments", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "LineColor", prop_class: "StructProperty", detail: "LinearColor", sub_fields: &[] },
    GenParam { name: "Duration", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "enableInShipping", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_ACTOR_MULTICASTDRAWDEBUGSTRING: &[GenParam] = &[
    GenParam { name: "TextLocation", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "Text", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "TestBaseActor", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "TextColor", prop_class: "StructProperty", detail: "LinearColor", sub_fields: &[] },
    GenParam { name: "Duration", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "enableInShipping", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_ACTOR_NETATTACHROOTCOMPONENTTO: &[GenParam] = &[
    GenParam { name: "InParent", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "InSocketName", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "RelativeLocation", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "RelativeRotation", prop_class: "StructProperty", detail: "Rotator", sub_fields: &[] },
];
const P_ACTOR_PROPERTYSERVERTOCLIENTS: &[GenParam] = &[
    GenParam { name: "ActorToRep", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "PropertyName", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ReplicationData", prop_class: "ArrayProperty", detail: "ByteProperty", sub_fields: &[] },
];
const RPCS_ACTOR: &[GenRpc] = &[
    GenRpc { field_net_index: 0, name: "ActorPlaySound", flags: 0x04824cc0, params: P_ACTOR_ACTORPLAYSOUND },
    GenRpc { field_net_index: 1, name: "ActorPlaySoundUnreliable", flags: 0x04824c40, params: P_ACTOR_ACTORPLAYSOUNDUNRELIABLE },
    GenRpc { field_net_index: 8, name: "MulticastDrawDebugArrow", flags: 0x00824cc0, params: P_ACTOR_MULTICASTDRAWDEBUGARROW },
    GenRpc { field_net_index: 9, name: "MulticastDrawDebugBox", flags: 0x00824cc0, params: P_ACTOR_MULTICASTDRAWDEBUGBOX },
    GenRpc { field_net_index: 10, name: "MulticastDrawDebugCamera", flags: 0x00824cc0, params: P_ACTOR_MULTICASTDRAWDEBUGCAMERA },
    GenRpc { field_net_index: 11, name: "MulticastDrawDebugCapsule", flags: 0x00824cc0, params: P_ACTOR_MULTICASTDRAWDEBUGCAPSULE },
    GenRpc { field_net_index: 12, name: "MulticastDrawDebugCapsuleWithExtents", flags: 0x00824cc0, params: P_ACTOR_MULTICASTDRAWDEBUGCAPSULEWITHEXTENTS },
    GenRpc { field_net_index: 13, name: "MulticastDrawDebugCoordinateSystem", flags: 0x00824cc0, params: P_ACTOR_MULTICASTDRAWDEBUGCOORDINATESYSTEM },
    GenRpc { field_net_index: 14, name: "MulticastDrawDebugCylinder", flags: 0x00824cc0, params: P_ACTOR_MULTICASTDRAWDEBUGCYLINDER },
    GenRpc { field_net_index: 15, name: "MulticastDrawDebugLine", flags: 0x00824cc0, params: P_ACTOR_MULTICASTDRAWDEBUGLINE },
    GenRpc { field_net_index: 16, name: "MulticastDrawDebugLineTraceHitResult", flags: 0x04824cc0, params: P_ACTOR_MULTICASTDRAWDEBUGLINETRACEHITRESULT },
    GenRpc { field_net_index: 17, name: "MulticastDrawDebugPlane", flags: 0x00824cc0, params: P_ACTOR_MULTICASTDRAWDEBUGPLANE },
    GenRpc { field_net_index: 18, name: "MulticastDrawDebugPoint", flags: 0x00824cc0, params: P_ACTOR_MULTICASTDRAWDEBUGPOINT },
    GenRpc { field_net_index: 19, name: "MulticastDrawDebugSphere", flags: 0x00824cc0, params: P_ACTOR_MULTICASTDRAWDEBUGSPHERE },
    GenRpc { field_net_index: 20, name: "MulticastDrawDebugString", flags: 0x00824cc0, params: P_ACTOR_MULTICASTDRAWDEBUGSTRING },
    GenRpc { field_net_index: 21, name: "NetAttachRootComponentTo", flags: 0x00824cc0, params: P_ACTOR_NETATTACHROOTCOMPONENTTO },
    GenRpc { field_net_index: 22, name: "NetDetachRootComponentFromAny", flags: 0x00024cc0, params: &[] },
    GenRpc { field_net_index: 24, name: "PropertyServerToClients", flags: 0x00024cc0, params: P_ACTOR_PROPERTYSERVERTOCLIENTS },
];
const FIELDS_ACTOR: &[GenField] = &[
    GenField { handle: 0, name: "AttachmentReplication", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bCanBeDamaged", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bHidden", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bReplicateMovement", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bTearOff", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "Instigator", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "Owner", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "RemoteRole", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "ReplicatedMovement", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "Role", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "TargetingTeam", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const RPCS_OBJECT: &[GenRpc] = &[];
const FIELDS_OBJECT: &[GenField] = &[];
const P_CONTROLLER_CLIENTSETLOCATION: &[GenParam] = &[
    GenParam { name: "NewLocation", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "NewRotation", prop_class: "StructProperty", detail: "Rotator", sub_fields: &[] },
];
const P_CONTROLLER_CLIENTSETROTATION: &[GenParam] = &[
    GenParam { name: "NewRotation", prop_class: "StructProperty", detail: "Rotator", sub_fields: &[] },
    GenParam { name: "bResetCamera", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const RPCS_CONTROLLER: &[GenRpc] = &[
    GenRpc { field_net_index: 29, name: "ClientSetLocation", flags: 0x01820cc0, params: P_CONTROLLER_CLIENTSETLOCATION },
    GenRpc { field_net_index: 30, name: "ClientSetRotation", flags: 0x01820cc0, params: P_CONTROLLER_CLIENTSETROTATION },
];
const FIELDS_CONTROLLER: &[GenField] = &[
    GenField { handle: 0, name: "Pawn", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "PlayerState", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const P_PLAYERCONTROLLER_CLIENTADDTEXTURESTREAMINGLOC: &[GenParam] = &[
    GenParam { name: "InLoc", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "Duration", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bOverrideLocation", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTCAPBANDWIDTH: &[GenParam] = &[
    GenParam { name: "Cap", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTENABLENETWORKVOICE: &[GenParam] = &[
    GenParam { name: "bEnable", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTGAMEENDED: &[GenParam] = &[
    GenParam { name: "EndGameFocus", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bIsWinner", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTGOTOSTATE: &[GenParam] = &[
    GenParam { name: "NewState", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTIGNORELOOKINPUT: &[GenParam] = &[
    GenParam { name: "bIgnore", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTIGNOREMOVEINPUT: &[GenParam] = &[
    GenParam { name: "bIgnore", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTMESSAGE: &[GenParam] = &[
    GenParam { name: "S", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Type", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "MsgLifeTime", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTMUTEPLAYER: &[GenParam] = &[
    GenParam { name: "PlayerId", prop_class: "StructProperty", detail: "UniqueNetIdRepl", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTNETGUIDACTORDELETION: &[GenParam] = &[
    GenParam { name: "TheNetGUID", prop_class: "StructProperty", detail: "NetworkGUID", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTNOTIFYRECONNECTED: &[GenParam] = &[
    GenParam { name: "NewPawn", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTNOTIFYRESPAWNED: &[GenParam] = &[
    GenParam { name: "NewPawn", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "IsFirstSpawn", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTPLAYCAMERAANIM: &[GenParam] = &[
    GenParam { name: "AnimToPlay", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Scale", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Rate", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "BlendInTime", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "BlendOutTime", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bLoop", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bRandomStartTime", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Space", prop_class: "ByteProperty", detail: "4:ECameraAnimPlaySpace", sub_fields: &[] },
    GenParam { name: "CustomPlaySpace", prop_class: "StructProperty", detail: "Rotator", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTPLAYCAMERASHAKE: &[GenParam] = &[
    GenParam { name: "Shake", prop_class: "ClassProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Scale", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "PlaySpace", prop_class: "ByteProperty", detail: "4:ECameraAnimPlaySpace", sub_fields: &[] },
    GenParam { name: "UserPlaySpaceRot", prop_class: "StructProperty", detail: "Rotator", sub_fields: &[] },
    GenParam { name: "Speed", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bForceUseWorldCameraShakeScale", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTPLAYFORCEFEEDBACK: &[GenParam] = &[
    GenParam { name: "ForceFeedbackEffect", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bLooping", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Tag", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTPLAYSOUND: &[GenParam] = &[
    GenParam { name: "Sound", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "VolumeMultiplier", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "PitchMultiplier", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTPLAYSOUNDATLOCATION: &[GenParam] = &[
    GenParam { name: "Sound", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Location", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "VolumeMultiplier", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "PitchMultiplier", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTPREPAREMAPCHANGE: &[GenParam] = &[
    GenParam { name: "LevelName", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bFirst", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bLast", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTPRESTREAMTEXTURES: &[GenParam] = &[
    GenParam { name: "ForcedActor", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ForceDuration", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bEnableStreaming", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "CinematicTextureGroups", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTPROCESSNETEXECCOMMAND: &[GenParam] = &[
    GenParam { name: "forActor", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "CommandName", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ExecParams", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTPROCESSNETEXECCOMMANDBP: &[GenParam] = &[
    GenParam { name: "forActor", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "CommandName", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ExecParams", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTPROCESSNETEXECCOMMANDUNRELIABLE: &[GenParam] = &[
    GenParam { name: "forActor", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "CommandName", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ExecParams", prop_class: "StructProperty", detail: "NetExecParams", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTPROCESSNETEXECCOMMANDUNRELIABLEBP: &[GenParam] = &[
    GenParam { name: "forActor", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "CommandName", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ExecParams", prop_class: "StructProperty", detail: "BPNetExecParams", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTPROCESSSIMPLENETEXECCOMMANDBP: &[GenParam] = &[
    GenParam { name: "forActor", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "CommandName", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTPROCESSSIMPLENETEXECCOMMANDUNRELIABLEBP: &[GenParam] = &[
    GenParam { name: "forActor", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "CommandName", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTRECEIVELOCALIZEDMESSAGE: &[GenParam] = &[
    GenParam { name: "Message", prop_class: "ClassProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Switch", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "RelatedPlayerState_1", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "RelatedPlayerState_2", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "OptionalObject", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTREPOBJREF: &[GenParam] = &[
    GenParam { name: "Object", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTRESTART: &[GenParam] = &[
    GenParam { name: "NewPawn", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTRETRYCLIENTRESTART: &[GenParam] = &[
    GenParam { name: "NewPawn", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTRETURNTOMAINMENU: &[GenParam] = &[
    GenParam { name: "ReturnReason", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTSETCAMERAFADE: &[GenParam] = &[
    GenParam { name: "bEnableFading", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "FadeColor", prop_class: "StructProperty", detail: "Color", sub_fields: &[] },
    GenParam { name: "FadeAlpha", prop_class: "StructProperty", detail: "Vector2D", sub_fields: &[] },
    GenParam { name: "FadeTime", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bFadeAudio", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTSETCAMERAMODE: &[GenParam] = &[
    GenParam { name: "NewCamMode", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTSETCINEMATICMODE: &[GenParam] = &[
    GenParam { name: "bInCinematicMode", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bAffectsMovement", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bAffectsTurning", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bAffectsHUD", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTSETFORCEMIPLEVELSTOBERESIDENT: &[GenParam] = &[
    GenParam { name: "Material", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ForceDuration", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "CinematicTextureGroups", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTSETHUD: &[GenParam] = &[
    GenParam { name: "NewHUDClass", prop_class: "ClassProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTSETVIEWTARGET: &[GenParam] = &[
    GenParam { name: "A", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "TransitionParams", prop_class: "StructProperty", detail: "ViewTargetTransitionParams", sub_fields: S_P_PLAYERCONTROLLER_CLIENTSETVIEWTARGET_TRANSITIONPARAMS },
];
const S_P_PLAYERCONTROLLER_CLIENTSETVIEWTARGET_TRANSITIONPARAMS: &[GenSubField] = &[
    GenSubField { name: "BlendTime", prop_class: "FloatProperty", detail: "-" },
    GenSubField { name: "BlendFunction", prop_class: "ByteProperty", detail: "6:EViewTargetBlendFunction" },
    GenSubField { name: "BlendExp", prop_class: "FloatProperty", detail: "-" },
    GenSubField { name: "bLockOutgoing", prop_class: "BoolProperty", detail: "-" },
];
const P_PLAYERCONTROLLER_CLIENTSPAWNCAMERALENSEFFECT: &[GenParam] = &[
    GenParam { name: "LensEffectEmitterClass", prop_class: "ClassProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTSTOPCAMERAANIM: &[GenParam] = &[
    GenParam { name: "AnimToStop", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTSTOPCAMERASHAKE: &[GenParam] = &[
    GenParam { name: "Shake", prop_class: "ClassProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTSTOPFORCEFEEDBACK: &[GenParam] = &[
    GenParam { name: "ForceFeedbackEffect", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Tag", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTTEAMMESSAGE: &[GenParam] = &[
    GenParam { name: "SenderPlayerState", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "S", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Type", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "MsgLifeTime", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTTELEPORTSUCCEEDED: &[GenParam] = &[
    GenParam { name: "TeleportLoc", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "TeleportRot", prop_class: "StructProperty", detail: "Rotator", sub_fields: &[] },
    GenParam { name: "bSimpleTeleport", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTTRAVELINTERNAL: &[GenParam] = &[
    GenParam { name: "URL", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "TravelType", prop_class: "ByteProperty", detail: "4:ETravelType", sub_fields: &[] },
    GenParam { name: "bSeamless", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "MapPackageGuid", prop_class: "StructProperty", detail: "Guid", sub_fields: S_P_PLAYERCONTROLLER_CLIENTTRAVELINTERNAL_MAPPACKAGEGUID },
];
const S_P_PLAYERCONTROLLER_CLIENTTRAVELINTERNAL_MAPPACKAGEGUID: &[GenSubField] = &[
    GenSubField { name: "A", prop_class: "IntProperty", detail: "-" },
    GenSubField { name: "B", prop_class: "IntProperty", detail: "-" },
    GenSubField { name: "C", prop_class: "IntProperty", detail: "-" },
    GenSubField { name: "D", prop_class: "IntProperty", detail: "-" },
];
const P_PLAYERCONTROLLER_CLIENTUNMUTEPLAYER: &[GenParam] = &[
    GenParam { name: "PlayerId", prop_class: "StructProperty", detail: "UniqueNetIdRepl", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTUPDATELEVELSTREAMINGSTATUS: &[GenParam] = &[
    GenParam { name: "PackageName", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bNewShouldBeLoaded", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bNewShouldBeVisible", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bNewShouldBlockOnLoad", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "LODIndex", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_CLIENTWASKICKED: &[GenParam] = &[
    GenParam { name: "KickReason", prop_class: "TextProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_COPYSTRINGTOCLIPBOARD: &[GenParam] = &[
    GenParam { name: "S", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_NETSPAWNACTORATLOCATION: &[GenParam] = &[
    GenParam { name: "anActorClass", prop_class: "ClassProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "AtLocation", prop_class: "StructProperty", detail: "Vector_NetQuantize", sub_fields: &[] },
    GenParam { name: "AtRotation", prop_class: "StructProperty", detail: "Rotator_NetQuantize", sub_fields: &[] },
    GenParam { name: "attachToComponent", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "dataIndex", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "attachSocketName", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_SERVERACKNOWLEDGEPOSSESSION: &[GenParam] = &[
    GenParam { name: "P", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_SERVERCAMERA: &[GenParam] = &[
    GenParam { name: "NewMode", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_SERVERCHANGENAME: &[GenParam] = &[
    GenParam { name: "S", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_SERVERCHECKCLIENTPOSSESSION: &[GenParam] = &[
    GenParam { name: "WorldPackageName", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_SERVERMUTEPLAYER: &[GenParam] = &[
    GenParam { name: "PlayerId", prop_class: "StructProperty", detail: "UniqueNetIdRepl", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_SERVERNOTIFYLOADEDWORLD: &[GenParam] = &[
    GenParam { name: "WorldPackageName", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_SERVERPROCESSNETEXECCOMMAND: &[GenParam] = &[
    GenParam { name: "forActor", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "CommandName", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ExecParams", prop_class: "StructProperty", detail: "ExecParams", sub_fields: S_P_PLAYERCONTROLLER_SERVERPROCESSNETEXECCOMMAND_EXECPARAMS },
];
const S_P_PLAYERCONTROLLER_SERVERPROCESSNETEXECCOMMAND_EXECPARAMS: &[GenSubField] = &[
    GenSubField { name: "IntParam1", prop_class: "IntProperty", detail: "-" },
    GenSubField { name: "IntParam2", prop_class: "IntProperty", detail: "-" },
    GenSubField { name: "IntParam3", prop_class: "IntProperty", detail: "-" },
    GenSubField { name: "FloatParam1", prop_class: "FloatProperty", detail: "-" },
    GenSubField { name: "FloatParam2", prop_class: "FloatProperty", detail: "-" },
    GenSubField { name: "FloatParam3", prop_class: "FloatProperty", detail: "-" },
    GenSubField { name: "ObjParam1", prop_class: "ObjectProperty", detail: "-" },
    GenSubField { name: "ObjParam2", prop_class: "ObjectProperty", detail: "-" },
    GenSubField { name: "ObjParam3", prop_class: "ObjectProperty", detail: "-" },
    GenSubField { name: "StringParam1", prop_class: "StrProperty", detail: "-" },
];
const P_PLAYERCONTROLLER_SERVERPROCESSNETEXECCOMMANDUNRELIABLE: &[GenParam] = &[
    GenParam { name: "forActor", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "CommandName", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ExecParams", prop_class: "StructProperty", detail: "BPNetExecParams", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_SERVERRECEIVEDPLAYERCONTROLLERACK: &[GenParam] = &[
    GenParam { name: "NewLoc", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_SERVERSETSPECTATORLOCATION: &[GenParam] = &[
    GenParam { name: "NewLoc", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_SERVERUNMUTEPLAYER: &[GenParam] = &[
    GenParam { name: "PlayerId", prop_class: "StructProperty", detail: "UniqueNetIdRepl", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_SERVERUPDATECAMERA: &[GenParam] = &[
    GenParam { name: "CamLoc", prop_class: "StructProperty", detail: "Vector_NetQuantize", sub_fields: &[] },
    GenParam { name: "CamPitchAndYaw", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_SERVERUPDATELEVELVISIBILITY: &[GenParam] = &[
    GenParam { name: "PackageName", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bIsVisible", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_SERVERVERIFYVIEWTARGET: &[GenParam] = &[
    GenParam { name: "Msg", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERCONTROLLER_SERVERVIEWSELF: &[GenParam] = &[
    GenParam { name: "TransitionParams", prop_class: "StructProperty", detail: "ViewTargetTransitionParams", sub_fields: &[] },
];
const RPCS_PLAYERCONTROLLER: &[GenRpc] = &[
    GenRpc { field_net_index: 33, name: "ClientAddTextureStreamingLoc", flags: 0x01820cc1, params: P_PLAYERCONTROLLER_CLIENTADDTEXTURESTREAMINGLOC },
    GenRpc { field_net_index: 34, name: "ClientCancelPendingMapChange", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 35, name: "ClientCapBandwidth", flags: 0x01020cc0, params: P_PLAYERCONTROLLER_CLIENTCAPBANDWIDTH },
    GenRpc { field_net_index: 36, name: "ClientClearCameraLensEffects", flags: 0x05020cc0, params: &[] },
    GenRpc { field_net_index: 37, name: "ClientCommitMapChange", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 38, name: "ClientEnableNetworkVoice", flags: 0x01020cc0, params: P_PLAYERCONTROLLER_CLIENTENABLENETWORKVOICE },
    GenRpc { field_net_index: 39, name: "ClientFlushLevelStreaming", flags: 0x01020cc1, params: &[] },
    GenRpc { field_net_index: 40, name: "ClientForceGarbageCollection", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 41, name: "ClientGameEnded", flags: 0x01020cc0, params: P_PLAYERCONTROLLER_CLIENTGAMEENDED },
    GenRpc { field_net_index: 42, name: "ClientGotoState", flags: 0x01020cc0, params: P_PLAYERCONTROLLER_CLIENTGOTOSTATE },
    GenRpc { field_net_index: 43, name: "ClientIgnoreLookInput", flags: 0x01020cc0, params: P_PLAYERCONTROLLER_CLIENTIGNORELOOKINPUT },
    GenRpc { field_net_index: 44, name: "ClientIgnoreMoveInput", flags: 0x01020cc0, params: P_PLAYERCONTROLLER_CLIENTIGNOREMOVEINPUT },
    GenRpc { field_net_index: 45, name: "ClientMessage", flags: 0x01020cc0, params: P_PLAYERCONTROLLER_CLIENTMESSAGE },
    GenRpc { field_net_index: 46, name: "ClientMutePlayer", flags: 0x01020cc0, params: P_PLAYERCONTROLLER_CLIENTMUTEPLAYER },
    GenRpc { field_net_index: 47, name: "ClientNetGUIDActorDeletion", flags: 0x01820cc0, params: P_PLAYERCONTROLLER_CLIENTNETGUIDACTORDELETION },
    GenRpc { field_net_index: 48, name: "ClientNotifyReconnected", flags: 0x01020cc0, params: P_PLAYERCONTROLLER_CLIENTNOTIFYRECONNECTED },
    GenRpc { field_net_index: 49, name: "ClientNotifyRespawned", flags: 0x01020cc0, params: P_PLAYERCONTROLLER_CLIENTNOTIFYRESPAWNED },
    GenRpc { field_net_index: 50, name: "ClientPlayCameraAnim", flags: 0x05820c40, params: P_PLAYERCONTROLLER_CLIENTPLAYCAMERAANIM },
    GenRpc { field_net_index: 51, name: "ClientPlayCameraShake", flags: 0x05820c40, params: P_PLAYERCONTROLLER_CLIENTPLAYCAMERASHAKE },
    GenRpc { field_net_index: 52, name: "ClientPlayForceFeedback", flags: 0x05020c40, params: P_PLAYERCONTROLLER_CLIENTPLAYFORCEFEEDBACK },
    GenRpc { field_net_index: 53, name: "ClientPlaySound", flags: 0x01020c40, params: P_PLAYERCONTROLLER_CLIENTPLAYSOUND },
    GenRpc { field_net_index: 54, name: "ClientPlaySoundAtLocation", flags: 0x01820c40, params: P_PLAYERCONTROLLER_CLIENTPLAYSOUNDATLOCATION },
    GenRpc { field_net_index: 55, name: "ClientPrepareMapChange", flags: 0x01020cc0, params: P_PLAYERCONTROLLER_CLIENTPREPAREMAPCHANGE },
    GenRpc { field_net_index: 56, name: "ClientPrestreamTextures", flags: 0x01020cc0, params: P_PLAYERCONTROLLER_CLIENTPRESTREAMTEXTURES },
    GenRpc { field_net_index: 57, name: "ClientProcessNetExecCommand", flags: 0x01020cc0, params: P_PLAYERCONTROLLER_CLIENTPROCESSNETEXECCOMMAND },
    GenRpc { field_net_index: 58, name: "ClientProcessNetExecCommandBP", flags: 0x01020cc0, params: P_PLAYERCONTROLLER_CLIENTPROCESSNETEXECCOMMANDBP },
    GenRpc { field_net_index: 59, name: "ClientProcessNetExecCommandUnreliable", flags: 0x01020c40, params: P_PLAYERCONTROLLER_CLIENTPROCESSNETEXECCOMMANDUNRELIABLE },
    GenRpc { field_net_index: 60, name: "ClientProcessNetExecCommandUnreliableBP", flags: 0x01020c40, params: P_PLAYERCONTROLLER_CLIENTPROCESSNETEXECCOMMANDUNRELIABLEBP },
    GenRpc { field_net_index: 61, name: "ClientProcessSimpleNetExecCommandBP", flags: 0x01020cc0, params: P_PLAYERCONTROLLER_CLIENTPROCESSSIMPLENETEXECCOMMANDBP },
    GenRpc { field_net_index: 62, name: "ClientProcessSimpleNetExecCommandUnreliableBP", flags: 0x01020c40, params: P_PLAYERCONTROLLER_CLIENTPROCESSSIMPLENETEXECCOMMANDUNRELIABLEBP },
    GenRpc { field_net_index: 63, name: "ClientReceiveLocalizedMessage", flags: 0x01020cc0, params: P_PLAYERCONTROLLER_CLIENTRECEIVELOCALIZEDMESSAGE },
    GenRpc { field_net_index: 64, name: "ClientRepObjRef", flags: 0x01020cc0, params: P_PLAYERCONTROLLER_CLIENTREPOBJREF },
    GenRpc { field_net_index: 65, name: "ClientReset", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 66, name: "ClientRestart", flags: 0x01020cc0, params: P_PLAYERCONTROLLER_CLIENTRESTART },
    GenRpc { field_net_index: 67, name: "ClientRetryClientRestart", flags: 0x01020cc0, params: P_PLAYERCONTROLLER_CLIENTRETRYCLIENTRESTART },
    GenRpc { field_net_index: 68, name: "ClientReturnToMainMenu", flags: 0x01020cc0, params: P_PLAYERCONTROLLER_CLIENTRETURNTOMAINMENU },
    GenRpc { field_net_index: 69, name: "ClientSetBlockOnAsyncLoading", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 70, name: "ClientSetCameraFade", flags: 0x01820cc0, params: P_PLAYERCONTROLLER_CLIENTSETCAMERAFADE },
    GenRpc { field_net_index: 71, name: "ClientSetCameraMode", flags: 0x01020cc0, params: P_PLAYERCONTROLLER_CLIENTSETCAMERAMODE },
    GenRpc { field_net_index: 72, name: "ClientSetCinematicMode", flags: 0x01020cc0, params: P_PLAYERCONTROLLER_CLIENTSETCINEMATICMODE },
    GenRpc { field_net_index: 73, name: "ClientSetForceMipLevelsToBeResident", flags: 0x01020cc0, params: P_PLAYERCONTROLLER_CLIENTSETFORCEMIPLEVELSTOBERESIDENT },
    GenRpc { field_net_index: 74, name: "ClientSetHUD", flags: 0x05020cc0, params: P_PLAYERCONTROLLER_CLIENTSETHUD },
    GenRpc { field_net_index: 75, name: "ClientSetViewTarget", flags: 0x01020cc0, params: P_PLAYERCONTROLLER_CLIENTSETVIEWTARGET },
    GenRpc { field_net_index: 76, name: "ClientSpawnCameraLensEffect", flags: 0x05020c40, params: P_PLAYERCONTROLLER_CLIENTSPAWNCAMERALENSEFFECT },
    GenRpc { field_net_index: 77, name: "ClientStopCameraAnim", flags: 0x01020cc0, params: P_PLAYERCONTROLLER_CLIENTSTOPCAMERAANIM },
    GenRpc { field_net_index: 78, name: "ClientStopCameraShake", flags: 0x05020c40, params: P_PLAYERCONTROLLER_CLIENTSTOPCAMERASHAKE },
    GenRpc { field_net_index: 79, name: "ClientStopForceFeedback", flags: 0x05020c40, params: P_PLAYERCONTROLLER_CLIENTSTOPFORCEFEEDBACK },
    GenRpc { field_net_index: 80, name: "ClientTeamMessage", flags: 0x01020cc0, params: P_PLAYERCONTROLLER_CLIENTTEAMMESSAGE },
    GenRpc { field_net_index: 81, name: "ClientTeleportSucceeded", flags: 0x01820cc0, params: P_PLAYERCONTROLLER_CLIENTTELEPORTSUCCEEDED },
    GenRpc { field_net_index: 82, name: "ClientTravelInternal", flags: 0x01820cc0, params: P_PLAYERCONTROLLER_CLIENTTRAVELINTERNAL },
    GenRpc { field_net_index: 83, name: "ClientUnmutePlayer", flags: 0x01020cc0, params: P_PLAYERCONTROLLER_CLIENTUNMUTEPLAYER },
    GenRpc { field_net_index: 84, name: "ClientUpdateLevelStreamingStatus", flags: 0x01020cc0, params: P_PLAYERCONTROLLER_CLIENTUPDATELEVELSTREAMINGSTATUS },
    GenRpc { field_net_index: 85, name: "ClientVoiceHandshakeComplete", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 86, name: "ClientWasKicked", flags: 0x01020cc0, params: P_PLAYERCONTROLLER_CLIENTWASKICKED },
    GenRpc { field_net_index: 87, name: "CopyStringToClipboard", flags: 0x01020cc0, params: P_PLAYERCONTROLLER_COPYSTRINGTOCLIPBOARD },
    GenRpc { field_net_index: 88, name: "NetSpawnActorAtLocation", flags: 0x01020cc0, params: P_PLAYERCONTROLLER_NETSPAWNACTORATLOCATION },
    GenRpc { field_net_index: 89, name: "ServerAcknowledgePossession", flags: 0x80220cc0, params: P_PLAYERCONTROLLER_SERVERACKNOWLEDGEPOSSESSION },
    GenRpc { field_net_index: 90, name: "ServerCamera", flags: 0x80220cc0, params: P_PLAYERCONTROLLER_SERVERCAMERA },
    GenRpc { field_net_index: 91, name: "ServerChangeName", flags: 0x80220cc0, params: P_PLAYERCONTROLLER_SERVERCHANGENAME },
    GenRpc { field_net_index: 92, name: "ServerCheckClientPossession", flags: 0x80220c40, params: P_PLAYERCONTROLLER_SERVERCHECKCLIENTPOSSESSION },
    GenRpc { field_net_index: 93, name: "ServerMutePlayer", flags: 0x80220cc0, params: P_PLAYERCONTROLLER_SERVERMUTEPLAYER },
    GenRpc { field_net_index: 94, name: "ServerNotifyLoadedWorld", flags: 0x80220cc1, params: P_PLAYERCONTROLLER_SERVERNOTIFYLOADEDWORLD },
    GenRpc { field_net_index: 95, name: "ServerPause", flags: 0x80220cc0, params: &[] },
    GenRpc { field_net_index: 96, name: "ServerProcessNetExecCommand", flags: 0x00220cc0, params: P_PLAYERCONTROLLER_SERVERPROCESSNETEXECCOMMAND },
    GenRpc { field_net_index: 97, name: "ServerProcessNetExecCommandUnreliable", flags: 0x00220c40, params: P_PLAYERCONTROLLER_SERVERPROCESSNETEXECCOMMANDUNRELIABLE },
    GenRpc { field_net_index: 98, name: "ServerReceivedPlayerControllerAck", flags: 0x00220cc0, params: P_PLAYERCONTROLLER_SERVERRECEIVEDPLAYERCONTROLLERACK },
    GenRpc { field_net_index: 99, name: "ServerRestartPlayer", flags: 0x84220cc0, params: &[] },
    GenRpc { field_net_index: 100, name: "ServerSetSpectatorLocation", flags: 0x80a20c40, params: P_PLAYERCONTROLLER_SERVERSETSPECTATORLOCATION },
    GenRpc { field_net_index: 101, name: "ServerShortTimeout", flags: 0x80220cc0, params: &[] },
    GenRpc { field_net_index: 102, name: "ServerToggleAILogging", flags: 0x80220cc0, params: &[] },
    GenRpc { field_net_index: 103, name: "ServerUnmutePlayer", flags: 0x80220cc0, params: P_PLAYERCONTROLLER_SERVERUNMUTEPLAYER },
    GenRpc { field_net_index: 104, name: "ServerUpdateCamera", flags: 0x80220c40, params: P_PLAYERCONTROLLER_SERVERUPDATECAMERA },
    GenRpc { field_net_index: 105, name: "ServerUpdateLevelVisibility", flags: 0x80220cc1, params: P_PLAYERCONTROLLER_SERVERUPDATELEVELVISIBILITY },
    GenRpc { field_net_index: 106, name: "ServerVerifyViewTarget", flags: 0x80220cc0, params: P_PLAYERCONTROLLER_SERVERVERIFYVIEWTARGET },
    GenRpc { field_net_index: 107, name: "ServerViewNextPlayer", flags: 0x80220c40, params: &[] },
    GenRpc { field_net_index: 108, name: "ServerViewPrevPlayer", flags: 0x80220c40, params: &[] },
    GenRpc { field_net_index: 109, name: "ServerViewSelf", flags: 0x80220c40, params: P_PLAYERCONTROLLER_SERVERVIEWSELF },
];
const FIELDS_PLAYERCONTROLLER: &[GenField] = &[
    GenField { handle: 0, name: "TargetViewRotation", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const RPCS_ACTORCOMPONENT: &[GenRpc] = &[];
const FIELDS_ACTORCOMPONENT: &[GenField] = &[
    GenField { handle: 0, name: "bIsActive", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bReplicates", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const P_PRIMALINVENTORYCOMPONENT_CLIENTITEMMESSAGENOTIFICATION: &[GenParam] = &[
    GenParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
    GenParam { name: "ItemMessageType", prop_class: "ByteProperty", detail: "4:EPrimalItemMessage", sub_fields: &[] },
];
const P_PRIMALINVENTORYCOMPONENT_CLIENTUPDATEFREECRAFTINGMODE: &[GenParam] = &[
    GenParam { name: "bNewFreeCraftingModeValue", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALINVENTORYCOMPONENT_NETADDITEMTOSLOT: &[GenParam] = &[
    GenParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: S_P_PRIMALINVENTORYCOMPONENT_NETADDITEMTOSLOT_ITEMID },
    GenParam { name: "SlotIndex", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bForce", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const S_P_PRIMALINVENTORYCOMPONENT_NETADDITEMTOSLOT_ITEMID: &[GenSubField] = &[
    GenSubField { name: "ItemID1", prop_class: "UInt32Property", detail: "-" },
    GenSubField { name: "ItemID2", prop_class: "UInt32Property", detail: "-" },
];
const P_PRIMALINVENTORYCOMPONENT_SERVERADDITEMTOSLOT: &[GenParam] = &[
    GenParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: S_P_PRIMALINVENTORYCOMPONENT_SERVERADDITEMTOSLOT_ITEMID },
    GenParam { name: "SlotIndex", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const S_P_PRIMALINVENTORYCOMPONENT_SERVERADDITEMTOSLOT_ITEMID: &[GenSubField] = &[
    GenSubField { name: "ItemID1", prop_class: "UInt32Property", detail: "-" },
    GenSubField { name: "ItemID2", prop_class: "UInt32Property", detail: "-" },
];
const P_PRIMALINVENTORYCOMPONENT_SERVERFORCEMERGEITEMSTACK: &[GenParam] = &[
    GenParam { name: "Item1ID", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
    GenParam { name: "Item2ID", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
];
const P_PRIMALINVENTORYCOMPONENT_SERVERMAKERECIPEITEM: &[GenParam] = &[
    GenParam { name: "Container", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "NoteToConsume", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
    GenParam { name: "RecipeItemTemplate", prop_class: "ClassProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "CustomName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "CustomDescription", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "CustomColors", prop_class: "ArrayProperty", detail: "StructProperty(Color)", sub_fields: &[] },
    GenParam { name: "CustomRequirements", prop_class: "ArrayProperty", detail: "StructProperty(CraftingResourceRequirement)", sub_fields: &[] },
];
const P_PRIMALINVENTORYCOMPONENT_SERVERMERGEITEMSTACK: &[GenParam] = &[
    GenParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
];
const P_PRIMALINVENTORYCOMPONENT_SERVERREMOVEITEMFROMSLOT: &[GenParam] = &[
    GenParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: S_P_PRIMALINVENTORYCOMPONENT_SERVERREMOVEITEMFROMSLOT_ITEMID },
];
const S_P_PRIMALINVENTORYCOMPONENT_SERVERREMOVEITEMFROMSLOT_ITEMID: &[GenSubField] = &[
    GenSubField { name: "ItemID1", prop_class: "UInt32Property", detail: "-" },
    GenSubField { name: "ItemID2", prop_class: "UInt32Property", detail: "-" },
];
const P_PRIMALINVENTORYCOMPONENT_SERVERSPLITITEMSTACK: &[GenParam] = &[
    GenParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
    GenParam { name: "AmountToSplit", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALINVENTORYCOMPONENT_SETNEXTITEMCONSUMPTIONID: &[GenParam] = &[
    GenParam { name: "NextItemID", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
];
const P_PRIMALINVENTORYCOMPONENT_SETNEXTITEMSPOILINGID: &[GenParam] = &[
    GenParam { name: "NextItemID", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
];
const P_PRIMALINVENTORYCOMPONENT_UPDATETRIBEGROUPINVENTORYRANK: &[GenParam] = &[
    GenParam { name: "NewRank", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
];
const RPCS_PRIMALINVENTORYCOMPONENT: &[GenRpc] = &[
    GenRpc { field_net_index: 2, name: "ClientItemMessageNotification", flags: 0x01020cc0, params: P_PRIMALINVENTORYCOMPONENT_CLIENTITEMMESSAGENOTIFICATION },
    GenRpc { field_net_index: 3, name: "ClientOnArkTributeItemsAdded", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 4, name: "ClientUpdateFreeCraftingMode", flags: 0x01020cc0, params: P_PRIMALINVENTORYCOMPONENT_CLIENTUPDATEFREECRAFTINGMODE },
    GenRpc { field_net_index: 6, name: "NetAddItemToSlot", flags: 0x00024cc0, params: P_PRIMALINVENTORYCOMPONENT_NETADDITEMTOSLOT },
    GenRpc { field_net_index: 7, name: "ServerAddItemToSlot", flags: 0x00220cc0, params: P_PRIMALINVENTORYCOMPONENT_SERVERADDITEMTOSLOT },
    GenRpc { field_net_index: 8, name: "ServerForceMergeItemStack", flags: 0x00220cc0, params: P_PRIMALINVENTORYCOMPONENT_SERVERFORCEMERGEITEMSTACK },
    GenRpc { field_net_index: 9, name: "ServerMakeRecipeItem", flags: 0x00220cc0, params: P_PRIMALINVENTORYCOMPONENT_SERVERMAKERECIPEITEM },
    GenRpc { field_net_index: 10, name: "ServerMergeItemStack", flags: 0x00220cc0, params: P_PRIMALINVENTORYCOMPONENT_SERVERMERGEITEMSTACK },
    GenRpc { field_net_index: 11, name: "ServerRemoveItemFromSlot", flags: 0x00220cc0, params: P_PRIMALINVENTORYCOMPONENT_SERVERREMOVEITEMFROMSLOT },
    GenRpc { field_net_index: 12, name: "ServerSplitItemStack", flags: 0x00220cc0, params: P_PRIMALINVENTORYCOMPONENT_SERVERSPLITITEMSTACK },
    GenRpc { field_net_index: 13, name: "SetNextItemConsumptionID", flags: 0x01020cc0, params: P_PRIMALINVENTORYCOMPONENT_SETNEXTITEMCONSUMPTIONID },
    GenRpc { field_net_index: 14, name: "SetNextItemSpoilingID", flags: 0x01020cc0, params: P_PRIMALINVENTORYCOMPONENT_SETNEXTITEMSPOILINGID },
    GenRpc { field_net_index: 15, name: "UpdateTribeGroupInventoryRank", flags: 0x00024cc0, params: P_PRIMALINVENTORYCOMPONENT_UPDATETRIBEGROUPINVENTORYRANK },
];
const FIELDS_PRIMALINVENTORYCOMPONENT: &[GenField] = &[
    GenField { handle: 1, name: "bIsActive", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 2, name: "bReplicates", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 3, name: "MaxInventoryWeight", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
];
const RPCS_INFO: &[GenRpc] = &[];
const FIELDS_INFO: &[GenField] = &[];
const RPCS_PLAYERSTATE: &[GenRpc] = &[];
const FIELDS_PLAYERSTATE: &[GenField] = &[
    GenField { handle: 0, name: "bFromPreviousLevel", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bIsABot", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bIsInactive", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bIsSpectator", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bOnlySpectator", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "Ping", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "PlayerId", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "PlayerName", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "Score", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "StartTime", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "UniqueID", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const P_SHOOTERPLAYERSTATE_BROADCASTDEATH: &[GenParam] = &[
    GenParam { name: "KillerPlayerState", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "KillerDamageType", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "KilledPlayerState", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_CLIENTGETALIVEPLAYERCONNECTEDDATA: &[GenParam] = &[
    GenParam { name: "list", prop_class: "ArrayProperty", detail: "StructProperty(AlivePlayerDataInfo)", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_CLIENTGETALLPLAYERNAMESANDLOCATIONS: &[GenParam] = &[
    GenParam { name: "list", prop_class: "ArrayProperty", detail: "StructProperty(AliveNameAndLocation)", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_CLIENTGETPLAYERBANNEDDATA: &[GenParam] = &[
    GenParam { name: "list", prop_class: "ArrayProperty", detail: "StructProperty(AdminPlayerDataInfo)", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_CLIENTGETPLAYERCONNECTEDDATA: &[GenParam] = &[
    GenParam { name: "list", prop_class: "ArrayProperty", detail: "StructProperty(AdminPlayerDataInfo)", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_CLIENTGETPLAYERWHITELISTEDDATA: &[GenParam] = &[
    GenParam { name: "list", prop_class: "ArrayProperty", detail: "StructProperty(AdminPlayerDataInfo)", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_CLIENTGETSERVEROPTIONS: &[GenParam] = &[
    GenParam { name: "Info", prop_class: "StructProperty", detail: "ServerOptions", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_CLIENTRECEIVESPAWNPOINTS: &[GenParam] = &[
    GenParam { name: "SpawnPointsInfos", prop_class: "ArrayProperty", detail: "StructProperty(SpawnPointInfo)", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_CLIENTREFRESHDINOORDERGROUP: &[GenParam] = &[
    GenParam { name: "groupIndex", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "groupData", prop_class: "StructProperty", detail: "DinoOrderGroup", sub_fields: &[] },
    GenParam { name: "UseCurrentlySelectedGroup", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_NOTIFYPLAYERJOINED: &[GenParam] = &[
    GenParam { name: "ThePlayerName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_NOTIFYPLAYERJOINEDTRIBE: &[GenParam] = &[
    GenParam { name: "ThePlayerName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "TribeName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_NOTIFYPLAYERLEFT: &[GenParam] = &[
    GenParam { name: "ThePlayerName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_NOTIFYPLAYERLEFTTRIBE: &[GenParam] = &[
    GenParam { name: "ThePlayerName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "TribeName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_NOTIFYTRIBEMEMBERJOINED: &[GenParam] = &[
    GenParam { name: "ThePlayerName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_NOTIFYTRIBEMEMBERLEFT: &[GenParam] = &[
    GenParam { name: "ThePlayerName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_NOTIFYUNIQUEDINODOWNLOADALLOWED: &[GenParam] = &[
    GenParam { name: "TheDinoName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_NOTIFYUNIQUEDINODOWNLOADED: &[GenParam] = &[
    GenParam { name: "TheDinoName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_SENDTRIBEINVITEDATA: &[GenParam] = &[
    GenParam { name: "TribeInviteData", prop_class: "StructProperty", detail: "TribeData", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_SERVERACCEPTTRIBEWAR: &[GenParam] = &[
    GenParam { name: "EnemyTeamID", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_SERVERDECLARETRIBEWAR: &[GenParam] = &[
    GenParam { name: "EnemyTeamID", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "StartDayNum", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "EndDayNumber", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "WarStartTime", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "WarEndTime", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_SERVERDINOORDERGROUP_ADDORREMOVEDINOCHARACTER: &[GenParam] = &[
    GenParam { name: "groupIndex", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "DinoCharacter", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bAdd", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_SERVERDINOORDERGROUP_ADDORREMOVEDINOCLASS: &[GenParam] = &[
    GenParam { name: "groupIndex", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "DinoClass", prop_class: "ClassProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bAdd", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_SERVERDINOORDERGROUP_CLEAR: &[GenParam] = &[
    GenParam { name: "groupIndex", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bClearClasses", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bClearChars", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_SERVERDINOORDERGROUP_REMOVEENTRYBYINDEX: &[GenParam] = &[
    GenParam { name: "groupIndex", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bIsClass", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "entryIndex", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_SERVERREJECTTRIBEWAR: &[GenParam] = &[
    GenParam { name: "EnemyTeamID", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_SERVERREQUESTAPPLYENGRAMPOINTS: &[GenParam] = &[
    GenParam { name: "forItemEntry", prop_class: "ClassProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_SERVERREQUESTCREATENEWPLAYER: &[GenParam] = &[
    GenParam { name: "PlayerCharacterConfig", prop_class: "StructProperty", detail: "PrimalPlayerCharacterConfigStructReplicated", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_SERVERREQUESTCREATENEWTRIBE: &[GenParam] = &[
    GenParam { name: "TribeName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "TribeGovernment", prop_class: "StructProperty", detail: "TribeGovernment", sub_fields: S_P_SHOOTERPLAYERSTATE_SERVERREQUESTCREATENEWTRIBE_TRIBEGOVERNMENT },
];
const S_P_SHOOTERPLAYERSTATE_SERVERREQUESTCREATENEWTRIBE_TRIBEGOVERNMENT: &[GenSubField] = &[
    GenSubField { name: "TribeGovern_PINCode", prop_class: "IntProperty", detail: "-" },
    GenSubField { name: "TribeGovern_DinoOwnership", prop_class: "IntProperty", detail: "-" },
    GenSubField { name: "TribeGovern_StructureOwnership", prop_class: "IntProperty", detail: "-" },
    GenSubField { name: "TribeGovern_DinoTaming", prop_class: "IntProperty", detail: "-" },
    GenSubField { name: "TribeGovern_DinoUnclaimAdminOnly", prop_class: "IntProperty", detail: "-" },
];
const P_SHOOTERPLAYERSTATE_SERVERREQUESTDEMOTEPLAYERINMYTRIBE: &[GenParam] = &[
    GenParam { name: "PlayerIndexInTribe", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_SERVERREQUESTDINOORDERGROUPS: &[GenParam] = &[
    GenParam { name: "bSuppress", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_SERVERREQUESTLEAVEALLIANCE: &[GenParam] = &[
    GenParam { name: "AllianceID", prop_class: "UInt32Property", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_SERVERREQUESTLEAVETRIBE: &[GenParam] = &[
    GenParam { name: "inventoryComp", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "itemID", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: S_P_SHOOTERPLAYERSTATE_SERVERREQUESTLEAVETRIBE_ITEMID },
    GenParam { name: "requestedQuantity", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ToSlotIndex", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bEquipItem", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const S_P_SHOOTERPLAYERSTATE_SERVERREQUESTLEAVETRIBE_ITEMID: &[GenSubField] = &[
    GenSubField { name: "ItemID1", prop_class: "UInt32Property", detail: "-" },
    GenSubField { name: "ItemID2", prop_class: "UInt32Property", detail: "-" },
];
const P_SHOOTERPLAYERSTATE_SERVERREQUESTMYSPAWNPOINTS: &[GenParam] = &[
    GenParam { name: "IgnoreBedID", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "FilterClass", prop_class: "ClassProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_SERVERREQUESTPROMOTEALLIANCEMEMBER: &[GenParam] = &[
    GenParam { name: "AllianceID", prop_class: "UInt32Property", detail: "-", sub_fields: &[] },
    GenParam { name: "MemberID", prop_class: "UInt32Property", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_SERVERREQUESTPROMOTEPLAYERINMYTRIBE: &[GenParam] = &[
    GenParam { name: "PlayerIndexInTribe", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_SERVERREQUESTREMOVEALLIANCEMEMBER: &[GenParam] = &[
    GenParam { name: "AllianceID", prop_class: "UInt32Property", detail: "-", sub_fields: &[] },
    GenParam { name: "MemberID", prop_class: "UInt32Property", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_SERVERREQUESTREMOVEPLAYERINDEXFROMMYTRIBE: &[GenParam] = &[
    GenParam { name: "PlayerIndexInTribe", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_SERVERREQUESTRENAMETRIBE: &[GenParam] = &[
    GenParam { name: "ServerRequestRenameTribe", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_SERVERREQUESTSETTRIBEGOVERNMENT: &[GenParam] = &[
    GenParam { name: "TribeGovernment", prop_class: "StructProperty", detail: "TribeGovernment", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_SERVERREQUESTSETTRIBEMEMBERGROUPRANK: &[GenParam] = &[
    GenParam { name: "PlayerIndexInTribe", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "RankGroupIndex", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_SERVERREQUESTSPAWNPOINTSFORDOWNLOADEDCHARACTERS: &[GenParam] = &[
    GenParam { name: "PlayerDataID", prop_class: "UInt64Property", detail: "-", sub_fields: &[] },
    GenParam { name: "IgnoreBedID", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_SERVERREQUESTTRANSFEROWNERSHIPINMYTRIBE: &[GenParam] = &[
    GenParam { name: "PlayerIndexInTribe", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_SERVERSETDEFAULTITEMSLOTCLASS: &[GenParam] = &[
    GenParam { name: "slotNum", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ItemClass", prop_class: "ClassProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bIsEngram", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_SERVERSETDINOGROUPNAME: &[GenParam] = &[
    GenParam { name: "groupIndex", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "GroupName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_SERVERSETSELECTEDDINOORDERGROUP: &[GenParam] = &[
    GenParam { name: "newGroup", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_SERVERTRIBEREQUESTADDRANKGROUP: &[GenParam] = &[
    GenParam { name: "GroupName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_SERVERTRIBEREQUESTAPPLYRANKGROUPSETTINGS: &[GenParam] = &[
    GenParam { name: "RankGroupIndex", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "newGroupSettings", prop_class: "StructProperty", detail: "TribeRankGroup", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_SERVERTRIBEREQUESTNEWALLIANCE: &[GenParam] = &[
    GenParam { name: "AllianceName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERSTATE_SERVERTRIBEREQUESTREMOVERANKGROUP: &[GenParam] = &[
    GenParam { name: "RankGroupIndex", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const RPCS_SHOOTERPLAYERSTATE: &[GenRpc] = &[
    GenRpc { field_net_index: 40, name: "BroadcastDeath", flags: 0x00024cc0, params: P_SHOOTERPLAYERSTATE_BROADCASTDEATH },
    GenRpc { field_net_index: 41, name: "ClientGetAlivePlayerConnectedData", flags: 0x01020cc0, params: P_SHOOTERPLAYERSTATE_CLIENTGETALIVEPLAYERCONNECTEDDATA },
    GenRpc { field_net_index: 42, name: "ClientGetAllPlayerNamesAndLocations", flags: 0x01020cc0, params: P_SHOOTERPLAYERSTATE_CLIENTGETALLPLAYERNAMESANDLOCATIONS },
    GenRpc { field_net_index: 43, name: "ClientGetPlayerBannedData", flags: 0x01020cc0, params: P_SHOOTERPLAYERSTATE_CLIENTGETPLAYERBANNEDDATA },
    GenRpc { field_net_index: 44, name: "ClientGetPlayerConnectedData", flags: 0x01020cc0, params: P_SHOOTERPLAYERSTATE_CLIENTGETPLAYERCONNECTEDDATA },
    GenRpc { field_net_index: 45, name: "ClientGetPlayerWhiteListedData", flags: 0x01020cc0, params: P_SHOOTERPLAYERSTATE_CLIENTGETPLAYERWHITELISTEDDATA },
    GenRpc { field_net_index: 46, name: "ClientGetServerOptions", flags: 0x01020cc0, params: P_SHOOTERPLAYERSTATE_CLIENTGETSERVEROPTIONS },
    GenRpc { field_net_index: 47, name: "ClientNotifyLevelUpAvailable", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 48, name: "ClientReceiveSpawnPoints", flags: 0x01020cc0, params: P_SHOOTERPLAYERSTATE_CLIENTRECEIVESPAWNPOINTS },
    GenRpc { field_net_index: 49, name: "ClientRefreshDinoOrderGroup", flags: 0x01020cc0, params: P_SHOOTERPLAYERSTATE_CLIENTREFRESHDINOORDERGROUP },
    GenRpc { field_net_index: 59, name: "NotifyPlayerJoined", flags: 0x01020cc0, params: P_SHOOTERPLAYERSTATE_NOTIFYPLAYERJOINED },
    GenRpc { field_net_index: 60, name: "NotifyPlayerJoinedTribe", flags: 0x01020cc0, params: P_SHOOTERPLAYERSTATE_NOTIFYPLAYERJOINEDTRIBE },
    GenRpc { field_net_index: 61, name: "NotifyPlayerLeft", flags: 0x01020cc0, params: P_SHOOTERPLAYERSTATE_NOTIFYPLAYERLEFT },
    GenRpc { field_net_index: 62, name: "NotifyPlayerLeftTribe", flags: 0x01020cc0, params: P_SHOOTERPLAYERSTATE_NOTIFYPLAYERLEFTTRIBE },
    GenRpc { field_net_index: 63, name: "NotifyTribememberJoined", flags: 0x01020cc0, params: P_SHOOTERPLAYERSTATE_NOTIFYTRIBEMEMBERJOINED },
    GenRpc { field_net_index: 64, name: "NotifyTribememberLeft", flags: 0x01020cc0, params: P_SHOOTERPLAYERSTATE_NOTIFYTRIBEMEMBERLEFT },
    GenRpc { field_net_index: 65, name: "NotifyUniqueDinoDownloadAllowed", flags: 0x01020cc0, params: P_SHOOTERPLAYERSTATE_NOTIFYUNIQUEDINODOWNLOADALLOWED },
    GenRpc { field_net_index: 66, name: "NotifyUniqueDinoDownloaded", flags: 0x01020cc0, params: P_SHOOTERPLAYERSTATE_NOTIFYUNIQUEDINODOWNLOADED },
    GenRpc { field_net_index: 67, name: "SendTribeInviteData", flags: 0x01020cc0, params: P_SHOOTERPLAYERSTATE_SENDTRIBEINVITEDATA },
    GenRpc { field_net_index: 68, name: "ServerAcceptTribeWar", flags: 0x00220cc0, params: P_SHOOTERPLAYERSTATE_SERVERACCEPTTRIBEWAR },
    GenRpc { field_net_index: 69, name: "ServerDeclareTribeWar", flags: 0x00220cc0, params: P_SHOOTERPLAYERSTATE_SERVERDECLARETRIBEWAR },
    GenRpc { field_net_index: 70, name: "ServerDinoOrderGroup_AddOrRemoveDinoCharacter", flags: 0x00220cc0, params: P_SHOOTERPLAYERSTATE_SERVERDINOORDERGROUP_ADDORREMOVEDINOCHARACTER },
    GenRpc { field_net_index: 71, name: "ServerDinoOrderGroup_AddOrRemoveDinoClass", flags: 0x00220cc0, params: P_SHOOTERPLAYERSTATE_SERVERDINOORDERGROUP_ADDORREMOVEDINOCLASS },
    GenRpc { field_net_index: 72, name: "ServerDinoOrderGroup_Clear", flags: 0x00220cc0, params: P_SHOOTERPLAYERSTATE_SERVERDINOORDERGROUP_CLEAR },
    GenRpc { field_net_index: 73, name: "ServerDinoOrderGroup_RemoveEntryByIndex", flags: 0x00220cc0, params: P_SHOOTERPLAYERSTATE_SERVERDINOORDERGROUP_REMOVEENTRYBYINDEX },
    GenRpc { field_net_index: 74, name: "ServerGetAlivePlayerConnectedData", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 75, name: "ServerGetAllPlayerNamesAndLocations", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 76, name: "ServerGetPlayerBannedData", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 77, name: "ServerGetPlayerConnectedData", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 78, name: "ServerGetPlayerWhiteListedData", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 79, name: "ServerGetServerOptions", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 80, name: "ServerRejectTribeWar", flags: 0x00220cc0, params: P_SHOOTERPLAYERSTATE_SERVERREJECTTRIBEWAR },
    GenRpc { field_net_index: 81, name: "ServerRequestApplyEngramPoints", flags: 0x00220cc0, params: P_SHOOTERPLAYERSTATE_SERVERREQUESTAPPLYENGRAMPOINTS },
    GenRpc { field_net_index: 82, name: "ServerRequestCreateNewPlayer", flags: 0x00220cc0, params: P_SHOOTERPLAYERSTATE_SERVERREQUESTCREATENEWPLAYER },
    GenRpc { field_net_index: 83, name: "ServerRequestCreateNewTribe", flags: 0x00220cc0, params: P_SHOOTERPLAYERSTATE_SERVERREQUESTCREATENEWTRIBE },
    GenRpc { field_net_index: 84, name: "ServerRequestDemotePlayerInMyTribe", flags: 0x00220cc0, params: P_SHOOTERPLAYERSTATE_SERVERREQUESTDEMOTEPLAYERINMYTRIBE },
    GenRpc { field_net_index: 85, name: "ServerRequestDinoOrderGroups", flags: 0x00220cc0, params: P_SHOOTERPLAYERSTATE_SERVERREQUESTDINOORDERGROUPS },
    GenRpc { field_net_index: 86, name: "ServerRequestLeaveAlliance", flags: 0x00220cc0, params: P_SHOOTERPLAYERSTATE_SERVERREQUESTLEAVEALLIANCE },
    GenRpc { field_net_index: 87, name: "ServerRequestLeaveTribe", flags: 0x00220cc0, params: P_SHOOTERPLAYERSTATE_SERVERREQUESTLEAVETRIBE },
    GenRpc { field_net_index: 88, name: "ServerRequestMySpawnPoints", flags: 0x00220cc0, params: P_SHOOTERPLAYERSTATE_SERVERREQUESTMYSPAWNPOINTS },
    GenRpc { field_net_index: 89, name: "ServerRequestPromoteAllianceMember", flags: 0x00220cc0, params: P_SHOOTERPLAYERSTATE_SERVERREQUESTPROMOTEALLIANCEMEMBER },
    GenRpc { field_net_index: 90, name: "ServerRequestPromotePlayerInMyTribe", flags: 0x00220cc0, params: P_SHOOTERPLAYERSTATE_SERVERREQUESTPROMOTEPLAYERINMYTRIBE },
    GenRpc { field_net_index: 91, name: "ServerRequestRemoveAllianceMember", flags: 0x00220cc0, params: P_SHOOTERPLAYERSTATE_SERVERREQUESTREMOVEALLIANCEMEMBER },
    GenRpc { field_net_index: 92, name: "ServerRequestRemovePlayerIndexFromMyTribe", flags: 0x00220cc0, params: P_SHOOTERPLAYERSTATE_SERVERREQUESTREMOVEPLAYERINDEXFROMMYTRIBE },
    GenRpc { field_net_index: 93, name: "ServerRequestRenameTribe", flags: 0x00220cc0, params: P_SHOOTERPLAYERSTATE_SERVERREQUESTRENAMETRIBE },
    GenRpc { field_net_index: 94, name: "ServerRequestSetTribeGovernment", flags: 0x00220cc0, params: P_SHOOTERPLAYERSTATE_SERVERREQUESTSETTRIBEGOVERNMENT },
    GenRpc { field_net_index: 95, name: "ServerRequestSetTribeMemberGroupRank", flags: 0x00220cc0, params: P_SHOOTERPLAYERSTATE_SERVERREQUESTSETTRIBEMEMBERGROUPRANK },
    GenRpc { field_net_index: 96, name: "ServerRequestSpawnPointsForDownloadedCharacters", flags: 0x00220cc0, params: P_SHOOTERPLAYERSTATE_SERVERREQUESTSPAWNPOINTSFORDOWNLOADEDCHARACTERS },
    GenRpc { field_net_index: 97, name: "ServerRequestTransferOwnershipInMyTribe", flags: 0x00220cc0, params: P_SHOOTERPLAYERSTATE_SERVERREQUESTTRANSFEROWNERSHIPINMYTRIBE },
    GenRpc { field_net_index: 98, name: "ServerSetDefaultItemSlotClass", flags: 0x00220cc0, params: P_SHOOTERPLAYERSTATE_SERVERSETDEFAULTITEMSLOTCLASS },
    GenRpc { field_net_index: 99, name: "ServerSetDinoGroupName", flags: 0x00220cc0, params: P_SHOOTERPLAYERSTATE_SERVERSETDINOGROUPNAME },
    GenRpc { field_net_index: 100, name: "ServerSetSelectedDinoOrderGroup", flags: 0x00220cc0, params: P_SHOOTERPLAYERSTATE_SERVERSETSELECTEDDINOORDERGROUP },
    GenRpc { field_net_index: 101, name: "ServerTribeRequestAddRankGroup", flags: 0x00220cc0, params: P_SHOOTERPLAYERSTATE_SERVERTRIBEREQUESTADDRANKGROUP },
    GenRpc { field_net_index: 102, name: "ServerTribeRequestApplyRankGroupSettings", flags: 0x00220cc0, params: P_SHOOTERPLAYERSTATE_SERVERTRIBEREQUESTAPPLYRANKGROUPSETTINGS },
    GenRpc { field_net_index: 103, name: "ServerTribeRequestNewAlliance", flags: 0x00220cc0, params: P_SHOOTERPLAYERSTATE_SERVERTRIBEREQUESTNEWALLIANCE },
    GenRpc { field_net_index: 104, name: "ServerTribeRequestRemoveRankGroup", flags: 0x00220cc0, params: P_SHOOTERPLAYERSTATE_SERVERTRIBEREQUESTREMOVERANKGROUP },
];
const FIELDS_SHOOTERPLAYERSTATE: &[GenField] = &[
    GenField { handle: 1, name: "bHidden", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 2, name: "bTearOff", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 3, name: "bReplicateMovement", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 4, name: "RemoteRole", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x3 },
    GenField { handle: 5, name: "Owner", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 6, name: "ReplicatedMovement", prop_class: "StructProperty", detail: "RepMovement", array_index: 0, condition: 6, flags: 0x3 },
    GenField { handle: 7, name: "AttachmentReplication.AttachParent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 8, name: "AttachmentReplication.LocationOffset", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 9, name: "AttachmentReplication.RelativeScale3D", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 10, name: "AttachmentReplication.RotationOffset", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 11, name: "AttachmentReplication.AttachSocket", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 12, name: "AttachmentReplication.AttachComponent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 13, name: "Role", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 14, name: "bCanBeDamaged", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 15, name: "TargetingTeam", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 16, name: "Instigator", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 17, name: "Score", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 18, name: "Ping", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 3, flags: 0x3 },
    GenField { handle: 19, name: "PlayerName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 20, name: "PlayerId", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 21, name: "bIsSpectator", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 22, name: "bOnlySpectator", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 23, name: "bIsABot", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 24, name: "bIsInactive", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 25, name: "bFromPreviousLevel", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 26, name: "StartTime", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 27, name: "UniqueID", prop_class: "StructProperty", detail: "UniqueNetIdRepl", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 28, name: "MyPlayerDataStruct.PlayerDataID", prop_class: "UInt64Property", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 29, name: "MyPlayerDataStruct.UniqueID", prop_class: "StructProperty", detail: "UniqueNetIdRepl", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 30, name: "MyPlayerDataStruct.SavedNetworkAddress", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 31, name: "MyPlayerDataStruct.PlayerName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 32, name: "MyPlayerDataStruct.LocalPlayerIndex", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 33, name: "MyPlayerDataStruct.bUseSpectator", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 34, name: "MyPlayerDataStruct.bFirstSpawned", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 35, name: "MyPlayerDataStruct.bIsFemale", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 36, name: "MyPlayerDataStruct.PlayerCharacterName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 37, name: "MyPlayerDataStruct.PlayerSpawnRegionIndex", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 38, name: "MyPlayerDataStruct.LastPinCodeUsed", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 39, name: "MyPlayerDataStruct.CharacterStatusComponent_ExtraCharacterLevel", prop_class: "UInt16Property", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 40, name: "MyPlayerDataStruct.CharacterStatusComponent_ExperiencePoints", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 41, name: "MyPlayerDataStruct.PlayerState_TotalEngramPoints", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 42, name: "MyPlayerDataStruct.PlayerState_PurchasedEngramPoints", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 43, name: "MyPlayerDataStruct.CharacterStatusComponent_HighestExtraCharacterLevel", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 44, name: "MyPlayerDataStruct.CharacterStatusComponent_LastRespecAtExtraCharacterLevel", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 45, name: "MyPlayerDataStruct.CharacterStatusComponent_LastRespecUtcTimeSeconds", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 46, name: "MyPlayerDataStruct", prop_class: "ArrayProperty", detail: "UInt32Property", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 47, name: "MyPlayerDataStruct", prop_class: "ArrayProperty", detail: "NameProperty", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 48, name: "MyPlayerDataStruct.NumPersonalDinos", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 49, name: "MyPlayerDataStruct.TribeId", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 50, name: "MyPlayerDataStruct", prop_class: "ArrayProperty", detail: "IntProperty", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 51, name: "MyPlayerDataStruct.NumOfDeaths", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 52, name: "MyPlayerDataStruct.SpawnDayNumber", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 53, name: "MyPlayerDataStruct.SpawnDayTime", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 54, name: "DefaultItemSlotClasses", prop_class: "ClassProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 55, name: "DefaultItemSlotClasses[1]", prop_class: "ClassProperty", detail: "-", array_index: 1, condition: 0, flags: 0x1 },
    GenField { handle: 56, name: "DefaultItemSlotClasses[2]", prop_class: "ClassProperty", detail: "-", array_index: 2, condition: 0, flags: 0x1 },
    GenField { handle: 57, name: "DefaultItemSlotClasses[3]", prop_class: "ClassProperty", detail: "-", array_index: 3, condition: 0, flags: 0x1 },
    GenField { handle: 58, name: "DefaultItemSlotClasses[4]", prop_class: "ClassProperty", detail: "-", array_index: 4, condition: 0, flags: 0x1 },
    GenField { handle: 59, name: "DefaultItemSlotClasses[5]", prop_class: "ClassProperty", detail: "-", array_index: 5, condition: 0, flags: 0x1 },
    GenField { handle: 60, name: "DefaultItemSlotClasses[6]", prop_class: "ClassProperty", detail: "-", array_index: 6, condition: 0, flags: 0x1 },
    GenField { handle: 61, name: "DefaultItemSlotClasses[7]", prop_class: "ClassProperty", detail: "-", array_index: 7, condition: 0, flags: 0x1 },
    GenField { handle: 62, name: "DefaultItemSlotClasses[8]", prop_class: "ClassProperty", detail: "-", array_index: 8, condition: 0, flags: 0x1 },
    GenField { handle: 63, name: "DefaultItemSlotClasses[9]", prop_class: "ClassProperty", detail: "-", array_index: 9, condition: 0, flags: 0x1 },
    GenField { handle: 64, name: "DefaultItemSlotEngrams", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 65, name: "DefaultItemSlotEngrams[1]", prop_class: "ByteProperty", detail: "-", array_index: 1, condition: 0, flags: 0x1 },
    GenField { handle: 66, name: "DefaultItemSlotEngrams[2]", prop_class: "ByteProperty", detail: "-", array_index: 2, condition: 0, flags: 0x1 },
    GenField { handle: 67, name: "DefaultItemSlotEngrams[3]", prop_class: "ByteProperty", detail: "-", array_index: 3, condition: 0, flags: 0x1 },
    GenField { handle: 68, name: "DefaultItemSlotEngrams[4]", prop_class: "ByteProperty", detail: "-", array_index: 4, condition: 0, flags: 0x1 },
    GenField { handle: 69, name: "DefaultItemSlotEngrams[5]", prop_class: "ByteProperty", detail: "-", array_index: 5, condition: 0, flags: 0x1 },
    GenField { handle: 70, name: "DefaultItemSlotEngrams[6]", prop_class: "ByteProperty", detail: "-", array_index: 6, condition: 0, flags: 0x1 },
    GenField { handle: 71, name: "DefaultItemSlotEngrams[7]", prop_class: "ByteProperty", detail: "-", array_index: 7, condition: 0, flags: 0x1 },
    GenField { handle: 72, name: "DefaultItemSlotEngrams[8]", prop_class: "ByteProperty", detail: "-", array_index: 8, condition: 0, flags: 0x1 },
    GenField { handle: 73, name: "DefaultItemSlotEngrams[9]", prop_class: "ByteProperty", detail: "-", array_index: 9, condition: 0, flags: 0x1 },
    GenField { handle: 74, name: "MyTribeData.TribeName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 75, name: "MyTribeData.LastNameChangeTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 76, name: "MyTribeData.OwnerPlayerDataID", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 77, name: "MyTribeData.TribeId", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 78, name: "MyTribeData", prop_class: "ArrayProperty", detail: "StrProperty", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 79, name: "MyTribeData", prop_class: "ArrayProperty", detail: "UInt32Property", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 80, name: "MyTribeData", prop_class: "ArrayProperty", detail: "ByteProperty", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 81, name: "MyTribeData", prop_class: "ArrayProperty", detail: "DoubleProperty", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 82, name: "MyTribeData", prop_class: "ArrayProperty", detail: "UInt32Property", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 83, name: "MyTribeData", prop_class: "ArrayProperty", detail: "StructProperty(TribeAlliance)", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 84, name: "MyTribeData.bSetGovernment", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 85, name: "MyTribeData.TribeGovern_PINCode", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 86, name: "MyTribeData.TribeGovern_DinoOwnership", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 87, name: "MyTribeData.TribeGovern_StructureOwnership", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 88, name: "MyTribeData.TribeGovern_DinoTaming", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 89, name: "MyTribeData.TribeGovern_DinoUnclaimAdminOnly", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 90, name: "MyTribeData", prop_class: "ArrayProperty", detail: "StructProperty(TribeWar)", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 91, name: "MyTribeData", prop_class: "ArrayProperty", detail: "StructProperty(TribeRankGroup)", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 92, name: "MyTribeData.NumTribeDinos", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 93, name: "MyTribeData.LastMergedTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 94, name: "TotalEngramPoints", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 95, name: "FreeEngramPoints", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 96, name: "EngramItemBlueprints", prop_class: "ArrayProperty", detail: "ClassProperty", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 97, name: "NextAllowedRespawnTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 98, name: "LastFlexPipeRefreshConnectionsNetworkTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 99, name: "NextAllowTurretCopySettingsTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
];
const P_SHOOTERPLAYERCONTROLLER_CHECKCHEATSPASSWORD: &[GenParam] = &[
    GenParam { name: "pass", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CHECKREQUESTSPECTATOR: &[GenParam] = &[
    GenParam { name: "InSpectatorPass", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENT_RECEIVEBUFFFROMDAYCYCLE: &[GenParam] = &[
    GenParam { name: "GiveBuffClass", prop_class: "ClassProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "FromDayCycle", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENT_RECEIVEPING: &[GenParam] = &[
    GenParam { name: "ReceivedPingData", prop_class: "StructProperty", detail: "ReplicatePingData", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENT_RECEIVEPINGRESPONSE: &[GenParam] = &[
    GenParam { name: "ResponseData", prop_class: "StructProperty", detail: "ReplicatePingData", sub_fields: &[] },
    GenParam { name: "RespondingPlayer", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTADDACTORITEM: &[GenParam] = &[
    GenParam { name: "forInventory", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ItemInfo", prop_class: "StructProperty", detail: "ItemNetInfo", sub_fields: &[] },
    GenParam { name: "bEquipItem", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ShowHUDNotification", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTADDACTORITEMTOFOLDER: &[GenParam] = &[
    GenParam { name: "forInventory", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ItemInfo", prop_class: "StructProperty", detail: "ItemNetInfo", sub_fields: &[] },
    GenParam { name: "bEquipItem", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ShowHUDNotification", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ToFolder", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTADDFLOATINGDAMAGETEXT: &[GenParam] = &[
    GenParam { name: "AtLocation", prop_class: "StructProperty", detail: "Vector_NetQuantize", sub_fields: &[] },
    GenParam { name: "DamageAmount", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "FromTeamID", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTADDFLOATINGTEXT: &[GenParam] = &[
    GenParam { name: "AtLocation", prop_class: "StructProperty", detail: "Vector_NetQuantize", sub_fields: &[] },
    GenParam { name: "FloatingTextString", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "FloatingTextColor", prop_class: "StructProperty", detail: "Color", sub_fields: &[] },
    GenParam { name: "ScaleX", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ScaleY", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "TextLifeSpan", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "TextVelocity", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "MinScale", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "FadeInTime", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "FadeOutTime", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTADDFOLDERTOINVENTORYCOMPONENT: &[GenParam] = &[
    GenParam { name: "forInventory", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "NewCustomFolderName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "InventoryCompType", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTADDITEMTOARK: &[GenParam] = &[
    GenParam { name: "forInventory", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ItemInfo", prop_class: "StructProperty", detail: "ItemNetInfo", sub_fields: &[] },
    GenParam { name: "bFromLoad", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTCHATMESSAGE: &[GenParam] = &[
    GenParam { name: "Chat", prop_class: "StructProperty", detail: "ChatMessage", sub_fields: S_P_SHOOTERPLAYERCONTROLLER_CLIENTCHATMESSAGE_CHAT },
];
const S_P_SHOOTERPLAYERCONTROLLER_CLIENTCHATMESSAGE_CHAT: &[GenSubField] = &[
    GenSubField { name: "SenderName", prop_class: "StrProperty", detail: "-" },
    GenSubField { name: "SenderSteamName", prop_class: "StrProperty", detail: "-" },
    GenSubField { name: "SenderTribeName", prop_class: "StrProperty", detail: "-" },
    GenSubField { name: "SenderId", prop_class: "UInt32Property", detail: "-" },
    GenSubField { name: "Message", prop_class: "StrProperty", detail: "-" },
    GenSubField { name: "Receiver", prop_class: "StrProperty", detail: "-" },
    GenSubField { name: "SenderTeamIndex", prop_class: "IntProperty", detail: "-" },
    GenSubField { name: "ReceivedTime", prop_class: "DoubleProperty", detail: "-" },
    GenSubField { name: "SendMode", prop_class: "ByteProperty", detail: "6:EChatSendMode" },
    GenSubField { name: "RadioFrequency", prop_class: "UInt32Property", detail: "-" },
    GenSubField { name: "ChatType", prop_class: "ByteProperty", detail: "7:EChatType" },
    GenSubField { name: "SenderIcon", prop_class: "ObjectProperty", detail: "-" },
    GenSubField { name: "UserId", prop_class: "StrProperty", detail: "-" },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTCOLLECTEDACHIEVEMENTITEM: &[GenParam] = &[
    GenParam { name: "ItemClass", prop_class: "ClassProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTDATASETRPC: &[GenParam] = &[
    GenParam { name: "dataSets", prop_class: "ArrayProperty", detail: "StructProperty(DataSet)", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTDISPLAYNOTIFICATIONDIALOG: &[GenParam] = &[
    GenParam { name: "Message", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Title", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bIsError", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "OnOkGoToMainMenu", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bAutoClose", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bCanBeTop", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bHideXBoxFooter", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTDOMULTIUSE: &[GenParam] = &[
    GenParam { name: "ForObject", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "UseIndex", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTDOWNLOADDINOREQUESTFINISHED: &[GenParam] = &[
    GenParam { name: "Success", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTDOWNLOADPLAYERCHARACTERREQUESTFINISHED: &[GenParam] = &[
    GenParam { name: "Success", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTDRAWBRUSHCOMPONENTINGAME: &[GenParam] = &[
    GenParam { name: "BrushComponent", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Duration", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bDrawSolidBox", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTDRAWUNDERMESHSPHERE: &[GenParam] = &[
    GenParam { name: "Radius", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTFINISHEDLOADARKITEMS: &[GenParam] = &[
    GenParam { name: "forInventory", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTFINISHEDRECEIVINGACTORITEMS: &[GenParam] = &[
    GenParam { name: "forInventory", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bEquippedItems", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTGETMESSAGEOFTHEDAY: &[GenParam] = &[
    GenParam { name: "Message", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTHUDNOTIFICATIONTYPEPARAMS: &[GenParam] = &[
    GenParam { name: "MessageType", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "MessageType1", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "MessageParam2", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ObjectParam1", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTINSERTACTORITEM: &[GenParam] = &[
    GenParam { name: "forInventory", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ItemInfo", prop_class: "StructProperty", detail: "ItemNetInfo", sub_fields: &[] },
    GenParam { name: "InsertAfterItemID", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTJOINVIVOXCHANNEL: &[GenParam] = &[
    GenParam { name: "ChannelName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "AtlasChannelTypeAsInt", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "AttenuationModelAsInt32", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "MaxDistance", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "MinDistance", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Rolloff", prop_class: "DoubleProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTLOADARKITEMS: &[GenParam] = &[
    GenParam { name: "forInventory", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "itemInfos", prop_class: "ArrayProperty", detail: "StructProperty(ItemNetInfo)", sub_fields: &[] },
    GenParam { name: "bClear", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bFinalBatch", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTLOGINTOVIVOX: &[GenParam] = &[
    GenParam { name: "VivoxUsername", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTNOTIFYDEFEATEDDINO: &[GenParam] = &[
    GenParam { name: "DinoClass", prop_class: "ClassProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTNOTIFYDINODEATH: &[GenParam] = &[
    GenParam { name: "DinoName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "AttackerName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bIsVehicle", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTNOTIFYDINOKILL: &[GenParam] = &[
    GenParam { name: "InstigatingPawn", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "VictimPawn", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTNOTIFYEDITTEXT: &[GenParam] = &[
    GenParam { name: "ForObjectClass", prop_class: "ClassProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ExtraID1", prop_class: "UInt32Property", detail: "-", sub_fields: &[] },
    GenParam { name: "ExtraID2", prop_class: "UInt32Property", detail: "-", sub_fields: &[] },
    GenParam { name: "ForObject", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTNOTIFYLEVELUP: &[GenParam] = &[
    GenParam { name: "forChar", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "NewLevel", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTNOTIFYMESSAGEOFTHEDAY: &[GenParam] = &[
    GenParam { name: "Message", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "timeToDisplay", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTNOTIFYPAINTFINISHED: &[GenParam] = &[
    GenParam { name: "bSuccess", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTNOTIFYPLAYERDEATH: &[GenParam] = &[
    GenParam { name: "InstigatingPawn", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTNOTIFYPLAYERDEATHREASON: &[GenParam] = &[
    GenParam { name: "ReasonString", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTNOTIFYPLAYERKILL: &[GenParam] = &[
    GenParam { name: "PlayerPawn", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "VictimPawn", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTNOTIFYREMOTEPLAYERDEATH: &[GenParam] = &[
    GenParam { name: "PlayerName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "AttackerName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTNOTIFYSUMMONEDDINO: &[GenParam] = &[
    GenParam { name: "DinoClass", prop_class: "ClassProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTNOTIFYTAMEDDINO: &[GenParam] = &[
    GenParam { name: "DinoClass", prop_class: "ClassProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTNOTIFYTRIBEXP: &[GenParam] = &[
    GenParam { name: "HowMuch", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTNOTIFYUNLOCKEDENGRAM: &[GenParam] = &[
    GenParam { name: "ItemClass", prop_class: "ClassProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bTekGram", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTNOTIFYUNLOCKHAIRSTYLEOREMOTE: &[GenParam] = &[
    GenParam { name: "HairstyleOrEmoteName", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTONADDEDITEMSTOALLCLUSTERSINVENTORY: &[GenParam] = &[
    GenParam { name: "Success", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "UserId", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "MasterIndexNum", prop_class: "ArrayProperty", detail: "IntProperty", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTONCURRENTCHARACTERANDITEMSUPLOADED: &[GenParam] = &[
    GenParam { name: "TransferringPlayerDataId", prop_class: "UInt64Property", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTONENDDOWNLOADTRANSFERREDPLAYERCHARACTER: &[GenParam] = &[
    GenParam { name: "Success", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "FailureResponseCode", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "FailureResponseMessage", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTPLAYERISVALIDTODOWNLOAD: &[GenParam] = &[
    GenParam { name: "bIsValid", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "PlayerData", prop_class: "StructProperty", detail: "ArkTributePlayerData", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTPLAYLOCALSOUND: &[GenParam] = &[
    GenParam { name: "aSound", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bAttach", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTPROCESSITEMNETEXECCOMMANDBP: &[GenParam] = &[
    GenParam { name: "forInventory", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ForItemID", prop_class: "UInt32Property", detail: "-", sub_fields: &[] },
    GenParam { name: "bIsEquippedItem", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "CommandName", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ExecParams", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTPROCESSITEMNETEXECCOMMANDUNRELIABLEBP: &[GenParam] = &[
    GenParam { name: "forInventory", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ForItemID", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
    GenParam { name: "bIsEquippedItem", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "CommandName", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ExecParams", prop_class: "StructProperty", detail: "BPNetExecParams", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTRECEIVEACTIVEMISSIONTAGS: &[GenParam] = &[
    GenParam { name: "MissionTags", prop_class: "ArrayProperty", detail: "NameProperty", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTRECEIVEDINOANCESTORS: &[GenParam] = &[
    GenParam { name: "ForDino", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "DinoAncestors", prop_class: "ArrayProperty", detail: "StructProperty(DinoAncestorsEntry)", sub_fields: &[] },
    GenParam { name: "DinoAncestorsMale", prop_class: "ArrayProperty", detail: "StructProperty(DinoAncestorsEntry)", sub_fields: &[] },
    GenParam { name: "RandomMutationsFemale", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "RandomMutationsMale", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTRECEIVEDINOCHARSTATS: &[GenParam] = &[
    GenParam { name: "theDinoChar", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "CurValues", prop_class: "ArrayProperty", detail: "FloatProperty", sub_fields: &[] },
    GenParam { name: "MaxValues", prop_class: "ArrayProperty", detail: "FloatProperty", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTRECEIVEMYTRIBEONLINELIST: &[GenParam] = &[
    GenParam { name: "OnlinePlayerIDs", prop_class: "ArrayProperty", detail: "UInt32Property", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTRECEIVEORIGINALHAIRCOLOR: &[GenParam] = &[
    GenParam { name: "HairColor", prop_class: "StructProperty", detail: "LinearColor", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTRECEIVESTRUCTURESPLACEDONFLOOR: &[GenParam] = &[
    GenParam { name: "Structures", prop_class: "ArrayProperty", detail: "StructProperty(StructuresOnFloor)", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTRECEIVETAMINGINFOLIST: &[GenParam] = &[
    GenParam { name: "InfoList", prop_class: "ArrayProperty", detail: "StructProperty(TamingDinoInfo)", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTRECEIVETRIBELOG: &[GenParam] = &[
    GenParam { name: "LogString", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTREFRESHSTEAMINVENTORYFINISHED: &[GenParam] = &[
    GenParam { name: "bSuccess", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTREMOVEACTORITEM: &[GenParam] = &[
    GenParam { name: "forInventory", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: S_P_SHOOTERPLAYERCONTROLLER_CLIENTREMOVEACTORITEM_ITEMID },
    GenParam { name: "showHUDMessage", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const S_P_SHOOTERPLAYERCONTROLLER_CLIENTREMOVEACTORITEM_ITEMID: &[GenSubField] = &[
    GenSubField { name: "ItemID1", prop_class: "UInt32Property", detail: "-" },
    GenSubField { name: "ItemID2", prop_class: "UInt32Property", detail: "-" },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTREMOVEITEMFROMARK: &[GenParam] = &[
    GenParam { name: "forInventory", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "RemovedItemID", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTREMOVEITEMFROMSTEAMINVENTORY: &[GenParam] = &[
    GenParam { name: "ItemSteamUserID", prop_class: "ArrayProperty", detail: "UInt64Property", sub_fields: &[] },
    GenParam { name: "Quantity", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTRUNLOCALCONSOLECOMMAND: &[GenParam] = &[
    GenParam { name: "Command", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bWriteToLog", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTSENDARKDATAPAYLOAD: &[GenParam] = &[
    GenParam { name: "ID", prop_class: "StructProperty", detail: "Guid", sub_fields: &[] },
    GenParam { name: "ArkDataType", prop_class: "ByteProperty", detail: "5:EPrimalARKTributeDataType", sub_fields: &[] },
    GenParam { name: "DataBytes", prop_class: "ArrayProperty", detail: "ByteProperty", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTSENDARKDATAPAYLOADBEGIN: &[GenParam] = &[
    GenParam { name: "ID", prop_class: "StructProperty", detail: "Guid", sub_fields: &[] },
    GenParam { name: "ArkDataType", prop_class: "ByteProperty", detail: "5:EPrimalARKTributeDataType", sub_fields: &[] },
    GenParam { name: "DataClass", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "TagName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Name", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "DataStats", prop_class: "ArrayProperty", detail: "StrProperty", sub_fields: &[] },
    GenParam { name: "ID1", prop_class: "UInt32Property", detail: "-", sub_fields: &[] },
    GenParam { name: "ID2", prop_class: "UInt32Property", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTSENDARKDATAPAYLOADEND: &[GenParam] = &[
    GenParam { name: "ID", prop_class: "StructProperty", detail: "Guid", sub_fields: &[] },
    GenParam { name: "ArkDataType", prop_class: "ByteProperty", detail: "5:EPrimalARKTributeDataType", sub_fields: &[] },
    GenParam { name: "PlayerDataID", prop_class: "UInt64Property", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTSENDFOLDERDATA: &[GenParam] = &[
    GenParam { name: "forInventory", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ServerCustomFolder", prop_class: "ArrayProperty", detail: "StructProperty(ServerCustomFolder)", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTSERVERCHATDIRECTMESSAGE: &[GenParam] = &[
    GenParam { name: "MessageText", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "MessageColor", prop_class: "StructProperty", detail: "LinearColor", sub_fields: &[] },
    GenParam { name: "bIsBold", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTSERVERCHATMESSAGE: &[GenParam] = &[
    GenParam { name: "MessageText", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "MessageColor", prop_class: "StructProperty", detail: "LinearColor", sub_fields: &[] },
    GenParam { name: "bIsBold", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTSERVERNOTIFICATION: &[GenParam] = &[
    GenParam { name: "MessageText", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "MessageColor", prop_class: "StructProperty", detail: "LinearColor", sub_fields: &[] },
    GenParam { name: "DisplayScale", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "DisplayTime", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "MessageIcon", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "SoundToPlay", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTSERVERNOTIFICATIONSINGLE: &[GenParam] = &[
    GenParam { name: "MessageText", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "MessageColor", prop_class: "StructProperty", detail: "LinearColor", sub_fields: &[] },
    GenParam { name: "DisplayScale", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "DisplayTime", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "MessageIcon", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "SoundToPlay", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "MessageTypeID", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTSERVERSOTFNOTIFICATION: &[GenParam] = &[
    GenParam { name: "NotificationType", prop_class: "ByteProperty", detail: "6:ESTOFNotificationType", sub_fields: &[] },
    GenParam { name: "MessageText", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "MessageColor", prop_class: "StructProperty", detail: "LinearColor", sub_fields: &[] },
    GenParam { name: "DisplayScale", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "DisplayTime", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "MessageIcon", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "SoundToPlay", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bLastPlayer", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "TribeName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "PlayerNames", prop_class: "ArrayProperty", detail: "StrProperty", sub_fields: &[] },
    GenParam { name: "DeathReason", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "DeadPlayersData", prop_class: "ArrayProperty", detail: "StructProperty(PrimalPlayerCharacterConfigStructReplicated)", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTSERVERSOTFNOTIFICATIONCUSTOM: &[GenParam] = &[
    GenParam { name: "MessageText", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "MessageColor", prop_class: "StructProperty", detail: "LinearColor", sub_fields: &[] },
    GenParam { name: "DisplayScale", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "DisplayTime", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "MessageIcon", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "SoundToPlay", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTSETARKTRIBUTELIMITS: &[GenParam] = &[
    GenParam { name: "LimitItems", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "LimitDinos", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "LimitCharacters", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "MaxItems", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "MaxDinos", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "MaxCharacters", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTSETCONTROLROTATION: &[GenParam] = &[
    GenParam { name: "NewRotation", prop_class: "StructProperty", detail: "Rotator", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTSETHUDANDINITUISCENES: &[GenParam] = &[
    GenParam { name: "NewHUDClass", prop_class: "ClassProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTSETPERSONALDINOTAMECOUNT: &[GenParam] = &[
    GenParam { name: "NewPersonalDinoTameCount", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTSETSPECTATORLOCATION: &[GenParam] = &[
    GenParam { name: "NewLocation", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTSHOWCHARACTERCREATIONUI: &[GenParam] = &[
    GenParam { name: "bShowDownloadCharacter", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTSHOWLEADERBOARD: &[GenParam] = &[
    GenParam { name: "LeaderboardType", prop_class: "ClassProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "MissionTag", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "LeaderboardRows", prop_class: "ArrayProperty", detail: "StructProperty(LeaderboardRow)", sub_fields: &[] },
    GenParam { name: "bPlayerHasValidLatestScore", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "LatestPlayerScore", prop_class: "StructProperty", detail: "LeaderboardRow", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTSHOWPAINTINGUI: &[GenParam] = &[
    GenParam { name: "ObjectToPaint", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTSHOWSPAWNUI: &[GenParam] = &[
    GenParam { name: "Delay", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTSHOWSPAWNUIFORTRANSFERRINGPLAYER: &[GenParam] = &[
    GenParam { name: "NewHUDClass", prop_class: "ClassProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "TransferingPlayerID", prop_class: "UInt64Property", detail: "-", sub_fields: &[] },
    GenParam { name: "bUseTimer", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTSTARTRECEIVINGACTORITEMS: &[GenParam] = &[
    GenParam { name: "forInventory", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bEquippedItems", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTSTARTSURFACECAMERAFORPASSENGER: &[GenParam] = &[
    GenParam { name: "Yaw", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Pitch", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Roll", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bInvertTurnInput", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTSTOPLOCALSOUND: &[GenParam] = &[
    GenParam { name: "aSound", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTSWAPACTORITEMS: &[GenParam] = &[
    GenParam { name: "forInventory", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ItemID1", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
    GenParam { name: "ItemID2", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTTELEPORTSPECTATOR: &[GenParam] = &[
    GenParam { name: "Location", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "PlayerId", prop_class: "UInt64Property", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTUNLOCKACHIEVEMENT: &[GenParam] = &[
    GenParam { name: "AchievementID", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTUNLOCKEXPLORERNOTE: &[GenParam] = &[
    GenParam { name: "ExplorerNoteIndex", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "forceShowExplorerNoteUI", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTUPDATEINVENTORYCRAFTQUEUE: &[GenParam] = &[
    GenParam { name: "forInventory", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "CraftQueueEntries", prop_class: "ArrayProperty", detail: "StructProperty(ItemCraftQueueEntry)", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTUPDATEITEMCUSTOMDATA: &[GenParam] = &[
    GenParam { name: "forInventory", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
    GenParam { name: "InData", prop_class: "StructProperty", detail: "CustomItemData", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTUPDATEITEMDURABILITY: &[GenParam] = &[
    GenParam { name: "forInventory", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
    GenParam { name: "ItemDurability", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTUPDATEITEMQUANTITY: &[GenParam] = &[
    GenParam { name: "forInventory", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: S_P_SHOOTERPLAYERCONTROLLER_CLIENTUPDATEITEMQUANTITY_ITEMID },
    GenParam { name: "ItemQuantity", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const S_P_SHOOTERPLAYERCONTROLLER_CLIENTUPDATEITEMQUANTITY_ITEMID: &[GenSubField] = &[
    GenSubField { name: "ItemID1", prop_class: "UInt32Property", detail: "-" },
    GenSubField { name: "ItemID2", prop_class: "UInt32Property", detail: "-" },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTUPDATEITEMWEAPONCLIPAMMO: &[GenParam] = &[
    GenParam { name: "forInventory", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
    GenParam { name: "ammo", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTUPLOADDINO: &[GenParam] = &[
    GenParam { name: "DownloadedDino", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTUPLOADEDCHARACTERSLOADED: &[GenParam] = &[
    GenParam { name: "Success", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "UploadedCharactersDataListings", prop_class: "ArrayProperty", detail: "StructProperty(ArkTributePlayerDataListing)", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTUPLOADEDDINOSLOADED: &[GenParam] = &[
    GenParam { name: "UploadedDinosDataListings", prop_class: "ArrayProperty", detail: "StructProperty(ARKTributeDinoListing)", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_CLIENTUSEDACTORITEM: &[GenParam] = &[
    GenParam { name: "forInventory", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_INITCHARACTERPAINTING: &[GenParam] = &[
    GenParam { name: "Char", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_NOTIFYTRIBEWARSTATUS: &[GenParam] = &[
    GenParam { name: "EnemyTribeString", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "StatusType", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_PLAYHITMARKERCHARACTER: &[GenParam] = &[
    GenParam { name: "bHitFriendlyTarget", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "HitMarkerSettings", prop_class: "StructProperty", detail: "HitMarkerSettings", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVER_PING: &[GenParam] = &[
    GenParam { name: "WithPingData", prop_class: "StructProperty", detail: "ReplicatePingData", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVER_RESPONDTOPING: &[GenParam] = &[
    GenParam { name: "RespondToPingData", prop_class: "StructProperty", detail: "ReplicatePingData", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERACTORCLOSEREMOTEINVENTORY: &[GenParam] = &[
    GenParam { name: "InventoryComp", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERACTORVIEWREMOTEINVENTORY: &[GenParam] = &[
    GenParam { name: "InventoryComp", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERADDACHIEVEMENTID: &[GenParam] = &[
    GenParam { name: "AchievementID", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bIsOnSpawn", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERADDITEMFROMARKINVENTORY: &[GenParam] = &[
    GenParam { name: "InventoryComp", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
    GenParam { name: "RequestedQuantity", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERADDITEMTOARKINVENTORY: &[GenParam] = &[
    GenParam { name: "InventoryComp", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
    GenParam { name: "RequestedQuantity", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERADDITEMTOCUSTOMFOLDER: &[GenParam] = &[
    GenParam { name: "forInventory", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "CFolderName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "InventoryCompType", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERALLOWPLAYERTOJOINNOCHECK: &[GenParam] = &[
    GenParam { name: "PlayerId", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERASYNCLOADARKINVENTORYITEMS: &[GenParam] = &[
    GenParam { name: "ArkInventoryItems", prop_class: "ArrayProperty", detail: "StructProperty(ItemNetInfo)", sub_fields: &[] },
    GenParam { name: "bFinalBatch", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERBANPLAYER: &[GenParam] = &[
    GenParam { name: "PlayerSteamName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "PlayerSteamID", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERCHARACTERUPLOADWITHITEMS_CHARATERPAYLOAD: &[GenParam] = &[
    GenParam { name: "PlayerDataID", prop_class: "UInt64Property", detail: "-", sub_fields: &[] },
    GenParam { name: "PlayerDataChunk", prop_class: "ArrayProperty", detail: "ByteProperty", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERCHARACTERUPLOADWITHITEMS_FINISHANDCREATECHARACTER: &[GenParam] = &[
    GenParam { name: "PlayerDataID", prop_class: "UInt64Property", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERCHARACTERUPLOADWITHITEMS_START: &[GenParam] = &[
    GenParam { name: "PlayerDataID", prop_class: "UInt64Property", detail: "-", sub_fields: &[] },
    GenParam { name: "PlayerData", prop_class: "StructProperty", detail: "ArkTributePlayerData", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERCHARACTERUPLOADWITHITEMS_UPLOADITEM: &[GenParam] = &[
    GenParam { name: "PlayerDataID", prop_class: "UInt64Property", detail: "-", sub_fields: &[] },
    GenParam { name: "InvItem", prop_class: "StructProperty", detail: "ItemNetInfo", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERCHECKISVALIDPLAYERTODOWNLOAD: &[GenParam] = &[
    GenParam { name: "PlayerData", prop_class: "StructProperty", detail: "ArkTributePlayerData", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERCRAFTITEM: &[GenParam] = &[
    GenParam { name: "InventoryComp", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: S_P_SHOOTERPLAYERCONTROLLER_SERVERCRAFTITEM_ITEMID },
];
const S_P_SHOOTERPLAYERCONTROLLER_SERVERCRAFTITEM_ITEMID: &[GenSubField] = &[
    GenSubField { name: "ItemID1", prop_class: "UInt32Property", detail: "-" },
    GenSubField { name: "ItemID2", prop_class: "UInt32Property", detail: "-" },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERCYCLESPECTATOR: &[GenParam] = &[
    GenParam { name: "bNext", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERDATASETRPC: &[GenParam] = &[
    GenParam { name: "dataSets", prop_class: "ArrayProperty", detail: "StructProperty(DataSet)", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERDELETECUSTOMFOLDER: &[GenParam] = &[
    GenParam { name: "forInventory", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "CFolderName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "InventoryCompType", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERDELETEITEMFROMCUSTOMFOLDER: &[GenParam] = &[
    GenParam { name: "forInventory", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "CFolderName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "InventoryCompType", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERDISALLOWPLAYERTOJOINNOCHECK: &[GenParam] = &[
    GenParam { name: "PlayerId", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERDOWNLOADTRANSFERREDPLAYER: &[GenParam] = &[
    GenParam { name: "SpawnPointID", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "spawnPointRegionIndex", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERDROPFROMREMOTEINVENTORY: &[GenParam] = &[
    GenParam { name: "InventoryComp", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVEREQUIPPAWNITEM: &[GenParam] = &[
    GenParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: S_P_SHOOTERPLAYERCONTROLLER_SERVEREQUIPPAWNITEM_ITEMID },
];
const S_P_SHOOTERPLAYERCONTROLLER_SERVEREQUIPPAWNITEM_ITEMID: &[GenSubField] = &[
    GenSubField { name: "ItemID1", prop_class: "UInt32Property", detail: "-" },
    GenSubField { name: "ItemID2", prop_class: "UInt32Property", detail: "-" },
];
const P_SHOOTERPLAYERCONTROLLER_SERVEREQUIPTOREMOTEINVENTORY: &[GenParam] = &[
    GenParam { name: "InventoryComp", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERGLOBALCOMMAND: &[GenParam] = &[
    GenParam { name: "Msg", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERGRINDITEMINREMOTEINVENTORY: &[GenParam] = &[
    GenParam { name: "InventoryComp", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
    GenParam { name: "grindStack", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERINVENTORYCLEARCRAFTQUEUE: &[GenParam] = &[
    GenParam { name: "InventoryComp", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERKICKPLAYER: &[GenParam] = &[
    GenParam { name: "PlayerSteamName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "PlayerSteamID", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERLOADARKINVENTORYITEMS: &[GenParam] = &[
    GenParam { name: "ArkInventoryItems", prop_class: "ArrayProperty", detail: "StructProperty(ItemNetInfo)", sub_fields: &[] },
    GenParam { name: "bFinalBatch", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERMULTIUSE: &[GenParam] = &[
    GenParam { name: "ForObject", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "UseIndex", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERNOTIFYEDITTEXT: &[GenParam] = &[
    GenParam { name: "TextToUse", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "checkedBox", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ForObjectClass", prop_class: "ClassProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ExtraID1", prop_class: "UInt32Property", detail: "-", sub_fields: &[] },
    GenParam { name: "ExtraID2", prop_class: "UInt32Property", detail: "-", sub_fields: &[] },
    GenParam { name: "ForObject", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERPAINT: &[GenParam] = &[
    GenParam { name: "Structure", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Paints", prop_class: "ArrayProperty", detail: "StructProperty(PaintItem)", sub_fields: &[] },
    GenParam { name: "bLastBatch", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bFromLoadFile", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERPERMAATTACHCONFIRMATIONRESULT: &[GenParam] = &[
    GenParam { name: "bAccept", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERPROCESSITEMNETEXECCOMMANDBP: &[GenParam] = &[
    GenParam { name: "forInventory", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ForItemID", prop_class: "UInt32Property", detail: "-", sub_fields: &[] },
    GenParam { name: "bIsEquippedItem", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "CommandName", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ExecParams", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERPROCESSITEMNETEXECCOMMANDUNRELIABLEBP: &[GenParam] = &[
    GenParam { name: "forInventory", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ForItemID", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
    GenParam { name: "bIsEquippedItem", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "CommandName", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ExecParams", prop_class: "StructProperty", detail: "BPNetExecParams", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERREADMESSAGEOFTHEDAY: &[GenParam] = &[
    GenParam { name: "forInventory", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bInventoryItems", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bIsFirstSpawn", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERRECIEVESPECTATORLOCATIONANDROTATION: &[GenParam] = &[
    GenParam { name: "spectatorLocation", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "spectatorRotation", prop_class: "StructProperty", detail: "Rotator", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERREMOVEPAWNITEM: &[GenParam] = &[
    GenParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
    GenParam { name: "bSecondryAction", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERREMOVESTEAMITEM: &[GenParam] = &[
    GenParam { name: "ItemdDefId", prop_class: "UInt32Property", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERREPAIRITEM: &[GenParam] = &[
    GenParam { name: "InventoryComp", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERREPEATMULTIUSE: &[GenParam] = &[
    GenParam { name: "ForObject", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "UseIndex", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTACTORITEMS: &[GenParam] = &[
    GenParam { name: "forInventory", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bInventoryItems", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bIsFirstSpawn", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTDINOANCESTORS: &[GenParam] = &[
    GenParam { name: "ForDino", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTDINOCHARSTATS: &[GenParam] = &[
    GenParam { name: "theDinoChar", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTDOWNLOADDINO: &[GenParam] = &[
    GenParam { name: "DownloadedDino", prop_class: "StructProperty", detail: "ARKTributeDino", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTDOWNLOADPLAYERCHARACTER: &[GenParam] = &[
    GenParam { name: "DownloadedCharacter", prop_class: "StructProperty", detail: "ArkTributePlayerData", sub_fields: &[] },
    GenParam { name: "SpawnPointID", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "spawnRegionIndex", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTDROPALLITEMS: &[GenParam] = &[
    GenParam { name: "CurrentCustomFolderFilter", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "CurrentNameFilter", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTFASTTRAVELTOPOINT: &[GenParam] = &[
    GenParam { name: "fromSpawnPointID", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "SpawnPointID", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTINVENTORYSWAPITEMS: &[GenParam] = &[
    GenParam { name: "InventoryComp", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ItemID1", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
    GenParam { name: "ItemID2", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTINVENTORYUSEITEM: &[GenParam] = &[
    GenParam { name: "InventoryComp", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: S_P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTINVENTORYUSEITEM_ITEMID },
];
const S_P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTINVENTORYUSEITEM_ITEMID: &[GenSubField] = &[
    GenSubField { name: "ItemID1", prop_class: "UInt32Property", detail: "-" },
    GenSubField { name: "ItemID2", prop_class: "UInt32Property", detail: "-" },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTINVENTORYUSEITEMWITHACTOR: &[GenParam] = &[
    GenParam { name: "anActor", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "InventoryComp", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ItemID1", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
    GenParam { name: "AdditionalData", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTINVENTORYUSEITEMWITHITEM: &[GenParam] = &[
    GenParam { name: "InventoryComp", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ItemID1", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
    GenParam { name: "ItemID2", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
    GenParam { name: "AdditionalData", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTINVENTORYUSEITEMWITHTRANSFORM: &[GenParam] = &[
    GenParam { name: "InventoryComp", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
    GenParam { name: "SpawnTransform", prop_class: "StructProperty", detail: "Transform", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTLEVELUP: &[GenParam] = &[
    GenParam { name: "forStatusComp", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ValueType", prop_class: "ByteProperty", detail: "14:EPrimalCharacterStatusValue", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTPLACESTRUCTURE: &[GenParam] = &[
    GenParam { name: "StructureIndex", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "BuildLocation", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "BuildRotation", prop_class: "StructProperty", detail: "Rotator", sub_fields: &[] },
    GenParam { name: "PlayerViewRotation", prop_class: "StructProperty", detail: "Rotator", sub_fields: &[] },
    GenParam { name: "AttachToPawn", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "DinoCharacter", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ParentStructure", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "BoneName", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "PlaceUsingItemID", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: S_P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTPLACESTRUCTURE_PLACEUSINGITEMID },
    GenParam { name: "bSnapped", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bIsCheat", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bIsFlipped", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "SnapPointCycle", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const S_P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTPLACESTRUCTURE_PLACEUSINGITEMID: &[GenSubField] = &[
    GenSubField { name: "ItemID1", prop_class: "UInt32Property", detail: "-" },
    GenSubField { name: "ItemID2", prop_class: "UInt32Property", detail: "-" },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTREMOTEDROPALLITEMS: &[GenParam] = &[
    GenParam { name: "InventoryComp", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "CurrentCustomFolderFilter", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "CurrentNameFilter", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTREMOVEDINOFROMTAMINGLISTBYID: &[GenParam] = &[
    GenParam { name: "InID1", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "InID2", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTREMOVEITEMSKIN: &[GenParam] = &[
    GenParam { name: "InventoryComp", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTREMOVEITEMSKINONLY: &[GenParam] = &[
    GenParam { name: "InventoryComp", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTREMOVEWEAPONACCESSORYONLY: &[GenParam] = &[
    GenParam { name: "InventoryComp", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTREMOVEWEAPONCLIPAMMO: &[GenParam] = &[
    GenParam { name: "InventoryComp", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTRESPAWNATPOINT: &[GenParam] = &[
    GenParam { name: "SpawnPointID", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "spawnRegionIndex", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTSETPIN: &[GenParam] = &[
    GenParam { name: "forTarget", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "PinValue", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bIsSetting", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "TheCustomIndex", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTSHOWLEADERBOARDS: &[GenParam] = &[
    GenParam { name: "LeaderboardType", prop_class: "ClassProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "MissionTag", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTSTRUCTURESPLACEDONFLOOR: &[GenParam] = &[
    GenParam { name: "OnStructures", prop_class: "ArrayProperty", detail: "ObjectProperty", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERSELECTEDCUSTOMITEMACTION: &[GenParam] = &[
    GenParam { name: "InventoryComp", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
    GenParam { name: "SelectedOption", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERSENDARKDATAPAYLOAD: &[GenParam] = &[
    GenParam { name: "ID", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ArkDataType", prop_class: "ByteProperty", detail: "5:EPrimalARKTributeDataType", sub_fields: &[] },
    GenParam { name: "DataBytes", prop_class: "ArrayProperty", detail: "ByteProperty", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERSENDARKDATAPAYLOADBEGIN: &[GenParam] = &[
    GenParam { name: "ID", prop_class: "StructProperty", detail: "Guid", sub_fields: &[] },
    GenParam { name: "ArkDataType", prop_class: "ByteProperty", detail: "5:EPrimalARKTributeDataType", sub_fields: &[] },
    GenParam { name: "DataClass", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "TagName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Name", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "DataStats", prop_class: "ArrayProperty", detail: "StrProperty", sub_fields: &[] },
    GenParam { name: "ID1", prop_class: "UInt32Property", detail: "-", sub_fields: &[] },
    GenParam { name: "ID2", prop_class: "UInt32Property", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERSENDARKDATAPAYLOADEND: &[GenParam] = &[
    GenParam { name: "ID", prop_class: "StructProperty", detail: "Guid", sub_fields: &[] },
    GenParam { name: "ArkDataType", prop_class: "ByteProperty", detail: "5:EPrimalARKTributeDataType", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERSENDCHATMESSAGE: &[GenParam] = &[
    GenParam { name: "ChatMessage", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "SendMode", prop_class: "ByteProperty", detail: "6:EChatSendMode", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERSENDDIRECTMESSAGE: &[GenParam] = &[
    GenParam { name: "PlayerSteamID", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Message", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERSETITEMBALLOONLOCATION: &[GenParam] = &[
    GenParam { name: "ItemBalloon", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "MapMarker", prop_class: "StructProperty", detail: "PrimalMapMarkerEntryData", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERSETMESSAGEOFTHEDAY: &[GenParam] = &[
    GenParam { name: "Message", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERSETSUBSCRIBEDAPP: &[GenParam] = &[
    GenParam { name: "AppID", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bPreventDefaultItems", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERSETSUPRESSADMINICON: &[GenParam] = &[
    GenParam { name: "bSuppress", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERSETVRPLAYER: &[GenParam] = &[
    GenParam { name: "bSetVRPlayer", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERSPECTATETOPLAYERBYID: &[GenParam] = &[
    GenParam { name: "PlayerId", prop_class: "UInt64Property", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERSTARTWEAPONALTFIRE: &[GenParam] = &[
    GenParam { name: "weapon", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERSTARTWEAPONFIRE: &[GenParam] = &[
    GenParam { name: "weapon", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERSTOPWEAPONALTFIRE: &[GenParam] = &[
    GenParam { name: "weapon", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERSTOPWEAPONFIRE: &[GenParam] = &[
    GenParam { name: "weapon", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERTRANSFERALLFROMREMOTEINVENTORY: &[GenParam] = &[
    GenParam { name: "inventoryComp", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bIsFromQuickMove", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERTRANSFERALLTOREMOTEINVENTORY: &[GenParam] = &[
    GenParam { name: "inventoryComp", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bIsFromQuickMove", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERTRANSFERFROMREMOTEINVENTORY: &[GenParam] = &[
    GenParam { name: "InventoryComp", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ItemId", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
    GenParam { name: "RequestedQuantity", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ToSlotIndex", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bEquipItem", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERTRANSFERREDPLAYERCONFIRMATIONRESULT: &[GenParam] = &[
    GenParam { name: "bAccept", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERTRANSFERTOREMOTEINVENTORY: &[GenParam] = &[
    GenParam { name: "inventoryComp", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "itemID", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: S_P_SHOOTERPLAYERCONTROLLER_SERVERTRANSFERTOREMOTEINVENTORY_ITEMID },
    GenParam { name: "bAlsoTryToEqup", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "requestedQuantity", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const S_P_SHOOTERPLAYERCONTROLLER_SERVERTRANSFERTOREMOTEINVENTORY_ITEMID: &[GenSubField] = &[
    GenSubField { name: "ItemID1", prop_class: "UInt32Property", detail: "-" },
    GenSubField { name: "ItemID2", prop_class: "UInt32Property", detail: "-" },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERUNBANPLAYER: &[GenParam] = &[
    GenParam { name: "PlayerSteamName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "PlayerSteamID", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERUNLOCKPERMAPEXPLORERNOTE: &[GenParam] = &[
    GenParam { name: "ExplorerNoteIndex", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bAvoidBuff", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERUPLOADCHARATERDATATOARK: &[GenParam] = &[
    GenParam { name: "InventoryComp", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERUPLOADCURRENTCHARACTERANDITEMS: &[GenParam] = &[
    GenParam { name: "InventoryComp", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERUPLOADDINO: &[GenParam] = &[
    GenParam { name: "DownloadedDino", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERPLAYERCONTROLLER_SERVERVERIFYSTRUCTUREPLACEMENTITEMDATA: &[GenParam] = &[
    GenParam { name: "PlaceUsingItemID", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: S_P_SHOOTERPLAYERCONTROLLER_SERVERVERIFYSTRUCTUREPLACEMENTITEMDATA_PLACEUSINGITEMID },
];
const S_P_SHOOTERPLAYERCONTROLLER_SERVERVERIFYSTRUCTUREPLACEMENTITEMDATA_PLACEUSINGITEMID: &[GenSubField] = &[
    GenSubField { name: "ItemID1", prop_class: "UInt32Property", detail: "-" },
    GenSubField { name: "ItemID2", prop_class: "UInt32Property", detail: "-" },
];
const RPCS_SHOOTERPLAYERCONTROLLER: &[GenRpc] = &[
    GenRpc { field_net_index: 117, name: "CheckCheatsPassword", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_CHECKCHEATSPASSWORD },
    GenRpc { field_net_index: 118, name: "CheckRequestSpectator", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_CHECKREQUESTSPECTATOR },
    GenRpc { field_net_index: 119, name: "Client_ReceiveBuffFromDayCycle", flags: 0x05020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENT_RECEIVEBUFFFROMDAYCYCLE },
    GenRpc { field_net_index: 120, name: "Client_ReceivePing", flags: 0x05080cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENT_RECEIVEPING },
    GenRpc { field_net_index: 121, name: "Client_ReceivePingResponse", flags: 0x05080cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENT_RECEIVEPINGRESPONSE },
    GenRpc { field_net_index: 122, name: "ClientAddActorItem", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTADDACTORITEM },
    GenRpc { field_net_index: 123, name: "ClientAddActorItemToFolder", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTADDACTORITEMTOFOLDER },
    GenRpc { field_net_index: 124, name: "ClientAddFloatingDamageText", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTADDFLOATINGDAMAGETEXT },
    GenRpc { field_net_index: 125, name: "ClientAddFloatingText", flags: 0x01820cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTADDFLOATINGTEXT },
    GenRpc { field_net_index: 126, name: "ClientAddFolderToInventoryComponent", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTADDFOLDERTOINVENTORYCOMPONENT },
    GenRpc { field_net_index: 127, name: "ClientAddItemToArk", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTADDITEMTOARK },
    GenRpc { field_net_index: 128, name: "ClientChatMessage", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTCHATMESSAGE },
    GenRpc { field_net_index: 129, name: "ClientCollectedAchievementItem", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTCOLLECTEDACHIEVEMENTITEM },
    GenRpc { field_net_index: 130, name: "ClientDataSetRPC", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTDATASETRPC },
    GenRpc { field_net_index: 131, name: "ClientDisplayNotificationDialog", flags: 0x05020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTDISPLAYNOTIFICATIONDIALOG },
    GenRpc { field_net_index: 132, name: "ClientDoMultiUse", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTDOMULTIUSE },
    GenRpc { field_net_index: 133, name: "ClientDownloadDinoRequestFinished", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTDOWNLOADDINOREQUESTFINISHED },
    GenRpc { field_net_index: 134, name: "ClientDownloadPlayerCharacterRequestFinished", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTDOWNLOADPLAYERCHARACTERREQUESTFINISHED },
    GenRpc { field_net_index: 135, name: "ClientDrawBrushComponentInGame", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTDRAWBRUSHCOMPONENTINGAME },
    GenRpc { field_net_index: 136, name: "ClientDrawUndermeshSphere", flags: 0x01020c40, params: P_SHOOTERPLAYERCONTROLLER_CLIENTDRAWUNDERMESHSPHERE },
    GenRpc { field_net_index: 137, name: "ClientEndReceivingTribeLog", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 138, name: "ClientFailedRemoveSaddle", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 139, name: "ClientFailedToAddItemFromArkInventory", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 140, name: "ClientFinishedLoadArkItems", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTFINISHEDLOADARKITEMS },
    GenRpc { field_net_index: 141, name: "ClientFinishedReceivingActorItems", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTFINISHEDRECEIVINGACTORITEMS },
    GenRpc { field_net_index: 142, name: "ClientGetMessageOfTheDay", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTGETMESSAGEOFTHEDAY },
    GenRpc { field_net_index: 143, name: "ClientHUDNotificationTypeParams", flags: 0x05020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTHUDNOTIFICATIONTYPEPARAMS },
    GenRpc { field_net_index: 144, name: "ClientInsertActorItem", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTINSERTACTORITEM },
    GenRpc { field_net_index: 145, name: "ClientJoinVivoxChannel", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTJOINVIVOXCHANNEL },
    GenRpc { field_net_index: 146, name: "ClientLoadArkItems", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTLOADARKITEMS },
    GenRpc { field_net_index: 147, name: "ClientLoginToVivox", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTLOGINTOVIVOX },
    GenRpc { field_net_index: 148, name: "ClientNotifyAdmin", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 149, name: "ClientNotifyCantHarvest", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 150, name: "ClientNotifyCantHitHarvest", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 151, name: "ClientNotifyDefeatedDino", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTNOTIFYDEFEATEDDINO },
    GenRpc { field_net_index: 152, name: "ClientNotifyDinoDeath", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTNOTIFYDINODEATH },
    GenRpc { field_net_index: 153, name: "ClientNotifyDinoKill", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTNOTIFYDINOKILL },
    GenRpc { field_net_index: 154, name: "ClientNotifyEditText", flags: 0x05020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTNOTIFYEDITTEXT },
    GenRpc { field_net_index: 155, name: "ClientNotifyHitHarvest", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 156, name: "ClientNotifyLevelUp", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTNOTIFYLEVELUP },
    GenRpc { field_net_index: 157, name: "ClientNotifyListenServerOutOfRange", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 158, name: "ClientNotifyMessageOfTheDay", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTNOTIFYMESSAGEOFTHEDAY },
    GenRpc { field_net_index: 159, name: "ClientNotifyPaintFinished", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTNOTIFYPAINTFINISHED },
    GenRpc { field_net_index: 160, name: "ClientNotifyPlayerDeath", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTNOTIFYPLAYERDEATH },
    GenRpc { field_net_index: 161, name: "ClientNotifyPlayerDeathReason", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTNOTIFYPLAYERDEATHREASON },
    GenRpc { field_net_index: 162, name: "ClientNotifyPlayerKill", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTNOTIFYPLAYERKILL },
    GenRpc { field_net_index: 163, name: "ClientNotifyRemotePlayerDeath", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTNOTIFYREMOTEPLAYERDEATH },
    GenRpc { field_net_index: 164, name: "ClientNotifySummonedDino", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTNOTIFYSUMMONEDDINO },
    GenRpc { field_net_index: 165, name: "ClientNotifyTamedDino", flags: 0x05020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTNOTIFYTAMEDDINO },
    GenRpc { field_net_index: 166, name: "ClientNotifyTorpidityIncrease", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 167, name: "ClientNotifyTribeXP", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTNOTIFYTRIBEXP },
    GenRpc { field_net_index: 168, name: "ClientNotifyUnlockedAllExplorerNotes", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 169, name: "ClientNotifyUnlockedEngram", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTNOTIFYUNLOCKEDENGRAM },
    GenRpc { field_net_index: 170, name: "ClientNotifyUnlockHairStyleOrEmote", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTNOTIFYUNLOCKHAIRSTYLEOREMOTE },
    GenRpc { field_net_index: 171, name: "ClientOnAddedItemsToAllClustersInventory", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTONADDEDITEMSTOALLCLUSTERSINVENTORY },
    GenRpc { field_net_index: 172, name: "ClientOnCurrentCharacterAndItemsUploaded", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTONCURRENTCHARACTERANDITEMSUPLOADED },
    GenRpc { field_net_index: 173, name: "ClientOnDropAllNotReadyForUploadItemsFinished", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 174, name: "ClientOnEndDownloadTransferredPlayerCharacter", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTONENDDOWNLOADTRANSFERREDPLAYERCHARACTER },
    GenRpc { field_net_index: 175, name: "ClientOnStartDownloadTransferredPlayerCharacter", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 176, name: "ClientPermaAttachConfirmationDialog", flags: 0x05020cc0, params: &[] },
    GenRpc { field_net_index: 177, name: "ClientPlayerIsValidToDownload", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTPLAYERISVALIDTODOWNLOAD },
    GenRpc { field_net_index: 178, name: "ClientPlayLocalSound", flags: 0x05020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTPLAYLOCALSOUND },
    GenRpc { field_net_index: 179, name: "ClientProcessItemNetExecCommandBP", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTPROCESSITEMNETEXECCOMMANDBP },
    GenRpc { field_net_index: 180, name: "ClientProcessItemNetExecCommandUnreliableBP", flags: 0x01020c40, params: P_SHOOTERPLAYERCONTROLLER_CLIENTPROCESSITEMNETEXECCOMMANDUNRELIABLEBP },
    GenRpc { field_net_index: 181, name: "ClientReceiveActiveMissionTags", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTRECEIVEACTIVEMISSIONTAGS },
    GenRpc { field_net_index: 182, name: "ClientReceiveDinoAncestors", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTRECEIVEDINOANCESTORS },
    GenRpc { field_net_index: 183, name: "ClientReceiveDinoCharStats", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTRECEIVEDINOCHARSTATS },
    GenRpc { field_net_index: 184, name: "ClientReceiveMyTribeOnlineList", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTRECEIVEMYTRIBEONLINELIST },
    GenRpc { field_net_index: 185, name: "ClientReceiveOriginalHairColor", flags: 0x01820cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTRECEIVEORIGINALHAIRCOLOR },
    GenRpc { field_net_index: 186, name: "ClientReceiveStructuresPlacedOnFloor", flags: 0x01020c40, params: P_SHOOTERPLAYERCONTROLLER_CLIENTRECEIVESTRUCTURESPLACEDONFLOOR },
    GenRpc { field_net_index: 187, name: "ClientReceiveTamingInfoList", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTRECEIVETAMINGINFOLIST },
    GenRpc { field_net_index: 188, name: "ClientReceiveTribeLog", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTRECEIVETRIBELOG },
    GenRpc { field_net_index: 189, name: "ClientRefreshSteamInventoryFinished", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTREFRESHSTEAMINVENTORYFINISHED },
    GenRpc { field_net_index: 190, name: "ClientRemoveActorItem", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTREMOVEACTORITEM },
    GenRpc { field_net_index: 191, name: "ClientRemoveItemFromArk", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTREMOVEITEMFROMARK },
    GenRpc { field_net_index: 192, name: "ClientRemoveItemFromSteamInventory", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTREMOVEITEMFROMSTEAMINVENTORY },
    GenRpc { field_net_index: 193, name: "ClientRequestSpectatorLocationAndRotation", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 194, name: "ClientResetRespawningFlag", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 195, name: "ClientRunLocalConsoleCommand", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTRUNLOCALCONSOLECOMMAND },
    GenRpc { field_net_index: 196, name: "ClientSendArkDataPayload", flags: 0x01820cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTSENDARKDATAPAYLOAD },
    GenRpc { field_net_index: 197, name: "ClientSendArkDataPayloadBegin", flags: 0x01820cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTSENDARKDATAPAYLOADBEGIN },
    GenRpc { field_net_index: 198, name: "ClientSendArkDataPayloadEnd", flags: 0x01820cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTSENDARKDATAPAYLOADEND },
    GenRpc { field_net_index: 199, name: "ClientSendFolderData", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTSENDFOLDERDATA },
    GenRpc { field_net_index: 200, name: "ClientServerChatDirectMessage", flags: 0x01820cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTSERVERCHATDIRECTMESSAGE },
    GenRpc { field_net_index: 201, name: "ClientServerChatMessage", flags: 0x01820cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTSERVERCHATMESSAGE },
    GenRpc { field_net_index: 202, name: "ClientServerNotification", flags: 0x05820cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTSERVERNOTIFICATION },
    GenRpc { field_net_index: 203, name: "ClientServerNotificationSingle", flags: 0x05820cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTSERVERNOTIFICATIONSINGLE },
    GenRpc { field_net_index: 204, name: "ClientServerSOTFNotification", flags: 0x05820cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTSERVERSOTFNOTIFICATION },
    GenRpc { field_net_index: 205, name: "ClientServerSOTFNotificationCustom", flags: 0x05820cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTSERVERSOTFNOTIFICATIONCUSTOM },
    GenRpc { field_net_index: 206, name: "ClientSetArkTributeLimits", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTSETARKTRIBUTELIMITS },
    GenRpc { field_net_index: 207, name: "ClientSetControlRotation", flags: 0x01820cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTSETCONTROLROTATION },
    GenRpc { field_net_index: 208, name: "ClientSetHUDAndInitUIScenes", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTSETHUDANDINITUISCENES },
    GenRpc { field_net_index: 209, name: "ClientSetPersonalDinoTameCount", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTSETPERSONALDINOTAMECOUNT },
    GenRpc { field_net_index: 210, name: "ClientSetSpectatorLocation", flags: 0x01820cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTSETSPECTATORLOCATION },
    GenRpc { field_net_index: 211, name: "ClientShowCharacterCreationUI", flags: 0x05020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTSHOWCHARACTERCREATIONUI },
    GenRpc { field_net_index: 212, name: "ClientShowLeaderboard", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTSHOWLEADERBOARD },
    GenRpc { field_net_index: 213, name: "ClientShowPaintingUI", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTSHOWPAINTINGUI },
    GenRpc { field_net_index: 214, name: "ClientShowSpawnUI", flags: 0x05020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTSHOWSPAWNUI },
    GenRpc { field_net_index: 215, name: "ClientShowSpawnUIForTransferringPlayer", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTSHOWSPAWNUIFORTRANSFERRINGPLAYER },
    GenRpc { field_net_index: 216, name: "ClientShowTransferredPlayerConfirmationDialog", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 217, name: "ClientStartReceivingActorItems", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTSTARTRECEIVINGACTORITEMS },
    GenRpc { field_net_index: 218, name: "ClientStartReceivingTribeLog", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 219, name: "ClientStartSurfaceCameraForPassenger", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTSTARTSURFACECAMERAFORPASSENGER },
    GenRpc { field_net_index: 220, name: "ClientStopLocalSound", flags: 0x05020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTSTOPLOCALSOUND },
    GenRpc { field_net_index: 221, name: "ClientSwapActorItems", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTSWAPACTORITEMS },
    GenRpc { field_net_index: 222, name: "ClientTeleportSpectator", flags: 0x01820cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTTELEPORTSPECTATOR },
    GenRpc { field_net_index: 223, name: "ClientUnlockAchievement", flags: 0x05020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTUNLOCKACHIEVEMENT },
    GenRpc { field_net_index: 224, name: "ClientUnlockExplorerNote", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTUNLOCKEXPLORERNOTE },
    GenRpc { field_net_index: 225, name: "ClientUpdateInventoryCraftQueue", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTUPDATEINVENTORYCRAFTQUEUE },
    GenRpc { field_net_index: 226, name: "ClientUpdateItemCustomData", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTUPDATEITEMCUSTOMDATA },
    GenRpc { field_net_index: 227, name: "ClientUpdateItemDurability", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTUPDATEITEMDURABILITY },
    GenRpc { field_net_index: 228, name: "ClientUpdateItemQuantity", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTUPDATEITEMQUANTITY },
    GenRpc { field_net_index: 229, name: "ClientUpdateItemWeaponClipAmmo", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTUPDATEITEMWEAPONCLIPAMMO },
    GenRpc { field_net_index: 230, name: "ClientUploadDino", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTUPLOADDINO },
    GenRpc { field_net_index: 231, name: "ClientUploadedCharactersLoaded", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTUPLOADEDCHARACTERSLOADED },
    GenRpc { field_net_index: 232, name: "ClientUploadedDinosLoaded", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTUPLOADEDDINOSLOADED },
    GenRpc { field_net_index: 233, name: "ClientUsedActorItem", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_CLIENTUSEDACTORITEM },
    GenRpc { field_net_index: 235, name: "InitCharacterPainting", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_INITCHARACTERPAINTING },
    GenRpc { field_net_index: 236, name: "NotifyTribeWarStatus", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_NOTIFYTRIBEWARSTATUS },
    GenRpc { field_net_index: 237, name: "OnDisableSpectator", flags: 0x00024cc0, params: &[] },
    GenRpc { field_net_index: 238, name: "PlayHitMarkerCharacter", flags: 0x01020cc0, params: P_SHOOTERPLAYERCONTROLLER_PLAYHITMARKERCHARACTER },
    GenRpc { field_net_index: 239, name: "PlayHitMarkerStructure", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 240, name: "PlayHitMarkerStructureAlly", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 241, name: "RPCStayAlive", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 242, name: "Server_Ping", flags: 0x04280cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVER_PING },
    GenRpc { field_net_index: 243, name: "Server_RespondToPing", flags: 0x04280cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVER_RESPONDTOPING },
    GenRpc { field_net_index: 244, name: "ServerActorCloseRemoteInventory", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERACTORCLOSEREMOTEINVENTORY },
    GenRpc { field_net_index: 245, name: "ServerActorViewRemoteInventory", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERACTORVIEWREMOTEINVENTORY },
    GenRpc { field_net_index: 246, name: "ServerAddAchievementID", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERADDACHIEVEMENTID },
    GenRpc { field_net_index: 247, name: "ServerAddItemFromArkInventory", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERADDITEMFROMARKINVENTORY },
    GenRpc { field_net_index: 248, name: "ServerAddItemToArkInventory", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERADDITEMTOARKINVENTORY },
    GenRpc { field_net_index: 249, name: "ServerAddItemToCustomFolder", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERADDITEMTOCUSTOMFOLDER },
    GenRpc { field_net_index: 250, name: "ServerAllowPlayerToJoinNoCheck", flags: 0x00280cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERALLOWPLAYERTOJOINNOCHECK },
    GenRpc { field_net_index: 251, name: "ServerAsyncLoadArkInventoryItems", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERASYNCLOADARKINVENTORYITEMS },
    GenRpc { field_net_index: 252, name: "ServerBanPlayer", flags: 0x00280cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERBANPLAYER },
    GenRpc { field_net_index: 253, name: "ServerCharacterUploadWithItems_CharaterPayload", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERCHARACTERUPLOADWITHITEMS_CHARATERPAYLOAD },
    GenRpc { field_net_index: 254, name: "ServerCharacterUploadWithItems_FinishAndCreateCharacter", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERCHARACTERUPLOADWITHITEMS_FINISHANDCREATECHARACTER },
    GenRpc { field_net_index: 255, name: "ServerCharacterUploadWithItems_Start", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERCHARACTERUPLOADWITHITEMS_START },
    GenRpc { field_net_index: 256, name: "ServerCharacterUploadWithItems_UploadItem", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERCHARACTERUPLOADWITHITEMS_UPLOADITEM },
    GenRpc { field_net_index: 257, name: "ServerCheckIsValidPlayerToDownload", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERCHECKISVALIDPLAYERTODOWNLOAD },
    GenRpc { field_net_index: 258, name: "ServerCheckUnfreeze", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 259, name: "ServerCraftItem", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERCRAFTITEM },
    GenRpc { field_net_index: 260, name: "ServerCycleSpectator", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERCYCLESPECTATOR },
    GenRpc { field_net_index: 261, name: "ServerDataSetRPC", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERDATASETRPC },
    GenRpc { field_net_index: 262, name: "ServerDeleteCustomFolder", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERDELETECUSTOMFOLDER },
    GenRpc { field_net_index: 263, name: "ServerDeleteItemFromCustomFolder", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERDELETEITEMFROMCUSTOMFOLDER },
    GenRpc { field_net_index: 264, name: "ServerDisallowPlayerToJoinNoCheck", flags: 0x00280cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERDISALLOWPLAYERTOJOINNOCHECK },
    GenRpc { field_net_index: 265, name: "ServerDownloadTransferredPlayer", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERDOWNLOADTRANSFERREDPLAYER },
    GenRpc { field_net_index: 266, name: "ServerDPC", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 267, name: "ServerDropAllNotReadyForUploadItems", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 268, name: "ServerDropFromRemoteInventory", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERDROPFROMREMOTEINVENTORY },
    GenRpc { field_net_index: 269, name: "ServerEquipPawnItem", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVEREQUIPPAWNITEM },
    GenRpc { field_net_index: 270, name: "ServerEquipToRemoteInventory", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVEREQUIPTOREMOTEINVENTORY },
    GenRpc { field_net_index: 271, name: "ServerGetMessageOfTheDay", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 272, name: "ServerGetOriginalHairColor", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 273, name: "ServerGlobalCommand", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERGLOBALCOMMAND },
    GenRpc { field_net_index: 274, name: "ServerGrindItemInRemoteInventory", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERGRINDITEMINREMOTEINVENTORY },
    GenRpc { field_net_index: 275, name: "ServerInventoryClearCraftQueue", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERINVENTORYCLEARCRAFTQUEUE },
    GenRpc { field_net_index: 276, name: "ServerKickPlayer", flags: 0x00280cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERKICKPLAYER },
    GenRpc { field_net_index: 277, name: "ServerListPlayers", flags: 0x00280cc0, params: &[] },
    GenRpc { field_net_index: 278, name: "ServerLoadArkInventoryItems", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERLOADARKINVENTORYITEMS },
    GenRpc { field_net_index: 279, name: "ServerLoadUploadedCharacters", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 280, name: "ServerLoadUploadedDinos", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 281, name: "ServerLoadWorld", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 282, name: "ServerLoginToVivox", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 283, name: "ServerMultiUse", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERMULTIUSE },
    GenRpc { field_net_index: 284, name: "ServerNotifyEditText", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERNOTIFYEDITTEXT },
    GenRpc { field_net_index: 285, name: "ServerPaint", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERPAINT },
    GenRpc { field_net_index: 286, name: "ServerPermaAttachConfirmationResult", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERPERMAATTACHCONFIRMATIONRESULT },
    GenRpc { field_net_index: 287, name: "ServerProcessItemNetExecCommandBP", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERPROCESSITEMNETEXECCOMMANDBP },
    GenRpc { field_net_index: 288, name: "ServerProcessItemNetExecCommandUnreliableBP", flags: 0x00220c40, params: P_SHOOTERPLAYERCONTROLLER_SERVERPROCESSITEMNETEXECCOMMANDUNRELIABLEBP },
    GenRpc { field_net_index: 289, name: "ServerReadMessageOFTheDay", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERREADMESSAGEOFTHEDAY },
    GenRpc { field_net_index: 290, name: "ServerRecieveSpectatorLocationAndRotation", flags: 0x00a20cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERRECIEVESPECTATORLOCATIONANDROTATION },
    GenRpc { field_net_index: 291, name: "ServerRefreshSteamInventory", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 292, name: "ServerReleaseSeatingStructure", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 293, name: "ServerRemovePassenger", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 294, name: "ServerRemovePawnItem", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERREMOVEPAWNITEM },
    GenRpc { field_net_index: 295, name: "ServerRemoveSteamItem", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERREMOVESTEAMITEM },
    GenRpc { field_net_index: 296, name: "ServerRemoveSteamItemSucceeded", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 297, name: "ServerRepairItem", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERREPAIRITEM },
    GenRpc { field_net_index: 298, name: "ServerRepeatMultiUse", flags: 0x00220c40, params: P_SHOOTERPLAYERCONTROLLER_SERVERREPEATMULTIUSE },
    GenRpc { field_net_index: 299, name: "ServerRequestActorItems", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTACTORITEMS },
    GenRpc { field_net_index: 300, name: "ServerRequestCreateMissionDataBuff", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 301, name: "ServerRequestDinoAncestors", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTDINOANCESTORS },
    GenRpc { field_net_index: 302, name: "ServerRequestDinoCharStats", flags: 0x04220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTDINOCHARSTATS },
    GenRpc { field_net_index: 303, name: "ServerRequestDownloadDino", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTDOWNLOADDINO },
    GenRpc { field_net_index: 304, name: "ServerRequestDownloadPlayerCharacter", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTDOWNLOADPLAYERCHARACTER },
    GenRpc { field_net_index: 305, name: "ServerRequestDropAllItems", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTDROPALLITEMS },
    GenRpc { field_net_index: 306, name: "ServerRequestFastTravelToPoint", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTFASTTRAVELTOPOINT },
    GenRpc { field_net_index: 307, name: "ServerRequestInventorySwapItems", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTINVENTORYSWAPITEMS },
    GenRpc { field_net_index: 308, name: "ServerRequestInventoryUseItem", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTINVENTORYUSEITEM },
    GenRpc { field_net_index: 309, name: "ServerRequestInventoryUseItemWithActor", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTINVENTORYUSEITEMWITHACTOR },
    GenRpc { field_net_index: 310, name: "ServerRequestInventoryUseItemWithItem", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTINVENTORYUSEITEMWITHITEM },
    GenRpc { field_net_index: 311, name: "ServerRequestInventoryUseItemWithTransform", flags: 0x00a20cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTINVENTORYUSEITEMWITHTRANSFORM },
    GenRpc { field_net_index: 312, name: "ServerRequestLevelUp", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTLEVELUP },
    GenRpc { field_net_index: 313, name: "ServerRequestMyTribeOnlineList", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 314, name: "ServerRequestPlaceStructure", flags: 0x04a20cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTPLACESTRUCTURE },
    GenRpc { field_net_index: 315, name: "ServerRequestRemoteDropAllItems", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTREMOTEDROPALLITEMS },
    GenRpc { field_net_index: 316, name: "ServerRequestRemoveDinoFromTamingListByID", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTREMOVEDINOFROMTAMINGLISTBYID },
    GenRpc { field_net_index: 317, name: "ServerRequestRemoveItemSkin", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTREMOVEITEMSKIN },
    GenRpc { field_net_index: 318, name: "ServerRequestRemoveItemSkinOnly", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTREMOVEITEMSKINONLY },
    GenRpc { field_net_index: 319, name: "ServerRequestRemoveWeaponAccessoryOnly", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTREMOVEWEAPONACCESSORYONLY },
    GenRpc { field_net_index: 320, name: "ServerRequestRemoveWeaponClipAmmo", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTREMOVEWEAPONCLIPAMMO },
    GenRpc { field_net_index: 321, name: "ServerRequestRespawnAtPoint", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTRESPAWNATPOINT },
    GenRpc { field_net_index: 322, name: "ServerRequestSetPin", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTSETPIN },
    GenRpc { field_net_index: 323, name: "ServerRequestShowLeaderboards", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTSHOWLEADERBOARDS },
    GenRpc { field_net_index: 324, name: "ServerRequestStructuresPlacedOnFloor", flags: 0x04220c40, params: P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTSTRUCTURESPLACEDONFLOOR },
    GenRpc { field_net_index: 325, name: "ServerRequestTamingInfoList", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 326, name: "ServerRequestTribeLog", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 327, name: "ServerRequestUpdateActiveMissionTags", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 328, name: "ServerSaveWorld", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 329, name: "ServerSelectedCustomItemAction", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERSELECTEDCUSTOMITEMACTION },
    GenRpc { field_net_index: 330, name: "ServerSendArkDataPayload", flags: 0x00a20cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERSENDARKDATAPAYLOAD },
    GenRpc { field_net_index: 331, name: "ServerSendArkDataPayloadBegin", flags: 0x00a20cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERSENDARKDATAPAYLOADBEGIN },
    GenRpc { field_net_index: 332, name: "ServerSendArkDataPayloadEnd", flags: 0x00a20cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERSENDARKDATAPAYLOADEND },
    GenRpc { field_net_index: 333, name: "ServerSendChatMessage", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERSENDCHATMESSAGE },
    GenRpc { field_net_index: 334, name: "ServerSendDirectMessage", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERSENDDIRECTMESSAGE },
    GenRpc { field_net_index: 335, name: "ServerSetItemBalloonLocation", flags: 0x04220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERSETITEMBALLOONLOCATION },
    GenRpc { field_net_index: 336, name: "ServerSetMessageOfTheDay", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERSETMESSAGEOFTHEDAY },
    GenRpc { field_net_index: 337, name: "ServerSetSubscribedApp", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERSETSUBSCRIBEDAPP },
    GenRpc { field_net_index: 338, name: "ServerSetSupressAdminIcon", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERSETSUPRESSADMINICON },
    GenRpc { field_net_index: 339, name: "ServerSetVRPlayer", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERSETVRPLAYER },
    GenRpc { field_net_index: 340, name: "ServerShowMessageOfTheDay", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 341, name: "ServerSpectateToPlayerByID", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERSPECTATETOPLAYERBYID },
    GenRpc { field_net_index: 342, name: "ServerStartWeaponAltFire", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERSTARTWEAPONALTFIRE },
    GenRpc { field_net_index: 343, name: "ServerStartWeaponFire", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERSTARTWEAPONFIRE },
    GenRpc { field_net_index: 344, name: "ServerStayAlive", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 345, name: "ServerStopSpectating", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 346, name: "ServerStopWeaponAltFire", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERSTOPWEAPONALTFIRE },
    GenRpc { field_net_index: 347, name: "ServerStopWeaponFire", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERSTOPWEAPONFIRE },
    GenRpc { field_net_index: 348, name: "ServerSuccessfullyLoggedIntoVivox", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 349, name: "ServerSuicide", flags: 0x00280cc0, params: &[] },
    GenRpc { field_net_index: 350, name: "ServerTransferAllFromRemoteInventory", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERTRANSFERALLFROMREMOTEINVENTORY },
    GenRpc { field_net_index: 351, name: "ServerTransferAllToRemoteInventory", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERTRANSFERALLTOREMOTEINVENTORY },
    GenRpc { field_net_index: 352, name: "ServerTransferFromRemoteInventory", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERTRANSFERFROMREMOTEINVENTORY },
    GenRpc { field_net_index: 353, name: "ServerTransferredPlayerConfirmationResult", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERTRANSFERREDPLAYERCONFIRMATIONRESULT },
    GenRpc { field_net_index: 354, name: "ServerTransferToRemoteInventory", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERTRANSFERTOREMOTEINVENTORY },
    GenRpc { field_net_index: 355, name: "ServerUnbanPlayer", flags: 0x00280cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERUNBANPLAYER },
    GenRpc { field_net_index: 356, name: "ServerUnlockPerMapExplorerNote", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERUNLOCKPERMAPEXPLORERNOTE },
    GenRpc { field_net_index: 357, name: "ServerUploadCharaterDataToArk", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERUPLOADCHARATERDATATOARK },
    GenRpc { field_net_index: 358, name: "ServerUploadCurrentCharacterAndItems", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERUPLOADCURRENTCHARACTERANDITEMS },
    GenRpc { field_net_index: 359, name: "ServerUploadDino", flags: 0x00220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERUPLOADDINO },
    GenRpc { field_net_index: 360, name: "ServerVerifyStructurePlacementItemData", flags: 0x04220cc0, params: P_SHOOTERPLAYERCONTROLLER_SERVERVERIFYSTRUCTUREPLACEMENTITEMDATA },
    GenRpc { field_net_index: 361, name: "TryToForceUploadCharacter", flags: 0x05020cc0, params: &[] },
];
const FIELDS_SHOOTERPLAYERCONTROLLER: &[GenField] = &[
    GenField { handle: 1, name: "bHidden", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 2, name: "bTearOff", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 3, name: "bReplicateMovement", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 4, name: "RemoteRole", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x3 },
    GenField { handle: 5, name: "Owner", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 6, name: "ReplicatedMovement", prop_class: "StructProperty", detail: "RepMovement", array_index: 0, condition: 6, flags: 0x3 },
    GenField { handle: 7, name: "AttachmentReplication.AttachParent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 8, name: "AttachmentReplication.LocationOffset", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 9, name: "AttachmentReplication.RelativeScale3D", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 10, name: "AttachmentReplication.RotationOffset", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 11, name: "AttachmentReplication.AttachSocket", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 12, name: "AttachmentReplication.AttachComponent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 13, name: "Role", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 14, name: "bCanBeDamaged", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 15, name: "TargetingTeam", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 16, name: "Instigator", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 17, name: "PlayerState", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 18, name: "Pawn", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 19, name: "TargetViewRotation", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 2, flags: 0x3 },
    GenField { handle: 20, name: "CurrentPlayerCharacterLocation", prop_class: "StructProperty", detail: "Vector", array_index: 0, condition: 1, flags: 0x3 },
];
const P_BASEPLAYERCONTROLLER_CLIENTSENDROUNDENDEVENT: &[GenParam] = &[
    GenParam { name: "bIsWinner", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ExpendedTimeInSeconds", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_BASEPLAYERCONTROLLER_CLIENTSETSPECTATORCAMERA: &[GenParam] = &[
    GenParam { name: "CameraLocation", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "CameraRotation", prop_class: "StructProperty", detail: "Rotator", sub_fields: &[] },
];
const P_BASEPLAYERCONTROLLER_SERVERCHEAT: &[GenParam] = &[
    GenParam { name: "Msg", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const RPCS_BASEPLAYERCONTROLLER: &[GenRpc] = &[
    GenRpc { field_net_index: 111, name: "ClientEndOnlineGame", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 112, name: "ClientGameStarted", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 113, name: "ClientSendRoundEndEvent", flags: 0x01020cc0, params: P_BASEPLAYERCONTROLLER_CLIENTSENDROUNDENDEVENT },
    GenRpc { field_net_index: 114, name: "ClientSetSpectatorCamera", flags: 0x01820cc0, params: P_BASEPLAYERCONTROLLER_CLIENTSETSPECTATORCAMERA },
    GenRpc { field_net_index: 115, name: "ClientStartOnlineGame", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 116, name: "ServerCheat", flags: 0x80220cc0, params: P_BASEPLAYERCONTROLLER_SERVERCHEAT },
];
const FIELDS_BASEPLAYERCONTROLLER: &[GenField] = &[];
const RPCS_SCENECOMPONENT: &[GenRpc] = &[];
const FIELDS_SCENECOMPONENT: &[GenField] = &[
    GenField { handle: 0, name: "AttachParent", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "attachSocketName", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bAbsoluteLocation", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bAbsoluteRotation", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bAbsoluteScale", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bVisible", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "RelativeLocation", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "RelativeRotation", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "RelativeScale3D", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const RPCS_DAYCYCLEMANAGER: &[GenRpc] = &[];
const FIELDS_DAYCYCLEMANAGER: &[GenField] = &[
    GenField { handle: 1, name: "bHidden", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 2, name: "bTearOff", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 3, name: "bReplicateMovement", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 4, name: "RemoteRole", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x3 },
    GenField { handle: 5, name: "Owner", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 6, name: "ReplicatedMovement", prop_class: "StructProperty", detail: "RepMovement", array_index: 0, condition: 6, flags: 0x3 },
    GenField { handle: 7, name: "AttachmentReplication.AttachParent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 8, name: "AttachmentReplication.LocationOffset", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 9, name: "AttachmentReplication.RelativeScale3D", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 10, name: "AttachmentReplication.RotationOffset", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 11, name: "AttachmentReplication.AttachSocket", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 12, name: "AttachmentReplication.AttachComponent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 13, name: "Role", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 14, name: "bCanBeDamaged", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 15, name: "TargetingTeam", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 16, name: "Instigator", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 17, name: "bIsRaining", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
];
const P_PRIMALSTRUCTURE_BPNETREFRESHSTRUCTURECOLORS: &[GenParam] = &[
    GenParam { name: "bUseColors", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALSTRUCTURE_CLIENTUPDATELINKEDSTRUCTURES: &[GenParam] = &[
    GenParam { name: "NewLinkedStructures", prop_class: "ArrayProperty", detail: "UInt32Property", sub_fields: &[] },
];
const P_PRIMALSTRUCTURE_MULTIADDSTRUCTURESPLACEDONFLOOR: &[GenParam] = &[
    GenParam { name: "Structure", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALSTRUCTURE_MULTIREFRESHVARIANTSETTINGS: &[GenParam] = &[
    GenParam { name: "NewVariantIndex", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALSTRUCTURE_MULTISETPICKUPALLOWEDBEFORENETWORKTIME: &[GenParam] = &[
    GenParam { name: "NewTime", prop_class: "DoubleProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALSTRUCTURE_NETSETIGNOREDESTRUCTIONEFFECTS: &[GenParam] = &[
    GenParam { name: "bNewIgnoreDestructionEffects", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALSTRUCTURE_NETUPDATEORIGINALOWNERNAMEANDID: &[GenParam] = &[
    GenParam { name: "NewOriginalOwnerID", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "NewOriginalOwnerName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALSTRUCTURE_NETUPDATETEAMANDOWNERNAME: &[GenParam] = &[
    GenParam { name: "NewTeam", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "NewOwnerName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALSTRUCTURE_SETENABLEDPRIMARYSNAPPEDSTRUCTUREPARENT: &[GenParam] = &[
    GenParam { name: "bEnabled", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALSTRUCTURE_UPDATETRIBEGROUPSTRUCTURERANK: &[GenParam] = &[
    GenParam { name: "NewRank", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
];
const RPCS_PRIMALSTRUCTURE: &[GenRpc] = &[
    GenRpc { field_net_index: 45, name: "BPNetRefreshStructureColors", flags: 0x04024cc0, params: P_PRIMALSTRUCTURE_BPNETREFRESHSTRUCTURECOLORS },
    GenRpc { field_net_index: 47, name: "ClearCustomColors", flags: 0x00024cc0, params: &[] },
    GenRpc { field_net_index: 48, name: "ClientUpdateLinkedStructures", flags: 0x00024cc0, params: P_PRIMALSTRUCTURE_CLIENTUPDATELINKEDSTRUCTURES },
    GenRpc { field_net_index: 52, name: "MultiAddStructuresPlacedOnFloor", flags: 0x00024cc0, params: P_PRIMALSTRUCTURE_MULTIADDSTRUCTURESPLACEDONFLOOR },
    GenRpc { field_net_index: 53, name: "MultiRefreshVariantSettings", flags: 0x00024cc0, params: P_PRIMALSTRUCTURE_MULTIREFRESHVARIANTSETTINGS },
    GenRpc { field_net_index: 54, name: "MultiSetPickupAllowedBeforeNetworkTime", flags: 0x00024cc0, params: P_PRIMALSTRUCTURE_MULTISETPICKUPALLOWEDBEFORENETWORKTIME },
    GenRpc { field_net_index: 55, name: "NetDoSpawnEffects", flags: 0x00024cc0, params: &[] },
    GenRpc { field_net_index: 56, name: "NetResetClientReceivedStructuersPlacedOnFloors", flags: 0x04024c40, params: &[] },
    GenRpc { field_net_index: 57, name: "NetSetIgnoreDestructionEffects", flags: 0x04024c40, params: P_PRIMALSTRUCTURE_NETSETIGNOREDESTRUCTIONEFFECTS },
    GenRpc { field_net_index: 58, name: "NetSpawnCoreStructureDeathActor", flags: 0x00024cc0, params: &[] },
    GenRpc { field_net_index: 59, name: "NetUpdateOriginalOwnerNameAndID", flags: 0x00024cc0, params: P_PRIMALSTRUCTURE_NETUPDATEORIGINALOWNERNAMEANDID },
    GenRpc { field_net_index: 60, name: "NetUpdateTeamAndOwnerName", flags: 0x00024cc0, params: P_PRIMALSTRUCTURE_NETUPDATETEAMANDOWNERNAME },
    GenRpc { field_net_index: 67, name: "SetEnabledPrimarySnappedStructureParent", flags: 0x00024cc0, params: P_PRIMALSTRUCTURE_SETENABLEDPRIMARYSNAPPEDSTRUCTUREPARENT },
    GenRpc { field_net_index: 71, name: "UpdateTribeGroupStructureRank", flags: 0x00024cc0, params: P_PRIMALSTRUCTURE_UPDATETRIBEGROUPSTRUCTURERANK },
];
const FIELDS_PRIMALSTRUCTURE: &[GenField] = &[
    GenField { handle: 1, name: "bHidden", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 2, name: "bTearOff", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 3, name: "bReplicateMovement", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 4, name: "RemoteRole", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x3 },
    GenField { handle: 5, name: "Owner", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 6, name: "ReplicatedMovement", prop_class: "StructProperty", detail: "RepMovement", array_index: 0, condition: 6, flags: 0x3 },
    GenField { handle: 7, name: "AttachmentReplication.AttachParent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 8, name: "AttachmentReplication.LocationOffset", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 9, name: "AttachmentReplication.RelativeScale3D", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 10, name: "AttachmentReplication.RotationOffset", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 11, name: "AttachmentReplication.AttachSocket", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 12, name: "AttachmentReplication.AttachComponent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 13, name: "Role", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 14, name: "bCanBeDamaged", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 15, name: "TargetingTeam", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 16, name: "Instigator", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 17, name: "bWithinPreventionVolume", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 18, name: "ReplicatedHealth", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 19, name: "MaxHealth", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 20, name: "CurrentVariant", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 21, name: "bIsRepairing", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 22, name: "UseBPOverrideTargetLocation", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 23, name: "bIsFoundation", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 24, name: "bUsingStructureColors", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 25, name: "OwningPlayerID", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 26, name: "OwningPlayerName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 27, name: "LastInAllyRangeTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 28, name: "LinkedStructuresID", prop_class: "ArrayProperty", detail: "UInt32Property", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 29, name: "PlacedOnFloorStructure", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 30, name: "OwnerName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 31, name: "StructureColors", prop_class: "Int16Property", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 32, name: "StructureColors[1]", prop_class: "Int16Property", detail: "-", array_index: 1, condition: 0, flags: 0x1 },
    GenField { handle: 33, name: "StructureColors[2]", prop_class: "Int16Property", detail: "-", array_index: 2, condition: 0, flags: 0x1 },
    GenField { handle: 34, name: "StructureColors[3]", prop_class: "Int16Property", detail: "-", array_index: 3, condition: 0, flags: 0x1 },
    GenField { handle: 35, name: "StructureColors[4]", prop_class: "Int16Property", detail: "-", array_index: 4, condition: 0, flags: 0x1 },
    GenField { handle: 36, name: "StructureColors[5]", prop_class: "Int16Property", detail: "-", array_index: 5, condition: 0, flags: 0x1 },
    GenField { handle: 37, name: "AttachedTo", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 38, name: "StructureID", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 39, name: "AttachedToDinoID1", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 40, name: "TribeGroupStructureRank", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 41, name: "BedID", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 42, name: "RuntimeMaxStructuresInRangeRadius", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 43, name: "PlaceUsingItemID.ItemID1", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 44, name: "PlaceUsingItemID.ItemID2", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 45, name: "bManualPlacementOnShip", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
];
const P_PRIMALTARGETABLEACTOR_NETUPDATEDHEALTH: &[GenParam] = &[
    GenParam { name: "NewHealth", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALTARGETABLEACTOR_PLAYDYINGGENERIC: &[GenParam] = &[
    GenParam { name: "KillingDamage", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "DamageEvent", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "InstigatingPawn", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "DamageCauser", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALTARGETABLEACTOR_PLAYDYINGPOINT: &[GenParam] = &[
    GenParam { name: "KillingDamage", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "DamageEvent", prop_class: "StructProperty", detail: "PointDamageEvent", sub_fields: &[] },
    GenParam { name: "InstigatingPawn", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "DamageCauser", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALTARGETABLEACTOR_PLAYDYINGRADIAL: &[GenParam] = &[
    GenParam { name: "KillingDamage", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "DamageEvent", prop_class: "StructProperty", detail: "RadialDamageEvent", sub_fields: &[] },
    GenParam { name: "InstigatingPawn", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "DamageCauser", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALTARGETABLEACTOR_PLAYHITEFFECTGENERIC: &[GenParam] = &[
    GenParam { name: "DamageTaken", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "DamageEvent", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "PawnInstigator", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "DamageCauser", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALTARGETABLEACTOR_PLAYHITEFFECTPOINT: &[GenParam] = &[
    GenParam { name: "DamageTaken", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "DamageEvent", prop_class: "StructProperty", detail: "PointDamageEvent", sub_fields: &[] },
    GenParam { name: "PawnInstigator", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "DamageCauser", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALTARGETABLEACTOR_PLAYHITEFFECTRADIAL: &[GenParam] = &[
    GenParam { name: "DamageTaken", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "DamageEvent", prop_class: "StructProperty", detail: "RadialDamageEvent", sub_fields: &[] },
    GenParam { name: "PawnInstigator", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "DamageCauser", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const RPCS_PRIMALTARGETABLEACTOR: &[GenRpc] = &[
    GenRpc { field_net_index: 31, name: "NetUpdatedHealth", flags: 0x00024cc0, params: P_PRIMALTARGETABLEACTOR_NETUPDATEDHEALTH },
    GenRpc { field_net_index: 32, name: "PlayDyingGeneric", flags: 0x00084cc0, params: P_PRIMALTARGETABLEACTOR_PLAYDYINGGENERIC },
    GenRpc { field_net_index: 33, name: "PlayDyingPoint", flags: 0x00084cc0, params: P_PRIMALTARGETABLEACTOR_PLAYDYINGPOINT },
    GenRpc { field_net_index: 34, name: "PlayDyingRadial", flags: 0x00084cc0, params: P_PRIMALTARGETABLEACTOR_PLAYDYINGRADIAL },
    GenRpc { field_net_index: 35, name: "PlayHitEffectGeneric", flags: 0x00084c40, params: P_PRIMALTARGETABLEACTOR_PLAYHITEFFECTGENERIC },
    GenRpc { field_net_index: 36, name: "PlayHitEffectPoint", flags: 0x00084c40, params: P_PRIMALTARGETABLEACTOR_PLAYHITEFFECTPOINT },
    GenRpc { field_net_index: 37, name: "PlayHitEffectRadial", flags: 0x00084c40, params: P_PRIMALTARGETABLEACTOR_PLAYHITEFFECTRADIAL },
];
const FIELDS_PRIMALTARGETABLEACTOR: &[GenField] = &[
    GenField { handle: 0, name: "bWithinPreventionVolume", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "MaxHealth", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "ReplicatedHealth", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const RPCS_PAWN: &[GenRpc] = &[];
const FIELDS_PAWN: &[GenField] = &[
    GenField { handle: 0, name: "Controller", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "PlayerState", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "RemoteViewPitch", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "TetherActor", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "TetherHeight", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "TetherRadius", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const P_CHARACTER_NETTELEPORTSUCCEEDED: &[GenParam] = &[
    GenParam { name: "ToLoc", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "ToRot", prop_class: "StructProperty", detail: "Rotator", sub_fields: &[] },
];
const RPCS_CHARACTER: &[GenRpc] = &[
    GenRpc { field_net_index: 37, name: "ClientCheatFly", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 38, name: "ClientCheatGhost", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 39, name: "ClientCheatWalk", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 42, name: "NetTeleportSucceeded", flags: 0x00824cc0, params: P_CHARACTER_NETTELEPORTSUCCEEDED },
];
const FIELDS_CHARACTER: &[GenField] = &[
    GenField { handle: 0, name: "bIsCrouched", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bIsProne", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "JumpMaxHoldTime", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "LastMovementDesiredRotation", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "ReplicatedBasedMovement", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "ReplicatedMovementMode", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "RepRootMotion", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const P_PRIMALCHARACTER_CLIENTORDEREDATTACKTARGET: &[GenParam] = &[
    GenParam { name: "attackTarget", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALCHARACTER_CLIENTORDEREDMOVETO: &[GenParam] = &[
    GenParam { name: "MoveToLoc", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
];
const P_PRIMALCHARACTER_CLIENTPLAYANIMATION: &[GenParam] = &[
    GenParam { name: "AnimMontage", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "PlayRate", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "StartSectionName", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bPlayOnOwner", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bForceTickPoseAndServerUpdateMesh", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALCHARACTER_CLIENTRAGDOLLUPDATE: &[GenParam] = &[
    GenParam { name: "BoneLocations", prop_class: "ArrayProperty", detail: "StructProperty(Vector_NetQuantize)", sub_fields: &[] },
    GenParam { name: "TargetRootRotation", prop_class: "StructProperty", detail: "Rotator_NetQuantize", sub_fields: &[] },
];
const P_PRIMALCHARACTER_CLIENTSTOPANIMATION: &[GenParam] = &[
    GenParam { name: "AnimMontage", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bStopOnOwner", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "BlendOutTime", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALCHARACTER_CLIENTSYNCANIMATION: &[GenParam] = &[
    GenParam { name: "AnimMontage", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "PlayRate", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ServerCurrentMontageTime", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bForceTickPoseAndServerUpdateMesh", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "BlendInTime", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "BlendOutTime", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALCHARACTER_DIDTELEPORT: &[GenParam] = &[
    GenParam { name: "NewLoc", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "newRot", prop_class: "StructProperty", detail: "Rotator", sub_fields: &[] },
    GenParam { name: "bDoCameraFade", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "CameraFadeColor", prop_class: "StructProperty", detail: "LinearColor", sub_fields: &[] },
];
const P_PRIMALCHARACTER_NETADDCHARACTERMOVEMENTIMPULSE: &[GenParam] = &[
    GenParam { name: "Impulse", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "bVelChange", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ImpulseExponent", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bSetNewMovementMode", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "NewMovementMode", prop_class: "ByteProperty", detail: "7:EMovementMode", sub_fields: &[] },
    GenParam { name: "bOverrideMaxImpulseZ", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALCHARACTER_NETFORCEUPDATEAIMEDCHARACTERS: &[GenParam] = &[
    GenParam { name: "StartLoc", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "EndLoc", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "IgnoreActor", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bForceUpdateIgnoreActor", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "TraceRadius", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALCHARACTER_NETPLAYSOUNDONCHARACTER: &[GenParam] = &[
    GenParam { name: "SoundToPlay", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bPlayOnOwner", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALCHARACTER_NETSETCHARACTERMOVEMENTVELOCITY: &[GenParam] = &[
    GenParam { name: "bSetNewVelocity", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "NewVelocity", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "bSetNewMovementMode", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "NewMovementMode", prop_class: "ByteProperty", detail: "7:EMovementMode", sub_fields: &[] },
];
const P_PRIMALCHARACTER_NETSETMOVEMENTMODESIMULATEDINTERNAL: &[GenParam] = &[
    GenParam { name: "NewMovementMode", prop_class: "ByteProperty", detail: "7:EMovementMode", sub_fields: &[] },
];
const P_PRIMALCHARACTER_NETUPDATETRIBENAME: &[GenParam] = &[
    GenParam { name: "NewTribeName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALCHARACTER_ONBEGINDRAG: &[GenParam] = &[
    GenParam { name: "Dragged", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "BoneIndex", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bWithGrapHook", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALCHARACTER_PLAYDYINGGENERIC: &[GenParam] = &[
    GenParam { name: "KillingDamage", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "DamageEvent", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "InstigatingPawn", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "DamageCauser", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALCHARACTER_PLAYDYINGPOINT: &[GenParam] = &[
    GenParam { name: "KillingDamage", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "DamageEvent", prop_class: "StructProperty", detail: "PointDamageEvent", sub_fields: &[] },
    GenParam { name: "InstigatingPawn", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "DamageCauser", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALCHARACTER_PLAYDYINGRADIAL: &[GenParam] = &[
    GenParam { name: "KillingDamage", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "DamageEvent", prop_class: "StructProperty", detail: "RadialDamageEvent", sub_fields: &[] },
    GenParam { name: "InstigatingPawn", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "DamageCauser", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALCHARACTER_PLAYHITEFFECTGENERIC: &[GenParam] = &[
    GenParam { name: "DamageTaken", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "DamageEvent", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "PawnInstigator", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "DamageCauser", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALCHARACTER_PLAYHITEFFECTPOINT: &[GenParam] = &[
    GenParam { name: "DamageTaken", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "DamageEvent", prop_class: "StructProperty", detail: "PointDamageEvent", sub_fields: &[] },
    GenParam { name: "PawnInstigator", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "DamageCauser", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALCHARACTER_PLAYHITEFFECTRADIAL: &[GenParam] = &[
    GenParam { name: "DamageTaken", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "DamageEvent", prop_class: "StructProperty", detail: "RadialDamageEvent", sub_fields: &[] },
    GenParam { name: "PawnInstigator", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "DamageCauser", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALCHARACTER_SERVERCALLATTACKTARGET: &[GenParam] = &[
    GenParam { name: "TheTarget", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALCHARACTER_SERVERCALLFOLLOWDISTANCECYCLEONE: &[GenParam] = &[
    GenParam { name: "ForDinoChar", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALCHARACTER_SERVERCALLFOLLOWONE: &[GenParam] = &[
    GenParam { name: "ForDinoChar", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALCHARACTER_SERVERCALLLANDFLYERONE: &[GenParam] = &[
    GenParam { name: "ForDinoChar", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALCHARACTER_SERVERCALLMOVETO: &[GenParam] = &[
    GenParam { name: "MoveToLoc", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
];
const P_PRIMALCHARACTER_SERVERCALLSTAYONE: &[GenParam] = &[
    GenParam { name: "ForDinoChar", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALCHARACTER_SERVERCAPTUREDERMIS: &[GenParam] = &[
    GenParam { name: "Target", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALCHARACTER_SERVERDINOORDER: &[GenParam] = &[
    GenParam { name: "aDino", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "OrderType", prop_class: "ByteProperty", detail: "12:EDinoTamedOrder", sub_fields: &[] },
    GenParam { name: "Target", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALCHARACTER_SERVERSETRUNNING: &[GenParam] = &[
    GenParam { name: "bNewRunning", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const RPCS_PRIMALCHARACTER: &[GenRpc] = &[
    GenRpc { field_net_index: 60, name: "ClientDidPoop", flags: 0x05020cc0, params: &[] },
    GenRpc { field_net_index: 61, name: "ClientEndRagdollUpdate", flags: 0x00084cc0, params: &[] },
    GenRpc { field_net_index: 62, name: "ClientFailedPoop", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 63, name: "ClientNotifyLevelUp", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 64, name: "ClientOrderedAttackTarget", flags: 0x05020cc0, params: P_PRIMALCHARACTER_CLIENTORDEREDATTACKTARGET },
    GenRpc { field_net_index: 65, name: "ClientOrderedMoveTo", flags: 0x01820cc0, params: P_PRIMALCHARACTER_CLIENTORDEREDMOVETO },
    GenRpc { field_net_index: 66, name: "ClientPlayAnimation", flags: 0x00084cc0, params: P_PRIMALCHARACTER_CLIENTPLAYANIMATION },
    GenRpc { field_net_index: 67, name: "ClientRagdollUpdate", flags: 0x00084cc0, params: P_PRIMALCHARACTER_CLIENTRAGDOLLUPDATE },
    GenRpc { field_net_index: 68, name: "ClientStopAnimation", flags: 0x00084cc0, params: P_PRIMALCHARACTER_CLIENTSTOPANIMATION },
    GenRpc { field_net_index: 69, name: "ClientSyncAnimation", flags: 0x00084cc0, params: P_PRIMALCHARACTER_CLIENTSYNCANIMATION },
    GenRpc { field_net_index: 73, name: "DeathHarvestingFadeOut", flags: 0x00024cc0, params: &[] },
    GenRpc { field_net_index: 74, name: "DidTeleport", flags: 0x00824cc0, params: P_PRIMALCHARACTER_DIDTELEPORT },
    GenRpc { field_net_index: 77, name: "LocalUnpossessed", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 79, name: "NetAddCharacterMovementImpulse", flags: 0x01820cc0, params: P_PRIMALCHARACTER_NETADDCHARACTERMOVEMENTIMPULSE },
    GenRpc { field_net_index: 80, name: "NetDidLand", flags: 0x00024c40, params: &[] },
    GenRpc { field_net_index: 82, name: "NetForceUpdateAimedCharacters", flags: 0x04824cc0, params: P_PRIMALCHARACTER_NETFORCEUPDATEAIMEDCHARACTERS },
    GenRpc { field_net_index: 83, name: "NetOnJumped", flags: 0x00024cc0, params: &[] },
    GenRpc { field_net_index: 84, name: "NetPlaySoundOnCharacter", flags: 0x04024cc0, params: P_PRIMALCHARACTER_NETPLAYSOUNDONCHARACTER },
    GenRpc { field_net_index: 85, name: "NetSetCharacterMovementVelocity", flags: 0x01820cc0, params: P_PRIMALCHARACTER_NETSETCHARACTERMOVEMENTVELOCITY },
    GenRpc { field_net_index: 86, name: "NetSetMovementModeSimulatedInternal", flags: 0x00024cc0, params: P_PRIMALCHARACTER_NETSETMOVEMENTMODESIMULATEDINTERNAL },
    GenRpc { field_net_index: 87, name: "NetStopAllAnimMontage", flags: 0x00024cc0, params: &[] },
    GenRpc { field_net_index: 88, name: "NetUpdateTribeName", flags: 0x00024cc0, params: P_PRIMALCHARACTER_NETUPDATETRIBENAME },
    GenRpc { field_net_index: 89, name: "OnBeginDrag", flags: 0x04024cc0, params: P_PRIMALCHARACTER_ONBEGINDRAG },
    GenRpc { field_net_index: 90, name: "OnEndDrag", flags: 0x00024cc0, params: &[] },
    GenRpc { field_net_index: 92, name: "PlayDyingGeneric", flags: 0x00084cc0, params: P_PRIMALCHARACTER_PLAYDYINGGENERIC },
    GenRpc { field_net_index: 93, name: "PlayDyingPoint", flags: 0x00084cc0, params: P_PRIMALCHARACTER_PLAYDYINGPOINT },
    GenRpc { field_net_index: 94, name: "PlayDyingRadial", flags: 0x00084cc0, params: P_PRIMALCHARACTER_PLAYDYINGRADIAL },
    GenRpc { field_net_index: 95, name: "PlayHitEffectGeneric", flags: 0x00084cc0, params: P_PRIMALCHARACTER_PLAYHITEFFECTGENERIC },
    GenRpc { field_net_index: 96, name: "PlayHitEffectPoint", flags: 0x00084cc0, params: P_PRIMALCHARACTER_PLAYHITEFFECTPOINT },
    GenRpc { field_net_index: 97, name: "PlayHitEffectRadial", flags: 0x00084cc0, params: P_PRIMALCHARACTER_PLAYHITEFFECTRADIAL },
    GenRpc { field_net_index: 104, name: "ServerCallAggressive", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 105, name: "ServerCallAttackTarget", flags: 0x00220cc0, params: P_PRIMALCHARACTER_SERVERCALLATTACKTARGET },
    GenRpc { field_net_index: 106, name: "ServerCallFollow", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 107, name: "ServerCallFollowDistanceCycleOne", flags: 0x00220cc0, params: P_PRIMALCHARACTER_SERVERCALLFOLLOWDISTANCECYCLEONE },
    GenRpc { field_net_index: 108, name: "ServerCallFollowOne", flags: 0x00220cc0, params: P_PRIMALCHARACTER_SERVERCALLFOLLOWONE },
    GenRpc { field_net_index: 109, name: "ServerCallLandFlyerOne", flags: 0x00220cc0, params: P_PRIMALCHARACTER_SERVERCALLLANDFLYERONE },
    GenRpc { field_net_index: 110, name: "ServerCallMoveTo", flags: 0x00a20cc0, params: P_PRIMALCHARACTER_SERVERCALLMOVETO },
    GenRpc { field_net_index: 111, name: "ServerCallNeutral", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 112, name: "ServerCallPassive", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 113, name: "ServerCallPassiveFlee", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 114, name: "ServerCallSetAggressive", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 115, name: "ServerCallStay", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 116, name: "ServerCallStayOne", flags: 0x00220cc0, params: P_PRIMALCHARACTER_SERVERCALLSTAYONE },
    GenRpc { field_net_index: 117, name: "ServerCaptureDermis", flags: 0x04220cc0, params: P_PRIMALCHARACTER_SERVERCAPTUREDERMIS },
    GenRpc { field_net_index: 118, name: "ServerDinoOrder", flags: 0x00220cc0, params: P_PRIMALCHARACTER_SERVERDINOORDER },
    GenRpc { field_net_index: 119, name: "ServerGiveDefaultWeapon", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 120, name: "ServerRequestDrag", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 121, name: "ServerSetRunning", flags: 0x00280cc0, params: P_PRIMALCHARACTER_SERVERSETRUNNING },
    GenRpc { field_net_index: 123, name: "ServerTryPoop", flags: 0x04220cc0, params: &[] },
];
const FIELDS_PRIMALCHARACTER: &[GenField] = &[
    GenField { handle: 0, name: "bCanIgnoreWater", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bHasDynamicBase", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bIsAtMaxInventoryItems", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bIsBeingDragged", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bIsDead", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bIsDragging", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bIsDraggingWithGrapHook", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bIsImmobilized", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bIsSleeping", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bReadyToPoop", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bRemoteRunning", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bSleepingDisableRagdoll", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bUnderwaterWalkingEnabled", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bUnderwaterWalkingToggledOn", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "CorpseDestructionTime", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "CurrentWaterPressureAcclimation", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "CurrentWaterPressureZone", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "DraggedCharacter", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "DraggingCharacter", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "MountedDino", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "NetDynamicMusicSound", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "PaintingComponent", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "ReplicatedCurrentHealth", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "ReplicatedCurrentTorpor", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "ReplicatedMaxHealth", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "ReplicatedMaxTorpor", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "ReplicatedRagdollPositions", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "ReplicatedRagdollRotations", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "ServerTargetCarriedYaw", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "TribeGroupInventoryRank", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "TribeName", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const P_PRIMALDINOCHARACTER_ADDEDIMPRINTINGQUALITY: &[GenParam] = &[
    GenParam { name: "amount", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALDINOCHARACTER_CLIENTSTARTLANDING: &[GenParam] = &[
    GenParam { name: "landingLoc", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
];
const P_PRIMALDINOCHARACTER_COPYSETTINGSTOOTHERDINO: &[GenParam] = &[
    GenParam { name: "ForPC", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "FromDino", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "OtherDino", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "SettingTypeUseIndex", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALDINOCHARACTER_DINOFIREPROJECTILEEX: &[GenParam] = &[
    GenParam { name: "ProjectileClass", prop_class: "ClassProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Origin", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "ShootDir", prop_class: "StructProperty", detail: "Vector_NetQuantizeNormal", sub_fields: &[] },
    GenParam { name: "bScaleProjDamageByDinoDamage", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bAddDinoVelocityToProjectile", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "OverrideInitialSpeed", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "OverrideMaxSpeed", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ExtraDirectDamageMultiplier", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ExtraExplosionDamageMultiplier", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "spawnOnOwningClient", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALDINOCHARACTER_FIREMULTIPLEPROJECTILES: &[GenParam] = &[
    GenParam { name: "Locations", prop_class: "ArrayProperty", detail: "StructProperty(Vector)", sub_fields: &[] },
    GenParam { name: "Directions", prop_class: "ArrayProperty", detail: "StructProperty(Vector)", sub_fields: &[] },
    GenParam { name: "bScaleProjectileDamageByDinoDamage", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALDINOCHARACTER_FIREMULTIPLEPROJECTILESEX: &[GenParam] = &[
    GenParam { name: "ProjectileClass", prop_class: "ClassProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Locations", prop_class: "ArrayProperty", detail: "StructProperty(Vector)", sub_fields: &[] },
    GenParam { name: "Directions", prop_class: "ArrayProperty", detail: "StructProperty(Vector)", sub_fields: &[] },
    GenParam { name: "bAddPawnVelocityToProjectile", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bScaleProjDamageByDinoDamage", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "HomingTarget", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "HomingTargetOffset", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "OverrideInitialSpeed", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALDINOCHARACTER_FIREPROJECTILE: &[GenParam] = &[
    GenParam { name: "Origin", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "ShootDir", prop_class: "StructProperty", detail: "Vector_NetQuantizeNormal", sub_fields: &[] },
    GenParam { name: "bScaleProjDamageByDinoDamage", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALDINOCHARACTER_FORCEUPDATECOLORSETS: &[GenParam] = &[
    GenParam { name: "ColorRegion", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ColorSet", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALDINOCHARACTER_MULTI_ONCRYO: &[GenParam] = &[
    GenParam { name: "ForPC", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALDINOCHARACTER_MULTICASTSETMOVEMENTSPEEDVARIABLES: &[GenParam] = &[
    GenParam { name: "maxWalkSpeed", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "runningSpeedMult", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALDINOCHARACTER_MULTICASTUPDATEALLCOLORSETS: &[GenParam] = &[
    GenParam { name: "Color0", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Color1", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Color2", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Color3", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Color4", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Color5", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALDINOCHARACTER_NETUPDATEDINONAMESTRINGS: &[GenParam] = &[
    GenParam { name: "NewTamerString", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "NewTamedName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALDINOCHARACTER_NETUPDATEDINOOWNERDATA: &[GenParam] = &[
    GenParam { name: "NewOwningPlayerName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "NewOwningPlayerID", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALDINOCHARACTER_SERVERCLEARRIDER: &[GenParam] = &[
    GenParam { name: "OverrideUnboardDirection", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALDINOCHARACTER_SERVERREQUESTATTACK: &[GenParam] = &[
    GenParam { name: "AttackIndex", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALDINOCHARACTER_SERVERREQUESTBRAKING: &[GenParam] = &[
    GenParam { name: "bWantsToBrake", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALDINOCHARACTER_SERVERSETRIDERMOUNTEDWEAPONROTATION: &[GenParam] = &[
    GenParam { name: "InVal", prop_class: "StructProperty", detail: "Rotator", sub_fields: &[] },
];
const P_PRIMALDINOCHARACTER_SERVERTOCLIENTSPLAYATTACKANIMATION: &[GenParam] = &[
    GenParam { name: "AttackinfoIndex", prop_class: "Int8Property", detail: "-", sub_fields: &[] },
    GenParam { name: "animationIndex", prop_class: "Int8Property", detail: "-", sub_fields: &[] },
    GenParam { name: "InPlayRate", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "StartSectionName", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bForceTickPoseAndServerUpdateMesh", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bForceTickPoseOnServer", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "MyTarget", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALDINOCHARACTER_SERVERUPDATEATTACKTARGETS: &[GenParam] = &[
    GenParam { name: "attackTarget", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "AttackLocation", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
];
const P_PRIMALDINOCHARACTER_UPDATEBABYCUDDLING: &[GenParam] = &[
    GenParam { name: "NewBabyNextCuddleTime", prop_class: "DoubleProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "NewBabyCuddleType", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "NewBabyCuddleFood", prop_class: "ClassProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALDINOCHARACTER_UPDATEIMPRINTINGDETAILS: &[GenParam] = &[
    GenParam { name: "NewImprinterName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "NewImprinterPlayerDataID", prop_class: "UInt64Property", detail: "-", sub_fields: &[] },
];
const P_PRIMALDINOCHARACTER_UPDATEIMPRINTINGQUALITY: &[GenParam] = &[
    GenParam { name: "NewImprintingQuality", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALDINOCHARACTER_UPDATETRIBEGROUPRANKS: &[GenParam] = &[
    GenParam { name: "NewTribeGroupPetOrderingRank", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "NewTribeGroupPetRidingRank", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
];
const RPCS_PRIMALDINOCHARACTER: &[GenRpc] = &[
    GenRpc { field_net_index: 126, name: "AddedImprintingQuality", flags: 0x00024cc0, params: P_PRIMALDINOCHARACTER_ADDEDIMPRINTINGQUALITY },
    GenRpc { field_net_index: 170, name: "ClientInterruptLanding", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 171, name: "ClientShouldNotifyLanded", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 172, name: "ClientStartLanding", flags: 0x01820cc0, params: P_PRIMALDINOCHARACTER_CLIENTSTARTLANDING },
    GenRpc { field_net_index: 174, name: "CopySettingsToOtherDino", flags: 0x00024cc0, params: P_PRIMALDINOCHARACTER_COPYSETTINGSTOOTHERDINO },
    GenRpc { field_net_index: 178, name: "DinoFireProjectileEx", flags: 0x04824cc0, params: P_PRIMALDINOCHARACTER_DINOFIREPROJECTILEEX },
    GenRpc { field_net_index: 181, name: "DoNeuter", flags: 0x00024cc0, params: &[] },
    GenRpc { field_net_index: 182, name: "FedWakingTameDino", flags: 0x04024cc0, params: &[] },
    GenRpc { field_net_index: 183, name: "FireMultipleProjectiles", flags: 0x04024cc0, params: P_PRIMALDINOCHARACTER_FIREMULTIPLEPROJECTILES },
    GenRpc { field_net_index: 184, name: "FireMultipleProjectilesEx", flags: 0x04824cc0, params: P_PRIMALDINOCHARACTER_FIREMULTIPLEPROJECTILESEX },
    GenRpc { field_net_index: 185, name: "FireProjectile", flags: 0x04824cc0, params: P_PRIMALDINOCHARACTER_FIREPROJECTILE },
    GenRpc { field_net_index: 187, name: "ForceUpdateColorSets", flags: 0x04024cc0, params: P_PRIMALDINOCHARACTER_FORCEUPDATECOLORSETS },
    GenRpc { field_net_index: 196, name: "Multi_OnCryo", flags: 0x00024cc0, params: P_PRIMALDINOCHARACTER_MULTI_ONCRYO },
    GenRpc { field_net_index: 197, name: "MulticastSetMovementSpeedVariables", flags: 0x00024cc0, params: P_PRIMALDINOCHARACTER_MULTICASTSETMOVEMENTSPEEDVARIABLES },
    GenRpc { field_net_index: 198, name: "MulticastUpdateAllColorSets", flags: 0x00024cc0, params: P_PRIMALDINOCHARACTER_MULTICASTUPDATEALLCOLORSETS },
    GenRpc { field_net_index: 200, name: "NetUpdateDinoNameStrings", flags: 0x04024cc0, params: P_PRIMALDINOCHARACTER_NETUPDATEDINONAMESTRINGS },
    GenRpc { field_net_index: 201, name: "NetUpdateDinoOwnerData", flags: 0x04024cc0, params: P_PRIMALDINOCHARACTER_NETUPDATEDINOOWNERDATA },
    GenRpc { field_net_index: 204, name: "NotifyClientsEmbryoTerminated", flags: 0x04024cc0, params: &[] },
    GenRpc { field_net_index: 208, name: "PlayHardEndChargingShake", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 214, name: "ServerClearRider", flags: 0x00220cc0, params: P_PRIMALDINOCHARACTER_SERVERCLEARRIDER },
    GenRpc { field_net_index: 215, name: "ServerFinishedLanding", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 216, name: "ServerInterruptLanding", flags: 0x04220cc0, params: &[] },
    GenRpc { field_net_index: 217, name: "ServerRequestAttack", flags: 0x04220cc0, params: P_PRIMALDINOCHARACTER_SERVERREQUESTATTACK },
    GenRpc { field_net_index: 218, name: "ServerRequestBraking", flags: 0x00220cc0, params: P_PRIMALDINOCHARACTER_SERVERREQUESTBRAKING },
    GenRpc { field_net_index: 219, name: "ServerRequestToggleFlight", flags: 0x04220cc0, params: &[] },
    GenRpc { field_net_index: 220, name: "ServerRequestWaterSurfaceJump", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 221, name: "ServerSetRiderMountedWeaponRotation", flags: 0x00a20cc0, params: P_PRIMALDINOCHARACTER_SERVERSETRIDERMOUNTEDWEAPONROTATION },
    GenRpc { field_net_index: 222, name: "ServerToClientsPlayAttackAnimation", flags: 0x00024cc0, params: P_PRIMALDINOCHARACTER_SERVERTOCLIENTSPLAYATTACKANIMATION },
    GenRpc { field_net_index: 223, name: "ServerToggleCharging", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 224, name: "ServerUpdateAttackTargets", flags: 0x00a20cc0, params: P_PRIMALDINOCHARACTER_SERVERUPDATEATTACKTARGETS },
    GenRpc { field_net_index: 236, name: "UpdateBabyCuddling", flags: 0x04024cc0, params: P_PRIMALDINOCHARACTER_UPDATEBABYCUDDLING },
    GenRpc { field_net_index: 237, name: "UpdateImprintingDetails", flags: 0x00024cc0, params: P_PRIMALDINOCHARACTER_UPDATEIMPRINTINGDETAILS },
    GenRpc { field_net_index: 238, name: "UpdateImprintingQuality", flags: 0x04024cc0, params: P_PRIMALDINOCHARACTER_UPDATEIMPRINTINGQUALITY },
    GenRpc { field_net_index: 239, name: "UpdateTribeGroupRanks", flags: 0x00024cc0, params: P_PRIMALDINOCHARACTER_UPDATETRIBEGROUPRANKS },
];
const FIELDS_PRIMALDINOCHARACTER: &[GenField] = &[
    GenField { handle: 1, name: "bHidden", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 2, name: "bTearOff", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 3, name: "bReplicateMovement", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 4, name: "RemoteRole", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x3 },
    GenField { handle: 5, name: "Owner", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 6, name: "ReplicatedMovement", prop_class: "StructProperty", detail: "RepMovement", array_index: 0, condition: 6, flags: 0x3 },
    GenField { handle: 7, name: "AttachmentReplication.AttachParent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 8, name: "AttachmentReplication.LocationOffset", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 9, name: "AttachmentReplication.RelativeScale3D", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 10, name: "AttachmentReplication.RotationOffset", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 11, name: "AttachmentReplication.AttachSocket", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 12, name: "AttachmentReplication.AttachComponent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 13, name: "Role", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 14, name: "bCanBeDamaged", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 15, name: "TargetingTeam", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 16, name: "Instigator", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 17, name: "PlayerState", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 18, name: "RemoteViewPitch", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 3, flags: 0x3 },
    GenField { handle: 19, name: "Controller", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 20, name: "TetherActor", prop_class: "WeakObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 21, name: "TetherRadius", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 22, name: "TetherHeight", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 23, name: "ReplicatedBasedMovement.MovementBase", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 24, name: "ReplicatedBasedMovement.BoneName", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 25, name: "ReplicatedBasedMovement.Location", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 26, name: "ReplicatedBasedMovement.Rotation", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 27, name: "ReplicatedBasedMovement.bServerHasBaseComponent", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 28, name: "ReplicatedBasedMovement.bRelativeRotation", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 29, name: "ReplicatedBasedMovement.bServerHasVelocity", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 30, name: "ReplicatedMovementMode", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 31, name: "bIsProne", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 32, name: "bIsCrouched", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 33, name: "JumpMaxHoldTime", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 34, name: "LastMovementDesiredRotation", prop_class: "StructProperty", detail: "Rotator_NetQuantizeSmartPitch", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 35, name: "RepRootMotion.AnimMontage", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 36, name: "RepRootMotion.Position", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 37, name: "RepRootMotion.Location", prop_class: "StructProperty", detail: "Vector_NetQuantize10", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 38, name: "RepRootMotion.Rotation", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 39, name: "RepRootMotion.MovementBase", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 40, name: "RepRootMotion.MovementBaseBoneName", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 41, name: "RepRootMotion.bRelativePosition", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 42, name: "RepRootMotion.bRelativeRotation", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 43, name: "TribeName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 44, name: "DraggedCharacter", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 45, name: "DraggingCharacter", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 46, name: "bIsBeingDragged", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 47, name: "bIsDragging", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 48, name: "bIsDraggingWithGrapHook", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 49, name: "bIsSleeping", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 50, name: "bRemoteRunning", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 51, name: "bCanIgnoreWater", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 52, name: "bIsDead", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 53, name: "bIsImmobilized", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 54, name: "bHasDynamicBase", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 55, name: "bReadyToPoop", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 56, name: "bIsAtMaxInventoryItems", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 57, name: "ReplicatedCurrentHealth", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 58, name: "ReplicatedMaxHealth", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 59, name: "ReplicatedCurrentTorpor", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 60, name: "ReplicatedMaxTorpor", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 61, name: "bSleepingDisableRagdoll", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 62, name: "ServerTargetCarriedYaw", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 63, name: "NetDynamicMusicSound", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 64, name: "MountedDino", prop_class: "WeakObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 65, name: "ReplicatedRagdollPositions", prop_class: "ArrayProperty", detail: "StructProperty(Vector_NetQuantize)", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 66, name: "ReplicatedRagdollRotations", prop_class: "ArrayProperty", detail: "StructProperty(Rotator_NetQuantize)", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 67, name: "CorpseDestructionTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 68, name: "PaintingComponent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 69, name: "TribeGroupInventoryRank", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 70, name: "bUnderwaterWalkingToggledOn", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 71, name: "bUnderwaterWalkingEnabled", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 72, name: "CurrentWaterPressureAcclimation", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 73, name: "CurrentWaterPressureZone", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 74, name: "TamerString", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 75, name: "TamedName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 76, name: "Rider", prop_class: "WeakObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 77, name: "SaddleItemClass", prop_class: "ClassProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 78, name: "CarriedCharacter", prop_class: "WeakObjectProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 79, name: "PassengerPerSeat", prop_class: "ArrayProperty", detail: "WeakObjectProperty", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 80, name: "bIsFlying", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 81, name: "bIsWakingTame", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 82, name: "bIsCharging", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 83, name: "bCheatForceTameRide", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 84, name: "bIsFemale", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 85, name: "bEnableTamedMating", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 86, name: "bCollectVictimItems", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 87, name: "bEnableTamedWandering", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 88, name: "bTamingHasFood", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 89, name: "bReachedMaxStructures", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 90, name: "bIsRepairing", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 91, name: "bIsBaby", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 92, name: "bBonesHidden", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 93, name: "bEggBoosted", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 94, name: "bIsHeldJumpSlowFalling", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 95, name: "bIsNursing", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 96, name: "bIsImprinting", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 97, name: "BabyGestationProgress", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 98, name: "BabyAge", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 99, name: "ColorSetIndices", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 100, name: "ColorSetIndices[1]", prop_class: "ByteProperty", detail: "-", array_index: 1, condition: 0, flags: 0x2 },
    GenField { handle: 101, name: "ColorSetIndices[2]", prop_class: "ByteProperty", detail: "-", array_index: 2, condition: 0, flags: 0x2 },
    GenField { handle: 102, name: "ColorSetIndices[3]", prop_class: "ByteProperty", detail: "-", array_index: 3, condition: 0, flags: 0x2 },
    GenField { handle: 103, name: "ColorSetIndices[4]", prop_class: "ByteProperty", detail: "-", array_index: 4, condition: 0, flags: 0x2 },
    GenField { handle: 104, name: "ColorSetIndices[5]", prop_class: "ByteProperty", detail: "-", array_index: 5, condition: 0, flags: 0x2 },
    GenField { handle: 105, name: "Target", prop_class: "WeakObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 106, name: "TamedFollowTarget", prop_class: "WeakObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 107, name: "TamedLandTarget", prop_class: "WeakObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 108, name: "RequiredTameAffinity", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 109, name: "TamedAITargetingRange", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 110, name: "CurrentTameAffinity", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 111, name: "TameIneffectivenessModifier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 112, name: "TamingTeamID", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 113, name: "OwningPlayerID", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 114, name: "OwningPlayerName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 115, name: "DinoID1", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 116, name: "DinoID2", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 117, name: "TamedAggressionLevel", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 118, name: "LastInAllyRangeTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 119, name: "AttackMyTargetForPlayerController", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 120, name: "SaddleStruct.Saddle", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 121, name: "SaddleStruct.SkeletalMesh", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 122, name: "SaddleStruct.ItemID1", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 123, name: "SaddleStruct.ItemID2", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 124, name: "SaddleStruct.bJustRemoved", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 125, name: "RiderSocketName", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 126, name: "NextAllowedMatingTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 127, name: "MatingProgress", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 128, name: "LastMatingNotificationTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 129, name: "MatingWithDino", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 130, name: "GangCount", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 131, name: "WildRandomScale", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 132, name: "bAllowPublicSeating", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 133, name: "TribeGroupPetOrderingRank", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 134, name: "TribeGroupPetRidingRank", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 135, name: "FollowStoppingDistance", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 136, name: "ImprinterName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 137, name: "ImprinterPlayerDataID", prop_class: "UInt64Property", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 138, name: "BabyNextCuddleTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 139, name: "BabyCuddleType", prop_class: "ByteProperty", detail: "5:EBabyCuddleType", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 140, name: "BabyCuddleFood", prop_class: "ClassProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 141, name: "bTamedAIAllowSpecialAttacks", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 142, name: "bIgnoreAllWhistles", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 143, name: "bNeutered", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 144, name: "bDisableHarvesting", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 145, name: "bIsCloneDino", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 146, name: "bIsInTurretMode", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 147, name: "bIgnoreAllyLook", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 148, name: "bOnlyTargetConscious", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 149, name: "bPassiveFlee", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 150, name: "bIsLatched", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 151, name: "bIsLatchedDownward", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 152, name: "bIsLatching", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 153, name: "bRotateToFaceLatchingObject", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 154, name: "bIsTemporaryMissionDino", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 155, name: "bIsHordeDino", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 156, name: "bForcePreventInventoryAccess", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 157, name: "LastMovementDesiredRotation_MountedWeaponry", prop_class: "StructProperty", detail: "Rotator_NetQuantizeSmartPitch", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 158, name: "DinoDownloadedAtTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 159, name: "UploadedFromServerName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 160, name: "UploadEarliestValidTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 161, name: "CustomReplicatedData", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 162, name: "NextAllowedBedUseTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 163, name: "MutagenApplied", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 164, name: "bForceDisableClientGravitySim", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 165, name: "bHasPlayerController", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
];
const P_SHOOTERCHARACTER_ATTACHTOLADDER: &[GenParam] = &[
    GenParam { name: "Parent", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERCHARACTER_CLIENTINVITETOALLIANCE: &[GenParam] = &[
    GenParam { name: "RequestingTeam", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "AllianceID", prop_class: "UInt32Property", detail: "-", sub_fields: &[] },
    GenParam { name: "AllianceName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "InviteeName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERCHARACTER_CLIENTNOTIFYTRIBEREQUEST: &[GenParam] = &[
    GenParam { name: "RequestTribeName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "PlayerCharacter", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERCHARACTER_CLIENTPLAYHARVESTANIM: &[GenParam] = &[
    GenParam { name: "bOnlyIfDefaultWeapon", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bClientRequestNextWeaponID", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERCHARACTER_CLIENTRECEIVENEXTWEAPONID: &[GenParam] = &[
    GenParam { name: "theItemID", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
];
const P_SHOOTERCHARACTER_CLIENTSETEXPECTEDBASE: &[GenParam] = &[
    GenParam { name: "BaseID", prop_class: "UInt32Property", detail: "-", sub_fields: &[] },
];
const P_SHOOTERCHARACTER_CLIENTSSPAWNHEXAGONVFX: &[GenParam] = &[
    GenParam { name: "NumHexagons", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "OverrideCollectSFXVolume", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "OverrideVfxSpawnLoc", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "OverrideHexagonVFXActorCount", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "VFXImmediatelyAttracts", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERCHARACTER_CLIENTUPDATETRANSPONDERSINFO: &[GenParam] = &[
    GenParam { name: "TranspondersInfo", prop_class: "ArrayProperty", detail: "StructProperty(TransponderInfo)", sub_fields: &[] },
    GenParam { name: "bNewData", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERCHARACTER_GAMESTATEHANDLEEVENT: &[GenParam] = &[
    GenParam { name: "NameParam", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "VecParam", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
];
const P_SHOOTERCHARACTER_NETSETFACIALHAIRPERCENT: &[GenParam] = &[
    GenParam { name: "thePercent", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "newFacialHairIndex", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERCHARACTER_NETSETHEADHAIRPERCENT: &[GenParam] = &[
    GenParam { name: "thePercent", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "newHeadHairIndex", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERCHARACTER_NETSETOVERRIDEFACIALHAIRCOLOR: &[GenParam] = &[
    GenParam { name: "HairColor", prop_class: "StructProperty", detail: "LinearColor", sub_fields: &[] },
];
const P_SHOOTERCHARACTER_NETSETOVERRIDEHEADHAIRCOLOR: &[GenParam] = &[
    GenParam { name: "HairColor", prop_class: "StructProperty", detail: "LinearColor", sub_fields: &[] },
];
const P_SHOOTERCHARACTER_NETSIMULATEDFORCEUPDATEAIMEDACTORS: &[GenParam] = &[
    GenParam { name: "OverrideMaxDistance", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERCHARACTER_PLAYEMOTEANIMATION: &[GenParam] = &[
    GenParam { name: "EmoteIndex", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERCHARACTER_RENAMEPLAYER: &[GenParam] = &[
    GenParam { name: "NewName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERCHARACTER_SERVERCLEARSWITCHINGWEAPON: &[GenParam] = &[
    GenParam { name: "bOnlyIfDefaultWeapon", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bClientRequestNextWeaponID", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERCHARACTER_SERVERDETACHGRAPHOOKCABLE: &[GenParam] = &[
    GenParam { name: "bDoUpwardsJump", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "UpwardsJumpYaw", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERCHARACTER_SERVERFIREBALLISTAPROJECTILE: &[GenParam] = &[
    GenParam { name: "Origin", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "ShootDir", prop_class: "StructProperty", detail: "Vector_NetQuantizeNormal", sub_fields: &[] },
];
const P_SHOOTERCHARACTER_SERVERNETENDCLIMBINGLADDER: &[GenParam] = &[
    GenParam { name: "bIsClimbOver", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ClimbOverLoc", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "RightDir", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERCHARACTER_SERVERNOTIFYBALLISTASHOT: &[GenParam] = &[
    GenParam { name: "Impact", prop_class: "StructProperty", detail: "HitResult", sub_fields: &[] },
    GenParam { name: "ShootDir", prop_class: "StructProperty", detail: "Vector_NetQuantizeNormal", sub_fields: &[] },
];
const P_SHOOTERCHARACTER_SERVERPREPAREMOUNTEDDINOFORLAUNCH: &[GenParam] = &[
    GenParam { name: "viewLoc", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "viewDir", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
];
const P_SHOOTERCHARACTER_SERVERRELEASEGRAPHOOKCABLE: &[GenParam] = &[
    GenParam { name: "bReleasing", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERCHARACTER_SERVERREQUESTHEXAGONTRADE: &[GenParam] = &[
    GenParam { name: "RequestedTradableItemIndex", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Quantity", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERCHARACTER_SERVERSEATINGSTRUCTUREACTION: &[GenParam] = &[
    GenParam { name: "ActionNumber", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERCHARACTER_SERVERSETBALLISTANEWROTATION: &[GenParam] = &[
    GenParam { name: "Pitch", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Yaw", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERCHARACTER_SERVERSETBALLISTATARGETING: &[GenParam] = &[
    GenParam { name: "StartTargeting", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERCHARACTER_SERVERSETISVOICEACTIVE: &[GenParam] = &[
    GenParam { name: "IsActive", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERCHARACTER_SERVERSETTARGETING: &[GenParam] = &[
    GenParam { name: "bNewTargeting", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERCHARACTER_SERVERSETVIEWINGINVENTORY: &[GenParam] = &[
    GenParam { name: "bIsViewing", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERCHARACTER_SERVERSTARTSURFACECAMERAFORPASSENGER: &[GenParam] = &[
    GenParam { name: "Yaw", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Pitch", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Roll", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bShouldInvertInput", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERCHARACTER_SERVERUPDATECURRENTVOICEMODEASUINT32: &[GenParam] = &[
    GenParam { name: "newValue", prop_class: "UInt32Property", detail: "-", sub_fields: &[] },
];
const P_SHOOTERCHARACTER_SETCARRIEDPITCHYAW: &[GenParam] = &[
    GenParam { name: "NewCarriedPitch", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "NewCarriedYaw", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERCHARACTER_SYNCGRAPHOOKDISTANCE: &[GenParam] = &[
    GenParam { name: "Distance", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
];
const RPCS_SHOOTERCHARACTER: &[GenRpc] = &[
    GenRpc { field_net_index: 126, name: "AttachToLadder", flags: 0x00024cc0, params: P_SHOOTERCHARACTER_ATTACHTOLADDER },
    GenRpc { field_net_index: 142, name: "ClientClearTribeRequest", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 143, name: "ClientInviteToAlliance", flags: 0x01020cc0, params: P_SHOOTERCHARACTER_CLIENTINVITETOALLIANCE },
    GenRpc { field_net_index: 144, name: "ClientNetEndClimbingLadder", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 145, name: "ClientNotifyTribeRequest", flags: 0x01020cc0, params: P_SHOOTERCHARACTER_CLIENTNOTIFYTRIBEREQUEST },
    GenRpc { field_net_index: 146, name: "ClientPlayHarvestAnim", flags: 0x01020cc0, params: P_SHOOTERCHARACTER_CLIENTPLAYHARVESTANIM },
    GenRpc { field_net_index: 147, name: "ClientReceiveNextWeaponID", flags: 0x01020cc0, params: P_SHOOTERCHARACTER_CLIENTRECEIVENEXTWEAPONID },
    GenRpc { field_net_index: 148, name: "ClientSetExpectedBase", flags: 0x01020cc0, params: P_SHOOTERCHARACTER_CLIENTSETEXPECTEDBASE },
    GenRpc { field_net_index: 149, name: "ClientsSpawnHexagonVFX", flags: 0x04824cc0, params: P_SHOOTERCHARACTER_CLIENTSSPAWNHEXAGONVFX },
    GenRpc { field_net_index: 150, name: "ClientUpdateTranspondersInfo", flags: 0x01020cc0, params: P_SHOOTERCHARACTER_CLIENTUPDATETRANSPONDERSINFO },
    GenRpc { field_net_index: 153, name: "DetachFromLadder", flags: 0x00024cc0, params: &[] },
    GenRpc { field_net_index: 154, name: "DetachGrapHookCable", flags: 0x00024cc0, params: &[] },
    GenRpc { field_net_index: 156, name: "GameStateHandleEvent", flags: 0x00824cc0, params: P_SHOOTERCHARACTER_GAMESTATEHANDLEEVENT },
    GenRpc { field_net_index: 161, name: "NetSetFacialHairPercent", flags: 0x04024cc0, params: P_SHOOTERCHARACTER_NETSETFACIALHAIRPERCENT },
    GenRpc { field_net_index: 162, name: "NetSetHeadHairPercent", flags: 0x04024cc0, params: P_SHOOTERCHARACTER_NETSETHEADHAIRPERCENT },
    GenRpc { field_net_index: 163, name: "NetSetOverrideFacialHairColor", flags: 0x04824cc0, params: P_SHOOTERCHARACTER_NETSETOVERRIDEFACIALHAIRCOLOR },
    GenRpc { field_net_index: 164, name: "NetSetOverrideHeadHairColor", flags: 0x04824cc0, params: P_SHOOTERCHARACTER_NETSETOVERRIDEHEADHAIRCOLOR },
    GenRpc { field_net_index: 165, name: "NetSimulatedForceUpdateAimedActors", flags: 0x00024cc0, params: P_SHOOTERCHARACTER_NETSIMULATEDFORCEUPDATEAIMEDACTORS },
    GenRpc { field_net_index: 170, name: "PlayEmoteAnimation", flags: 0x04220cc0, params: P_SHOOTERCHARACTER_PLAYEMOTEANIMATION },
    GenRpc { field_net_index: 175, name: "RenamePlayer", flags: 0x04024cc0, params: P_SHOOTERCHARACTER_RENAMEPLAYER },
    GenRpc { field_net_index: 177, name: "ServerCheckDrinkingWater", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 178, name: "ServerClearSwitchingWeapon", flags: 0x00220cc0, params: P_SHOOTERCHARACTER_SERVERCLEARSWITCHINGWEAPON },
    GenRpc { field_net_index: 179, name: "ServerDetachGrapHookCable", flags: 0x00220cc0, params: P_SHOOTERCHARACTER_SERVERDETACHGRAPHOOKCABLE },
    GenRpc { field_net_index: 180, name: "ServerFireBallistaProjectile", flags: 0x00a20cc0, params: P_SHOOTERCHARACTER_SERVERFIREBALLISTAPROJECTILE },
    GenRpc { field_net_index: 181, name: "ServerLaunchMountedDino", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 182, name: "ServerNetEndClimbingLadder", flags: 0x00a20cc0, params: P_SHOOTERCHARACTER_SERVERNETENDCLIMBINGLADDER },
    GenRpc { field_net_index: 183, name: "ServerNotifyBallistaShot", flags: 0x00220cc0, params: P_SHOOTERCHARACTER_SERVERNOTIFYBALLISTASHOT },
    GenRpc { field_net_index: 184, name: "ServerPlayFireBallistaAnimation", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 185, name: "ServerPrepareMountedDinoForLaunch", flags: 0x00a20cc0, params: P_SHOOTERCHARACTER_SERVERPREPAREMOUNTEDDINOFORLAUNCH },
    GenRpc { field_net_index: 186, name: "ServerReleaseGrapHookCable", flags: 0x00220cc0, params: P_SHOOTERCHARACTER_SERVERRELEASEGRAPHOOKCABLE },
    GenRpc { field_net_index: 187, name: "ServerRequestHexagonTrade", flags: 0x00220cc0, params: P_SHOOTERCHARACTER_SERVERREQUESTHEXAGONTRADE },
    GenRpc { field_net_index: 190, name: "ServerSeatingStructureAction", flags: 0x00220cc0, params: P_SHOOTERCHARACTER_SERVERSEATINGSTRUCTUREACTION },
    GenRpc { field_net_index: 191, name: "ServerSetBallistaNewRotation", flags: 0x00220c40, params: P_SHOOTERCHARACTER_SERVERSETBALLISTANEWROTATION },
    GenRpc { field_net_index: 192, name: "ServerSetBallistaTargeting", flags: 0x00220cc0, params: P_SHOOTERCHARACTER_SERVERSETBALLISTATARGETING },
    GenRpc { field_net_index: 193, name: "ServerSetIsVoiceActive", flags: 0x00220cc0, params: P_SHOOTERCHARACTER_SERVERSETISVOICEACTIVE },
    GenRpc { field_net_index: 194, name: "ServerSetTargeting", flags: 0x00280cc0, params: P_SHOOTERCHARACTER_SERVERSETTARGETING },
    GenRpc { field_net_index: 195, name: "ServerSetViewingInventory", flags: 0x00220cc0, params: P_SHOOTERCHARACTER_SERVERSETVIEWINGINVENTORY },
    GenRpc { field_net_index: 196, name: "ServerStartSurfaceCameraForPassenger", flags: 0x00220cc0, params: P_SHOOTERCHARACTER_SERVERSTARTSURFACECAMERAFORPASSENGER },
    GenRpc { field_net_index: 197, name: "ServerStopFireBallista", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 198, name: "ServerSwitchBallistaAmmo", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 199, name: "ServerSwitchMap", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 200, name: "ServerToClientsPlayFireBallistaAnimation", flags: 0x00024cc0, params: &[] },
    GenRpc { field_net_index: 201, name: "ServerUpdateCurrentVoiceModeAsUInt32", flags: 0x00220cc0, params: P_SHOOTERCHARACTER_SERVERUPDATECURRENTVOICEMODEASUINT32 },
    GenRpc { field_net_index: 202, name: "SetCarriedPitchYaw", flags: 0x00220c40, params: P_SHOOTERCHARACTER_SETCARRIEDPITCHYAW },
    GenRpc { field_net_index: 203, name: "SyncGrapHookDistance", flags: 0x01020c40, params: P_SHOOTERCHARACTER_SYNCGRAPHOOKDISTANCE },
];
const FIELDS_SHOOTERCHARACTER: &[GenField] = &[
    GenField { handle: 1, name: "bHidden", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 2, name: "bTearOff", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 3, name: "bReplicateMovement", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 4, name: "RemoteRole", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x3 },
    GenField { handle: 5, name: "Owner", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 6, name: "ReplicatedMovement", prop_class: "StructProperty", detail: "RepMovement", array_index: 0, condition: 6, flags: 0x3 },
    GenField { handle: 7, name: "AttachmentReplication.AttachParent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 8, name: "AttachmentReplication.LocationOffset", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 9, name: "AttachmentReplication.RelativeScale3D", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 10, name: "AttachmentReplication.RotationOffset", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 11, name: "AttachmentReplication.AttachSocket", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 12, name: "AttachmentReplication.AttachComponent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 13, name: "Role", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 14, name: "bCanBeDamaged", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 15, name: "TargetingTeam", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 16, name: "Instigator", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 17, name: "PlayerState", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 18, name: "RemoteViewPitch", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 3, flags: 0x3 },
    GenField { handle: 19, name: "Controller", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 20, name: "TetherActor", prop_class: "WeakObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 21, name: "TetherRadius", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 22, name: "TetherHeight", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 23, name: "ReplicatedBasedMovement.MovementBase", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 24, name: "ReplicatedBasedMovement.BoneName", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 25, name: "ReplicatedBasedMovement.Location", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 26, name: "ReplicatedBasedMovement.Rotation", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 27, name: "ReplicatedBasedMovement.bServerHasBaseComponent", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 28, name: "ReplicatedBasedMovement.bRelativeRotation", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 29, name: "ReplicatedBasedMovement.bServerHasVelocity", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 30, name: "ReplicatedMovementMode", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 31, name: "bIsProne", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 32, name: "bIsCrouched", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 33, name: "JumpMaxHoldTime", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 34, name: "LastMovementDesiredRotation", prop_class: "StructProperty", detail: "Rotator_NetQuantizeSmartPitch", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 35, name: "RepRootMotion.AnimMontage", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 36, name: "RepRootMotion.Position", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 37, name: "RepRootMotion.Location", prop_class: "StructProperty", detail: "Vector_NetQuantize10", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 38, name: "RepRootMotion.Rotation", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 39, name: "RepRootMotion.MovementBase", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 40, name: "RepRootMotion.MovementBaseBoneName", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 41, name: "RepRootMotion.bRelativePosition", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 42, name: "RepRootMotion.bRelativeRotation", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 43, name: "TribeName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 44, name: "DraggedCharacter", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 45, name: "DraggingCharacter", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 46, name: "bIsBeingDragged", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 47, name: "bIsDragging", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 48, name: "bIsDraggingWithGrapHook", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 49, name: "bIsSleeping", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 50, name: "bRemoteRunning", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 51, name: "bCanIgnoreWater", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 52, name: "bIsDead", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 53, name: "bIsImmobilized", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 54, name: "bHasDynamicBase", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 55, name: "bReadyToPoop", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 56, name: "bIsAtMaxInventoryItems", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 57, name: "ReplicatedCurrentHealth", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 58, name: "ReplicatedMaxHealth", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 59, name: "ReplicatedCurrentTorpor", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 60, name: "ReplicatedMaxTorpor", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 61, name: "bSleepingDisableRagdoll", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 62, name: "ServerTargetCarriedYaw", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 63, name: "NetDynamicMusicSound", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 64, name: "MountedDino", prop_class: "WeakObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 65, name: "ReplicatedRagdollPositions", prop_class: "ArrayProperty", detail: "StructProperty(Vector_NetQuantize)", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 66, name: "ReplicatedRagdollRotations", prop_class: "ArrayProperty", detail: "StructProperty(Rotator_NetQuantize)", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 67, name: "CorpseDestructionTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 68, name: "PaintingComponent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 69, name: "TribeGroupInventoryRank", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 70, name: "bUnderwaterWalkingToggledOn", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 71, name: "bUnderwaterWalkingEnabled", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 72, name: "CurrentWaterPressureAcclimation", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 73, name: "CurrentWaterPressureZone", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 74, name: "VivoxUsername", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 75, name: "CurrentVoiceModeAsUInt32", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 76, name: "VoiceModeForCullingTests", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 77, name: "bIsTargeting", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 3, flags: 0x3 },
    GenField { handle: 78, name: "bIsCrafting", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 79, name: "bIsClimbing", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 80, name: "bIsViewingInventory", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 81, name: "bUseAlternateFallBlendspace", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 82, name: "bPlaySpawnAnim", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 83, name: "bPlayFirstSpawnAnim", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 84, name: "bNoPhysics", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 85, name: "PlayerName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 86, name: "PlatformProfileName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 87, name: "PlatformProfileID", prop_class: "StructProperty", detail: "UniqueNetIdRepl", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 88, name: "ServerSeatedViewRotationYaw", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 89, name: "ServerSeatedViewRotationPitch", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 90, name: "CurrentWeapon", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 91, name: "LinkedPlayerDataID", prop_class: "UInt64Property", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 92, name: "bHatHidden", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 93, name: "bIsConnected", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 94, name: "bLockedToSeatingStructure", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 95, name: "bForceBuffAimOverride", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 96, name: "bPreventAllWeapons", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 97, name: "BodyColors.R", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 98, name: "BodyColors.G", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 99, name: "BodyColors.B", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 100, name: "BodyColors.A", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 101, name: "BodyColors.R[1]", prop_class: "FloatProperty", detail: "-", array_index: 1, condition: 1, flags: 0x3 },
    GenField { handle: 102, name: "BodyColors.G[1]", prop_class: "FloatProperty", detail: "-", array_index: 1, condition: 1, flags: 0x3 },
    GenField { handle: 103, name: "BodyColors.B[1]", prop_class: "FloatProperty", detail: "-", array_index: 1, condition: 1, flags: 0x3 },
    GenField { handle: 104, name: "BodyColors.A[1]", prop_class: "FloatProperty", detail: "-", array_index: 1, condition: 1, flags: 0x3 },
    GenField { handle: 105, name: "BodyColors.R[2]", prop_class: "FloatProperty", detail: "-", array_index: 2, condition: 1, flags: 0x3 },
    GenField { handle: 106, name: "BodyColors.G[2]", prop_class: "FloatProperty", detail: "-", array_index: 2, condition: 1, flags: 0x3 },
    GenField { handle: 107, name: "BodyColors.B[2]", prop_class: "FloatProperty", detail: "-", array_index: 2, condition: 1, flags: 0x3 },
    GenField { handle: 108, name: "BodyColors.A[2]", prop_class: "FloatProperty", detail: "-", array_index: 2, condition: 1, flags: 0x3 },
    GenField { handle: 109, name: "BodyColors.R[3]", prop_class: "FloatProperty", detail: "-", array_index: 3, condition: 1, flags: 0x3 },
    GenField { handle: 110, name: "BodyColors.G[3]", prop_class: "FloatProperty", detail: "-", array_index: 3, condition: 1, flags: 0x3 },
    GenField { handle: 111, name: "BodyColors.B[3]", prop_class: "FloatProperty", detail: "-", array_index: 3, condition: 1, flags: 0x3 },
    GenField { handle: 112, name: "BodyColors.A[3]", prop_class: "FloatProperty", detail: "-", array_index: 3, condition: 1, flags: 0x3 },
    GenField { handle: 113, name: "FacialHairIndex", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 114, name: "HeadHairIndex", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 115, name: "RawBoneModifiers", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 116, name: "RawBoneModifiers[1]", prop_class: "FloatProperty", detail: "-", array_index: 1, condition: 1, flags: 0x3 },
    GenField { handle: 117, name: "RawBoneModifiers[2]", prop_class: "FloatProperty", detail: "-", array_index: 2, condition: 1, flags: 0x3 },
    GenField { handle: 118, name: "RawBoneModifiers[3]", prop_class: "FloatProperty", detail: "-", array_index: 3, condition: 1, flags: 0x3 },
    GenField { handle: 119, name: "RawBoneModifiers[4]", prop_class: "FloatProperty", detail: "-", array_index: 4, condition: 1, flags: 0x3 },
    GenField { handle: 120, name: "RawBoneModifiers[5]", prop_class: "FloatProperty", detail: "-", array_index: 5, condition: 1, flags: 0x3 },
    GenField { handle: 121, name: "RawBoneModifiers[6]", prop_class: "FloatProperty", detail: "-", array_index: 6, condition: 1, flags: 0x3 },
    GenField { handle: 122, name: "RawBoneModifiers[7]", prop_class: "FloatProperty", detail: "-", array_index: 7, condition: 1, flags: 0x3 },
    GenField { handle: 123, name: "RawBoneModifiers[8]", prop_class: "FloatProperty", detail: "-", array_index: 8, condition: 1, flags: 0x3 },
    GenField { handle: 124, name: "RawBoneModifiers[9]", prop_class: "FloatProperty", detail: "-", array_index: 9, condition: 1, flags: 0x3 },
    GenField { handle: 125, name: "RawBoneModifiers[10]", prop_class: "FloatProperty", detail: "-", array_index: 10, condition: 1, flags: 0x3 },
    GenField { handle: 126, name: "RawBoneModifiers[11]", prop_class: "FloatProperty", detail: "-", array_index: 11, condition: 1, flags: 0x3 },
    GenField { handle: 127, name: "RawBoneModifiers[12]", prop_class: "FloatProperty", detail: "-", array_index: 12, condition: 1, flags: 0x3 },
    GenField { handle: 128, name: "RawBoneModifiers[13]", prop_class: "FloatProperty", detail: "-", array_index: 13, condition: 1, flags: 0x3 },
    GenField { handle: 129, name: "RawBoneModifiers[14]", prop_class: "FloatProperty", detail: "-", array_index: 14, condition: 1, flags: 0x3 },
    GenField { handle: 130, name: "RawBoneModifiers[15]", prop_class: "FloatProperty", detail: "-", array_index: 15, condition: 1, flags: 0x3 },
    GenField { handle: 131, name: "RawBoneModifiers[16]", prop_class: "FloatProperty", detail: "-", array_index: 16, condition: 1, flags: 0x3 },
    GenField { handle: 132, name: "RawBoneModifiers[17]", prop_class: "FloatProperty", detail: "-", array_index: 17, condition: 1, flags: 0x3 },
    GenField { handle: 133, name: "RawBoneModifiers[18]", prop_class: "FloatProperty", detail: "-", array_index: 18, condition: 1, flags: 0x3 },
    GenField { handle: 134, name: "RawBoneModifiers[19]", prop_class: "FloatProperty", detail: "-", array_index: 19, condition: 1, flags: 0x3 },
    GenField { handle: 135, name: "RawBoneModifiers[20]", prop_class: "FloatProperty", detail: "-", array_index: 20, condition: 1, flags: 0x3 },
    GenField { handle: 136, name: "RawBoneModifiers[21]", prop_class: "FloatProperty", detail: "-", array_index: 21, condition: 1, flags: 0x3 },
    GenField { handle: 137, name: "UniqueNetIdTypeHash", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 138, name: "bIsServerAdmin", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 139, name: "PlayerBadgeGroup", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 140, name: "PercentOfFullFacialHairGrowth", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 141, name: "PercentOfFullHeadHairGrowth", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 142, name: "ReplicatedWeight", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 143, name: "LocalDiedAtTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 144, name: "UploadEarliestValidTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 145, name: "PlayerHexagonCount", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 146, name: "MerpersonAttribute", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
];
const P_PRIMALCHARACTERSTATUSCOMPONENT_CLIENTSYNCMAXSTATUSVALUES: &[GenParam] = &[
    GenParam { name: "NetMaxStatusValues", prop_class: "ArrayProperty", detail: "FloatProperty", sub_fields: &[] },
    GenParam { name: "NetBaseMaxStatusValues", prop_class: "ArrayProperty", detail: "FloatProperty", sub_fields: &[] },
];
const P_PRIMALCHARACTERSTATUSCOMPONENT_NETSYNCMAXSTATUSVALUES: &[GenParam] = &[
    GenParam { name: "NetMaxStatusValues", prop_class: "ArrayProperty", detail: "FloatProperty", sub_fields: &[] },
    GenParam { name: "NetBaseMaxStatusValues", prop_class: "ArrayProperty", detail: "FloatProperty", sub_fields: &[] },
];
const RPCS_PRIMALCHARACTERSTATUSCOMPONENT: &[GenRpc] = &[
    GenRpc { field_net_index: 5, name: "ClientSyncMaxStatusValues", flags: 0x01020cc0, params: P_PRIMALCHARACTERSTATUSCOMPONENT_CLIENTSYNCMAXSTATUSVALUES },
    GenRpc { field_net_index: 12, name: "NetSyncMaxStatusValues", flags: 0x00024cc0, params: P_PRIMALCHARACTERSTATUSCOMPONENT_NETSYNCMAXSTATUSVALUES },
];
const FIELDS_PRIMALCHARACTERSTATUSCOMPONENT: &[GenField] = &[
    GenField { handle: 1, name: "bIsActive", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 2, name: "bReplicates", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 3, name: "MaxStatusValues", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 4, name: "MaxStatusValues[1]", prop_class: "FloatProperty", detail: "-", array_index: 1, condition: 0, flags: 0x2 },
    GenField { handle: 5, name: "MaxStatusValues[2]", prop_class: "FloatProperty", detail: "-", array_index: 2, condition: 0, flags: 0x2 },
    GenField { handle: 6, name: "MaxStatusValues[3]", prop_class: "FloatProperty", detail: "-", array_index: 3, condition: 0, flags: 0x2 },
    GenField { handle: 7, name: "MaxStatusValues[4]", prop_class: "FloatProperty", detail: "-", array_index: 4, condition: 0, flags: 0x2 },
    GenField { handle: 8, name: "MaxStatusValues[5]", prop_class: "FloatProperty", detail: "-", array_index: 5, condition: 0, flags: 0x2 },
    GenField { handle: 9, name: "MaxStatusValues[6]", prop_class: "FloatProperty", detail: "-", array_index: 6, condition: 0, flags: 0x2 },
    GenField { handle: 10, name: "MaxStatusValues[7]", prop_class: "FloatProperty", detail: "-", array_index: 7, condition: 0, flags: 0x2 },
    GenField { handle: 11, name: "MaxStatusValues[8]", prop_class: "FloatProperty", detail: "-", array_index: 8, condition: 0, flags: 0x2 },
    GenField { handle: 12, name: "MaxStatusValues[9]", prop_class: "FloatProperty", detail: "-", array_index: 9, condition: 0, flags: 0x2 },
    GenField { handle: 13, name: "MaxStatusValues[10]", prop_class: "FloatProperty", detail: "-", array_index: 10, condition: 0, flags: 0x2 },
    GenField { handle: 14, name: "MaxStatusValues[11]", prop_class: "FloatProperty", detail: "-", array_index: 11, condition: 0, flags: 0x2 },
    GenField { handle: 15, name: "bAllowLevelUps", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 16, name: "BaseCharacterLevel", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 17, name: "ExtraCharacterLevel", prop_class: "UInt16Property", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 18, name: "ReplicatedExperiencePoints", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 19, name: "HypoCharacterInsulationValue", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 20, name: "HyperCharacterInsulationValue", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 21, name: "StatusValueModifierDescriptionIndices", prop_class: "ArrayProperty", detail: "ByteProperty", array_index: 0, condition: 5, flags: 0x3 },
    GenField { handle: 22, name: "AdditionalStatusValues", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 5, flags: 0x3 },
    GenField { handle: 23, name: "AdditionalStatusValues[1]", prop_class: "FloatProperty", detail: "-", array_index: 1, condition: 5, flags: 0x3 },
    GenField { handle: 24, name: "AdditionalStatusValues[2]", prop_class: "FloatProperty", detail: "-", array_index: 2, condition: 5, flags: 0x3 },
    GenField { handle: 25, name: "AdditionalStatusValues[3]", prop_class: "FloatProperty", detail: "-", array_index: 3, condition: 5, flags: 0x3 },
    GenField { handle: 26, name: "AdditionalStatusValues[4]", prop_class: "FloatProperty", detail: "-", array_index: 4, condition: 5, flags: 0x3 },
    GenField { handle: 27, name: "AdditionalStatusValues[5]", prop_class: "FloatProperty", detail: "-", array_index: 5, condition: 5, flags: 0x3 },
    GenField { handle: 28, name: "AdditionalStatusValues[6]", prop_class: "FloatProperty", detail: "-", array_index: 6, condition: 5, flags: 0x3 },
    GenField { handle: 29, name: "AdditionalStatusValues[7]", prop_class: "FloatProperty", detail: "-", array_index: 7, condition: 5, flags: 0x3 },
    GenField { handle: 30, name: "AdditionalStatusValues[8]", prop_class: "FloatProperty", detail: "-", array_index: 8, condition: 5, flags: 0x3 },
    GenField { handle: 31, name: "AdditionalStatusValues[9]", prop_class: "FloatProperty", detail: "-", array_index: 9, condition: 5, flags: 0x3 },
    GenField { handle: 32, name: "AdditionalStatusValues[10]", prop_class: "FloatProperty", detail: "-", array_index: 10, condition: 5, flags: 0x3 },
    GenField { handle: 33, name: "AdditionalStatusValues[11]", prop_class: "FloatProperty", detail: "-", array_index: 11, condition: 5, flags: 0x3 },
    GenField { handle: 34, name: "ReplicatedCurrentStatusValues", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 35, name: "ReplicatedCurrentStatusValues[1]", prop_class: "FloatProperty", detail: "-", array_index: 1, condition: 0, flags: 0x2 },
    GenField { handle: 36, name: "ReplicatedCurrentStatusValues[2]", prop_class: "FloatProperty", detail: "-", array_index: 2, condition: 0, flags: 0x2 },
    GenField { handle: 37, name: "ReplicatedCurrentStatusValues[3]", prop_class: "FloatProperty", detail: "-", array_index: 3, condition: 0, flags: 0x2 },
    GenField { handle: 38, name: "ReplicatedCurrentStatusValues[4]", prop_class: "FloatProperty", detail: "-", array_index: 4, condition: 0, flags: 0x2 },
    GenField { handle: 39, name: "ReplicatedCurrentStatusValues[5]", prop_class: "FloatProperty", detail: "-", array_index: 5, condition: 0, flags: 0x2 },
    GenField { handle: 40, name: "ReplicatedCurrentStatusValues[6]", prop_class: "FloatProperty", detail: "-", array_index: 6, condition: 0, flags: 0x2 },
    GenField { handle: 41, name: "ReplicatedCurrentStatusValues[7]", prop_class: "FloatProperty", detail: "-", array_index: 7, condition: 0, flags: 0x2 },
    GenField { handle: 42, name: "ReplicatedCurrentStatusValues[8]", prop_class: "FloatProperty", detail: "-", array_index: 8, condition: 0, flags: 0x2 },
    GenField { handle: 43, name: "ReplicatedCurrentStatusValues[9]", prop_class: "FloatProperty", detail: "-", array_index: 9, condition: 0, flags: 0x2 },
    GenField { handle: 44, name: "ReplicatedCurrentStatusValues[10]", prop_class: "FloatProperty", detail: "-", array_index: 10, condition: 0, flags: 0x2 },
    GenField { handle: 45, name: "ReplicatedCurrentStatusValues[11]", prop_class: "FloatProperty", detail: "-", array_index: 11, condition: 0, flags: 0x2 },
    GenField { handle: 46, name: "ReplicatedGlobalMaxStatusValues", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 47, name: "ReplicatedGlobalMaxStatusValues[1]", prop_class: "FloatProperty", detail: "-", array_index: 1, condition: 0, flags: 0x2 },
    GenField { handle: 48, name: "ReplicatedGlobalMaxStatusValues[2]", prop_class: "FloatProperty", detail: "-", array_index: 2, condition: 0, flags: 0x2 },
    GenField { handle: 49, name: "ReplicatedGlobalMaxStatusValues[3]", prop_class: "FloatProperty", detail: "-", array_index: 3, condition: 0, flags: 0x2 },
    GenField { handle: 50, name: "ReplicatedGlobalMaxStatusValues[4]", prop_class: "FloatProperty", detail: "-", array_index: 4, condition: 0, flags: 0x2 },
    GenField { handle: 51, name: "ReplicatedGlobalMaxStatusValues[5]", prop_class: "FloatProperty", detail: "-", array_index: 5, condition: 0, flags: 0x2 },
    GenField { handle: 52, name: "ReplicatedGlobalMaxStatusValues[6]", prop_class: "FloatProperty", detail: "-", array_index: 6, condition: 0, flags: 0x2 },
    GenField { handle: 53, name: "ReplicatedGlobalMaxStatusValues[7]", prop_class: "FloatProperty", detail: "-", array_index: 7, condition: 0, flags: 0x2 },
    GenField { handle: 54, name: "ReplicatedGlobalMaxStatusValues[8]", prop_class: "FloatProperty", detail: "-", array_index: 8, condition: 0, flags: 0x2 },
    GenField { handle: 55, name: "ReplicatedGlobalMaxStatusValues[9]", prop_class: "FloatProperty", detail: "-", array_index: 9, condition: 0, flags: 0x2 },
    GenField { handle: 56, name: "ReplicatedGlobalMaxStatusValues[10]", prop_class: "FloatProperty", detail: "-", array_index: 10, condition: 0, flags: 0x2 },
    GenField { handle: 57, name: "ReplicatedGlobalMaxStatusValues[11]", prop_class: "FloatProperty", detail: "-", array_index: 11, condition: 0, flags: 0x2 },
    GenField { handle: 58, name: "ReplicatedBaseLevelMaxStatusValues", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 59, name: "ReplicatedBaseLevelMaxStatusValues[1]", prop_class: "FloatProperty", detail: "-", array_index: 1, condition: 0, flags: 0x2 },
    GenField { handle: 60, name: "ReplicatedBaseLevelMaxStatusValues[2]", prop_class: "FloatProperty", detail: "-", array_index: 2, condition: 0, flags: 0x2 },
    GenField { handle: 61, name: "ReplicatedBaseLevelMaxStatusValues[3]", prop_class: "FloatProperty", detail: "-", array_index: 3, condition: 0, flags: 0x2 },
    GenField { handle: 62, name: "ReplicatedBaseLevelMaxStatusValues[4]", prop_class: "FloatProperty", detail: "-", array_index: 4, condition: 0, flags: 0x2 },
    GenField { handle: 63, name: "ReplicatedBaseLevelMaxStatusValues[5]", prop_class: "FloatProperty", detail: "-", array_index: 5, condition: 0, flags: 0x2 },
    GenField { handle: 64, name: "ReplicatedBaseLevelMaxStatusValues[6]", prop_class: "FloatProperty", detail: "-", array_index: 6, condition: 0, flags: 0x2 },
    GenField { handle: 65, name: "ReplicatedBaseLevelMaxStatusValues[7]", prop_class: "FloatProperty", detail: "-", array_index: 7, condition: 0, flags: 0x2 },
    GenField { handle: 66, name: "ReplicatedBaseLevelMaxStatusValues[8]", prop_class: "FloatProperty", detail: "-", array_index: 8, condition: 0, flags: 0x2 },
    GenField { handle: 67, name: "ReplicatedBaseLevelMaxStatusValues[9]", prop_class: "FloatProperty", detail: "-", array_index: 9, condition: 0, flags: 0x2 },
    GenField { handle: 68, name: "ReplicatedBaseLevelMaxStatusValues[10]", prop_class: "FloatProperty", detail: "-", array_index: 10, condition: 0, flags: 0x2 },
    GenField { handle: 69, name: "ReplicatedBaseLevelMaxStatusValues[11]", prop_class: "FloatProperty", detail: "-", array_index: 11, condition: 0, flags: 0x2 },
    GenField { handle: 70, name: "ReplicatedGlobalCurrentStatusValues", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 71, name: "ReplicatedGlobalCurrentStatusValues[1]", prop_class: "FloatProperty", detail: "-", array_index: 1, condition: 0, flags: 0x2 },
    GenField { handle: 72, name: "ReplicatedGlobalCurrentStatusValues[2]", prop_class: "FloatProperty", detail: "-", array_index: 2, condition: 0, flags: 0x2 },
    GenField { handle: 73, name: "ReplicatedGlobalCurrentStatusValues[3]", prop_class: "FloatProperty", detail: "-", array_index: 3, condition: 0, flags: 0x2 },
    GenField { handle: 74, name: "ReplicatedGlobalCurrentStatusValues[4]", prop_class: "FloatProperty", detail: "-", array_index: 4, condition: 0, flags: 0x2 },
    GenField { handle: 75, name: "ReplicatedGlobalCurrentStatusValues[5]", prop_class: "FloatProperty", detail: "-", array_index: 5, condition: 0, flags: 0x2 },
    GenField { handle: 76, name: "ReplicatedGlobalCurrentStatusValues[6]", prop_class: "FloatProperty", detail: "-", array_index: 6, condition: 0, flags: 0x2 },
    GenField { handle: 77, name: "ReplicatedGlobalCurrentStatusValues[7]", prop_class: "FloatProperty", detail: "-", array_index: 7, condition: 0, flags: 0x2 },
    GenField { handle: 78, name: "ReplicatedGlobalCurrentStatusValues[8]", prop_class: "FloatProperty", detail: "-", array_index: 8, condition: 0, flags: 0x2 },
    GenField { handle: 79, name: "ReplicatedGlobalCurrentStatusValues[9]", prop_class: "FloatProperty", detail: "-", array_index: 9, condition: 0, flags: 0x2 },
    GenField { handle: 80, name: "ReplicatedGlobalCurrentStatusValues[10]", prop_class: "FloatProperty", detail: "-", array_index: 10, condition: 0, flags: 0x2 },
    GenField { handle: 81, name: "ReplicatedGlobalCurrentStatusValues[11]", prop_class: "FloatProperty", detail: "-", array_index: 11, condition: 0, flags: 0x2 },
    GenField { handle: 82, name: "CurrentStatusStates", prop_class: "Int8Property", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 83, name: "CurrentStatusStates[1]", prop_class: "Int8Property", detail: "-", array_index: 1, condition: 0, flags: 0x1 },
    GenField { handle: 84, name: "CurrentStatusStates[2]", prop_class: "Int8Property", detail: "-", array_index: 2, condition: 0, flags: 0x1 },
    GenField { handle: 85, name: "CurrentStatusStates[3]", prop_class: "Int8Property", detail: "-", array_index: 3, condition: 0, flags: 0x1 },
    GenField { handle: 86, name: "CurrentStatusStates[4]", prop_class: "Int8Property", detail: "-", array_index: 4, condition: 0, flags: 0x1 },
    GenField { handle: 87, name: "CurrentStatusStates[5]", prop_class: "Int8Property", detail: "-", array_index: 5, condition: 0, flags: 0x1 },
    GenField { handle: 88, name: "CurrentStatusStates[6]", prop_class: "Int8Property", detail: "-", array_index: 6, condition: 0, flags: 0x1 },
    GenField { handle: 89, name: "CurrentStatusStates[7]", prop_class: "Int8Property", detail: "-", array_index: 7, condition: 0, flags: 0x1 },
    GenField { handle: 90, name: "CurrentStatusStates[8]", prop_class: "Int8Property", detail: "-", array_index: 8, condition: 0, flags: 0x1 },
    GenField { handle: 91, name: "CurrentStatusStates[9]", prop_class: "Int8Property", detail: "-", array_index: 9, condition: 0, flags: 0x1 },
    GenField { handle: 92, name: "CurrentStatusStates[10]", prop_class: "Int8Property", detail: "-", array_index: 10, condition: 0, flags: 0x1 },
    GenField { handle: 93, name: "CurrentStatusStates[11]", prop_class: "Int8Property", detail: "-", array_index: 11, condition: 0, flags: 0x1 },
    GenField { handle: 94, name: "DinoImprintingQuality", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
];
const RPCS_WORLDSETTINGS: &[GenRpc] = &[];
const FIELDS_WORLDSETTINGS: &[GenField] = &[
    GenField { handle: 1, name: "bHidden", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 2, name: "bTearOff", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 3, name: "bReplicateMovement", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 4, name: "RemoteRole", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x3 },
    GenField { handle: 5, name: "Owner", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 6, name: "ReplicatedMovement", prop_class: "StructProperty", detail: "RepMovement", array_index: 0, condition: 6, flags: 0x3 },
    GenField { handle: 7, name: "AttachmentReplication.AttachParent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 8, name: "AttachmentReplication.LocationOffset", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 9, name: "AttachmentReplication.RelativeScale3D", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 10, name: "AttachmentReplication.RotationOffset", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 11, name: "AttachmentReplication.AttachSocket", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 12, name: "AttachmentReplication.AttachComponent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 13, name: "Role", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 14, name: "bCanBeDamaged", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 15, name: "TargetingTeam", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 16, name: "Instigator", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 17, name: "WorldGravityZ", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 18, name: "TimeDilation", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 19, name: "MatineeTimeDilation", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 20, name: "Pauser", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 21, name: "bHighPriorityLoading", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
];
const RPCS_PRIMALWORLDSETTINGS: &[GenRpc] = &[];
const FIELDS_PRIMALWORLDSETTINGS: &[GenField] = &[
    GenField { handle: 1, name: "bHidden", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 2, name: "bTearOff", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 3, name: "bReplicateMovement", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 4, name: "RemoteRole", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x3 },
    GenField { handle: 5, name: "Owner", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 6, name: "ReplicatedMovement", prop_class: "StructProperty", detail: "RepMovement", array_index: 0, condition: 6, flags: 0x3 },
    GenField { handle: 7, name: "AttachmentReplication.AttachParent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 8, name: "AttachmentReplication.LocationOffset", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 9, name: "AttachmentReplication.RelativeScale3D", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 10, name: "AttachmentReplication.RotationOffset", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 11, name: "AttachmentReplication.AttachSocket", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 12, name: "AttachmentReplication.AttachComponent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 13, name: "Role", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 14, name: "bCanBeDamaged", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 15, name: "TargetingTeam", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 16, name: "Instigator", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 17, name: "WorldGravityZ", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 18, name: "TimeDilation", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 19, name: "MatineeTimeDilation", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 20, name: "Pauser", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 21, name: "bHighPriorityLoading", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
];
const P_CHARACTERMOVEMENTCOMPONENT_CLIENTACKGOODMOVE: &[GenParam] = &[
    GenParam { name: "TimeStamp", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
];
const P_CHARACTERMOVEMENTCOMPONENT_CLIENTADJUSTPOSITION: &[GenParam] = &[
    GenParam { name: "TimeStamp", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "NewLoc", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "NewVel", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "NewBase", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "NewBaseBoneName", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bHasBase", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bBaseRelativePosition", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ServerMovementMode", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
];
const P_CHARACTERMOVEMENTCOMPONENT_CLIENTVERYSHORTADJUSTPOSITION: &[GenParam] = &[
    GenParam { name: "TimeStamp", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "NewLoc", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "NewBase", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "NewBaseBoneName", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bHasBase", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bBaseRelativePosition", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ServerMovementMode", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
];
const P_CHARACTERMOVEMENTCOMPONENT_SERVERMOVE: &[GenParam] = &[
    GenParam { name: "TimeStamp", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "InAccel", prop_class: "StructProperty", detail: "Vector_NetQuantize100", sub_fields: &[] },
    GenParam { name: "ClientLoc", prop_class: "StructProperty", detail: "Vector_NetQuantize100", sub_fields: &[] },
    GenParam { name: "CompressedMoveFlags", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ClientRoll", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "View", prop_class: "UInt32Property", detail: "-", sub_fields: &[] },
    GenParam { name: "ClientMovementBase", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ClientBaseBoneName", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ClientMovementMode", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
];
const P_CHARACTERMOVEMENTCOMPONENT_SERVERMOVEDUAL: &[GenParam] = &[
    GenParam { name: "TimeStamp0", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "InAccel0", prop_class: "StructProperty", detail: "Vector_NetQuantize100", sub_fields: &[] },
    GenParam { name: "PendingFlags", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "View0", prop_class: "UInt32Property", detail: "-", sub_fields: &[] },
    GenParam { name: "TimeStamp", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "InAccel", prop_class: "StructProperty", detail: "Vector_NetQuantize100", sub_fields: &[] },
    GenParam { name: "ClientLoc", prop_class: "StructProperty", detail: "Vector_NetQuantize100", sub_fields: &[] },
    GenParam { name: "NewFlags", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ClientRoll", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "View", prop_class: "UInt32Property", detail: "-", sub_fields: &[] },
    GenParam { name: "ClientMovementBase", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ClientBaseBoneName", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ClientMovementMode", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
];
const P_CHARACTERMOVEMENTCOMPONENT_SERVERMOVEDUALONLYROTATION: &[GenParam] = &[
    GenParam { name: "TimeStamp0", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "View0", prop_class: "UInt32Property", detail: "-", sub_fields: &[] },
    GenParam { name: "TimeStamp", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ClientRoll", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "View", prop_class: "UInt32Property", detail: "-", sub_fields: &[] },
];
const P_CHARACTERMOVEMENTCOMPONENT_SERVERMOVEDUALWITHROTATION: &[GenParam] = &[
    GenParam { name: "TimeStamp0", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "InAccel0", prop_class: "StructProperty", detail: "Vector_NetQuantize100", sub_fields: &[] },
    GenParam { name: "PendingFlags", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "View0", prop_class: "UInt32Property", detail: "-", sub_fields: &[] },
    GenParam { name: "TimeStamp", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "InAccel", prop_class: "StructProperty", detail: "Vector_NetQuantize100", sub_fields: &[] },
    GenParam { name: "ClientLoc", prop_class: "StructProperty", detail: "Vector_NetQuantize100", sub_fields: &[] },
    GenParam { name: "NewFlags", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ClientRoll", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "View", prop_class: "UInt32Property", detail: "-", sub_fields: &[] },
    GenParam { name: "ClientMovementBase", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ClientBaseBoneName", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ClientMovementMode", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "InRotation0", prop_class: "StructProperty", detail: "Rotator", sub_fields: &[] },
    GenParam { name: "InRotation", prop_class: "StructProperty", detail: "Rotator", sub_fields: &[] },
];
const P_CHARACTERMOVEMENTCOMPONENT_SERVERMOVEOLD: &[GenParam] = &[
    GenParam { name: "OldTimeStamp", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "OldAccel", prop_class: "StructProperty", detail: "Vector_NetQuantize100", sub_fields: &[] },
    GenParam { name: "OldMoveFlags", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
];
const P_CHARACTERMOVEMENTCOMPONENT_SERVERMOVEOLDWITHROTATION: &[GenParam] = &[
    GenParam { name: "OldTimeStamp", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "OldAccel", prop_class: "StructProperty", detail: "Vector_NetQuantize100", sub_fields: &[] },
    GenParam { name: "OldMoveFlags", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "OldRotation", prop_class: "StructProperty", detail: "Rotator", sub_fields: &[] },
];
const P_CHARACTERMOVEMENTCOMPONENT_SERVERMOVEONLYROTATION: &[GenParam] = &[
    GenParam { name: "TimeStamp", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ClientRoll", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "View", prop_class: "UInt32Property", detail: "-", sub_fields: &[] },
];
const P_CHARACTERMOVEMENTCOMPONENT_SERVERMOVEWITHROTATION: &[GenParam] = &[
    GenParam { name: "TimeStamp", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "InAccel", prop_class: "StructProperty", detail: "Vector_NetQuantize100", sub_fields: &[] },
    GenParam { name: "ClientLoc", prop_class: "StructProperty", detail: "Vector_NetQuantize100", sub_fields: &[] },
    GenParam { name: "CompressedMoveFlags", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ClientRoll", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "View", prop_class: "UInt32Property", detail: "-", sub_fields: &[] },
    GenParam { name: "ClientMovementBase", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ClientBaseBoneName", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ClientMovementMode", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ClientRotation", prop_class: "StructProperty", detail: "Rotator", sub_fields: &[] },
];
const P_CHARACTERMOVEMENTCOMPONENT_CLIENTADJUSTROOTMOTIONPOSITION: &[GenParam] = &[
    GenParam { name: "TimeStamp", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ServerMontageTrackPosition", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ServerLoc", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "ServerRotation", prop_class: "StructProperty", detail: "Vector_NetQuantizeNormal", sub_fields: &[] },
    GenParam { name: "ServerVelZ", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ServerBase", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ServerBoneName", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bHasBase", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bBaseRelativePosition", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ServerMovementMode", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
];
const P_CHARACTERMOVEMENTCOMPONENT_SERVERJUMPOUTOFWATER: &[GenParam] = &[
    GenParam { name: "InLocation", prop_class: "StructProperty", detail: "Vector_NetQuantize100", sub_fields: &[] },
    GenParam { name: "InMovementMode", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
];
const RPCS_CHARACTERMOVEMENTCOMPONENT: &[GenRpc] = &[
    GenRpc { field_net_index: 2, name: "ClientAckGoodMove", flags: 0x01020c40, params: P_CHARACTERMOVEMENTCOMPONENT_CLIENTACKGOODMOVE },
    GenRpc { field_net_index: 3, name: "ClientAdjustPosition", flags: 0x01820c40, params: P_CHARACTERMOVEMENTCOMPONENT_CLIENTADJUSTPOSITION },
    GenRpc { field_net_index: 4, name: "ClientAdjustRootMotionPosition", flags: 0x01820c40, params: P_CHARACTERMOVEMENTCOMPONENT_CLIENTADJUSTROOTMOTIONPOSITION },
    GenRpc { field_net_index: 5, name: "ClientDrawDebugSphere", flags: 0x01820cc0, params: &[] },
    GenRpc { field_net_index: 6, name: "ClientVeryShortAdjustPosition", flags: 0x01820c40, params: P_CHARACTERMOVEMENTCOMPONENT_CLIENTVERYSHORTADJUSTPOSITION },
    GenRpc { field_net_index: 7, name: "ServerJumpOutOfWater", flags: 0x00220c40, params: P_CHARACTERMOVEMENTCOMPONENT_SERVERJUMPOUTOFWATER },
    GenRpc { field_net_index: 8, name: "ServerMove", flags: 0x80220c40, params: P_CHARACTERMOVEMENTCOMPONENT_SERVERMOVE },
    GenRpc { field_net_index: 9, name: "ServerMoveDual", flags: 0x80220c40, params: P_CHARACTERMOVEMENTCOMPONENT_SERVERMOVEDUAL },
    GenRpc { field_net_index: 10, name: "ServerMoveDualOnlyRotation", flags: 0x80220c40, params: P_CHARACTERMOVEMENTCOMPONENT_SERVERMOVEDUALONLYROTATION },
    GenRpc { field_net_index: 11, name: "ServerMoveDualWithRotation", flags: 0x80a20c40, params: P_CHARACTERMOVEMENTCOMPONENT_SERVERMOVEDUALWITHROTATION },
    GenRpc { field_net_index: 12, name: "ServerMoveOld", flags: 0x80220c40, params: P_CHARACTERMOVEMENTCOMPONENT_SERVERMOVEOLD },
    GenRpc { field_net_index: 13, name: "ServerMoveOldWithRotation", flags: 0x80a20c40, params: P_CHARACTERMOVEMENTCOMPONENT_SERVERMOVEOLDWITHROTATION },
    GenRpc { field_net_index: 14, name: "ServerMoveOnlyRotation", flags: 0x80220c40, params: P_CHARACTERMOVEMENTCOMPONENT_SERVERMOVEONLYROTATION },
    GenRpc { field_net_index: 15, name: "ServerMoveWithRotation", flags: 0x80a20c40, params: P_CHARACTERMOVEMENTCOMPONENT_SERVERMOVEWITHROTATION },
];
const FIELDS_CHARACTERMOVEMENTCOMPONENT: &[GenField] = &[];
const RPCS_PAWNMOVEMENTCOMPONENT: &[GenRpc] = &[];
const FIELDS_PAWNMOVEMENTCOMPONENT: &[GenField] = &[];
const RPCS_NAVMOVEMENTCOMPONENT: &[GenRpc] = &[];
const FIELDS_NAVMOVEMENTCOMPONENT: &[GenField] = &[];
const RPCS_MOVEMENTCOMPONENT: &[GenRpc] = &[];
const FIELDS_MOVEMENTCOMPONENT: &[GenField] = &[];
const RPCS_SHOOTERCHARACTERMOVEMENT: &[GenRpc] = &[];
const FIELDS_SHOOTERCHARACTERMOVEMENT: &[GenField] = &[];
const RPCS_GAMESTATE: &[GenRpc] = &[];
const FIELDS_GAMESTATE: &[GenField] = &[
    GenField { handle: 0, name: "bServerAllowsAnsel", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "ElapsedTime", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "GameModeClass", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "MatchState", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "SpectatorClass", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const P_SHOOTERGAMESTATE_MULTI_SPAWNCOSMETICACTOR: &[GenParam] = &[
    GenParam { name: "SpawnActorOfClass", prop_class: "ClassProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "SpawnAtLocation", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "SpawnWithRotation", prop_class: "StructProperty", detail: "Rotator", sub_fields: &[] },
];
const P_SHOOTERGAMESTATE_NETUPDATEOFFLINEPVPEXPIRINGTEAMS: &[GenParam] = &[
    GenParam { name: "NewPreventOfflinePvPExpiringTeams", prop_class: "ArrayProperty", detail: "IntProperty", sub_fields: &[] },
    GenParam { name: "NewPreventOfflinePvPExpiringTimes", prop_class: "ArrayProperty", detail: "DoubleProperty", sub_fields: &[] },
];
const P_SHOOTERGAMESTATE_NETUPDATEOFFLINEPVPLIVETEAMS: &[GenParam] = &[
    GenParam { name: "NewPreventOfflinePvPLiveTeams", prop_class: "ArrayProperty", detail: "IntProperty", sub_fields: &[] },
];
const RPCS_SHOOTERGAMESTATE: &[GenRpc] = &[
    GenRpc { field_net_index: 154, name: "Multi_SpawnCosmeticActor", flags: 0x04824cc0, params: P_SHOOTERGAMESTATE_MULTI_SPAWNCOSMETICACTOR },
    GenRpc { field_net_index: 155, name: "NetUpdateOfflinePvPExpiringTeams", flags: 0x00024cc0, params: P_SHOOTERGAMESTATE_NETUPDATEOFFLINEPVPEXPIRINGTEAMS },
    GenRpc { field_net_index: 156, name: "NetUpdateOfflinePvPLiveTeams", flags: 0x00024cc0, params: P_SHOOTERGAMESTATE_NETUPDATEOFFLINEPVPLIVETEAMS },
];
const FIELDS_SHOOTERGAMESTATE: &[GenField] = &[
    GenField { handle: 1, name: "bHidden", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 2, name: "bTearOff", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 3, name: "bReplicateMovement", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 4, name: "RemoteRole", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x3 },
    GenField { handle: 5, name: "Owner", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 6, name: "ReplicatedMovement", prop_class: "StructProperty", detail: "RepMovement", array_index: 0, condition: 6, flags: 0x3 },
    GenField { handle: 7, name: "AttachmentReplication.AttachParent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 8, name: "AttachmentReplication.LocationOffset", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 9, name: "AttachmentReplication.RelativeScale3D", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 10, name: "AttachmentReplication.RotationOffset", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 11, name: "AttachmentReplication.AttachSocket", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 12, name: "AttachmentReplication.AttachComponent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 13, name: "Role", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 14, name: "bCanBeDamaged", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 15, name: "TargetingTeam", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 16, name: "Instigator", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 17, name: "GameModeClass", prop_class: "ClassProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 18, name: "SpectatorClass", prop_class: "ClassProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 19, name: "bServerAllowsAnsel", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 20, name: "MatchState", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 21, name: "ElapsedTime", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 22, name: "NumNPC", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 23, name: "NumHibernatedNPC", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 24, name: "NumActiveNPC", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 25, name: "NumDeadNPC", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 26, name: "NumPlayerActors", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 27, name: "NumPlayerConnected", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 28, name: "bServerUseLocalizedChat", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 29, name: "LocalizedChatRadius", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 30, name: "VoiceSuperRangeRadius", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 31, name: "VoiceWhisperRangeRadius", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 32, name: "LocalizedChatRadiusUnconsiousScale", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 33, name: "VivoxAttenuationModel", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 34, name: "VivoxMinDistance", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 35, name: "VivoxRolloff", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 36, name: "ServerFramerate", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 37, name: "DayNumber", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 38, name: "DayTime", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 39, name: "NetworkTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 40, name: "TimeUTC", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 41, name: "bIsOfficialServer", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 42, name: "bIsListenServer", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 43, name: "bIsDediServer", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 44, name: "bIsServerRunningOnConsole", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 45, name: "bIsArkTributeAvailable", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 46, name: "bIsArkDownloadsAllowed", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 47, name: "bAllowThirdPersonPlayer", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 48, name: "bServerHardcore", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 49, name: "bServerPVE", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 50, name: "bAutoPvE", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 51, name: "bServerCrosshair", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 52, name: "bServerForceNoHUD", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 53, name: "bFlyerPlatformAllowUnalignedDinoBasing", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 54, name: "bMapPlayerLocation", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 55, name: "bPvEDisableFriendlyFire", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 56, name: "bPvEAllowTribeWar", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 57, name: "bPvEAllowTribeWarCancel", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 58, name: "bEnablePvPGamma", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 59, name: "bDisablePvEGamma", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 60, name: "NumTamedDinos", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 61, name: "MaxStructuresInRange", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 62, name: "DayCycleSpeedScale", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 63, name: "DayTimeSpeedScale", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 64, name: "NightTimeSpeedScale", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 65, name: "PvEStructureDecayPeriodMultiplier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 66, name: "PvEDinoDecayPeriodMultiplier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 67, name: "PerPlatformMaxStructuresMultiplier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 68, name: "bDisableStructureDecayPvE", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 69, name: "bDisableDinoDecayPvE", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 70, name: "bAllowCaveBuildingPvE", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 71, name: "bAllowCaveBuildingPvP", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 72, name: "bPreventDownloadSurvivors", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 73, name: "bReachedPlatformStructureLimit", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 74, name: "bAdminLogging", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 75, name: "bPvPStructureDecay", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 76, name: "bPreventDownloadDinos", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 77, name: "bPreventDownloadItems", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 78, name: "bPreventUploadDinos", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 79, name: "bPreventUploadItems", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 80, name: "bPreventUploadSurvivors", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 81, name: "bPreventMateBoost", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 82, name: "bPreventStructurePainting", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 83, name: "MaxTamedDinos", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 84, name: "PlayerListString", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 85, name: "GlobalSpoilingTimeMultiplier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 86, name: "GlobalItemDecompositionTimeMultiplier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 87, name: "MaxNumberOfPlayersInTribe", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 88, name: "TribeSlotReuseCooldown", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 89, name: "GlobalCorpseDecompositionTimeMultiplier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 90, name: "EggHatchSpeedMultiplier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 91, name: "ActiveEvent", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 92, name: "bAllowPaintingWithoutResources", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 93, name: "bEnableExtraStructurePreventionVolumes", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 94, name: "OverrideItemCraftingCosts", prop_class: "ArrayProperty", detail: "StructProperty(ItemCraftingCostOverride)", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 95, name: "OverrideItemMaxQuantity", prop_class: "ArrayProperty", detail: "StructProperty(ItemMaxItemQuantityOverride)", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 96, name: "LastServerSaveTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 97, name: "ServerSaveInterval", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 98, name: "TribeNameChangeCooldown", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 99, name: "PlatformSaddleBuildAreaBoundsMultiplier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 100, name: "bAlwaysAllowStructurePickup", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 101, name: "StructurePickupTimeAfterPlacement", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 102, name: "StructurePickupHoldDuration", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 103, name: "bAllowIntegratedSPlusStructures", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 104, name: "bAllowHideDamageSourceFromLogs", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 105, name: "GreaterRiftActivationMultiplier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 106, name: "ShowAnniversaryContent", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 107, name: "bPreventFloatingFoundationsInAir", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 108, name: "LevelExperienceRampOverrides", prop_class: "ArrayProperty", detail: "StructProperty(LevelExperienceRamp)", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 109, name: "OverrideEngramEntries", prop_class: "ArrayProperty", detail: "StructProperty(EngramEntryOverride)", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 110, name: "PreventDinoTameClassNames", prop_class: "ArrayProperty", detail: "StrProperty", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 111, name: "ListenServerTetherDistanceMultiplier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 112, name: "PGMapName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 113, name: "SupportedSpawnRegions", prop_class: "ArrayProperty", detail: "IntProperty", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 114, name: "StructureDamageRepairCooldown", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 115, name: "bForceAllStructureLocking", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 116, name: "bAllowCustomRecipes", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 117, name: "bAllowRaidDinoFeeding", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 118, name: "CustomRecipeEffectivenessMultiplier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 119, name: "CustomRecipeSkillMultiplier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 120, name: "ExtinctionEventTimeInterval", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 121, name: "RTSModeNumSelectableDinosScale", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 122, name: "RTSMaxRangeFromPlayerCharacterScale", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 123, name: "ExtinctionEventSecondsRemaining", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 124, name: "bDoExtinctionEvent", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 125, name: "DestroyTamesOverLevelClamp", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 126, name: "InventoryComponentAppends", prop_class: "ArrayProperty", detail: "StructProperty(InventoryComponentDefaultItemsAppend)", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 127, name: "bPreventOfflinePvP", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 128, name: "bPvPDinoDecay", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 129, name: "bAllowUnclaimDinosConfig", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 130, name: "bForceUseInventoryAppends", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 131, name: "bOverideStructurePlatformPrevention", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 132, name: "ItemStackSizeMultiplier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 133, name: "PreventOfflinePvPLiveTeams", prop_class: "ArrayProperty", detail: "IntProperty", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 134, name: "PreventOfflinePvPExpiringTeams", prop_class: "ArrayProperty", detail: "IntProperty", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 135, name: "PreventOfflinePvPExpiringTimes", prop_class: "ArrayProperty", detail: "DoubleProperty", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 136, name: "bAllowAnyoneBabyImprintCuddle", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 137, name: "bDisableImprintDinoBuff", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 138, name: "MaxPersonalTamedDinos", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 139, name: "ClusterId", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 140, name: "ServerSessionName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 141, name: "bPreventTribeAlliances", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 142, name: "bPvEAllowStructuresAtSupplyDrops", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 143, name: "MinimumDinoReuploadInterval", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 144, name: "HairGrowthSpeedMultiplier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 145, name: "FastDecayInterval", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 146, name: "bAllowMultipleAttachedC4", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 147, name: "bCrossARKAllowForeignDinoDownloads", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 148, name: "bUseCorpseLocator", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 149, name: "bDisableStructurePlacementCollision", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 150, name: "bUseSingleplayerSettings", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 151, name: "bAllowPlatformSaddleMultiFloors", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 152, name: "bPreventSpawnAnimations", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 153, name: "MaxAlliancesPerTribe", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 154, name: "MaxTribesPerAlliance", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 155, name: "bIsLegacyServer", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 156, name: "bDisableDinoDecayClaiming", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 157, name: "UseStructurePreventionVolumeTag", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 158, name: "MaxStructuresInSmallRadius", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 159, name: "RadiusStructuresInSmallRadius", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 160, name: "bUseTameLimitForStructuresOnly", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 161, name: "bLimitTurretsInRange", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 162, name: "LimitTurretsRange", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 163, name: "LimitTurretsNum", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 164, name: "bForceAllowAllStructures", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 165, name: "bShowCreativeMode", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 166, name: "PassiveTameIntervalMultiplier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 167, name: "UniqueDinos", prop_class: "ArrayProperty", detail: "ClassProperty", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 168, name: "MinimumUniqueDownloadInterval", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 169, name: "MaximumUniqueDownloadInterval", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 170, name: "bIgnoreStructuresPreventionVolumes", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 171, name: "bPreventOutOfTribePinCodeUse", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 172, name: "UniqueDownloads", prop_class: "ArrayProperty", detail: "StructProperty(DinoDownloadData)", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 173, name: "GameDataSets", prop_class: "ArrayProperty", detail: "StructProperty(DataSet)", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 174, name: "bIgnoreLimitMaxStructuresInRangeTypeFlag", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 175, name: "bAllowLowGravitySpin", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 176, name: "WorldBuffPersistantDatas", prop_class: "ArrayProperty", detail: "StructProperty(WorldBuffPersistantData)", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 177, name: "TurretCopySettingsCooldown", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 178, name: "BaseHexagonRewardMultiplier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 179, name: "HexagonRewardMultiplier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 180, name: "HexagonCostMultiplier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 181, name: "bDisableHexagonStore", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 182, name: "bHexStoreAllowOnlyEngramTradeOption", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 183, name: "bAllowFlyerSpeedLeveling", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 184, name: "PreventBreedingForClassNames", prop_class: "ArrayProperty", detail: "StrProperty", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 185, name: "PreventTransferForClassNames", prop_class: "ArrayProperty", detail: "StrProperty", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 186, name: "LiveTuningOverloadChunks", prop_class: "ArrayProperty", detail: "StrProperty", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 187, name: "EnvironmentIndex", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 188, name: "NextEnvironmentIndex", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 189, name: "NextMutagenTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 190, name: "OverrideMaxExperiencePointsPlayer", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 191, name: "OverrideMaxExperiencePointsDino", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 192, name: "bDisableCustomFoldersInTributeInventories", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 193, name: "bDisableRailgunPVP", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 194, name: "MinimumTimebetweeninventoryRetrieval", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
];
const RPCS_DINO_CHARACTER_BP_C: &[GenRpc] = &[];
const FIELDS_DINO_CHARACTER_BP_C: &[GenField] = &[
    GenField { handle: 1, name: "bHidden", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 2, name: "bTearOff", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 3, name: "bReplicateMovement", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 4, name: "RemoteRole", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x3 },
    GenField { handle: 5, name: "Owner", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 6, name: "ReplicatedMovement", prop_class: "StructProperty", detail: "RepMovement", array_index: 0, condition: 6, flags: 0x3 },
    GenField { handle: 7, name: "AttachmentReplication.AttachParent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 8, name: "AttachmentReplication.LocationOffset", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 9, name: "AttachmentReplication.RelativeScale3D", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 10, name: "AttachmentReplication.RotationOffset", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 11, name: "AttachmentReplication.AttachSocket", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 12, name: "AttachmentReplication.AttachComponent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 13, name: "Role", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 14, name: "bCanBeDamaged", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 15, name: "TargetingTeam", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 16, name: "Instigator", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 17, name: "PlayerState", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 18, name: "RemoteViewPitch", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 3, flags: 0x3 },
    GenField { handle: 19, name: "Controller", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 20, name: "TetherActor", prop_class: "WeakObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 21, name: "TetherRadius", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 22, name: "TetherHeight", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 23, name: "ReplicatedBasedMovement.MovementBase", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 24, name: "ReplicatedBasedMovement.BoneName", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 25, name: "ReplicatedBasedMovement.Location", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 26, name: "ReplicatedBasedMovement.Rotation", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 27, name: "ReplicatedBasedMovement.bServerHasBaseComponent", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 28, name: "ReplicatedBasedMovement.bRelativeRotation", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 29, name: "ReplicatedBasedMovement.bServerHasVelocity", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 30, name: "ReplicatedMovementMode", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 31, name: "bIsProne", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 32, name: "bIsCrouched", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 33, name: "JumpMaxHoldTime", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 34, name: "LastMovementDesiredRotation", prop_class: "StructProperty", detail: "Rotator_NetQuantizeSmartPitch", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 35, name: "RepRootMotion.AnimMontage", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 36, name: "RepRootMotion.Position", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 37, name: "RepRootMotion.Location", prop_class: "StructProperty", detail: "Vector_NetQuantize10", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 38, name: "RepRootMotion.Rotation", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 39, name: "RepRootMotion.MovementBase", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 40, name: "RepRootMotion.MovementBaseBoneName", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 41, name: "RepRootMotion.bRelativePosition", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 42, name: "RepRootMotion.bRelativeRotation", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 43, name: "TribeName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 44, name: "DraggedCharacter", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 45, name: "DraggingCharacter", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 46, name: "bIsBeingDragged", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 47, name: "bIsDragging", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 48, name: "bIsDraggingWithGrapHook", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 49, name: "bIsSleeping", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 50, name: "bRemoteRunning", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 51, name: "bCanIgnoreWater", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 52, name: "bIsDead", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 53, name: "bIsImmobilized", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 54, name: "bHasDynamicBase", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 55, name: "bReadyToPoop", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 56, name: "bIsAtMaxInventoryItems", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 57, name: "ReplicatedCurrentHealth", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 58, name: "ReplicatedMaxHealth", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 59, name: "ReplicatedCurrentTorpor", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 60, name: "ReplicatedMaxTorpor", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 61, name: "bSleepingDisableRagdoll", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 62, name: "ServerTargetCarriedYaw", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 63, name: "NetDynamicMusicSound", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 64, name: "MountedDino", prop_class: "WeakObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 65, name: "ReplicatedRagdollPositions", prop_class: "ArrayProperty", detail: "StructProperty(Vector_NetQuantize)", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 66, name: "ReplicatedRagdollRotations", prop_class: "ArrayProperty", detail: "StructProperty(Rotator_NetQuantize)", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 67, name: "CorpseDestructionTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 68, name: "PaintingComponent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 69, name: "TribeGroupInventoryRank", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 70, name: "bUnderwaterWalkingToggledOn", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 71, name: "bUnderwaterWalkingEnabled", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 72, name: "CurrentWaterPressureAcclimation", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 73, name: "CurrentWaterPressureZone", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 74, name: "TamerString", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 75, name: "TamedName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 76, name: "Rider", prop_class: "WeakObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 77, name: "SaddleItemClass", prop_class: "ClassProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 78, name: "CarriedCharacter", prop_class: "WeakObjectProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 79, name: "PassengerPerSeat", prop_class: "ArrayProperty", detail: "WeakObjectProperty", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 80, name: "bIsFlying", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 81, name: "bIsWakingTame", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 82, name: "bIsCharging", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 83, name: "bCheatForceTameRide", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 84, name: "bIsFemale", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 85, name: "bEnableTamedMating", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 86, name: "bCollectVictimItems", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 87, name: "bEnableTamedWandering", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 88, name: "bTamingHasFood", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 89, name: "bReachedMaxStructures", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 90, name: "bIsRepairing", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 91, name: "bIsBaby", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 92, name: "bBonesHidden", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 93, name: "bEggBoosted", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 94, name: "bIsHeldJumpSlowFalling", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 95, name: "bIsNursing", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 96, name: "bIsImprinting", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 97, name: "BabyGestationProgress", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 98, name: "BabyAge", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 99, name: "ColorSetIndices", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 100, name: "ColorSetIndices[1]", prop_class: "ByteProperty", detail: "-", array_index: 1, condition: 0, flags: 0x2 },
    GenField { handle: 101, name: "ColorSetIndices[2]", prop_class: "ByteProperty", detail: "-", array_index: 2, condition: 0, flags: 0x2 },
    GenField { handle: 102, name: "ColorSetIndices[3]", prop_class: "ByteProperty", detail: "-", array_index: 3, condition: 0, flags: 0x2 },
    GenField { handle: 103, name: "ColorSetIndices[4]", prop_class: "ByteProperty", detail: "-", array_index: 4, condition: 0, flags: 0x2 },
    GenField { handle: 104, name: "ColorSetIndices[5]", prop_class: "ByteProperty", detail: "-", array_index: 5, condition: 0, flags: 0x2 },
    GenField { handle: 105, name: "Target", prop_class: "WeakObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 106, name: "TamedFollowTarget", prop_class: "WeakObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 107, name: "TamedLandTarget", prop_class: "WeakObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 108, name: "RequiredTameAffinity", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 109, name: "TamedAITargetingRange", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 110, name: "CurrentTameAffinity", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 111, name: "TameIneffectivenessModifier", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 112, name: "TamingTeamID", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 113, name: "OwningPlayerID", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 114, name: "OwningPlayerName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 115, name: "DinoID1", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 116, name: "DinoID2", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 117, name: "TamedAggressionLevel", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 118, name: "LastInAllyRangeTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 119, name: "AttackMyTargetForPlayerController", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 120, name: "SaddleStruct.Saddle", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 121, name: "SaddleStruct.SkeletalMesh", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 122, name: "SaddleStruct.ItemID1", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 123, name: "SaddleStruct.ItemID2", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 124, name: "SaddleStruct.bJustRemoved", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 125, name: "RiderSocketName", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 126, name: "NextAllowedMatingTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 127, name: "MatingProgress", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 128, name: "LastMatingNotificationTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 129, name: "MatingWithDino", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 130, name: "GangCount", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 131, name: "WildRandomScale", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 132, name: "bAllowPublicSeating", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 133, name: "TribeGroupPetOrderingRank", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 134, name: "TribeGroupPetRidingRank", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 135, name: "FollowStoppingDistance", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 136, name: "ImprinterName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 137, name: "ImprinterPlayerDataID", prop_class: "UInt64Property", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 138, name: "BabyNextCuddleTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 139, name: "BabyCuddleType", prop_class: "ByteProperty", detail: "5:EBabyCuddleType", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 140, name: "BabyCuddleFood", prop_class: "ClassProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 141, name: "bTamedAIAllowSpecialAttacks", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 142, name: "bIgnoreAllWhistles", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 143, name: "bNeutered", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 144, name: "bDisableHarvesting", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 145, name: "bIsCloneDino", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 146, name: "bIsInTurretMode", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 147, name: "bIgnoreAllyLook", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 148, name: "bOnlyTargetConscious", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 149, name: "bPassiveFlee", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 150, name: "bIsLatched", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 151, name: "bIsLatchedDownward", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 152, name: "bIsLatching", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 153, name: "bRotateToFaceLatchingObject", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 154, name: "bIsTemporaryMissionDino", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 155, name: "bIsHordeDino", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 156, name: "bForcePreventInventoryAccess", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 157, name: "LastMovementDesiredRotation_MountedWeaponry", prop_class: "StructProperty", detail: "Rotator_NetQuantizeSmartPitch", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 158, name: "DinoDownloadedAtTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 159, name: "UploadedFromServerName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 160, name: "UploadEarliestValidTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 161, name: "CustomReplicatedData", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 162, name: "NextAllowedBedUseTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 163, name: "MutagenApplied", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 164, name: "bForceDisableClientGravitySim", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 165, name: "bHasPlayerController", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
];
const RPCS_DODO_CHARACTER_BP_C: &[GenRpc] = &[];
const FIELDS_DODO_CHARACTER_BP_C: &[GenField] = &[];
const P_PLAYERPAWNTEST_C_CLIENTSHOWHUDNOTIFICATION: &[GenParam] = &[
    GenParam { name: "Text", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Color", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "LifetimeSeconds", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "DisplayScale", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "SoundToPlay", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_PLAYERPAWNTEST_C_NETCLIENTASCEND: &[GenParam] = &[
    GenParam { name: "AscendIndex", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bImmediateAscend", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const RPCS_PLAYERPAWNTEST_C: &[GenRpc] = &[
    GenRpc { field_net_index: 209, name: "ClientShowHUDNotification", flags: 0x0d000040, params: P_PLAYERPAWNTEST_C_CLIENTSHOWHUDNOTIFICATION },
    GenRpc { field_net_index: 211, name: "NetClientAscend", flags: 0x0d0000c0, params: P_PLAYERPAWNTEST_C_NETCLIENTASCEND },
    GenRpc { field_net_index: 212, name: "NetClientPreLoadAcension", flags: 0x0d0000c0, params: &[] },
];
const FIELDS_PLAYERPAWNTEST_C: &[GenField] = &[
    GenField { handle: 0, name: "bUnlockedAllExplorerNotes", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "GeneralizedUnlockedAchievementTags", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "NumAscensions", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "NumAscensionsAb", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "NumAscensionsAquatica", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "NumAscensionsExt", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "NumAscensionsGen2", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "NumAscensionsGenesis", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "NumAscensionsScorched", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "NumChibiLevelUps", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "RestrictedLevelsBasedOnUnobtainedGeneralizedAchievementTags", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const RPCS_PLAYERPAWNTEST_MALE_C: &[GenRpc] = &[];
const FIELDS_PLAYERPAWNTEST_MALE_C: &[GenField] = &[
    GenField { handle: 1, name: "bHidden", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 2, name: "bTearOff", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 3, name: "bReplicateMovement", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 4, name: "RemoteRole", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x3 },
    GenField { handle: 5, name: "Owner", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 6, name: "ReplicatedMovement", prop_class: "StructProperty", detail: "RepMovement", array_index: 0, condition: 6, flags: 0x3 },
    GenField { handle: 7, name: "AttachmentReplication.AttachParent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 8, name: "AttachmentReplication.LocationOffset", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 9, name: "AttachmentReplication.RelativeScale3D", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 10, name: "AttachmentReplication.RotationOffset", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 11, name: "AttachmentReplication.AttachSocket", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 12, name: "AttachmentReplication.AttachComponent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 13, name: "Role", prop_class: "ByteProperty", detail: "5:ENetRole", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 14, name: "bCanBeDamaged", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 15, name: "TargetingTeam", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 16, name: "Instigator", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 17, name: "PlayerState", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 18, name: "RemoteViewPitch", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 3, flags: 0x3 },
    GenField { handle: 19, name: "Controller", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 20, name: "TetherActor", prop_class: "WeakObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 21, name: "TetherRadius", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 22, name: "TetherHeight", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 23, name: "ReplicatedBasedMovement.MovementBase", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 24, name: "ReplicatedBasedMovement.BoneName", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 25, name: "ReplicatedBasedMovement.Location", prop_class: "StructProperty", detail: "Vector_NetQuantize100", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 26, name: "ReplicatedBasedMovement.Rotation", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 27, name: "ReplicatedBasedMovement.bServerHasBaseComponent", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 28, name: "ReplicatedBasedMovement.bRelativeRotation", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 29, name: "ReplicatedBasedMovement.bServerHasVelocity", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 30, name: "ReplicatedMovementMode", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 31, name: "bIsProne", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 32, name: "bIsCrouched", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 33, name: "JumpMaxHoldTime", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 34, name: "LastMovementDesiredRotation", prop_class: "StructProperty", detail: "Rotator_NetQuantizeSmartPitch", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 35, name: "RepRootMotion.AnimMontage", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 36, name: "RepRootMotion.Position", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 37, name: "RepRootMotion.Location", prop_class: "StructProperty", detail: "Vector_NetQuantize10", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 38, name: "RepRootMotion.Rotation", prop_class: "StructProperty", detail: "Rotator", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 39, name: "RepRootMotion.MovementBase", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 40, name: "RepRootMotion.MovementBaseBoneName", prop_class: "NameProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 41, name: "RepRootMotion.bRelativePosition", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 42, name: "RepRootMotion.bRelativeRotation", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 43, name: "TribeName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 44, name: "DraggedCharacter", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 45, name: "DraggingCharacter", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 46, name: "bIsBeingDragged", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 47, name: "bIsDragging", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 48, name: "bIsDraggingWithGrapHook", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 49, name: "bIsSleeping", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 50, name: "bRemoteRunning", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 51, name: "bCanIgnoreWater", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
    GenField { handle: 52, name: "bIsDead", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 53, name: "bIsImmobilized", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 54, name: "bHasDynamicBase", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 55, name: "bReadyToPoop", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 56, name: "bIsAtMaxInventoryItems", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 57, name: "ReplicatedCurrentHealth", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 58, name: "ReplicatedMaxHealth", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 59, name: "ReplicatedCurrentTorpor", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 60, name: "ReplicatedMaxTorpor", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 61, name: "bSleepingDisableRagdoll", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 62, name: "ServerTargetCarriedYaw", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 63, name: "NetDynamicMusicSound", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 64, name: "MountedDino", prop_class: "WeakObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 65, name: "ReplicatedRagdollPositions", prop_class: "ArrayProperty", detail: "StructProperty(Vector_NetQuantize)", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 66, name: "ReplicatedRagdollRotations", prop_class: "ArrayProperty", detail: "StructProperty(Rotator_NetQuantize)", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 67, name: "CorpseDestructionTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 68, name: "PaintingComponent", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 69, name: "TribeGroupInventoryRank", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 70, name: "bUnderwaterWalkingToggledOn", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 71, name: "bUnderwaterWalkingEnabled", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 72, name: "CurrentWaterPressureAcclimation", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 73, name: "CurrentWaterPressureZone", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 74, name: "VivoxUsername", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 75, name: "CurrentVoiceModeAsUInt32", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 76, name: "VoiceModeForCullingTests", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 77, name: "bIsTargeting", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 3, flags: 0x3 },
    GenField { handle: 78, name: "bIsCrafting", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 79, name: "bIsClimbing", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 80, name: "bIsViewingInventory", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 81, name: "bUseAlternateFallBlendspace", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 82, name: "bPlaySpawnAnim", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 83, name: "bPlayFirstSpawnAnim", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 84, name: "bNoPhysics", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 85, name: "PlayerName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 86, name: "PlatformProfileName", prop_class: "StrProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 87, name: "PlatformProfileID", prop_class: "StructProperty", detail: "UniqueNetIdRepl", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 88, name: "ServerSeatedViewRotationYaw", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 89, name: "ServerSeatedViewRotationPitch", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 90, name: "CurrentWeapon", prop_class: "ObjectProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 91, name: "LinkedPlayerDataID", prop_class: "UInt64Property", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 92, name: "bHatHidden", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 93, name: "bIsConnected", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 94, name: "bLockedToSeatingStructure", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 95, name: "bForceBuffAimOverride", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 96, name: "bPreventAllWeapons", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 97, name: "BodyColors.R", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 98, name: "BodyColors.G", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 99, name: "BodyColors.B", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 100, name: "BodyColors.A", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 101, name: "BodyColors.R[1]", prop_class: "FloatProperty", detail: "-", array_index: 1, condition: 1, flags: 0x3 },
    GenField { handle: 102, name: "BodyColors.G[1]", prop_class: "FloatProperty", detail: "-", array_index: 1, condition: 1, flags: 0x3 },
    GenField { handle: 103, name: "BodyColors.B[1]", prop_class: "FloatProperty", detail: "-", array_index: 1, condition: 1, flags: 0x3 },
    GenField { handle: 104, name: "BodyColors.A[1]", prop_class: "FloatProperty", detail: "-", array_index: 1, condition: 1, flags: 0x3 },
    GenField { handle: 105, name: "BodyColors.R[2]", prop_class: "FloatProperty", detail: "-", array_index: 2, condition: 1, flags: 0x3 },
    GenField { handle: 106, name: "BodyColors.G[2]", prop_class: "FloatProperty", detail: "-", array_index: 2, condition: 1, flags: 0x3 },
    GenField { handle: 107, name: "BodyColors.B[2]", prop_class: "FloatProperty", detail: "-", array_index: 2, condition: 1, flags: 0x3 },
    GenField { handle: 108, name: "BodyColors.A[2]", prop_class: "FloatProperty", detail: "-", array_index: 2, condition: 1, flags: 0x3 },
    GenField { handle: 109, name: "BodyColors.R[3]", prop_class: "FloatProperty", detail: "-", array_index: 3, condition: 1, flags: 0x3 },
    GenField { handle: 110, name: "BodyColors.G[3]", prop_class: "FloatProperty", detail: "-", array_index: 3, condition: 1, flags: 0x3 },
    GenField { handle: 111, name: "BodyColors.B[3]", prop_class: "FloatProperty", detail: "-", array_index: 3, condition: 1, flags: 0x3 },
    GenField { handle: 112, name: "BodyColors.A[3]", prop_class: "FloatProperty", detail: "-", array_index: 3, condition: 1, flags: 0x3 },
    GenField { handle: 113, name: "FacialHairIndex", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 114, name: "HeadHairIndex", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 115, name: "RawBoneModifiers", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 116, name: "RawBoneModifiers[1]", prop_class: "FloatProperty", detail: "-", array_index: 1, condition: 1, flags: 0x3 },
    GenField { handle: 117, name: "RawBoneModifiers[2]", prop_class: "FloatProperty", detail: "-", array_index: 2, condition: 1, flags: 0x3 },
    GenField { handle: 118, name: "RawBoneModifiers[3]", prop_class: "FloatProperty", detail: "-", array_index: 3, condition: 1, flags: 0x3 },
    GenField { handle: 119, name: "RawBoneModifiers[4]", prop_class: "FloatProperty", detail: "-", array_index: 4, condition: 1, flags: 0x3 },
    GenField { handle: 120, name: "RawBoneModifiers[5]", prop_class: "FloatProperty", detail: "-", array_index: 5, condition: 1, flags: 0x3 },
    GenField { handle: 121, name: "RawBoneModifiers[6]", prop_class: "FloatProperty", detail: "-", array_index: 6, condition: 1, flags: 0x3 },
    GenField { handle: 122, name: "RawBoneModifiers[7]", prop_class: "FloatProperty", detail: "-", array_index: 7, condition: 1, flags: 0x3 },
    GenField { handle: 123, name: "RawBoneModifiers[8]", prop_class: "FloatProperty", detail: "-", array_index: 8, condition: 1, flags: 0x3 },
    GenField { handle: 124, name: "RawBoneModifiers[9]", prop_class: "FloatProperty", detail: "-", array_index: 9, condition: 1, flags: 0x3 },
    GenField { handle: 125, name: "RawBoneModifiers[10]", prop_class: "FloatProperty", detail: "-", array_index: 10, condition: 1, flags: 0x3 },
    GenField { handle: 126, name: "RawBoneModifiers[11]", prop_class: "FloatProperty", detail: "-", array_index: 11, condition: 1, flags: 0x3 },
    GenField { handle: 127, name: "RawBoneModifiers[12]", prop_class: "FloatProperty", detail: "-", array_index: 12, condition: 1, flags: 0x3 },
    GenField { handle: 128, name: "RawBoneModifiers[13]", prop_class: "FloatProperty", detail: "-", array_index: 13, condition: 1, flags: 0x3 },
    GenField { handle: 129, name: "RawBoneModifiers[14]", prop_class: "FloatProperty", detail: "-", array_index: 14, condition: 1, flags: 0x3 },
    GenField { handle: 130, name: "RawBoneModifiers[15]", prop_class: "FloatProperty", detail: "-", array_index: 15, condition: 1, flags: 0x3 },
    GenField { handle: 131, name: "RawBoneModifiers[16]", prop_class: "FloatProperty", detail: "-", array_index: 16, condition: 1, flags: 0x3 },
    GenField { handle: 132, name: "RawBoneModifiers[17]", prop_class: "FloatProperty", detail: "-", array_index: 17, condition: 1, flags: 0x3 },
    GenField { handle: 133, name: "RawBoneModifiers[18]", prop_class: "FloatProperty", detail: "-", array_index: 18, condition: 1, flags: 0x3 },
    GenField { handle: 134, name: "RawBoneModifiers[19]", prop_class: "FloatProperty", detail: "-", array_index: 19, condition: 1, flags: 0x3 },
    GenField { handle: 135, name: "RawBoneModifiers[20]", prop_class: "FloatProperty", detail: "-", array_index: 20, condition: 1, flags: 0x3 },
    GenField { handle: 136, name: "RawBoneModifiers[21]", prop_class: "FloatProperty", detail: "-", array_index: 21, condition: 1, flags: 0x3 },
    GenField { handle: 137, name: "UniqueNetIdTypeHash", prop_class: "UInt32Property", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 138, name: "bIsServerAdmin", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 139, name: "PlayerBadgeGroup", prop_class: "ByteProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 140, name: "PercentOfFullFacialHairGrowth", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 141, name: "PercentOfFullHeadHairGrowth", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 142, name: "ReplicatedWeight", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 143, name: "LocalDiedAtTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 144, name: "UploadEarliestValidTime", prop_class: "DoubleProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 145, name: "PlayerHexagonCount", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 146, name: "MerpersonAttribute", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 147, name: "NumAscensions", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 148, name: "NumAscensionsAb", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 149, name: "NumAscensionsExt", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 150, name: "NumChibiLevelUps", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 151, name: "NumAscensionsGenesis", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 152, name: "NumAscensionsGen2", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 153, name: "bUnlockedAllExplorerNotes", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 154, name: "RestrictedLevelsBasedOnUnobtainedGeneralizedAchievementTags", prop_class: "ArrayProperty", detail: "IntProperty", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 155, name: "GeneralizedUnlockedAchievementTags", prop_class: "ArrayProperty", detail: "NameProperty", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 156, name: "NumAscensionsScorched", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
    GenField { handle: 157, name: "NumAscensionsAquatica", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 1, flags: 0x3 },
];
const RPCS_PLAYERPAWNTEST_CHILD_C: &[GenRpc] = &[];
const FIELDS_PLAYERPAWNTEST_CHILD_C: &[GenField] = &[];
const RPCS_PLAYERCHARACTERSTATUSCOMPONENT_BP_C: &[GenRpc] = &[];
const FIELDS_PLAYERCHARACTERSTATUSCOMPONENT_BP_C: &[GenField] = &[
    GenField { handle: 1, name: "bIsActive", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 2, name: "bReplicates", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 3, name: "MaxStatusValues", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 5, flags: 0x3 },
    GenField { handle: 4, name: "MaxStatusValues[1]", prop_class: "FloatProperty", detail: "-", array_index: 1, condition: 5, flags: 0x3 },
    GenField { handle: 5, name: "MaxStatusValues[2]", prop_class: "FloatProperty", detail: "-", array_index: 2, condition: 5, flags: 0x3 },
    GenField { handle: 6, name: "MaxStatusValues[3]", prop_class: "FloatProperty", detail: "-", array_index: 3, condition: 5, flags: 0x3 },
    GenField { handle: 7, name: "MaxStatusValues[4]", prop_class: "FloatProperty", detail: "-", array_index: 4, condition: 5, flags: 0x3 },
    GenField { handle: 8, name: "MaxStatusValues[5]", prop_class: "FloatProperty", detail: "-", array_index: 5, condition: 5, flags: 0x3 },
    GenField { handle: 9, name: "MaxStatusValues[6]", prop_class: "FloatProperty", detail: "-", array_index: 6, condition: 5, flags: 0x3 },
    GenField { handle: 10, name: "MaxStatusValues[7]", prop_class: "FloatProperty", detail: "-", array_index: 7, condition: 5, flags: 0x3 },
    GenField { handle: 11, name: "MaxStatusValues[8]", prop_class: "FloatProperty", detail: "-", array_index: 8, condition: 5, flags: 0x3 },
    GenField { handle: 12, name: "MaxStatusValues[9]", prop_class: "FloatProperty", detail: "-", array_index: 9, condition: 5, flags: 0x3 },
    GenField { handle: 13, name: "MaxStatusValues[10]", prop_class: "FloatProperty", detail: "-", array_index: 10, condition: 5, flags: 0x3 },
    GenField { handle: 14, name: "MaxStatusValues[11]", prop_class: "FloatProperty", detail: "-", array_index: 11, condition: 5, flags: 0x3 },
    GenField { handle: 15, name: "bAllowLevelUps", prop_class: "BoolProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 16, name: "BaseCharacterLevel", prop_class: "IntProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 17, name: "ExtraCharacterLevel", prop_class: "UInt16Property", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 18, name: "ReplicatedExperiencePoints", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 19, name: "HypoCharacterInsulationValue", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 5, flags: 0x3 },
    GenField { handle: 20, name: "HyperCharacterInsulationValue", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 5, flags: 0x3 },
    GenField { handle: 21, name: "StatusValueModifierDescriptionIndices", prop_class: "ArrayProperty", detail: "ByteProperty", array_index: 0, condition: 5, flags: 0x3 },
    GenField { handle: 22, name: "AdditionalStatusValues", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 5, flags: 0x3 },
    GenField { handle: 23, name: "AdditionalStatusValues[1]", prop_class: "FloatProperty", detail: "-", array_index: 1, condition: 5, flags: 0x3 },
    GenField { handle: 24, name: "AdditionalStatusValues[2]", prop_class: "FloatProperty", detail: "-", array_index: 2, condition: 5, flags: 0x3 },
    GenField { handle: 25, name: "AdditionalStatusValues[3]", prop_class: "FloatProperty", detail: "-", array_index: 3, condition: 5, flags: 0x3 },
    GenField { handle: 26, name: "AdditionalStatusValues[4]", prop_class: "FloatProperty", detail: "-", array_index: 4, condition: 5, flags: 0x3 },
    GenField { handle: 27, name: "AdditionalStatusValues[5]", prop_class: "FloatProperty", detail: "-", array_index: 5, condition: 5, flags: 0x3 },
    GenField { handle: 28, name: "AdditionalStatusValues[6]", prop_class: "FloatProperty", detail: "-", array_index: 6, condition: 5, flags: 0x3 },
    GenField { handle: 29, name: "AdditionalStatusValues[7]", prop_class: "FloatProperty", detail: "-", array_index: 7, condition: 5, flags: 0x3 },
    GenField { handle: 30, name: "AdditionalStatusValues[8]", prop_class: "FloatProperty", detail: "-", array_index: 8, condition: 5, flags: 0x3 },
    GenField { handle: 31, name: "AdditionalStatusValues[9]", prop_class: "FloatProperty", detail: "-", array_index: 9, condition: 5, flags: 0x3 },
    GenField { handle: 32, name: "AdditionalStatusValues[10]", prop_class: "FloatProperty", detail: "-", array_index: 10, condition: 5, flags: 0x3 },
    GenField { handle: 33, name: "AdditionalStatusValues[11]", prop_class: "FloatProperty", detail: "-", array_index: 11, condition: 5, flags: 0x3 },
    GenField { handle: 34, name: "ReplicatedCurrentStatusValues", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 5, flags: 0x3 },
    GenField { handle: 35, name: "ReplicatedCurrentStatusValues[1]", prop_class: "FloatProperty", detail: "-", array_index: 1, condition: 5, flags: 0x3 },
    GenField { handle: 36, name: "ReplicatedCurrentStatusValues[2]", prop_class: "FloatProperty", detail: "-", array_index: 2, condition: 5, flags: 0x3 },
    GenField { handle: 37, name: "ReplicatedCurrentStatusValues[3]", prop_class: "FloatProperty", detail: "-", array_index: 3, condition: 5, flags: 0x3 },
    GenField { handle: 38, name: "ReplicatedCurrentStatusValues[4]", prop_class: "FloatProperty", detail: "-", array_index: 4, condition: 5, flags: 0x3 },
    GenField { handle: 39, name: "ReplicatedCurrentStatusValues[5]", prop_class: "FloatProperty", detail: "-", array_index: 5, condition: 5, flags: 0x3 },
    GenField { handle: 40, name: "ReplicatedCurrentStatusValues[6]", prop_class: "FloatProperty", detail: "-", array_index: 6, condition: 5, flags: 0x3 },
    GenField { handle: 41, name: "ReplicatedCurrentStatusValues[7]", prop_class: "FloatProperty", detail: "-", array_index: 7, condition: 5, flags: 0x3 },
    GenField { handle: 42, name: "ReplicatedCurrentStatusValues[8]", prop_class: "FloatProperty", detail: "-", array_index: 8, condition: 5, flags: 0x3 },
    GenField { handle: 43, name: "ReplicatedCurrentStatusValues[9]", prop_class: "FloatProperty", detail: "-", array_index: 9, condition: 5, flags: 0x3 },
    GenField { handle: 44, name: "ReplicatedCurrentStatusValues[10]", prop_class: "FloatProperty", detail: "-", array_index: 10, condition: 5, flags: 0x3 },
    GenField { handle: 45, name: "ReplicatedCurrentStatusValues[11]", prop_class: "FloatProperty", detail: "-", array_index: 11, condition: 5, flags: 0x3 },
    GenField { handle: 46, name: "ReplicatedGlobalMaxStatusValues", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 47, name: "ReplicatedGlobalMaxStatusValues[1]", prop_class: "FloatProperty", detail: "-", array_index: 1, condition: 4, flags: 0x3 },
    GenField { handle: 48, name: "ReplicatedGlobalMaxStatusValues[2]", prop_class: "FloatProperty", detail: "-", array_index: 2, condition: 4, flags: 0x3 },
    GenField { handle: 49, name: "ReplicatedGlobalMaxStatusValues[3]", prop_class: "FloatProperty", detail: "-", array_index: 3, condition: 4, flags: 0x3 },
    GenField { handle: 50, name: "ReplicatedGlobalMaxStatusValues[4]", prop_class: "FloatProperty", detail: "-", array_index: 4, condition: 4, flags: 0x3 },
    GenField { handle: 51, name: "ReplicatedGlobalMaxStatusValues[5]", prop_class: "FloatProperty", detail: "-", array_index: 5, condition: 4, flags: 0x3 },
    GenField { handle: 52, name: "ReplicatedGlobalMaxStatusValues[6]", prop_class: "FloatProperty", detail: "-", array_index: 6, condition: 4, flags: 0x3 },
    GenField { handle: 53, name: "ReplicatedGlobalMaxStatusValues[7]", prop_class: "FloatProperty", detail: "-", array_index: 7, condition: 4, flags: 0x3 },
    GenField { handle: 54, name: "ReplicatedGlobalMaxStatusValues[8]", prop_class: "FloatProperty", detail: "-", array_index: 8, condition: 4, flags: 0x3 },
    GenField { handle: 55, name: "ReplicatedGlobalMaxStatusValues[9]", prop_class: "FloatProperty", detail: "-", array_index: 9, condition: 4, flags: 0x3 },
    GenField { handle: 56, name: "ReplicatedGlobalMaxStatusValues[10]", prop_class: "FloatProperty", detail: "-", array_index: 10, condition: 4, flags: 0x3 },
    GenField { handle: 57, name: "ReplicatedGlobalMaxStatusValues[11]", prop_class: "FloatProperty", detail: "-", array_index: 11, condition: 4, flags: 0x3 },
    GenField { handle: 58, name: "ReplicatedBaseLevelMaxStatusValues", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 5, flags: 0x3 },
    GenField { handle: 59, name: "ReplicatedBaseLevelMaxStatusValues[1]", prop_class: "FloatProperty", detail: "-", array_index: 1, condition: 5, flags: 0x3 },
    GenField { handle: 60, name: "ReplicatedBaseLevelMaxStatusValues[2]", prop_class: "FloatProperty", detail: "-", array_index: 2, condition: 5, flags: 0x3 },
    GenField { handle: 61, name: "ReplicatedBaseLevelMaxStatusValues[3]", prop_class: "FloatProperty", detail: "-", array_index: 3, condition: 5, flags: 0x3 },
    GenField { handle: 62, name: "ReplicatedBaseLevelMaxStatusValues[4]", prop_class: "FloatProperty", detail: "-", array_index: 4, condition: 5, flags: 0x3 },
    GenField { handle: 63, name: "ReplicatedBaseLevelMaxStatusValues[5]", prop_class: "FloatProperty", detail: "-", array_index: 5, condition: 5, flags: 0x3 },
    GenField { handle: 64, name: "ReplicatedBaseLevelMaxStatusValues[6]", prop_class: "FloatProperty", detail: "-", array_index: 6, condition: 5, flags: 0x3 },
    GenField { handle: 65, name: "ReplicatedBaseLevelMaxStatusValues[7]", prop_class: "FloatProperty", detail: "-", array_index: 7, condition: 5, flags: 0x3 },
    GenField { handle: 66, name: "ReplicatedBaseLevelMaxStatusValues[8]", prop_class: "FloatProperty", detail: "-", array_index: 8, condition: 5, flags: 0x3 },
    GenField { handle: 67, name: "ReplicatedBaseLevelMaxStatusValues[9]", prop_class: "FloatProperty", detail: "-", array_index: 9, condition: 5, flags: 0x3 },
    GenField { handle: 68, name: "ReplicatedBaseLevelMaxStatusValues[10]", prop_class: "FloatProperty", detail: "-", array_index: 10, condition: 5, flags: 0x3 },
    GenField { handle: 69, name: "ReplicatedBaseLevelMaxStatusValues[11]", prop_class: "FloatProperty", detail: "-", array_index: 11, condition: 5, flags: 0x3 },
    GenField { handle: 70, name: "ReplicatedGlobalCurrentStatusValues", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 4, flags: 0x3 },
    GenField { handle: 71, name: "ReplicatedGlobalCurrentStatusValues[1]", prop_class: "FloatProperty", detail: "-", array_index: 1, condition: 4, flags: 0x3 },
    GenField { handle: 72, name: "ReplicatedGlobalCurrentStatusValues[2]", prop_class: "FloatProperty", detail: "-", array_index: 2, condition: 4, flags: 0x3 },
    GenField { handle: 73, name: "ReplicatedGlobalCurrentStatusValues[3]", prop_class: "FloatProperty", detail: "-", array_index: 3, condition: 4, flags: 0x3 },
    GenField { handle: 74, name: "ReplicatedGlobalCurrentStatusValues[4]", prop_class: "FloatProperty", detail: "-", array_index: 4, condition: 4, flags: 0x3 },
    GenField { handle: 75, name: "ReplicatedGlobalCurrentStatusValues[5]", prop_class: "FloatProperty", detail: "-", array_index: 5, condition: 4, flags: 0x3 },
    GenField { handle: 76, name: "ReplicatedGlobalCurrentStatusValues[6]", prop_class: "FloatProperty", detail: "-", array_index: 6, condition: 4, flags: 0x3 },
    GenField { handle: 77, name: "ReplicatedGlobalCurrentStatusValues[7]", prop_class: "FloatProperty", detail: "-", array_index: 7, condition: 4, flags: 0x3 },
    GenField { handle: 78, name: "ReplicatedGlobalCurrentStatusValues[8]", prop_class: "FloatProperty", detail: "-", array_index: 8, condition: 4, flags: 0x3 },
    GenField { handle: 79, name: "ReplicatedGlobalCurrentStatusValues[9]", prop_class: "FloatProperty", detail: "-", array_index: 9, condition: 4, flags: 0x3 },
    GenField { handle: 80, name: "ReplicatedGlobalCurrentStatusValues[10]", prop_class: "FloatProperty", detail: "-", array_index: 10, condition: 4, flags: 0x3 },
    GenField { handle: 81, name: "ReplicatedGlobalCurrentStatusValues[11]", prop_class: "FloatProperty", detail: "-", array_index: 11, condition: 4, flags: 0x3 },
    GenField { handle: 82, name: "CurrentStatusStates", prop_class: "Int8Property", detail: "-", array_index: 0, condition: 0, flags: 0x1 },
    GenField { handle: 83, name: "CurrentStatusStates[1]", prop_class: "Int8Property", detail: "-", array_index: 1, condition: 0, flags: 0x1 },
    GenField { handle: 84, name: "CurrentStatusStates[2]", prop_class: "Int8Property", detail: "-", array_index: 2, condition: 0, flags: 0x1 },
    GenField { handle: 85, name: "CurrentStatusStates[3]", prop_class: "Int8Property", detail: "-", array_index: 3, condition: 0, flags: 0x1 },
    GenField { handle: 86, name: "CurrentStatusStates[4]", prop_class: "Int8Property", detail: "-", array_index: 4, condition: 0, flags: 0x1 },
    GenField { handle: 87, name: "CurrentStatusStates[5]", prop_class: "Int8Property", detail: "-", array_index: 5, condition: 0, flags: 0x1 },
    GenField { handle: 88, name: "CurrentStatusStates[6]", prop_class: "Int8Property", detail: "-", array_index: 6, condition: 0, flags: 0x1 },
    GenField { handle: 89, name: "CurrentStatusStates[7]", prop_class: "Int8Property", detail: "-", array_index: 7, condition: 0, flags: 0x1 },
    GenField { handle: 90, name: "CurrentStatusStates[8]", prop_class: "Int8Property", detail: "-", array_index: 8, condition: 0, flags: 0x1 },
    GenField { handle: 91, name: "CurrentStatusStates[9]", prop_class: "Int8Property", detail: "-", array_index: 9, condition: 0, flags: 0x1 },
    GenField { handle: 92, name: "CurrentStatusStates[10]", prop_class: "Int8Property", detail: "-", array_index: 10, condition: 0, flags: 0x1 },
    GenField { handle: 93, name: "CurrentStatusStates[11]", prop_class: "Int8Property", detail: "-", array_index: 11, condition: 0, flags: 0x1 },
    GenField { handle: 94, name: "DinoImprintingQuality", prop_class: "FloatProperty", detail: "-", array_index: 0, condition: 0, flags: 0x2 },
];
const RPCS_PRIMALPLAYERSTATUSCOMPONENT: &[GenRpc] = &[];
const FIELDS_PRIMALPLAYERSTATUSCOMPONENT: &[GenField] = &[];
const RPCS_PLAYERPAWNTEST_FEMALE_C: &[GenRpc] = &[];
const FIELDS_PLAYERPAWNTEST_FEMALE_C: &[GenField] = &[];

/// All 38 dumped classes in raw-dump order (24 with own net fields).
pub const ALL_GEN_CLASSES: &[GenClassSpec] = &[
    GenClassSpec { class_path: "/Script/Engine.Actor", short_name: "Actor", super_class: Some("/Script/CoreUObject.Object"), fields_base: 0, field_count: 29, max_field_index: 29, rpcs: RPCS_ACTOR, fields: FIELDS_ACTOR },
    GenClassSpec { class_path: "/Script/CoreUObject.Object", short_name: "Object", super_class: None, fields_base: 0, field_count: 0, max_field_index: 0, rpcs: RPCS_OBJECT, fields: FIELDS_OBJECT },
    GenClassSpec { class_path: "/Script/Engine.Controller", short_name: "Controller", super_class: Some("/Script/Engine.Actor"), fields_base: 29, field_count: 4, max_field_index: 33, rpcs: RPCS_CONTROLLER, fields: FIELDS_CONTROLLER },
    GenClassSpec { class_path: "/Script/Engine.PlayerController", short_name: "PlayerController", super_class: Some("/Script/Engine.Controller"), fields_base: 33, field_count: 78, max_field_index: 111, rpcs: RPCS_PLAYERCONTROLLER, fields: FIELDS_PLAYERCONTROLLER },
    GenClassSpec { class_path: "/Script/Engine.ActorComponent", short_name: "ActorComponent", super_class: Some("/Script/CoreUObject.Object"), fields_base: 0, field_count: 2, max_field_index: 2, rpcs: RPCS_ACTORCOMPONENT, fields: FIELDS_ACTORCOMPONENT },
    GenClassSpec { class_path: "/Script/ShooterGame.PrimalInventoryComponent", short_name: "PrimalInventoryComponent", super_class: Some("/Script/Engine.ActorComponent"), fields_base: 2, field_count: 14, max_field_index: 16, rpcs: RPCS_PRIMALINVENTORYCOMPONENT, fields: FIELDS_PRIMALINVENTORYCOMPONENT },
    GenClassSpec { class_path: "/Script/Engine.Info", short_name: "Info", super_class: Some("/Script/Engine.Actor"), fields_base: 29, field_count: 0, max_field_index: 29, rpcs: RPCS_INFO, fields: FIELDS_INFO },
    GenClassSpec { class_path: "/Script/Engine.PlayerState", short_name: "PlayerState", super_class: Some("/Script/Engine.Info"), fields_base: 29, field_count: 11, max_field_index: 40, rpcs: RPCS_PLAYERSTATE, fields: FIELDS_PLAYERSTATE },
    GenClassSpec { class_path: "/Script/ShooterGame.ShooterPlayerState", short_name: "ShooterPlayerState", super_class: Some("/Script/Engine.PlayerState"), fields_base: 40, field_count: 66, max_field_index: 106, rpcs: RPCS_SHOOTERPLAYERSTATE, fields: FIELDS_SHOOTERPLAYERSTATE },
    GenClassSpec { class_path: "/Script/ShooterGame.ShooterPlayerController", short_name: "ShooterPlayerController", super_class: Some("/Script/ShooterGame.BasePlayerController"), fields_base: 117, field_count: 245, max_field_index: 362, rpcs: RPCS_SHOOTERPLAYERCONTROLLER, fields: FIELDS_SHOOTERPLAYERCONTROLLER },
    GenClassSpec { class_path: "/Script/ShooterGame.BasePlayerController", short_name: "BasePlayerController", super_class: Some("/Script/Engine.PlayerController"), fields_base: 111, field_count: 6, max_field_index: 117, rpcs: RPCS_BASEPLAYERCONTROLLER, fields: FIELDS_BASEPLAYERCONTROLLER },
    GenClassSpec { class_path: "/Script/Engine.SceneComponent", short_name: "SceneComponent", super_class: Some("/Script/Engine.ActorComponent"), fields_base: 2, field_count: 9, max_field_index: 11, rpcs: RPCS_SCENECOMPONENT, fields: FIELDS_SCENECOMPONENT },
    GenClassSpec { class_path: "/Script/ShooterGame.DayCycleManager", short_name: "DayCycleManager", super_class: Some("/Script/Engine.Info"), fields_base: 29, field_count: 1, max_field_index: 30, rpcs: RPCS_DAYCYCLEMANAGER, fields: FIELDS_DAYCYCLEMANAGER },
    GenClassSpec { class_path: "/Script/ShooterGame.PrimalStructure", short_name: "PrimalStructure", super_class: Some("/Script/ShooterGame.PrimalTargetableActor"), fields_base: 39, field_count: 34, max_field_index: 73, rpcs: RPCS_PRIMALSTRUCTURE, fields: FIELDS_PRIMALSTRUCTURE },
    GenClassSpec { class_path: "/Script/ShooterGame.PrimalTargetableActor", short_name: "PrimalTargetableActor", super_class: Some("/Script/Engine.Actor"), fields_base: 29, field_count: 10, max_field_index: 39, rpcs: RPCS_PRIMALTARGETABLEACTOR, fields: FIELDS_PRIMALTARGETABLEACTOR },
    GenClassSpec { class_path: "/Script/Engine.Pawn", short_name: "Pawn", super_class: Some("/Script/Engine.Actor"), fields_base: 29, field_count: 6, max_field_index: 35, rpcs: RPCS_PAWN, fields: FIELDS_PAWN },
    GenClassSpec { class_path: "/Script/Engine.Character", short_name: "Character", super_class: Some("/Script/Engine.Pawn"), fields_base: 35, field_count: 11, max_field_index: 46, rpcs: RPCS_CHARACTER, fields: FIELDS_CHARACTER },
    GenClassSpec { class_path: "/Script/ShooterGame.PrimalCharacter", short_name: "PrimalCharacter", super_class: Some("/Script/Engine.Character"), fields_base: 46, field_count: 80, max_field_index: 126, rpcs: RPCS_PRIMALCHARACTER, fields: FIELDS_PRIMALCHARACTER },
    GenClassSpec { class_path: "/Script/ShooterGame.PrimalDinoCharacter", short_name: "PrimalDinoCharacter", super_class: Some("/Script/ShooterGame.PrimalCharacter"), fields_base: 126, field_count: 117, max_field_index: 243, rpcs: RPCS_PRIMALDINOCHARACTER, fields: FIELDS_PRIMALDINOCHARACTER },
    GenClassSpec { class_path: "/Script/ShooterGame.ShooterCharacter", short_name: "ShooterCharacter", super_class: Some("/Script/ShooterGame.PrimalCharacter"), fields_base: 126, field_count: 82, max_field_index: 208, rpcs: RPCS_SHOOTERCHARACTER, fields: FIELDS_SHOOTERCHARACTER },
    GenClassSpec { class_path: "/Script/ShooterGame.PrimalCharacterStatusComponent", short_name: "PrimalCharacterStatusComponent", super_class: Some("/Script/Engine.ActorComponent"), fields_base: 2, field_count: 17, max_field_index: 19, rpcs: RPCS_PRIMALCHARACTERSTATUSCOMPONENT, fields: FIELDS_PRIMALCHARACTERSTATUSCOMPONENT },
    GenClassSpec { class_path: "/Script/Engine.WorldSettings", short_name: "WorldSettings", super_class: Some("/Script/Engine.Info"), fields_base: 29, field_count: 5, max_field_index: 34, rpcs: RPCS_WORLDSETTINGS, fields: FIELDS_WORLDSETTINGS },
    GenClassSpec { class_path: "/Script/ShooterGame.PrimalWorldSettings", short_name: "PrimalWorldSettings", super_class: Some("/Script/Engine.WorldSettings"), fields_base: 34, field_count: 0, max_field_index: 34, rpcs: RPCS_PRIMALWORLDSETTINGS, fields: FIELDS_PRIMALWORLDSETTINGS },
    GenClassSpec { class_path: "/Script/Engine.CharacterMovementComponent", short_name: "CharacterMovementComponent", super_class: Some("/Script/Engine.PawnMovementComponent"), fields_base: 2, field_count: 14, max_field_index: 16, rpcs: RPCS_CHARACTERMOVEMENTCOMPONENT, fields: FIELDS_CHARACTERMOVEMENTCOMPONENT },
    GenClassSpec { class_path: "/Script/Engine.PawnMovementComponent", short_name: "PawnMovementComponent", super_class: Some("/Script/Engine.NavMovementComponent"), fields_base: 2, field_count: 0, max_field_index: 2, rpcs: RPCS_PAWNMOVEMENTCOMPONENT, fields: FIELDS_PAWNMOVEMENTCOMPONENT },
    GenClassSpec { class_path: "/Script/Engine.NavMovementComponent", short_name: "NavMovementComponent", super_class: Some("/Script/Engine.MovementComponent"), fields_base: 2, field_count: 0, max_field_index: 2, rpcs: RPCS_NAVMOVEMENTCOMPONENT, fields: FIELDS_NAVMOVEMENTCOMPONENT },
    GenClassSpec { class_path: "/Script/Engine.MovementComponent", short_name: "MovementComponent", super_class: Some("/Script/Engine.ActorComponent"), fields_base: 2, field_count: 0, max_field_index: 2, rpcs: RPCS_MOVEMENTCOMPONENT, fields: FIELDS_MOVEMENTCOMPONENT },
    GenClassSpec { class_path: "/Script/ShooterGame.ShooterCharacterMovement", short_name: "ShooterCharacterMovement", super_class: Some("/Script/Engine.CharacterMovementComponent"), fields_base: 16, field_count: 0, max_field_index: 16, rpcs: RPCS_SHOOTERCHARACTERMOVEMENT, fields: FIELDS_SHOOTERCHARACTERMOVEMENT },
    GenClassSpec { class_path: "/Script/Engine.GameState", short_name: "GameState", super_class: Some("/Script/Engine.Info"), fields_base: 29, field_count: 5, max_field_index: 34, rpcs: RPCS_GAMESTATE, fields: FIELDS_GAMESTATE },
    GenClassSpec { class_path: "/Script/ShooterGame.ShooterGameState", short_name: "ShooterGameState", super_class: Some("/Script/Engine.GameState"), fields_base: 34, field_count: 176, max_field_index: 210, rpcs: RPCS_SHOOTERGAMESTATE, fields: FIELDS_SHOOTERGAMESTATE },
    GenClassSpec { class_path: "/Game/PrimalEarth/CoreBlueprints/Dino_Character_BP.Dino_Character_BP_C", short_name: "Dino_Character_BP_C", super_class: Some("/Script/ShooterGame.PrimalDinoCharacter"), fields_base: 243, field_count: 0, max_field_index: 243, rpcs: RPCS_DINO_CHARACTER_BP_C, fields: FIELDS_DINO_CHARACTER_BP_C },
    GenClassSpec { class_path: "/Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP.Dodo_Character_BP_C", short_name: "Dodo_Character_BP_C", super_class: Some("/Game/PrimalEarth/CoreBlueprints/Dino_Character_BP.Dino_Character_BP_C"), fields_base: 243, field_count: 0, max_field_index: 243, rpcs: RPCS_DODO_CHARACTER_BP_C, fields: FIELDS_DODO_CHARACTER_BP_C },
    GenClassSpec { class_path: "/Game/PrimalEarth/CoreBlueprints/PlayerPawnTest.PlayerPawnTest_C", short_name: "PlayerPawnTest_C", super_class: Some("/Script/ShooterGame.ShooterCharacter"), fields_base: 208, field_count: 14, max_field_index: 222, rpcs: RPCS_PLAYERPAWNTEST_C, fields: FIELDS_PLAYERPAWNTEST_C },
    GenClassSpec { class_path: "/Game/PrimalEarth/CoreBlueprints/PlayerPawnTest_Male.PlayerPawnTest_Male_C", short_name: "PlayerPawnTest_Male_C", super_class: Some("/Game/PrimalEarth/CoreBlueprints/PlayerPawnTest_Child.PlayerPawnTest_Child_C"), fields_base: 222, field_count: 0, max_field_index: 222, rpcs: RPCS_PLAYERPAWNTEST_MALE_C, fields: FIELDS_PLAYERPAWNTEST_MALE_C },
    GenClassSpec { class_path: "/Game/PrimalEarth/CoreBlueprints/PlayerPawnTest_Child.PlayerPawnTest_Child_C", short_name: "PlayerPawnTest_Child_C", super_class: Some("/Game/PrimalEarth/CoreBlueprints/PlayerPawnTest.PlayerPawnTest_C"), fields_base: 222, field_count: 0, max_field_index: 222, rpcs: RPCS_PLAYERPAWNTEST_CHILD_C, fields: FIELDS_PLAYERPAWNTEST_CHILD_C },
    GenClassSpec { class_path: "/Game/PrimalEarth/CoreBlueprints/PlayerCharacterStatusComponent_BP.PlayerCharacterStatusComponent_BP_C", short_name: "PlayerCharacterStatusComponent_BP_C", super_class: Some("/Script/ShooterGame.PrimalPlayerStatusComponent"), fields_base: 19, field_count: 0, max_field_index: 19, rpcs: RPCS_PLAYERCHARACTERSTATUSCOMPONENT_BP_C, fields: FIELDS_PLAYERCHARACTERSTATUSCOMPONENT_BP_C },
    GenClassSpec { class_path: "/Script/ShooterGame.PrimalPlayerStatusComponent", short_name: "PrimalPlayerStatusComponent", super_class: Some("/Script/ShooterGame.PrimalCharacterStatusComponent"), fields_base: 19, field_count: 0, max_field_index: 19, rpcs: RPCS_PRIMALPLAYERSTATUSCOMPONENT, fields: FIELDS_PRIMALPLAYERSTATUSCOMPONENT },
    GenClassSpec { class_path: "/Game/PrimalEarth/CoreBlueprints/PlayerPawnTest_Female.PlayerPawnTest_Female_C", short_name: "PlayerPawnTest_Female_C", super_class: Some("/Game/PrimalEarth/CoreBlueprints/PlayerPawnTest_Child.PlayerPawnTest_Child_C"), fields_base: 222, field_count: 0, max_field_index: 222, rpcs: RPCS_PLAYERPAWNTEST_FEMALE_C, fields: FIELDS_PLAYERPAWNTEST_FEMALE_C },
];

/// Stage 149-C: PDB-derived net classes absent from the Stage 88.41 live dump
/// (38 classes / 591 RPCs above, whose counts stay dump-exact). Every RPC below is
/// verified against `ShooterGame.pdb` (`*_Implementation` signatures via
/// `wire-pdb-lint`, `UFunction` flags from `Z_Construct_UFunction_*` bodies) and
/// every replicated property against `GetLifetimeReplicatedProps` disassembly.
/// `tools/wire-indices.ts` overlays recorded field numbers on the PDB-derived
/// definitions. The Island captures cover weapons (base, projectile, melee),
/// containers, supply crates, beds, seating, doors, buffs, emitters and Matinee.
/// Unobserved children retain their original relative slots after the updated
/// parent range. Missing RPCs retain holes until their signatures are known.
pub const EXTRA_GEN_CLASSES: &[GenClassSpec] = &[
    GenClassSpec { class_path: "/Script/ShooterGame.ShooterWeapon", short_name: "ShooterWeapon", super_class: Some("/Script/Engine.Actor"), fields_base: 29, field_count: 27, max_field_index: 56, rpcs: RPCS_SHOOTERWEAPON, fields: FIELDS_SHOOTERWEAPON },
    GenClassSpec { class_path: "/Script/ShooterGame.ShooterWeapon_Melee", short_name: "ShooterWeapon_Melee", super_class: Some("/Script/ShooterGame.ShooterWeapon"), fields_base: 56, field_count: 0, max_field_index: 56, rpcs: RPCS_SHOOTERWEAPON_MELEE, fields: FIELDS_SHOOTERWEAPON_MELEE },
    GenClassSpec { class_path: "/Script/ShooterGame.ShooterWeapon_Climb", short_name: "ShooterWeapon_Climb", super_class: Some("/Script/ShooterGame.ShooterWeapon_Melee"), fields_base: 56, field_count: 10, max_field_index: 66, rpcs: RPCS_SHOOTERWEAPON_CLIMB, fields: FIELDS_SHOOTERWEAPON_CLIMB },
    GenClassSpec { class_path: "/Script/ShooterGame.ShooterWeapon_FlameThrower", short_name: "ShooterWeapon_FlameThrower", super_class: Some("/Script/ShooterGame.ShooterWeapon"), fields_base: 56, field_count: 7, max_field_index: 63, rpcs: RPCS_SHOOTERWEAPON_FLAMETHROWER, fields: FIELDS_SHOOTERWEAPON_FLAMETHROWER },
    GenClassSpec { class_path: "/Script/ShooterGame.ShooterWeapon_Activated", short_name: "ShooterWeapon_Activated", super_class: Some("/Script/ShooterGame.ShooterWeapon_FlameThrower"), fields_base: 63, field_count: 5, max_field_index: 68, rpcs: RPCS_SHOOTERWEAPON_ACTIVATED, fields: FIELDS_SHOOTERWEAPON_ACTIVATED },
    GenClassSpec { class_path: "/Script/ShooterGame.ShooterWeapon_ChainSaw", short_name: "ShooterWeapon_ChainSaw", super_class: Some("/Script/ShooterGame.ShooterWeapon"), fields_base: 56, field_count: 4, max_field_index: 60, rpcs: RPCS_SHOOTERWEAPON_CHAINSAW, fields: FIELDS_SHOOTERWEAPON_CHAINSAW },
    GenClassSpec { class_path: "/Script/ShooterGame.PrimalWeaponGPS", short_name: "PrimalWeaponGPS", super_class: Some("/Script/ShooterGame.ShooterWeapon_Melee"), fields_base: 56, field_count: 7, max_field_index: 63, rpcs: RPCS_PRIMALWEAPONGPS, fields: FIELDS_PRIMALWEAPONGPS },
    GenClassSpec { class_path: "/Script/ShooterGame.ShooterWeapon_Instant", short_name: "ShooterWeapon_Instant", super_class: Some("/Script/ShooterGame.ShooterWeapon"), fields_base: 56, field_count: 4, max_field_index: 60, rpcs: RPCS_SHOOTERWEAPON_INSTANT, fields: FIELDS_SHOOTERWEAPON_INSTANT },
    GenClassSpec { class_path: "/Script/ShooterGame.ShooterWeapon_Projectile", short_name: "ShooterWeapon_Projectile", super_class: Some("/Script/ShooterGame.ShooterWeapon"), fields_base: 56, field_count: 5, max_field_index: 61, rpcs: RPCS_SHOOTERWEAPON_PROJECTILE, fields: FIELDS_SHOOTERWEAPON_PROJECTILE },
    GenClassSpec { class_path: "/Script/ShooterGame.ShooterWeapon_Placer", short_name: "ShooterWeapon_Placer", super_class: Some("/Script/ShooterGame.ShooterWeapon"), fields_base: 56, field_count: 1, max_field_index: 57, rpcs: RPCS_SHOOTERWEAPON_PLACER, fields: FIELDS_SHOOTERWEAPON_PLACER },
    GenClassSpec { class_path: "/Script/ShooterGame.ShooterWeapon_PlacerTransGPS", short_name: "ShooterWeapon_PlacerTransGPS", super_class: Some("/Script/ShooterGame.ShooterWeapon_Placer"), fields_base: 57, field_count: 3, max_field_index: 60, rpcs: RPCS_SHOOTERWEAPON_PLACERTRANSGPS, fields: FIELDS_SHOOTERWEAPON_PLACERTRANSGPS },
    GenClassSpec { class_path: "/Script/ShooterGame.ShooterWeapon_InstantCharging", short_name: "ShooterWeapon_InstantCharging", super_class: Some("/Script/ShooterGame.ShooterWeapon_Instant"), fields_base: 60, field_count: 2, max_field_index: 62, rpcs: RPCS_SHOOTERWEAPON_INSTANTCHARGING, fields: FIELDS_SHOOTERWEAPON_INSTANTCHARGING },
    GenClassSpec { class_path: "/Script/ShooterGame.PrimalWeaponBow", short_name: "PrimalWeaponBow", super_class: Some("/Script/ShooterGame.ShooterWeapon_Projectile"), fields_base: 61, field_count: 2, max_field_index: 63, rpcs: RPCS_PRIMALWEAPONBOW, fields: FIELDS_PRIMALWEAPONBOW },
    GenClassSpec { class_path: "/Script/ShooterGame.PrimalWeaponElectronicBinoculars", short_name: "PrimalWeaponElectronicBinoculars", super_class: Some("/Script/ShooterGame.ShooterWeapon_Melee"), fields_base: 56, field_count: 2, max_field_index: 58, rpcs: RPCS_PRIMALWEAPONELECTRONICBINOCULARS, fields: FIELDS_PRIMALWEAPONELECTRONICBINOCULARS },
    GenClassSpec { class_path: "/Script/ShooterGame.PrimalStructureItemContainer", short_name: "PrimalStructureItemContainer", super_class: Some("/Script/ShooterGame.PrimalStructure"), fields_base: 73, field_count: 28, max_field_index: 101, rpcs: RPCS_PRIMALSTRUCTUREITEMCONTAINER, fields: FIELDS_PRIMALSTRUCTUREITEMCONTAINER },
    GenClassSpec { class_path: "/Script/ShooterGame.PrimalStructureItemContainer_SupplyCrate", short_name: "PrimalStructureItemContainer_SupplyCrate", super_class: Some("/Script/ShooterGame.PrimalStructureItemContainer"), fields_base: 101, field_count: 1, max_field_index: 102, rpcs: RPCS_PRIMALSTRUCTUREITEMCONTAINER_SUPPLYCRATE, fields: FIELDS_PRIMALSTRUCTUREITEMCONTAINER_SUPPLYCRATE },
    GenClassSpec { class_path: "/Script/ShooterGame.DroppedItem", short_name: "DroppedItem", super_class: Some("/Script/Engine.Actor"), fields_base: 29, field_count: 9, max_field_index: 38, rpcs: RPCS_DROPPEDITEM, fields: FIELDS_DROPPEDITEM },
    GenClassSpec { class_path: "/Script/ShooterGame.DroppedItemEgg", short_name: "DroppedItemEgg", super_class: Some("/Script/ShooterGame.DroppedItem"), fields_base: 38, field_count: 2, max_field_index: 40, rpcs: RPCS_DROPPEDITEMEGG, fields: FIELDS_DROPPEDITEMEGG },
    GenClassSpec { class_path: "/Script/ShooterGame.DroppedItemTorch", short_name: "DroppedItemTorch", super_class: Some("/Script/ShooterGame.DroppedItem"), fields_base: 38, field_count: 1, max_field_index: 39, rpcs: RPCS_DROPPEDITEMTORCH, fields: FIELDS_DROPPEDITEMTORCH },
    GenClassSpec { class_path: "/Script/ShooterGame.DroppedItemMission", short_name: "DroppedItemMission", super_class: Some("/Script/ShooterGame.DroppedItem"), fields_base: 38, field_count: 1, max_field_index: 39, rpcs: RPCS_DROPPEDITEMMISSION, fields: FIELDS_DROPPEDITEMMISSION },
    GenClassSpec { class_path: "/Script/Engine.MatineeActor", short_name: "MatineeActor", super_class: Some("/Script/Engine.Actor"), fields_base: 29, field_count: 8, max_field_index: 37, rpcs: RPCS_MATINEEACTOR, fields: FIELDS_MATINEEACTOR },
    // Stage 150-C: the last 48 PDB `Server*` RPCs missing from layouts
    // (`openark server-ledger`), plus their intermediate parents and the
    // replicated-only `PrimalStructureTurret`/`PrimalStructureBed`/
    // `PrimalStructureDoor`/`PrimalDinoStatusComponent` layouts named in the
    // brief. Same derivation as Stage 149-C above: params/flags exact from
    // `ShooterGame.pdb` (`*_Implementation` signatures + `Z_Construct_UFunction_*`
    // bodies; the generated code constructs properties in reverse signature
    // order, so signature order is the reverse of the construction strings),
    // replicated fields in `GetLifetimeReplicatedProps` registration order,
    // `FieldNetIndex` derived props-first continuing the parent's index space
    // (no live dump exists for these classes; indices are chain-exact and
    // self-consistent but not live-dump-verified). Only the missing `Server*`
    // RPCs are added; these classes' `Client*`/`Multicast*` RPCs remain
    // unlayouted. Classes with no `GetLifetimeReplicatedProps` in the PDB
    // (`PaintingStreamingComponent`, `PrimalWheeledVehicleCharacter`,
    // `PartyBeaconClient` chain, `PrimalEmitterSpawnable`) carry empty own
    // field tables. `UPrimalShipAbilityComponent` GLRP registers
    // `bAbilityCForceExited` twice in stock (two distinct FName literals);
    // deduped here to the first registration (`AddUnique` semantics).
    GenClassSpec { class_path: "/Script/Engine.Emitter", short_name: "Emitter", super_class: Some("/Script/Engine.Actor"), fields_base: 29, field_count: 1, max_field_index: 30, rpcs: RPCS_EMITTER, fields: FIELDS_EMITTER },
    GenClassSpec { class_path: "/Script/ShooterGame.PrimalEmitterSpawnable", short_name: "PrimalEmitterSpawnable", super_class: Some("/Script/Engine.Emitter"), fields_base: 30, field_count: 0, max_field_index: 30, rpcs: RPCS_PRIMALEMITTERSPAWNABLE, fields: FIELDS_PRIMALEMITTERSPAWNABLE },
    GenClassSpec { class_path: "/Script/ShooterGame.PrimalBuff", short_name: "PrimalBuff", super_class: Some("/Script/ShooterGame.PrimalEmitterSpawnable"), fields_base: 30, field_count: 9, max_field_index: 39, rpcs: RPCS_PRIMALBUFF, fields: FIELDS_PRIMALBUFF },
    GenClassSpec { class_path: "/Script/ShooterGame.PrimalBuff_Companion", short_name: "PrimalBuff_Companion", super_class: Some("/Script/ShooterGame.PrimalBuff"), fields_base: 39, field_count: 3, max_field_index: 42, rpcs: RPCS_PRIMALBUFF_COMPANION, fields: FIELDS_PRIMALBUFF_COMPANION },
    GenClassSpec { class_path: "/Script/ShooterGame.PrimalBuff_Grappled", short_name: "PrimalBuff_Grappled", super_class: Some("/Script/ShooterGame.PrimalBuff"), fields_base: 39, field_count: 9, max_field_index: 48, rpcs: RPCS_PRIMALBUFF_GRAPPLED, fields: FIELDS_PRIMALBUFF_GRAPPLED },
    GenClassSpec { class_path: "/Script/ShooterGame.PrimalBuff_MissionData", short_name: "PrimalBuff_MissionData", super_class: Some("/Script/ShooterGame.PrimalBuff"), fields_base: 39, field_count: 11, max_field_index: 50, rpcs: RPCS_PRIMALBUFF_MISSIONDATA, fields: FIELDS_PRIMALBUFF_MISSIONDATA },
    GenClassSpec { class_path: "/Script/ShooterGame.MissionType", short_name: "MissionType", super_class: Some("/Script/Engine.Actor"), fields_base: 29, field_count: 7, max_field_index: 36, rpcs: RPCS_MISSIONTYPE, fields: FIELDS_MISSIONTYPE },
    GenClassSpec { class_path: "/Script/ShooterGame.PaintingStreamingComponent", short_name: "PaintingStreamingComponent", super_class: Some("/Script/Engine.ActorComponent"), fields_base: 2, field_count: 3, max_field_index: 5, rpcs: RPCS_PAINTINGSTREAMINGCOMPONENT, fields: FIELDS_PAINTINGSTREAMINGCOMPONENT },
    GenClassSpec { class_path: "/Script/ShooterGame.PrimalDinoStatusComponent", short_name: "PrimalDinoStatusComponent", super_class: Some("/Script/ShooterGame.PrimalCharacterStatusComponent"), fields_base: 19, field_count: 4, max_field_index: 23, rpcs: RPCS_PRIMALDINOSTATUSCOMPONENT, fields: FIELDS_PRIMALDINOSTATUSCOMPONENT },
    GenClassSpec { class_path: "/Script/ShooterGame.PrimalRaft", short_name: "PrimalRaft", super_class: Some("/Script/ShooterGame.PrimalDinoCharacter"), fields_base: 243, field_count: 1, max_field_index: 244, rpcs: RPCS_PRIMALRAFT, fields: FIELDS_PRIMALRAFT },
    GenClassSpec { class_path: "/Script/ShooterGame.PrimalShip", short_name: "PrimalShip", super_class: Some("/Script/ShooterGame.PrimalRaft"), fields_base: 244, field_count: 27, max_field_index: 271, rpcs: RPCS_PRIMALSHIP, fields: FIELDS_PRIMALSHIP },
    GenClassSpec { class_path: "/Script/ShooterGame.PrimalShipAbilityComponent", short_name: "PrimalShipAbilityComponent", super_class: Some("/Script/Engine.ActorComponent"), fields_base: 2, field_count: 16, max_field_index: 18, rpcs: RPCS_PRIMALSHIPABILITYCOMPONENT, fields: FIELDS_PRIMALSHIPABILITYCOMPONENT },
    GenClassSpec { class_path: "/Script/ShooterGame.PrimalStingerShip", short_name: "PrimalStingerShip", super_class: Some("/Script/ShooterGame.PrimalDinoCharacter"), fields_base: 243, field_count: 17, max_field_index: 260, rpcs: RPCS_PRIMALSTINGERSHIP, fields: FIELDS_PRIMALSTINGERSHIP },
    GenClassSpec { class_path: "/Script/ShooterGame.PrimalStructureSeating", short_name: "PrimalStructureSeating", super_class: Some("/Script/ShooterGame.PrimalStructureItemContainer"), fields_base: 101, field_count: 2, max_field_index: 103, rpcs: RPCS_PRIMALSTRUCTURESEATING, fields: FIELDS_PRIMALSTRUCTURESEATING },
    GenClassSpec { class_path: "/Script/ShooterGame.PrimalStructureTurretBallista", short_name: "PrimalStructureTurretBallista", super_class: Some("/Script/ShooterGame.PrimalStructureSeating"), fields_base: 103, field_count: 9, max_field_index: 112, rpcs: RPCS_PRIMALSTRUCTURETURRETBALLISTA, fields: FIELDS_PRIMALSTRUCTURETURRETBALLISTA },
    GenClassSpec { class_path: "/Script/ShooterGame.PrimalStructureBed", short_name: "PrimalStructureBed", super_class: Some("/Script/ShooterGame.PrimalStructureSeating"), fields_base: 103, field_count: 4, max_field_index: 107, rpcs: RPCS_PRIMALSTRUCTUREBED, fields: FIELDS_PRIMALSTRUCTUREBED },
    GenClassSpec { class_path: "/Script/ShooterGame.PrimalStructureTurret", short_name: "PrimalStructureTurret", super_class: Some("/Script/ShooterGame.PrimalStructureItemContainer"), fields_base: 101, field_count: 8, max_field_index: 109, rpcs: RPCS_PRIMALSTRUCTURETURRET, fields: FIELDS_PRIMALSTRUCTURETURRET },
    GenClassSpec { class_path: "/Script/ShooterGame.PrimalStructureDoor", short_name: "PrimalStructureDoor", super_class: Some("/Script/ShooterGame.PrimalStructure"), fields_base: 73, field_count: 5, max_field_index: 78, rpcs: RPCS_PRIMALSTRUCTUREDOOR, fields: FIELDS_PRIMALSTRUCTUREDOOR },
    GenClassSpec { class_path: "/Script/ShooterGame.PrimalStructureElevatorPlatform", short_name: "PrimalStructureElevatorPlatform", super_class: Some("/Script/ShooterGame.PrimalStructure"), fields_base: 73, field_count: 8, max_field_index: 81, rpcs: RPCS_PRIMALSTRUCTUREELEVATORPLATFORM, fields: FIELDS_PRIMALSTRUCTUREELEVATORPLATFORM },
    GenClassSpec { class_path: "/Script/ShooterGame.PrimalWheeledVehicleCharacter", short_name: "PrimalWheeledVehicleCharacter", super_class: Some("/Script/ShooterGame.PrimalDinoCharacter"), fields_base: 243, field_count: 1, max_field_index: 244, rpcs: RPCS_PRIMALWHEELEDVEHICLECHARACTER, fields: FIELDS_PRIMALWHEELEDVEHICLECHARACTER },
    GenClassSpec { class_path: "/Script/Engine.OnlineBeacon", short_name: "OnlineBeacon", super_class: Some("/Script/Engine.Actor"), fields_base: 29, field_count: 0, max_field_index: 29, rpcs: RPCS_ONLINEBEACON, fields: FIELDS_ONLINEBEACON },
    GenClassSpec { class_path: "/Script/Engine.OnlineBeaconClient", short_name: "OnlineBeaconClient", super_class: Some("/Script/Engine.OnlineBeacon"), fields_base: 29, field_count: 0, max_field_index: 29, rpcs: RPCS_ONLINEBEACONCLIENT, fields: FIELDS_ONLINEBEACONCLIENT },
    GenClassSpec { class_path: "/Script/Engine.PartyBeaconClient", short_name: "PartyBeaconClient", super_class: Some("/Script/Engine.OnlineBeaconClient"), fields_base: 29, field_count: 2, max_field_index: 31, rpcs: RPCS_PARTYBEACONCLIENT, fields: FIELDS_PARTYBEACONCLIENT },
    GenClassSpec { class_path: "/Script/Engine.WheeledVehicleMovementComponent", short_name: "WheeledVehicleMovementComponent", super_class: Some("/Script/Engine.PawnMovementComponent"), fields_base: 2, field_count: 2, max_field_index: 4, rpcs: RPCS_WHEELEDVEHICLEMOVEMENTCOMPONENT, fields: FIELDS_WHEELEDVEHICLEMOVEMENTCOMPONENT },
];

const P_SHOOTERWEAPON_CLIENTSETCLIPAMMO: &[GenParam] = &[
    GenParam { name: "NewClipAmmo", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bOnlyUpdateItem", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERWEAPON_CLIENTSPAWNMELEEEFFECTS: &[GenParam] = &[
    GenParam { name: "HitStart", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "HitEnd", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
];
const P_SHOOTERWEAPON_SERVERSETCOLORIZEREGION: &[GenParam] = &[
    GenParam { name: "RegionIndex", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bEnabled", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const RPCS_SHOOTERWEAPON: &[GenRpc] = &[
    GenRpc { field_net_index: 34, name: "ClientPlayShieldHitAnim", flags: 0x00024c40, params: &[] },
    GenRpc { field_net_index: 35, name: "ClientSetClipAmmo", flags: 0x01020cc0, params: P_SHOOTERWEAPON_CLIENTSETCLIPAMMO },
    GenRpc { field_net_index: 36, name: "ClientSimulateWeaponFire", flags: 0x00024c40, params: &[] },
    GenRpc { field_net_index: 37, name: "ClientSpawnMeleeEffects", flags: 0x04824cc0, params: P_SHOOTERWEAPON_CLIENTSPAWNMELEEEFFECTS },
    GenRpc { field_net_index: 38, name: "ClientStartMuzzleFX", flags: 0x00024cc0, params: &[] },
    GenRpc { field_net_index: 39, name: "ClientStartReload", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 40, name: "ClientStopSimulatingWeaponFire", flags: 0x00024cc0, params: &[] },
    GenRpc { field_net_index: 44, name: "PlayUseHarvestAnimation", flags: 0x00024cc0, params: &[] },
    GenRpc { field_net_index: 45, name: "PlayWeaponBreakAnimation", flags: 0x00024cc0, params: &[] },
    GenRpc { field_net_index: 46, name: "ServerSetColorizeRegion", flags: 0x00220cc0, params: P_SHOOTERWEAPON_SERVERSETCOLORIZEREGION },
    GenRpc { field_net_index: 47, name: "ServerStartAltFire", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 48, name: "ServerStartFire", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 49, name: "ServerStartReload", flags: 0x04220cc0, params: &[] },
    GenRpc { field_net_index: 50, name: "ServerStartSecondaryAction", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 51, name: "ServerStopAltFire", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 52, name: "ServerStopFire", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 53, name: "ServerStopSecondaryAction", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 54, name: "ServerToggleAccessory", flags: 0x00220cc0, params: &[] },
    // PDB-verified (client `Z_Construct_UFunction_AShooterWeapon_StartUnequip` @0x20c1ac0
    // and server @0x1d746a0 both pass flags 0x04024cc0 to the `UFunction` ctor and
    // construct no `UProperty` params; C++ `StartUnequip() = void`).
    GenRpc { field_net_index: 55, name: "StartUnequip", flags: 0x04024cc0, params: &[] },
];
const FIELDS_SHOOTERWEAPON: &[GenField] = &[
    GenField { handle: 0, name: "AssociatedMission", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "AssociatedItemNetInfo", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "MyPawn", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "CurrentAmmo", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "CurrentAmmoInClip", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bIsAccessoryActive", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bNetLoopedSimulatingWeaponFire", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const RPCS_SHOOTERWEAPON_MELEE: &[GenRpc] = &[];
const FIELDS_SHOOTERWEAPON_MELEE: &[GenField] = &[];
const P_SHOOTERWEAPON_CLIMB_SERVERPERFORMTURN: &[GenParam] = &[
    GenParam { name: "bTurnLeft", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERWEAPON_CLIMB_SERVERRELEASECLIMBINGANCHOR: &[GenParam] = &[
    GenParam { name: "bIsClimbing", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "AnchorNormal", prop_class: "StructProperty", detail: "Vector_NetQuantizeNormal", sub_fields: &[] },
    GenParam { name: "bImmediate", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERWEAPON_CLIMB_SERVERREQUESTCLIMBMOVE: &[GenParam] = &[
    GenParam { name: "ClimbingMode", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "MoveLocation", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "bImmediate", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERWEAPON_CLIMB_SERVERSETCLIMBINGLEFTARM: &[GenParam] = &[
    GenParam { name: "bLeftArm", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERWEAPON_CLIMB_SETCLIMBINGANCHORPOINT: &[GenParam] = &[
    GenParam { name: "ClimbingMode", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ClimbingType", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "AnchorPosition", prop_class: "StructProperty", detail: "Vector_NetQuantize100", sub_fields: &[] },
    GenParam { name: "SecondAnchorPosition", prop_class: "StructProperty", detail: "Vector_NetQuantize100", sub_fields: &[] },
    GenParam { name: "AnchorNormal", prop_class: "StructProperty", detail: "Vector_NetQuantizeNormal", sub_fields: &[] },
];
const RPCS_SHOOTERWEAPON_CLIMB: &[GenRpc] = &[
    GenRpc { field_net_index: 60, name: "ClientNotifyNoClimbSurface", flags: 0x01020cc0, params: &[] },
    GenRpc { field_net_index: 61, name: "ServerPerformTurn", flags: 0x00220cc0, params: P_SHOOTERWEAPON_CLIMB_SERVERPERFORMTURN },
    GenRpc { field_net_index: 62, name: "ServerReleaseClimbingAnchor", flags: 0x00220cc0, params: P_SHOOTERWEAPON_CLIMB_SERVERRELEASECLIMBINGANCHOR },
    GenRpc { field_net_index: 63, name: "ServerRequestClimbMove", flags: 0x00a20cc0, params: P_SHOOTERWEAPON_CLIMB_SERVERREQUESTCLIMBMOVE },
    GenRpc { field_net_index: 64, name: "ServerSetClimbingLeftArm", flags: 0x00220cc0, params: P_SHOOTERWEAPON_CLIMB_SERVERSETCLIMBINGLEFTARM },
    GenRpc { field_net_index: 65, name: "SetClimbingAnchorPoint", flags: 0x00024cc0, params: P_SHOOTERWEAPON_CLIMB_SETCLIMBINGANCHORPOINT },
];
const FIELDS_SHOOTERWEAPON_CLIMB: &[GenField] = &[
    GenField { handle: 0, name: "ClimbingMode", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "ClimbingType", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "ClimbingAnchorPosition", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "ClimbingAnchorNormal", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const P_SHOOTERWEAPON_FLAMETHROWER_CLIENTSPAWNHARVESTFX: &[GenParam] = &[
    GenParam { name: "HitLocations", prop_class: "ArrayProperty", detail: "StructProperty(Vector)", sub_fields: &[] },
];
const RPCS_SHOOTERWEAPON_FLAMETHROWER: &[GenRpc] = &[
    GenRpc { field_net_index: 56, name: "BeginShootFX", flags: 0x00084cc0, params: &[] },
    GenRpc { field_net_index: 57, name: "ClientSpawnHarvestFX", flags: 0x00084cc0, params: P_SHOOTERWEAPON_FLAMETHROWER_CLIENTSPAWNHARVESTFX },
    GenRpc { field_net_index: 58, name: "ServerBeginShootFX", flags: 0x00280cc0, params: &[] },
    GenRpc { field_net_index: 59, name: "ServerStopShootFX", flags: 0x00280cc0, params: &[] },
    GenRpc { field_net_index: 60, name: "ServerTickShootFX", flags: 0x00280cc0, params: &[] },
    GenRpc { field_net_index: 61, name: "StopShootFX", flags: 0x00084cc0, params: &[] },
    GenRpc { field_net_index: 62, name: "TickShootFX", flags: 0x00084cc0, params: &[] },
];
const FIELDS_SHOOTERWEAPON_FLAMETHROWER: &[GenField] = &[];
const P_SHOOTERWEAPON_ACTIVATED_CLIENTACTIVATEWEAPON: &[GenParam] = &[
    GenParam { name: "bActivate", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERWEAPON_ACTIVATED_CLIENTHANDLEACTIVATION: &[GenParam] = &[
    GenParam { name: "bActivated", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERWEAPON_ACTIVATED_SERVERACTIVATEWEAPON: &[GenParam] = &[
    GenParam { name: "bActivate", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ActivationID", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERWEAPON_ACTIVATED_SERVERPREFIRE: &[GenParam] = &[
    GenParam { name: "StartLocation", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "EndLocation", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
];
const RPCS_SHOOTERWEAPON_ACTIVATED: &[GenRpc] = &[
    GenRpc { field_net_index: 63, name: "ClientActivateWeapon", flags: 0x00024cc0, params: P_SHOOTERWEAPON_ACTIVATED_CLIENTACTIVATEWEAPON },
    GenRpc { field_net_index: 64, name: "ClientHandleActivation", flags: 0x00024cc0, params: P_SHOOTERWEAPON_ACTIVATED_CLIENTHANDLEACTIVATION },
    GenRpc { field_net_index: 65, name: "ServerActivateWeapon", flags: 0x00220cc0, params: P_SHOOTERWEAPON_ACTIVATED_SERVERACTIVATEWEAPON },
    GenRpc { field_net_index: 66, name: "ServerCancelActivation", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 67, name: "ServerPreFire", flags: 0x00a20cc0, params: P_SHOOTERWEAPON_ACTIVATED_SERVERPREFIRE },
];
const FIELDS_SHOOTERWEAPON_ACTIVATED: &[GenField] = &[];
const RPCS_SHOOTERWEAPON_CHAINSAW: &[GenRpc] = &[
    GenRpc { field_net_index: 56, name: "ClientSimulateChangeFireAnim", flags: 0x00024c40, params: &[] },
    GenRpc { field_net_index: 57, name: "ServerHit", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 58, name: "ServerReloadWeapon", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 59, name: "ServerStopFireAnim", flags: 0x00220cc0, params: &[] },
];
const FIELDS_SHOOTERWEAPON_CHAINSAW: &[GenField] = &[];
const P_PRIMALWEAPONGPS_SERVERSETUSECOMPASSINSTEADOFGPS: &[GenParam] = &[
    GenParam { name: "bUseCompass", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const RPCS_PRIMALWEAPONGPS: &[GenRpc] = &[
    GenRpc { field_net_index: 58, name: "ServerSetUseCompassInsteadOfGPS", flags: 0x00220cc0, params: P_PRIMALWEAPONGPS_SERVERSETUSECOMPASSINSTEADOFGPS },
    GenRpc { field_net_index: 59, name: "ServerShowBoth", flags: 0x00220c40, params: &[] },
    GenRpc { field_net_index: 60, name: "ServerShowGPSOnly", flags: 0x00220c40, params: &[] },
    GenRpc { field_net_index: 61, name: "ServerShowMapOnly", flags: 0x00220c40, params: &[] },
    GenRpc { field_net_index: 62, name: "ServerShowNone", flags: 0x00220c40, params: &[] },
];
const FIELDS_PRIMALWEAPONGPS: &[GenField] = &[
    GenField { handle: 0, name: "ItemBalloonLocation", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bUseCompassInsteadOfGPS", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const P_SHOOTERWEAPON_INSTANT_NETSIMULATEFORCESHOT: &[GenParam] = &[
    GenParam { name: "ShotOrigin", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "ShootDir", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
];
const P_SHOOTERWEAPON_INSTANT_SERVERNOTIFYSHOT: &[GenParam] = &[
    GenParam { name: "Impacts", prop_class: "ArrayProperty", detail: "StructProperty(HitResult)", sub_fields: &[] },
    GenParam { name: "ShootDirs", prop_class: "ArrayProperty", detail: "StructProperty(Vector_NetQuantizeNormal)", sub_fields: &[] },
];
const P_SHOOTERWEAPON_INSTANT_SERVERNOTIFYSHOTORIGIN: &[GenParam] = &[
    GenParam { name: "Origin", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "Impacts", prop_class: "ArrayProperty", detail: "StructProperty(HitResult)", sub_fields: &[] },
    GenParam { name: "ShootDirs", prop_class: "ArrayProperty", detail: "StructProperty(Vector_NetQuantizeNormal)", sub_fields: &[] },
];
const P_SHOOTERWEAPON_INSTANT_SIMULATEINSTANTHIT: &[GenParam] = &[
    GenParam { name: "Origin", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "ShootDir", prop_class: "StructProperty", detail: "Vector_NetQuantizeNormal", sub_fields: &[] },
    GenParam { name: "bForceOnLocal", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ShotIndex", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const RPCS_SHOOTERWEAPON_INSTANT: &[GenRpc] = &[
    GenRpc { field_net_index: 56, name: "NetSimulateForceShot", flags: 0x04824cc0, params: P_SHOOTERWEAPON_INSTANT_NETSIMULATEFORCESHOT },
    GenRpc { field_net_index: 57, name: "ServerNotifyShot", flags: 0x00280cc0, params: P_SHOOTERWEAPON_INSTANT_SERVERNOTIFYSHOT },
    GenRpc { field_net_index: 58, name: "ServerNotifyShotOrigin", flags: 0x00a80cc0, params: P_SHOOTERWEAPON_INSTANT_SERVERNOTIFYSHOTORIGIN },
    GenRpc { field_net_index: 59, name: "SimulateInstantHit", flags: 0x04824c40, params: P_SHOOTERWEAPON_INSTANT_SIMULATEINSTANTHIT },
];
const FIELDS_SHOOTERWEAPON_INSTANT: &[GenField] = &[];
const P_SHOOTERWEAPON_PROJECTILE_CLIENTSFIREPROJECTILE: &[GenParam] = &[
    GenParam { name: "Origin", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "ShootDir", prop_class: "StructProperty", detail: "Vector_NetQuantizeNormal", sub_fields: &[] },
];
const P_SHOOTERWEAPON_PROJECTILE_CLIENTSFIREPROJECTILEEX: &[GenParam] = &[
    GenParam { name: "Origin", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
    GenParam { name: "ShootDir", prop_class: "StructProperty", detail: "Vector_NetQuantizeNormal", sub_fields: &[] },
    GenParam { name: "Speed", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "RandomSeed", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERWEAPON_PROJECTILE_SETLOCKEDTARGET: &[GenParam] = &[
    GenParam { name: "Actor", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bIsLocked", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const RPCS_SHOOTERWEAPON_PROJECTILE: &[GenRpc] = &[
    GenRpc { field_net_index: 56, name: "ClientsFireProjectile", flags: 0x00884cc0, params: P_SHOOTERWEAPON_PROJECTILE_CLIENTSFIREPROJECTILE },
    GenRpc { field_net_index: 57, name: "ClientsFireProjectileEx", flags: 0x00884cc0, params: P_SHOOTERWEAPON_PROJECTILE_CLIENTSFIREPROJECTILEEX },
    GenRpc { field_net_index: 58, name: "ServerFireProjectile", flags: 0x00a80cc0, params: P_SHOOTERWEAPON_PROJECTILE_CLIENTSFIREPROJECTILE },
    GenRpc { field_net_index: 59, name: "ServerFireProjectileEx", flags: 0x00a80cc0, params: P_SHOOTERWEAPON_PROJECTILE_CLIENTSFIREPROJECTILEEX },
    GenRpc { field_net_index: 60, name: "SetLockedTarget", flags: 0x00280cc0, params: P_SHOOTERWEAPON_PROJECTILE_SETLOCKEDTARGET },
];
const FIELDS_SHOOTERWEAPON_PROJECTILE: &[GenField] = &[];
const RPCS_SHOOTERWEAPON_PLACER: &[GenRpc] = &[
    GenRpc { field_net_index: 56, name: "ServerDetonateExplosives", flags: 0x00280cc0, params: &[] },
];
const FIELDS_SHOOTERWEAPON_PLACER: &[GenField] = &[];
const P_SHOOTERWEAPON_PLACERTRANSGPS_CLIENTSHOWTRANSPONDERS: &[GenParam] = &[
    GenParam { name: "bValue", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_SHOOTERWEAPON_PLACERTRANSGPS_SERVERSETFREQUENCY: &[GenParam] = &[
    GenParam { name: "Freq", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
];
const RPCS_SHOOTERWEAPON_PLACERTRANSGPS: &[GenRpc] = &[
    GenRpc { field_net_index: 57, name: "ClientShowTransponders", flags: 0x01080cc0, params: P_SHOOTERWEAPON_PLACERTRANSGPS_CLIENTSHOWTRANSPONDERS },
    GenRpc { field_net_index: 58, name: "ServerAttachToSelf", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 59, name: "ServerSetFrequency", flags: 0x00220cc0, params: P_SHOOTERWEAPON_PLACERTRANSGPS_SERVERSETFREQUENCY },
];
const FIELDS_SHOOTERWEAPON_PLACERTRANSGPS: &[GenField] = &[];
const P_SHOOTERWEAPON_INSTANTCHARGING_SERVERSETCHARGING: &[GenParam] = &[
    GenParam { name: "StartTime", prop_class: "DoubleProperty", detail: "-", sub_fields: &[] },
];
const RPCS_SHOOTERWEAPON_INSTANTCHARGING: &[GenRpc] = &[
    GenRpc { field_net_index: 61, name: "ServerSetCharging", flags: 0x00220cc0, params: P_SHOOTERWEAPON_INSTANTCHARGING_SERVERSETCHARGING },
];
const FIELDS_SHOOTERWEAPON_INSTANTCHARGING: &[GenField] = &[
    GenField { handle: 0, name: "ChargeStartTime", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const P_PRIMALWEAPONBOW_SERVERSETPULLSTRING: &[GenParam] = &[
    GenParam { name: "bIsPulling", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const RPCS_PRIMALWEAPONBOW: &[GenRpc] = &[
    GenRpc { field_net_index: 62, name: "ServerSetPullString", flags: 0x00280cc0, params: P_PRIMALWEAPONBOW_SERVERSETPULLSTRING },
];
const FIELDS_PRIMALWEAPONBOW: &[GenField] = &[
    GenField { handle: 0, name: "bIsPullingString", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const P_PRIMALWEAPONELECTRONICBINOCULARS_CLIENTSETACTIVATENIGHTVISION: &[GenParam] = &[
    GenParam { name: "bActive", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
];
const RPCS_PRIMALWEAPONELECTRONICBINOCULARS: &[GenRpc] = &[
    GenRpc { field_net_index: 56, name: "ClientSetActivateNightVision", flags: 0x01020cc0, params: P_PRIMALWEAPONELECTRONICBINOCULARS_CLIENTSETACTIVATENIGHTVISION },
    GenRpc { field_net_index: 57, name: "ServerSetActivateNightVision", flags: 0x00220cc0, params: P_PRIMALWEAPONELECTRONICBINOCULARS_CLIENTSETACTIVATENIGHTVISION },
];
const FIELDS_PRIMALWEAPONELECTRONICBINOCULARS: &[GenField] = &[];
const P_PRIMALSTRUCTUREITEMCONTAINER_NETSETCONTAINERACTIVE: &[GenParam] = &[
    GenParam { name: "bActive", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "FuelItemClass", prop_class: "ClassProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "FuelColorIndex", prop_class: "Int16Property", detail: "-", sub_fields: &[] },
];
const P_PRIMALSTRUCTUREITEMCONTAINER_NETUPDATEBOXNAME: &[GenParam] = &[
    GenParam { name: "NewBoxName", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALSTRUCTUREITEMCONTAINER_NETUPDATELOCATION: &[GenParam] = &[
    GenParam { name: "NewLocation", prop_class: "StructProperty", detail: "Vector", sub_fields: &[] },
];
const P_PRIMALSTRUCTUREITEMCONTAINER_UPDATETRIBEGROUPINVENTORYRANK: &[GenParam] = &[
    GenParam { name: "NewRank", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
];
const RPCS_PRIMALSTRUCTUREITEMCONTAINER: &[GenRpc] = &[
    GenRpc { field_net_index: 93, name: "NetSetContainerActive", flags: 0x00024cc0, params: P_PRIMALSTRUCTUREITEMCONTAINER_NETSETCONTAINERACTIVE },
    GenRpc { field_net_index: 94, name: "NetSetFuelEmitter", flags: 0x00024cc0, params: &[] },
    GenRpc { field_net_index: 95, name: "NetUpdateBoxName", flags: 0x00024cc0, params: P_PRIMALSTRUCTUREITEMCONTAINER_NETUPDATEBOXNAME },
    GenRpc { field_net_index: 96, name: "NetUpdateLocation", flags: 0x04824cc0, params: P_PRIMALSTRUCTUREITEMCONTAINER_NETUPDATELOCATION },
    GenRpc { field_net_index: 100, name: "UpdateTribeGroupInventoryRank", flags: 0x00024cc0, params: P_PRIMALSTRUCTUREITEMCONTAINER_UPDATETRIBEGROUPINVENTORYRANK },
];
const FIELDS_PRIMALSTRUCTUREITEMCONTAINER: &[GenField] = &[
    GenField { handle: 0, name: "bContainerActivated", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bPoweredUsingBattery", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bPoweredHasBattery", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bPoweredUsingSolar", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bIsLocked", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bIsPinLocked", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bHasFuel", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "BoxName", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bIsPowered", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bAutoActivateWhenNoPower", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "NetDestructionTime", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "LinkedPowerJunctionStructureID", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "CurrentItemCount", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "MaxItemCount", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "MapMarkerLocationInfo", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "DeathCacheCreationTime", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "ReplicatedFuelItemClass", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "ReplicatedFuelItemColorIndex", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "TribeGroupInventoryRank", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "LastDeactivatedTime", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "LastActivatedTime", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "DeathCacheCharacterID", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bIsUsingAlternateFuel", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const RPCS_PRIMALSTRUCTUREITEMCONTAINER_SUPPLYCRATE: &[GenRpc] = &[];
const FIELDS_PRIMALSTRUCTUREITEMCONTAINER_SUPPLYCRATE: &[GenField] = &[
    GenField { handle: 0, name: "bAppliedBuff", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "LastMatineeUpdatedActorLocation", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "SpawnInInDamageCollisionBoxExtent", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bIsUnderWaterCrate", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const RPCS_DROPPEDITEM: &[GenRpc] = &[];
const FIELDS_DROPPEDITEM: &[GenField] = &[
    GenField { handle: 0, name: "MyItemInfo", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bAssignedToTribePickupOnly", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "AssignedToTribeID", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "DroppedByName", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "DroppedItemDestructionTime", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "NetDroppedMeshOverride", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "NetDroppedMeshMaterialOverride", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "NetDroppedMeshOverrideScale3D", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "SpawnDropSoundTime", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const RPCS_DROPPEDITEMEGG: &[GenRpc] = &[];
const FIELDS_DROPPEDITEMEGG: &[GenField] = &[
    GenField { handle: 0, name: "bIsEggTooHot", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bIsEggTooCold", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const RPCS_DROPPEDITEMTORCH: &[GenRpc] = &[];
const FIELDS_DROPPEDITEMTORCH: &[GenField] = &[
    GenField { handle: 0, name: "FireIsOn", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const RPCS_DROPPEDITEMMISSION: &[GenRpc] = &[];
const FIELDS_DROPPEDITEMMISSION: &[GenField] = &[
    GenField { handle: 0, name: "OwnerMission", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const RPCS_MATINEEACTOR: &[GenRpc] = &[];
const FIELDS_MATINEEACTOR: &[GenField] = &[
    GenField { handle: 0, name: "PlayRate", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bLooping", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "InterpPosition", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "GroupActorInfos", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bIsPlaying", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bReversePlayback", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bPaused", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "ReplicationForceIsPlaying", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];

// Stage 150-C tables (see the `EXTRA_GEN_CLASSES` note above).
const RPCS_EMITTER: &[GenRpc] = &[];
const FIELDS_EMITTER: &[GenField] = &[
    GenField { handle: 0, name: "bCurrentlyActive", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const RPCS_PRIMALEMITTERSPAWNABLE: &[GenRpc] = &[];
const FIELDS_PRIMALEMITTERSPAWNABLE: &[GenField] = &[];
// PDB-verified param order is declaration order (== wire order): the generated
// `Z_Construct_UFunction_*` bodies build properties in reverse (last param
// first), and `exec*` steps them back in declaration order. Client/server
// `Z_Construct_UFunction_APrimalBuff_*` agree on flags and property classes:
// ClientReceiveRelatedMissionData builds Bool `InHasRelatedMission` then
// Object `InMission` (C++ `(AMissionType*, bool)`), Multi_SyncBuffLifetime
// builds Float `NewDeactivateAfterTime` (C++ `(float)`), NetDeactivate and
// NetResetBuffStart build no params (C++ `()`).
const P_PRIMALBUFF_CLIENTRECEIVERELATEDMISSIONDATA: &[GenParam] = &[
    GenParam { name: "InMission", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "InHasRelatedMission", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALBUFF_MULTI_SYNCBUFFLIFETIME: &[GenParam] = &[
    GenParam { name: "NewDeactivateAfterTime", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
];
const RPCS_PRIMALBUFF: &[GenRpc] = &[
    GenRpc { field_net_index: 32, name: "ClientReceiveRelatedMissionData", flags: 0x01020cc0, params: P_PRIMALBUFF_CLIENTRECEIVERELATEDMISSIONDATA },
    GenRpc { field_net_index: 34, name: "Multi_SyncBuffLifetime", flags: 0x04024cc0, params: P_PRIMALBUFF_MULTI_SYNCBUFFLIFETIME },
    GenRpc { field_net_index: 35, name: "NetDeactivate", flags: 0x00024cc0, params: &[] },
    GenRpc { field_net_index: 36, name: "NetResetBuffStart", flags: 0x00024cc0, params: &[] },
    GenRpc { field_net_index: 38, name: "ServerRequestRelatedMissionData", flags: 0x00220cc0, params: &[] },
];
const FIELDS_PRIMALBUFF: &[GenField] = &[
    GenField { handle: 0, name: "BuffStartTime", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "DamageCauser", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "RelatedMission", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bHasRelatedMission", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const P_PRIMALBUFF_COMPANION_SERVER_SETCOMPANIONSTATE: &[GenParam] = &[
    GenParam { name: "NewState", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
];
const RPCS_PRIMALBUFF_COMPANION: &[GenRpc] = &[
    GenRpc { field_net_index: 41, name: "Server_SetCompanionState", flags: 0x04220cc0, params: P_PRIMALBUFF_COMPANION_SERVER_SETCOMPANIONSTATE },
];
const FIELDS_PRIMALBUFF_COMPANION: &[GenField] = &[
    GenField { handle: 0, name: "CompanionState_Current", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "CompanionState_Previous", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const P_PRIMALBUFF_GRAPPLED_SERVER_SYNCOWNERINPUTS: &[GenParam] = &[
    GenParam { name: "NewInputs", prop_class: "StructProperty", detail: "Vector2D", sub_fields: &[] },
];
const P_PRIMALBUFF_GRAPPLED_SERVER_SETGRAPPLESTATE: &[GenParam] = &[
    GenParam { name: "NewGrappleState", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bForceUpdate", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALBUFF_GRAPPLED_SERVER_SUGGESTTETHERLENGTH: &[GenParam] = &[
    GenParam { name: "NewTetherLength", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALBUFF_GRAPPLED_SERVER_SUGGESTTETHERLENGTHS: &[GenParam] = &[
    GenParam { name: "NewTetherLengths", prop_class: "ArrayProperty", detail: "FloatProperty", sub_fields: &[] },
];
const RPCS_PRIMALBUFF_GRAPPLED: &[GenRpc] = &[
    GenRpc { field_net_index: 44, name: "Server_SyncOwnerInputs", flags: 0x04a20cc0, params: P_PRIMALBUFF_GRAPPLED_SERVER_SYNCOWNERINPUTS },
    GenRpc { field_net_index: 45, name: "Server_SetGrappleState", flags: 0x04220cc0, params: P_PRIMALBUFF_GRAPPLED_SERVER_SETGRAPPLESTATE },
    GenRpc { field_net_index: 46, name: "Server_SuggestTetherLength", flags: 0x04220cc0, params: P_PRIMALBUFF_GRAPPLED_SERVER_SUGGESTTETHERLENGTH },
    GenRpc { field_net_index: 47, name: "Server_SuggestTetherLengths", flags: 0x04220cc0, params: P_PRIMALBUFF_GRAPPLED_SERVER_SUGGESTTETHERLENGTHS },
];
const FIELDS_PRIMALBUFF_GRAPPLED: &[GenField] = &[
    GenField { handle: 0, name: "GrappleState_Current", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "ReplicatedGrappleTethers", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bHasAnyGrappledChars", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bLastIsOwnerSwinging", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bIsOwnerAgainstSurface", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const P_PRIMALBUFF_MISSIONDATA_SERVERREQUESTSTARTMISSIONWITHMISSIONTAG: &[GenParam] = &[
    GenParam { name: "MissionTag", prop_class: "NameProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "FromDispatcher", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALBUFF_MISSIONDATA_SERVERREQUESTSTARTMISSION: &[GenParam] = &[
    GenParam { name: "MissionType", prop_class: "ClassProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "FromDispatcher", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALBUFF_MISSIONDATA_SERVERREQUESTEQUIPMISSIONITEM: &[GenParam] = &[
    GenParam { name: "Mission", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "ItemID", prop_class: "StructProperty", detail: "ItemNetID", sub_fields: &[] },
];
const P_PRIMALBUFF_MISSIONDATA_SERVERREQUESTTOGGLEWEAPON: &[GenParam] = &[
    GenParam { name: "Mission", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALBUFF_MISSIONDATA_SERVERREQUESTMISSIONELIGIBILITYCHECK: &[GenParam] = &[
    GenParam { name: "dispatcherFilter", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const RPCS_PRIMALBUFF_MISSIONDATA: &[GenRpc] = &[
    GenRpc { field_net_index: 43, name: "ServerMulticastRequiredProps", flags: 0x04220cc0, params: &[] },
    GenRpc { field_net_index: 44, name: "ServerRequestStartMissionWithMissionTag", flags: 0x04220cc0, params: P_PRIMALBUFF_MISSIONDATA_SERVERREQUESTSTARTMISSIONWITHMISSIONTAG },
    GenRpc { field_net_index: 45, name: "ServerRequestStartMission", flags: 0x04220cc0, params: P_PRIMALBUFF_MISSIONDATA_SERVERREQUESTSTARTMISSION },
    GenRpc { field_net_index: 46, name: "ServerRequestCancelMission", flags: 0x04220cc0, params: &[] },
    GenRpc { field_net_index: 47, name: "ServerRequestEquipMissionItem", flags: 0x04220cc0, params: P_PRIMALBUFF_MISSIONDATA_SERVERREQUESTEQUIPMISSIONITEM },
    GenRpc { field_net_index: 48, name: "ServerRequestToggleWeapon", flags: 0x04220cc0, params: P_PRIMALBUFF_MISSIONDATA_SERVERREQUESTTOGGLEWEAPON },
    GenRpc { field_net_index: 49, name: "ServerRequestMissionEligibilityCheck", flags: 0x00220cc0, params: P_PRIMALBUFF_MISSIONDATA_SERVERREQUESTMISSIONELIGIBILITYCHECK },
];
const FIELDS_PRIMALBUFF_MISSIONDATA: &[GenField] = &[
    GenField { handle: 0, name: "ActiveMissionIndex", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "CurrentMissions", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "MissionIndicatorParticles", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "PendingMission", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const P_MISSIONTYPE_SERVERREQUESTTOGGLEWEAPON: &[GenParam] = &[
    GenParam { name: "Character", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const RPCS_MISSIONTYPE: &[GenRpc] = &[
    GenRpc { field_net_index: 35, name: "ServerRequestToggleWeapon", flags: 0x0c020c00, params: P_MISSIONTYPE_SERVERREQUESTTOGGLEWEAPON },
];
const FIELDS_MISSIONTYPE: &[GenField] = &[
    GenField { handle: 0, name: "MissionState", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "MissionPhaseIndex", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "PlayersOnMission", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "MissionStartNetworkTime", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "MissionDispatcher", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "PostSetupMissionStartNetworkTime", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const P_PAINTINGSTREAMINGCOMPONENT_SERVERREQUESTPAINTINGSTREAM: &[GenParam] = &[
    GenParam { name: "PaintingComponent", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
];
const RPCS_PAINTINGSTREAMINGCOMPONENT: &[GenRpc] = &[
    GenRpc { field_net_index: 2, name: "ServerRequestPaintingStream", flags: 0x00240cc1, params: P_PAINTINGSTREAMINGCOMPONENT_SERVERREQUESTPAINTINGSTREAM },
    GenRpc { field_net_index: 3, name: "ServerCancelPaintingStream", flags: 0x00240cc1, params: P_PAINTINGSTREAMINGCOMPONENT_SERVERREQUESTPAINTINGSTREAM },
    GenRpc { field_net_index: 4, name: "ServerSendNextChunk", flags: 0x00240cc1, params: P_PAINTINGSTREAMINGCOMPONENT_SERVERREQUESTPAINTINGSTREAM },
];
const FIELDS_PAINTINGSTREAMINGCOMPONENT: &[GenField] = &[];
const RPCS_PRIMALDINOSTATUSCOMPONENT: &[GenRpc] = &[];
const FIELDS_PRIMALDINOSTATUSCOMPONENT: &[GenField] = &[
    GenField { handle: 0, name: "ReplicatedGlobalMaxStatusValues", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "ReplicatedBaseLevelMaxStatusValues", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "DinoImprintingQuality", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "ReplicatedGlobalCurrentStatusValues", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const RPCS_PRIMALRAFT: &[GenRpc] = &[];
const FIELDS_PRIMALRAFT: &[GenField] = &[
    GenField { handle: 0, name: "NetworkCreationTime", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const P_PRIMALSHIP_SERVER_HANDLESHIPPITCH: &[GenParam] = &[
    GenParam { name: "NewPitchDir", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bShouldReturntoNeutralPitch", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALSHIP_SERVERREQUESTCONSUMEFUEL: &[GenParam] = &[
    GenParam { name: "bGiveItem", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALSHIP_SERVER_CHANGELIGHTCOLOR: &[GenParam] = &[
    GenParam { name: "NewColor", prop_class: "StructProperty", detail: "Color", sub_fields: &[] },
];
const P_PRIMALSHIP_SERVER_ACTIVATESHIELD: &[GenParam] = &[
    GenParam { name: "bIsActive", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const RPCS_PRIMALSHIP: &[GenRpc] = &[
    GenRpc { field_net_index: 261, name: "Server_HandleShipPitch", flags: 0x00220cc0, params: P_PRIMALSHIP_SERVER_HANDLESHIPPITCH },
    GenRpc { field_net_index: 262, name: "Server_RequestCreateSteeringWheel", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 263, name: "Server_FireAbilityA", flags: 0x04220cc0, params: &[] },
    GenRpc { field_net_index: 264, name: "Server_FireAbilityB", flags: 0x04220cc0, params: &[] },
    GenRpc { field_net_index: 265, name: "Server_ResetPitch", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 266, name: "ServerRequestConsumeFuel", flags: 0x00220cc0, params: P_PRIMALSHIP_SERVERREQUESTCONSUMEFUEL },
    GenRpc { field_net_index: 267, name: "ServerRequestForceInventoryRefresh", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 268, name: "Server_ChangeLightColor", flags: 0x00a20cc0, params: P_PRIMALSHIP_SERVER_CHANGELIGHTCOLOR },
    GenRpc { field_net_index: 269, name: "Server_ToggleHeadlights", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 270, name: "Server_ActivateShield", flags: 0x00220cc0, params: P_PRIMALSHIP_SERVER_ACTIVATESHIELD },
];
const FIELDS_PRIMALSHIP: &[GenField] = &[
    GenField { handle: 0, name: "Driver", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "AttachedDriverSeatInstance", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "AttachedDriverSeat", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "TargetPitch", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "VerticalDirection", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bIsMovingVertically", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bIsVulnerable", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "ActorsToIgnoreOnTrace", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "CurFuelInfo", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "CurrentGear", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "CurSpeed", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "ReplicatedLocation", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "ReplicatedRotation", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "ReplicatedPitch", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bCurLightState", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bCurShieldState", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "ReplicatedAnimVelocity", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const P_PRIMALSHIPABILITYCOMPONENT_SERVER_SETDEFAULTABILITY: &[GenParam] = &[
    GenParam { name: "SlotIndex", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "NewClass", prop_class: "ClassProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALSHIPABILITYCOMPONENT_SERVER_REQUESTUPDATEABILITYSTATE: &[GenParam] = &[
    GenParam { name: "Index", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "NewState", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
];
const RPCS_PRIMALSHIPABILITYCOMPONENT: &[GenRpc] = &[
    GenRpc { field_net_index: 16, name: "Server_SetDefaultAbility", flags: 0x04220cc0, params: P_PRIMALSHIPABILITYCOMPONENT_SERVER_SETDEFAULTABILITY },
    GenRpc { field_net_index: 17, name: "Server_RequestUpdateAbilityState", flags: 0x00240cc1, params: P_PRIMALSHIPABILITYCOMPONENT_SERVER_REQUESTUPDATEABILITYSTATE },
];
const FIELDS_PRIMALSHIPABILITYCOMPONENT: &[GenField] = &[
    GenField { handle: 0, name: "bAbilityAActive", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bAbilityBActive", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bAbilityAOnCooldown", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bAbilityBOnCooldown", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bAbilityAForceExited", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bAbilityBForceExited", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bAbilityCActive", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bAbilityCOnCooldown", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bAbilityCForceExited", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bAbilityDActive", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bAbilityDOnCooldown", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bAbilityDForceExited", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "CooldownEntries", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "CachedAbilityInfo", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const P_PRIMALSTINGERSHIP_SERVER_SETFORWARDINPUTMAGNITUDE: &[GenParam] = &[
    GenParam { name: "Val", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALSTINGERSHIP_SERVER_SETSTRAFEINPUTMAGNITUDE: &[GenParam] = &[
    GenParam { name: "Val", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
];
const P_PRIMALSTINGERSHIP_SERVERREQUESTCONSUMEFUEL: &[GenParam] = &[
    GenParam { name: "bGiveItem", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const RPCS_PRIMALSTINGERSHIP: &[GenRpc] = &[
    GenRpc { field_net_index: 247, name: "Server_SetForwardInputMagnitude", flags: 0x00220cc0, params: P_PRIMALSTINGERSHIP_SERVER_SETFORWARDINPUTMAGNITUDE },
    GenRpc { field_net_index: 248, name: "Server_SetStrafeInputMagnitude", flags: 0x00220cc0, params: P_PRIMALSTINGERSHIP_SERVER_SETSTRAFEINPUTMAGNITUDE },
    GenRpc { field_net_index: 249, name: "Server_FireAbilityA", flags: 0x04220cc0, params: &[] },
    GenRpc { field_net_index: 250, name: "Server_StopAbilityA", flags: 0x04220cc0, params: &[] },
    GenRpc { field_net_index: 251, name: "Server_FireAbilityB", flags: 0x04220cc0, params: &[] },
    GenRpc { field_net_index: 252, name: "Server_StopAbilityB", flags: 0x04220cc0, params: &[] },
    GenRpc { field_net_index: 253, name: "Server_FireAbilityC", flags: 0x04220cc0, params: &[] },
    GenRpc { field_net_index: 254, name: "Server_StopAbilityC", flags: 0x04220cc0, params: &[] },
    GenRpc { field_net_index: 255, name: "Server_FireAbilityD", flags: 0x04220cc0, params: &[] },
    GenRpc { field_net_index: 256, name: "Server_StopAbilityD", flags: 0x04220cc0, params: &[] },
    GenRpc { field_net_index: 257, name: "Server_ToggleHeadlights", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 258, name: "ServerRequestForceInventoryRefresh", flags: 0x00220cc0, params: &[] },
    GenRpc { field_net_index: 259, name: "ServerRequestConsumeFuel", flags: 0x00220cc0, params: P_PRIMALSTINGERSHIP_SERVERREQUESTCONSUMEFUEL },
];
const FIELDS_PRIMALSTINGERSHIP: &[GenField] = &[
    GenField { handle: 0, name: "bCurLightState", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "CurFuelInfo", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "ForwardInputMagnitude", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "StrafeInputMagnitude", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const RPCS_PRIMALSTRUCTURESEATING: &[GenRpc] = &[];
const FIELDS_PRIMALSTRUCTURESEATING: &[GenField] = &[
    GenField { handle: 0, name: "SeatedCharacter", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "CharacterPerSeat", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const RPCS_PRIMALSTRUCTURETURRETBALLISTA: &[GenRpc] = &[
    GenRpc { field_net_index: 111, name: "ServerSwitchAmmoType", flags: 0x00220cc0, params: &[] },
];
const FIELDS_PRIMALSTRUCTURETURRETBALLISTA: &[GenField] = &[
    GenField { handle: 0, name: "bIsLoaded", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bIsShooting", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bIsTryingToShoot", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "AmmoCount", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "CurrentAmmoItemTemplate", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "YawViewRotation", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "PitctViewRotation", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bIsTargeting", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const RPCS_PRIMALSTRUCTUREBED: &[GenRpc] = &[];
const FIELDS_PRIMALSTRUCTUREBED: &[GenField] = &[
    GenField { handle: 0, name: "LinkedPlayerID", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "LinkedPlayerName", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "BedName", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "NextAllowedUseTime", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const RPCS_PRIMALSTRUCTURETURRET: &[GenRpc] = &[];
const FIELDS_PRIMALSTRUCTURETURRET: &[GenField] = &[
    GenField { handle: 0, name: "Target", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "RangeSetting", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "AISetting", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "WarningSetting", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "NumBullets", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "LastFireTime", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "LastLongReloadStartTime", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bIsTargeting", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
// PDB-verified: client `Z_Construct_UFunction_APrimalStructureDoor_NetGotoDoorState`
// @0x1f38900 and server @0x1bc1f20 pass flags 0x00024cc0 and build one
// `UInt8Property` param `DoorState` (C++ `(signed char)`); no enum pointer is
// passed to the property ctor, so the wire type is a plain byte.
const P_PRIMALSTRUCTUREDOOR_NETGOTODOORSTATE: &[GenParam] = &[
    GenParam { name: "DoorState", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
];
const RPCS_PRIMALSTRUCTUREDOOR: &[GenRpc] = &[
    GenRpc { field_net_index: 77, name: "NetGotoDoorState", flags: 0x00024cc0, params: P_PRIMALSTRUCTUREDOOR_NETGOTODOORSTATE },
];
const FIELDS_PRIMALSTRUCTUREDOOR: &[GenField] = &[
    GenField { handle: 0, name: "DoorOpenState", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bIsLocked", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bIsPinLocked", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bAdminOnlyAccess", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const P_PRIMALSTRUCTUREELEVATORPLATFORM_SERVERACTIVATE: &[GenParam] = &[
    GenParam { name: "ForPC", prop_class: "ObjectProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "bForceDirection", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Dir", prop_class: "ByteProperty", detail: "-", sub_fields: &[] },
];
const RPCS_PRIMALSTRUCTUREELEVATORPLATFORM: &[GenRpc] = &[
    GenRpc { field_net_index: 80, name: "ServerActivate", flags: 0x00220cc0, params: P_PRIMALSTRUCTUREELEVATORPLATFORM_SERVERACTIVATE },
];
const FIELDS_PRIMALSTRUCTUREELEVATORPLATFORM: &[GenField] = &[
    GenField { handle: 0, name: "CarriedActors", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "CurrentLiftedWeight", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bIsActivated", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "CurrentState", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bIsLocked", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bIsPinLocked", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
    GenField { handle: 0, name: "bAdminOnlyAccess", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];
const P_PRIMALWHEELEDVEHICLECHARACTER_SERVERHONK: &[GenParam] = &[
    GenParam { name: "bEnable", prop_class: "BoolProperty", detail: "-", sub_fields: &[] },
];
const RPCS_PRIMALWHEELEDVEHICLECHARACTER: &[GenRpc] = &[
    GenRpc { field_net_index: 243, name: "ServerHonk", flags: 0x00220cc0, params: P_PRIMALWHEELEDVEHICLECHARACTER_SERVERHONK },
];
const FIELDS_PRIMALWHEELEDVEHICLECHARACTER: &[GenField] = &[];
const RPCS_ONLINEBEACON: &[GenRpc] = &[];
const FIELDS_ONLINEBEACON: &[GenField] = &[];
const RPCS_ONLINEBEACONCLIENT: &[GenRpc] = &[];
const FIELDS_ONLINEBEACONCLIENT: &[GenField] = &[];
const P_PARTYBEACONCLIENT_SERVERRESERVATIONREQUEST: &[GenParam] = &[
    GenParam { name: "SessionId", prop_class: "StrProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "Reservation", prop_class: "StructProperty", detail: "PartyReservation", sub_fields: &[] },
];
const P_PARTYBEACONCLIENT_SERVERCANCELRESERVATIONREQUEST: &[GenParam] = &[
    GenParam { name: "PartyLeader", prop_class: "StructProperty", detail: "UniqueNetIdRepl", sub_fields: &[] },
];
const RPCS_PARTYBEACONCLIENT: &[GenRpc] = &[
    GenRpc { field_net_index: 29, name: "ServerReservationRequest", flags: 0x80280cc0, params: P_PARTYBEACONCLIENT_SERVERRESERVATIONREQUEST },
    GenRpc { field_net_index: 30, name: "ServerCancelReservationRequest", flags: 0x80280cc0, params: P_PARTYBEACONCLIENT_SERVERCANCELRESERVATIONREQUEST },
];
const FIELDS_PARTYBEACONCLIENT: &[GenField] = &[];
const P_WHEELEDVEHICLEMOVEMENTCOMPONENT_SERVERUPDATESTATE: &[GenParam] = &[
    GenParam { name: "InSteeringInput", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "InThrottleInput", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "InBrakeInput", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "InHandbrakeInput", prop_class: "FloatProperty", detail: "-", sub_fields: &[] },
    GenParam { name: "CurrentGear", prop_class: "IntProperty", detail: "-", sub_fields: &[] },
];
const RPCS_WHEELEDVEHICLEMOVEMENTCOMPONENT: &[GenRpc] = &[
    GenRpc { field_net_index: 3, name: "ServerUpdateState", flags: 0x80280cc0, params: P_WHEELEDVEHICLEMOVEMENTCOMPONENT_SERVERUPDATESTATE },
];
const FIELDS_WHEELEDVEHICLEMOVEMENTCOMPONENT: &[GenField] = &[
    GenField { handle: 0, name: "ReplicatedState", prop_class: "-", detail: "-", array_index: 0, condition: 0, flags: 0x0 },
];

/// The 24 generated classes with own net fields (`field_count > 0`).
pub fn nonempty_gen_classes() -> impl Iterator<Item = &'static GenClassSpec> {
    ALL_GEN_CLASSES.iter().filter(|c| c.field_count > 0)
}

/// Looks up one generated class by short name or full UE4 path.
pub fn find_gen_class(name_or_path: &str) -> Option<&'static GenClassSpec> {
    ALL_GEN_CLASSES
        .iter()
        .chain(EXTRA_GEN_CLASSES.iter())
        .chain(EXTRA_REPLICATED_CLASSES.iter())
        .find(|c| c.short_name == name_or_path || c.class_path == name_or_path)
}

/// UE 4.5 `EFunctionFlags` direction bits (mirror of `replayout::func_flags`).
pub const FUNC_NET_SERVER_BIT: u32 = 0x0020_0000;
pub const FUNC_NET_CLIENT_BIT: u32 = 0x0100_0000;
pub const FUNC_NET_MULTICAST_BIT: u32 = 0x0000_4000;

/// Wire direction of a generated RPC: flag bit first, then `Server*` name, else client.
pub fn gen_rpc_direction(rpc: &GenRpc) -> RpcDirection {
    if rpc.flags & FUNC_NET_SERVER_BIT != 0 || rpc.name.starts_with("Server") {
        RpcDirection::Server
    } else if rpc.flags & FUNC_NET_MULTICAST_BIT != 0 || rpc.name.starts_with("Multi") {
        RpcDirection::NetMulticast
    } else {
        RpcDirection::Client
    }
}

/// Count of unique reachable server RPC names (see module counting note):
/// server-flagged or `Server*`-named stock entries, plus the `ServerExec` alias.
pub fn server_rpc_name_count() -> usize {
    let mut names: Vec<&'static str> = ALL_GEN_CLASSES
        .iter()
        .flat_map(|c| c.rpcs.iter())
        .filter(|r| gen_rpc_direction(r) == RpcDirection::Server)
        .map(|r| r.name)
        .collect();
    names.sort_unstable();
    names.dedup();
    names.push("ServerExec");
    names.len()
}

/// Count of unique `Client*`/`Multi*` RPC names across all generated classes.
pub fn client_multicast_rpc_name_count() -> usize {
    let mut names: Vec<&'static str> = ALL_GEN_CLASSES
        .iter()
        .flat_map(|c| c.rpcs.iter())
        .filter(|r| r.name.starts_with("Client") || r.name.starts_with("Multi"))
        .map(|r| r.name)
        .collect();
    names.sort_unstable();
    names.dedup();
    names.len()
}


/// PDB-verified wire schema for one stock `UScriptStruct` (Stage 142).
///
/// Every struct that reaches an RPC parameter must resolve here (or be a
/// `write_prop_value`-special-cased native struct such as `Vector`).
/// Returning `None` keeps the legacy empty-field struct, which the
/// `replayout` hard guard now rejects loudly at encode time instead of
/// silently writing 0 bits (the `ClientReceiveSpawnPoints` EOF disconnect).
/// Sizes in comments are the measured in-memory PDB struct sizes.
pub fn resolve_struct_type(name: &str) -> Option<PropType> {
    fn st<T: Into<String>>(name: &str, fields: Vec<(T, PropType)>) -> PropType {
        PropType::Struct {
            name: name.to_string(),
            fields: fields.into_iter().map(|(n, t)| (n.into(), t)).collect(),
        }
    }
    fn f(n: &str) -> (&str, PropType) {
        (n, PropType::Float)
    }
    fn item_net_id() -> PropType {
        st("ItemNetID", vec![("ItemID1", PropType::UInt32), ("ItemID2", PropType::UInt32)])
    }
    fn color() -> PropType {
        st(
            "Color",
            vec![("B", PropType::Byte), ("G", PropType::Byte), ("R", PropType::Byte), ("A", PropType::Byte)],
        )
    }
    fn linear_color() -> PropType {
        st("LinearColor", vec![f("R"), f("G"), f("B"), f("A")])
    }
    /// `DataSet` is self-referential (`ListChildDataSets`); `PropType` is a
    /// finite tree, so expand to a bounded depth: level 2 keeps the child
    /// list, level 3 is a leaf without it (1-level `DataSetLeaf`).
    fn data_set_fields(depth: u32) -> Vec<(&'static str, PropType)> {
        let mut fields: Vec<(&'static str, PropType)> = vec![
            ("DataSetName", PropType::Name),
            ("ListNames", PropType::DynamicArray(Box::new(PropType::Name))),
            ("ListStrings", PropType::DynamicArray(Box::new(PropType::Str))),
            ("ListInts", PropType::DynamicArray(Box::new(PropType::Int32))),
            ("ListFloats", PropType::DynamicArray(Box::new(PropType::Float))),
            ("ListObjects", PropType::DynamicArray(Box::new(PropType::Object))),
            ("ListActors", PropType::DynamicArray(Box::new(PropType::Object))),
        ];
        if depth < 2 {
            fields.push((
                "ListChildDataSets",
                PropType::DynamicArray(Box::new(st("DataSet", data_set_fields(depth + 1)))),
            ));
        }
        fields
    }
    Some(match name {
        // 16B
        "Plane" => st("Plane", vec![f("X"), f("Y"), f("Z"), f("W")]),
        // 16B
        "Quat" => st("Quat", vec![f("X"), f("Y"), f("Z"), f("W")]),
        // 4B
        "Color" => color(),
        "LinearColor" => linear_color(),
        "ItemNetID" => item_net_id(),
        // 40B PDB layouts (Stage 150-C, `APartyBeaconClient::ServerReservationRequest`):
        // `FPlayerReservation { FUniqueNetIdRepl UniqueId; FString ValidationStr; float ElapsedTime; }`
        // `FPartyReservation { int32 TeamNum; FUniqueNetIdRepl PartyLeader; TArray<FPlayerReservation> PartyMembers; }`
        // No custom `NetSerialize` in `ShooterGame.pdb`; plain field-order serialization.
        "PlayerReservation" => st(
            "PlayerReservation",
            vec![
                ("UniqueId", PropType::UniqueNetId),
                ("ValidationStr", PropType::Str),
                ("ElapsedTime", PropType::Float),
            ],
        ),
        "PartyReservation" => st(
            "PartyReservation",
            vec![
                ("TeamNum", PropType::Int32),
                ("PartyLeader", PropType::UniqueNetId),
                (
                    "PartyMembers",
                    PropType::DynamicArray(Box::new(st(
                        "PlayerReservation",
                        vec![
                            ("UniqueId", PropType::UniqueNetId),
                            ("ValidationStr", PropType::Str),
                            ("ElapsedTime", PropType::Float),
                        ],
                    ))),
                ),
            ],
        ),
        // 32B (PDB FInterpGroupActorInfo): two FNames + TArray<AActor*>.
        "InterpGroupActorInfo" => st(
            "InterpGroupActorInfo",
            vec![
                ("GroupName_DEPRECATED", PropType::Name),
                ("ObjectName", PropType::Name),
                ("Actors", PropType::DynamicArray(Box::new(PropType::Object))),
            ],
        ),
        // 72B: standard UE4 struct, sequential fields, no custom NetSerialize.
        "SpawnPointInfo" => st(
            "SpawnPointInfo",
            vec![
                ("SpawnPointID", PropType::Int32),
                ("BedName", PropType::Str),
                ("SpawnPointVolume", PropType::Object),
                ("SpawnPointActorClass", PropType::Object),
                ("AtLocation", PropType::Vector),
                ("NextAllowedUseTime", PropType::Double),
                ("bAllowedUse", PropType::Bool),
            ],
        ),
        // 24B
        "ItemCraftQueueEntry" => st(
            "ItemCraftQueueEntry",
            vec![
                ("ItemID", item_net_id()),
                ("Quantity", PropType::Int32),
                ("bIsRepair", PropType::Bool),
                ("bIgnoreInventoryRequirement", PropType::Bool),
                ("RepairPercentage", PropType::Float),
                ("RepairSpeedMultiplier", PropType::Float),
            ],
        ),
        // 40B
        "ServerCustomFolder" => st(
            "ServerCustomFolder",
            vec![
                ("InventoryCompType", PropType::Int32),
                ("FolderName", PropType::Str),
                ("CustomFolderItemIds", PropType::DynamicArray(Box::new(item_net_id()))),
            ],
        ),
        // 272B: 12 fixed FStrings (192B / 16B) expanded as named fields.
        "ArkTributePlayerDataListing" => {
            let mut fields: Vec<(String, PropType)> = vec![("PlayerDataID".to_string(), PropType::UInt64), ("PlayerName".to_string(), PropType::Str)];
            for i in 0..12 {
                fields.push((format!("PlayerStats[{i}]"), PropType::Str));
            }
            fields.extend([
                ("bWasAllowDPCUpload".to_string(), PropType::Bool),
                ("UploadingServerMapName".to_string(), PropType::Str),
                ("UploadingServerName".to_string(), PropType::Str),
                ("bWithItems".to_string(), PropType::Bool),
                ("ItemCount".to_string(), PropType::UInt32),
                ("Version".to_string(), PropType::Float),
                ("ExpirationTimeUTC".to_string(), PropType::UInt32),
            ]);
            st("ArkTributePlayerDataListing", fields)
        }
        // 256B: 12 fixed FStrings expanded as named fields.
        "ARKTributeDinoListing" => {
            let mut fields: Vec<(String, PropType)> = vec![("DinoName".to_string(), PropType::Str)];
            for i in 0..12 {
                fields.push((format!("DinoStats[{i}]"), PropType::Str));
            }
            fields.extend([
                ("DinoExperiencePoints".to_string(), PropType::Float),
                ("DinoClass".to_string(), PropType::Object),
                ("DinoClassName".to_string(), PropType::Str),
                ("DinoID1".to_string(), PropType::UInt32),
                ("DinoID2".to_string(), PropType::UInt32),
                ("ExpirationTimeUTC".to_string(), PropType::UInt32),
            ]);
            st("ARKTributeDinoListing", fields)
        }
        // 24B
        "CraftingResourceRequirement" => st(
            "CraftingResourceRequirement",
            vec![
                ("BaseResourceRequirement", PropType::Float),
                ("ResourceItemType", PropType::Object),
                ("bCraftingRequireExactResourceType", PropType::Bool),
            ],
        ),
        // 64B
        "AdminPlayerDataInfo" => st(
            "AdminPlayerDataInfo",
            vec![
                ("PlayerName", PropType::Str),
                ("PlayerSteamName", PropType::Str),
                ("SteamID", PropType::Str),
                ("LinkedPlayerID", PropType::Int64),
                ("IsHost", PropType::Bool),
            ],
        ),
        // 120B, recursive (see data_set_fields).
        "DataSet" => st("DataSet", data_set_fields(0)),
        // 48B
        "DinoAncestorsEntry" => st(
            "DinoAncestorsEntry",
            vec![
                ("MaleName", PropType::Str),
                ("MaleDinoID1", PropType::UInt32),
                ("MaleDinoID2", PropType::UInt32),
                ("FemaleName", PropType::Str),
                ("FemaleDinoID1", PropType::UInt32),
                ("FemaleDinoID2", PropType::UInt32),
            ],
        ),
        // 64B
        "AlivePlayerDataInfo" => st(
            "AlivePlayerDataInfo",
            vec![
                ("PlayerName", PropType::Str),
                ("PlayerSteamName", PropType::Str),
                ("PlayerID", PropType::UInt64),
                ("TribeName", PropType::Str),
                ("TargetingTeamID", PropType::UInt64),
            ],
        ),
        // 64B
        "AliveNameAndLocation" => st(
            "AliveNameAndLocation",
            vec![
                ("PlayerName", PropType::Str),
                ("TribeName", PropType::Str),
                ("TargetingTeam", PropType::UInt32),
                ("PlayerID", PropType::UInt64),
                ("Location", PropType::Vector),
            ],
        ),
        // 24B
        "StructuresOnFloor" => st(
            "StructuresOnFloor",
            vec![
                ("FloorStructure", PropType::Object),
                ("StructuresOnFloor", PropType::DynamicArray(Box::new(PropType::Object))),
            ],
        ),
        // 88B
        "TamingDinoInfo" => st(
            "TamingDinoInfo",
            vec![
                ("Name", PropType::Str),
                f("TameAffinityPercent"),
                f("HealthPercent"),
                f("HealthCurrent"),
                f("HealthMax"),
                f("HungerPercent"),
                f("HungerCurrent"),
                f("HungerMax"),
                f("TorpidityPercent"),
                f("TameEffectivenessPercent"),
                ("TameEffectivenessLvlModifier", PropType::Int32),
                ("Location", PropType::Vector),
                ("bIsConcious", PropType::Bool),
                ("bUseGender", PropType::Bool),
                ("bIsFemale", PropType::Bool),
                ("bIsTamed", PropType::Bool),
                ("DataID1", PropType::UInt32),
                ("DataID2", PropType::UInt32),
                ("DinoEntry", PropType::Object),
            ],
        ),
        // 184B: 4 fixed LinearColors + 22 fixed floats expanded as named fields.
        "PrimalPlayerCharacterConfigStructReplicated" => {
            let mut fields: Vec<(String, PropType)> = vec![("bIsFemale".to_string(), PropType::Bool)];
            for i in 0..4 {
                fields.push((format!("BodyColors[{i}]"), linear_color()));
            }
            fields.push(("PlayerCharacterName".to_string(), PropType::Str));
            for i in 0..22 {
                fields.push((format!("RawBoneModifiers[{i}]"), PropType::Float));
            }
            fields.extend([
                ("PlayerSpawnRegionIndex".to_string(), PropType::Int32),
                ("MerpersonAttribute".to_string(), PropType::Float),
            ]);
            st("PrimalPlayerCharacterConfigStructReplicated", fields)
        }
        // 72B
        "LeaderboardRow" => st(
            "LeaderboardRow",
            vec![
                ("MissionTag", PropType::Name),
                ("PlayerNetId", PropType::Str),
                ("TribeId", PropType::Int32),
                ("TimestampUtc", PropType::Double),
                ("FloatValue", PropType::Float),
                ("IntValue", PropType::Int32),
                ("NameValue", PropType::Name),
                ("StringValue", PropType::Str),
            ],
        ),
        // 32B
        "PaintItem" => st(
            "PaintItem",
            vec![
                ("InventoryComp", PropType::Object),
                ("ItemId", item_net_id()),
                ("ColorCode", PropType::Byte),
                f("X"),
                f("Y"),
            ],
        ),
        // 40B
        "TransponderInfo" => st(
            "TransponderInfo",
            vec![
                ("TransName", PropType::Str),
                ("TransLocation", PropType::Vector),
                ("Frequency", PropType::Float),
                ("DrawingColor", color()),
            ],
        ),
        // Stage 143: PDB-verified schemas for every struct revealed by `wire-pdb-lint.ts`.
        // 16B (`FGuid`)
        "Guid" => st(
            "Guid",
            vec![("A", PropType::UInt32), ("B", PropType::UInt32), ("C", PropType::UInt32), ("D", PropType::UInt32)],
        ),
        // 48B (`FTransform`: Rotation Quat, Translation Vector, Scale3D Vector)
        "Transform" => st(
            "Transform",
            vec![
                ("Rotation", st("Quat", vec![f("X"), f("Y"), f("Z"), f("W")])),
                ("Translation", PropType::Vector),
                ("Scale3D", PropType::Vector),
            ],
        ),
        // 16B (`FViewTargetTransitionParams`)
        "ViewTargetTransitionParams" => st(
            "ViewTargetTransitionParams",
            vec![
                f("BlendTime"),
                ("BlendFunction", PropType::Byte),
                f("BlendExp"),
                ("bLockOutgoing", PropType::Bool),
            ],
        ),
        // 24B (`FDinoOrderID`)
        "DinoOrderID" => st(
            "DinoOrderID",
            vec![("DinoID1", PropType::Int32), ("DinoID2", PropType::Int32), ("DinoName", PropType::Str)],
        ),
        // 48B (`FDinoOrderGroup`)
        "DinoOrderGroup" => st(
            "DinoOrderGroup",
            vec![
                ("DinoOrderGroupName", PropType::Str),
                ("DinoOrderClasses", PropType::DynamicArray(Box::new(PropType::Object))),
                (
                    "DinoOrderIDs",
                    PropType::DynamicArray(Box::new(st(
                        "DinoOrderID",
                        vec![("DinoID1", PropType::Int32), ("DinoID2", PropType::Int32), ("DinoName", PropType::Str)],
                    ))),
                ),
            ],
        ),
        // 20B (`FTribeGovernment`)
        "TribeGovernment" => st(
            "TribeGovernment",
            vec![
                ("TribeGovern_PINCode", PropType::Int32),
                ("TribeGovern_DinoOwnership", PropType::Int32),
                ("TribeGovern_StructureOwnership", PropType::Int32),
                ("TribeGovern_DinoTaming", PropType::Int32),
                ("TribeGovern_DinoUnclaimAdminOnly", PropType::Int32),
            ],
        ),
        // 40B (`FTribeRankGroup`)
        "TribeRankGroup" => st(
            "TribeRankGroup",
            vec![
                ("RankGroupName", PropType::Str),
                ("RankGroupRank", PropType::Byte),
                ("InventoryRank", PropType::Byte),
                ("StructureActivationRank", PropType::Byte),
                ("NewStructureActivationRank", PropType::Byte),
                ("NewStructureInventoryRank", PropType::Byte),
                ("PetOrderRank", PropType::Byte),
                ("PetRidingRank", PropType::Byte),
                ("InviteToGroupRank", PropType::Byte),
                ("MaxPromotionGroupRank", PropType::Byte),
                ("MaxDemotionGroupRank", PropType::Byte),
                ("MaxBanishmentGroupRank", PropType::Byte),
                ("NumInvitesRemaining", PropType::Byte),
                ("bPreventStructureDemolish", PropType::Bool),
                ("bPreventStructureAttachment", PropType::Bool),
                ("bPreventStructureBuildInRange", PropType::Bool),
                ("bPreventUnclaiming", PropType::Bool),
                ("bAllowInvites", PropType::Bool),
                ("bLimitInvites", PropType::Bool),
                ("bAllowDemotions", PropType::Bool),
                ("bAllowPromotions", PropType::Bool),
                ("bAllowBanishments", PropType::Bool),
                ("TeleportMembersRank", PropType::Byte),
                ("TeleportDinosRank", PropType::Byte),
                ("bDefaultRank", PropType::Bool),
            ],
        ),
        // 72B (`FTribeAlliance`)
        "TribeAlliance" => st(
            "TribeAlliance",
            vec![
                ("AllianceName", PropType::Str),
                ("AllianceID", PropType::UInt32),
                ("MembersTribeName", PropType::DynamicArray(Box::new(PropType::Str))),
                ("MembersTribeID", PropType::DynamicArray(Box::new(PropType::UInt32))),
                ("AdminsTribeID", PropType::DynamicArray(Box::new(PropType::UInt32))),
            ],
        ),
        // 48B (`FTribeWar`)
        "TribeWar" => st(
            "TribeWar",
            vec![
                ("EnemyTribeID", PropType::Int32),
                ("StartDayNumber", PropType::Int32),
                ("EndDayNumber", PropType::Int32),
                f("StartDayTime"),
                f("EndDayTime"),
                ("bIsApproved", PropType::Bool),
                ("InitiatingTribeID", PropType::Int32),
                ("EnemyTribeName", PropType::Str),
            ],
        ),
        // 216B (`FPrimalPlayerCharacterConfigStruct`)
        "PrimalPlayerCharacterConfigStruct" => {
            let mut fields: Vec<(String, PropType)> = vec![("bIsFemale".to_string(), PropType::Bool)];
            for i in 0..4 {
                fields.push((format!("BodyColors[{i}]"), linear_color()));
            }
            fields.extend([
                ("OverrideHeadHairColor".to_string(), linear_color()),
                ("OverrideFacialHairColor".to_string(), linear_color()),
                ("FacialHairIndex".to_string(), PropType::Byte),
                ("HeadHairIndex".to_string(), PropType::Byte),
                ("PlayerCharacterName".to_string(), PropType::Str),
            ]);
            for i in 0..22 {
                fields.push((format!("RawBoneModifiers[{i}]"), PropType::Float));
            }
            fields.extend([
                ("MerpersonAttribute".to_string(), PropType::Float),
                ("PlayerSpawnRegionIndex".to_string(), PropType::Int32),
            ]);
            st("PrimalPlayerCharacterConfigStruct", fields)
        }
        // 320B (`FTribeData`, matches stock `FIELDS_SHOOTERPLAYERSTATE` handles 74..93;
        // `MembersPlayerDataIDSet_Server` is non-UPROPERTY server-only).
        "TribeData" => {
            let gov = resolve_struct_type("TribeGovernment").unwrap();
            let alliance = resolve_struct_type("TribeAlliance").unwrap();
            let war = resolve_struct_type("TribeWar").unwrap();
            let rank = resolve_struct_type("TribeRankGroup").unwrap();
            st(
                "TribeData",
                vec![
                    ("TribeName", PropType::Str),
                    ("LastNameChangeTime", PropType::Double),
                    ("OwnerPlayerDataID", PropType::UInt32),
                    ("TribeID", PropType::Int32),
                    ("MembersPlayerName", PropType::DynamicArray(Box::new(PropType::Str))),
                    ("MembersPlayerDataID", PropType::DynamicArray(Box::new(PropType::UInt32))),
                    ("MembersRankGroups", PropType::DynamicArray(Box::new(PropType::Byte))),
                    ("SlotFreedTime", PropType::DynamicArray(Box::new(PropType::Double))),
                    ("TribeAdmins", PropType::DynamicArray(Box::new(PropType::UInt32))),
                    ("TribeAlliances", PropType::DynamicArray(Box::new(alliance))),
                    ("bSetGovernment", PropType::Bool),
                    ("TribeGovernment", gov),
                    ("TribeWars", PropType::DynamicArray(Box::new(war))),
                    ("TribeRankGroups", PropType::DynamicArray(Box::new(rank))),
                    ("NumTribeDinos", PropType::Int32),
                    ("LastMergedTime", PropType::Double),
                ],
            )
        }
        // 672B (`FServerOptions`: 42 FString fields)
        "ServerOptions" => st(
            "ServerOptions",
            [
                "MaxStructuresInRange", "DifficultyOffset", "GlobalVoiceChat", "ProximityChat",
                "NoTributeDownloads", "AllowThirdPersonPlayer", "AlwaysNotifyPlayerLeft",
                "DontAlwaysNotifyPlayerJoined", "ServerHardcore", "ServerPVE", "ServerCrosshair",
                "ServerForceNoHUD", "ShowMapPlayerLocation", "ServerPassword", "ServerAdminPassword",
                "SpectatorPassword", "DayCycleSpeedScale", "DayTimeSpeedScale", "NightTimeSpeedScale",
                "DinoDamageMultiplier", "PlayerDamageMultiplier", "StructureDamageMultiplier",
                "PlayerResistanceMultiplier", "DinoResistanceMultiplier", "StructureResistanceMultiplier",
                "XPMultiplier", "TamingSpeedMultiplier", "HarvestAmountMultiplier",
                "PlayerCharacterWaterDrainMultiplier", "PlayerCharacterFoodDrainMultiplier",
                "DinoCharacterFoodDrainMultiplier", "PlayerCharacterStaminaDrainMultiplier",
                "DinoCharacterStaminaDrainMultiplier", "PlayerCharacterHealthRecoveryMultiplier",
                "DinoCharacterHealthRecoveryMultiplier", "DinoCountMultiplier", "HarvestHealthMultiplier",
                "PvEStructureDecayPeriodMultiplier", "ResourcesRespawnPeriodMultiplier",
                "EnablePvPGamma", "DisableStructureDecayPvE", "AllowFlyerCarryPvE",
            ]
            .into_iter()
            .map(|n| (n, PropType::Str))
            .collect(),
        ),
        // 24B (`FNetExecParams`)
        "NetExecParams" | "ExecParams" => st(
            "NetExecParams",
            vec![
                ("IntParam1", PropType::Int32),
                ("IntParam2", PropType::Int32),
                f("FloatParam1"),
                ("ObjParam1", PropType::Object),
            ],
        ),
        // 64B (`FBPNetExecParams`)
        "BPNetExecParams" => st(
            "BPNetExecParams",
            vec![
                ("IntParam1", PropType::Int32),
                ("IntParam2", PropType::Int32),
                ("IntParam3", PropType::Int32),
                f("FloatParam1"),
                f("FloatParam2"),
                f("FloatParam3"),
                ("ObjParam1", PropType::Object),
                ("ObjParam2", PropType::Object),
                ("ObjParam3", PropType::Object),
                ("StringParam1", PropType::Str),
            ],
        ),
        // 120B (`FCustomItemData`)
        "CustomItemData" => st(
            "CustomItemData",
            vec![
                ("CustomDataName", PropType::Name),
                ("CustomDataStrings", PropType::DynamicArray(Box::new(PropType::Str))),
                ("CustomDataFloats", PropType::DynamicArray(Box::new(PropType::Float))),
                ("CustomDataObjects", PropType::DynamicArray(Box::new(PropType::Object))),
                ("CustomDataClasses", PropType::DynamicArray(Box::new(PropType::Object))),
                ("CustomDataNames", PropType::DynamicArray(Box::new(PropType::Name))),
                (
                    "CustomDataBytes",
                    st(
                        "CustomItemByteArrays",
                        vec![(
                            "ByteArrays",
                            PropType::DynamicArray(Box::new(st(
                                "CustomItemByteArray",
                                vec![("Bytes", PropType::DynamicArray(Box::new(PropType::Byte)))],
                            ))),
                        )],
                    ),
                ),
                (
                    "CustomDataDoubles",
                    st(
                        "CustomItemDoubles",
                        vec![("Doubles", PropType::DynamicArray(Box::new(PropType::Double)))],
                    ),
                ),
            ],
        ),
        // 40B (`FReplicatePingData`)
        "ReplicatePingData" => st(
            "ReplicatePingData",
            vec![
                ("Rep_PingID", PropType::Byte),
                ("Rep_PingedLocation", PropType::Vector),
                ("Rep_PingedComponent", PropType::Object),
                ("Rep_PingedByPlayerID", PropType::UInt32),
                ("Rep_PingedByPlayerChar", PropType::Object),
            ],
        ),
        // 40B (`FHitMarkerSettings`)
        "HitMarkerSettings" => st(
            "HitMarkerSettings",
            vec![
                ("bIsVisible", PropType::Bool),
                ("bPlayHitSound", PropType::Bool),
                ("Color", linear_color()),
                f("DrawDuration"),
                ("Scale", PropType::Vector2D),
                ("HitSound", PropType::Object),
            ],
        ),
        // 136B (`FHitResult`, excluding non-UPROPERTY `BodyInstance*`)
        "HitResult" => st(
            "HitResult",
            vec![
                ("bBlockingHit", PropType::Bool),
                ("bStartPenetrating", PropType::Bool),
                ("bVolatileCollision", PropType::Bool),
                f("Time"),
                ("Location", PropType::QuantizeVector(VectorQuantize::Whole)),
                ("Normal", PropType::NormalVector),
                ("ImpactPoint", PropType::QuantizeVector(VectorQuantize::Whole)),
                ("ImpactNormal", PropType::NormalVector),
                ("TraceStart", PropType::QuantizeVector(VectorQuantize::Whole)),
                ("TraceEnd", PropType::QuantizeVector(VectorQuantize::Whole)),
                f("PenetrationDepth"),
                ("Item", PropType::Int32),
                ("PhysMaterial", PropType::Object),
                ("Actor", PropType::Object),
                ("Component", PropType::Object),
                ("BoneName", PropType::Name),
                ("FaceIndex", PropType::Int32),
            ],
        ),
        // 184B (`FPointDamageEvent`: base `FDamageEvent` + `ShotDirection` + `HitInfo`)
        "PointDamageEvent" => st(
            "PointDamageEvent",
            vec![
                f("Impulse"),
                f("OriginalDamage"),
                ("InstanceBodyIndex", PropType::Int32),
                ("DamageTypeClass", PropType::Object),
                ("ShotDirection", PropType::NormalVector),
                ("HitInfo", resolve_struct_type("HitResult").unwrap()),
            ],
        ),
        // 80B (`FRadialDamageEvent`: base `FDamageEvent` + `Params` + `Origin` + `ComponentHits`)
        "RadialDamageEvent" => st(
            "RadialDamageEvent",
            vec![
                f("Impulse"),
                f("OriginalDamage"),
                ("InstanceBodyIndex", PropType::Int32),
                ("DamageTypeClass", PropType::Object),
                (
                    "Params",
                    st(
                        "RadialDamageParams",
                        vec![f("MinimumDamage"), f("InnerRadius"), f("OuterRadius"), f("DamageFalloff")],
                    ),
                ),
                ("Origin", PropType::Vector),
                ("ComponentHits", PropType::DynamicArray(Box::new(resolve_struct_type("HitResult").unwrap()))),
            ],
        ),
        // 40B (`FPrimalMapMarkerEntryData`)
        "PrimalMapMarkerEntryData" => st(
            "PrimalMapMarkerEntryData",
            vec![
                ("coord1", PropType::Int32),
                ("coord2", PropType::Int32),
                ("name", PropType::Str),
                ("bOverrideMarkerTextColor", PropType::Bool),
                ("OverrideMarkerTextColor", color()),
                f("coord1f"),
                f("coord2f"),
            ],
        ),
        // 288B (`FARKTributeDino`: base `FArkTributeEntity` + 12 fixed FStrings)
        "ARKTributeDino" => {
            let mut fields: Vec<(String, PropType)> = vec![
                ("UploadTime".to_string(), PropType::Int32),
                ("DinoClassName".to_string(), PropType::Str),
                ("DinoClass".to_string(), PropType::Object),
                ("DinoData".to_string(), PropType::DynamicArray(Box::new(PropType::Byte))),
                ("DinoName".to_string(), PropType::Str),
                ("DinoNameInMap".to_string(), PropType::Str),
            ];
            for i in 0..12 {
                fields.push((format!("DinoStats[{i}]"), PropType::Str));
            }
            fields.extend([
                ("DinoExperiencePoints".to_string(), PropType::Float),
                ("Version".to_string(), PropType::Float),
                ("DinoID1".to_string(), PropType::UInt32),
                ("DinoID2".to_string(), PropType::UInt32),
            ]);
            st("ARKTributeDino", fields)
        }
        // 288B (`FArkTributePlayerData`: base `FArkTributeEntity` + 12 fixed FStrings)
        "ArkTributePlayerData" => {
            let mut fields: Vec<(String, PropType)> = vec![
                ("UploadTime".to_string(), PropType::Int32),
                ("PlayerDataID".to_string(), PropType::UInt64),
                ("PlayerDataBytes".to_string(), PropType::DynamicArray(Box::new(PropType::Byte))),
                ("PlayerName".to_string(), PropType::Str),
            ];
            for i in 0..12 {
                fields.push((format!("PlayerStats[{i}]"), PropType::Str));
            }
            fields.extend([
                ("UploadingServerMapName".to_string(), PropType::Str),
                ("UploadingServerName".to_string(), PropType::Str),
                ("bWasAllowDPCUpload".to_string(), PropType::Bool),
                ("bWithItems".to_string(), PropType::Bool),
                ("ItemCount".to_string(), PropType::UInt32),
                ("bForServerTransfer".to_string(), PropType::Bool),
                ("Version".to_string(), PropType::Float),
            ]);
            st("ArkTributePlayerData", fields)
        }
        // `FChatMessage` (inline in stock_layouts; mirrored here so `resolve_struct_type` never misses it).
        "ChatMessage" => st(
            "ChatMessage",
            vec![
                ("SenderName", PropType::Str),
                ("SenderSteamName", PropType::Str),
                ("SenderTribeName", PropType::Str),
                ("SenderId", PropType::Int32),
                ("Message", PropType::Str),
                ("SenderIcon", PropType::Object),
                ("SendMode", PropType::Byte),
                ("ChatIcon", PropType::Byte),
                ("UserId", PropType::Str),
                ("bRichText", PropType::Bool),
            ],
        ),
        _ => return crate::gen_replicated_classes::resolve_replicated_struct_type(name),
    })
}

/// Maps a generated `(prop_class, detail)` pair to a wire [`PropType`], covering every
/// UE4 property class in the dump (Bool/Byte/Int/UInt32/Int64/Float/Double/Str/Text/
/// Name/Object/Class/Struct/Array + interface/weak/lazy variants).
pub fn prop_type_from_gen(prop_class: &str, detail: &str) -> PropType {
    match prop_class {
        "BoolProperty" => PropType::Bool,
        "ByteProperty" => {
            if let Some((num_str, _)) = detail.split_once(':')
                && let Ok(n) = num_str.parse::<u32>()
            {
                PropType::Enum { max_value: n }
            } else if let Ok(n) = detail.parse::<u32>() {
                PropType::Enum { max_value: n }
            } else {
                PropType::Byte
            }
        }
        "Int8Property" => PropType::Int8,
        "Int16Property" => PropType::Int16,
        "IntProperty" => PropType::Int32,
        "Int64Property" => PropType::Int64,
        "UInt16Property" => PropType::UInt16,
        "UInt32Property" => PropType::UInt32,
        "UInt64Property" => PropType::UInt64,
        "FloatProperty" => PropType::Float,
        "DoubleProperty" => PropType::Double,
        "NameProperty" => PropType::Name,
        "StrProperty" | "TextProperty" => PropType::Str,
        "ObjectProperty"
        | "ClassProperty"
        | "WeakObjectProperty"
        | "LazyObjectProperty"
        | "AssetObjectProperty"
        | "AssetClassProperty"
        | "InterfaceProperty" => PropType::Object,
        "StructProperty" => match detail {
            "Vector" => PropType::Vector,
            "Vector2D" => PropType::Vector2D,
            "Vector_NetQuantize" => PropType::QuantizeVector(VectorQuantize::Whole),
            "Vector_NetQuantize10" => PropType::QuantizeVector(VectorQuantize::Tenth),
            "Vector_NetQuantize100" => PropType::QuantizeVector(VectorQuantize::Hundredth),
            "Vector_NetQuantizeLow" => PropType::QuantizeVector(VectorQuantize::Low),
            "Vector_NetQuantizeNormal" => PropType::NormalVector,
            // Verified against `ShooterGame.pdb` (`FRotator::SerializeCompressedShort` @ `0x02234b40`).
            "Rotator" => PropType::Rotator { short_precision: true },
            "Rotator_NetQuantize" => PropType::RotatorBytes,
            "Rotator_NetQuantizeSmartPitch" => PropType::RotatorSmartPitch,
            "RepMovement" => PropType::RepMovement,
            "UniqueNetIdRepl" => PropType::UniqueNetId,
            "NetworkGUID" => PropType::NetworkGuid,
            "ItemNetInfo" => PropType::ItemNetInfo,
            // Stage 142: PDB-verified schemas for every remaining stock struct;
            // unknown names keep an empty-field struct, which the replayout
            // hard guard rejects at encode instead of silently writing 0 bits.
            other => resolve_struct_type(other).unwrap_or(PropType::Struct { name: other.to_string(), fields: Vec::new() }),
        },
        "ArrayProperty" => PropType::DynamicArray(Box::new(prop_type_from_inner(detail))),
        _ => PropType::Byte,
    }
}

/// Inner element of an `ArrayProperty` detail: `"FloatProperty"` or `"StructProperty(DataSet)"`.
fn prop_type_from_inner(detail: &str) -> PropType {
    if let Some(open) = detail.find('(')
        && detail.ends_with(')')
    {
        prop_type_from_gen(&detail[..open], &detail[open + 1..detail.len() - 1])
    } else {
        prop_type_from_gen(detail, "-")
    }
}

/// Wire type of one generated RPC parameter (struct subfields when hand-verified).
pub fn gen_param_prop_type(p: &GenParam) -> PropType {
    if !p.sub_fields.is_empty() {
        let fields = p
            .sub_fields
            .iter()
            .map(|f| (f.name.to_string(), prop_type_from_gen(f.prop_class, f.detail)))
            .collect();
        return PropType::Struct { name: p.detail.to_string(), fields };
    }
    prop_type_from_gen(p.prop_class, p.detail)
}

fn gen_rpc_def(rpc: &GenRpc) -> RpcFunctionDef {
    RpcFunctionDef {
        name: rpc.name.to_string(),
        flags: rpc.flags,
        params: rpc.params.iter().map(|p| (p.name.to_string(), gen_param_prop_type(p))).collect(),
    }
}

impl GenClassSpec {
    /// `FClassNetCache` with only this class's own RPCs at their exact stock indices.
    pub fn build_own_class_net_cache(&self) -> ClassNetCache {
        let entries = self.rpcs.iter().map(|r| (r.field_net_index, gen_rpc_def(r))).collect();
        ClassNetCache::with_stock_indices(self.short_name, self.fields_base, self.max_field_index, entries)
    }

    /// Full inherited `FClassNetCache`: walks the `super_class` chain root-first and
    /// merges every ancestor's own RPCs at their exact stock `FieldNetIndex` values
    /// (UE 4.5 `UClass::SetUpRuntimeReplicationData` semantics).
    pub fn build_inherited_class_net_cache(&self) -> ClassNetCache {
        let mut chain: Vec<&GenClassSpec> = Vec::new();
        let mut cur: Option<&GenClassSpec> = Some(self);
        let mut guard = 0;
        while let Some(c) = cur {
            chain.push(c);
            guard += 1;
            if guard > 64 {
                break;
            }
            cur = c.super_class.and_then(find_gen_class);
        }
        chain.reverse();
        let mut entries: Vec<(u32, RpcFunctionDef)> = Vec::new();
        for c in &chain {
            for r in c.rpcs {
                if entries.iter().any(|(idx, _)| *idx == r.field_net_index) {
                    continue;
                }
                entries.push((r.field_net_index, gen_rpc_def(r)));
            }
        }
        let fields_base = chain.first().map_or(self.fields_base, |c| c.fields_base);
        let mut cache =
            ClassNetCache::with_stock_indices(self.short_name, fields_base, self.max_field_index, entries);
        if self.short_name == "ShooterPlayerController"
            && let Some(def) = cache.get_by_index(116).cloned()
        {
            cache.add_alias_or_rpc("ServerExec", 116, def);
        }
        cache
    }
}

/// Builds the full inherited `FClassNetCache` for every generated class, in dump order.
pub fn build_all_stock_net_caches() -> Vec<ClassNetCache> {
    ALL_GEN_CLASSES.iter().map(|c| c.build_inherited_class_net_cache()).collect()
}

/// One cooked Blueprint `FUNC_Net*` function to append to a parent net cache.
#[derive(Clone, Debug)]
pub struct BpRpcFunction {
    pub name: String,
    pub flags: u32,
    pub params: Vec<(String, PropType)>,
}

/// Builds a dynamic Blueprint/mod class net cache: inherits the native parent's exact
/// `FieldNetIndex` table, then appends the cooked Blueprint RPCs sequentially starting
/// at the parent's `MaxIndex` (UE 4.5 `UClass::SetUpRuntimeReplicationData` order).
/// Names already present in the parent keep the parent index (stock override rule).
pub fn build_blueprint_net_cache(
    class_name: &str,
    parent_cache: &ClassNetCache,
    bp_functions: &[BpRpcFunction],
) -> ClassNetCache {
    let mut entries: Vec<(u32, RpcFunctionDef)> = Vec::new();
    let mut seen_idx: Vec<u32> = Vec::new();
    for def in &parent_cache.functions {
        if let Some(idx) = parent_cache.index_of(&def.name)
            && !seen_idx.contains(&idx)
        {
            seen_idx.push(idx);
            entries.push((idx, def.clone()));
        }
    }
    let mut next_idx = parent_cache.max_field_index;
    for f in bp_functions {
        if parent_cache.index_of(&f.name).is_some() {
            continue;
        }
        entries.push((next_idx, RpcFunctionDef { name: f.name.clone(), flags: f.flags, params: f.params.clone() }));
        next_idx += 1;
    }
    ClassNetCache::with_stock_indices(class_name, parent_cache.fields_base, next_idx, entries)
}

#[cfg(test)]
mod stage142_tests {
    use super::*;

    fn empty_structs(ty: &PropType, out: &mut Vec<String>) {
        match ty {
            PropType::Struct { name, fields } => {
                if fields.is_empty() {
                    out.push(name.clone());
                }
                for (_, fty) in fields {
                    empty_structs(fty, out);
                }
            }
            PropType::DynamicArray(inner) => empty_structs(inner, out),
            _ => {}
        }
    }

    const STAGE142_STRUCTS: &[&str] = &[
        "Plane",
        "Quat",
        "Color",
        "SpawnPointInfo",
        "ItemCraftQueueEntry",
        "ServerCustomFolder",
        "ArkTributePlayerDataListing",
        "ARKTributeDinoListing",
        "CraftingResourceRequirement",
        "AdminPlayerDataInfo",
        "DataSet",
        "DinoAncestorsEntry",
        "AlivePlayerDataInfo",
        "AliveNameAndLocation",
        "StructuresOnFloor",
        "TamingDinoInfo",
        "PrimalPlayerCharacterConfigStructReplicated",
        "LeaderboardRow",
        "PaintItem",
        "TransponderInfo",
    ];

    #[test]
    fn all_20_stage142_struct_schemas_resolve_non_empty() {
        assert_eq!(STAGE142_STRUCTS.len(), 20);
        for name in STAGE142_STRUCTS {
            let ty = resolve_struct_type(name).unwrap_or_else(|| panic!("{name} must resolve to a schema"));
            let mut bad = Vec::new();
            empty_structs(&ty, &mut bad);
            assert!(bad.is_empty(), "{name} schema contains empty structs: {bad:?}");
            assert!(ty.empty_struct_name().is_none(), "{name} must not trip the encode guard");
        }
        // Field-count spot checks against the PDB layouts.
        let count = |name: &str| match resolve_struct_type(name).unwrap() {
            PropType::Struct { fields, .. } => fields.len(),
            other => panic!("{name} resolved to non-struct {other:?}"),
        };
        assert_eq!(count("SpawnPointInfo"), 7);
        assert_eq!(count("ArkTributePlayerDataListing"), 21);
        assert_eq!(count("ARKTributeDinoListing"), 19);
        assert_eq!(count("PrimalPlayerCharacterConfigStructReplicated"), 30); // 1 + 4 colors + name + 22 bones + region + merperson
        assert_eq!(count("TamingDinoInfo"), 19);
        assert_eq!(count("Color"), 4);
        assert_eq!(count("Plane"), 4);
    }

    /// Whole-surface lint: 0 of the 591 dump RPCs (plus every Stage 149-C/150-C
    /// `EXTRA_GEN_CLASSES` RPC) may carry an empty-field struct anywhere in
    /// their parameter types (direct or array element).
    #[test]
    fn lint_zero_empty_rpc_struct_schemas() {
        let mut rpc_total = 0usize;
        let mut offenders: Vec<String> = Vec::new();
        for class in ALL_GEN_CLASSES.iter().chain(EXTRA_GEN_CLASSES.iter()) {
            for rpc in class.rpcs {
                rpc_total += 1;
                for p in rpc.params {
                    let ty = gen_param_prop_type(p);
                    let mut bad = Vec::new();
                    empty_structs(&ty, &mut bad);
                    for name in bad {
                        offenders.push(format!("{}.{} param {}: empty struct {name}", class.short_name, rpc.name, p.name));
                    }
                }
            }
        }
        // 591 dump RPCs + 115 EXTRA RPCs (67 from Stage 149-C, 48 from Stage 150-C)
        // + 6 PDB-verified RPCs the dump merge missed (ShooterWeapon::StartUnequip,
        // 4x PrimalBuff, PrimalStructureDoor::NetGotoDoorState).
        assert_eq!(rpc_total, 712, "stock RPC surface changed size; update the Stage 142 lint expectation deliberately");
        assert!(offenders.is_empty(), "0-bit struct schemas remain:\n{}", offenders.join("\n"));
    }

    /// Stage 144 (OptMem #157): bit-exact NON-EMPTY (`len >= 1` for every DynamicArray)
    /// wire encode -> decode round-trip across ALL 591 stock RPCs and every struct schema.
    /// Catches silent 0-bit truncations and bitstream desyncs offline in <10 ms.
    #[test]
    fn stage144_non_empty_bit_exact_roundtrip_all_591_rpcs() {
        use crate::bitstream::{BitReader, BitWriter, NetName, RepMovement, Rotator, UniqueNetIdRepl, Vec3};
        use crate::netguid::{NetGuidCache, NetworkGuid, PackageMapClient};
        use crate::replayout::{ItemNetInfo, PropValue, read_prop_value, write_prop_value};

        fn sample_non_empty(ty: &PropType, depth: usize) -> PropValue {
            match ty {
                PropType::Bool => PropValue::Bool(true),
                PropType::Byte => PropValue::Byte(7),
                PropType::Enum { max_value } => PropValue::Byte((*max_value).saturating_sub(1).min(3) as u8),
                PropType::Int8 => PropValue::Int8(-3),
                PropType::Int16 => PropValue::Int16(-123),
                PropType::Int32 => PropValue::Int32(42),
                PropType::Int64 => PropValue::Int64(9001),
                PropType::UInt16 => PropValue::UInt16(512),
                PropType::UInt32 => PropValue::UInt32(1337),
                PropType::UInt64 => PropValue::UInt64(76561198090749127),
                PropType::Float => PropValue::Float(1.5),
                PropType::Double => PropValue::Double(123.25),
                PropType::Name => PropValue::Name(NetName::Dynamic { name: "TestName".into(), number: 0 }),
                PropType::Str => PropValue::Str("TestStr".into()),
                PropType::Object => PropValue::Object(NetworkGuid(42)),
                PropType::Vector => PropValue::Vector(Vec3::new(10.0, -20.0, 30.0)),
                PropType::Vector2D => PropValue::Vector2D(1.0, 2.0),
                PropType::QuantizeVector(_) => PropValue::Vector(Vec3::new(10.0, -20.0, 30.0)),
                PropType::NormalVector => PropValue::Vector(Vec3::new(0.0, 0.0, 1.0)),
                PropType::Rotator { .. } | PropType::RotatorSmartPitch | PropType::RotatorBytes => {
                    PropValue::Rotator(Rotator::new(0.0, 90.0, 0.0))
                }
                PropType::RepMovement => PropValue::RepMovement(RepMovement {
                    location: Vec3::new(1.0, 2.0, 3.0),
                    rotation: Rotator::new(0.0, 45.0, 0.0),
                    ..RepMovement::default()
                }),
                PropType::UniqueNetId => PropValue::UniqueNetId(UniqueNetIdRepl::steam(76561198090749127)),
                PropType::NetworkGuid => PropValue::NetworkGuid(NetworkGuid(99)),
                PropType::ItemNetInfo => PropValue::ItemNetInfo(Box::new(ItemNetInfo {
                    item_archetype: NetworkGuid(100),
                    item_id1: 1,
                    item_id2: 2,
                    item_quantity: 5,
                    ..ItemNetInfo::default()
                })),
                PropType::Struct { fields, .. } => {
                    assert!(!fields.is_empty(), "empty struct must never reach round-trip");
                    PropValue::Struct(fields.iter().map(|(_, fty)| sample_non_empty(fty, depth + 1)).collect())
                }
                PropType::DynamicArray(inner) => {
                    // Always populate len=1 (except deep self-recursive DataSet cap) so every
                    // element schema actually serializes non-zero bits on the wire.
                    if depth >= 3 {
                        PropValue::Array(Vec::new())
                    } else {
                        PropValue::Array(vec![sample_non_empty(inner, depth + 1)])
                    }
                }
            }
        }

        let mut cache = NetGuidCache::new();
        let mut pm_w = PackageMapClient::new();
        let mut pm_r = PackageMapClient::new();
        let mut rpcs_checked = 0usize;
        let mut params_checked = 0usize;

        for class in ALL_GEN_CLASSES.iter().chain(EXTRA_GEN_CLASSES.iter()) {
            for rpc in class.rpcs {
                rpcs_checked += 1;
                if rpc.params.is_empty() {
                    continue;
                }
                let mut w = BitWriter::new();
                let mut sent = Vec::with_capacity(rpc.params.len());
                for p in rpc.params {
                    let ty = gen_param_prop_type(p);
                    let val = sample_non_empty(&ty, 0);
                    write_prop_value(&mut w, &ty, &val, &mut pm_w, &cache).unwrap_or_else(|e| {
                        panic!("encode failed for {}.{} param {}: {e}", class.short_name, rpc.name, p.name)
                    });
                    sent.push((ty, val));
                    params_checked += 1;
                }
                let bit_len = w.num_bits();
                assert!(bit_len > 0, "{}.{} wrote 0 bits for {} params", class.short_name, rpc.name, rpc.params.len());
                let bytes = w.into_bytes();
                let mut r = BitReader::new(&bytes, bit_len).unwrap();
                for (k, (ty, _val)) in sent.iter().enumerate() {
                    let _decoded = read_prop_value(&mut r, ty, &mut pm_r, &mut cache).unwrap_or_else(|e| {
                        panic!("decode failed for {}.{} param #{k}: {e}", class.short_name, rpc.name)
                    });
                }
                assert_eq!(
                    r.bits_left(),
                    0,
                    "{}.{} left {} unread bits after full param decode",
                    class.short_name,
                    rpc.name,
                    r.bits_left()
                );
            }
        }
        // 591 dump RPCs + 115 EXTRA RPCs (Stage 149-C + Stage 150-C) + 6 PDB-verified.
        assert_eq!(rpcs_checked, 712);
        assert!(params_checked > 1000, "expected >1000 non-empty RPC params round-tripped, got {params_checked}");
    }
}
