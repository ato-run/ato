//! The Formation domain: pure, and deliberately so.
//!
//! Everything here takes bytes or a tree and returns a fact. Nothing here
//! opens a socket, spawns a process, installs a dependency or touches a
//! database — those belong to the worker (`apps/formation-worker`) and the
//! control plane. Keeping the domain pure is what makes a build plan testable
//! without a build.
//!
//! ## The shape of the pipeline
//!
//! ```text
//!   capsule.toml ──┐
//!                  ├─▶ AuthoringDraft ─▶ bind ─▶ BoundContract  (ContractRef)
//!   Preset      ───┘                          └▶ BoundDerivation (DerivationRef)
//!                                                      │
//!                                                      ▼  lower(D, I facts, Runtime binding)
//!                                        minimal ExecutionPlan
//!                                                      │
//!                                                      ▼  execute (worker)
//!                                                 candidate C'
//!                                                      │
//!                                                      ▼  verify
//!                                                   C' ⊨ K
//! ```
//!
//! A Capsule's identity is the canonical Contract. `ExecutionPlan` binds D to
//! physical machinery without copying its semantics or contributing to identity.
//! The old v1 intent/build-plan codecs remain only for historical compatibility.

pub mod authoring;
pub mod browser;
pub mod browser_scenario;
pub mod build_record;
pub mod capsule_toml;
#[cfg(feature = "planning")]
pub mod capsule_toml_v2;
pub mod containment;
#[cfg(feature = "planning")]
pub mod detect;
#[cfg(feature = "planning")]
pub mod execution;
pub mod exploration;
#[cfg(feature = "planning")]
pub mod failure;
#[cfg(feature = "planning")]
pub mod intent;
pub mod model_set;
pub mod native_desktop;
pub mod native_surface;
pub mod port_operations;
#[cfg(feature = "planning")]
pub mod preset;
pub mod process_binding;
#[cfg(feature = "planning")]
pub mod projection;
pub mod provider_budget;
pub mod receipt;
pub mod repository_evidence;
pub mod request;
pub mod requirements;
pub mod retained;
/// Which sealed runtimes execution may run. Not feature-gated: the portable
/// validator and the wasm receipt authority build without `planning`, and
/// they must reach the same policy as the attempt admission does.
pub mod runtime_policy;
pub mod scenario;
#[cfg(feature = "planning")]
pub mod source;
pub mod variables;
pub mod verify;
#[cfg(feature = "planning")]
pub mod workspace;

pub mod decision;
pub mod generation;
pub mod generation_context;
pub mod search;

pub mod proposal;

pub mod source_oci_plan;

pub mod functional_acceptance;

pub mod source_result;
