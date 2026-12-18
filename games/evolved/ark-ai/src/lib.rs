//! Native Rust Recast/Detour navigation mesh loader & query engine, UE 4.5 Behavior Tree &
//! Blackboard runtime, AI Perception system, and ARK Dino AI Controller (Module 9 of the native
//! Rust ASE dedicated server).
//!
//! - [`navmesh`]: reads cooked UE 4.5 `ARecastNavMesh` tiles directly from `.umap` exports via
//!   `ark-package` (or sidecar `.navmesh` streams) with zero-duplication tile indexing
//!   ([`navmesh::NavMeshTileIndex`]), builds intra/inter-tile & off-mesh links, and executes
//!   Detour polygon A* + funnel string-pulling (`find_path`), area-weighted random sampling
//!   (`find_random_point_around_circle`), and 2D polygon raycasting (`navmesh_raycast`).
//! - [`bt`]: decodes cooked `UBehaviorTree` and `UBlackboardData` `.uasset` exports via
//!   `ark-package` and runs UE 4.5 Behavior Trees (Selector, Sequence, SimpleParallel,
//!   Blackboard/TimeLimit/Cooldown/ForceSuccess/Loop/Custom decorators, DecoratorOps, Services,
//!   MoveTo/Wait/RunBehavior/RotateToFace/RunEQS/Custom tasks, and `Self`/`LowerPriority`/`Both`
//!   observer aborts).
//! - [`perception`]: sight cone + LOS, hearing radius, damage stimulus, target memory/decay, and
//!   deterministic threat ranking.
//! - [`dino_ai`]: `DinoAIController` state machine (wild wander, herbivore flee, carnivore aggro,
//!   tamed Follow/Stay/Passive/Neutral/Aggressive/AttackTarget/MoveTo whistles, unconscious/taming
//!   lockout, and `StasisManager` matching `ark-server-abi::sim::WILD_AI_WAKE`).

pub mod bt;
pub mod dino_ai;
pub mod math;
pub mod navmesh;
pub mod navmesh_cache;
pub mod perception;

pub use navmesh_cache::{NAVMESH_CACHE_MAGIC, NAVMESH_CACHE_VERSION};

#[cfg(test)]
mod tests;
