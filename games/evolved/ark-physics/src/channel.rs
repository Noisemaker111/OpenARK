//! UE 4.5 + ARK collision channels, responses, profiles, and PhysX 3.4 filter bitmasks.
//!
//! Layout verified directly from `ShooterGameServer.pdb` (`FCollisionResponseContainer`, 32 bytes)
//! and `ShooterGame/Config/DefaultEngine.ini` (`+DefaultChannelResponses`):
//! - Channels 0..=4 are UE4 built-ins (`WorldStatic`, `WorldDynamic`, `Visibility`, `PhysicsBody`,
//!   `Destructible`; ARK removed `Pawn`, `Camera`, `Vehicle` to open 27 `GameTraceChannel` slots).
//! - Channels 5..=31 are `GameTraceChannel1..=27`, named identically to ARK's `DefaultEngine.ini`.

/// UE 4.5 + ARK `ECollisionChannel` (0..=31).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum CollisionChannel {
    WorldStatic = 0,
    WorldDynamic = 1,
    Visibility = 2,
    PhysicsBody = 3,
    Destructible = 4,
    // ARK GameTraceChannel1..=27 (indices 5..=31 in FCollisionResponseContainer):
    Weapon = 5,                        // GameTraceChannel1
    Projectile = 6,                    // GameTraceChannel2
    StructureAny = 7,                  // GameTraceChannel3
    StructureFloor = 8,                // GameTraceChannel4
    StructureWall = 9,                 // GameTraceChannel5
    StructureFoundation = 10,          // GameTraceChannel6
    PlayerPawn = 11,                   // GameTraceChannel7
    DinoPawn = 12,                     // GameTraceChannel8
    PawnMesh = 13,                     // GameTraceChannel9
    WorldGeometry = 14,                // GameTraceChannel10
    StationaryObjects = 15,            // GameTraceChannel11
    GroundTrace = 16,                  // GameTraceChannel12
    Structure = 17,                    // GameTraceChannel13
    FlightBlocker = 18,                // GameTraceChannel14
    OnlyCollideWithStationary = 19,    // GameTraceChannel15
    PawnMeshTrace = 20,                // GameTraceChannel16
    StationaryObjectsIk = 21,          // GameTraceChannel17
    OnlyOverlapWithSpecialVolumes = 22,// GameTraceChannel18
    OnlyBlockSelfTrace = 23,           // GameTraceChannel19
    RagdollTrace = 24,                 // GameTraceChannel20
    DinoRidingPawnMesh = 25,           // GameTraceChannel21
    UsableOnly = 26,                   // GameTraceChannel22
    OnlyOverlapWithPawns = 27,         // GameTraceChannel23
    PawnMeshIgnoredByDinos = 28,       // GameTraceChannel24
    DinoPawnCollideWithRider = 29,     // GameTraceChannel25
    PlayerControlStationaryObjectIk = 30, // GameTraceChannel26
    TerrainTrace = 31,                 // GameTraceChannel27
}

impl CollisionChannel {
    /// Standard UE4 alias: in ARK, pawn capsules use `PlayerPawn` (11) / `DinoPawn` (12).
    pub const PAWN: Self = Self::PlayerPawn;
    /// Standard UE4 alias: in ARK, camera traces map to `Visibility` (2).
    pub const CAMERA: Self = Self::Visibility;

    #[inline]
    pub const fn bit(self) -> u32 {
        1u32 << (self as u8)
    }

    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }

    pub const fn from_u8(v: u8) -> Option<Self> {
        if v < 32 {
            // SAFETY: every discriminant 0..=31 is defined.
            Some(unsafe { std::mem::transmute::<u8, Self>(v) })
        } else {
            None
        }
    }

    /// Resolves UE4/ARK channel names (both `ECC_*` enum names and `DefaultEngine.ini` display names).
    pub fn from_name(name: &str) -> Option<Self> {
        let s = name.strip_prefix("ECC_").unwrap_or(name);
        Some(match s {
            "WorldStatic" => Self::WorldStatic,
            "WorldDynamic" => Self::WorldDynamic,
            "Visibility" | "Camera" => Self::Visibility,
            "PhysicsBody" => Self::PhysicsBody,
            "Destructible" => Self::Destructible,
            "GameTraceChannel1" | "Weapon" => Self::Weapon,
            "GameTraceChannel2" | "Projectile" => Self::Projectile,
            "GameTraceChannel3" | "StructureAny" => Self::StructureAny,
            "GameTraceChannel4" | "StructureFloor" => Self::StructureFloor,
            "GameTraceChannel5" | "StructureWall" => Self::StructureWall,
            "GameTraceChannel6" | "StructureFoundation" => Self::StructureFoundation,
            "GameTraceChannel7" | "PlayerPawn" | "Pawn" => Self::PlayerPawn,
            "GameTraceChannel8" | "DinoPawn" => Self::DinoPawn,
            "GameTraceChannel9" | "PawnMesh" => Self::PawnMesh,
            "GameTraceChannel10" | "WorldGeometry" => Self::WorldGeometry,
            "GameTraceChannel11" | "StationaryObjects" => Self::StationaryObjects,
            "GameTraceChannel12" | "GroundTrace" => Self::GroundTrace,
            "GameTraceChannel13" | "Structure" => Self::Structure,
            "GameTraceChannel14" | "FlightBlocker" => Self::FlightBlocker,
            "GameTraceChannel15" | "OnlyCollideWithStationary" => Self::OnlyCollideWithStationary,
            "GameTraceChannel16" | "PawnMeshTrace" => Self::PawnMeshTrace,
            "GameTraceChannel17" | "StationaryObjectsIK" => Self::StationaryObjectsIk,
            "GameTraceChannel18" | "OnlyOverlapWithSpecialVolumes" => Self::OnlyOverlapWithSpecialVolumes,
            "GameTraceChannel19" | "OnlyBlockSelfTrace" => Self::OnlyBlockSelfTrace,
            "GameTraceChannel20" | "RagdollTrace" => Self::RagdollTrace,
            "GameTraceChannel21" | "DinoRidingPawnMesh" => Self::DinoRidingPawnMesh,
            "GameTraceChannel22" | "UsableOnly" => Self::UsableOnly,
            "GameTraceChannel23" | "OnlyOverlapWithPawns" => Self::OnlyOverlapWithPawns,
            "GameTraceChannel24" | "PawnMeshIgnoredByDinos" => Self::PawnMeshIgnoredByDinos,
            "GameTraceChannel25" | "DinoPawnCollideWithRider" => Self::DinoPawnCollideWithRider,
            "GameTraceChannel26" | "PlayerControlStationaryObjectIK" => Self::PlayerControlStationaryObjectIk,
            "GameTraceChannel27" | "TerrainTrace" => Self::TerrainTrace,
            _ => return None,
        })
    }

    /// Default response for this channel from ARK `DefaultEngine.ini` (`DefaultResponse=ECR_*`).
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

/// UE4 `ECollisionResponse`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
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
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum CollisionEnabled {
    NoCollision = 0,
    QueryOnly = 1,
    PhysicsOnly = 2,
    QueryAndPhysics = 3,
}

impl CollisionEnabled {
    #[inline]
    pub const fn query_enabled(self) -> bool {
        matches!(self, Self::QueryOnly | Self::QueryAndPhysics)
    }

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
}

/// UE4 `ECollisionTraceFlag` on `UBodySetup`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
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

/// Compact bitmask filter mirroring PhysX 3.4 `PxFilterData` word1 (block) & word2 (touch/overlap),
/// as built in `ULandscapeHeightfieldCollisionComponent::CreatePhysicsState` (`0x028366c4..0x0283674a`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CollisionFilter {
    pub object_channel: CollisionChannel,
    pub enabled: CollisionEnabled,
    /// Bit `c` set => this body blocks queries on channel `c`.
    pub block_mask: u32,
    /// Bit `c` set => this body overlaps queries on channel `c`.
    pub overlap_mask: u32,
}

impl CollisionFilter {
    /// Default ARK `BlockAll` profile (`WorldStatic`, blocks all default-block channels + world geometry).
    pub fn block_all() -> Self {
        let mut f = Self::from_defaults(CollisionChannel::WorldStatic, CollisionEnabled::QueryAndPhysics);
        f.set_response(CollisionChannel::WorldGeometry, CollisionResponse::Block);
        f.set_response(CollisionChannel::StationaryObjects, CollisionResponse::Block);
        f.set_response(CollisionChannel::OnlyCollideWithStationary, CollisionResponse::Block);
        f.set_response(CollisionChannel::StationaryObjectsIk, CollisionResponse::Block);
        f
    }

    /// ARK `GroundTerrain` profile (used by `LandscapeHeightfieldCollisionComponent`).
    pub fn ground_terrain() -> Self {
        let mut f = Self::block_all();
        f.set_response(CollisionChannel::GroundTrace, CollisionResponse::Block);
        f.set_response(CollisionChannel::TerrainTrace, CollisionResponse::Block);
        f.set_response(CollisionChannel::StructureFloor, CollisionResponse::Block);
        f.set_response(CollisionChannel::StructureFoundation, CollisionResponse::Block);
        f.set_response(CollisionChannel::StructureAny, CollisionResponse::Block);
        f
    }

    /// Blocks every single channel 0..31 (useful for generic traces and tests).
    pub const fn block_everything(object_channel: CollisionChannel) -> Self {
        Self {
            object_channel,
            enabled: CollisionEnabled::QueryAndPhysics,
            block_mask: u32::MAX,
            overlap_mask: 0,
        }
    }

    pub const fn no_collision() -> Self {
        Self {
            object_channel: CollisionChannel::WorldStatic,
            enabled: CollisionEnabled::NoCollision,
            block_mask: 0,
            overlap_mask: 0,
        }
    }

    /// Populates responses using ARK `DefaultEngine.ini` defaults for each channel.
    pub fn from_defaults(object_channel: CollisionChannel, enabled: CollisionEnabled) -> Self {
        let mut block_mask = 0u32;
        for c in 0..32u8 {
            if let Some(ch) = CollisionChannel::from_u8(c)
                && ch.default_response() == CollisionResponse::Block
            {
                block_mask |= 1u32 << c;
            }
        }
        Self { object_channel, enabled, block_mask, overlap_mask: 0 }
    }

    pub fn from_profile_name(name: &str) -> Self {
        match name {
            "NoCollision" => Self::no_collision(),
            "GroundTerrain" => Self::ground_terrain(),
            "BlockAllDynamic" => {
                Self::from_defaults(CollisionChannel::WorldDynamic, CollisionEnabled::QueryAndPhysics)
            }
            "OverlapAll" => Self {
                object_channel: CollisionChannel::WorldStatic,
                enabled: CollisionEnabled::QueryOnly,
                block_mask: 0,
                overlap_mask: u32::MAX,
            },
            "OverlapAllDynamic" => Self {
                object_channel: CollisionChannel::OnlyOverlapWithPawns,
                enabled: CollisionEnabled::QueryOnly,
                block_mask: 0,
                overlap_mask: CollisionChannel::WorldDynamic.bit()
                    | CollisionChannel::Weapon.bit()
                    | CollisionChannel::Projectile.bit()
                    | CollisionChannel::PlayerPawn.bit()
                    | CollisionChannel::DinoPawn.bit(),
            },
            // DefaultEngine.ini `[/Script/Engine.CollisionProfile]` +Profiles: QueryAndPhysics,
            // ObjectTypeName="Structure", and CustomResponses that block StructureAny, the
            // profile's own channel, StationaryObjects, OnlyCollideWithStationary,
            // StationaryObjectsIK and PlayerControlStationaryObjectIK.
            "StructureFloor" | "StructureWall" | "StructureFoundation" => {
                let own = match name {
                    "StructureFloor" => CollisionChannel::StructureFloor,
                    "StructureWall" => CollisionChannel::StructureWall,
                    _ => CollisionChannel::StructureFoundation,
                };
                let mut f = Self::from_defaults(CollisionChannel::Structure, CollisionEnabled::QueryAndPhysics);
                for ch in [
                    CollisionChannel::StructureAny,
                    own,
                    CollisionChannel::StationaryObjects,
                    CollisionChannel::OnlyCollideWithStationary,
                    CollisionChannel::StationaryObjectsIk,
                    CollisionChannel::PlayerControlStationaryObjectIk,
                ] {
                    f.set_response(ch, CollisionResponse::Block);
                }
                f
            }
            "BlockAllExceptPawns" => {
                let mut f = Self::block_all();
                f.set_response(CollisionChannel::PlayerPawn, CollisionResponse::Ignore);
                f.set_response(CollisionChannel::DinoPawn, CollisionResponse::Ignore);
                f.set_response(CollisionChannel::DinoPawnCollideWithRider, CollisionResponse::Ignore);
                f
            }
            _ => Self::block_all(),
        }
    }

    #[inline]
    pub fn set_response(&mut self, ch: CollisionChannel, resp: CollisionResponse) {
        let bit = ch.bit();
        self.block_mask &= !bit;
        self.overlap_mask &= !bit;
        match resp {
            CollisionResponse::Ignore => {}
            CollisionResponse::Overlap => self.overlap_mask |= bit,
            CollisionResponse::Block => self.block_mask |= bit,
        }
    }

    /// UE4 `UPrimitiveComponent::SetCollisionResponseToAllChannels`.
    #[inline]
    pub fn set_response_to_all_channels(&mut self, resp: CollisionResponse) {
        (self.block_mask, self.overlap_mask) = match resp {
            CollisionResponse::Ignore => (0, 0),
            CollisionResponse::Overlap => (0, u32::MAX),
            CollisionResponse::Block => (u32::MAX, 0),
        };
    }

    #[inline]
    pub const fn response_to(self, ch: CollisionChannel) -> CollisionResponse {
        let bit = ch.bit();
        if self.block_mask & bit != 0 {
            CollisionResponse::Block
        } else if self.overlap_mask & bit != 0 {
            CollisionResponse::Overlap
        } else {
            CollisionResponse::Ignore
        }
    }

    /// Evaluates UE4/PhysX query filtering between a trace/sweep/overlap query and this body,
    /// matching `FPxQueryFilterCallback::CalcQueryHitType` (`0x142825a50`):
    /// - Object-type queries (`query.object_type_query == true`, PhysX `word0 == 0`): ignore
    ///   `body.response_to(query.channel)` and hit iff `body.object_channel` is in `query.block_mask`.
    /// - Channel queries (`query.object_type_query == false`, PhysX `word0 == 1`): symmetric
    ///   `min(body.response_to(query.channel), query.response_to(body.object_channel))`.
    #[inline]
    pub fn evaluate(self, query: &QueryFilter) -> CollisionResponse {
        if !self.enabled.query_enabled() {
            return CollisionResponse::Ignore;
        }
        let obj_bit = self.object_channel.bit();
        if query.object_type_query {
            return if query.block_mask & obj_bit != 0 {
                CollisionResponse::Block
            } else {
                CollisionResponse::Ignore
            };
        }
        let body_resp = self.response_to(query.channel);
        if body_resp == CollisionResponse::Ignore {
            return CollisionResponse::Ignore;
        }
        let query_resp = if query.block_mask & obj_bit != 0 {
            CollisionResponse::Block
        } else if query.overlap_mask & obj_bit != 0 {
            CollisionResponse::Overlap
        } else {
            CollisionResponse::Ignore
        };
        body_resp.min(query_resp)
    }

    /// Evaluates query filtering for multi-hit traces/sweeps (`RaycastMulti` @ `0x1428265f0` /
    /// `GeomSweepMulti_PhysX<0>` @ `0x142844420`), where object-type queries return `Overlap`
    /// (`PxQueryHitType::eTOUCH`) so all matching objects along the segment are collected.
    #[inline]
    pub fn evaluate_multi(self, query: &QueryFilter) -> CollisionResponse {
        let resp = self.evaluate(query);
        if query.object_type_query && resp == CollisionResponse::Block {
            CollisionResponse::Overlap
        } else {
            resp
        }
    }
}

/// Parameters controlling which bodies a scene query tests and whether simple or complex geometry is used.
#[derive(Clone, Debug)]
pub struct QueryFilter {
    /// Trace/object channel of the query (e.g., `Visibility`, `WorldStatic`, `PlayerPawn`, `GroundTrace`).
    pub channel: CollisionChannel,
    /// Object channels this query treats as blocking (default: `u32::MAX` for single-channel trace),
    /// or the object-type bitmask when `object_type_query == true`.
    pub block_mask: u32,
    /// Object channels this query treats as overlapping.
    pub overlap_mask: u32,
    /// UE4 `FCollisionQueryParams::bTraceComplex`: when true, test complex `PxTriangleMesh` unless
    /// the body's `CollisionTraceFlag` overrides it (`UseSimpleAsComplex`).
    pub trace_complex: bool,
    /// UE4 `FCollisionObjectQueryParams` mode (`PxFilterData::word0 == 0` in
    /// `FPxQueryFilterCallback::CalcQueryHitType` @ `0x142825a50`).
    pub object_type_query: bool,
    /// UE4 `FCollisionQueryParams::bFindInitialOverlaps` (`FPxQueryFilterCallbackSweep::postFilter`
    /// @ `0x142825bd0`): when `false`, sweep hits with `distance <= 0.0` (`start_penetrating`) are
    /// discarded. Defaults to `true`.
    pub find_initial_overlaps: bool,
    /// Optional body `user_id`s to skip (e.g. the querying pawn itself).
    pub ignore_user_ids: Vec<u32>,
}

impl QueryFilter {
    /// Standard UE4 `LineTraceByChannel` / `SweepByChannel` filter (blocks all object channels
    /// whose own response to `channel` is `Block`, overlaps those with `Overlap`).
    pub fn by_channel(channel: CollisionChannel) -> Self {
        Self {
            channel,
            block_mask: u32::MAX,
            overlap_mask: 0,
            trace_complex: false,
            object_type_query: false,
            find_initial_overlaps: true,
            ignore_user_ids: Vec::new(),
        }
    }

    /// Standard UE4 `LineTraceForObjects` / `SweepForObjects` / `OverlapForObjects` filter
    /// (`FCollisionObjectQueryParams`, matching `CalcQueryHitType` @ `0x142825a50` `word0 == 0`).
    pub fn by_object_types(object_type_mask: u32) -> Self {
        Self {
            channel: CollisionChannel::WorldStatic,
            block_mask: object_type_mask,
            overlap_mask: 0,
            trace_complex: false,
            object_type_query: true,
            find_initial_overlaps: true,
            ignore_user_ids: Vec::new(),
        }
    }

    /// Filter for a moving pawn/actor with explicit object-channel responses.
    pub fn with_responses(channel: CollisionChannel, block_mask: u32, overlap_mask: u32) -> Self {
        Self {
            channel,
            block_mask,
            overlap_mask,
            trace_complex: false,
            object_type_query: false,
            find_initial_overlaps: true,
            ignore_user_ids: Vec::new(),
        }
    }

    pub fn complex(mut self, trace_complex: bool) -> Self {
        self.trace_complex = trace_complex;
        self
    }

    /// Sets `FCollisionQueryParams::bFindInitialOverlaps` (default `true`).
    pub fn find_initial_overlaps(mut self, find: bool) -> Self {
        self.find_initial_overlaps = find;
        self
    }

    pub fn ignore_user(mut self, user_id: u32) -> Self {
        self.ignore_user_ids.push(user_id);
        self
    }

    #[inline]
    pub fn ignores_user(&self, user_id: u32) -> bool {
        !self.ignore_user_ids.is_empty() && self.ignore_user_ids.contains(&user_id)
    }
}
