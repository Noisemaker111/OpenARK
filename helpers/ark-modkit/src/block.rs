//! The typed block contract: what a mod block is, what it may consume, and
//! what it measurably costs. One descriptor per block, registered in
//! [`crate::registry::BLOCKS`]; the studio skill files and checks are
//! generated from these values, never hand-copied.
//!
//! Pure Rust with no game facts: ids, hook/symbol/field names are claims a
//! block's adapters must make true (the studio check resolves them), and the
//! cost numbers are measurements recorded from a real run, not budgets
//! invented up front.

/// Which of the four mod kinds a block belongs to (Stage 61 design §1):
/// server livemod code, client payload code, Workshop content, or settings.
///
/// `Library` is the shared pure half of a block consumed by both a server
/// feature and a client module (e.g. survivor access); it ships no bytes of
/// its own on either side.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BlockKind {
    ServerFeature,
    ClientModule,
    ContentMount,
    Settings,
    Library,
}

impl BlockKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ServerFeature => "ServerFeature",
            Self::ClientModule => "ClientModule",
            Self::ContentMount => "ContentMount",
            Self::Settings => "Settings",
            Self::Library => "Library",
        }
    }
}

/// Which side(s) a block runs on. `Both` means per-side adapters over one
/// shared pure half, mirroring how real features compose (server + client).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Side {
    Server,
    Client,
    Both,
}

impl Side {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Server => "Server",
            Self::Client => "Client",
            Self::Both => "Both",
        }
    }
}

/// When a block may ship enabled by default. Same meaning as the payload's
/// `opt_registry::OptTier`: Tier0 is equivalence-preserving (same behavior,
/// identical work done safely or faster), Tier1 is a measurable bounded
/// envelope, Tier2OptIn visibly changes behavior and stays off until proven.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OptTier {
    Tier0,
    Tier1,
    Tier2OptIn,
}

impl OptTier {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tier0 => "Tier0",
            Self::Tier1 => "Tier1",
            Self::Tier2OptIn => "Tier2OptIn",
        }
    }
}

/// What a block does to the world save. Every block must declare one; world
/// writes must name their gate (mount-ack gate, retro receipt, ...).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SaveImpact {
    /// Nothing read or written: pure computation over handed-in values.
    None,
    /// Reads live objects only; writes nothing durable.
    ReadsLive,
    /// Writes world/save state behind the named gate.
    WritesWorld(&'static str),
    /// Applies retroactively to existing actors/items behind the named gate.
    RetroApply(&'static str),
}

impl SaveImpact {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::ReadsLive => "ReadsLive",
            Self::WritesWorld(_) => "WritesWorld",
            Self::RetroApply(_) => "RetroApply",
        }
    }

    /// The gate description for world-writing impacts, "" otherwise.
    pub const fn gate(self) -> &'static str {
        match self {
            Self::WritesWorld(gate) | Self::RetroApply(gate) => gate,
            Self::None | Self::ReadsLive => "",
        }
    }
}

/// The wire a block may send: protocol verbs and a measured bytes-per-player
/// -per-minute ceiling. Zero means the block sends nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WireBudget {
    pub verbs: &'static [&'static str],
    pub bytes_per_player_min_ceiling: u64,
}

/// Pointer to the real run a cost card was measured on (testmap for server
/// blocks, agent-owned ARK for client blocks). Empty means not yet proven.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ProofRef {
    pub run: &'static str,
    pub date: &'static str,
    pub git_sha: &'static str,
}

/// Measured cost of a block, recorded from a real run next to the block.
/// The studio check compares candidates against these numbers (with a noise
/// band), never against invented caps.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CostCard {
    /// Artifact size delta (same profile, with the block vs without).
    pub binary_bytes_delta: u64,
    /// Server: the 100 ms tick pass. Client: one frame.
    pub cpu_us_per_tick_pass: f64,
    /// Counter snapshot delta over the measured run, per tick pass.
    pub allocs_per_tick_pass: u64,
    pub hooks: u32,
    pub wire_bytes_per_player_min: u64,
    pub proven: Option<ProofRef>,
}

/// The typed contract for one proven block. Lives beside the block it
/// describes; adapters on each side must consume exactly the declared
/// hooks/symbols/fields.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BlockDescriptor {
    pub id: &'static str,
    pub kind: BlockKind,
    pub side: Side,
    pub tier: OptTier,
    pub default_enabled: bool,
    /// Block ids this block needs (mirrors the payload opt-registry deps).
    pub deps: &'static [&'static str],
    /// Hook ids this block installs; empty for pure blocks. Each hook must
    /// belong to exactly one block.
    pub hooks: &'static [&'static str],
    /// PDB symbols / UFunctions consumed (checked against the client PDB and
    /// the server ABI by the studio check).
    pub symbols: &'static [&'static str],
    /// Client `GAME_FIELDS` constants / server reflect names consumed.
    pub fields: &'static [&'static str],
    pub wire: WireBudget,
    pub save_impact: SaveImpact,
    pub cost: CostCard,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tier_and_kind_names_are_stable() {
        assert_eq!(OptTier::Tier0.as_str(), "Tier0");
        assert_eq!(OptTier::Tier2OptIn.as_str(), "Tier2OptIn");
        assert_eq!(BlockKind::ServerFeature.as_str(), "ServerFeature");
        assert_eq!(Side::Both.as_str(), "Both");
    }

    #[test]
    fn save_impact_gate_only_for_world_writes() {
        assert_eq!(SaveImpact::None.gate(), "");
        assert_eq!(SaveImpact::ReadsLive.gate(), "");
        assert_eq!(SaveImpact::WritesWorld("mount-ack gate").gate(), "mount-ack gate");
        assert_eq!(SaveImpact::RetroApply("retro receipt").as_str(), "RetroApply");
    }
}
