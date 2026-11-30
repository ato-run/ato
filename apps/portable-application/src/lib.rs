//! One Rust authority for the ato.portable-application/1 bundle profile.
//!
//! The CLI and hosted validator both call this crate. TypeScript transports
//! bytes and renders reports; it does not reinterpret Contract semantics.
//!
//! The pure format, closure and route-profile validation lives in
//! ato-portable-validation; this crate re-exports every moved item at its
//! historical path.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

#[cfg(test)]
use ato_computation::ContentRef;
use ato_formation::authoring::{
    AuthoringDraft, AuthoringProvenance, BOUND_CONTRACT_SCHEMA, BOUND_DERIVATION_SCHEMA,
    BROWSER_PROTOCOL, BindingContext, BoundContract, BoundDerivation, BoundInput, BoundPort,
    BoundRequirement, BoundStep, ClientAddressTransport, DerivationDraft, EffectClass,
    HTTP_CONTRACT_VERIFIER, HTTP_PROTOCOL, PROCESS_PROTOCOL, PortDraft, SCENARIO_CONTRACT_VERIFIER,
    STATE_FILESYSTEM_PROTOCOL, StateAccess, StepDraft, TCP_PROTOCOL, TLS_CONTRACT_VERIFIER,
    TlsStart, WORKSPACE_PROTOCOL, bind, validate_tls_server_name,
};
use ato_formation::capsule_toml::{CAPSULE_FILE_NAME, parse_capsule_toml};
use ato_formation::capsule_toml_v2::{
    PortableDerivationKindV2, parse_capsule_toml_v2, parse_capsule_toml_v2_derivation_candidate,
};
use ato_formation::scenario::{SCENARIO_SCHEMA, ScenarioV1};
use ato_materializer_static_web::validate_relative_path;
use ato_objects::{
    PORTABLE_APPLICATION_BUNDLE_VERSION, PORTABLE_APPLICATION_PROFILE, PortableApplicationBundle,
    PortableBundleIndex, PortableBundleObjectDescriptor, PortableBundleObjectKind,
    PortableBundlePayload, encode_portable_application_bundle,
};
#[cfg(test)]
use ato_objects::{PortableBundleError, decode_portable_application_bundle};
use base64::Engine;
use serde::Serialize;

pub mod dependency_transport;
pub mod hosted_export;
pub mod instance_snapshot;
pub mod local_instance;

pub(crate) mod native_desktop;
#[cfg(test)]
mod native_desktop_tests;
#[cfg(test)]
mod native_surface_tests;
#[cfg(test)]
mod native_terminal_authoring_tests;
#[cfg(test)]
mod native_terminal_tests;
/// The verifier is wasm-clean in ato-portable-validation; the historical
/// module path stays a re-export so every caller keeps its imports.
pub use ato_portable_validation::oci_archive;
pub mod portability_export;
pub mod portability_plan;
pub mod portable_run;
pub mod process_group;
pub mod source_oci;
pub mod state_continuity;
pub mod transformation;
pub mod validator_agent;

#[cfg(test)]
use ato_portable_validation::validated_model_sets;
pub use ato_portable_validation::{
    APPLICATION_SCHEMA, APPLICATION_V2_SCHEMA, ApplicationBindingV1, ApplicationSurfaceV1,
    ApplicationSurfaceV2, ApplicationV1, ApplicationV2, MAX_NATIVE_ARTIFACT_BYTES,
    MAX_NATIVE_PORTS, NATIVE_PROTOCOL, OCI_CPU_MILLIS_RUNTIME, OCI_ENTRYPOINT_RUNTIME,
    OCI_IMAGE_RUNTIME, OCI_MEMORY_BYTES_RUNTIME, OCI_PIDS_LIMIT_RUNTIME, OCI_PLATFORM_RUNTIME,
    OCI_PROTOCOL, OCI_USER_RUNTIME, OCI_WORKING_DIR_RUNTIME, OCI_WORKSPACE_MOUNT_RUNTIME,
    PORTABLE_TREE_SCHEMA, PORTABLE_TREE_V2_SCHEMA, PYTHON_RUNTIME, PortableApplicationError,
    PortableTreeEntryV1, PortableTreeV1,
};
/// The route-profile vocabulary and validators moved to ato-portable-validation;
/// these re-exports keep every historical path working.
pub use ato_portable_validation::{
    OPENAI_EMBEDDING_API_KEY_PROTOCOL, OPENAI_EMBEDDING_BASE_URL_PROTOCOL, PortableRealizationKind,
    ValidatedApplication, ValidatedApplicationSurface, ValidatedModelSet,
    ValidatedNativeDescriptor, ValidatedNativePort, ValidatedNativeTerminal,
    ValidatedPortableApplication, ValidatedScenario, application_binding_environment_name,
    binding_environment_name,
};
pub(crate) use ato_portable_validation::{
    parse_ref, portable_reference_registry, profile, structured,
};
pub(crate) use ato_portable_validation::{
    portable_media_type, validate_application_bindings, workspace_input,
};

/// The Run plan of a validated route: what its Run verifies and restores.
///
/// The route itself is pure and lives in `ato-portable-validation`; this trait
/// stays here because `AttemptSpec` is a runtime value; its one construction
/// lives in ato-portable-hosted so the native agent, the CLI and the wasm step
/// API make the same spec for the same route. Import it to call
/// `attempt_spec` on a validated route.
pub trait ValidatedPortableApplicationExt {
    /// What a Run of this validated route verifies: the bundle's own
    /// canonical K and D, the tree it runs from, and the Instance snapshot
    /// restored before it starts. Nothing is rebuilt or re-derived; a
    /// `.capsule` is not a source to form again.
    fn attempt_spec(
        &self,
        restored_snapshot_ref: Option<&str>,
    ) -> ato_runtime_attempt::spec::AttemptSpec<'_>;
}

impl ValidatedPortableApplicationExt for ValidatedPortableApplication {
    fn attempt_spec(
        &self,
        restored_snapshot_ref: Option<&str>,
    ) -> ato_runtime_attempt::spec::AttemptSpec<'_> {
        ato_portable_hosted::attempt_spec(self, restored_snapshot_ref)
    }
}

#[derive(Debug, Clone)]
pub struct PortableHttpRequirementSpec {
    pub id: String,
    /// Logical observation Port; omission retains the existing app.http target.
    pub port: Option<String>,
    pub path: String,
    pub status: u16,
    pub body_digest: Option<String>,
}

/// A TLS observation an authored source declares: a logical port, the host
/// name the presented certificate must cover, and how TLS starts there.
#[derive(Debug, Clone)]
pub struct PortableTlsRequirementSpec {
    pub id: String,
    pub port: String,
    pub server_name: String,
    pub start: TlsStart,
}

#[derive(Debug, Clone)]
pub struct PortableExecutionSpec {
    pub runtimes: BTreeMap<String, String>,
    pub argv: Vec<String>,
    pub cwd: String,
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct PortableFilesystemStateSpec {
    pub id: String,
    pub mount: String,
    /// `Some(false)` when the route locates the slot through
    /// `ATO_STATE_PATH_<ID>` instead of requiring a fixed mount. `None` keeps
    /// the fixed-mount declaration every existing bundle already has.
    pub mount_required: Option<bool>,
    /// The save format this route writes for the slot. `None` declares nothing,
    /// so the bound derivation keeps its previous bytes and saved data keeps
    /// restoring as it did.
    pub save: Option<ato_formation::authoring::StateSaveDeclaration>,
}

#[derive(Debug, Clone)]
pub struct PortableDynamicBundleSpec {
    pub title: String,
    pub surface_path: String,
    pub guest_port: u16,
    pub process: PortableExecutionSpec,
    pub oci: PortableExecutionSpec,
    pub filesystem_state: Option<PortableFilesystemStateSpec>,
    pub bindings: Vec<ApplicationBindingV1>,
    pub requirements: Vec<PortableHttpRequirementSpec>,
}

#[derive(Debug, Clone)]
pub struct PortableDynamicRouteSpec {
    pub realization: PortableRealizationKind,
    /// For an OCI service group, `runtimes` holds only the shared platform and
    /// the other fields are empty; each service carries its own execution.
    pub execution: PortableExecutionSpec,
    /// Zero for an OCI service group.
    pub guest_port: u16,
    /// `StaticWeb` only: the entry document inside the workspace tree.
    pub entry: Option<String>,
    /// `StaticWeb` only: whether an unknown path falls back to `entry`.
    pub spa_fallback: Option<bool>,
    /// `NativeDesktop` only: the artifact bytes and the declared platform.
    pub native: Option<PortableNativeRouteSpec>,
    pub services: Vec<PortableServiceRouteSpec>,
    /// Bound as the route's `requirements.host`. A placement condition the
    /// Runner that runs this route is admitted against; it grants nothing.
    pub host: Option<ato_formation::requirements::HostRequirement>,
    pub startup: Option<ato_formation::requirements::StartupRequirement>,
}

/// One native route as a bundle builder sees it: the exact artifact bytes plus
/// the facts the serving step will declare. The builder hashes the bytes, so a
/// caller cannot state a digest that does not match what it carries.
#[derive(Debug, Clone)]
pub struct PortableNativeRouteSpec {
    pub os: String,
    pub arch: String,
    pub entry: String,
    /// Source-relative path of a bundle-carried artifact. Used only to exclude
    /// the file from the workspace tree; it is never written into the bundle.
    pub artifact_path: Option<String>,
    /// The bytes of a bundle-carried artifact. Absent for a remote reference
    /// or a source build.
    pub artifact: Option<Vec<u8>>,
    pub format: Option<String>,
    pub signature: Option<String>,
    /// `executable` (default, omitted) or `bundle`.
    pub signature_target: Option<String>,
    /// The optional `ato.native.*` facts the route declared: a remote
    /// reference or a source build. Merged with the derived facts and
    /// validated as one descriptor.
    pub facts: BTreeMap<String, String>,
    /// The optional Terminal surface this route drives. A route that declares
    /// one opens no listening socket: its Port is the host-owned PTY and its
    /// observations are terminal exchanges.
    pub native_surface: Option<ato_formation::native_surface::NativeSurfaceAdapter>,
}

/// One `ato.contract.terminal@1` observation as the builder consumes it.
#[derive(Debug, Clone)]
pub struct PortableTerminalRequirementSpec {
    pub id: String,
    /// The logical Terminal Port the exchange runs on.
    pub port: String,
    /// The declared operation path this observation observes.
    pub operation: String,
    /// The digest the captured bytes must have, when the author pins one.
    pub body_digest: Option<String>,
}

/// One serving step of a service group (OCI or native process).
#[derive(Debug, Clone)]
pub struct PortableServiceRouteSpec {
    pub id: String,
    pub execution: PortableExecutionSpec,
    /// The Port named `app.http` serves the Surface.
    pub ports: Vec<PortableServicePortSpec>,
    pub state: Vec<String>,
    pub bindings: Vec<String>,
    /// Port ids of earlier services this service may connect to. Empty unless
    /// a native process service group declares the edge.
    pub connect: Vec<String>,
}

/// One Port a service serves, and how the Runner addresses its clients.
#[derive(Debug, Clone)]
pub struct PortableServicePortSpec {
    pub id: String,
    pub guest_port: u16,
    pub client_address_transport: Option<ClientAddressTransport>,
}

#[derive(Debug, Clone)]
pub struct PortableAuthoredBundleSpec {
    pub title: String,
    pub surface_path: String,
    pub routes: Vec<PortableDynamicRouteSpec>,
    pub filesystem_state: Option<PortableFilesystemStateSpec>,
    pub bindings: Vec<ApplicationBindingV1>,
    pub requirements: Vec<PortableHttpRequirementSpec>,
    /// `ato.contract.tls@1` observations: the certificate a port presents.
    pub tls_requirements: Vec<PortableTlsRequirementSpec>,
    /// `ato.contract.terminal@1` observations: a declared terminal exchange of
    /// the one Terminal native route.
    pub terminal_requirements: Vec<PortableTerminalRequirementSpec>,
    /// The logical Port the Application Surface names. `app.http` for every
    /// route that answers HTTP; a Terminal native route's own Port instead,
    /// because that is the surface its clients attach to.
    pub surface_port: String,
    pub effects: EffectClass,
    /// `(input id, manifest path in the source, canonical manifest)` consumed
    /// by every route. The manifest file is an input, not workspace content.
    pub model_sets: Vec<(String, String, ato_formation::model_set::ModelSetManifest)>,
    /// `ato.contract.scenario@1` inputs: the validated plan and its content
    /// address. The scenario file is an input, not workspace content.
    pub scenarios: Vec<PortableScenarioSpec>,
}

/// One scenario observation an authored source declares: the validated plan,
/// its content address and the Port it runs against.
#[derive(Debug, Clone)]
pub struct PortableScenarioSpec {
    pub id: String,
    pub port: String,
    /// Source-relative path of the scenario file, excluded from the workspace
    /// tree because the Contract pins it as an input.
    pub path: String,
    pub scenario: ScenarioV1,
    pub reference: String,
}

/// Every `(image, platform)` an OCI route runs: one for a single-container
/// route, one per service for a service group. Empty for other routes.
pub fn oci_images(route: &ValidatedPortableApplication) -> Vec<(String, String)> {
    if !matches!(
        route.realization,
        PortableRealizationKind::OciContainer | PortableRealizationKind::OciServiceGroup
    ) {
        return Vec::new();
    }
    let Some(platform) = route.derivation.runtimes.get(OCI_PLATFORM_RUNTIME) else {
        return Vec::new();
    };
    std::iter::once(&route.derivation.runtimes)
        .chain(route.derivation.steps.iter().map(|step| &step.runtimes))
        .filter_map(|runtimes| runtimes.get(OCI_IMAGE_RUNTIME))
        .map(|image| (image.clone(), platform.clone()))
        .collect()
}

/// Validate supplied Binding IDs and values before asking for any missing ones.
pub fn validate_supplied_application_bindings(
    application: &ValidatedApplication,
    supplied: &BTreeMap<String, String>,
) -> Result<(), PortableApplicationError> {
    let declared = application
        .bindings
        .iter()
        .map(|binding| binding.id.as_str())
        .collect::<BTreeSet<_>>();
    if let Some(unknown) = supplied.keys().find(|id| !declared.contains(id.as_str())) {
        return Err(profile(format!(
            "runtime supplied undeclared Binding `{unknown}`"
        )));
    }
    for (id, value) in supplied {
        if value.is_empty() || value.len() > 64 * 1024 || value.contains('\0') {
            return Err(profile(format!(
                "runtime Binding `{id}` has an invalid value"
            )));
        }
    }
    Ok(())
}

pub fn resolve_application_bindings(
    application: &ValidatedApplication,
    supplied: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, PortableApplicationError> {
    validate_supplied_application_bindings(application, supplied)?;
    let missing = application
        .bindings
        .iter()
        .filter(|binding| binding.required && !supplied.contains_key(&binding.id))
        .map(|binding| binding.id.as_str())
        .collect::<Vec<_>>();
    if !missing.is_empty() {
        return Err(profile(format!(
            "portable Application requires Bindings: {}",
            missing.join(", ")
        )));
    }
    let mut environment = BTreeMap::new();
    for binding in &application.bindings {
        let Some(value) = supplied.get(&binding.id) else {
            continue;
        };
        environment.insert(application_binding_environment_name(binding), value.clone());
    }
    Ok(environment)
}

pub use ato_runtime_attempt::static_server::{
    StaticApplicationAsset, StaticApplicationServer, StaticApplicationState,
};

/// Starting the loopback static realization of `ato run` from a validated
/// portable application: the route table comes from the verified tree, the
/// entry and SPA fallback from the static surface.
pub trait StaticApplicationServerExt: Sized {
    fn start(
        root: &Path,
        validated: &ValidatedPortableApplication,
    ) -> Result<Self, PortableApplicationError>;

    fn start_with_state(
        root: &Path,
        validated: &ValidatedPortableApplication,
        state: Option<StaticApplicationState>,
    ) -> Result<Self, PortableApplicationError>;
}

impl StaticApplicationServerExt for StaticApplicationServer {
    fn start(
        root: &Path,
        validated: &ValidatedPortableApplication,
    ) -> Result<Self, PortableApplicationError> {
        Self::start_with_state(root, validated, None)
    }

    fn start_with_state(
        root: &Path,
        validated: &ValidatedPortableApplication,
        state: Option<StaticApplicationState>,
    ) -> Result<Self, PortableApplicationError> {
        if validated.realization != PortableRealizationKind::StaticWeb {
            return Err(profile("static server requires a static-web derivation"));
        }
        verify_materialized_tree(validated, root)?;
        let routes = validated
            .tree
            .entries
            .iter()
            .map(|entry| {
                (
                    format!("/{}", entry.path),
                    (root.join(&entry.path), entry.media_type.clone()),
                )
            })
            .collect::<BTreeMap<_, _>>();
        let surface = &validated.application.surfaces[0];
        let entry = surface
            .entry
            .as_deref()
            .ok_or_else(|| profile("static surface omitted its entry"))?;
        let entry_route = format!("/{entry}");
        let spa_fallback = surface.spa_fallback.unwrap_or(false);
        Self::listen(routes, entry_route, spa_fallback, state).map_err(|source| {
            PortableApplicationError::Io {
                path: root.to_path_buf(),
                source,
            }
        })
    }
}

/// The transport digest of a byte string: "sha256:<lowercase hex>".
///
/// The one implementation is ato-portable-validation's, so the CLI, the native
/// agent and the wasm step API name transport equality identically. It is not
/// bundle identity.
pub fn bundle_sha256(bytes: &[u8]) -> String {
    ato_portable_validation::sha256_ref(bytes)
}

/// The validation dispatch (decode, closure, selected Derivation) lives in
/// ato-portable-validation so the native agent, the CLI and the wasm step API
/// run the same checks. Re-exported at the historical paths.
pub use ato_portable_validation::{
    validate_all_derivations, validate_bundle, validate_bundle_for_derivation, validate_bytes,
    validate_bytes_all, validate_bytes_for_derivation,
};

/// Deterministically forms a portable static application from the existing
/// `ato.capsule/1` authoring grammar. `capsule.toml` is authoring input, not a
/// runtime file, and is therefore not embedded in the artifact tree.
pub fn build_static_bundle(
    source_root: &Path,
    title: &str,
) -> Result<(Vec<u8>, PortableApplicationBundle), PortableApplicationError> {
    build_static_bundle_with_schema(source_root, title, PORTABLE_TREE_SCHEMA)
}

/// Static packer with an explicit tree schema. ato.portable-tree/2 allows
/// arbitrary binary media (audio, fonts), which the v1 tree rejects.
pub fn build_static_bundle_with_schema(
    source_root: &Path,
    title: &str,
    tree_schema: &str,
) -> Result<(Vec<u8>, PortableApplicationBundle), PortableApplicationError> {
    let draft = read_authoring_draft(source_root)?;
    build_static_bundle_with_draft(source_root, title, tree_schema, draft)
}

/// Static packer that binds an already-formed authoring draft instead of
/// reading `capsule.toml` from the source root.
///
/// This is the same compiler as [`build_static_bundle_with_schema`]: a draft
/// is authoring input whichever frontend produced it, and a Preset is only a
/// synthesizer of that same pair (see `ato_formation::preset`). A source with
/// no manifest, such as a single HTML file or a folder of static files, can
/// therefore be packed without hand-writing a `capsule.toml` that only
/// restates the preset.
pub fn build_static_bundle_with_draft(
    source_root: &Path,
    title: &str,
    tree_schema: &str,
    draft: AuthoringDraft,
) -> Result<(Vec<u8>, PortableApplicationBundle), PortableApplicationError> {
    if title.trim().is_empty() {
        return Err(profile("application title must not be empty"));
    }
    let (mut objects, tree_ref) = build_portable_tree_with_schema(source_root, tree_schema, &[])?;
    let (contract, derivation) = bind(
        &draft,
        &BindingContext {
            source_closure_ref: &tree_ref,
        },
    )
    .map_err(|error| PortableApplicationError::Binding(error.to_string()))?;

    if derivation.steps.len() != 1 || derivation.ports.len() != 1 {
        return Err(profile(
            "the initial profile requires one browser step and one port",
        ));
    }
    let step = &derivation.steps[0];
    let port = &derivation.ports[0];
    let application = ApplicationV1 {
        schema: APPLICATION_SCHEMA.to_owned(),
        title: title.to_owned(),
        surfaces: vec![ApplicationSurfaceV1 {
            id: "main".to_owned(),
            port: port.id.clone(),
            artifact_ref: tree_ref.clone(),
            entry: step.entry.clone().unwrap_or_default(),
            spa_fallback: step.spa_fallback.unwrap_or(false),
        }],
    };
    let contract_ref = add_structured(&mut objects, &contract, BOUND_CONTRACT_SCHEMA)?;
    let derivation_ref = add_structured(&mut objects, &derivation, BOUND_DERIVATION_SCHEMA)?;
    let application_ref = add_structured(&mut objects, &application, APPLICATION_SCHEMA)?;

    let bundle = finish_bundle(
        objects,
        contract_ref,
        application_ref,
        vec![derivation_ref],
        BundleShape::v3(),
    );
    validate_bundle(&bundle)?;
    let bytes = encode_portable_application_bundle(&bundle)?;
    Ok((bytes, bundle))
}

/// Build one canonical bundle containing two explicitly selectable routes for
/// the same Contract: browser/static delivery and a pinned Python process.
pub fn build_multi_derivation_bundle(
    source_root: &Path,
    title: &str,
) -> Result<(Vec<u8>, PortableApplicationBundle), PortableApplicationError> {
    if title.trim().is_empty() {
        return Err(profile("application title must not be empty"));
    }
    let process_draft = read_authoring_draft(source_root)?;
    let (mut objects, tree_ref) = build_portable_tree(source_root)?;
    let (contract, process_derivation) = bind(
        &process_draft,
        &BindingContext {
            source_closure_ref: &tree_ref,
        },
    )
    .map_err(|error| PortableApplicationError::Binding(error.to_string()))?;

    let input = process_draft
        .derivation
        .inputs
        .first()
        .cloned()
        .ok_or_else(|| profile("multi-derivation fixture requires one workspace input"))?;
    let process_port = process_draft
        .derivation
        .ports
        .first()
        .cloned()
        .ok_or_else(|| profile("multi-derivation fixture requires one HTTP port"))?;
    let static_step_id = "static-site".to_owned();
    let static_draft = AuthoringDraft {
        contract: process_draft.contract.clone(),
        derivation: DerivationDraft {
            native_surface: None,
            runtime_port_operations: vec![],
            variable_bindings: vec![],
            requirements: Default::default(),
            inputs: vec![input.clone()],
            runtimes: Vec::new(),
            platforms: Vec::new(),
            steps: vec![StepDraft {
                id: static_step_id.clone(),
                protocol: BROWSER_PROTOCOL.to_owned(),
                op: "serve".to_owned(),
                argv: Vec::new(),
                cwd: String::new(),
                env: BTreeMap::new(),
                source: Some(input.id.clone()),
                root: None,
                entry: Some("index.html".to_owned()),
                spa_fallback: Some(false),
                network: Default::default(),
            }],
            ports: vec![PortDraft {
                id: process_port.id.clone(),
                protocol: process_port.protocol.clone(),
                from: static_step_id,
                guest_port: None,
                client_address_transport: None,
            }],
            state: Vec::new(),
            workspace_build: None,
            workspace_compiler: None,
            source_oci: None,
            effects: EffectClass::Pure,
        },
        provenance: AuthoringProvenance::Authored,
    };
    let (static_contract, static_derivation) = bind(
        &static_draft,
        &BindingContext {
            source_closure_ref: &tree_ref,
        },
    )
    .map_err(|error| PortableApplicationError::Binding(error.to_string()))?;
    if contract != static_contract {
        return Err(profile(
            "static and process derivations did not bind to the same Contract",
        ));
    }

    let application = ApplicationV1 {
        schema: APPLICATION_SCHEMA.to_owned(),
        title: title.to_owned(),
        surfaces: vec![ApplicationSurfaceV1 {
            id: "main".to_owned(),
            port: process_port.id,
            artifact_ref: tree_ref,
            entry: "index.html".to_owned(),
            spa_fallback: false,
        }],
    };
    let contract_ref = add_structured(&mut objects, &contract, BOUND_CONTRACT_SCHEMA)?;
    let static_ref = add_structured(&mut objects, &static_derivation, BOUND_DERIVATION_SCHEMA)?;
    let process_ref = add_structured(&mut objects, &process_derivation, BOUND_DERIVATION_SCHEMA)?;
    if static_ref == process_ref {
        return Err(profile("the two derivations have the same identity"));
    }
    let application_ref = add_structured(&mut objects, &application, APPLICATION_SCHEMA)?;
    let bundle = finish_bundle(
        objects,
        contract_ref,
        application_ref,
        vec![static_ref, process_ref],
        BundleShape::v3(),
    );
    let validated = validate_all_derivations(&bundle)?;
    if validated
        .iter()
        .map(|route| route.realization)
        .collect::<BTreeSet<_>>()
        != [
            PortableRealizationKind::StaticWeb,
            PortableRealizationKind::LocalProcess,
        ]
        .into_iter()
        .collect()
    {
        return Err(profile(
            "multi-derivation bundle must contain one static and one process route",
        ));
    }
    let bytes = encode_portable_application_bundle(&bundle)?;
    Ok((bytes, bundle))
}

/// Build one application with two explicit execution routes over one logical
/// HTTP Contract. The builder knows no OSS name: Datasette is a sample of this
/// generic process/OCI profile, not a Core special case.
pub fn build_dynamic_process_oci_bundle(
    source_root: &Path,
    spec: &PortableDynamicBundleSpec,
) -> Result<(Vec<u8>, PortableApplicationBundle), PortableApplicationError> {
    build_dynamic_routes_bundle(
        source_root,
        &PortableAuthoredBundleSpec {
            title: spec.title.clone(),
            surface_path: spec.surface_path.clone(),
            routes: vec![
                PortableDynamicRouteSpec {
                    realization: PortableRealizationKind::LocalProcess,
                    execution: spec.process.clone(),
                    guest_port: spec.guest_port,
                    entry: None,
                    spa_fallback: None,
                    native: None,
                    services: Vec::new(),
                    host: None,
                    startup: None,
                },
                PortableDynamicRouteSpec {
                    realization: PortableRealizationKind::OciContainer,
                    execution: spec.oci.clone(),
                    guest_port: spec.guest_port,
                    entry: None,
                    spa_fallback: None,
                    native: None,
                    services: Vec::new(),
                    host: None,
                    startup: None,
                },
            ],
            filesystem_state: spec.filesystem_state.clone(),
            bindings: spec.bindings.clone(),
            requirements: spec.requirements.clone(),
            tls_requirements: Vec::new(),
            terminal_requirements: Vec::new(),
            surface_port: "app.http".to_owned(),
            effects: EffectClass::Pure,
            model_sets: Vec::new(),
            scenarios: Vec::new(),
        },
    )
}

/// Compile the supported `ato.capsule/2` v0 subset into the same canonical
/// Contract/Application/Derivation objects used by fixture builders. The TOML
/// bytes and author-facing route labels are deliberately not bundled or
/// digested.
///
/// `ato pack` and every normal authoring path require the manifest to declare
/// its `[contract]`; the Contract is derived here and is the bundle root.
pub fn build_authored_bundle_v2(
    source_root: &Path,
) -> Result<(Vec<u8>, PortableApplicationBundle), PortableApplicationError> {
    let spec = authored_bundle_spec_v2(source_root, true)?;
    build_dynamic_routes_bundle(source_root, &spec)
}

/// Parse a new source as a derivation candidate for Contract-preserving
/// transformation: `[contract]` is optional here and is never used to mint K.
///
/// This is the only caller of the optional-contract parse mode. The resulting
/// spec is handed to `build_derivation_candidate_bundle`, which writes the
/// FROZEN Contract as the bundle root.
pub(crate) fn authored_derivation_candidate_spec(
    source_root: &Path,
) -> Result<PortableAuthoredBundleSpec, PortableApplicationError> {
    authored_bundle_spec_v2(source_root, false)
}

/// The Contract a source would derive on its own, used to build a normal pack
/// and to compare a candidate manifest's DECLARED contract to the frozen one.
/// In the transformation path it never becomes the bundle root.
pub(crate) fn contract_from_spec(
    spec: &PortableAuthoredBundleSpec,
) -> Result<BoundContract, PortableApplicationError> {
    let mut bound = spec
        .requirements
        .iter()
        .map(|requirement| BoundRequirement {
            id: requirement.id.clone(),
            verifier: HTTP_CONTRACT_VERIFIER.to_owned(),
            port: Some(
                requirement
                    .port
                    .clone()
                    .unwrap_or_else(|| "app.http".to_owned()),
            ),
            method: Some("GET".to_owned()),
            path: Some(requirement.path.clone()),
            status: Some(requirement.status),
            body_digest: requirement.body_digest.clone(),
            input: None,
            digest: None,

            server_name: None,
            start: None,
        })
        .collect::<Vec<_>>();
    // A Terminal observation states the operation path, the Terminal Port and
    // the optional digest of the captured bytes. It adds no transport: the
    // bytes come from the existing terminal_exchange operation.
    bound.extend(
        spec.terminal_requirements
            .iter()
            .map(|requirement| BoundRequirement {
                id: requirement.id.clone(),
                verifier: ato_formation::authoring::TERMINAL_CONTRACT_VERIFIER.to_owned(),
                port: Some(requirement.port.clone()),
                method: None,
                path: Some(requirement.operation.clone()),
                status: None,
                body_digest: requirement.body_digest.clone(),
                input: None,
                digest: None,
                server_name: None,
                start: None,
            }),
    );
    bound.extend(spec.scenarios.iter().map(|input| BoundRequirement {
        id: input.id.clone(),
        verifier: SCENARIO_CONTRACT_VERIFIER.to_owned(),
        port: Some(input.port.clone()),
        method: None,
        path: None,
        status: None,
        body_digest: None,
        input: None,
        digest: Some(input.reference.clone()),
        server_name: None,
        start: None,
    }));
    for requirement in &spec.tls_requirements {
        validate_tls_server_name(&requirement.server_name)
            .map_err(|detail| profile(format!("TLS requirement server_name: {detail}")))?;
        bound.push(BoundRequirement {
            id: requirement.id.clone(),
            verifier: TLS_CONTRACT_VERIFIER.to_owned(),
            port: Some(requirement.port.clone()),
            method: None,
            path: None,
            status: None,
            body_digest: None,
            input: None,
            digest: None,
            server_name: Some(requirement.server_name.clone()),
            start: Some(requirement.start),
        });
    }
    bound.sort_by(|left, right| left.id.cmp(&right.id));
    if bound.windows(2).any(|pair| pair[0].id == pair[1].id) {
        return Err(profile(
            "dynamic Contract contains duplicate observation ids",
        ));
    }
    Ok(BoundContract {
        schema: BOUND_CONTRACT_SCHEMA.to_owned(),
        requirements: bound,
    })
}

/// The Port a Terminal native route serves its surface on, when the authored
/// routes declare one.
///
/// A Terminal native route is the only route of its Application: it opens no
/// listening socket, so it cannot share one Surface with an HTTP route.
fn routes_terminal_port(routes: &[PortableDynamicRouteSpec]) -> Option<String> {
    routes
        .iter()
        .filter_map(|route| route.native.as_ref())
        .find_map(|native| native.native_surface.as_ref())
        .map(|surface| surface.surface.port().to_owned())
}

fn authored_bundle_spec_v2(
    source_root: &Path,
    contract_required: bool,
) -> Result<PortableAuthoredBundleSpec, PortableApplicationError> {
    let text = read(source_root.join(CAPSULE_FILE_NAME))?;
    let text = std::str::from_utf8(&text)
        .map_err(|error| profile(format!("capsule.toml is not UTF-8: {error}")))?;
    let draft = if contract_required {
        parse_capsule_toml_v2(text)
    } else {
        parse_capsule_toml_v2_derivation_candidate(text)
    }
    .map_err(|error| PortableApplicationError::CapsuleToml(error.to_string()))?;
    let scenarios = draft
        .scenarios
        .iter()
        .map(|input| {
            let bytes = read(source_root.join(&input.scenario_path))?;
            let scenario = ScenarioV1::parse_json(&bytes).map_err(|error| {
                profile(format!(
                    "scenario {} is invalid: {error}",
                    input.scenario_path
                ))
            })?;
            let reference = scenario.scenario_ref().map_err(|error| {
                profile(format!(
                    "scenario {} is invalid: {error}",
                    input.scenario_path
                ))
            })?;
            Ok(PortableScenarioSpec {
                id: input.id.clone(),
                port: input.port.clone(),
                path: input.scenario_path.clone(),
                scenario,
                reference,
            })
        })
        .collect::<Result<Vec<_>, PortableApplicationError>>()?;
    let routes = draft
        .derivations
        .into_iter()
        .map(|derivation| {
            let native = match derivation.native {
                None => None,
                Some(native) => {
                    // A bundle-carried artifact is read once, here, and becomes
                    // a payload blob of the bundle. It is never fetched at run
                    // time and never part of the workspace tree: the file path
                    // is authoring metadata, and the digest is the declaration.
                    // A remote reference or a source build names no bytes here.
                    let bytes = match &native.artifact_path {
                        None => None,
                        Some(path) => {
                            let bytes = read(source_root.join(path))?;
                            if bytes.is_empty() {
                                return Err(profile(format!("native artifact {path} is empty")));
                            }
                            Some(bytes)
                        }
                    };
                    Some(PortableNativeRouteSpec {
                        os: native.os,
                        arch: native.arch,
                        entry: native.entry,
                        artifact_path: native.artifact_path,
                        artifact: bytes,
                        format: native.format,
                        signature: native.signature,
                        signature_target: native.signature_target,
                        facts: native.facts,
                        native_surface: native.native_surface,
                    })
                }
            };
            Ok(PortableDynamicRouteSpec {
                realization: match derivation.kind {
                    PortableDerivationKindV2::Process => PortableRealizationKind::LocalProcess,
                    PortableDerivationKindV2::Oci => PortableRealizationKind::OciContainer,
                    PortableDerivationKindV2::OciServiceGroup => {
                        PortableRealizationKind::OciServiceGroup
                    }
                    PortableDerivationKindV2::ProcessServiceGroup => {
                        PortableRealizationKind::ProcessServiceGroup
                    }
                    PortableDerivationKindV2::StaticWeb => PortableRealizationKind::StaticWeb,
                    PortableDerivationKindV2::Native => PortableRealizationKind::NativeDesktop,
                },
                execution: PortableExecutionSpec {
                    runtimes: derivation.runtimes,
                    argv: derivation.argv,
                    cwd: derivation.cwd,
                    env: derivation.env,
                },
                guest_port: derivation.guest_port,
                entry: derivation.entry,
                spa_fallback: Some(derivation.spa_fallback),
                native,
                services: derivation
                    .services
                    .into_iter()
                    .map(|service| PortableServiceRouteSpec {
                        id: service.id,
                        execution: PortableExecutionSpec {
                            runtimes: service.runtimes,
                            argv: service.argv,
                            cwd: service.cwd,
                            env: service.env,
                        },
                        ports: service
                            .ports
                            .into_iter()
                            .map(|port| PortableServicePortSpec {
                                id: port.id,
                                guest_port: port.guest_port,
                                client_address_transport: port.client_address_transport,
                            })
                            .collect(),
                        state: service.state,
                        bindings: service.bindings,
                        connect: service.connect,
                    })
                    .collect(),
                host: derivation.host,
                startup: derivation.startup,
            })
        })
        .collect::<Result<Vec<_>, PortableApplicationError>>()?;
    // A Terminal native route's clients attach to its own Port; every other
    // route serves `app.http`.
    let surface_port = routes_terminal_port(&routes).unwrap_or_else(|| "app.http".to_owned());
    Ok(PortableAuthoredBundleSpec {
        title: draft.title,
        surface_path: draft.surface_path,
        routes,
        // The v2 grammar allows at most one filesystem state slot, so the save
        // declaration it carries is unambiguous.
        filesystem_state: draft
            .state
            .into_iter()
            .next()
            .map(|state| PortableFilesystemStateSpec {
                id: state.id,
                mount: state.mount,
                mount_required: state.mount_required,
                save: state.save,
            }),
        bindings: draft
            .bindings
            .into_iter()
            .map(|binding| ApplicationBindingV1 {
                id: binding.id,
                protocol: binding.protocol,
                required: binding.required,
            })
            .collect(),
        requirements: draft
            .observations
            .into_iter()
            .map(|observation| PortableHttpRequirementSpec {
                id: observation.id,
                port: Some(observation.port),
                path: observation.path,
                status: observation.status,
                body_digest: observation.body_digest,
            })
            .collect(),
        tls_requirements: draft
            .tls_observations
            .into_iter()
            .map(|observation| PortableTlsRequirementSpec {
                id: observation.id,
                port: observation.port,
                server_name: observation.server_name,
                start: observation.start,
            })
            .collect(),
        terminal_requirements: draft
            .terminal_observations
            .into_iter()
            .map(|observation| PortableTerminalRequirementSpec {
                id: observation.id,
                port: observation.port,
                operation: observation.operation,
                body_digest: observation.body_digest,
            })
            .collect(),
        surface_port,
        effects: draft.effects,
        model_sets: draft
            .model_sets
            .iter()
            .map(|input| {
                let bytes = read(source_root.join(&input.manifest_path))?;
                let (manifest, digest) =
                    ato_formation::model_set::ModelSetManifest::from_canonical_bytes(&bytes)
                        .map_err(|e| {
                            profile(format!(
                                "Model Set manifest {} is invalid: {e}",
                                input.manifest_path
                            ))
                        })?;
                if digest != input.content_ref {
                    return Err(profile(format!(
                        "Model Set manifest {} is {digest}, not the pinned {}",
                        input.manifest_path, input.content_ref
                    )));
                }
                Ok((input.id.clone(), input.manifest_path.clone(), manifest))
            })
            .collect::<Result<_, PortableApplicationError>>()?,
        scenarios,
    })
}

/// Compile one `ato.capsule/1` route that declares a native `native_surface`
/// into the canonical wire v3 bundle the hosted validator imports.
///
/// The manifest is authoring input and is never embedded in the artifact tree.
/// Only an OCI derivation is realized through the `runtime_launch` lease that
/// owns a native Adapter, so nothing else is emitted; binding has already
/// refused every other shape.
pub fn build_native_terminal_bundle(
    source_root: &Path,
    manifest: &Path,
    title: &str,
) -> Result<(Vec<u8>, PortableApplicationBundle), PortableApplicationError> {
    build_native_bundle_inner(source_root, manifest, title, true)
}

/// Compile a declared Terminal or Pixel Surface into a portable bundle.
pub fn build_native_bundle(
    source_root: &Path,
    manifest: &Path,
    title: &str,
) -> Result<(Vec<u8>, PortableApplicationBundle), PortableApplicationError> {
    build_native_bundle_inner(source_root, manifest, title, false)
}

fn build_native_bundle_inner(
    source_root: &Path,
    manifest: &Path,
    title: &str,
    terminal_only: bool,
) -> Result<(Vec<u8>, PortableApplicationBundle), PortableApplicationError> {
    if title.trim().is_empty() {
        return Err(profile("application title must not be empty"));
    }
    let text = read(manifest.to_path_buf())?;
    let text = std::str::from_utf8(&text)
        .map_err(|error| profile(format!("capsule.toml is not UTF-8: {error}")))?;
    let draft = parse_capsule_toml(text)
        .map_err(|error| PortableApplicationError::CapsuleToml(error.to_string()))?;
    let native =
        draft.derivation.native_surface.clone().ok_or_else(|| {
            profile("native bundle requires a [derive.native_surface] declaration")
        })?;
    if terminal_only && native.surface.kind() != "terminal" {
        return Err(profile(
            "this bundle profile carries one declared Terminal native Surface",
        ));
    }
    let excluded = manifest
        .strip_prefix(source_root)
        .ok()
        .and_then(|path| path.to_str())
        .map(|path| vec![path.replace(std::path::MAIN_SEPARATOR, "/")])
        .unwrap_or_default();
    let (mut objects, tree_ref) =
        build_portable_tree_with_schema(source_root, PORTABLE_TREE_V2_SCHEMA, &excluded)?;
    let (contract, derivation) = bind(
        &draft,
        &BindingContext {
            source_closure_ref: &tree_ref,
        },
    )
    .map_err(|error| PortableApplicationError::Binding(error.to_string()))?;
    let application = ApplicationV2 {
        schema: APPLICATION_V2_SCHEMA.to_owned(),
        title: title.to_owned(),
        surfaces: vec![ApplicationSurfaceV2 {
            id: "main".to_owned(),
            port: native.surface.port().to_owned(),
            path: "/".to_owned(),
        }],
        bindings: Vec::new(),
    };
    let contract_ref = add_structured(&mut objects, &contract, BOUND_CONTRACT_SCHEMA)?;
    let derivation_ref = add_structured(&mut objects, &derivation, BOUND_DERIVATION_SCHEMA)?;
    let application_ref = add_structured(&mut objects, &application, APPLICATION_V2_SCHEMA)?;
    let bundle = finish_bundle(
        objects,
        contract_ref,
        application_ref,
        vec![derivation_ref],
        BundleShape::v3(),
    );
    validate_bundle(&bundle)?;
    let bytes = encode_portable_application_bundle(&bundle)?;
    Ok((bytes, bundle))
}

/// The build-phase network a native **source** route needs.
///
/// The route kind itself determines this: a source route's build only reaches
/// the pinned crate and source hosts this build defines, and there is no
/// authored alternative. The profile validator still refuses any other
/// host/port, and a bundle that does not declare the build phase at all is
/// refused; the builder therefore states the one legitimate set instead of
/// asking every manifest to repeat a constant it cannot vary.
fn native_build_network(
    route: &PortableDynamicRouteSpec,
) -> Vec<ato_formation::requirements::NetworkRequirement> {
    native_build_network_for(route.native.as_ref())
}

fn native_build_network_for(
    native: Option<&PortableNativeRouteSpec>,
) -> Vec<ato_formation::requirements::NetworkRequirement> {
    let is_source_route = native.is_some_and(|native| {
        native
            .facts
            .contains_key(ato_formation::native_desktop::NATIVE_SOURCE_URL_RUNTIME)
    });
    if !is_source_route {
        return Vec::new();
    }
    // Requirements are compared in canonical form, so the host list is sorted
    // by (host, port) rather than by the constant's declaration order.
    let mut network: Vec<ato_formation::requirements::NetworkRequirement> =
        ato_formation::native_desktop::NATIVE_BUILD_EGRESS_HOSTS
            .iter()
            .map(|host| ato_formation::requirements::NetworkRequirement {
                phase: ato_formation::requirements::ExecutionPhase::Build,
                host: (*host).to_owned(),
                port: 443,
            })
            .collect();
    network.sort_by(|left, right| {
        left.host
            .cmp(&right.host)
            .then_with(|| left.port.cmp(&right.port))
    });
    network
}

pub fn build_dynamic_routes_bundle(
    source_root: &Path,
    spec: &PortableAuthoredBundleSpec,
) -> Result<(Vec<u8>, PortableApplicationBundle), PortableApplicationError> {
    build_routes_bundle(source_root, spec, None)
}

/// Build a candidate bundle whose Contract IS the frozen one.
///
/// The Contract object written into the bundle is the frozen canonical body,
/// never one derived from the new source. The new source contributes only
/// application/input/derivation objects, and each Derivation must declare the
/// Ports/inputs the frozen Contract names.
pub(crate) fn build_derivation_candidate_bundle(
    source_root: &Path,
    spec: &PortableAuthoredBundleSpec,
    frozen_contract: &BoundContract,
    frozen_bundle: &PortableApplicationBundle,
) -> Result<(Vec<u8>, PortableApplicationBundle), PortableApplicationError> {
    build_routes_bundle(source_root, spec, Some((frozen_contract, frozen_bundle)))
}

fn build_routes_bundle(
    source_root: &Path,
    spec: &PortableAuthoredBundleSpec,
    frozen: Option<(&BoundContract, &PortableApplicationBundle)>,
) -> Result<(Vec<u8>, PortableApplicationBundle), PortableApplicationError> {
    let frozen_contract = frozen.map(|(contract, _)| contract);
    if spec.title.trim().is_empty()
        || (frozen_contract.is_none()
            && spec.requirements.is_empty()
            && spec.scenarios.is_empty()
            && spec.terminal_requirements.is_empty())
    {
        return Err(profile(
            "dynamic application requires a title and at least one observation",
        ));
    }
    if spec.routes.is_empty() || spec.routes.len() > 16 {
        return Err(profile(
            "dynamic application requires between one and sixteen routes",
        ));
    }
    // A Terminal native route opens no listening socket, so it cannot share the
    // Application's one Surface with a route that answers HTTP. Several terminal
    // Routes may coexist when they realize one Contract; they own the same
    // Surface and declare the same exchanges.
    let terminal_routes = spec
        .routes
        .iter()
        .filter(|route| {
            route
                .native
                .as_ref()
                .is_some_and(|native| native.native_surface.is_some())
        })
        .count();
    if terminal_routes != 0 && terminal_routes != spec.routes.len() {
        return Err(profile(
            "a terminal native route shares its Application Surface with terminal routes only",
        ));
    }
    let mut excluded: Vec<String> = spec
        .model_sets
        .iter()
        .map(|(_, path, _)| path.clone())
        .collect();
    // The scenario files are inputs the Contract pins, not workspace content.
    // A candidate manifest that omits `[contract]` names no scenario file; any
    // scenario file it carries is ordinary source content.
    excluded.extend(spec.scenarios.iter().map(|input| input.path.clone()));
    // A native artifact is a bundle payload, not workspace content: its file
    // path is authoring metadata and the verified blob is what a Run reads.
    excluded.extend(
        spec.routes
            .iter()
            .filter_map(|route| route.native.as_ref())
            .filter_map(|native| native.artifact_path.clone()),
    );
    let (mut objects, tree_ref) =
        build_portable_tree_with_schema(source_root, PORTABLE_TREE_V2_SCHEMA, &excluded)?;
    let input = BoundInput {
        id: "workspace".to_owned(),
        protocol: WORKSPACE_PROTOCOL.to_owned(),
        content_ref: tree_ref.clone(),
    };
    let mut route_inputs = vec![input.clone()];
    for (id, _, manifest) in &spec.model_sets {
        let reference = add_structured(
            &mut objects,
            manifest,
            ato_formation::model_set::MODEL_SET_SCHEMA,
        )?;
        if Some(reference.as_str()) != manifest.reference().ok().as_deref() {
            return Err(profile("a Model Set manifest must be canonical"));
        }
        route_inputs.push(BoundInput {
            id: id.clone(),
            protocol: ato_formation::model_set::MODEL_SET_PROTOCOL.to_owned(),
            content_ref: reference,
        });
    }
    // Scenario objects are part of the Contract closure. A normal pack carries
    // the plans the source declared. A transformation candidate carries the
    // frozen K's plans read from the frozen bundle: the new source cannot
    // replace what the Contract pins.
    match frozen {
        Some((frozen_contract, frozen_bundle)) => {
            let frozen_digests = frozen_contract
                .requirements
                .iter()
                .filter(|requirement| requirement.verifier == SCENARIO_CONTRACT_VERIFIER)
                .filter_map(|requirement| requirement.digest.as_deref())
                .collect::<BTreeSet<_>>();
            for input in &spec.scenarios {
                if !frozen_digests.contains(input.reference.as_str()) {
                    return Err(PortableApplicationError::Transformation {
                        code: crate::transformation::CANDIDATE_CONTRACT_MISMATCH,
                        detail: format!(
                            "the candidate manifest declares scenario {}, which the frozen \
                             Contract does not pin",
                            input.reference
                        ),
                    });
                }
            }
            let mut added = BTreeSet::new();
            for requirement in frozen_contract
                .requirements
                .iter()
                .filter(|requirement| requirement.verifier == SCENARIO_CONTRACT_VERIFIER)
            {
                let digest = requirement
                    .digest
                    .as_deref()
                    .ok_or_else(|| profile("frozen scenario requirement omitted its digest"))?;
                if !added.insert(digest.to_owned()) {
                    continue;
                }
                let reference = parse_ref(digest, "frozen scenario reference")?;
                let bytes = frozen_bundle.payload_bytes(&reference)?;
                let (scenario, computed) = ScenarioV1::from_canonical_bytes(&bytes)
                    .map_err(|error| profile(format!("frozen scenario is invalid: {error}")))?;
                if computed != digest {
                    return Err(profile(
                        "frozen scenario object does not match its reference",
                    ));
                }
                let stored = add_structured(&mut objects, &scenario, SCENARIO_SCHEMA)?;
                if stored != digest {
                    return Err(profile("frozen scenario object is not canonical"));
                }
            }
        }
        None => {
            for input in &spec.scenarios {
                let stored = add_structured(&mut objects, &input.scenario, SCENARIO_SCHEMA)?;
                if stored != input.reference {
                    return Err(profile("scenario object is not canonical"));
                }
            }
        }
    }
    route_inputs.sort_by(|a, b| a.id.cmp(&b.id));
    let contract = match frozen_contract {
        // The frozen K is carried as data: this builder neither re-derives nor
        // edits it. Its canonical bytes are checked against its own ref below.
        Some(contract) => contract.clone(),
        None => contract_from_spec(spec)?,
    };
    validate_application_bindings(&spec.bindings)?;
    // One Application object serves every route of the bundle. A static route
    // can only be described by `ato.application/1` (its surface names a file
    // tree entry), while a logical-port route is described by
    // `ato.application/2`. A bundle that declares both therefore uses the v1
    // object, which also validates for a logical-port route whose artifact is
    // the workspace tree. A route set without a static route keeps the v2
    // object every existing authored bundle already has.
    let static_route = spec
        .routes
        .iter()
        .find(|route| route.realization == PortableRealizationKind::StaticWeb);
    let application_ref = match static_route {
        Some(route) => {
            let application = ApplicationV1 {
                schema: APPLICATION_SCHEMA.to_owned(),
                title: spec.title.clone(),
                surfaces: vec![ApplicationSurfaceV1 {
                    id: "main".to_owned(),
                    port: "app.http".to_owned(),
                    artifact_ref: tree_ref,
                    entry: route
                        .entry
                        .clone()
                        .ok_or_else(|| profile("a static-web route declares its entry document"))?,
                    spa_fallback: route.spa_fallback.unwrap_or(false),
                }],
            };
            add_structured(&mut objects, &application, APPLICATION_SCHEMA)?
        }
        None => {
            let application = ApplicationV2 {
                schema: APPLICATION_V2_SCHEMA.to_owned(),
                title: spec.title.clone(),
                surfaces: vec![ApplicationSurfaceV2 {
                    id: "main".to_owned(),
                    port: spec.surface_port.clone(),
                    path: spec.surface_path.clone(),
                }],
                bindings: spec.bindings.clone(),
            };
            add_structured(&mut objects, &application, APPLICATION_V2_SCHEMA)?
        }
    };

    // A different source cannot satisfy a source-bound K. The transformation
    // layer refuses this before building; the builder refuses it too so no
    // caller can assemble such a bundle by accident.
    if let Some(frozen) = frozen_contract
        && crate::transformation::frozen_contract_is_source_bound(frozen)
    {
        return Err(PortableApplicationError::Transformation {
            code: crate::transformation::FROZEN_CONTRACT_IS_SOURCE_BOUND,
            detail: "a source-bound frozen Contract cannot admit a different source".to_owned(),
        });
    }
    let contract_ref = add_structured(&mut objects, &contract, BOUND_CONTRACT_SCHEMA)?;
    if let Some(frozen) = frozen_contract {
        let expected = frozen
            .contract_ref()
            .map_err(|error| PortableApplicationError::Binding(error.to_string()))?;
        if contract_ref != expected {
            return Err(PortableApplicationError::Transformation {
                code: crate::transformation::CANDIDATE_CONTRACT_MISMATCH,
                detail: format!(
                    "the frozen Contract body digests to {contract_ref}, not its declared {expected}"
                ),
            });
        }
    }
    let mut derivation_refs = Vec::with_capacity(spec.routes.len());
    for route in &spec.routes {
        let bound = bound_authored_derivation(route, &route_inputs, spec, &mut objects)?;
        if let Some(frozen) = frozen_contract {
            ato_formation::authoring::validate_derivation_against_contract(&bound, frozen)
                .map_err(|error| PortableApplicationError::Transformation {
                    code: crate::transformation::CANDIDATE_DERIVATION_NOT_COMPATIBLE,
                    detail: format!(
                        "candidate Derivation does not bind the frozen Contract: {error}"
                    ),
                })?;
        }
        derivation_refs.push(add_structured(
            &mut objects,
            &bound,
            BOUND_DERIVATION_SCHEMA,
        )?);
    }
    if derivation_refs.iter().collect::<BTreeSet<_>>().len() != derivation_refs.len() {
        return Err(profile(
            "authored routes have duplicate Derivation identity",
        ));
    }
    let bundle = finish_bundle(
        objects,
        contract_ref,
        application_ref,
        derivation_refs,
        BundleShape::v3(),
    );
    let validated = match validate_all_derivations(&bundle) {
        Ok(validated) => validated,
        Err(error) if frozen_contract.is_some() => {
            return Err(PortableApplicationError::Transformation {
                code: crate::transformation::CANDIDATE_DERIVATION_NOT_COMPATIBLE,
                detail: format!(
                    "the candidate bundle does not validate under the frozen Contract: {error}"
                ),
            });
        }
        Err(error) => return Err(error),
    };
    if validated.len() != spec.routes.len() {
        return Err(profile(
            "validated route count does not equal the authored route count",
        ));
    }
    let bytes = encode_portable_application_bundle(&bundle)?;
    Ok((bytes, bundle))
}

/// Bind one authored route into its canonical Derivation.
///
/// A native route's artifact is added to the bundle here, as an opaque blob,
/// so the descriptor's `sha256:` is computed from exactly the bytes the bundle
/// carries. Nothing is fetched later: a Run reads the artifact from the
/// verified closure.
fn bound_authored_derivation(
    route: &PortableDynamicRouteSpec,
    route_inputs: &[BoundInput],
    spec: &PortableAuthoredBundleSpec,
    objects: &mut BTreeMap<String, ObjectToEncode>,
) -> Result<BoundDerivation, PortableApplicationError> {
    let (steps, ports) = match route.realization {
        PortableRealizationKind::StaticWeb => {
            let entry = route
                .entry
                .clone()
                .ok_or_else(|| profile("a static-web route declares its entry document"))?;
            (
                vec![BoundStep {
                    id: "serve".to_owned(),
                    protocol: BROWSER_PROTOCOL.to_owned(),
                    op: "serve".to_owned(),
                    argv: Vec::new(),
                    cwd: String::new(),
                    env: BTreeMap::new(),
                    source: Some("workspace".to_owned()),
                    root: None,
                    entry: Some(entry),
                    spa_fallback: Some(route.spa_fallback.unwrap_or(false)),
                    network: Default::default(),
                    runtimes: BTreeMap::new(),
                    state: Vec::new(),
                    bindings: Vec::new(),
                    peer_ports: Vec::new(),
                }],
                vec![BoundPort {
                    id: "app.http".to_owned(),
                    protocol: HTTP_PROTOCOL.to_owned(),
                    from: "serve".to_owned(),
                    guest_port: None,
                    client_address_transport: None,
                }],
            )
        }
        PortableRealizationKind::NativeDesktop => {
            let native = route
                .native
                .as_ref()
                .ok_or_else(|| profile("a native desktop route declares its artifact"))?;
            let descriptor = bind_native_descriptor(native, objects)?;
            (
                vec![BoundStep {
                    id: "serve".to_owned(),
                    protocol: NATIVE_PROTOCOL.to_owned(),
                    op: "serve".to_owned(),
                    argv: Vec::new(),
                    cwd: String::new(),
                    env: BTreeMap::new(),
                    source: None,
                    root: None,
                    entry: None,
                    spa_fallback: None,
                    network: Default::default(),
                    runtimes: descriptor.runtimes(),
                    state: Vec::new(),
                    bindings: Vec::new(),
                    peer_ports: Vec::new(),
                }],
                // A Terminal native route opens no listening socket. Its one
                // Port is the host-owned PTY the Adapter drives, and it
                // promises no guest TCP port; every other native route keeps
                // its declared loopback HTTP Port.
                match &native.native_surface {
                    Some(surface) => vec![BoundPort {
                        id: surface.surface.port().to_owned(),
                        protocol: ato_formation::native_surface::TERMINAL_PORT_PROTOCOL.to_owned(),
                        from: "serve".to_owned(),
                        guest_port: None,
                        client_address_transport: None,
                    }],
                    None => vec![BoundPort {
                        id: "app.http".to_owned(),
                        protocol: HTTP_PROTOCOL.to_owned(),
                        from: "serve".to_owned(),
                        guest_port: (!descriptor.local_window).then_some(route.guest_port),
                        client_address_transport: None,
                    }],
                },
            )
        }
        PortableRealizationKind::OciServiceGroup | PortableRealizationKind::ProcessServiceGroup => {
            let protocol = if route.realization == PortableRealizationKind::OciServiceGroup {
                OCI_PROTOCOL
            } else {
                PROCESS_PROTOCOL
            };
            (
                route
                    .services
                    .iter()
                    .map(|service| BoundStep {
                        id: service.id.clone(),
                        protocol: protocol.to_owned(),
                        op: "serve".to_owned(),
                        argv: service.execution.argv.clone(),
                        cwd: service.execution.cwd.clone(),
                        env: service.execution.env.clone(),
                        source: None,
                        root: None,
                        entry: None,
                        spa_fallback: None,
                        network: Default::default(),
                        runtimes: service.execution.runtimes.clone(),
                        state: service.state.clone(),
                        bindings: service.bindings.clone(),
                        peer_ports: if route.realization
                            == PortableRealizationKind::ProcessServiceGroup
                        {
                            service.connect.clone()
                        } else {
                            Vec::new()
                        },
                    })
                    .collect(),
                route
                    .services
                    .iter()
                    .flat_map(|service| {
                        service.ports.iter().map(|port| BoundPort {
                            id: port.id.clone(),
                            protocol: if port.id == "app.http" {
                                HTTP_PROTOCOL
                            } else {
                                TCP_PROTOCOL
                            }
                            .to_owned(),
                            from: service.id.clone(),
                            guest_port: Some(port.guest_port),
                            client_address_transport: port.client_address_transport,
                        })
                    })
                    .collect(),
            )
        }
        PortableRealizationKind::LocalProcess | PortableRealizationKind::OciContainer => {
            let protocol = if route.realization == PortableRealizationKind::LocalProcess {
                PROCESS_PROTOCOL
            } else {
                OCI_PROTOCOL
            };
            (
                vec![BoundStep {
                    id: "serve".to_owned(),
                    protocol: protocol.to_owned(),
                    op: "serve".to_owned(),
                    argv: route.execution.argv.clone(),
                    cwd: route.execution.cwd.clone(),
                    env: route.execution.env.clone(),
                    source: None,
                    root: None,
                    entry: None,
                    spa_fallback: None,
                    network: Default::default(),
                    runtimes: BTreeMap::new(),
                    state: Vec::new(),
                    bindings: Vec::new(),
                    peer_ports: Vec::new(),
                }],
                vec![BoundPort {
                    id: "app.http".to_owned(),
                    protocol: HTTP_PROTOCOL.to_owned(),
                    from: "serve".to_owned(),
                    guest_port: Some(route.guest_port),
                    client_address_transport: None,
                }],
            )
        }
    };
    Ok(BoundDerivation {
        native_surface: route
            .native
            .as_ref()
            .and_then(|native| native.native_surface.clone()),
        runtime_port_operations: vec![],
        variable_bindings: vec![],
        requirements: ato_formation::requirements::ExecutionRequirements {
            host: route.host.clone(),
            startup: route.startup.clone(),
            network: native_build_network(route),
            ..Default::default()
        },
        schema: BOUND_DERIVATION_SCHEMA.to_owned(),
        inputs: route_inputs.to_vec(),
        runtimes: route.execution.runtimes.clone(),
        platforms: Vec::new(),
        steps,
        ports,
        state: spec
            .filesystem_state
            .as_ref()
            .map(|state| ato_formation::authoring::BoundState {
                id: state.id.clone(),
                protocol: STATE_FILESYSTEM_PROTOCOL.to_owned(),
                mount: state.mount.clone(),
                access: StateAccess::ReadWrite,
                save: state.save.clone(),
                mount_required: state.mount_required,
            })
            .into_iter()
            .collect(),
        workspace_build: None,
        workspace_compiler: None,
        source_oci: None,
        effects: spec.effects,
    })
}

/// Declare the native step's facts and validate the union as one descriptor.
///
/// A bundle-carried artifact is hashed here, so the digest the descriptor
/// states is always the digest of what the bundle carries. A remote reference
/// or a source build states its own pinned digest, which cannot be checked
/// against local bytes at authoring time and is therefore checked by the Run
/// that acquires it. In both cases the declaration is validated exactly once,
/// by the same `NativeDescriptor` parser the bundle validator uses.
fn bind_native_descriptor(
    native: &PortableNativeRouteSpec,
    objects: &mut BTreeMap<String, ObjectToEncode>,
) -> Result<ato_formation::native_desktop::NativeDescriptor, PortableApplicationError> {
    use ato_formation::native_desktop::{
        NATIVE_ARCH_RUNTIME, NATIVE_ARTIFACT_RUNTIME, NATIVE_ENTRY_RUNTIME, NATIVE_FORMAT_RUNTIME,
        NATIVE_OS_RUNTIME, NATIVE_SIGNATURE_RUNTIME, NATIVE_SIGNATURE_TARGET_RUNTIME,
        NativeDescriptor,
    };

    let mut facts = native.facts.clone();
    for (key, value) in [
        (NATIVE_OS_RUNTIME, Some(native.os.clone())),
        (NATIVE_ARCH_RUNTIME, Some(native.arch.clone())),
        (NATIVE_ENTRY_RUNTIME, Some(native.entry.clone())),
        (NATIVE_FORMAT_RUNTIME, native.format.clone()),
        (NATIVE_SIGNATURE_RUNTIME, native.signature.clone()),
        (
            NATIVE_SIGNATURE_TARGET_RUNTIME,
            native.signature_target.clone(),
        ),
    ] {
        let Some(value) = value else { continue };
        if facts.get(key).is_some_and(|declared| declared != &value) {
            return Err(profile(format!(
                "native fact {key} is declared twice with different values"
            )));
        }
        facts.insert(key.to_owned(), value);
    }
    if let Some(bytes) = &native.artifact {
        let reference = add_blob(objects, bytes)?;
        if facts
            .get(NATIVE_ARTIFACT_RUNTIME)
            .is_some_and(|declared| declared != &reference)
        {
            return Err(profile(
                "the declared native artifact digest is not the digest of the bundled bytes",
            ));
        }
        facts.insert(NATIVE_ARTIFACT_RUNTIME.to_owned(), reference);
    }
    // The same parser the bundle validator runs, so authoring cannot accept a
    // descriptor the Run would refuse.
    let step = ato_formation::authoring::BoundStep {
        id: "serve".to_owned(),
        protocol: NATIVE_PROTOCOL.to_owned(),
        op: "serve".to_owned(),
        argv: Vec::new(),
        cwd: String::new(),
        env: BTreeMap::new(),
        source: None,
        root: None,
        entry: None,
        spa_fallback: None,
        network: Default::default(),
        runtimes: facts.clone(),
        state: Vec::new(),
        bindings: Vec::new(),
        peer_ports: Vec::new(),
    };
    let descriptor = NativeDescriptor::from_step(&step)
        .map_err(|error| profile(format!("native descriptor: {}", error.0)))?;
    // A declaration may repeat a default (for example `format = "tar.gz"`).
    // The step binds the descriptor's canonical map, so both forms produce the
    // same bytes and nothing is silently dropped.
    Ok(descriptor)
}
fn add_blob(
    objects: &mut BTreeMap<String, ObjectToEncode>,
    bytes: &[u8],
) -> Result<String, PortableApplicationError> {
    let reference = bundle_sha256(bytes);
    objects.insert(reference.clone(), ObjectToEncode::Blob(bytes.to_vec()));
    Ok(reference)
}

/// Materialize the validated tree into a new directory and re-read every byte
/// to prove the local workspace still has the declared identity.
pub fn materialize_tree(
    bundle: &PortableApplicationBundle,
    validated: &ValidatedPortableApplication,
    destination: &Path,
) -> Result<(), PortableApplicationError> {
    if destination.exists() {
        return Err(profile(format!(
            "materialization destination already exists: {}",
            destination.display()
        )));
    }
    fs::create_dir_all(destination).map_err(|source| PortableApplicationError::Io {
        path: destination.to_path_buf(),
        source,
    })?;
    for entry in &validated.tree.entries {
        let reference = parse_ref(&entry.content_ref, "tree entry content_ref")?;
        let bytes = bundle.payload_bytes(&reference)?;
        let output = destination.join(&entry.path);
        if let Some(parent) = output.parent() {
            fs::create_dir_all(parent).map_err(|source| PortableApplicationError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        fs::write(&output, &bytes).map_err(|source| PortableApplicationError::Io {
            path: output,
            source,
        })?;
    }
    verify_materialized_tree(validated, destination)
}

pub fn verify_materialized_tree(
    validated: &ValidatedPortableApplication,
    destination: &Path,
) -> Result<(), PortableApplicationError> {
    let actual_files = collect_materialized_files(destination)?;
    let declared_files = validated
        .tree
        .entries
        .iter()
        .map(|entry| entry.path.clone())
        .collect::<BTreeSet<_>>();
    if actual_files != declared_files {
        return Err(profile(
            "materialized file set does not equal the portable tree",
        ));
    }
    for entry in &validated.tree.entries {
        let bytes = read(destination.join(&entry.path))?;
        if bytes.len() as u64 != entry.size || bundle_sha256(&bytes) != entry.content_ref {
            return Err(profile(format!(
                "materialized file `{}` does not match its declared identity",
                entry.path
            )));
        }
    }
    Ok(())
}

/// The serving profile of a Derivation that needs no bundle object to decide.
///
/// Kept as the bundle-free entry point so existing profile tests (and any
/// caller that already holds nothing but the canonical K/D values) keep their
/// exact meaning. A native route is the one case that needs the bundle to
/// resolve its artifact blob, and it is refused here rather than guessed.
#[cfg(test)]
fn validate_initial_route(
    contract: &BoundContract,
    application: &ValidatedApplication,
    derivation: &BoundDerivation,
) -> Result<PortableRealizationKind, PortableApplicationError> {
    if derivation
        .steps
        .iter()
        .any(|step| step.protocol == NATIVE_PROTOCOL)
    {
        return Err(profile(
            "a native desktop route is validated together with the bundle that carries its artifact",
        ));
    }
    if derivation.native_surface.is_some() {
        return ato_portable_validation::validate_native_route(contract, application, derivation);
    }
    ato_portable_validation::validate_route_profile(contract, application, derivation, false)
}

enum ObjectToEncode {
    Structured { schema: String, bytes: Vec<u8> },
    Blob(Vec<u8>),
}

fn read_authoring_draft(source_root: &Path) -> Result<AuthoringDraft, PortableApplicationError> {
    let capsule_toml = read(source_root.join(CAPSULE_FILE_NAME))?;
    let capsule_toml = std::str::from_utf8(&capsule_toml)
        .map_err(|error| profile(format!("capsule.toml is not UTF-8: {error}")))?;
    parse_capsule_toml(capsule_toml)
        .map_err(|error| PortableApplicationError::CapsuleToml(error.to_string()))
}

fn build_portable_tree(
    source_root: &Path,
) -> Result<(BTreeMap<String, ObjectToEncode>, String), PortableApplicationError> {
    build_portable_tree_with_schema(source_root, PORTABLE_TREE_SCHEMA, &[])
}

fn build_portable_tree_with_schema(
    source_root: &Path,
    tree_schema: &str,
    // Files that are another input of the route (a Model Set manifest), not
    // workspace content.
    exclude: &[String],
) -> Result<(BTreeMap<String, ObjectToEncode>, String), PortableApplicationError> {
    let files: Vec<_> = collect_portable_files(source_root, tree_schema)?
        .into_iter()
        .filter(|(relative, _, _)| !exclude.contains(relative))
        .collect();
    let mut objects = BTreeMap::<String, ObjectToEncode>::new();
    let mut entries = Vec::with_capacity(files.len());
    for (relative, path, media_type) in files {
        let bytes = read(path)?;
        let reference = bundle_sha256(&bytes);
        entries.push(PortableTreeEntryV1 {
            path: relative,
            content_ref: reference.clone(),
            size: bytes.len() as u64,
            media_type,
        });
        objects
            .entry(reference)
            .or_insert(ObjectToEncode::Blob(bytes));
    }
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    let tree = PortableTreeV1 {
        schema: tree_schema.to_owned(),
        entries,
    };
    let tree_ref = add_structured(&mut objects, &tree, tree_schema)?;
    Ok((objects, tree_ref))
}

/// The wire shape a finished bundle is emitted in.
///
/// A normal authored bundle is v3. A Contract-preserving transformation emits
/// the same frozen shape the input declared, so a v4 input (with its portability
/// manifest and, where present, its Instance snapshot) is not silently
/// downgraded by the builder itself.
#[derive(Debug, Clone)]
struct BundleShape {
    version: u32,
    profile: String,
    instance_snapshot_ref: Option<String>,
    portability: Option<ato_objects::PortableDependencyTransport>,
}

impl BundleShape {
    fn v3() -> Self {
        Self {
            version: PORTABLE_APPLICATION_BUNDLE_VERSION,
            profile: PORTABLE_APPLICATION_PROFILE.to_owned(),
            instance_snapshot_ref: None,
            portability: None,
        }
    }
}

fn finish_bundle(
    objects: BTreeMap<String, ObjectToEncode>,
    root_contract_ref: String,
    application_ref: String,
    mut derivations: Vec<String>,
    shape: BundleShape,
) -> PortableApplicationBundle {
    let mut descriptors = Vec::with_capacity(objects.len());
    let mut payloads = Vec::with_capacity(objects.len());
    for (reference, object) in objects {
        let (kind, schema, bytes) = match object {
            ObjectToEncode::Structured { schema, bytes } => {
                (PortableBundleObjectKind::Structured, Some(schema), bytes)
            }
            ObjectToEncode::Blob(bytes) => (PortableBundleObjectKind::Blob, None, bytes),
        };
        descriptors.push(PortableBundleObjectDescriptor {
            reference: reference.clone(),
            kind,
            schema,
            size: bytes.len() as u64,
        });
        payloads.push(PortableBundlePayload {
            reference,
            bytes: base64::engine::general_purpose::STANDARD.encode(bytes),
        });
    }
    derivations.sort();
    PortableApplicationBundle {
        index: PortableBundleIndex {
            version: shape.version,
            profile: shape.profile,
            root_contract_ref,
            application_ref,
            instance_snapshot_ref: shape.instance_snapshot_ref,
            derivations,
            objects: descriptors,
        },
        payloads,
        portability: shape.portability,
        signatures: Vec::new(),
    }
}

fn add_structured<T: Serialize>(
    objects: &mut BTreeMap<String, ObjectToEncode>,
    value: &T,
    schema: &str,
) -> Result<String, PortableApplicationError> {
    let bytes = serde_jcs::to_vec(value)?;
    let reference = bundle_sha256(&bytes);
    objects.insert(
        reference.clone(),
        ObjectToEncode::Structured {
            schema: schema.to_owned(),
            bytes,
        },
    );
    Ok(reference)
}

fn collect_portable_files(
    root: &Path,
    tree_schema: &str,
) -> Result<Vec<(String, PathBuf, String)>, PortableApplicationError> {
    fn visit(
        root: &Path,
        current: &Path,
        tree_schema: &str,
        output: &mut Vec<(String, PathBuf, String)>,
    ) -> Result<(), PortableApplicationError> {
        let mut entries = fs::read_dir(current)
            .map_err(|source| PortableApplicationError::Io {
                path: current.to_path_buf(),
                source,
            })?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|source| PortableApplicationError::Io {
                path: current.to_path_buf(),
                source,
            })?;
        entries.sort_by_key(std::fs::DirEntry::file_name);
        for entry in entries {
            let path = entry.path();
            let file_type = entry
                .file_type()
                .map_err(|source| PortableApplicationError::Io {
                    path: path.clone(),
                    source,
                })?;
            if file_type.is_symlink() {
                return Err(profile(format!(
                    "source contains symlink: {}",
                    path.display()
                )));
            }
            if file_type.is_dir() {
                visit(root, &path, tree_schema, output)?;
                continue;
            }
            if !file_type.is_file() {
                return Err(profile(format!(
                    "source contains non-regular file: {}",
                    path.display()
                )));
            }
            let relative = path
                .strip_prefix(root)
                .expect("recursive path is below root")
                .to_str()
                .ok_or_else(|| profile("source path is not UTF-8"))?
                .replace(std::path::MAIN_SEPARATOR, "/");
            if relative == CAPSULE_FILE_NAME {
                continue;
            }
            validate_relative_path(&relative).map_err(|error| profile(error.to_string()))?;
            let media_type = portable_media_type(&relative, tree_schema)?;
            output.push((relative, path, media_type.to_owned()));
        }
        Ok(())
    }

    let mut output = Vec::new();
    visit(root, root, tree_schema, &mut output)?;
    output.sort_by(|left, right| left.0.cmp(&right.0));
    if output.is_empty() {
        return Err(profile("portable application contains no static files"));
    }
    Ok(output)
}

fn collect_materialized_files(root: &Path) -> Result<BTreeSet<String>, PortableApplicationError> {
    fn visit(
        root: &Path,
        current: &Path,
        output: &mut BTreeSet<String>,
    ) -> Result<(), PortableApplicationError> {
        let entries = fs::read_dir(current).map_err(|source| PortableApplicationError::Io {
            path: current.to_path_buf(),
            source,
        })?;
        for entry in entries {
            let entry = entry.map_err(|source| PortableApplicationError::Io {
                path: current.to_path_buf(),
                source,
            })?;
            let path = entry.path();
            let file_type = entry
                .file_type()
                .map_err(|source| PortableApplicationError::Io {
                    path: path.clone(),
                    source,
                })?;
            if file_type.is_dir() {
                visit(root, &path, output)?;
            } else if file_type.is_file() {
                let relative = path
                    .strip_prefix(root)
                    .expect("recursive path is below root")
                    .to_str()
                    .ok_or_else(|| profile("materialized path is not UTF-8"))?
                    .replace(std::path::MAIN_SEPARATOR, "/");
                output.insert(relative);
            } else {
                return Err(profile("materialized tree contains a non-regular entry"));
            }
        }
        Ok(())
    }

    let mut output = BTreeSet::new();
    visit(root, root, &mut output)?;
    Ok(output)
}

fn read(path: PathBuf) -> Result<Vec<u8>, PortableApplicationError> {
    fs::read(&path).map_err(|source| PortableApplicationError::Io { path, source })
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpStream;

    use ato_objects::validate_portable_application_closure;

    use super::*;

    const SERVICE_GROUP_TOML: &str = r#"
schema = "ato.capsule/2"

[application]
title = "Service group"
surface_path = "/"

[[input]]
id = "workspace"
use = "ato.workspace@1"
path = "."

[[binding]]
id = "admin_secret"
protocol = "ato.secret@1"

[[state]]
id = "data"
use = "ato.state.filesystem@1"
mount = "/data"
access = "read-write"

[contract]
mode = "all"

[[contract.observation]]
id = "root"
use = "ato.contract.http@1"
port = "app.http"
path = "/"
status = 200

[[derivation]]
id = "group"
use = "ato.oci@1"
runtimes = { "oci.platform" = "linux/amd64" }

[[derivation.service]]
id = "backend"
runtimes = { "oci.image" = "docker.io/traefik/whoami@sha256:1111111111111111111111111111111111111111111111111111111111111111", "oci.memory_bytes" = "268435456", "oci.cpu_limit_millis" = "1500", "oci.pids_limit" = "128" }
argv = ["--port", "80"]
ports = [{ id = "backend.http", guest_port = 80 }]
state = ["data"]
bindings = ["admin_secret"]
env = { SHARED = "backend" }

[[derivation.service]]
id = "web"
runtimes = { "oci.image" = "docker.io/nginxinc/nginx-unprivileged@sha256:2222222222222222222222222222222222222222222222222222222222222222", "oci.memory_bytes" = "268435456", "oci.cpu_limit_millis" = "1500", "oci.pids_limit" = "128" }
argv = ["nginx", "-c", "/app/nginx.conf"]
ports = [{ id = "app.http", guest_port = 8080 }]
env = { SHARED = "web" }

[effects]
default = "pure"
"#;

    #[test]
    fn a_v2_state_save_declaration_reaches_the_bound_route() {
        let with_save = SERVICE_GROUP_TOML.replace(
            "access = \"read-write\"\n",
            "access = \"read-write\"\n\n[state.save]\nformat = \"app.notes.save\"\nversion = 2\ncompatible_versions = [1]\n",
        );
        let routes = build_group(&with_save).unwrap();
        let save = routes[0].derivation.state[0]
            .save
            .clone()
            .expect("the v2 [state.save] declaration reaches BoundState");
        assert_eq!(save.format, "app.notes.save");
        assert_eq!(save.version, 2);
        assert_eq!(save.compatible_versions, vec![1]);

        // Omitting the table keeps the bound route declaration-free.
        let omitted = build_group(SERVICE_GROUP_TOML).unwrap();
        assert_eq!(omitted[0].derivation.state[0].save, None);
    }

    fn authored_root(toml: &str) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join(CAPSULE_FILE_NAME), toml).unwrap();
        fs::write(root.path().join("nginx.conf"), "events {}\n").unwrap();
        root
    }

    fn build_group(
        toml: &str,
    ) -> Result<Vec<ValidatedPortableApplication>, PortableApplicationError> {
        let root = authored_root(toml);
        let (_, bundle) = build_authored_bundle_v2(root.path())?;
        validate_all_derivations(&bundle)
    }

    fn group_route() -> ValidatedPortableApplication {
        let mut routes = build_group(SERVICE_GROUP_TOML).unwrap();
        assert_eq!(routes.len(), 1);
        routes.remove(0)
    }

    fn revalidate(
        route: &ValidatedPortableApplication,
        mutate: impl FnOnce(&mut BoundDerivation),
    ) -> Result<PortableRealizationKind, PortableApplicationError> {
        let mut derivation = route.derivation.clone();
        mutate(&mut derivation);
        validate_initial_route(&route.contract, &route.application, &derivation)
    }

    const SCENARIO_TOML: &str = r#"
schema = "ato.capsule/2"

[application]
title = "Scenario pack"
surface_path = "/"

[[input]]
id = "workspace"
use = "ato.workspace@1"
path = "."

[contract]
mode = "all"
identity = "behavioral"

[[contract.observation]]
id = "crud"
use = "ato.contract.scenario@1"
port = "app.http"
scenario = "scenarios/crud.json"

[[derivation]]
id = "app"
use = "ato.process@1"
argv = ["python3", "app.py"]
cwd = "."
guest_port = 8000
runtimes = { python = "3.12" }

[effects]
default = "pure"
"#;

    const SCENARIO_CRUD: &str = r#"{
  "schema": "ato.scenario/1",
  "verifier_version": 1,
  "isolation": { "fresh_instance": true, "network": "candidate-only" },
  "limits": { "step_timeout_ms": 5000, "total_timeout_ms": 60000, "max_body_bytes": 1048576 },
  "steps": [
    { "id": "login", "request": { "method": "POST", "path": "/login", "body_b64": "e30=" },
      "expect": { "status": 200 } },
    { "id": "create", "request": { "method": "POST", "path": "/items" },
      "expect": { "status": 201 }, "capture": [ { "name": "item", "json_pointer": "/id" } ] },
    { "id": "read", "request": { "method": "GET", "path": "/items/${item}" },
      "expect": { "status": 200 } }
  ]
}"#;

    fn scenario_root(toml: &str, scenario: &str) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join(CAPSULE_FILE_NAME), toml).unwrap();
        fs::write(root.path().join("app.py"), "print('scenario fixture')\n").unwrap();
        fs::create_dir_all(root.path().join("scenarios")).unwrap();
        fs::write(root.path().join("scenarios/crud.json"), scenario).unwrap();
        root
    }

    #[test]
    fn a_scenario_is_a_content_addressed_object_in_the_bundle_closure() {
        let root = scenario_root(SCENARIO_TOML, SCENARIO_CRUD);
        let (bytes, bundle) = build_authored_bundle_v2(root.path()).unwrap();
        let routes = validate_all_derivations(&bundle).unwrap();
        assert_eq!(routes.len(), 1);
        let route = &routes[0];
        assert_eq!(route.contract.requirements.len(), 1);
        let requirement = &route.contract.requirements[0];
        assert_eq!(requirement.id, "crud");
        assert_eq!(requirement.verifier, SCENARIO_CONTRACT_VERIFIER);
        assert_eq!(requirement.port.as_deref(), Some("app.http"));
        assert!(requirement.method.is_none());
        assert!(requirement.path.is_none());
        assert!(requirement.status.is_none());

        let scenario = ScenarioV1::parse_json(SCENARIO_CRUD.as_bytes()).unwrap();
        let expected_ref = scenario.scenario_ref().unwrap();
        assert_eq!(requirement.digest.as_deref(), Some(expected_ref.as_str()));
        assert_eq!(route.scenarios.len(), 1);
        assert_eq!(route.scenarios[0].requirement_id, "crud");
        assert_eq!(route.scenarios[0].port, "app.http");
        assert_eq!(route.scenarios[0].scenario_ref.as_str(), expected_ref);
        assert_eq!(route.scenarios[0].scenario, scenario);

        // The scenario file is an input object, not workspace content.
        assert!(
            route
                .tree
                .entries
                .iter()
                .all(|entry| entry.path != "scenarios/crud.json"),
            "the scenario file leaked into the workspace tree"
        );
        assert!(
            route
                .tree
                .entries
                .iter()
                .any(|entry| entry.path == "app.py")
        );

        // The object is structured, canonical and part of the closure.
        let reference = parse_ref(&expected_ref, "scenario reference").unwrap();
        let descriptor = bundle.descriptor(&reference).unwrap();
        assert_eq!(descriptor.schema.as_deref(), Some(SCENARIO_SCHEMA));
        assert_eq!(
            ScenarioV1::from_canonical_bytes(&bundle.payload_bytes(&reference).unwrap()).unwrap(),
            (scenario.clone(), expected_ref.clone())
        );
        let registry = portable_reference_registry().unwrap();
        validate_portable_application_closure(&bundle, &registry).unwrap();

        // Packing the same source twice is byte-identical.
        let (again, _) = build_authored_bundle_v2(root.path()).unwrap();
        assert_eq!(again, bytes);
    }

    #[test]
    fn a_scenario_requirement_changes_k_and_keeps_the_rest_of_the_bundle_stable() {
        let root = scenario_root(SCENARIO_TOML, SCENARIO_CRUD);
        let (_, first) = build_authored_bundle_v2(root.path()).unwrap();
        let first_route = validate_all_derivations(&first).unwrap().remove(0);
        let first_contract = first_route.contract_ref.to_string();
        let first_derivations = first.index.derivations.clone();

        // A different scenario is a different Contract, not a different route.
        let changed = SCENARIO_CRUD.replace(r#""status": 201"#, r#""status": 202"#);
        fs::write(root.path().join("scenarios/crud.json"), changed).unwrap();
        let (_, second) = build_authored_bundle_v2(root.path()).unwrap();
        let second_route = validate_all_derivations(&second).unwrap().remove(0);
        assert_ne!(first_contract, second_route.contract_ref.to_string());
        assert_eq!(second.index.derivations, first_derivations);
    }

    #[test]
    fn a_missing_or_invalid_scenario_object_is_refused() {
        let root = scenario_root(SCENARIO_TOML, "{ not json");
        assert!(build_authored_bundle_v2(root.path()).is_err());

        let root = scenario_root(SCENARIO_TOML, SCENARIO_CRUD);
        let (_, bundle) = build_authored_bundle_v2(root.path()).unwrap();
        let mut without_object = bundle.clone();
        let contract: BoundContract = structured(
            &without_object,
            &parse_ref(&without_object.index.root_contract_ref.clone(), "contract").unwrap(),
            BOUND_CONTRACT_SCHEMA,
        )
        .unwrap();
        let scenario_ref = contract.requirements[0].digest.clone().unwrap();
        without_object
            .payloads
            .retain(|payload| payload.reference != scenario_ref);
        assert!(validate_all_derivations(&without_object).is_err());
    }

    #[test]
    fn a_scenario_requirement_must_target_the_surface_port_and_declared_route() {
        // The parser refuses a non-app.http port for a v2 observation.
        let wrong_port = SCENARIO_TOML.replace(
            "port = \"app.http\"\nscenario",
            "port = \"other.http\"\nscenario",
        );
        assert_ne!(wrong_port, SCENARIO_TOML);
        assert!(parse_capsule_toml_v2(&wrong_port).is_err());

        // A bundle whose scenario Port the Derivation does not declare is
        // refused by bundle validation, not silently ignored.
        let root = scenario_root(SCENARIO_TOML, SCENARIO_CRUD);
        let (_, bundle) = build_authored_bundle_v2(root.path()).unwrap();
        let routes = validate_all_derivations(&bundle).unwrap();
        let mut derivation = routes[0].derivation.clone();
        derivation.ports.clear();
        assert!(
            validate_initial_route(&routes[0].contract, &routes[0].application, &derivation)
                .is_err()
        );
    }

    #[test]
    fn a_model_set_is_a_route_input_whose_manifest_travels_and_whose_objects_do_not() {
        let root =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/portable-model-set-probe");
        let (bytes, bundle) = build_authored_bundle_v2(&root).unwrap();
        let routes = validate_all_derivations(&bundle).unwrap();
        let route = &routes[0];
        // Found by protocol: "models" sorts before "workspace".
        assert_eq!(
            route.derivation.inputs[0].protocol,
            ato_formation::model_set::MODEL_SET_PROTOCOL
        );
        assert_eq!(workspace_input(&route.derivation).unwrap().id, "workspace");
        let set = &route.model_sets[0];
        assert_eq!(set.input_id, "models");
        assert_eq!(set.manifest.objects.len(), 2);
        assert_eq!(route.derivation.inputs[0].content_ref, set.reference);
        // Only the manifest is in the bundle; no object it lists is.
        assert!(
            bundle
                .descriptor(&ContentRef::parse(set.reference.clone()).unwrap())
                .is_some()
        );
        for object in &set.manifest.objects {
            assert!(
                bundle
                    .descriptor(&ContentRef::parse(object.digest.clone()).unwrap())
                    .is_none()
            );
        }
        assert!(bytes.len() < 64 * 1024);

        // Same source without the Model Set: same K, another D.
        let plain = tempfile::tempdir().unwrap();
        fs::write(
            plain.path().join("app.py"),
            fs::read(root.join("app.py")).unwrap(),
        )
        .unwrap();
        let toml = fs::read_to_string(root.join(CAPSULE_FILE_NAME)).unwrap();
        let start = toml.find("[[input]]\nid = \"models\"").unwrap();
        let end = toml[start..].find("[contract]").unwrap() + start;
        fs::write(
            plain.path().join(CAPSULE_FILE_NAME),
            format!("{}{}", &toml[..start], &toml[end..]),
        )
        .unwrap();
        let (_, without) = build_authored_bundle_v2(plain.path()).unwrap();
        assert_eq!(
            without.index.root_contract_ref,
            bundle.index.root_contract_ref
        );
        assert_ne!(without.index.derivations, bundle.index.derivations);
    }

    fn attach_model_input(bundle: &mut PortableApplicationBundle, reference: &str) -> String {
        let root =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/portable-model-set-probe");
        let (_, model_bundle) = build_authored_bundle_v2(&root).unwrap();
        let model_route = validate_all_derivations(&model_bundle).unwrap().remove(0);
        let input = model_route
            .derivation
            .inputs
            .iter()
            .find(|input| input.protocol == ato_formation::model_set::MODEL_SET_PROTOCOL)
            .unwrap()
            .clone();
        bundle.index.objects.push(
            model_bundle
                .index
                .objects
                .iter()
                .find(|object| object.reference == input.content_ref)
                .unwrap()
                .clone(),
        );
        bundle.payloads.push(
            model_bundle
                .payloads
                .iter()
                .find(|payload| payload.reference == input.content_ref)
                .unwrap()
                .clone(),
        );
        bundle
            .index
            .objects
            .sort_by(|a, b| a.reference.cmp(&b.reference));
        bundle
            .payloads
            .sort_by(|a, b| a.reference.cmp(&b.reference));
        replace_derivation(bundle, reference, |derivation| {
            derivation.inputs.push(input);
            derivation.inputs.sort_by(|a, b| a.id.cmp(&b.id));
        })
    }

    #[test]
    fn single_oci_and_native_model_inputs_validate_and_project_without_rewriting_k() {
        for native in [None, Some(false), Some(true)] {
            let mut bundle = match native {
                Some(pixel) => crate::native_surface_tests::fixture(pixel),
                None => {
                    build_dynamic_process_oci_bundle(&datasette_fixture_root(), &datasette_spec())
                        .unwrap()
                        .1
                }
            };
            let old_k = bundle.index.root_contract_ref.clone();
            let selected = route_ref(&bundle, PortableRealizationKind::OciContainer);
            let selected = attach_model_input(&mut bundle, &selected);
            let bytes = encode_portable_application_bundle(&bundle).unwrap();
            let (_, routes) = validate_bytes_all(&bytes).unwrap();
            let route = routes
                .iter()
                .find(|route| route.derivation_ref.as_str() == selected)
                .unwrap();
            assert_eq!(route.model_sets.len(), 1);
            assert_eq!(route.model_sets[0].input_id, "models");
            assert_eq!(
                route.model_sets[0].reference,
                route.model_sets[0].manifest.reference().unwrap()
            );
            assert_eq!(bundle.index.root_contract_ref, old_k);
            assert_eq!(route.contract.contract_ref().unwrap(), old_k);
            let reports = validator_agent::tests_support::route_reports(&routes).unwrap();
            let report = reports
                .iter()
                .find(|r| r.derivation_ref == selected)
                .unwrap();
            let report = serde_json::to_value(report).unwrap();
            assert_eq!(
                report["realization"],
                if native.is_some() {
                    "native_oci_container"
                } else {
                    "oci"
                }
            );
            assert_eq!(report["model_sets"][0]["input_id"], "models");
            assert_eq!(report["model_sets"][0]["object_count"], 2);
            assert_eq!(report["model_sets"][0]["total_bytes"], 1_048_596);
            assert_eq!(
                report["model_sets"][0]["content_ref"],
                route.model_sets[0].reference
            );
            // The container profile admits the data shape, not local execution.
            let refused = ato_runtime_attempt::admission::admit(
                &route.attempt_spec(None),
                ato_runtime_attempt::admission::EffectAuthorization::UserInvoked {
                    derivation_ref: route.derivation_ref.as_str(),
                },
                None,
            )
            .unwrap();
            assert_eq!(
                refused.code,
                if native.is_some() {
                    "native_surface_unavailable"
                } else {
                    "model_set_unavailable"
                }
            );
            for model in &route.model_sets[0].manifest.objects {
                assert!(
                    bundle
                        .descriptor(&ContentRef::parse(model.digest.clone()).unwrap())
                        .is_none()
                );
            }
            // The legacy process route in the same bundle stays untouched.
            if native.is_none() {
                assert!(
                    routes
                        .iter()
                        .find(|r| r.realization == PortableRealizationKind::LocalProcess)
                        .unwrap()
                        .model_sets
                        .is_empty()
                );
            }
            // Manifest payload tampering remains a closure/digest failure.
            let manifest_ref = route.model_sets[0].reference.clone();
            let payload = bundle
                .payloads
                .iter_mut()
                .find(|p| p.reference == manifest_ref)
                .unwrap();
            payload.bytes = base64::engine::general_purpose::STANDARD.encode(b"{}");
            assert!(encode_portable_application_bundle(&bundle).is_err());
        }
    }

    #[test]
    fn group_model_input_assignment_is_explicit_and_preserves_k() {
        let root = authored_root(SERVICE_GROUP_TOML);
        let (_, mut bundle) = build_authored_bundle_v2(root.path()).unwrap();
        let k = bundle.index.root_contract_ref.clone();
        let selected = bundle.index.derivations[0].clone();
        let selected = attach_model_input(&mut bundle, &selected);
        replace_derivation(&mut bundle, &selected, |d| {
            d.steps[0]
                .runtimes
                .insert("oci.input_ids".into(), "[\"models\"]".into());
        });
        let routes = validate_all_derivations(&bundle).unwrap();
        assert_eq!(bundle.index.root_contract_ref, k);
        assert_eq!(routes[0].model_sets[0].input_id, "models");
        let reports = crate::validator_agent::tests_support::route_reports(&routes).unwrap();
        assert_eq!(
            reports[0].services[0].input_ids.as_deref(),
            Some(["models".to_owned()].as_slice())
        );
        assert!(reports[0].services[1].input_ids.is_none());
        let legacy = serde_json::to_value(&reports[0].services[1]).unwrap();
        assert!(legacy.get("input_ids").is_none());
        let route = &routes[0];
        for invalid in [
            "[\"unknown\"]",
            "[\"workspace\"]",
            "[\"models\",\"models\"]",
            "[ \"models\" ]",
            "[]",
        ] {
            assert!(
                revalidate(route, |d| {
                    d.steps[0]
                        .runtimes
                        .insert("oci.input_ids".into(), invalid.into());
                })
                .is_err(),
                "{invalid}"
            );
        }
        assert!(
            revalidate(route, |d| {
                d.steps[0]
                    .env
                    .insert("ATO_INPUT_PATH_MODELS".into(), "shadow".into());
            })
            .is_err()
        );
        assert!(
            revalidate(route, |d| {
                d.steps[0]
                    .env
                    .insert("ATO_OUTPUT_DIR".into(), "shadow".into());
            })
            .is_err()
        );
        replace_derivation(&mut bundle, routes[0].derivation_ref.as_str(), |d| {
            d.steps[1]
                .runtimes
                .insert("oci.input_ids".into(), "[\"models\"]".into());
        });
        let routes = validate_all_derivations(&bundle).unwrap();
        let reports = crate::validator_agent::tests_support::route_reports(&routes).unwrap();
        assert_eq!(
            reports[0].services[0].input_ids,
            reports[0].services[1].input_ids
        );
        assert_eq!(bundle.index.root_contract_ref, k);
    }

    #[test]
    fn model_inputs_remain_unsupported_for_static_and_unassigned_service_groups() {
        let (_, static_bundle) =
            build_static_bundle(&fixture_root(), "Static model refusal").unwrap();
        let root = authored_root(SERVICE_GROUP_TOML);
        let (_, group_bundle) = build_authored_bundle_v2(root.path()).unwrap();
        for mut bundle in [static_bundle, group_bundle] {
            let selected = bundle.index.derivations[0].clone();
            attach_model_input(&mut bundle, &selected);
            let error = validate_all_derivations(&bundle).unwrap_err().to_string();
            assert!(error.contains("Model Set"), "{error}");
        }
    }

    #[test]
    fn a_model_set_whose_manifest_is_not_the_pinned_digest_is_refused() {
        let root =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/portable-model-set-probe");
        let copy = tempfile::tempdir().unwrap();
        fs::create_dir_all(copy.path().join("models")).unwrap();
        fs::write(
            copy.path().join("app.py"),
            fs::read(root.join("app.py")).unwrap(),
        )
        .unwrap();
        fs::write(
            copy.path().join(CAPSULE_FILE_NAME),
            fs::read(root.join(CAPSULE_FILE_NAME)).unwrap(),
        )
        .unwrap();
        // A different (still canonical) manifest under the same pinned ref.
        let other = ato_formation::model_set::ModelSetManifest {
            schema: ato_formation::model_set::MODEL_SET_SCHEMA.to_owned(),
            objects: vec![ato_formation::model_set::ModelSetEntry {
                path: "probe/a.bin".to_owned(),
                digest: format!("sha256:{}", "0".repeat(64)),
                bytes: 1,
            }],
        };
        fs::write(
            copy.path().join("models/probe.model-set.json"),
            other.canonical_bytes().unwrap(),
        )
        .unwrap();
        let error = build_authored_bundle_v2(copy.path())
            .unwrap_err()
            .to_string();
        assert!(error.contains("not the pinned"), "{error}");
        // Non-canonical bytes are refused even with the right content.
        let canonical = fs::read(root.join("models/probe.model-set.json")).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&canonical).unwrap();
        fs::write(
            copy.path().join("models/probe.model-set.json"),
            serde_json::to_vec_pretty(&value).unwrap(),
        )
        .unwrap();
        assert!(build_authored_bundle_v2(copy.path()).is_err());
    }

    #[test]
    fn gpu_chat_declares_a_fixed_process_route_with_external_model_and_software_objects() {
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/portable-gpu-llm");
        let (bytes, bundle) = build_authored_bundle_v2(&source).unwrap();
        let routes = validate_all_derivations(&bundle).unwrap();
        assert_eq!(routes.len(), 1);
        let route = &routes[0];
        assert_eq!(route.realization, PortableRealizationKind::LocalProcess);
        assert_eq!(route.model_sets.len(), 2);
        assert!(route.derivation.requirements.host.is_some());
        let startup = route.derivation.requirements.startup.as_ref().unwrap();
        assert_eq!(startup.path, "/health");
        assert_eq!(startup.timeout_ms, 180_000);
        assert_eq!(startup.abi.as_ref().unwrap().glibc_min, "2.38");
        assert_eq!(startup.abi.as_ref().unwrap().glibcxx_min, "3.4.32");
        assert_eq!(
            route
                .derivation
                .runtimes
                .get(PYTHON_RUNTIME)
                .map(String::as_str),
            Some("3.11.11")
        );
        for set in &route.model_sets {
            assert_eq!(set.reference, set.manifest.reference().unwrap());
            for object in &set.manifest.objects {
                assert!(
                    bundle
                        .descriptor(&ContentRef::parse(object.digest.clone()).unwrap())
                        .is_none()
                );
            }
        }
        assert!(bytes.len() < 128 * 1024);
    }

    #[test]
    fn a_derivation_naming_a_non_manifest_object_as_its_model_set_is_refused() {
        let root =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/portable-model-set-probe");
        let (_, bundle) = build_authored_bundle_v2(&root).unwrap();
        let route = validate_all_derivations(&bundle).unwrap().remove(0);
        // Point the Model Set input at the workspace tree (another schema).
        let error = revalidate_with_bundle(&bundle, &route, |d| {
            let tree = workspace_input(d).unwrap().content_ref.clone();
            d.inputs
                .iter_mut()
                .find(|i| i.id == "models")
                .unwrap()
                .content_ref = tree;
        });
        assert!(error.is_err());
        // A third Model Set input is outside the bounded portable profile.
        let error = revalidate_with_bundle(&bundle, &route, |d| {
            let mut extra = d.inputs[0].clone();
            extra.id = "more".to_owned();
            d.inputs.push(extra.clone());
            extra.id = "third".to_owned();
            d.inputs.push(extra);
            d.inputs.sort_by(|a, b| a.id.cmp(&b.id));
        });
        assert!(error.is_err());
    }

    #[test]
    fn two_pinned_model_sets_are_validated_without_embedding_external_objects() {
        let root =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/portable-wan-animation");
        let (_, bundle) = build_authored_bundle_v2(&root).unwrap();
        let route = validate_all_derivations(&bundle).unwrap().remove(0);
        assert_eq!(route.model_sets.len(), 2);
        assert_eq!(route.derivation.inputs.len(), 3);
        for set in &route.model_sets {
            assert!(
                bundle
                    .descriptor(&ContentRef::parse(set.reference.clone()).unwrap())
                    .is_some()
            );
            for object in &set.manifest.objects {
                assert!(
                    bundle
                        .descriptor(&ContentRef::parse(object.digest.clone()).unwrap())
                        .is_none()
                );
            }
        }
        // Aliases must never overwrite the workspace or each other's input path.
        for invalid_id in ["workspace", "assets", "wan_models"] {
            assert!(
                revalidate_with_bundle(&bundle, &route, |d| {
                    d.inputs.iter_mut().find(|i| i.id == "software").unwrap().id =
                        invalid_id.to_owned();
                    d.inputs.sort_by(|a, b| a.id.cmp(&b.id));
                })
                .is_err()
            );
        }
    }

    fn revalidate_with_bundle(
        bundle: &ato_objects::PortableApplicationBundle,
        route: &ValidatedPortableApplication,
        mutate: impl FnOnce(&mut BoundDerivation),
    ) -> Result<(), PortableApplicationError> {
        let mut derivation = route.derivation.clone();
        mutate(&mut derivation);
        validate_initial_route(&route.contract, &route.application, &derivation)?;
        validated_model_sets(bundle, &derivation).map(|_| ())
    }

    #[test]
    fn a_bundle_pinned_to_an_affected_node_is_not_admitted() {
        // A sealed portable bundle is admitted by shape, digest and closure,
        // but never re-resolves its runtimes. The execution-time policy must
        // therefore be part of bundle validation: this is the only Rust check
        // that sees a `.capsule`'s selected Derivation before it runs.
        let root =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/portable-model-set-probe");
        let (_, mut bundle) = build_authored_bundle_v2(&root).unwrap();
        let reference = bundle.index.derivations[0].clone();

        let affected = replace_derivation(&mut bundle, &reference, |derivation| {
            derivation
                .runtimes
                .insert("node".to_owned(), "22.14.0".to_owned());
        });
        let error =
            validate_bundle_for_derivation(&bundle, &affected).expect_err("affected Node refused");
        assert!(
            format!("{error}").contains("runtime_version_not_patched"),
            "{error}"
        );

        let patched = replace_derivation(&mut bundle, &affected, |derivation| {
            derivation
                .runtimes
                .insert("node".to_owned(), "22.23.4".to_owned());
        });
        assert!(validate_bundle_for_derivation(&bundle, &patched).is_ok());

        let unverifiable = replace_derivation(&mut bundle, &patched, |derivation| {
            derivation
                .runtimes
                .insert("node".to_owned(), ">=22".to_owned());
        });
        let error = validate_bundle_for_derivation(&bundle, &unverifiable)
            .expect_err("unverifiable Node refused");
        assert!(
            format!("{error}").contains("runtime_version_unverifiable"),
            "{error}"
        );
    }

    #[test]
    fn an_authored_host_condition_is_bound_into_the_route_and_not_the_contract() {
        let root =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/portable-gpu-host-probe");
        let (_, bundle) = build_authored_bundle_v2(&root).unwrap();
        let routes = validate_all_derivations(&bundle).unwrap();
        let host = routes[0].derivation.requirements.host.as_ref().unwrap();
        assert_eq!(host.accelerators[0].min_vram_mib, 16_000);
        assert_eq!(host.min_memory_mib, Some(15_000));
        // The same tree and Contract without the condition: same K, other D.
        let plain = tempfile::tempdir().unwrap();
        for file in ["app.py", CAPSULE_FILE_NAME] {
            let text = fs::read_to_string(root.join(file)).unwrap();
            let text = match text.split_once("[derivation.host]") {
                Some((head, tail)) => {
                    format!("{head}{}", &tail[tail.find("[effects]").unwrap()..])
                }
                None => text,
            };
            fs::write(plain.path().join(file), text).unwrap();
        }
        let (_, without) = build_authored_bundle_v2(plain.path()).unwrap();
        assert_eq!(
            without.index.root_contract_ref,
            bundle.index.root_contract_ref
        );
        assert_ne!(without.index.derivations, bundle.index.derivations);
    }

    #[test]
    fn seeded_single_route_identities_survive_step_scoped_fields() {
        // Contract and Derivation refs published to staging Discover before a
        // step could carry runtimes, state or Bindings of its own.
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/discover-oss/memos");
        let (_, bundle) = build_authored_bundle_v2(&root).unwrap();
        assert_eq!(
            bundle.index.root_contract_ref,
            "sha256:64368f746f00ed7be9c5e6846c99639d19d402bdc4e96b022407dc3f8863908b"
        );
        assert_eq!(
            bundle.index.derivations,
            vec!["sha256:25fffed8e727f6716513f3846ff988ff0291fbca17e8725712a2a2684cb2d61d"]
        );
    }

    #[test]
    fn component_contract_keeps_logical_ports_and_requires_every_observation() {
        use ato_formation::verify::{RuntimeHttpObservation, RuntimeObservation, verify_runtime};
        let source = SERVICE_GROUP_TOML.replace(
            "[[derivation]]",
            r#"
[[contract.observation]]
id = "backend-health"
use = "ato.contract.http@1"
port = "backend.http"
path = "/health"
status = 200

[[derivation]]"#,
        );
        let root = authored_root(&source);
        let (_, bundle) = build_authored_bundle_v2(root.path()).unwrap();
        let route = validate_all_derivations(&bundle).unwrap().remove(0);
        let requirement = route
            .contract
            .requirements
            .iter()
            .find(|r| r.id == "backend-health")
            .unwrap();
        assert_eq!(requirement.port.as_deref(), Some("backend.http"));
        let mut observation = RuntimeObservation {
            input_refs: route.attempt_spec(None).input_refs,
            http: vec![RuntimeHttpObservation::from_response(
                "app.http", "GET", "/", 200, b"ok",
            )],
            instance_snapshot_ref: None,
            scenarios: Vec::new(),
            terminal: Vec::new(),
            tls: Vec::new(),
        };
        assert!(!verify_runtime(&route.contract, &observation).fully_satisfied());
        observation.http.push(RuntimeHttpObservation::from_response(
            "backend.http",
            "GET",
            "/health",
            503,
            b"down",
        ));
        assert!(!verify_runtime(&route.contract, &observation).fully_satisfied());
        observation.http[1] =
            RuntimeHttpObservation::from_response("backend.http", "GET", "/health", 200, b"ok");
        assert!(verify_runtime(&route.contract, &observation).fully_satisfied());
        // Same path on another logical Port cannot stand in for this component.
        observation.http[1].port = "app.http".to_owned();
        assert!(!verify_runtime(&route.contract, &observation).fully_satisfied());
        let bad_source = source.replace("port = \"backend.http\"", "port = \"undeclared.http\"");
        let bad_root = authored_root(&bad_source);
        assert!(build_authored_bundle_v2(bad_root.path()).is_err());
    }

    #[test]
    fn a_service_group_compiles_to_plain_steps_ports_and_scoped_references() {
        let route = group_route();
        assert_eq!(route.realization, PortableRealizationKind::OciServiceGroup);
        let derivation = &route.derivation;
        assert_eq!(
            derivation.runtimes,
            BTreeMap::from([(OCI_PLATFORM_RUNTIME.to_owned(), "linux/amd64".to_owned())])
        );
        assert_eq!(
            derivation
                .steps
                .iter()
                .map(|step| step.id.as_str())
                .collect::<Vec<_>>(),
            ["backend", "web"],
            "authored order is the start order"
        );
        assert_eq!(derivation.steps[0].state, ["data"]);
        assert_eq!(derivation.steps[0].bindings, ["admin_secret"]);
        assert!(derivation.steps[1].state.is_empty() && derivation.steps[1].bindings.is_empty());
        let ports = derivation
            .ports
            .iter()
            .map(|port| (port.id.as_str(), port.protocol.as_str(), port.from.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(
            ports,
            [
                ("backend.http", TCP_PROTOCOL, "backend"),
                ("app.http", HTTP_PROTOCOL, "web"),
            ]
        );
    }

    #[test]
    fn a_single_step_route_refuses_step_scoped_fields() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/discover-oss/memos");
        let (_, bundle) = build_authored_bundle_v2(&root).unwrap();
        let route = validate_all_derivations(&bundle).unwrap().remove(0);
        for mutate in [
            (|d: &mut BoundDerivation| {
                d.steps[0]
                    .runtimes
                    .insert(OCI_IMAGE_RUNTIME.to_owned(), "x@sha256:0".to_owned());
            }) as fn(&mut BoundDerivation),
            |d| d.steps[0].state.push("data".to_owned()),
            |d| d.steps[0].bindings.push("secret".to_owned()),
        ] {
            assert!(revalidate(&route, mutate).is_err());
        }
    }

    #[test]
    fn the_group_profile_refuses_every_unmodelled_or_widened_shape() {
        let route = group_route();
        // Each case below must be refused for its own reason, not because the
        // untouched group already was.
        assert_eq!(
            revalidate(&route, |_| {}).unwrap(),
            PortableRealizationKind::OciServiceGroup
        );
        type Mutation = fn(&mut BoundDerivation);
        let cases: Vec<(&str, Mutation)> = vec![
            ("one step", |d| {
                d.steps.truncate(1);
                d.ports.retain(|port| port.from == "backend");
            }),
            ("five steps", |d| {
                for index in 0..3 {
                    let mut step = d.steps[1].clone();
                    step.id = format!("extra{index}");
                    step.state.clear();
                    step.bindings.clear();
                    step.runtimes
                        .insert(OCI_CPU_MILLIS_RUNTIME.to_owned(), "100".to_owned());
                    let mut port = d.ports[0].clone();
                    port.id = format!("extra{index}.tcp");
                    port.from = step.id.clone();
                    d.steps.push(step);
                    d.ports.push(port);
                }
            }),
            ("not a DNS label", |d| {
                d.steps[0].id = "back.end".to_owned();
                d.ports[0].from = "back.end".to_owned();
            }),
            ("unpinned image", |d| {
                d.steps[0].runtimes.insert(
                    OCI_IMAGE_RUNTIME.to_owned(),
                    "traefik/whoami:latest".to_owned(),
                );
            }),
            ("aggregate CPU", |d| {
                d.steps[1]
                    .runtimes
                    .insert(OCI_CPU_MILLIS_RUNTIME.to_owned(), "3000".to_owned());
            }),
            ("unmodelled runtime", |d| {
                d.steps[0]
                    .runtimes
                    .insert("oci.privileged".to_owned(), "true".to_owned());
            }),
            ("route-wide image", |d| {
                d.runtimes
                    .insert(OCI_IMAGE_RUNTIME.to_owned(), "x".to_owned());
            }),
            ("state shared by two services", |d| {
                d.steps[1].state.push("data".to_owned());
            }),
            ("state visible to nobody", |d| d.steps[0].state.clear()),
            ("Binding shared by two services", |d| {
                d.steps[1].bindings.push("admin_secret".to_owned());
            }),
            ("Binding visible to nobody", |d| d.steps[0].bindings.clear()),
            ("Binding env collision in one service", |d| {
                d.steps[0].env.insert(
                    binding_environment_name("admin_secret"),
                    "shadow".to_owned(),
                );
            }),
            ("state over the workspace", |d| {
                d.steps[0]
                    .runtimes
                    .insert(OCI_WORKSPACE_MOUNT_RUNTIME.to_owned(), "/data".to_owned());
            }),
            ("no Surface Port", |d| d.ports[1].id = "web.http".to_owned()),
            ("HTTP internal Port", |d| {
                d.ports[0].protocol = HTTP_PROTOCOL.to_owned()
            }),
            ("Port from an undeclared service", |d| {
                d.ports[0].from = "ghost".to_owned()
            }),
            ("service without a Port", |d| {
                d.ports[0].from = "web".to_owned()
            }),
            ("non-pure effects", |d| {
                d.effects = EffectClass::NonRepeatable
            }),
        ];
        for (name, mutate) in cases {
            assert!(revalidate(&route, mutate).is_err(), "{name} was admitted");
        }
    }

    #[test]
    fn env_names_are_scoped_per_service_and_the_report_says_so() {
        let route = group_route();
        let reports = crate::validator_agent::tests_support::route_reports(&[route]).unwrap();
        let services = &reports[0].services;
        assert_eq!(reports[0].realization, "oci_service_group");
        assert_eq!(reports[0].port, "app.http");
        assert!(reports[0].guest_port.is_none());
        assert_eq!(services[0].env["SHARED"], "backend");
        assert_eq!(services[1].env["SHARED"], "web");
        assert_eq!(services[0].ports[0].exposure, "internal");
        assert_eq!(services[1].ports[0].exposure, "surface");
        assert_eq!(services[0].bindings, ["admin_secret"]);
    }

    #[test]
    fn sparse_v4_transport_keeps_datasette_contract_and_derivations() {
        let (_, bundle) =
            build_dynamic_process_oci_bundle(&datasette_fixture_root(), &datasette_spec()).unwrap();
        let original = validate_all_derivations(&bundle).unwrap();
        let wheel = original[0]
            .tree
            .entries
            .iter()
            .find(|entry| entry.path.ends_with(".whl"))
            .unwrap();
        let wheel_ref = wheel.content_ref.clone();
        let (bytes, _) = crate::portability_export::repack_portable_dependencies(
            &bundle,
            ato_objects::PortableDependencyProfile::Thin,
            &BTreeMap::from([(
                wheel_ref.clone(),
                vec!["https://files.pythonhosted.org/fixed.whl".to_owned()],
            )]),
        )
        .unwrap();
        let decoded = decode_portable_application_bundle(&bytes).unwrap();
        let sparse = validate_all_derivations(&decoded).unwrap();
        assert_eq!(original[0].contract_ref, sparse[0].contract_ref);
        assert_eq!(
            original
                .iter()
                .map(|route| &route.derivation_ref)
                .collect::<Vec<_>>(),
            sparse
                .iter()
                .map(|route| &route.derivation_ref)
                .collect::<Vec<_>>()
        );

        let mut missing = decoded.clone();
        missing
            .portability
            .as_mut()
            .unwrap()
            .external_objects
            .clear();
        assert!(encode_portable_application_bundle(&missing).is_err());

        let mut false_offline = decoded;
        false_offline.portability.as_mut().unwrap().profile =
            ato_objects::PortableDependencyProfile::Offline;
        assert!(matches!(
            encode_portable_application_bundle(&false_offline),
            Err(PortableBundleError::OfflineExternalObject(_))
        ));
    }

    #[test]
    fn repacking_order_and_profile_do_not_change_semantic_refs() {
        let (_, bundle) =
            build_dynamic_process_oci_bundle(&datasette_fixture_root(), &datasette_spec()).unwrap();
        let route = validate_all_derivations(&bundle).unwrap();
        let wheel = route[0]
            .tree
            .entries
            .iter()
            .find(|entry| entry.path.ends_with(".whl"))
            .unwrap();
        let sources = BTreeMap::from([(
            wheel.content_ref.clone(),
            vec!["https://files.pythonhosted.org/fixed.whl".to_owned()],
        )]);
        let (_, thin) = crate::portability_export::repack_portable_dependencies(
            &bundle,
            ato_objects::PortableDependencyProfile::Thin,
            &sources,
        )
        .unwrap();
        let (_, cached) = crate::portability_export::repack_portable_dependencies(
            &bundle,
            ato_objects::PortableDependencyProfile::Cached,
            &sources,
        )
        .unwrap();
        assert_eq!(thin.index.root_contract_ref, cached.index.root_contract_ref);
        assert_eq!(thin.index.derivations, cached.index.derivations);

        let (_, thin_again) = crate::portability_export::repack_portable_dependencies(
            &thin,
            ato_objects::PortableDependencyProfile::Thin,
            &sources,
        )
        .unwrap();
        let (_, cached_again) = crate::portability_export::repack_portable_dependencies(
            &cached,
            ato_objects::PortableDependencyProfile::Cached,
            &sources,
        )
        .unwrap();
        assert_eq!(
            thin.index.root_contract_ref,
            thin_again.index.root_contract_ref
        );
        assert_eq!(thin.index.derivations, thin_again.index.derivations);
        assert_eq!(
            cached.index.root_contract_ref,
            cached_again.index.root_contract_ref
        );
        assert_eq!(cached.index.derivations, cached_again.index.derivations);

        let differently_ordered_sources = BTreeMap::from([(
            wheel.content_ref.clone(),
            vec![
                "https://files.pythonhosted.org/second.whl".to_owned(),
                "https://files.pythonhosted.org/first.whl".to_owned(),
            ],
        )]);
        let (_, reordered) = crate::portability_export::repack_portable_dependencies(
            &bundle,
            ato_objects::PortableDependencyProfile::Thin,
            &differently_ordered_sources,
        )
        .unwrap();
        assert_eq!(
            thin.index.root_contract_ref,
            reordered.index.root_contract_ref
        );
        assert_eq!(thin.index.derivations, reordered.index.derivations);
    }

    #[test]
    fn embedded_wheel_tamper_and_omission_fail_before_route_selection() {
        let (_, bundle) =
            build_dynamic_process_oci_bundle(&datasette_fixture_root(), &datasette_spec()).unwrap();
        let (_, cached) = crate::portability_export::repack_portable_dependencies(
            &bundle,
            ato_objects::PortableDependencyProfile::Cached,
            &BTreeMap::new(),
        )
        .unwrap();
        let route = validate_all_derivations(&cached).unwrap();
        let wheel = route[0]
            .tree
            .entries
            .iter()
            .find(|entry| entry.path.ends_with(".whl"))
            .unwrap();
        let mut tampered = cached.clone();
        let payload = tampered
            .payloads
            .iter_mut()
            .find(|payload| payload.reference == wheel.content_ref)
            .unwrap();
        payload.bytes = base64::engine::general_purpose::STANDARD.encode(b"wrong wheel");
        assert!(encode_portable_application_bundle(&tampered).is_err());

        let mut missing = cached;
        missing
            .payloads
            .retain(|payload| payload.reference != wheel.content_ref);
        assert!(encode_portable_application_bundle(&missing).is_err());
    }

    fn route_ref(bundle: &PortableApplicationBundle, kind: PortableRealizationKind) -> String {
        validate_all_derivations(bundle)
            .unwrap()
            .into_iter()
            .find(|route| route.realization == kind)
            .unwrap()
            .derivation_ref
            .to_string()
    }

    fn derivation(bundle: &PortableApplicationBundle, reference: &str) -> BoundDerivation {
        let reference = ContentRef::parse(reference).unwrap();
        serde_json::from_slice(&bundle.payload_bytes(&reference).unwrap()).unwrap()
    }

    fn add_derivation(
        bundle: &mut PortableApplicationBundle,
        derivation: &BoundDerivation,
    ) -> String {
        let bytes = serde_jcs::to_vec(derivation).unwrap();
        let reference = bundle_sha256(&bytes);
        bundle.index.objects.push(PortableBundleObjectDescriptor {
            reference: reference.clone(),
            kind: PortableBundleObjectKind::Structured,
            schema: Some(BOUND_DERIVATION_SCHEMA.to_owned()),
            size: bytes.len() as u64,
        });
        bundle
            .index
            .objects
            .sort_by(|left, right| left.reference.cmp(&right.reference));
        bundle.payloads.push(PortableBundlePayload {
            reference: reference.clone(),
            bytes: base64::engine::general_purpose::STANDARD.encode(bytes),
        });
        bundle
            .payloads
            .sort_by(|left, right| left.reference.cmp(&right.reference));
        bundle.index.derivations.push(reference.clone());
        bundle.index.derivations.sort();
        reference
    }

    fn remove_derivation(bundle: &mut PortableApplicationBundle, reference: &str) {
        bundle.index.derivations.retain(|value| value != reference);
        bundle
            .index
            .objects
            .retain(|value| value.reference != reference);
        bundle.payloads.retain(|value| value.reference != reference);
    }

    fn replace_derivation(
        bundle: &mut PortableApplicationBundle,
        reference: &str,
        mutate: impl FnOnce(&mut BoundDerivation),
    ) -> String {
        let mut value = derivation(bundle, reference);
        mutate(&mut value);
        remove_derivation(bundle, reference);
        add_derivation(bundle, &value)
    }

    fn fixture_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/interop-static-k")
    }

    fn cached_static_v4_bundle() -> PortableApplicationBundle {
        let (_, bundle) = build_static_bundle(&fixture_root(), "Ato portability proof").unwrap();
        crate::portability_export::repack_portable_dependencies(
            &bundle,
            ato_objects::PortableDependencyProfile::Cached,
            &BTreeMap::new(),
        )
        .unwrap()
        .1
    }

    fn saved_instance_snapshot() -> (
        crate::instance_snapshot::InstanceSnapshotV1,
        BTreeMap<String, Vec<u8>>,
    ) {
        let saved_data = br#"{"todos":["one","two"]}"#.to_vec();
        let asset = b"portable-photo-bytes".to_vec();
        let saved_data_ref = bundle_sha256(&saved_data);
        let asset_ref = bundle_sha256(&asset);
        (
            crate::instance_snapshot::InstanceSnapshotV1 {
                schema: crate::instance_snapshot::INSTANCE_SNAPSHOT_SCHEMA.to_owned(),
                resources: vec![crate::instance_snapshot::InstanceSnapshotResourceV1 {
                    slot: "main".to_owned(),
                    protocol: "ato.data.json@1".to_owned(),
                    content_ref: saved_data_ref.clone(),
                    save: None,
                }],
                assets: vec![crate::instance_snapshot::InstanceSnapshotAssetV1 {
                    alias: "asset-1".to_owned(),
                    content_ref: asset_ref.clone(),
                    filename: "photo.jpg".to_owned(),
                    content_type: "image/jpeg".to_owned(),
                    size: asset.len() as u64,
                }],
                asset_bindings: vec![],
            },
            BTreeMap::from([(saved_data_ref, saved_data), (asset_ref, asset)]),
        )
    }

    fn filesystem_state_snapshot() -> (
        crate::instance_snapshot::InstanceSnapshotV1,
        BTreeMap<String, Vec<u8>>,
    ) {
        let mut archive = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut archive);
            let mut header = tar::Header::new_ustar();
            header.set_size(5);
            header.set_mode(0o644);
            header.set_mtime(0);
            header.set_uid(0);
            header.set_gid(0);
            header.set_entry_type(tar::EntryType::Regular);
            builder
                .append_data(&mut header, "saved.txt", std::io::Cursor::new(b"saved"))
                .unwrap();
            builder.finish().unwrap();
        }
        let reference = bundle_sha256(&archive);
        (
            crate::instance_snapshot::InstanceSnapshotV1 {
                schema: crate::instance_snapshot::INSTANCE_SNAPSHOT_SCHEMA.to_owned(),
                resources: vec![crate::instance_snapshot::InstanceSnapshotResourceV1 {
                    slot: "data".to_owned(),
                    protocol: STATE_FILESYSTEM_PROTOCOL.to_owned(),
                    content_ref: reference.clone(),
                    save: None,
                }],
                assets: vec![],
                asset_bindings: vec![],
            },
            BTreeMap::from([(reference, archive)]),
        )
    }

    #[test]
    fn saved_snapshot_changes_k_without_changing_the_derivation() {
        let source = cached_static_v4_bundle();
        let original_contract = source.index.root_contract_ref.clone();
        let original_derivations = source.index.derivations.clone();
        let (snapshot, content) = saved_instance_snapshot();

        let (bytes, saved) =
            crate::instance_snapshot::attach_instance_snapshot(&source, snapshot, &content)
                .unwrap();
        let (_, validated) = validate_bytes_all(&bytes).unwrap();

        assert_ne!(saved.index.root_contract_ref, original_contract);
        assert_eq!(saved.index.derivations, original_derivations);
        assert!(validated.iter().all(|route| {
            route
                .instance_snapshot_ref
                .as_ref()
                .map(ToString::to_string)
                == saved.index.instance_snapshot_ref
        }));
    }

    #[test]
    fn saved_snapshot_export_is_deterministic() {
        let source = cached_static_v4_bundle();
        let (snapshot, content) = saved_instance_snapshot();

        let first =
            crate::instance_snapshot::attach_instance_snapshot(&source, snapshot.clone(), &content)
                .unwrap()
                .0;
        let second =
            crate::instance_snapshot::attach_instance_snapshot(&source, snapshot, &content)
                .unwrap()
                .0;

        assert_eq!(first, second);
    }

    #[test]
    fn replacing_saved_snapshot_mints_new_k_and_prunes_old_state() {
        let source = cached_static_v4_bundle();
        let (first_snapshot, first_content) = saved_instance_snapshot();
        let old_resource_ref = first_snapshot.resources[0].content_ref.clone();
        let (_, first) = crate::instance_snapshot::attach_instance_snapshot(
            &source,
            first_snapshot,
            &first_content,
        )
        .unwrap();
        let old_snapshot_ref = first.index.instance_snapshot_ref.clone().unwrap();

        let (mut next_snapshot, mut next_content) = saved_instance_snapshot();
        next_content.remove(&old_resource_ref);
        let next_saved_data = br#"{"todos":["one","two","three"]}"#.to_vec();
        let next_saved_data_ref = bundle_sha256(&next_saved_data);
        next_snapshot.resources[0].content_ref = next_saved_data_ref.clone();
        next_content.insert(next_saved_data_ref, next_saved_data);

        let (_, next) = crate::instance_snapshot::attach_instance_snapshot(
            &first,
            next_snapshot,
            &next_content,
        )
        .unwrap();

        assert_ne!(next.index.root_contract_ref, first.index.root_contract_ref);
        assert_eq!(next.index.derivations, first.index.derivations);
        assert!(!next.index.objects.iter().any(|object| {
            object.reference == old_snapshot_ref || object.reference == old_resource_ref
        }));
    }

    #[test]
    fn saved_snapshot_rejects_missing_declared_content() {
        let source = cached_static_v4_bundle();
        let (snapshot, mut content) = saved_instance_snapshot();
        content.pop_first();

        let error = crate::instance_snapshot::attach_instance_snapshot(&source, snapshot, &content)
            .unwrap_err();

        assert!(error.to_string().contains("content map must equal"));
    }

    #[test]
    fn saved_snapshot_rejects_content_with_the_wrong_digest() {
        let source = cached_static_v4_bundle();
        let (snapshot, mut content) = saved_instance_snapshot();
        let bytes = content.values_mut().next().unwrap();
        bytes.push(b'!');

        let error = crate::instance_snapshot::attach_instance_snapshot(&source, snapshot, &content)
            .unwrap_err();

        assert!(
            error
                .to_string()
                .contains("do not match declared reference")
        );
    }

    #[test]
    fn saved_snapshot_rejects_noncanonical_data_json() {
        let source = cached_static_v4_bundle();
        let (mut snapshot, mut content) = saved_instance_snapshot();
        content.remove(&snapshot.resources[0].content_ref);
        let bytes = br#"{"b":1,"a":2}"#.to_vec();
        let reference = bundle_sha256(&bytes);
        snapshot.resources[0].content_ref = reference.clone();
        content.insert(reference, bytes);

        let error = crate::instance_snapshot::attach_instance_snapshot(&source, snapshot, &content)
            .unwrap_err();

        assert!(error.to_string().contains("JSON must be canonical"));
    }

    #[test]
    fn saved_snapshot_rejects_unsorted_browser_state() {
        let source = cached_static_v4_bundle();
        let (mut snapshot, mut content) = saved_instance_snapshot();
        content.remove(&snapshot.resources[0].content_ref);
        let bytes =
            br#"{"local_storage":[{"key":"z","value":"1"},{"key":"a","value":"2"}],"version":1}"#
                .to_vec();
        let reference = bundle_sha256(&bytes);
        snapshot.resources[0].protocol = "ato.browser-instance-state@1".to_owned();
        snapshot.resources[0].content_ref = reference.clone();
        content.insert(reference, bytes);

        let error = crate::instance_snapshot::attach_instance_snapshot(&source, snapshot, &content)
            .unwrap_err();

        assert!(error.to_string().contains("sorted unique keys"));
    }

    #[test]
    fn saved_snapshot_requires_v4_transport() {
        let (_, source) = build_static_bundle(&fixture_root(), "Ato portability proof").unwrap();
        let (snapshot, content) = saved_instance_snapshot();

        let error = crate::instance_snapshot::attach_instance_snapshot(&source, snapshot, &content)
            .unwrap_err();

        assert!(error.to_string().contains("require portable bundle v4"));
    }

    #[test]
    fn dependency_repack_keeps_saved_snapshot_k_and_derivation() {
        let source = cached_static_v4_bundle();
        let (snapshot, content) = saved_instance_snapshot();
        let (_, saved) =
            crate::instance_snapshot::attach_instance_snapshot(&source, snapshot, &content)
                .unwrap();

        let (_, offline) = crate::portability_export::repack_portable_dependencies(
            &saved,
            ato_objects::PortableDependencyProfile::Offline,
            &BTreeMap::new(),
        )
        .unwrap();

        assert_eq!(
            offline.index.root_contract_ref,
            saved.index.root_contract_ref
        );
        assert_eq!(offline.index.derivations, saved.index.derivations);
        assert_eq!(
            offline.index.instance_snapshot_ref,
            saved.index.instance_snapshot_ref
        );
    }

    fn multi_fixture_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/interop-multi-derivation")
    }

    fn authored_multi_process_fixture_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/portable-multi-process-authored")
    }

    pub(super) fn datasette_fixture_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/interop-datasette")
    }

    fn portable_todo_fixture_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/portable-todo-assets")
    }

    #[test]
    fn v2_authoring_compiles_multiple_process_routes_without_label_identity() {
        let source = authored_multi_process_fixture_root();
        let (bytes, bundle) = build_authored_bundle_v2(&source).unwrap();
        let routes = validate_all_derivations(&bundle).unwrap();
        assert_eq!(routes.len(), 2);
        assert!(
            routes
                .iter()
                .all(|route| route.realization == PortableRealizationKind::LocalProcess)
        );
        assert_ne!(routes[0].derivation_ref, routes[1].derivation_ref);
        assert!(
            routes
                .iter()
                .all(|route| route.contract_ref.as_str() == bundle.index.root_contract_ref)
        );

        let renamed = tempfile::tempdir().unwrap();
        fs::write(
            renamed.path().join("app.py"),
            fs::read(source.join("app.py")).unwrap(),
        )
        .unwrap();
        let manifest = fs::read_to_string(source.join(CAPSULE_FILE_NAME))
            .unwrap()
            .replace("python-a", "route-one")
            .replace("python-b", "route-two");
        fs::write(renamed.path().join(CAPSULE_FILE_NAME), manifest).unwrap();
        let (renamed_bytes, renamed_bundle) = build_authored_bundle_v2(renamed.path()).unwrap();

        assert_eq!(renamed_bytes, bytes);
        assert_eq!(
            renamed_bundle.index.root_contract_ref,
            bundle.index.root_contract_ref
        );
        assert_eq!(renamed_bundle.index.derivations, bundle.index.derivations);
    }

    pub(super) fn datasette_spec() -> PortableDynamicBundleSpec {
        PortableDynamicBundleSpec {
            title: "Datasette catalog".to_owned(),
            surface_path: "/".to_owned(),
            guest_port: 8000,
            process: PortableExecutionSpec {
                runtimes: BTreeMap::from([(PYTHON_RUNTIME.to_owned(), "3.12".to_owned())]),
                argv: vec!["python3".to_owned(), "bootstrap.py".to_owned()],
                cwd: ".".to_owned(),
                env: BTreeMap::new(),
            },
            oci: PortableExecutionSpec {
                runtimes: BTreeMap::from([
                    (
                        OCI_IMAGE_RUNTIME.to_owned(),
                        format!("docker.io/example/datasette@sha256:{}", "ab".repeat(32)),
                    ),
                    (OCI_PLATFORM_RUNTIME.to_owned(), "linux/amd64".to_owned()),
                    (OCI_MEMORY_BYTES_RUNTIME.to_owned(), "268435456".to_owned()),
                    (OCI_CPU_MILLIS_RUNTIME.to_owned(), "1000".to_owned()),
                    (OCI_PIDS_LIMIT_RUNTIME.to_owned(), "128".to_owned()),
                ]),
                argv: vec!["datasette".to_owned(), "/app/catalog.db".to_owned()],
                cwd: ".".to_owned(),
                env: BTreeMap::new(),
            },
            filesystem_state: None,
            bindings: Vec::new(),
            requirements: vec![
                PortableHttpRequirementSpec {
                    id: "entry".to_owned(),
                    port: None,
                    path: "/".to_owned(),
                    status: 200,
                    body_digest: None,
                },
                PortableHttpRequirementSpec {
                    id: "rows".to_owned(),
                    port: None,
                    path: "/catalog/items.json?_shape=array&_sort=id".to_owned(),
                    status: 200,
                    body_digest: Some(format!("sha256:{}", "cd".repeat(32))),
                },
            ],
        }
    }

    #[test]
    fn fixture_build_is_deterministic_and_fully_validated() {
        let (left, _) = build_static_bundle(&fixture_root(), "Ato portability proof").unwrap();
        let (right, _) = build_static_bundle(&fixture_root(), "Ato portability proof").unwrap();
        assert_eq!(left, right);

        let (_, validated) = validate_bytes(&left).unwrap();
        assert_eq!(
            validated.contract_ref.as_str(),
            validated.contract.contract_ref().unwrap()
        );
        assert_eq!(validated.application.surfaces.len(), 1);
        assert_eq!(
            validated
                .tree
                .entries
                .iter()
                .map(|entry| entry.path.as_str())
                .collect::<Vec<_>>(),
            vec!["index.html", "proof.txt"]
        );
    }

    #[test]
    fn portable_todo_fixture_is_deterministic_and_fully_validated() {
        let (left, bundle) =
            build_static_bundle(&portable_todo_fixture_root(), "Portable Todo").unwrap();
        let (right, _) =
            build_static_bundle(&portable_todo_fixture_root(), "Portable Todo").unwrap();
        assert_eq!(left, right);
        let validated = validate_bundle(&bundle).unwrap();
        assert_eq!(validated.application.title, "Portable Todo");
        assert_eq!(validated.realization, PortableRealizationKind::StaticWeb);
    }

    #[test]
    fn preset_single_html_build_is_deterministic_and_fully_validated() {
        use ato_formation::preset::{AppPreset, synthesize_authoring};

        let tree = tempfile::tempdir().unwrap();
        fs::write(
            tree.path().join("index.html"),
            "<!doctype html><h1>Preset app</h1>",
        )
        .unwrap();
        let draft = synthesize_authoring(AppPreset::SingleHtml);
        let (left, bundle) = build_static_bundle_with_draft(
            tree.path(),
            "Preset app",
            PORTABLE_TREE_SCHEMA,
            draft.clone(),
        )
        .unwrap();
        let (right, _) =
            build_static_bundle_with_draft(tree.path(), "Preset app", PORTABLE_TREE_SCHEMA, draft)
                .unwrap();
        assert_eq!(
            left, right,
            "the same tree and preset must pack identically"
        );
        let validated = validate_bundle(&bundle).unwrap();
        assert_eq!(validated.application.title, "Preset app");
        assert_eq!(validated.realization, PortableRealizationKind::StaticWeb);
        assert_eq!(
            validated
                .tree
                .entries
                .iter()
                .map(|entry| entry.path.as_str())
                .collect::<Vec<_>>(),
            vec!["index.html"]
        );
    }

    #[test]
    fn preset_static_files_preset_carries_the_whole_tree() {
        use ato_formation::preset::{AppPreset, synthesize_authoring};

        let tree = tempfile::tempdir().unwrap();
        fs::write(
            tree.path().join("index.html"),
            "<!doctype html><h1>Site</h1>",
        )
        .unwrap();
        fs::write(tree.path().join("style.css"), "h1 { color: red }").unwrap();
        let (bytes, bundle) = build_static_bundle_with_draft(
            tree.path(),
            "Site",
            PORTABLE_TREE_SCHEMA,
            synthesize_authoring(AppPreset::StaticFiles),
        )
        .unwrap();
        let (_, validated) = validate_bytes(&bytes).unwrap();
        assert_eq!(validated.realization, PortableRealizationKind::StaticWeb);
        assert_eq!(
            validated
                .tree
                .entries
                .iter()
                .map(|entry| entry.path.as_str())
                .collect::<Vec<_>>(),
            vec!["index.html", "style.css"]
        );
        let (again, _) = build_static_bundle_with_draft(
            tree.path(),
            "Site",
            PORTABLE_TREE_SCHEMA,
            synthesize_authoring(AppPreset::StaticFiles),
        )
        .unwrap();
        assert_eq!(
            bytes, again,
            "the same tree and preset must pack identically"
        );
        assert!(bundle.index.root_contract_ref.starts_with("sha256:"));
    }

    /// A Preset is a synthesizer of the same authoring pair an author can write
    /// by hand, so the two frontends must form one Capsule, not two.
    #[test]
    fn preset_draft_binds_the_same_contract_as_a_hand_written_manifest() {
        use ato_formation::preset::{AppPreset, synthesize_authoring};

        const MANIFEST: &str = r#"schema = "ato.capsule/1"

[[input]]
id = "workspace"
use = "ato.workspace@1"
path = "."

[[derive.step]]
id = "site"
use = "ato.browser@1"
op = "serve"
source = "workspace"
entry = "index.html"
spa_fallback = false

[[port]]
id = "app.http"
use = "ato.http@1"
from = "site"

[[contract.require]]
id = "root"
use = "ato.contract.http@1"
port = "app.http"
method = "GET"
path = "/"

[contract.require.expect]
status = 200

[[contract.require]]
id = "source-identity"
use = "ato.contract.workspace@1"
input = "workspace"

[contract.require.expect]
digest = "capture"
"#;

        let preset_tree = tempfile::tempdir().unwrap();
        fs::write(
            preset_tree.path().join("index.html"),
            "<!doctype html><h1>Same app</h1>",
        )
        .unwrap();
        let handwritten_tree = tempfile::tempdir().unwrap();
        fs::write(
            handwritten_tree.path().join("index.html"),
            "<!doctype html><h1>Same app</h1>",
        )
        .unwrap();
        fs::write(handwritten_tree.path().join(CAPSULE_FILE_NAME), MANIFEST).unwrap();

        let (preset_bytes, preset_bundle) = build_static_bundle_with_draft(
            preset_tree.path(),
            "Same app",
            PORTABLE_TREE_SCHEMA,
            synthesize_authoring(AppPreset::SingleHtml),
        )
        .unwrap();
        let (hand_bytes, hand_bundle) =
            build_static_bundle(handwritten_tree.path(), "Same app").unwrap();
        assert_eq!(
            preset_bundle.index.root_contract_ref, hand_bundle.index.root_contract_ref,
            "a Preset and a manifest that say the same thing must form the same Contract"
        );
        assert_eq!(
            preset_bundle.index.derivations,
            hand_bundle.index.derivations
        );
        assert_eq!(preset_bytes, hand_bytes);
    }

    #[test]
    fn materialization_recomputes_every_file_identity() {
        let (bytes, _) = build_static_bundle(&fixture_root(), "Ato portability proof").unwrap();
        let (bundle, validated) = validate_bytes(&bytes).unwrap();
        let parent = tempfile::tempdir().unwrap();
        let destination = parent.path().join("app");
        materialize_tree(&bundle, &validated, &destination).unwrap();
        assert_eq!(
            fs::read(destination.join("proof.txt")).unwrap(),
            b"ato-k-interop-v1\n"
        );

        fs::write(destination.join("proof.txt"), b"tampered\n").unwrap();
        assert!(verify_materialized_tree(&validated, &destination).is_err());
    }

    #[test]
    fn local_server_returns_the_exact_proof_body() {
        let (bytes, _) = build_static_bundle(&fixture_root(), "Ato portability proof").unwrap();
        let (bundle, validated) = validate_bytes(&bytes).unwrap();
        let parent = tempfile::tempdir().unwrap();
        let destination = parent.path().join("app");
        materialize_tree(&bundle, &validated, &destination).unwrap();
        let server = StaticApplicationServer::start(&destination, &validated).unwrap();
        let mut stream = TcpStream::connect(server.address()).unwrap();
        stream
            .write_all(b"GET /proof.txt HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).unwrap();
        assert!(response.starts_with(b"HTTP/1.1 200 OK\r\n"));
        assert!(response.ends_with(b"ato-k-interop-v1\n"));
    }

    #[test]
    fn local_static_server_restores_and_tracks_browser_state() {
        let (bytes, _) =
            build_static_bundle(&portable_todo_fixture_root(), "Portable Todo").unwrap();
        let (bundle, validated) = validate_bytes(&bytes).unwrap();
        let parent = tempfile::tempdir().unwrap();
        let destination = parent.path().join("app");
        materialize_tree(&bundle, &validated, &destination).unwrap();
        let server = StaticApplicationServer::start_with_state(
            &destination,
            &validated,
            Some(StaticApplicationState {
                persistence_token: "test-token".to_owned(),
                local_storage: BTreeMap::from([(
                    "portable-todo-v1".to_owned(),
                    r#"{"todos":["one"],"photo":null}"#.to_owned(),
                )]),
                assets: Vec::new(),
            }),
        )
        .unwrap();
        let mut entry_stream = TcpStream::connect(server.address()).unwrap();
        entry_stream
            .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut entry_response = Vec::new();
        entry_stream.read_to_end(&mut entry_response).unwrap();
        let update = serde_json::json!({
            "local_storage": {
                "portable-todo-v1": r#"{"todos":["one","two"],"photo":null}"#
            }
        });
        let update = serde_json::to_vec(&update).unwrap();
        let mut update_stream = TcpStream::connect(server.address()).unwrap();
        write!(
            update_stream,
            "POST /__ato/instance-state/local-storage HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nX-Ato-State-Token: test-token\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            update.len()
        )
        .unwrap();
        update_stream.write_all(&update).unwrap();
        let mut update_response = Vec::new();
        update_stream.read_to_end(&mut update_response).unwrap();

        assert!(
            String::from_utf8(entry_response)
                .unwrap()
                .contains("window.__atoLocalStateFlush=persist")
        );
        assert!(update_response.starts_with(b"HTTP/1.1 200 OK\r\n"));
        assert_eq!(
            server.local_storage().unwrap().unwrap(),
            BTreeMap::from([(
                "portable-todo-v1".to_owned(),
                r#"{"todos":["one","two"],"photo":null}"#.to_owned()
            )])
        );
    }

    #[test]
    fn local_static_server_rejects_browser_state_without_the_run_token() {
        let (bytes, _) =
            build_static_bundle(&portable_todo_fixture_root(), "Portable Todo").unwrap();
        let (bundle, validated) = validate_bytes(&bytes).unwrap();
        let parent = tempfile::tempdir().unwrap();
        let destination = parent.path().join("app");
        materialize_tree(&bundle, &validated, &destination).unwrap();
        let initial = BTreeMap::from([("portable-todo-v1".to_owned(), "original".to_owned())]);
        let server = StaticApplicationServer::start_with_state(
            &destination,
            &validated,
            Some(StaticApplicationState {
                persistence_token: "test-token".to_owned(),
                local_storage: initial.clone(),
                assets: Vec::new(),
            }),
        )
        .unwrap();
        let update = serde_json::to_vec(&serde_json::json!({
            "local_storage": {"portable-todo-v1": "changed"}
        }))
        .unwrap();
        let mut stream = TcpStream::connect(server.address()).unwrap();
        write!(
            stream,
            "POST /__ato/instance-state/local-storage HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            update.len()
        )
        .unwrap();
        stream.write_all(&update).unwrap();
        // An early authorization rejection need not consume the request body.
        // Read the complete response headers before the peer closes that body.
        let mut response = Vec::new();
        while !response.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            stream.read_exact(&mut byte).unwrap();
            response.push(byte[0]);
            assert!(response.len() <= 8192);
        }

        assert!(response.starts_with(b"HTTP/1.1 403 Forbidden\r\n"));
        assert_eq!(server.local_storage().unwrap().unwrap(), initial);
    }

    #[test]
    fn local_static_server_serves_restored_asset_bytes() {
        let (bytes, _) =
            build_static_bundle(&portable_todo_fixture_root(), "Portable Todo").unwrap();
        let (bundle, validated) = validate_bytes(&bytes).unwrap();
        let parent = tempfile::tempdir().unwrap();
        let destination = parent.path().join("app");
        materialize_tree(&bundle, &validated, &destination).unwrap();
        let asset_id = "ast_01ARZ3NDEKTSV4RRFFQ69G5FAV";
        let server = StaticApplicationServer::start_with_state(
            &destination,
            &validated,
            Some(StaticApplicationState {
                persistence_token: "test-token".to_owned(),
                local_storage: BTreeMap::new(),
                assets: vec![StaticApplicationAsset {
                    asset_id: asset_id.to_owned(),
                    filename: "photo.png".to_owned(),
                    content_type: "image/png".to_owned(),
                    bytes: b"restored-image".to_vec(),
                }],
            }),
        )
        .unwrap();
        let mut stream = TcpStream::connect(server.address()).unwrap();
        write!(
            stream,
            "GET /__ato/assets/{asset_id} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).unwrap();

        assert!(response.starts_with(b"HTTP/1.1 200 OK\r\n"));
        assert!(response.ends_with(b"restored-image"));
    }

    #[test]
    fn one_contract_has_distinct_static_and_process_derivations() {
        let (left, bundle) =
            build_multi_derivation_bundle(&multi_fixture_root(), "Ato multi-route proof").unwrap();
        let (right, _) =
            build_multi_derivation_bundle(&multi_fixture_root(), "Ato multi-route proof").unwrap();
        assert_eq!(left, right);
        assert_eq!(bundle.index.derivations.len(), 2);
        assert_ne!(bundle.index.derivations[0], bundle.index.derivations[1]);

        let validated = validate_all_derivations(&bundle).unwrap();
        assert_eq!(validated.len(), 2);
        assert!(validated.iter().all(|route| {
            route.contract_ref.as_str() == bundle.index.root_contract_ref
                && route.contract.contract_ref().unwrap() == bundle.index.root_contract_ref
        }));
        assert_eq!(
            validated
                .iter()
                .map(|route| route.realization)
                .collect::<BTreeSet<_>>(),
            [
                PortableRealizationKind::StaticWeb,
                PortableRealizationKind::LocalProcess,
            ]
            .into_iter()
            .collect()
        );
    }

    #[test]
    fn datasette_uses_one_contract_with_process_and_oci_routes() {
        let (_, bundle) =
            build_dynamic_process_oci_bundle(&datasette_fixture_root(), &datasette_spec()).unwrap();
        let routes = validate_all_derivations(&bundle).unwrap();
        assert_eq!(routes.len(), 2);
        assert_eq!(
            routes
                .iter()
                .map(|route| route.contract_ref.as_str())
                .collect::<BTreeSet<_>>(),
            [bundle.index.root_contract_ref.as_str()]
                .into_iter()
                .collect()
        );
        assert_eq!(
            routes
                .iter()
                .map(|route| route.realization)
                .collect::<BTreeSet<_>>(),
            [
                PortableRealizationKind::LocalProcess,
                PortableRealizationKind::OciContainer,
            ]
            .into_iter()
            .collect()
        );
        let paths = routes[0]
            .tree
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<BTreeSet<_>>();
        assert!(!paths.contains("catalog/items.json"));
        assert!(routes[0].contract.requirements.iter().any(|requirement| {
            requirement.path.as_deref() == Some("/catalog/items.json?_shape=array&_sort=id")
        }));
    }

    #[test]
    fn runtime_binding_declaration_preserves_k_and_d_and_values_stay_external() {
        let (_, without_binding) =
            build_dynamic_process_oci_bundle(&datasette_fixture_root(), &datasette_spec()).unwrap();
        let mut spec = datasette_spec();
        spec.bindings = vec![ApplicationBindingV1 {
            id: "openai".to_owned(),
            protocol: "ato.http-api@1".to_owned(),
            required: true,
        }];
        let (bytes, with_binding) =
            build_dynamic_process_oci_bundle(&datasette_fixture_root(), &spec).unwrap();

        assert_eq!(
            without_binding.index.root_contract_ref,
            with_binding.index.root_contract_ref
        );
        assert_eq!(
            without_binding.index.derivations,
            with_binding.index.derivations
        );
        assert_ne!(
            without_binding.index.application_ref,
            with_binding.index.application_ref
        );

        let route = validate_all_derivations(&with_binding).unwrap().remove(0);
        let missing =
            resolve_application_bindings(&route.application, &BTreeMap::new()).unwrap_err();
        assert!(missing.to_string().contains("requires Bindings: openai"));
        let secret = "recipient-only-secret";
        let resolved = resolve_application_bindings(
            &route.application,
            &BTreeMap::from([("openai".to_owned(), secret.to_owned())]),
        )
        .unwrap();
        assert_eq!(
            resolved.get("ATO_BINDING_OPENAI").map(String::as_str),
            Some(secret)
        );
        assert!(
            !bytes
                .windows(secret.len())
                .any(|window| window == secret.as_bytes())
        );
    }

    #[test]
    fn explicit_embedding_protocols_project_only_their_declared_sdk_environment() {
        let (_, original) =
            build_dynamic_process_oci_bundle(&datasette_fixture_root(), &datasette_spec()).unwrap();
        let mut spec = datasette_spec();
        spec.bindings = vec![
            ApplicationBindingV1 {
                id: "embedding_key".into(),
                protocol: OPENAI_EMBEDDING_API_KEY_PROTOCOL.into(),
                required: true,
            },
            ApplicationBindingV1 {
                id: "embedding_url".into(),
                protocol: OPENAI_EMBEDDING_BASE_URL_PROTOCOL.into(),
                required: true,
            },
            ApplicationBindingV1 {
                id: "opaque_json".into(),
                protocol: "ato.binding.secret@1".into(),
                required: false,
            },
        ];
        let (bytes, bundle) =
            build_dynamic_process_oci_bundle(&datasette_fixture_root(), &spec).unwrap();
        assert_eq!(
            bundle.index.root_contract_ref,
            original.index.root_contract_ref
        );
        assert_eq!(bundle.index.derivations, original.index.derivations);
        let (_, routes) = validate_bytes_all(&bytes).unwrap();
        for route in routes {
            let environment = resolve_application_bindings(
                &route.application,
                &BTreeMap::from([
                    ("embedding_key".into(), "short-run-capability".into()),
                    (
                        "embedding_url".into(),
                        "https://broker.invalid/v1/managed-secrets".into(),
                    ),
                    ("opaque_json".into(), r#"{"api_key":"opaque-json"}"#.into()),
                ]),
            )
            .unwrap();
            assert_eq!(environment.len(), 3);
            assert_eq!(environment["OPENAI_API_KEY"], "short-run-capability");
            assert_eq!(
                environment["OPENAI_BASE_URL"],
                "https://broker.invalid/v1/managed-secrets"
            );
            assert_eq!(
                environment["ATO_BINDING_OPAQUE_JSON"],
                r#"{"api_key":"opaque-json"}"#
            );
            assert!(!environment.contains_key("ATO_BINDING_EMBEDDING_KEY"));
            assert!(
                !bytes
                    .windows(b"short-run-capability".len())
                    .any(|w| w == b"short-run-capability")
            );
        }
    }

    #[test]
    fn sdk_environment_conflicts_and_duplicate_protocol_targets_are_refused() {
        let mut spec = datasette_spec();
        spec.bindings = vec![ApplicationBindingV1 {
            id: "embedding".into(),
            protocol: OPENAI_EMBEDDING_API_KEY_PROTOCOL.into(),
            required: true,
        }];
        spec.process.env.insert(
            "OPENAI_API_KEY".into(),
            "public-value-cannot-shadow-capability".into(),
        );
        assert!(
            build_dynamic_process_oci_bundle(&datasette_fixture_root(), &spec)
                .unwrap_err()
                .to_string()
                .contains("conflicts with an authored environment")
        );
        spec.process.env.clear();
        spec.bindings.push(ApplicationBindingV1 {
            id: "second".into(),
            protocol: OPENAI_EMBEDDING_API_KEY_PROTOCOL.into(),
            required: true,
        });
        assert!(
            build_dynamic_process_oci_bundle(&datasette_fixture_root(), &spec)
                .unwrap_err()
                .to_string()
                .contains("repeated environment name")
        );
        // Similar protocol strings do not opt in to SDK projection.
        spec.bindings = vec![ApplicationBindingV1 {
            id: "embedding".into(),
            protocol: "ato.openai.embeddings.api-key@2".into(),
            required: true,
        }];
        assert_eq!(
            application_binding_environment_name(&spec.bindings[0]),
            "ATO_BINDING_EMBEDDING"
        );
    }

    #[test]
    fn runtime_binding_refuses_unknown_names_and_authored_env_conflicts() {
        let mut spec = datasette_spec();
        spec.bindings = vec![ApplicationBindingV1 {
            id: "service".to_owned(),
            protocol: "ato.http-api@1".to_owned(),
            required: false,
        }];
        let (_, bundle) =
            build_dynamic_process_oci_bundle(&datasette_fixture_root(), &spec).unwrap();
        let route = validate_all_derivations(&bundle).unwrap().remove(0);
        assert!(
            resolve_application_bindings(
                &route.application,
                &BTreeMap::from([("other".to_owned(), "secret".to_owned())]),
            )
            .unwrap_err()
            .to_string()
            .contains("undeclared Binding `other`")
        );

        spec.process.env.insert(
            "ATO_BINDING_SERVICE".to_owned(),
            "authored-value".to_owned(),
        );
        assert!(
            build_dynamic_process_oci_bundle(&datasette_fixture_root(), &spec)
                .unwrap_err()
                .to_string()
                .contains("conflicts with an authored environment value")
        );
    }

    #[test]
    fn dynamic_routes_accept_one_declared_writable_filesystem_state() {
        let mut spec = datasette_spec();
        spec.filesystem_state = Some(PortableFilesystemStateSpec {
            id: "data".to_owned(),
            mount: "/data".to_owned(),
            mount_required: None,
            save: None,
        });
        let (_, mut bundle) =
            build_dynamic_process_oci_bundle(&datasette_fixture_root(), &spec).unwrap();
        let routes = validate_all_derivations(&bundle).unwrap();
        assert!(routes.iter().all(|route| {
            route.derivation.state.len() == 1 && route.derivation.state[0].mount == "/data"
        }));

        let stateful_ref = route_ref(&bundle, PortableRealizationKind::LocalProcess);
        let invalid_ref = replace_derivation(&mut bundle, &stateful_ref, |derivation| {
            derivation.state[0].mount = "/app".to_owned();
        });
        assert!(validate_bundle_for_derivation(&bundle, &invalid_ref).is_err());
    }

    /// The authored grammar is how a user says a slot needs no fixed mount.
    /// This walks that declaration all the way to the canonical Derivation,
    /// and proves an authoring source that omits it still produces the exact
    /// pre-existing state bytes.
    #[test]
    fn an_authored_slot_can_declare_that_a_fixed_mount_is_not_required() {
        const SOURCE: &str = r#"
schema = "ato.capsule/2"

[application]
title = "Native state"
surface_path = "/"

[[input]]
id = "workspace"
use = "ato.workspace@1"
path = "."

[[state]]
id = "data"
use = "ato.state.filesystem@1"
mount = "/data"
access = "read-write"
MOUNT_REQUIRED

[contract]
mode = "all"

[[contract.observation]]
id = "health"
use = "ato.contract.http@1"
port = "app.http"
path = "/health"
status = 200

[[derivation]]
id = "serve"
use = "ato.process@1"
argv = ["python3", "app.py"]
cwd = "."
guest_port = 8000
runtimes = { python = "3.12" }

[effects]
default = "pure"
"#;

        fn process_route(source: &Path) -> ValidatedPortableApplication {
            let (_, bundle) = build_authored_bundle_v2(source).expect("the source packs");
            validate_all_derivations(&bundle)
                .expect("the bundle validates")
                .into_iter()
                .find(|route| route.realization == PortableRealizationKind::LocalProcess)
                .expect("one process route")
        }

        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("app.py"), "print('ok')\n").unwrap();
        fs::write(
            root.path().join(CAPSULE_FILE_NAME),
            SOURCE.replace("MOUNT_REQUIRED", "mount_required = false"),
        )
        .unwrap();
        let path_delivered = process_route(root.path());
        assert_eq!(
            path_delivered.derivation.state[0].mount_required,
            Some(false)
        );
        assert!(
            serde_jcs::to_string(&path_delivered.derivation.state[0])
                .unwrap()
                .contains(r#""mount_required":false"#)
        );

        fs::write(
            root.path().join(CAPSULE_FILE_NAME),
            SOURCE.replace("MOUNT_REQUIRED", ""),
        )
        .unwrap();
        let fixed_mount = process_route(root.path());
        assert_eq!(fixed_mount.derivation.state[0].mount_required, None);
        assert_eq!(
            serde_jcs::to_string(&fixed_mount.derivation.state[0]).unwrap(),
            r#"{"access":"read-write","id":"data","mount":"/data","protocol":"ato.state.filesystem@1"}"#,
            "an authored source that does not declare the relaxation keeps the old bytes"
        );
        assert_ne!(
            fixed_mount.derivation_ref, path_delivered.derivation_ref,
            "the declaration is part of the addressed route"
        );
    }

    #[test]
    fn dynamic_routes_reject_multiple_or_read_only_filesystem_states() {
        let (_, original) =
            build_dynamic_process_oci_bundle(&datasette_fixture_root(), &datasette_spec()).unwrap();
        let process_ref = route_ref(&original, PortableRealizationKind::LocalProcess);

        let mut read_only = original.clone();
        let read_only_ref = replace_derivation(&mut read_only, &process_ref, |derivation| {
            derivation.state.push(ato_formation::authoring::BoundState {
                id: "data".to_owned(),
                protocol: STATE_FILESYSTEM_PROTOCOL.to_owned(),
                mount: "/data".to_owned(),
                access: StateAccess::ReadOnly,
                save: None,
                mount_required: None,
            });
        });
        assert!(validate_bundle_for_derivation(&read_only, &read_only_ref).is_err());

        let mut multiple = original;
        let multiple_ref = replace_derivation(&mut multiple, &process_ref, |derivation| {
            for (id, mount) in [("data", "/data"), ("cache", "/cache")] {
                derivation.state.push(ato_formation::authoring::BoundState {
                    id: id.to_owned(),
                    protocol: STATE_FILESYSTEM_PROTOCOL.to_owned(),
                    mount: mount.to_owned(),
                    access: StateAccess::ReadWrite,
                    save: None,
                    mount_required: None,
                });
            }
        });
        assert!(validate_bundle_for_derivation(&multiple, &multiple_ref).is_err());
    }

    #[test]
    fn filesystem_snapshot_requires_the_same_state_slot_on_every_derivation() {
        let (_, mut source) =
            build_dynamic_process_oci_bundle(&datasette_fixture_root(), &datasette_spec()).unwrap();
        let process_ref = route_ref(&source, PortableRealizationKind::LocalProcess);
        let oci_ref = route_ref(&source, PortableRealizationKind::OciContainer);
        for reference in [process_ref, oci_ref] {
            replace_derivation(&mut source, &reference, |derivation| {
                derivation.state.push(ato_formation::authoring::BoundState {
                    id: "data".to_owned(),
                    protocol: STATE_FILESYSTEM_PROTOCOL.to_owned(),
                    mount: "/data".to_owned(),
                    access: StateAccess::ReadWrite,
                    save: None,
                    mount_required: None,
                });
            });
        }
        let (_, source) = crate::portability_export::repack_portable_dependencies(
            &source,
            ato_objects::PortableDependencyProfile::Cached,
            &BTreeMap::new(),
        )
        .unwrap();
        let derivations = source.index.derivations.clone();
        let (snapshot, content) = filesystem_state_snapshot();
        let (_, saved) =
            crate::instance_snapshot::attach_instance_snapshot(&source, snapshot.clone(), &content)
                .unwrap();
        assert_eq!(saved.index.derivations, derivations);
        validate_all_derivations(&saved).unwrap();

        let mut mismatched = source;
        let first = mismatched.index.derivations[0].clone();
        replace_derivation(&mut mismatched, &first, |derivation| {
            derivation.state.clear();
        });
        let error =
            crate::instance_snapshot::attach_instance_snapshot(&mismatched, snapshot, &content)
                .unwrap_err();
        assert!(error.to_string().contains("must match"));
    }

    #[test]
    fn missing_or_tampered_dynamic_inputs_fail_closure_before_route_selection() {
        let (_, original) =
            build_dynamic_process_oci_bundle(&datasette_fixture_root(), &datasette_spec()).unwrap();
        let route = validate_all_derivations(&original).unwrap().remove(0);
        let wheel_path = route
            .tree
            .entries
            .iter()
            .find(|entry| entry.path.starts_with("wheels/") && entry.path.ends_with(".whl"))
            .unwrap()
            .path
            .clone();

        for path in ["catalog.db", wheel_path.as_str()] {
            let mut missing = original.clone();
            let content_ref = route
                .tree
                .entries
                .iter()
                .find(|entry| entry.path == path)
                .unwrap()
                .content_ref
                .clone();
            missing
                .index
                .objects
                .retain(|object| object.reference != content_ref);
            missing
                .payloads
                .retain(|payload| payload.reference != content_ref);
            assert!(
                validate_all_derivations(&missing).is_err(),
                "missing {path}"
            );
        }

        let mut tampered = original.clone();
        let database_ref = route
            .tree
            .entries
            .iter()
            .find(|entry| entry.path == "catalog.db")
            .unwrap()
            .content_ref
            .clone();
        tampered
            .payloads
            .iter_mut()
            .find(|payload| payload.reference == database_ref)
            .unwrap()
            .bytes = base64::engine::general_purpose::STANDARD.encode(b"tampered database");
        assert!(validate_all_derivations(&tampered).is_err());
    }

    #[test]
    fn a_rehashed_broken_dynamic_route_does_not_poison_the_other_route() {
        let (_, original) =
            build_dynamic_process_oci_bundle(&datasette_fixture_root(), &datasette_spec()).unwrap();
        let contract_ref = original.index.root_contract_ref.clone();
        let process_ref = route_ref(&original, PortableRealizationKind::LocalProcess);
        let oci_ref = route_ref(&original, PortableRealizationKind::OciContainer);

        let mut broken_process = original.clone();
        let broken_process_ref =
            replace_derivation(&mut broken_process, &process_ref, |derivation| {
                derivation.steps[0].argv.clear();
            });
        assert_eq!(broken_process.index.root_contract_ref, contract_ref);
        validate_bundle_for_derivation(&broken_process, &oci_ref).unwrap();
        assert!(validate_bundle_for_derivation(&broken_process, &broken_process_ref).is_err());

        let mut broken_oci = original.clone();
        let broken_oci_ref = replace_derivation(&mut broken_oci, &oci_ref, |derivation| {
            derivation.runtimes.insert(
                OCI_IMAGE_RUNTIME.to_owned(),
                "docker.io/example/datasette:latest".to_owned(),
            );
        });
        assert_eq!(broken_oci.index.root_contract_ref, contract_ref);
        validate_bundle_for_derivation(&broken_oci, &process_ref).unwrap();
        assert!(validate_bundle_for_derivation(&broken_oci, &broken_oci_ref).is_err());
    }

    #[test]
    fn oci_numeric_user_is_part_of_d_not_k_and_never_selects_root() {
        let (_, original) =
            build_dynamic_process_oci_bundle(&datasette_fixture_root(), &datasette_spec()).unwrap();
        let mut declared = datasette_spec();
        declared
            .oci
            .runtimes
            .insert(OCI_USER_RUNTIME.to_owned(), "10001:10001".to_owned());
        let (_, bundle) =
            build_dynamic_process_oci_bundle(&datasette_fixture_root(), &declared).unwrap();
        assert_eq!(
            original.index.root_contract_ref,
            bundle.index.root_contract_ref
        );
        assert_ne!(
            route_ref(&original, PortableRealizationKind::OciContainer),
            route_ref(&bundle, PortableRealizationKind::OciContainer)
        );
        let selected = route_ref(&bundle, PortableRealizationKind::OciContainer);
        validate_bundle_for_derivation(&bundle, &selected).unwrap();
        for user in [
            "root",
            "0:1000",
            "1000:0",
            "4294967295:1000",
            "1000:1000:1000",
        ] {
            declared
                .oci
                .runtimes
                .insert(OCI_USER_RUNTIME.to_owned(), user.to_owned());
            assert!(
                build_dynamic_process_oci_bundle(&datasette_fixture_root(), &declared).is_err(),
                "{user}"
            );
        }
    }

    #[test]
    fn oci_entrypoint_is_part_of_d_and_must_be_an_absolute_guest_path() {
        let mut with_entrypoint = datasette_spec();
        with_entrypoint.oci.runtimes.insert(
            OCI_ENTRYPOINT_RUNTIME.to_owned(),
            "/usr/local/bin/datasette".to_owned(),
        );
        let (_, bundle) =
            build_dynamic_process_oci_bundle(&datasette_fixture_root(), &with_entrypoint).unwrap();
        let oci_ref = route_ref(&bundle, PortableRealizationKind::OciContainer);
        validate_bundle_for_derivation(&bundle, &oci_ref).unwrap();

        with_entrypoint
            .oci
            .runtimes
            .insert(OCI_ENTRYPOINT_RUNTIME.to_owned(), "../datasette".to_owned());
        assert!(
            build_dynamic_process_oci_bundle(&datasette_fixture_root(), &with_entrypoint).is_err()
        );
    }

    #[test]
    fn oci_workspace_mount_is_part_of_d_and_not_k() {
        let (_, original) =
            build_dynamic_process_oci_bundle(&datasette_fixture_root(), &datasette_spec()).unwrap();
        let original_oci_ref = route_ref(&original, PortableRealizationKind::OciContainer);

        let mut moved = datasette_spec();
        moved.oci.runtimes.insert(
            OCI_WORKSPACE_MOUNT_RUNTIME.to_owned(),
            "/ato/workspace".to_owned(),
        );
        let (_, moved_bundle) =
            build_dynamic_process_oci_bundle(&datasette_fixture_root(), &moved).unwrap();
        let moved_oci_ref = route_ref(&moved_bundle, PortableRealizationKind::OciContainer);

        assert_eq!(
            original.index.root_contract_ref,
            moved_bundle.index.root_contract_ref
        );
        assert_ne!(original_oci_ref, moved_oci_ref);
        validate_bundle_for_derivation(&moved_bundle, &moved_oci_ref).unwrap();

        moved.oci.runtimes.insert(
            OCI_WORKSPACE_MOUNT_RUNTIME.to_owned(),
            "/ato/../workspace".to_owned(),
        );
        assert!(build_dynamic_process_oci_bundle(&datasette_fixture_root(), &moved).is_err());
    }

    #[test]
    fn oci_working_dir_is_optional_part_of_d_and_leaves_existing_refs_unchanged() {
        // Omitted: the pre-existing D bytes (and /app working directory).
        let (_, original) =
            build_dynamic_process_oci_bundle(&datasette_fixture_root(), &datasette_spec()).unwrap();
        let original_oci_ref = route_ref(&original, PortableRealizationKind::OciContainer);
        let mut declared = datasette_spec();
        declared
            .oci
            .runtimes
            .insert(OCI_WORKING_DIR_RUNTIME.to_owned(), "/opt/app".to_owned());
        let (_, declared_bundle) =
            build_dynamic_process_oci_bundle(&datasette_fixture_root(), &declared).unwrap();
        let declared_ref = route_ref(&declared_bundle, PortableRealizationKind::OciContainer);
        assert_eq!(
            original.index.root_contract_ref,
            declared_bundle.index.root_contract_ref
        );
        assert_ne!(original_oci_ref, declared_ref);
        validate_bundle_for_derivation(&declared_bundle, &declared_ref).unwrap();

        for invalid in ["opt/app", "/opt/../etc", "/opt//app", "/"] {
            declared
                .oci
                .runtimes
                .insert(OCI_WORKING_DIR_RUNTIME.to_owned(), invalid.to_owned());
            assert!(
                build_dynamic_process_oci_bundle(&datasette_fixture_root(), &declared).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn multiple_derivations_require_explicit_selection() {
        let (_, bundle) =
            build_multi_derivation_bundle(&multi_fixture_root(), "Ato multi-route proof").unwrap();
        assert!(
            validate_bundle(&bundle)
                .unwrap_err()
                .to_string()
                .contains("select one explicitly")
        );
        assert!(
            validate_bundle_for_derivation(&bundle, &format!("sha256:{}", "0".repeat(64)))
                .unwrap_err()
                .to_string()
                .contains("is not declared")
        );
    }

    #[test]
    fn each_derivation_can_fail_without_changing_k_or_the_other_route() {
        let (_, original) =
            build_multi_derivation_bundle(&multi_fixture_root(), "Ato multi-route proof").unwrap();
        let contract_ref = original.index.root_contract_ref.clone();
        let static_ref = route_ref(&original, PortableRealizationKind::StaticWeb);
        let process_ref = route_ref(&original, PortableRealizationKind::LocalProcess);

        let mut broken_static = original.clone();
        let broken_static_ref = replace_derivation(&mut broken_static, &static_ref, |derivation| {
            derivation.steps[0].entry = Some("missing.html".to_owned());
        });
        assert_eq!(broken_static.index.root_contract_ref, contract_ref);
        validate_bundle_for_derivation(&broken_static, &process_ref).unwrap();
        assert!(validate_bundle_for_derivation(&broken_static, &broken_static_ref).is_err());

        let mut broken_process = original.clone();
        let broken_process_ref =
            replace_derivation(&mut broken_process, &process_ref, |derivation| {
                derivation.steps[0].argv.clear();
            });
        assert_eq!(broken_process.index.root_contract_ref, contract_ref);
        validate_bundle_for_derivation(&broken_process, &static_ref).unwrap();
        assert!(validate_bundle_for_derivation(&broken_process, &broken_process_ref).is_err());
    }

    #[test]
    fn derivation_membership_and_order_never_enter_contract_identity() {
        let (canonical_bytes, original) =
            build_multi_derivation_bundle(&multi_fixture_root(), "Ato multi-route proof").unwrap();
        let contract_ref = original.index.root_contract_ref.clone();
        let process_ref = route_ref(&original, PortableRealizationKind::LocalProcess);

        let mut reordered = original.clone();
        reordered.index.derivations.reverse();
        assert_eq!(reordered.index.root_contract_ref, contract_ref);
        assert!(encode_portable_application_bundle(&reordered).is_err());
        reordered.index.derivations.sort();
        assert_eq!(
            encode_portable_application_bundle(&reordered).unwrap(),
            canonical_bytes
        );

        let mut removed = original.clone();
        remove_derivation(&mut removed, &process_ref);
        assert_eq!(removed.index.root_contract_ref, contract_ref);
        validate_all_derivations(&removed).unwrap();

        let mut added = original.clone();
        let mut alternate = derivation(&added, &process_ref);
        alternate.steps[0].id = "process-site-alternate".to_owned();
        alternate.ports[0].from = "process-site-alternate".to_owned();
        add_derivation(&mut added, &alternate);
        assert_eq!(added.index.root_contract_ref, contract_ref);
        assert_eq!(validate_all_derivations(&added).unwrap().len(), 3);
    }

    #[test]
    fn rewritten_derivation_reference_fails_closure_validation() {
        let (_, mut bundle) =
            build_multi_derivation_bundle(&multi_fixture_root(), "Ato multi-route proof").unwrap();
        bundle.index.derivations[0] = format!("sha256:{}", "0".repeat(64));
        bundle.index.derivations.sort();
        assert!(
            validate_all_derivations(&bundle)
                .unwrap_err()
                .to_string()
                .contains("closure is incomplete")
        );
    }
    #[test]
    fn canonical_startup_cannot_name_another_port_or_be_ignored_by_another_adapter() {
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/portable-gpu-llm");
        let (_, bundle) = build_authored_bundle_v2(&source).unwrap();
        let route = validate_all_derivations(&bundle).unwrap().remove(0);
        let mut derivation = route.derivation.clone();
        derivation.requirements.startup.as_mut().unwrap().port = "other.http".into();
        assert!(validate_initial_route(&route.contract, &route.application, &derivation).is_err());
        // A service group becomes ready per container, so one startup
        // condition cannot describe it.
        derivation = route.derivation.clone();
        let mut second = derivation.steps[0].clone();
        second.id = "second-site".to_owned();
        derivation.steps.push(second);
        assert!(validate_initial_route(&route.contract, &route.application, &derivation).is_err());
        derivation = route.derivation.clone();
        derivation.requirements.startup.as_mut().unwrap().timeout_ms = 0;
        assert!(validate_initial_route(&route.contract, &route.application, &derivation).is_err());
        assert_eq!(route.contract.requirements[0].status, Some(200));
        assert!(route.contract.requirements[0].body_digest.is_some());
    }

    #[test]
    fn q15_a_single_oci_route_may_gate_its_startup_separately_from_k() {
        let source =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/portable-oci-startup-json");
        let (bytes, bundle) = build_authored_bundle_v2(&source).unwrap();
        assert!(!bytes.is_empty());
        let routes = validate_all_derivations(&bundle).unwrap();
        let [route] = routes.as_slice() else {
            panic!("one route");
        };
        assert_eq!(route.realization, PortableRealizationKind::OciContainer);
        let startup = route
            .derivation
            .requirements
            .startup
            .as_ref()
            .expect("startup");
        assert_eq!(startup.path, "/api/system/bootProgress");
        assert_eq!(startup.expect_status, Some(200));
        let json = startup.json.as_ref().expect("json condition");
        assert_eq!(json.pointer, "/data/progress");
        assert_eq!(
            json.gte,
            Some(ato_formation::requirements::StartupJsonScalar::Integer(100))
        );
        // K is unchanged: the user URL is the only thing the Contract observes,
        // and the boot progress never becomes an observation.
        let http = route
            .contract
            .requirements
            .iter()
            .filter(|requirement| requirement.verifier == HTTP_CONTRACT_VERIFIER)
            .collect::<Vec<_>>();
        assert_eq!(http.len(), 1);
        assert_eq!(http[0].path.as_deref(), Some("/"));
        assert_eq!(http[0].status, Some(200));
        // Naming any Port but the route's own leaves the condition unobserved.
        let mut wrong = route.derivation.clone();
        wrong.requirements.startup.as_mut().unwrap().port = "other.http".into();
        assert!(validate_initial_route(&route.contract, &route.application, &wrong).is_err());
    }

    #[test]
    fn a_tls_observation_reaches_the_contract_and_must_target_a_declared_port() {
        let with_tls = SERVICE_GROUP_TOML.replacen(
            "[[derivation]]",
            r#"[[contract.observation]]
id = "group-tls"
use = "ato.contract.tls@1"
port = "backend.http"
server_name = "mail.example"
start = "implicit"

[[derivation]]"#,
            1,
        );
        let routes = build_group(&with_tls).unwrap();
        let requirement = routes[0]
            .contract
            .requirements
            .iter()
            .find(|requirement| requirement.id == "group-tls")
            .expect("the tls observation is in K");
        assert_eq!(requirement.verifier, TLS_CONTRACT_VERIFIER);
        assert_eq!(requirement.port.as_deref(), Some("backend.http"));
        assert_eq!(requirement.server_name.as_deref(), Some("mail.example"));
        assert_eq!(requirement.start, Some(TlsStart::Implicit));

        let undeclared = with_tls.replace("port = \"backend.http\"", "port = \"smtp\"");
        let error = build_group(&undeclared).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("TLS requirement does not target"),
            "{error}"
        );
    }
}

#[cfg(test)]
mod m2_source_build_network_tests {
    use super::*;
    fn draft(facts: &[(&str, &str)]) -> PortableNativeRouteSpec {
        PortableNativeRouteSpec {
            os: "macos".to_owned(),
            arch: "aarch64".to_owned(),
            entry: "solidcraft-cli".to_owned(),
            artifact_path: None,
            artifact: None,
            format: Some("zip".to_owned()),
            signature: None,
            signature_target: None,
            native_surface: None,
            facts: facts
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
        }
    }

    /// A source route's build can only reach the pinned crate/source hosts, and
    /// the profile validator refuses anything else. The builder states that one
    /// set; the manifest never has to (and cannot) vary it.
    #[test]
    fn a_source_route_declares_the_fixed_build_egress() {
        let route = draft(&[(
            "ato.native.source_url",
            "https://github.com/tangency-labs/solidcraft",
        )]);
        let network = native_build_network_for(Some(&route));
        let hosts: Vec<&str> = network.iter().map(|entry| entry.host.as_str()).collect();
        let mut expected = ato_formation::native_desktop::NATIVE_BUILD_EGRESS_HOSTS.to_vec();
        expected.sort_unstable();
        assert_eq!(hosts, expected, "requirements are canonical, so hosts sort");
        assert!(network.iter().all(|entry| entry.port == 443));
        assert!(
            network
                .iter()
                .all(|entry| entry.phase == ato_formation::requirements::ExecutionPhase::Build)
        );
    }

    #[test]
    fn a_remote_or_bundled_route_declares_no_build_egress() {
        let remote = draft(&[(
            "ato.native.remote_url",
            "https://example.invalid/solidcraft.zip",
        )]);
        assert!(native_build_network_for(Some(&remote)).is_empty());
        // A command route (no native draft at all) never gains build egress.
        assert!(native_build_network_for(None).is_empty());
    }
}
