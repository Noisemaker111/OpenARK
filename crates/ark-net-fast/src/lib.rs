//! Standalone Linux high-throughput UDP networking engine: baseline recvfrom/sendto, batched recvmmsg/sendmmsg + UDP_SEGMENT GSO/GRO, and direct io_uring fixed-buffer rings with C-ABI for libarkfix.so and arkswarm.

pub mod bench;
pub mod cabi;
pub mod framing;
pub mod probe;
pub mod slab;
#[cfg(target_os = "linux")]
pub mod sys;
pub mod transport;

pub use bench::{
    BenchCaseResult, BenchConfig, BenchSuiteReport, FloorModel, compute_floor_model,
    format_markdown_table, run_bench_suite,
};
pub use cabi::{ArkNetEngine, ArkNetStats, ArkPacketView, ArkPeerAddrV4};
pub use framing::{
    ARK_WIRE_MAGIC, ARK_WIRE_VERSION, ArkDatagramFlags, ArkWireHeader, PacketBatch, PacketMeta,
    PeerAddrV4, fill_deterministic_payload, verify_deterministic_payload,
};
pub use probe::{KernelCaps, probe_kernel_caps};
pub use slab::PacketSlab;
pub use transport::{
    TransportConfig, TransportCounters, TransportKind, UdpTransport, create_transport,
};
