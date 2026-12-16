//! UE 4.5 / ARK: Survival Evolved collision channels, response masks, and profiles.
//!
//! Channel indices match `Z_Construct_UEnum_UEngineTypes_ECollisionChannel` in
//! `ShooterGameServer.pdb` (32 channels: 5 engine channels + 27 `GameTraceChannel`s), and the
//! custom channel names & default responses come directly from
//! `ShooterGame/Config/DefaultEngine.ini` (`[/Script/Engine.CollisionProfile]`).

/// Exact ASE 32-channel `ECollisionChannel` enum (0..=31).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CollisionChannel {
    WorldStatic = 0,
    WorldDynamic = 1,
    Visibility = 2,
    PhysicsBody = 3,
    Destructible = 4,
    /// `ECC_GameTraceChannel1` — `Weapon` (trace, default Block)
    Weapon = 5,
    /// `ECC_GameTraceChannel2` — `Projectile` (object, default Block)
    Projectile = 6,
    /// `ECC_GameTraceChannel3` — `StructureAny` (trace, default Ignore)
    StructureAny = 7,
    /// `ECC_GameTraceChannel4` — `StructureFloor` (trace, default Ignore)
    StructureFloor = 8,
    /// `ECC_GameTraceChannel5` — `StructureWall` (trace, default Ignore)
    StructureWall = 9,
    /// `ECC_GameTraceChannel6` — `StructureFoundation` (trace, default Ignore)
    StructureFoundation = 10,
    /// `ECC_GameTraceChannel7` — `PlayerPawn` (object, default Block)
    PlayerPawn = 11,
    /// `ECC_GameTraceChannel8` — `DinoPawn` (object, default Block)
    DinoPawn = 12,
    /// `ECC_GameTraceChannel9` — `PawnMesh` (object, default Ignore)
    PawnMesh = 13,
    /// `ECC_GameTraceChannel10` — `WorldGeometry` (trace, default Ignore)
    WorldGeometry = 14,
    /// `ECC_GameTraceChannel11` — `StationaryObjects` (trace, default Ignore)
    StationaryObjects = 15,
    /// `ECC_GameTraceChannel12` — `GroundTrace` (trace, default Ignore)
    GroundTrace = 16,
    /// `ECC_GameTraceChannel13` — `Structure` (object, default Block)
    Structure = 17,
    /// `ECC_GameTraceChannel14` — `FlightBlocker` (object, default Ignore)
    FlightBlocker = 18,
    /// `ECC_GameTraceChannel15` — `OnlyCollideWithStationary` (object, default Ignore)
    OnlyCollideWithStationary = 19,
    /// `ECC_GameTraceChannel16` — `PawnMeshTrace` (trace, default Ignore)
    PawnMeshTrace = 20,
    /// `ECC_GameTraceChannel17` — `StationaryObjectsIK` (trace, default Ignore)
    StationaryObjectsIK = 21,
    /// `ECC_GameTraceChannel18` — `OnlyOverlapWithSpecialVolumes` (object, default Ignore)
    OnlyOverlapWithSpecialVolumes = 22,
    /// `ECC_GameTraceChannel19` — `OnlyBlockSelfTrace` (trace, default Ignore)
    OnlyBlockSelfTrace = 23,
    /// `ECC_GameTraceChannel20` — `RagdollTrace` (trace, default Ignore)
    RagdollTrace = 24,
    /// `ECC_GameTraceChannel21` — `DinoRidingPawnMesh` (object, default Ignore)
    DinoRidingPawnMesh = 25,
    /// `ECC_GameTraceChannel22` — `UsableOnly` (trace, default Ignore)
    UsableOnly = 26,
    /// `ECC_GameTraceChannel23` — `OnlyOverlapWithPawns` (object, default Ignore)
    OnlyOverlapWithPawns = 27,
    /// `ECC_GameTraceChannel24` — `PawnMeshIgnoredByDinos` (object, default Ignore)
    PawnMeshIgnoredByDinos = 28,
    /// `ECC_GameTraceChannel25` — `DinoPawnCollideWithRider` (object, default Block)
    DinoPawnCollideWithRider = 29,
    /// `ECC_GameTraceChannel26` — `PlayerControlStationaryObjectIK` (trace, default Ignore)
    PlayerControlStationaryObjectIK = 30,
    /// `ECC_GameTraceChannel27` — `TerrainTrace` (trace, default Ignore)
    TerrainTrace = 31,
}

impl CollisionChannel {
    pub const COUNT: usize = 32;

    /// Converts a raw byte index (0..32) into a channel.
    pub fn from_u8(v: u8) -> Option<Self> {
        if v < 32 {
            Some(ALL_CHANNELS[v as usize])
        } else {
            None
        }
    }

    #[inline]
    pub const fn bit(self) -> u32 {
        1u32 << (self as u8)
    }

    /// Resolves either the UE enum name (`ECC_WorldStatic`, `ECC_GameTraceChannel10`) or the
    /// ARK `DefaultEngine.ini` display name (`WorldStatic`, `WorldGeometry`, `PlayerPawn`, ...).
    /// Also maps stock UE4 aliases (`Pawn` -> `PlayerPawn`, `Camera` -> `Visibility`, `Vehicle` -> `WorldDynamic`).
    pub fn from_name(name: &str) -> Option<Self> {
        let s = name.strip_prefix("ECC_").unwrap_or(name);
        match s {
            "WorldStatic" => Some(Self::WorldStatic),
            "WorldDynamic" | "Vehicle" => Some(Self::WorldDynamic),
            "Visibility" | "Camera" => Some(Self::Visibility),
            "PhysicsBody" => Some(Self::PhysicsBody),
            "Destructible" => Some(Self::Destructible),
            "GameTraceChannel1" | "Weapon" => Some(Self::Weapon),
            "GameTraceChannel2" | "Projectile" => Some(Self::Projectile),
            "GameTraceChannel3" | "StructureAny" => Some(Self::StructureAny),
            "GameTraceChannel4" | "StructureFloor" => Some(Self::StructureFloor),
            "GameTraceChannel5" | "StructureWall" => Some(Self::StructureWall),
            "GameTraceChannel6" | "StructureFoundation" => Some(Self::StructureFoundation),
            "GameTraceChannel7" | "PlayerPawn" | "Pawn" => Some(Self::PlayerPawn),
            "GameTraceChannel8" | "DinoPawn" => Some(Self::DinoPawn),
            "GameTraceChannel9" | "PawnMesh" => Some(Self::PawnMesh),
            "GameTraceChannel10" | "WorldGeometry" => Some(Self::WorldGeometry),
            "GameTraceChannel11" | "StationaryObjects" => Some(Self::StationaryObjects),
            "GameTraceChannel12" | "GroundTrace" => Some(Self::GroundTrace),
            "GameTraceChannel13" | "Structure" => Some(Self::Structure),
            "GameTraceChannel14" | "FlightBlocker" => Some(Self::FlightBlocker),
            "GameTraceChannel15" | "OnlyCollideWithStationary" => Some(Self::OnlyCollideWithStationary),
            "GameTraceChannel16" | "PawnMeshTrace" => Some(Self::PawnMeshTrace),
            "GameTraceChannel17" | "StationaryObjectsIK" => Some(Self::StationaryObjectsIK),
            "GameTraceChannel18" | "OnlyOverlapWithSpecialVolumes" => Some(Self::OnlyOverlapWithSpecialVolumes),
            "GameTraceChannel19" | "OnlyBlockSelfTrace" => Some(Self::OnlyBlockSelfTrace),
            "GameTraceChannel20" | "RagdollTrace" => Some(Self::RagdollTrace),
            "GameTraceChannel21" | "DinoRidingPawnMesh" => Some(Self::DinoRidingPawnMesh),
            "GameTraceChannel22" | "UsableOnly" => Some(Self::UsableOnly),
            "GameTraceChannel23" | "OnlyOverlapWithPawns" => Some(Self::OnlyOverlapWithPawns),
            "GameTraceChannel24" | "PawnMeshIgnoredByDinos" => Some(Self::PawnMeshIgnoredByDinos),
            "GameTraceChannel25" | "DinoPawnCollideWithRider" => Some(Self::DinoPawnCollideWithRider),
            "GameTraceChannel26" | "PlayerControlStationaryObjectIK" => Some(Self::PlayerControlStationaryObjectIK),
            "GameTraceChannel27" | "TerrainTrace" => Some(Self::TerrainTrace),
            _ => None,
        }
    }

    /// Default response from `DefaultEngine.ini` (`DefaultChannelResponses`).
    pub const fn default_response(self) -> CollisionResponse {
        match self {
            Self::WorldStatic
            | Self::WorldDynamic
            | Self::Visibility
            | Self::PhysicsBody
            | Self::Destructible
            | Self::Weapon
            | Self::Projectile
            | Self::PlayerPawn
            | Self::DinoPawn
            | Self::Structure
            | Self::DinoPawnCollideWithRider => CollisionResponse::Block,
            _ => CollisionResponse::Ignore,
        }
    }
}

pub const ALL_CHANNELS: [CollisionChannel; 32] = [
    CollisionChannel::WorldStatic,
    CollisionChannel::WorldDynamic,
    CollisionChannel::Visibility,
    CollisionChannel::PhysicsBody,
    CollisionChannel::Destructible,
    CollisionChannel::Weapon,
    CollisionChannel::Projectile,
    CollisionChannel::StructureAny,
    CollisionChannel::StructureFloor,
    CollisionChannel::StructureWall,
    CollisionChannel::StructureFoundation,
    CollisionChannel::PlayerPawn,
    CollisionChannel::DinoPawn,
    CollisionChannel::PawnMesh,
    CollisionChannel::WorldGeometry,
    CollisionChannel::StationaryObjects,
    CollisionChannel::GroundTrace,
    CollisionChannel::Structure,
    CollisionChannel::FlightBlocker,
    CollisionChannel::OnlyCollideWithStationary,
    CollisionChannel::PawnMeshTrace,
    CollisionChannel::StationaryObjectsIK,
    CollisionChannel::OnlyOverlapWithSpecialVolumes,
    CollisionChannel::OnlyBlockSelfTrace,
    CollisionChannel::RagdollTrace,
    CollisionChannel::DinoRidingPawnMesh,
    CollisionChannel::UsableOnly,
    CollisionChannel::OnlyOverlapWithPawns,
    CollisionChannel::PawnMeshIgnoredByDinos,
    CollisionChannel::DinoPawnCollideWithRider,
    CollisionChannel::PlayerControlStationaryObjectIK,
    CollisionChannel::TerrainTrace,
];

/// UE4 `ECollisionResponse`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CollisionResponse {
    Ignore = 0,
    Overlap = 1,
    Block = 2,
}

impl CollisionResponse {
    pub fn from_name(name: &str) -> Option<Self> {
        let s = name.strip_prefix("ECR_").unwrap_or(name);
        match s {
            "Ignore" => Some(Self::Ignore),
            "Overlap" => Some(Self::Overlap),
            "Block" => Some(Self::Block),
            _ => None,
        }
    }
}

/// UE4 `ECollisionEnabled::Type`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CollisionEnabled {
    NoCollision = 0,
    QueryOnly = 1,
    PhysicsOnly = 2,
    QueryAndPhysics = 3,
}

impl CollisionEnabled {
    pub fn from_name(name: &str) -> Option<Self> {
        let s = name.strip_prefix("ECollisionEnabled::").unwrap_or(name);
        match s {
            "NoCollision" => Some(Self::NoCollision),
            "QueryOnly" => Some(Self::QueryOnly),
            "PhysicsOnly" => Some(Self::PhysicsOnly),
            "QueryAndPhysics" => Some(Self::QueryAndPhysics),
            _ => None,
        }
    }

    #[inline]
    pub const fn query_enabled(self) -> bool {
        matches!(self, Self::QueryOnly | Self::QueryAndPhysics)
    }
}

/// UE4 `ECollisionTraceFlag` on `UBodySetup`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum CollisionTraceFlag {
    #[default]
    UseDefault = 0,
    UseSimpleAndComplex = 1,
    UseSimpleAsComplex = 2,
    UseComplexAsSimple = 3,
}

impl CollisionTraceFlag {
    pub fn from_name(name: &str) -> Option<Self> {
        let s = name.strip_prefix("CTF_").unwrap_or(name);
        match s {
            "UseDefault" => Some(Self::UseDefault),
            "UseSimpleAndComplex" => Some(Self::UseSimpleAndComplex),
            "UseSimpleAsComplex" => Some(Self::UseSimpleAsComplex),
            "UseComplexAsSimple" => Some(Self::UseComplexAsSimple),
            _ => None,
        }
    }
}

/// Compact bit-packed 32-channel collision response table (8 bytes total: `block_mask` + `overlap_mask`).
///
/// Equivalent to UE4's 32-byte `FCollisionResponseContainer`, with O(1) branchless bit lookups.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ResponseMask {
    pub block: u32,
    pub overlap: u32,
}

impl ResponseMask {
    pub const IGNORE_ALL: Self = Self { block: 0, overlap: 0 };
    pub const OVERLAP_ALL: Self = Self { block: 0, overlap: u32::MAX };
    pub const BLOCK_ALL: Self = Self { block: u32::MAX, overlap: 0 };

    /// Engine default response container (uses each channel's `DefaultChannelResponses`).
    pub fn default_responses() -> Self {
        let mut m = Self::IGNORE_ALL;
        for ch in ALL_CHANNELS {
            m.set(ch, ch.default_response());
        }
        m
    }

    #[inline]
    pub fn set(&mut self, channel: CollisionChannel, response: CollisionResponse) {
        let bit = channel.bit();
        match response {
            CollisionResponse::Ignore => {
                self.block &= !bit;
                self.overlap &= !bit;
            }
            CollisionResponse::Overlap => {
                self.block &= !bit;
                self.overlap |= bit;
            }
            CollisionResponse::Block => {
                self.block |= bit;
                self.overlap &= !bit;
            }
        }
    }

    #[inline]
    pub const fn get(self, channel: CollisionChannel) -> CollisionResponse {
        let bit = channel.bit();
        if (self.block & bit) != 0 {
            CollisionResponse::Block
        } else if (self.overlap & bit) != 0 {
            CollisionResponse::Overlap
        } else {
            CollisionResponse::Ignore
        }
    }

    /// Converts from a raw 32-byte `FCollisionResponseContainer`.
    pub fn from_bytes(bytes: &[u8; 32]) -> Self {
        let mut m = Self::IGNORE_ALL;
        for (i, &b) in bytes.iter().enumerate() {
            let ch = ALL_CHANNELS[i];
            let resp = match b {
                1 => CollisionResponse::Overlap,
                2 => CollisionResponse::Block,
                _ => CollisionResponse::Ignore,
            };
            m.set(ch, resp);
        }
        m
    }
}

/// Per-body interned collision filter data (10 bytes, stored in `PhysicsScene`'s filter table and
/// referenced by a 16-bit `filter_id` in each 36-byte `StaticBody`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BodyFilter {
    pub enabled: CollisionEnabled,
    pub object_type: CollisionChannel,
    pub responses: ResponseMask,
}

impl Default for BodyFilter {
    fn default() -> Self {
        Self::block_all()
    }
}

impl BodyFilter {
    pub fn block_all() -> Self {
        let mut responses = ResponseMask::default_responses();
        responses.set(CollisionChannel::WorldGeometry, CollisionResponse::Block);
        responses.set(CollisionChannel::StationaryObjects, CollisionResponse::Block);
        responses.set(CollisionChannel::OnlyCollideWithStationary, CollisionResponse::Block);
        responses.set(CollisionChannel::StationaryObjectsIK, CollisionResponse::Block);
        Self { enabled: CollisionEnabled::QueryAndPhysics, object_type: CollisionChannel::WorldStatic, responses }
    }

    pub fn no_collision() -> Self {
        Self { enabled: CollisionEnabled::NoCollision, object_type: CollisionChannel::WorldStatic, responses: ResponseMask::IGNORE_ALL }
    }

    /// Resolves a named ARK collision profile from `DefaultEngine.ini`.
    pub fn from_profile_name(name: &str) -> Self {
        match name {
            "NoCollision" => Self::no_collision(),
            "BlockAll" | "Default" | "" => Self::block_all(),
            "BlockAllExceptIK" => {
                let mut f = Self::block_all();
                f.responses.set(CollisionChannel::StationaryObjectsIK, CollisionResponse::Ignore);
                f
            }
            "BlockAllDynamic" => Self {
                enabled: CollisionEnabled::QueryAndPhysics,
                object_type: CollisionChannel::WorldDynamic,
                responses: ResponseMask::default_responses(),
            },
            "OverlapAll" => Self {
                enabled: CollisionEnabled::QueryOnly,
                object_type: CollisionChannel::WorldStatic,
                responses: ResponseMask::OVERLAP_ALL,
            },
            "OverlapAllDynamic" => {
                let mut r = ResponseMask::IGNORE_ALL;
                for ch in [
                    CollisionChannel::WorldDynamic,
                    CollisionChannel::Weapon,
                    CollisionChannel::Projectile,
                    CollisionChannel::PlayerPawn,
                    CollisionChannel::DinoPawn,
                ] {
                    r.set(ch, CollisionResponse::Overlap);
                }
                Self { enabled: CollisionEnabled::QueryOnly, object_type: CollisionChannel::OnlyOverlapWithPawns, responses: r }
            }
            "PhysicsActor" => Self {
                enabled: CollisionEnabled::QueryAndPhysics,
                object_type: CollisionChannel::PhysicsBody,
                responses: ResponseMask::default_responses(),
            },
            "Destructible" => {
                let mut r = ResponseMask::default_responses();
                for ch in [
                    CollisionChannel::WorldDynamic,
                    CollisionChannel::Visibility,
                    CollisionChannel::PhysicsBody,
                    CollisionChannel::Weapon,
                    CollisionChannel::Projectile,
                    CollisionChannel::PlayerPawn,
                    CollisionChannel::DinoPawn,
                ] {
                    r.set(ch, CollisionResponse::Ignore);
                }
                Self { enabled: CollisionEnabled::QueryAndPhysics, object_type: CollisionChannel::Destructible, responses: r }
            }
            "StructureGeneric" => {
                let mut r = ResponseMask::default_responses();
                for ch in [
                    CollisionChannel::StructureAny,
                    CollisionChannel::StationaryObjects,
                    CollisionChannel::OnlyCollideWithStationary,
                    CollisionChannel::StationaryObjectsIK,
                    CollisionChannel::PlayerControlStationaryObjectIK,
                ] {
                    r.set(ch, CollisionResponse::Block);
                }
                Self { enabled: CollisionEnabled::QueryAndPhysics, object_type: CollisionChannel::Structure, responses: r }
            }
            "BlockOnlyFlyers" => {
                let mut r = ResponseMask::IGNORE_ALL;
                r.set(CollisionChannel::DinoPawn, CollisionResponse::Block);
                Self { enabled: CollisionEnabled::QueryOnly, object_type: CollisionChannel::FlightBlocker, responses: r }
            }
            _ => Self::block_all(),
        }
    }

    /// Evaluates the effective response between a query and this body, matching UE4's
    /// `FCollisionQueryFilterCallback::CalcQueryHitType`:
    /// - Channel query: `min(query.responses.get(body.object_type), body.responses.get(query.channel))`
    /// - Object-type query: if `object_type_mask` contains `body.object_type`, returns `Block`.
    #[inline]
    pub fn evaluate(&self, query: &QueryFilter) -> CollisionResponse {
        if !self.enabled.query_enabled() {
            return CollisionResponse::Ignore;
        }
        if let Some(obj_mask) = query.object_type_mask {
            return if (obj_mask & self.object_type.bit()) != 0 {
                CollisionResponse::Block
            } else {
                CollisionResponse::Ignore
            };
        }
        let body_resp = self.responses.get(query.channel);
        let query_resp = query.responses.get(self.object_type);
        if body_resp < query_resp { body_resp } else { query_resp }
    }
}

/// Query-side filter matching UE4 `FCollisionQueryParams` + `FCollisionResponseParams` +
/// `FCollisionObjectQueryParams`.
#[derive(Clone, Debug)]
pub struct QueryFilter {
    /// Trace channel (used when `object_type_mask` is `None`).
    pub channel: CollisionChannel,
    /// Query's response to each body's `object_type` (default: `ResponseMask::BLOCK_ALL` for traces).
    pub responses: ResponseMask,
    /// If `Some(mask)`, matches any body whose `object_type.bit()` is set in `mask` (UE4 ObjectType query).
    pub object_type_mask: Option<u32>,
    /// When `true`, traces against complex (triangle mesh) geometry when available (`bTraceComplex`).
    pub trace_complex: bool,
    /// Optional actor IDs to skip (`IgnoredActors`).
    pub ignore_actors: Vec<u32>,
}

impl Default for QueryFilter {
    fn default() -> Self {
        Self::by_channel(CollisionChannel::Visibility)
    }
}

impl QueryFilter {
    pub fn by_channel(channel: CollisionChannel) -> Self {
        Self {
            channel,
            responses: ResponseMask::BLOCK_ALL,
            object_type_mask: None,
            trace_complex: false,
            ignore_actors: Vec::new(),
        }
    }

    pub fn by_object_types(channels: &[CollisionChannel]) -> Self {
        let mut mask = 0u32;
        for &c in channels {
            mask |= c.bit();
        }
        Self {
            channel: CollisionChannel::WorldStatic,
            responses: ResponseMask::BLOCK_ALL,
            object_type_mask: Some(mask),
            trace_complex: false,
            ignore_actors: Vec::new(),
        }
    }

    pub fn with_trace_complex(mut self, trace_complex: bool) -> Self {
        self.trace_complex = trace_complex;
        self
    }

    pub fn with_responses(mut self, responses: ResponseMask) -> Self {
        self.responses = responses;
        self
    }

    pub fn ignore_actor(mut self, actor_id: u32) -> Self {
        self.ignore_actors.push(actor_id);
        self
    }

    #[inline]
    pub fn is_actor_ignored(&self, actor_id: u32) -> bool {
        !self.ignore_actors.is_empty() && self.ignore_actors.contains(&actor_id)
    }
}
