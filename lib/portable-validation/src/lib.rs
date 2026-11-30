//! Pure, wasm-buildable validation for portable application bundles.
//!
//! The bundle closure, the declared route shape, the instance-snapshot binding
//! and the reference registry live here; the CLI, the hosted validator and the
//! browser module all run the same code. Nothing in this crate reads the
//! filesystem, network, process table or clock.

#![forbid(unsafe_code)]

mod application;
mod error;
pub mod oci_archive;
mod registry;
mod route;
pub mod snapshot;
mod tree;
mod validate;

pub use application::{
    ApplicationBindingV1, ApplicationSurfaceV1, ApplicationSurfaceV2, ApplicationV1, ApplicationV2,
};
pub use error::PortableApplicationError;
pub use registry::portable_reference_registry;
pub use route::{
    OPENAI_EMBEDDING_API_KEY_PROTOCOL, OPENAI_EMBEDDING_BASE_URL_PROTOCOL, PortableRealizationKind,
    ValidatedApplication, ValidatedApplicationSurface, ValidatedModelSet,
    ValidatedNativeDescriptor, ValidatedNativePort, ValidatedNativeTerminal,
    ValidatedPortableApplication, ValidatedScenario, application_binding_environment_name,
    binding_environment_name, portable_media_type, validate_application_bindings,
    validate_native_route, validate_route_profile, validated_model_sets, workspace_input,
};
pub use snapshot::{
    ASSET_ALIAS_URI_PREFIX, BROWSER_INSTANCE_STATE_PROTOCOL, DATA_JSON_PROTOCOL,
    INSTANCE_SNAPSHOT_SCHEMA, InstanceSnapshotAssetBindingV1, InstanceSnapshotAssetLocationV1,
    InstanceSnapshotAssetV1, InstanceSnapshotResourceV1, InstanceSnapshotSaveV1,
    InstanceSnapshotV1, MAX_FILESYSTEM_STATE_BYTES,
};
pub use tree::{PortableTreeEntryV1, PortableTreeV1};
pub use validate::{
    parse_ref, profile, sha256_ref, structured, validate_all_derivations, validate_bundle,
    validate_bundle_closure, validate_bundle_for_derivation, validate_bytes, validate_bytes_all,
    validate_bytes_for_derivation, validate_instance_snapshot_binding,
    validate_selected_derivation,
};

pub const APPLICATION_SCHEMA: &str = "ato.application/1";
pub const APPLICATION_V2_SCHEMA: &str = "ato.application/2";
pub const PORTABLE_TREE_SCHEMA: &str = "ato.portable-tree/1";
pub const PORTABLE_TREE_V2_SCHEMA: &str = "ato.portable-tree/2";
pub const OCI_PROTOCOL: &str = "ato.oci@1";
/// The one serving step protocol of a native desktop Derivation. Its facts
/// live in the step's `runtimes` map (see `ato_formation::native_desktop`); it
/// adds no field to `BoundStep`, so every earlier Derivation keeps its bytes.
pub const NATIVE_PROTOCOL: &str = ato_formation::native_desktop::NATIVE_PROTOCOL;
/// Largest artifact blob a native route may add to the bundle closure.
pub const MAX_NATIVE_ARTIFACT_BYTES: u64 = ato_formation::native_desktop::MAX_NATIVE_ARTIFACT_BYTES;
/// Logical ports one native serving step may expose.
pub const MAX_NATIVE_PORTS: usize = 8;

pub const PYTHON_RUNTIME: &str = "python";
pub const OCI_IMAGE_RUNTIME: &str = "oci.image";
pub const OCI_PLATFORM_RUNTIME: &str = "oci.platform";
pub const OCI_USER_RUNTIME: &str = "oci.user";
pub const OCI_MEMORY_BYTES_RUNTIME: &str = "oci.memory_bytes";
pub const OCI_CPU_MILLIS_RUNTIME: &str = "oci.cpu_limit_millis";
pub const OCI_PIDS_LIMIT_RUNTIME: &str = "oci.pids_limit";
/// Optional immutable executable override for OCI images whose configured
/// ENTRYPOINT is relative to the image working directory. The Runner owns the
/// override; workloads still receive no Docker control surface.
pub const OCI_ENTRYPOINT_RUNTIME: &str = "oci.entrypoint";
/// Optional read-only mount target for the materialized workspace. Omitting
/// this key preserves the original `/app` target and existing DerivationRefs.
pub const OCI_WORKSPACE_MOUNT_RUNTIME: &str = "oci.workspace_mount";
/// Optional container working directory for the single-container route, taken
/// from the verified image when it is not `/app`. Omitting this key preserves
/// the original `/app` working directory and existing DerivationRefs. It is
/// independent of the workspace mount target.
pub const OCI_WORKING_DIR_RUNTIME: &str = "oci.working_dir";
