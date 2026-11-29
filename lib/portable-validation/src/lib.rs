//! Pure, wasm-buildable validation for portable application bundles.
//!
//! The OCI archive verifier lives here today; the rest of the pure validation
//! moves in next. Nothing in this crate reads the filesystem, network, process
//! table or clock, so the CLI, the hosted validator and the browser module can
//! run the same code.

#![forbid(unsafe_code)]

pub mod oci_archive;
