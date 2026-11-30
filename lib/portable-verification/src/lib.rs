//! The pure verification point shared by every Runtime and by the wasm
//! validator: what an attempt verifies, the observations K needs, and the
//! receipt that states K's verdict.
//!
//! Nothing here starts, observes, stops or publishes a candidate, and nothing
//! reads the filesystem, network or clock. The native agent and the wasm step
//! API both call these functions, so a receipt is decided by one implementation
//! in both places.

#![forbid(unsafe_code)]

pub mod spec;
pub mod verification;
