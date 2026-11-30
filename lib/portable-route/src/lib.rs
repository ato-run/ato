//! Pure vocabulary of a declared portable route, shared by the portable
//! profile validators and the Adapters that execute the same declared shape.
//!
//! Nothing here reads the filesystem, network, process table or clock, so the
//! browser module, the CLI and admission checks all see one implementation.

#![forbid(unsafe_code)]

pub mod oci_component_inputs;
pub mod oci_service_group;
mod oci_user;
mod static_web;

pub use oci_user::OciUser;
pub use static_web::{InvalidRelativePath, media_type_for, validate_relative_path};
