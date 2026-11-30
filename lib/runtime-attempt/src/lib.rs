//! The Runtime's attempt: admission, a durable start record, execution of
//! one fixed Derivation, observation of the candidate over HTTP, and
//! verification against the frozen Contract with a receipt.
//!
//! Every entry that executes a Derivation — a local Formation, a Runtime
//! Network ticket, and (as they move here) the hosted job and a Run — uses
//! this crate for that. What it does NOT own: choosing which Derivation to
//! try, leases and fences, publication, and whether a verified candidate is
//! stopped or kept afterwards. Those stay with the caller.
//!
//! The verification point itself ([`verification`]) is also used by a
//! caller that observes a candidate it does not run — the Hosted `.capsule`
//! verifier — so K is decided and receipted the same way for both.
//!
//! Layer `runtime`: it may use the lower layers (lib, ipc, adapters,
//! materializers, objects) and is used by apps. It never depends on an app.

pub mod admission;
pub mod attempt;
pub mod browser_sandbox;
pub mod browser_verify;
pub mod build;
pub mod build_sandbox;
pub mod build_sandbox_exec;
mod cached_toolchain;
pub mod control;
pub mod data_plane;
pub mod durability;
pub mod ephemeral;
pub mod execution_facts;
pub mod executor;
pub mod exploration_realizer;
pub mod formation_realizer;
pub mod journal;
pub mod launch;
pub mod native_launch;
pub mod network_bridge;
#[cfg(unix)]
pub mod peer_broker;
pub mod plan;
pub mod realize;
pub mod resource_boundary;
pub mod retained;
pub mod scenario;
/// The attempt a Runtime makes: which K and which D, and the facts the
/// Contract's observations need. The value is pure; it lives in
/// ato-portable-verification so the wasm validator builds the same spec.
pub mod spec {
    pub use ato_portable_verification::spec::*;
}
pub mod startup;
pub mod state_bindings;
pub mod static_lane;
pub mod static_server;
pub mod text;
pub mod verification;

pub mod port_operations;
pub mod variables;
