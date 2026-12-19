//! Shared types for Wheelsync: deck/mixer state model, musical metadata types and the
//! "Wheelsync Link" binary protocol codec (see `PROTOCOL.md` at the repo root).
//!
//! This crate is deliberately dependency-light (no serde, no async) so the codec can be
//! reasoned about byte-for-byte against the spec.

pub mod features;
pub mod protocol;
pub mod types;

pub use features::{EnergyProfile, Meter, TrackFeatures};
pub use types::*;

/// Wire protocol version implemented by this build (see PROTOCOL.md §Versioning).
pub const PROTOCOL_VERSION: u16 = 1;
/// Oldest protocol version this build will still accept from a peer.
pub const MIN_PROTOCOL_VERSION: u16 = 1;
/// Fixed TCP port for the Link WebSocket server.
pub const DEFAULT_LINK_PORT: u16 = 47290;
/// mDNS / DNS-SD service type.
pub const MDNS_SERVICE_TYPE: &str = "_wheelsync._tcp.local.";
/// Application version string (crate version).
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
