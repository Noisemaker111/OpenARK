//! Standalone native Rust UE 4.5 / ASE world runtime (Stage 88.3, Module 4 of the 1:1 native
//! server): zero engine dependency, compact data-oriented entity store, `.ark` v9 byte-identical
//! save round-trip, cooked package CDO/level loader, exact UE 4.5 tick groups, and exact Wildcard
//! `FTimerManager` semantics.

pub mod clock;
pub mod item_data;
pub mod memory;
pub mod names;
pub mod package_loader;
pub mod save_loader;
pub mod store;
pub mod tick;
pub mod timer;
pub mod world;

pub use clock::{
    HIGH_DT, HIGH_TICK_HZ, MAX_DELTA_SECONDS, MIN_DELTA_SECONDS, STOCK_DT, STOCK_TICK_HZ, WorldClock,
};
pub use memory::{FLOOR_THEISLAND_OBJECTS_MB, MemoryBreakdown, ProcessMemory, STOCK_THEISLAND_OBJECTS_MB, process_memory};
pub use names::NameTable;
pub use package_loader::{ClassDef, ClassDefault, DefaultProp, DefaultValue, LevelActorTemplate, PackageLoadSummary, PackageRegistry};
pub use save_loader::{LoadStats, SaveEnvelope, SaveLoader};
pub use store::{DEFAULT_SPATIAL_CELL_SIZE, ObjectDesc, ObjectId, ObjectKind, ObjectStore, PackedProperty, SavedObjRef, SpatialGrid, StoreMemory, Transform};
pub use tick::{TickConfig, TickGroup, TickId, TickScheduler};
pub use timer::{TimerHandle, TimerManager, TimerStatus};
pub use world::{NoopHandler, TickHandler, TickReport, World};
