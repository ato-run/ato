//! Process-to-process wire DTOs.
//!
//! Semantic protocol and port identities live in `ato-computation`. This
//! crate contains only transport shapes used across real process boundaries:
//! computation commands, runtime binding leases, network control, and
//! terminal/session presentation messages.

#![forbid(unsafe_code)]

pub mod binding_control;
pub mod binding_lease;
pub mod computation;
pub mod desktop_control;
pub mod error;
pub mod formation;
pub mod net;
/// The OCI component input selectors and service-group bounds. The vocabulary
/// lives in ato-portable-route so the portable profile validator and the launch
/// spec read the same rules.
pub use ato_portable_route::{oci_component_inputs, oci_service_group};
pub mod runtime_launch;
pub mod runtime_launch_v2;
pub mod runtime_launch_v3;
pub mod session_surface;
pub mod terminal_surface;

pub use error::{Result, WireError};
