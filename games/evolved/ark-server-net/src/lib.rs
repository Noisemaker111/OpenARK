//! Native Rust UE 4.5 / ARK: Survival Evolved dedicated server network stack (Modules 3b & 10).
//!
//! Wire layouts verified against `ShooterGameServer.pdb` and OpenARK's measured ASE facts:
//! - [`bitstream`]: LSB-first `BitWriter` / `BitReader`, `WriteIntWrapped` (`0x01f3b130`),
//!   `SerializeIntPacked` (`0x01f37ba0`), quantized vectors/rotators, `FRepMovement`, `FString`,
//!   `FName`, `FGuid`, `FUniqueNetIdRepl` (`0x02613d50`), and trailing packet termination bit.
//! - [`packet`]: Reliable UDP packet framing, ACKs/NAKs, ARK's `MAX_PACKET_ID = 0x4000`,
//!   `MAX_CHANNELS = 0x2800`, `MAX_CH_SEQUENCE = 0x2000`, packet-loss resend window, partial
//!   bunch splitting & reassembly, and channel open/close/dormancy (`UNetConnection` / `UChannel`).
//! - [`control`]: Control channel `NMT_*` codecs (`Hello`, `Challenge`, `Login`, `Welcome`,
//!   `Netspeed`, `Join`, `Upgrade`, `Failure`, `ArkModInfo`, `NetGuidAssign`, beacons) and the
//!   handshake state machine.
//! - [`netguid`]: `FNetworkGUID`, `FNetGUIDCache`, and per-connection `UPackageMapClient`
//!   (`0x02615a30`) with recursive outer-chain export and ACK/NAK re-export.
//! - [`replayout`]: `FRepLayout` reflection builder from `ark-package` (`CPF_Net` / `FUNC_Net`),
//!   shadow-state delta comparison, dynamic array deltas, `Role`/`RemoteRole` swap, lifetime
//!   conditions, `RepNotify` tracking, `ClassNetCache` RPC marshaling, and `RpcRouter` dispatch.
//! - [`actor_channel`]: `UActorChannel` initial actor spawn (`SerializeNewActor`), content block
//!   headers, property replication bunches, and RPC bunches.
//! - [`relevancy`]: Actor relevancy (`AlwaysRelevant`, `OnlyRelevantToOwner`, distance cull,
//!   dormancy) and bandwidth-capped priority scheduling.
//! - [`a2s`]: Steam `A2S_INFO`, `A2S_PLAYER`, `A2S_RULES` UDP responder with challenge tokens,
//!   ARK `MOD<n>_s` rules, and Valve `FF FF FF FE` split-packet fragmentation.
//! - [`rcon`]: Multi-client Source RCON TCP server compatible with `arkrcon`.
//! - [`server`]: Integrated [`server::DedicatedNetServer`] driving all subsystems together.

pub mod a2s;
pub mod actor_channel;
pub mod bitstream;
pub mod control;
pub mod dino_rpc_ranges;
pub mod cooked_rpc_signatures;
pub mod inherited_rpc;
mod inherited_rpc_ranges;
pub mod gen_layouts;
pub mod gen_replicated_classes;
pub mod netguid;
pub mod packet;
pub mod rcon;
pub mod relevancy;
mod replay_args;
pub mod replayout;
pub mod item_data;
pub mod server;
pub mod sns;
pub mod steam_master;
pub mod stock_layouts;
pub mod trace;
pub mod wire_diff;
pub mod wire_proxy;

/// Stock class dumps show both crossbow blueprints add no fields above
/// ShooterWeapon_Projectile. Its five RPCs use a different wrapped index
/// range from ShooterWeapon, even for some inherited calls.
pub fn stock_projectile_class(class: &str) -> Option<&'static str> {
    match class {
        "WeapCrossbow_C" | "WeapCrossbow_Tranq_C" => Some("ShooterWeapon_Projectile"),
        _ => None,
    }
}
