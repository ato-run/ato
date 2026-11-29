//! The declared route shape of one Derivation: the Application surface, inputs,
//! serving steps, Ports, state and runtimes it may declare, and what each
//! Adapter admits. Every check here is pure: no process, filesystem, network,
//! clock or host fact is read.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use ato_computation::ContentRef;
use ato_formation::authoring::{
    BROWSER_PROTOCOL, BoundContract, BoundDerivation, BoundInput, EffectClass,
    HTTP_CONTRACT_VERIFIER, HTTP_PROTOCOL, INSTANCE_SNAPSHOT_CONTRACT_VERIFIER, PROCESS_PROTOCOL,
    SCENARIO_CONTRACT_VERIFIER, STATE_FILESYSTEM_PROTOCOL, StateAccess, TCP_EGRESS_PROTOCOL,
    TCP_PROTOCOL, TERMINAL_CONTRACT_VERIFIER, TLS_CONTRACT_VERIFIER, WORKSPACE_CONTRACT_VERIFIER,
    WORKSPACE_PROTOCOL, validate_tls_server_name,
};
use ato_formation::scenario::{SCENARIO_SCHEMA, ScenarioV1};
use ato_portable_bundle::{
    PortableApplicationBundle, PortableBundleError, PortableBundleObjectKind,
};
use ato_portable_route::{OciUser, media_type_for, validate_relative_path};

use crate::{
    APPLICATION_SCHEMA, APPLICATION_V2_SCHEMA, ApplicationBindingV1, ApplicationV1, ApplicationV2,
    MAX_NATIVE_ARTIFACT_BYTES, MAX_NATIVE_PORTS, NATIVE_PROTOCOL, OCI_CPU_MILLIS_RUNTIME,
    OCI_ENTRYPOINT_RUNTIME, OCI_IMAGE_RUNTIME, OCI_MEMORY_BYTES_RUNTIME, OCI_PIDS_LIMIT_RUNTIME,
    OCI_PLATFORM_RUNTIME, OCI_PROTOCOL, OCI_USER_RUNTIME, OCI_WORKING_DIR_RUNTIME,
    OCI_WORKSPACE_MOUNT_RUNTIME, PORTABLE_TREE_V2_SCHEMA, PYTHON_RUNTIME, PortableApplicationError,
    PortableTreeV1, parse_ref, profile, structured,
};

/// The normalized application view used after schema-specific format
/// validation. Optional static fields are absent for a dynamic Surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedApplication {
    pub schema: String,
    pub title: String,
    pub surfaces: Vec<ValidatedApplicationSurface>,
    pub bindings: Vec<ApplicationBindingV1>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedApplicationSurface {
    pub id: String,
    pub port: String,
    pub path: String,
    pub artifact_ref: Option<String>,
    pub entry: Option<String>,
    pub spa_fallback: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct ValidatedPortableApplication {
    pub contract_ref: ContentRef,
    pub application_ref: ContentRef,
    pub derivation_ref: ContentRef,
    pub instance_snapshot_ref: Option<ContentRef>,
    pub contract: BoundContract,
    pub application: ValidatedApplication,
    pub derivation: BoundDerivation,
    pub tree_ref: ContentRef,
    pub tree: PortableTreeV1,
    pub tree_schema: String,
    pub realization: PortableRealizationKind,
    /// The route's `ato.model-set@1` inputs, each verified against the
    /// manifest object the bundle carries. Their objects are not in the bundle.
    pub model_sets: Vec<ValidatedModelSet>,
    /// The route's scenario requirements, each verified against its canonical
    /// `ato.scenario/1` object in the bundle closure.
    pub scenarios: Vec<ValidatedScenario>,
    /// The validated descriptor of a native desktop route. `None` for every
    /// other realization; it carries only declared facts, never a host verdict.
    pub native: Option<ValidatedNativeDescriptor>,
}

/// One validated `ato.native@1` serving step.
///
/// The descriptor is the declared, format-validated fact; the logical ports
/// are the loopback endpoints the common verifier will observe. Neither is a
/// launch result and neither says anything about this host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedNativeDescriptor {
    pub descriptor: ato_formation::native_desktop::NativeDescriptor,
    pub ports: Vec<ValidatedNativePort>,
    /// The Terminal surface this route drives, when it declares one. Its
    /// catalog is validated; its PTY and physical endpoint are the Adapter's.
    pub terminal: Option<ValidatedNativeTerminal>,
}

/// A validated Terminal native surface: the Adapter catalog and the logical
/// Port the Application names. Physical addresses and PTY state never live
/// here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedNativeTerminal {
    pub port: String,
    pub surface: ato_formation::native_surface::NativeSurfaceAdapter,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedNativePort {
    pub id: String,
    /// The loopback port the application serves inside the extracted artifact.
    pub guest_port: u16,
}

/// One `ato.contract.scenario@1` requirement resolved against the bundle's
/// `ato.scenario/1` object. The steps are immutable and content-addressed; the
/// runtime that executes them is a separate concern.
#[derive(Debug, Clone, PartialEq)]
pub struct ValidatedScenario {
    pub requirement_id: String,
    pub port: String,
    pub scenario_ref: ContentRef,
    pub scenario: ScenarioV1,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedModelSet {
    pub input_id: String,
    pub reference: String,
    pub manifest: ato_formation::model_set::ModelSetManifest,
}

/// The one workspace input of a portable route. `BoundInput` is resolved per
/// protocol, so the workspace is found by protocol, never by position.
pub fn workspace_input(derivation: &BoundDerivation) -> Option<&BoundInput> {
    derivation
        .inputs
        .iter()
        .find(|input| input.protocol == WORKSPACE_PROTOCOL)
}

/// v0 portable inputs: exactly one workspace and at most two Model Sets, and no
/// protocol this validator cannot resolve.
fn portable_inputs_supported(derivation: &BoundDerivation) -> bool {
    let workspaces = derivation
        .inputs
        .iter()
        .filter(|i| i.protocol == WORKSPACE_PROTOCOL)
        .count();
    let model_sets = derivation
        .inputs
        .iter()
        .filter(|i| i.protocol == ato_formation::model_set::MODEL_SET_PROTOCOL)
        .count();
    let mut names = BTreeSet::from(["WORKSPACE".to_owned(), "ASSETS".to_owned()]);
    let distinct_paths = derivation
        .inputs
        .iter()
        .filter(|i| i.protocol == ato_formation::model_set::MODEL_SET_PROTOCOL)
        .all(|input| {
            let name: String = input
                .id
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() {
                        c.to_ascii_uppercase()
                    } else {
                        '_'
                    }
                })
                .collect();
            names.insert(name)
        });
    workspaces == 1
        && model_sets <= 2
        && distinct_paths
        && workspaces + model_sets == derivation.inputs.len()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PortableRealizationKind {
    StaticWeb,
    LocalProcess,
    OciContainer,
    /// Several `ato.oci@1` serving steps of one Derivation, on one Runner.
    OciServiceGroup,
    /// Several `ato.process@1` serving steps of one Derivation, supervised
    /// together by the local Runtime.
    ProcessServiceGroup,
    /// One `ato.native@1` serving step: a digest-pinned desktop executable
    /// materialized from its artifact blob and launched by this host's native
    /// Adapter for exactly one platform.
    NativeDesktop,
}

impl PortableRealizationKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::StaticWeb => "Static Web",
            Self::LocalProcess => "Local Process",
            Self::OciContainer => "OCI Container",
            Self::OciServiceGroup => "OCI Service Group",
            Self::ProcessServiceGroup => "Native Process Group",
            Self::NativeDesktop => "Native Desktop",
        }
    }
}

/// Stable process/OCI projection for a logical Binding id. The declaration is
/// public; only the value placed in this environment variable is secret.
pub fn binding_environment_name(id: &str) -> String {
    format!("ATO_BINDING_{}", id.to_ascii_uppercase())
}

/// Explicit protocol-owned SDK projections. `api-key` delivers only the Broker's
/// short-lived per-Run embedding capability, never a provider credential.
pub const OPENAI_EMBEDDING_API_KEY_PROTOCOL: &str = "ato.openai.embeddings.api-key@1";
pub const OPENAI_EMBEDDING_BASE_URL_PROTOCOL: &str = "ato.openai.embeddings.base-url@1";

pub fn application_binding_environment_name(binding: &ApplicationBindingV1) -> String {
    match binding.protocol.as_str() {
        OPENAI_EMBEDDING_API_KEY_PROTOCOL => "OPENAI_API_KEY".to_owned(),
        OPENAI_EMBEDDING_BASE_URL_PROTOCOL => "OPENAI_BASE_URL".to_owned(),
        _ => binding_environment_name(&binding.id),
    }
}

/// Each `ato.contract.scenario@1` requirement must name a canonical
/// `ato.scenario/1` object in the bundle and an HTTP Port the route declares.
pub(crate) fn validated_scenarios(
    bundle: &PortableApplicationBundle,
    contract: &BoundContract,
    derivation: &BoundDerivation,
) -> Result<Vec<ValidatedScenario>, PortableApplicationError> {
    let mut scenarios = Vec::new();
    for requirement in contract
        .requirements
        .iter()
        .filter(|requirement| requirement.verifier == SCENARIO_CONTRACT_VERIFIER)
    {
        let digest = requirement
            .digest
            .as_deref()
            .ok_or_else(|| profile("scenario requirement omitted its digest"))?;
        let reference = parse_ref(digest, "scenario reference")?;
        let schema = bundle
            .descriptor(&reference)
            .and_then(|descriptor| descriptor.schema.clone());
        if schema.as_deref() != Some(SCENARIO_SCHEMA) {
            return Err(profile(
                "a scenario requirement must name a structured ato.scenario/1 object",
            ));
        }
        let bytes = bundle.payload_bytes(&reference)?;
        let (scenario, computed) = ScenarioV1::from_canonical_bytes(&bytes)
            .map_err(|error| profile(format!("scenario object is invalid: {error}")))?;
        if computed != reference.as_str() {
            return Err(profile("scenario object does not match its reference"));
        }
        let port = requirement
            .port
            .as_deref()
            .ok_or_else(|| profile("scenario requirement omitted its port"))?;
        if !derivation
            .ports
            .iter()
            .any(|candidate| candidate.id == port && candidate.protocol == HTTP_PROTOCOL)
        {
            return Err(profile(
                "scenario requirement names a port this Derivation does not declare",
            ));
        }
        scenarios.push(ValidatedScenario {
            requirement_id: requirement.id.clone(),
            port: port.to_owned(),
            scenario_ref: reference,
            scenario,
        });
    }
    Ok(scenarios)
}

/// Each `ato.model-set@1` input must name a structured object of the Model
/// Set schema in this bundle whose bytes are exactly its canonical form and
/// whose digest is the input's `content_ref`.
pub fn validated_model_sets(
    bundle: &PortableApplicationBundle,
    derivation: &BoundDerivation,
) -> Result<Vec<ValidatedModelSet>, PortableApplicationError> {
    use ato_formation::model_set::{MODEL_SET_PROTOCOL, MODEL_SET_SCHEMA, ModelSetManifest};
    derivation
        .inputs
        .iter()
        .filter(|input| input.protocol == MODEL_SET_PROTOCOL)
        .map(|input| {
            let reference = parse_ref(&input.content_ref, "Model Set reference")?;
            let schema = bundle
                .descriptor(&reference)
                .and_then(|descriptor| descriptor.schema.clone());
            if schema.as_deref() != Some(MODEL_SET_SCHEMA) {
                return Err(profile(
                    "a Model Set input must name a Model Set manifest in the bundle",
                ));
            }
            let bytes = bundle.payload_bytes(&reference)?;
            let (manifest, digest) = ModelSetManifest::from_canonical_bytes(&bytes)
                .map_err(|e| profile(format!("Model Set manifest is invalid: {e}")))?;
            if digest != input.content_ref {
                return Err(profile("Model Set manifest does not match its reference"));
            }
            Ok(ValidatedModelSet {
                input_id: input.id.clone(),
                reference: digest,
                manifest,
            })
        })
        .collect()
}

pub(crate) fn validated_application(
    bundle: &PortableApplicationBundle,
    application_ref: &ContentRef,
) -> Result<ValidatedApplication, PortableApplicationError> {
    let schema = bundle
        .descriptor(application_ref)
        .and_then(|descriptor| descriptor.schema.as_deref())
        .ok_or_else(|| profile("application_ref must name a structured Application"))?;
    match schema {
        APPLICATION_SCHEMA => {
            let application: ApplicationV1 = structured(bundle, application_ref, schema)?;
            Ok(ValidatedApplication {
                schema: application.schema,
                title: application.title,
                bindings: Vec::new(),
                surfaces: application
                    .surfaces
                    .into_iter()
                    .map(|surface| ValidatedApplicationSurface {
                        id: surface.id,
                        port: surface.port,
                        path: "/".to_owned(),
                        artifact_ref: Some(surface.artifact_ref),
                        entry: Some(surface.entry),
                        spa_fallback: Some(surface.spa_fallback),
                    })
                    .collect(),
            })
        }
        APPLICATION_V2_SCHEMA => {
            let application: ApplicationV2 = structured(bundle, application_ref, schema)?;
            validate_application_bindings(&application.bindings)?;
            Ok(ValidatedApplication {
                schema: application.schema,
                title: application.title,
                bindings: application.bindings,
                surfaces: application
                    .surfaces
                    .into_iter()
                    .map(|surface| ValidatedApplicationSurface {
                        id: surface.id,
                        port: surface.port,
                        path: surface.path,
                        artifact_ref: None,
                        entry: None,
                        spa_fallback: None,
                    })
                    .collect(),
            })
        }
        other => Err(profile(format!(
            "application_ref uses unsupported schema `{other}`"
        ))),
    }
}

pub fn validate_application_bindings(
    bindings: &[ApplicationBindingV1],
) -> Result<(), PortableApplicationError> {
    let mut ids = BTreeSet::new();
    let mut environments = BTreeSet::new();
    for binding in bindings {
        let valid_id = !binding.id.is_empty()
            && binding.id.len() <= 64
            && binding
                .id
                .bytes()
                .enumerate()
                .all(|(index, byte)| match byte {
                    b'a'..=b'z' => true,
                    b'0'..=b'9' | b'_' => index > 0,
                    _ => false,
                });
        if !valid_id {
            return Err(profile(format!(
                "application Binding id `{}` must match [a-z][a-z0-9_]{{0,63}}",
                binding.id
            )));
        }
        if binding.protocol.trim().is_empty()
            || binding.protocol.len() > 160
            || binding.protocol.contains('\0')
        {
            return Err(profile(format!(
                "application Binding `{}` has an invalid protocol",
                binding.id
            )));
        }
        if !environments.insert(application_binding_environment_name(binding)) {
            return Err(profile(
                "application Bindings project to a repeated environment name",
            ));
        }
        if !ids.insert(binding.id.as_str()) {
            return Err(profile(format!(
                "application declares duplicate Binding `{}`",
                binding.id
            )));
        }
    }
    Ok(())
}

/// Native admission is a format check, never an execution capability. Reuse
/// the existing OCI/workspace/Binding constraints against the private HTTP
/// probe route; the original K, D and Application remain unchanged and are
/// returned to every verifier. No projected object is hashed or executed.
pub fn validate_native_route(
    contract: &BoundContract,
    application: &ValidatedApplication,
    derivation: &BoundDerivation,
) -> Result<PortableRealizationKind, PortableApplicationError> {
    let native = derivation.native_surface.as_ref().expect("native route");
    native
        .validate(&derivation.ports, &derivation.steps)
        .map_err(profile)?;
    // This profile's K is an HTTP observation of the frozen measured bytes, so
    // the private probe Port is what it is observed on. A Terminal surface
    // without one is the v2 native profile, not this one.
    let Some(probe_port) = native.probe_port.as_deref() else {
        return Err(profile(
            "a v1 native route requires its private HTTP probe Port",
        ));
    };
    if application.schema != APPLICATION_V2_SCHEMA
        || application.surfaces.len() != 1
        || derivation.steps.len() != 1
        || derivation.ports.len() != 2
        || derivation.steps[0].protocol != OCI_PROTOCOL
        || application.surfaces[0].port != native.surface.port()
        || application.surfaces[0].path != "/"
        || derivation.requirements.startup.is_some()
    {
        return Err(profile(
            "native profile requires one OCI step, one native Surface and a distinct private HTTP probe",
        ));
    }
    validate_dynamic_surface(&application.surfaces[0])?;
    if !derivation.runtimes.contains_key(OCI_USER_RUNTIME) {
        return Err(profile(
            "native OCI profile requires an explicit non-root execution identity",
        ));
    }
    let http = contract
        .requirements
        .iter()
        .filter(|requirement| requirement.verifier == HTTP_CONTRACT_VERIFIER)
        .collect::<Vec<_>>();
    if http.len() != native.operations.len()
        || native.operations.iter().any(|operation| {
            http.iter()
                .filter(|requirement| {
                    requirement.port.as_deref() == Some(probe_port)
                        && requirement.path.as_deref() == Some(operation.path())
                        && requirement.method.as_deref() == Some("GET")
                        && requirement.status == Some(200)
                        && requirement.body_digest.as_deref().is_some_and(|digest| {
                            parse_ref(digest, "native probe body digest").is_ok()
                        })
                })
                .count()
                != 1
        })
    {
        return Err(profile(
            "every native operation requires one independent HTTP K observation with an exact output digest",
        ));
    }
    let mut probe_application = application.clone();
    probe_application.surfaces[0].port = probe_port.to_owned();
    let mut probe_route = derivation.clone();
    probe_route.native_surface = None;
    probe_route.ports.retain(|port| port.id == probe_port);
    let host_native = derivation
        .ports
        .iter()
        .all(|port| port.guest_port.is_none());
    let realization =
        validate_route_profile(contract, &probe_application, &probe_route, host_native)?;
    debug_assert_eq!(realization, PortableRealizationKind::OciContainer);
    Ok(realization)
}

/// What one declared Derivation's serving route validates to.
///
/// `native` carries the validated descriptor of an `ato.native@1` route. It is
/// a declared fact, not a host verdict, so it is produced for every declared D
/// regardless of the platform this validator runs on.
pub(crate) struct RouteValidation {
    pub(crate) realization: PortableRealizationKind,
    pub(crate) native: Option<ValidatedNativeDescriptor>,
}

pub(crate) fn validate_initial_route_with_bundle(
    bundle: &PortableApplicationBundle,
    contract: &BoundContract,
    application: &ValidatedApplication,
    derivation: &BoundDerivation,
) -> Result<RouteValidation, PortableApplicationError> {
    // A native step is dispatched before the Adapter-profile branch because it
    // is a serving protocol of its own, not a shape of the process/OCI profile.
    if derivation
        .steps
        .iter()
        .any(|step| step.protocol == NATIVE_PROTOCOL)
    {
        let native = validate_native_desktop_route(bundle, contract, application, derivation)?;
        return Ok(RouteValidation {
            realization: PortableRealizationKind::NativeDesktop,
            native: Some(native),
        });
    }
    if derivation.native_surface.is_some() {
        return Ok(RouteValidation {
            realization: validate_native_route(contract, application, derivation)?,
            native: None,
        });
    }
    Ok(RouteValidation {
        realization: validate_route_profile(contract, application, derivation, false)?,
        native: None,
    })
}

/// The one-step `ato.native@1` profile.
///
/// Format validation only: every check here is host-independent, so a native D
/// built for another platform still validates and never invalidates the bundle
/// or another D. Platform, signature and sandbox admission happen later, and
/// only for the explicitly selected D.
fn validate_native_desktop_route(
    bundle: &PortableApplicationBundle,
    contract: &BoundContract,
    application: &ValidatedApplication,
    derivation: &BoundDerivation,
) -> Result<ValidatedNativeDescriptor, PortableApplicationError> {
    use ato_formation::native_desktop::NativeDescriptor;

    // The optional Terminal surface. A route that declares one opens no
    // listening socket: the Adapter owns the PTY and the application is
    // reached through that terminal, so the route promises no guest TCP Port.
    // A probe Port would be an HTTP endpoint nothing serves.
    let terminal = derivation.native_surface.clone();
    if let Some(surface) = &terminal
        && (surface.terminal_geometry().is_none() || surface.probe_port.is_some())
    {
        return Err(profile(
            "a native desktop route declares one terminal surface and no HTTP probe",
        ));
    }
    if !matches!(
        application.schema.as_str(),
        APPLICATION_SCHEMA | APPLICATION_V2_SCHEMA
    ) || application.surfaces.len() != 1
    {
        return Err(profile(
            "a native desktop route requires one Application surface",
        ));
    }
    let surface = &application.surfaces[0];
    if application.schema == APPLICATION_V2_SCHEMA {
        validate_dynamic_surface(surface)?;
    }
    if !portable_inputs_supported(derivation)
        || derivation
            .inputs
            .iter()
            .any(|input| input.protocol != WORKSPACE_PROTOCOL)
    {
        return Err(profile(
            "a native desktop route consumes one workspace input and no other input",
        ));
    }
    if derivation.workspace_build.is_some()
        || derivation.workspace_compiler.is_some()
        || derivation.steps.len() != 1
    {
        return Err(profile(
            "a native desktop route has no workspace build and exactly one serving step",
        ));
    }
    let step = &derivation.steps[0];
    if step.protocol != NATIVE_PROTOCOL
        || step.op != "serve"
        || !step.argv.is_empty()
        || !step.cwd.is_empty()
        || !step.env.is_empty()
        || step.source.is_some()
        || step.root.is_some()
        || step.entry.is_some()
        || step.spa_fallback.is_some()
        || !step.state.is_empty()
        || !step.bindings.is_empty()
        || !step.peer_ports.is_empty()
        || !step.network.is_denied()
    {
        return Err(profile(
            "an ato.native@1 serving step declares only its descriptor and op = serve",
        ));
    }
    let descriptor = NativeDescriptor::from_step(step)
        .map_err(|error| profile(format!("native descriptor: {}", error.0)))?;
    // An argument vector addresses a program over the PTY the Adapter owns:
    // a Terminal or local-window route may state one. An app HTTP route has
    // no way to smuggle arguments into its executable.
    if !descriptor.argv.is_empty() && terminal.is_none() && !descriptor.local_window {
        return Err(profile(
            "a native argument vector is declared only on a Terminal or local-window route",
        ));
    }
    if descriptor.local_window
        && (terminal.is_some() || derivation.ports.len() != 1 || derivation.state.len() != 1)
    {
        return Err(profile(
            "a local-window route requires one observation Port, one filesystem home state slot and no terminal surface",
        ));
    }
    if derivation.requirements.host.is_some() {
        return Err(profile(
            "a native route states its platform as descriptor os/arch, not requirements.host",
        ));
    }
    let workspace = workspace_input(derivation)
        .ok_or_else(|| profile("native route omitted its workspace input"))?;
    if surface
        .artifact_ref
        .as_ref()
        .is_some_and(|reference| reference != &workspace.content_ref)
    {
        return Err(profile(
            "a native route's surface artifact does not name its workspace input",
        ));
    }
    if derivation.ports.is_empty() || derivation.ports.len() > MAX_NATIVE_PORTS {
        return Err(profile(
            "a native serving step exposes between one and eight logical Ports",
        ));
    }
    let mut ports = Vec::with_capacity(derivation.ports.len());
    let mut port_ids = BTreeSet::new();
    for port in &derivation.ports {
        // A Terminal route's one Port is the host-owned PTY: no guest TCP
        // port is promised, and the Adapter, not the app, owns the endpoint.
        let (protocol_ok, guest_ok) = match &terminal {
            Some(_) => (
                port.protocol == ato_formation::native_surface::TERMINAL_PORT_PROTOCOL,
                port.guest_port.is_none(),
            ),
            None if descriptor.local_window => {
                (port.protocol == HTTP_PROTOCOL, port.guest_port.is_none())
            }
            None => (
                port.protocol == HTTP_PROTOCOL,
                port.guest_port.is_some_and(|guest_port| guest_port != 0),
            ),
        };
        if !port_ids.insert(port.id.as_str())
            || !protocol_ok
            || !guest_ok
            || port.from != step.id
            || port.client_address_transport.is_some()
        {
            return Err(profile(
                "a native Port is one declared Port served by the native step",
            ));
        }
        if let Some(guest_port) = port.guest_port.or(descriptor.local_window.then_some(0)) {
            ports.push(ValidatedNativePort {
                id: port.id.clone(),
                guest_port,
            });
        }
    }
    if !port_ids.contains(surface.port.as_str()) {
        return Err(profile(
            "the Application surface does not name a Port this native step declares",
        ));
    }
    if derivation.state.len() > 1 {
        return Err(profile(
            "a native route permits at most one filesystem state slot",
        ));
    }
    for slot in &derivation.state {
        if slot.protocol != STATE_FILESYSTEM_PROTOCOL
            || slot.access != StateAccess::ReadWrite
            || !valid_state_key(&slot.id)
            || !valid_guest_mount(&slot.mount)
            || slot.mount == "/app"
        {
            return Err(profile(
                "native filesystem state must be one read-write ato.state.filesystem@1 slot at an absolute guest path other than /app",
            ));
        }
        // A native route runs without a mount namespace on both platforms this
        // increment models, so it must locate every slot by path. A slot that
        // needs a fixed mount is a declaration this Adapter cannot honour, and
        // admitting it would hand the app a path that does not exist.
        if slot.requires_fixed_mount() {
            return Err(profile(
                "a native route delivers its state by path (mount_required = false)",
            ));
        }
    }
    let source_route = matches!(
        descriptor.source,
        ato_formation::native_desktop::NativeArtifactSource::Source(_)
    );
    for requirement in &derivation.requirements.network {
        match requirement.phase {
            ato_formation::requirements::ExecutionPhase::Runtime => {}
            // A source build acquires crates and source bytes before the
            // artifact exists, and only a source route does.
            ato_formation::requirements::ExecutionPhase::Build if source_route => {}
            ato_formation::requirements::ExecutionPhase::Build => {
                return Err(profile(
                    "only a source-built native route declares a build-phase network requirement",
                ));
            }
            ato_formation::requirements::ExecutionPhase::Dependencies => {
                return Err(profile(
                    "a native route declares runtime egress and, for a source build, its build                      egress; a dependency phase belongs to another Adapter",
                ));
            }
        }
    }
    if let Some(startup) = &derivation.requirements.startup {
        startup.validate().map_err(|error| profile(error.0))?;
        if !port_ids.contains(startup.port.as_str()) {
            return Err(profile(
                "startup names a Port this native step does not declare",
            ));
        }
    }
    validate_route_requirements(contract, workspace, &port_ids, &surface.port)?;
    // A Terminal route is observed by exactly its declared operations. K may
    // not name an exchange the Adapter will not perform, and every declared
    // operation must be named: an operation nothing observes would let a Run
    // report a fully satisfied receipt without ever typing the input.
    if let Some(surface) = &terminal {
        if derivation.ports.len() != 1 || derivation.requirements.startup.is_some() {
            return Err(profile(
                "a native terminal route declares exactly one Terminal Port and no HTTP startup condition",
            ));
        }
        if contract.requirements.iter().any(|requirement| {
            matches!(
                requirement.verifier.as_str(),
                HTTP_CONTRACT_VERIFIER | TLS_CONTRACT_VERIFIER | SCENARIO_CONTRACT_VERIFIER
            )
        }) {
            return Err(profile(
                "a native terminal surface opens no listening socket; its observations are ato.contract.terminal@1 only",
            ));
        }
        let observations = contract
            .requirements
            .iter()
            .filter(|requirement| requirement.verifier == TERMINAL_CONTRACT_VERIFIER)
            .collect::<Vec<_>>();
        if observations.len() != surface.operations.len() {
            return Err(profile(
                "every declared terminal operation requires exactly one ato.contract.terminal@1 observation",
            ));
        }
        for operation in &surface.operations {
            let matching = observations
                .iter()
                .filter(|requirement| {
                    requirement.port.as_deref() == Some(surface.surface.port())
                        && requirement.path.as_deref() == Some(operation.path())
                })
                .count();
            if matching != 1 {
                return Err(profile(
                    "each declared terminal operation is observed exactly once, by its Port and path",
                ));
            }
        }
    }

    // A bundle-carried artifact is a declared blob of the digest the descriptor
    // states. The closure check already proved the reference resolves; this
    // proves it is an opaque blob inside the size bound, so no reader can
    // mistake it for a structured object.
    //
    // A remote reference and a source build carry no bundle blob at all: their
    // identity is the pinned digest the descriptor states, and the Run that
    // acquires them proves it. That is a different acquisition path, not a
    // missing artifact, so it is not an error here.
    if let Some(artifact) = descriptor.bundled_artifact() {
        let artifact_ref = parse_ref(artifact, "native artifact reference")?;
        let entry = bundle
            .descriptor(&artifact_ref)
            .ok_or_else(|| PortableBundleError::IncompleteClosure(artifact_ref.clone()))?;
        if entry.kind != PortableBundleObjectKind::Blob || entry.schema.is_some() {
            return Err(profile(
                "the native artifact reference must name an opaque blob",
            ));
        }
        if entry.size == 0 || entry.size > MAX_NATIVE_ARTIFACT_BYTES {
            return Err(profile(
                "the native artifact is empty or larger than the supported bound",
            ));
        }
        bundle.payload_bytes(&artifact_ref)?;
    }
    // A source build needs network at build time, and the build may only reach
    // the crate and source hosts this build defines. A route that asks for
    // anything else is refused here, before a host is asked to enforce it.
    for requirement in &derivation.requirements.network {
        if requirement.phase != ato_formation::requirements::ExecutionPhase::Build {
            continue;
        }
        if requirement.port != 443
            || !ato_formation::native_desktop::NATIVE_BUILD_EGRESS_HOSTS
                .contains(&requirement.host.as_str())
        {
            return Err(profile(format!(
                "a native source build may reach HTTPS on {:?} only",
                ato_formation::native_desktop::NATIVE_BUILD_EGRESS_HOSTS
            )));
        }
    }
    if source_route
        && !derivation
            .requirements
            .network
            .iter()
            .any(|req| req.phase == ato_formation::requirements::ExecutionPhase::Build)
    {
        return Err(profile(
            "a native source build declares the build-phase network it requires",
        ));
    }

    Ok(ValidatedNativeDescriptor {
        descriptor,
        ports,
        terminal: terminal.map(|surface| ValidatedNativeTerminal {
            port: surface.surface.port().to_owned(),
            surface,
        }),
    })
}

pub fn validate_route_profile(
    contract: &BoundContract,
    application: &ValidatedApplication,
    derivation: &BoundDerivation,
    host_native: bool,
) -> Result<PortableRealizationKind, PortableApplicationError> {
    if !matches!(
        application.schema.as_str(),
        APPLICATION_SCHEMA | APPLICATION_V2_SCHEMA
    ) || application.title.trim().is_empty()
    {
        return Err(profile("invalid portable Application object"));
    }
    if derivation.requirements.startup.is_some()
        && (derivation.steps.len() != 1
            || !matches!(
                derivation.steps[0].protocol.as_str(),
                PROCESS_PROTOCOL | OCI_PROTOCOL
            ))
    {
        return Err(profile(
            "startup is supported only on a single process or single OCI derivation",
        ));
    }
    if derivation.steps.len() > 1 {
        // Two separate questions, in order: is this a well-formed multi-step
        // route (shared), and can the Adapter its steps select actually
        // realize it (per protocol)? Facts of one Adapter never decide
        // admission of another.
        let surface_port = validate_service_group_structure(application, derivation)?;
        let realization = validate_service_group_adapter(application, derivation, surface_port)?;
        let input = workspace_input(derivation)
            .ok_or_else(|| profile("route omitted its workspace input"))?;
        validate_route_requirements(
            contract,
            input,
            &derivation
                .ports
                .iter()
                .map(|port| port.id.as_str())
                .collect(),
            surface_port,
        )?;
        return Ok(realization);
    }
    if application.surfaces.len() != 1
        || !portable_inputs_supported(derivation)
        || derivation.steps.len() != 1
        || derivation.ports.len() != 1
    {
        return Err(profile(
            "the initial profile requires one surface, input, serving step, and port",
        ));
    }
    if derivation.state.len() > 1
        || derivation.workspace_build.is_some()
        || derivation.workspace_compiler.is_some()
        || derivation.effects != EffectClass::Pure
    {
        return Err(profile(
            "the initial profile permits at most one state and forbids builds and non-pure effects",
        ));
    }
    let input =
        workspace_input(derivation).ok_or_else(|| profile("route omitted its workspace input"))?;
    let step = &derivation.steps[0];
    let port = &derivation.ports[0];
    // Step-scoped runtimes, state and Bindings belong to a service group. A
    // single-step route keeps them route-wide, so any of them here is a shape
    // this profile does not model.
    if !step.runtimes.is_empty() || !step.state.is_empty() || !step.bindings.is_empty() {
        return Err(profile(
            "a single-step route cannot declare step-scoped runtimes, state, or Bindings",
        ));
    }
    let surface = &application.surfaces[0];
    if input.protocol != WORKSPACE_PROTOCOL
        || port.protocol != HTTP_PROTOCOL
        || port.from != step.id
        || surface.port != port.id
        || surface
            .artifact_ref
            .as_ref()
            .is_some_and(|reference| reference != &input.content_ref)
    {
        return Err(profile(
            "application surface and derivation do not name one workspace-backed HTTP route",
        ));
    }
    if let Some(binding) = application.bindings.iter().find(|binding| {
        step.env
            .contains_key(&application_binding_environment_name(binding))
    }) {
        return Err(profile(format!(
            "Binding `{}` conflicts with an authored environment value",
            binding.id
        )));
    }
    let realization = match step.protocol.as_str() {
        BROWSER_PROTOCOL => {
            if !application.bindings.is_empty() {
                return Err(profile(
                    "static-web derivations do not support runtime Bindings",
                ));
            }
            if application.schema != APPLICATION_SCHEMA {
                return Err(profile(
                    "static-web derivations require an ato.application/1 surface",
                ));
            }
            if !derivation.runtimes.is_empty()
                || step.op != "serve"
                || step.source.as_deref() != Some(input.id.as_str())
                || !step.argv.is_empty()
                || !step.cwd.is_empty()
                || !step.env.is_empty()
                || step.root.is_some()
                || port.guest_port.is_some()
                || surface.entry.as_deref() != step.entry.as_deref()
                || surface.spa_fallback != Some(step.spa_fallback.unwrap_or(false))
            {
                return Err(profile(
                    "static-web derivation does not match its application surface",
                ));
            }
            PortableRealizationKind::StaticWeb
        }
        PROCESS_PROTOCOL => {
            if let Some(startup) = &derivation.requirements.startup {
                startup.validate().map_err(|error| profile(error.0))?;
                if startup.port != port.id {
                    return Err(profile("startup names an undeclared process Port"));
                }
            }
            if application.schema == APPLICATION_V2_SCHEMA {
                validate_dynamic_surface(surface)?;
            }
            if derivation.runtimes.is_empty()
                || derivation
                    .runtimes
                    .values()
                    .any(|value| value.trim().is_empty())
                || step.op != "serve"
                || step.argv.is_empty()
                || step.argv[0].trim().is_empty()
                || !valid_workspace_relative(&step.cwd)
                || step.argv.iter().any(|value| value.contains('\0'))
                || step.env.iter().any(|(name, value)| {
                    name.is_empty() || name.contains('=') || value.contains('\0')
                })
                || step.source.is_some()
                || step.root.is_some()
                || step.entry.is_some()
                || step.spa_fallback.is_some()
                || port.guest_port.is_none()
            {
                return Err(profile(
                    "process derivation is outside the declared process HTTP profile",
                ));
            }
            PortableRealizationKind::LocalProcess
        }
        OCI_PROTOCOL => {
            if application.schema != APPLICATION_V2_SCHEMA {
                return Err(profile(
                    "OCI derivations require a logical ato.application/2 surface",
                ));
            }
            validate_dynamic_surface(surface)?;
            let image = derivation
                .runtimes
                .get(OCI_IMAGE_RUNTIME)
                .ok_or_else(|| profile("OCI derivation omitted oci.image"))?;
            let platform = derivation
                .runtimes
                .get(OCI_PLATFORM_RUNTIME)
                .ok_or_else(|| profile("OCI derivation omitted oci.platform"))?;
            validate_immutable_oci_image(image)?;
            validate_oci_platform(platform)?;
            oci_resource_limits(&derivation.runtimes)?;
            if let Some(user) = derivation.runtimes.get(OCI_USER_RUNTIME) {
                user.parse::<OciUser>()
                    .map_err(|error| profile(error.to_string()))?;
            }
            // The route's one Port is where the startup probe must land; a
            // name that is not this route's Port would never be observed.
            if let Some(startup) = &derivation.requirements.startup {
                startup.validate().map_err(|error| profile(error.0))?;
                if startup.port != port.id {
                    return Err(profile("startup names an undeclared OCI Port"));
                }
            }
            if let Some(entrypoint) = derivation.runtimes.get(OCI_ENTRYPOINT_RUNTIME) {
                validate_oci_entrypoint(entrypoint)?;
            }
            if let Some(target) = derivation.runtimes.get(OCI_WORKSPACE_MOUNT_RUNTIME) {
                validate_oci_workspace_mount(target)?;
            }
            if let Some(directory) = derivation.runtimes.get(OCI_WORKING_DIR_RUNTIME) {
                validate_oci_working_dir(directory)?;
            }
            if derivation.runtimes.len()
                != 5 + usize::from(derivation.runtimes.contains_key(OCI_ENTRYPOINT_RUNTIME))
                    + usize::from(
                        derivation
                            .runtimes
                            .contains_key(OCI_WORKSPACE_MOUNT_RUNTIME),
                    )
                    + usize::from(derivation.runtimes.contains_key(OCI_WORKING_DIR_RUNTIME))
                    + usize::from(derivation.runtimes.contains_key(OCI_USER_RUNTIME))
                || step.op != "serve"
                || step.argv.is_empty()
                || step.argv.iter().any(|value| value.contains('\0'))
                || !valid_workspace_relative(&step.cwd)
                || step.env.iter().any(|(name, value)| {
                    name.is_empty() || name.contains('=') || value.contains('\0')
                })
                || step.source.is_some()
                || step.root.is_some()
                || step.entry.is_some()
                || step.spa_fallback.is_some()
                || (port.guest_port.is_none() && !host_native)
            {
                return Err(profile(
                    "OCI derivation is outside the declared container HTTP profile",
                ));
            }
            PortableRealizationKind::OciContainer
        }
        protocol => {
            return Err(profile(format!(
                "unsupported portable serving protocol `{protocol}`"
            )));
        }
    };

    if let Some(state) = derivation.state.first() {
        if realization == PortableRealizationKind::StaticWeb {
            return Err(profile(
                "static-web derivations cannot declare filesystem state",
            ));
        }
        if state.protocol != STATE_FILESYSTEM_PROTOCOL
            || state.access != StateAccess::ReadWrite
            || !valid_state_key(&state.id)
            || !valid_guest_mount(&state.mount)
            || state.mount == "/app"
        {
            return Err(profile(
                "portable filesystem state must be one read-write ato.state.filesystem@1 slot at an absolute guest path other than /app",
            ));
        }
    }

    validate_route_requirements(
        contract,
        input,
        &BTreeSet::from([port.id.as_str()]),
        port.id.as_str(),
    )?;
    Ok(realization)
}

/// The Contract's requirements against one workspace input and the one Port
/// the Application Surface serves.
fn validate_route_requirements(
    contract: &BoundContract,
    input: &BoundInput,
    observation_ports: &BTreeSet<&str>,
    surface_port: &str,
) -> Result<(), PortableApplicationError> {
    let requirement_ids = contract
        .requirements
        .iter()
        .map(|requirement| requirement.id.as_str())
        .collect::<BTreeSet<_>>();
    if requirement_ids.len() != contract.requirements.len() {
        return Err(profile("contract contains duplicate requirement ids"));
    }
    for requirement in &contract.requirements {
        match requirement.verifier.as_str() {
            WORKSPACE_CONTRACT_VERIFIER => {
                if requirement.input.as_deref() != Some(input.id.as_str())
                    || requirement.digest.as_deref() != Some(input.content_ref.as_str())
                {
                    return Err(profile(
                        "workspace requirement does not bind the portable tree",
                    ));
                }
            }
            HTTP_CONTRACT_VERIFIER => {
                if !requirement
                    .port
                    .as_deref()
                    .is_some_and(|port| observation_ports.contains(port))
                    || requirement.method.as_deref() != Some("GET")
                {
                    return Err(profile(
                        "HTTP requirement does not target a declared observation Port",
                    ));
                }
                let path = requirement.path.as_deref().unwrap_or("/");
                if !path.starts_with('/')
                    || path.starts_with("//")
                    || path
                        .chars()
                        .any(|c| c.is_ascii_control() || c.is_ascii_whitespace())
                    || path.contains("#")
                {
                    return Err(profile(
                        "HTTP requirement path is not an origin-relative target",
                    ));
                }
                if let Some(digest) = &requirement.body_digest {
                    parse_ref(digest, "HTTP body_digest")?;
                }
            }
            INSTANCE_SNAPSHOT_CONTRACT_VERIFIER => {
                let digest = requirement
                    .digest
                    .as_deref()
                    .ok_or_else(|| profile("Instance snapshot requirement omitted its digest"))?;
                parse_ref(digest, "Instance snapshot digest")?;
                if requirement.port.is_some()
                    || requirement.method.is_some()
                    || requirement.path.is_some()
                    || requirement.status.is_some()
                    || requirement.body_digest.is_some()
                    || requirement.input.is_some()
                {
                    return Err(profile(
                        "Instance snapshot requirement contains unrelated observation fields",
                    ));
                }
            }
            TLS_CONTRACT_VERIFIER => {
                if !requirement
                    .port
                    .as_deref()
                    .is_some_and(|port| observation_ports.contains(port))
                {
                    return Err(profile(
                        "TLS requirement does not target a declared observation Port",
                    ));
                }
                let server_name = requirement.server_name.as_deref().unwrap_or_default();
                validate_tls_server_name(server_name)
                    .map_err(|detail| profile(format!("TLS requirement server_name: {detail}")))?;
                if requirement.start.is_none() {
                    return Err(profile("TLS requirement omitted its start mode"));
                }
                if requirement.method.is_some()
                    || requirement.path.is_some()
                    || requirement.status.is_some()
                    || requirement.body_digest.is_some()
                    || requirement.input.is_some()
                    || requirement.digest.is_some()
                {
                    return Err(profile(
                        "TLS requirement contains unrelated observation fields",
                    ));
                }
            }
            SCENARIO_CONTRACT_VERIFIER => {
                if requirement.port.as_deref() != Some(surface_port) {
                    return Err(profile(
                        "scenario requirement does not target the declared application surface",
                    ));
                }
                let digest = requirement
                    .digest
                    .as_deref()
                    .ok_or_else(|| profile("scenario requirement omitted its digest"))?;
                parse_ref(digest, "scenario digest")?;
                if requirement.method.is_some()
                    || requirement.path.is_some()
                    || requirement.status.is_some()
                    || requirement.body_digest.is_some()
                    || requirement.input.is_some()
                {
                    return Err(profile(
                        "scenario requirement contains unrelated observation fields",
                    ));
                }
            }
            TERMINAL_CONTRACT_VERIFIER => {
                if !requirement
                    .port
                    .as_deref()
                    .is_some_and(|port| observation_ports.contains(port))
                {
                    return Err(profile(
                        "terminal requirement does not target a declared observation Port",
                    ));
                }
                if !requirement
                    .path
                    .as_deref()
                    .is_some_and(|operation| operation.starts_with('/'))
                {
                    return Err(profile(
                        "terminal requirement names no declared operation path",
                    ));
                }
                if let Some(digest) = &requirement.body_digest {
                    parse_ref(digest, "terminal output digest")?;
                }
                if requirement.method.is_some()
                    || requirement.status.is_some()
                    || requirement.input.is_some()
                    || requirement.digest.is_some()
                    || requirement.server_name.is_some()
                    || requirement.start.is_some()
                {
                    return Err(profile(
                        "terminal requirement carries only its Port, operation path and optional output digest",
                    ));
                }
            }
            verifier => {
                return Err(profile(format!(
                    "unsupported required verifier `{verifier}`"
                )));
            }
        }
    }
    Ok(())
}

fn validate_oci_entrypoint(entrypoint: &str) -> Result<(), PortableApplicationError> {
    if !entrypoint.starts_with('/')
        || entrypoint.contains(['\0', '\\', ','])
        || entrypoint
            .split('/')
            .skip(1)
            .any(|segment| segment.is_empty() || matches!(segment, "." | ".."))
    {
        return Err(profile(
            "OCI entrypoint must be an absolute traversal-free guest path",
        ));
    }
    Ok(())
}

fn validate_oci_workspace_mount(target: &str) -> Result<(), PortableApplicationError> {
    if !valid_guest_mount(target) || target.contains(',') {
        return Err(profile(
            "OCI workspace mount must be an absolute traversal-free guest path",
        ));
    }
    Ok(())
}

fn validate_oci_working_dir(directory: &str) -> Result<(), PortableApplicationError> {
    if !valid_guest_mount(directory) || directory.contains(',') {
        return Err(profile(
            "OCI working directory must be an absolute traversal-free guest path",
        ));
    }
    Ok(())
}

/// `(memory_bytes, cpu_limit_millis, pids_limit)`, each required and positive.
fn oci_resource_limits(
    runtimes: &BTreeMap<String, String>,
) -> Result<(u64, u64, u64), PortableApplicationError> {
    let mut values = [0u64; 3];
    for (slot, key) in values.iter_mut().zip([
        OCI_MEMORY_BYTES_RUNTIME,
        OCI_CPU_MILLIS_RUNTIME,
        OCI_PIDS_LIMIT_RUNTIME,
    ]) {
        let value = runtimes
            .get(key)
            .ok_or_else(|| profile(format!("OCI derivation omitted {key}")))?;
        *slot = value
            .parse::<u64>()
            .map_err(|_| profile(format!("OCI runtime value `{key}` is not an integer")))?;
        if *slot == 0 {
            return Err(profile(format!(
                "OCI runtime value `{key}` must be positive"
            )));
        }
    }
    Ok((values[0], values[1], values[2]))
}

/// Shape and reference integrity shared by every multi-step route: the
/// Surface, the step and Port bounds, step-scoped base fields, and the rule
/// that each state slot and Binding is visible to exactly one service.
///
/// What the selected step protocol can actually realize is the Adapter's own
/// validation. Keeping the two apart means a fact of one Adapter never decides
/// admission of another, and it is what lets a native process group reuse the
/// OCI group's structural bar without inheriting its container profile.
fn validate_service_group_structure<'a>(
    application: &ValidatedApplication,
    derivation: &'a BoundDerivation,
) -> Result<&'a str, PortableApplicationError> {
    use ato_portable_route::oci_service_group::{
        OCI_SERVICE_GROUP_MAX_PORTS, OCI_SERVICE_GROUP_MAX_SERVICES,
        OCI_SERVICE_GROUP_MIN_SERVICES, is_service_name,
    };

    if application.schema != APPLICATION_V2_SCHEMA
        || application.surfaces.len() != 1
        || !portable_inputs_supported(derivation)
    {
        return Err(profile(
            "a service group requires one ato.application/2 Surface and one workspace input",
        ));
    }
    let surface = &application.surfaces[0];
    validate_dynamic_surface(surface)?;
    if !(OCI_SERVICE_GROUP_MIN_SERVICES..=OCI_SERVICE_GROUP_MAX_SERVICES)
        .contains(&derivation.steps.len())
        || derivation.ports.is_empty()
        || derivation.ports.len() > OCI_SERVICE_GROUP_MAX_PORTS
    {
        return Err(profile(
            "a service group has 2-4 serving steps and 1-8 Ports",
        ));
    }
    if derivation.state.len() > 1
        || derivation.workspace_build.is_some()
        || derivation.workspace_compiler.is_some()
    {
        return Err(profile(
            "a service group permits at most one state and forbids builds",
        ));
    }
    let has_tcp_egress = application
        .bindings
        .iter()
        .any(|binding| binding.protocol == TCP_EGRESS_PROTOCOL);
    let valid_effect = if has_tcp_egress {
        matches!(
            derivation.effects,
            EffectClass::RequiresConfirmation | EffectClass::NonRepeatable
        )
    } else {
        derivation.effects == EffectClass::Pure
    };
    if !valid_effect {
        return Err(profile(if has_tcp_egress {
            "a service group with tcp-egress requires confirmation or is non-repeatable"
        } else {
            "a service group without tcp-egress must be pure"
        }));
    }

    let binding_ids = application
        .bindings
        .iter()
        .map(|binding| binding.id.as_str())
        .collect::<BTreeSet<_>>();
    let state_ids = derivation
        .state
        .iter()
        .map(|state| state.id.as_str())
        .collect::<BTreeSet<_>>();
    let mut step_ids = BTreeSet::new();
    let mut state_readers = BTreeMap::<&str, usize>::new();
    let mut binding_readers = BTreeMap::<&str, usize>::new();
    for step in &derivation.steps {
        if !is_service_name(&step.id) || !step_ids.insert(step.id.as_str()) {
            return Err(profile(format!(
                "service `{}` is not a unique DNS label",
                step.id
            )));
        }
        if step.op != "serve"
            || step.argv.is_empty()
            || step.argv.iter().any(|value| value.contains('\0'))
            || !valid_workspace_relative(&step.cwd)
            || step
                .env
                .iter()
                .any(|(name, value)| name.is_empty() || name.contains('=') || value.contains('\0'))
            || step.source.is_some()
            || step.root.is_some()
            || step.entry.is_some()
            || step.spa_fallback.is_some()
        {
            return Err(profile(format!(
                "service `{}` is outside the declared serving-step profile",
                step.id
            )));
        }
        let mut seen = BTreeSet::new();
        for state_id in &step.state {
            let Some(_) = derivation
                .state
                .iter()
                .find(|state| &state.id == state_id)
                .filter(|_| seen.insert(state_id.as_str()))
            else {
                return Err(profile(format!(
                    "service `{}` names undeclared or repeated state `{state_id}`",
                    step.id
                )));
            };
            *state_readers.entry(state_id.as_str()).or_default() += 1;
        }
        // Environment names only need to be unique WITHIN a service: each
        // service is its own process or container, so siblings may reuse one.
        let mut seen = BTreeSet::new();
        for binding_id in &step.bindings {
            if !binding_ids.contains(binding_id.as_str()) || !seen.insert(binding_id.as_str()) {
                return Err(profile(format!(
                    "service `{}` names undeclared or repeated Binding `{binding_id}`",
                    step.id
                )));
            }
            let binding = application
                .bindings
                .iter()
                .find(|binding| binding.id == *binding_id)
                .ok_or_else(|| profile("service names an undeclared Binding"))?;
            if step
                .env
                .contains_key(&application_binding_environment_name(binding))
            {
                return Err(profile(format!(
                    "Binding `{binding_id}` conflicts with an authored environment value of service `{}`",
                    step.id
                )));
            }
            *binding_readers.entry(binding_id.as_str()).or_default() += 1;
        }
    }
    for (what, ids, readers) in [
        ("state", &state_ids, &state_readers),
        ("Binding", &binding_ids, &binding_readers),
    ] {
        if let Some(id) = ids.iter().find(|id| readers.get(*id) != Some(&1)) {
            return Err(profile(format!(
                "{what} `{id}` must be visible to exactly one service"
            )));
        }
    }
    for state in &derivation.state {
        if state.protocol != STATE_FILESYSTEM_PROTOCOL
            || state.access != StateAccess::ReadWrite
            || !valid_state_key(&state.id)
            || !valid_guest_mount(&state.mount)
            || state.mount == "/app"
        {
            return Err(profile(
                "portable filesystem state must be one read-write ato.state.filesystem@1 slot at an absolute guest path other than /app",
            ));
        }
    }

    let mut port_ids = BTreeSet::new();
    let mut guest_ports = BTreeSet::new();
    let mut surface_port = None;
    for port in &derivation.ports {
        let Some(guest_port) = port.guest_port.filter(|port| *port != 0) else {
            return Err(profile(format!(
                "Port `{}` omitted its guest port",
                port.id
            )));
        };
        if !port_ids.insert(port.id.as_str())
            || !step_ids.contains(port.from.as_str())
            || !guest_ports.insert((port.from.as_str(), guest_port))
        {
            return Err(profile(format!(
                "Port `{}` is repeated or not served by one declared service",
                port.id
            )));
        }
        let expected = if port.id == surface.port {
            surface_port = Some(port.id.as_str());
            HTTP_PROTOCOL
        } else {
            TCP_PROTOCOL
        };
        if port.protocol != expected {
            return Err(profile(format!(
                "Port `{}` must use {expected}: only the Surface Port is HTTP",
                port.id
            )));
        }
    }
    if let Some(step) = derivation
        .steps
        .iter()
        .find(|step| !derivation.ports.iter().any(|port| port.from == step.id))
    {
        return Err(profile(format!(
            "service `{}` serves no Port and cannot report readiness",
            step.id
        )));
    }
    surface_port.ok_or_else(|| profile("no service serves the Application Surface Port"))
}

/// Which Adapter the route's serving steps select, and whether that Adapter
/// admits the shape the shared structure check accepted.
fn validate_service_group_adapter(
    application: &ValidatedApplication,
    derivation: &BoundDerivation,
    _surface_port: &str,
) -> Result<PortableRealizationKind, PortableApplicationError> {
    let mut protocols = derivation
        .steps
        .iter()
        .map(|step| step.protocol.as_str())
        .collect::<BTreeSet<_>>();
    if protocols.len() != 1 {
        return Err(profile(
            "a service group's serving steps must select one Adapter protocol",
        ));
    }
    match protocols.pop_first() {
        Some(OCI_PROTOCOL) => validate_oci_service_group(application, derivation),
        Some(PROCESS_PROTOCOL) => validate_process_service_group(application, derivation),
        Some(other) => Err(profile(format!(
            "a service group requires {PROCESS_PROTOCOL} or {OCI_PROTOCOL} serving steps, not `{other}`"
        ))),
        None => Err(profile("a service group declares no serving step")),
    }
}

/// The OCI service group profile: 2–4 `ato.oci@1` serving steps of one
/// Derivation, realized together on one Runner behind one Surface.
///
/// This is the Adapter half only; the shared structure check has already
/// verified Ports, visibility, and the exactly-one-reader rule. Behaviour and
/// the resulting `DerivationRef` for existing OCI groups are unchanged.
fn validate_oci_service_group(
    application: &ValidatedApplication,
    derivation: &BoundDerivation,
) -> Result<PortableRealizationKind, PortableApplicationError> {
    use ato_portable_route::oci_service_group::group_totals;

    if derivation.runtimes.len() != 1 {
        return Err(profile(
            "an OCI service group shares only oci.platform at the route level",
        ));
    }
    validate_oci_platform(
        derivation
            .runtimes
            .get(OCI_PLATFORM_RUNTIME)
            .ok_or_else(|| profile("OCI service group omitted oci.platform"))?,
    )?;

    let model_input_ids = derivation
        .inputs
        .iter()
        .filter(|input| input.protocol == ato_formation::model_set::MODEL_SET_PROTOCOL)
        .map(|input| input.id.as_str())
        .collect::<BTreeSet<_>>();
    let mut input_readers = BTreeSet::new();
    let mut limits = Vec::with_capacity(derivation.steps.len());
    for step in &derivation.steps {
        if step.protocol != OCI_PROTOCOL {
            return Err(profile(format!(
                "service `{}` is outside the declared container profile",
                step.id
            )));
        }
        let image = step
            .runtimes
            .get(OCI_IMAGE_RUNTIME)
            .ok_or_else(|| profile(format!("service `{}` omitted oci.image", step.id)))?;
        validate_immutable_oci_image(image)?;
        limits.push(oci_resource_limits(&step.runtimes)?);
        if let Some(user) = step.runtimes.get(OCI_USER_RUNTIME) {
            user.parse::<OciUser>()
                .map_err(|error| profile(error.to_string()))?;
        }
        if let Some(entrypoint) = step.runtimes.get(OCI_ENTRYPOINT_RUNTIME) {
            validate_oci_entrypoint(entrypoint)?;
        }
        let workspace_mount = match step.runtimes.get(OCI_WORKSPACE_MOUNT_RUNTIME) {
            Some(target) => {
                validate_oci_workspace_mount(target)?;
                target.as_str()
            }
            None => "/app",
        };
        for state_id in &step.state {
            if let Some(state) = derivation.state.iter().find(|state| &state.id == state_id)
                && state.mount == workspace_mount
            {
                return Err(profile(format!(
                    "service `{}` mounts state over its workspace",
                    step.id
                )));
            }
        }
        if let Some(raw) = step
            .runtimes
            .get(ato_portable_route::oci_component_inputs::OCI_INPUT_IDS_RUNTIME)
        {
            let ids =
                ato_portable_route::oci_component_inputs::parse_input_ids(raw).map_err(profile)?;
            let projected_names = ids
                .iter()
                .map(|id| ato_portable_route::oci_component_inputs::input_env_name(id))
                .chain(std::iter::once("ATO_OUTPUT_DIR".to_owned()))
                .collect::<BTreeSet<_>>();
            if step.env.keys().any(|name| projected_names.contains(name))
                || application
                    .bindings
                    .iter()
                    .filter(|binding| step.bindings.contains(&binding.id))
                    .any(|binding| {
                        projected_names.contains(&application_binding_environment_name(binding))
                    })
                || std::iter::once(workspace_mount)
                    .chain(
                        derivation
                            .state
                            .iter()
                            .filter(|state| step.state.contains(&state.id))
                            .map(|state| state.mount.as_str()),
                    )
                    .any(|target| {
                        Path::new(target).starts_with("/.ato-data")
                            || Path::new("/.ato-data").starts_with(target)
                    })
            {
                return Err(profile(
                    "component input/output conflicts with environment or mounts",
                ));
            }
            for id in ids {
                if id != ato_portable_route::oci_component_inputs::ASSETS_INPUT_ID
                    && !model_input_ids.contains(id.as_str())
                {
                    return Err(profile(format!(
                        "service `{}` selects undeclared input `{id}`",
                        step.id
                    )));
                }
                input_readers.insert(id);
            }
        }
        if step.runtimes.len()
            != 4 + usize::from(
                step.runtimes
                    .contains_key(ato_portable_route::oci_component_inputs::OCI_INPUT_IDS_RUNTIME),
            ) + usize::from(step.runtimes.contains_key(OCI_ENTRYPOINT_RUNTIME))
                + usize::from(step.runtimes.contains_key(OCI_WORKSPACE_MOUNT_RUNTIME))
                + usize::from(step.runtimes.contains_key(OCI_USER_RUNTIME))
        {
            return Err(profile(format!(
                "service `{}` declares a runtime fact this profile does not model",
                step.id
            )));
        }
    }
    if model_input_ids
        .iter()
        .any(|id| !input_readers.contains(*id))
    {
        return Err(profile(
            "Model Set input has no explicitly declared service consumer",
        ));
    }
    if group_totals(limits).is_none() {
        return Err(profile(
            "OCI service group resource limits exceed the group budget",
        ));
    }
    Ok(PortableRealizationKind::OciServiceGroup)
}

/// The native process service group profile: 2–4 `ato.process@1` serving steps
/// of one Derivation, supervised together by the local Runtime.
///
/// Port binding is explicit: each service receives `ATO_ENDPOINT_<PORT>_PORT`
/// for the Ports it serves and for the peer Ports its D declares. This adapter
/// never infers a Port from argv.
fn validate_process_service_group(
    application: &ValidatedApplication,
    derivation: &BoundDerivation,
) -> Result<PortableRealizationKind, PortableApplicationError> {
    if !derivation.runtimes.is_empty() {
        return Err(profile(
            "a native process service group declares every runtime per service",
        ));
    }
    if derivation
        .inputs
        .iter()
        .any(|input| input.protocol == ato_formation::model_set::MODEL_SET_PROTOCOL)
    {
        return Err(profile(
            "a native process service group does not yet deliver Model Set inputs",
        ));
    }
    if application
        .bindings
        .iter()
        .any(|binding| binding.protocol == TCP_EGRESS_PROTOCOL)
    {
        return Err(profile(
            "a native process service group does not model tcp-egress Bindings",
        ));
    }
    // Filesystem state on macOS needs the Linux bubblewrap path, and this
    // increment does not carry it into the group supervisor. Refusing it is
    // explicit; silently ignoring the declaration would change what D means.
    if !derivation.state.is_empty() {
        return Err(profile(
            "a native process service group does not yet model filesystem state",
        ));
    }
    for (index, step) in derivation.steps.iter().enumerate() {
        if step.protocol != PROCESS_PROTOCOL {
            return Err(profile(format!(
                "service `{}` is not a native process serving step",
                step.id
            )));
        }
        let python = step
            .runtimes
            .get(PYTHON_RUNTIME)
            .filter(|value| !value.trim().is_empty());
        if python.is_none() || step.runtimes.len() != 1 {
            return Err(profile(format!(
                "service `{}` must declare only its python runtime",
                step.id
            )));
        }
        // A peer edge is an authority grant. It may name only a Port this
        // route declares, served by a different service that starts earlier,
        // so the supervisor can prove the target was ready before the
        // consumer started.
        let mut seen = BTreeSet::new();
        for peer in &step.peer_ports {
            if !seen.insert(peer.as_str()) {
                return Err(profile(format!(
                    "service `{}` repeats peer Port `{peer}`",
                    step.id
                )));
            }
            let port = derivation
                .ports
                .iter()
                .find(|port| &port.id == peer)
                .ok_or_else(|| {
                    profile(format!(
                        "service `{}` names undeclared peer Port `{peer}`",
                        step.id
                    ))
                })?;
            if port.from == step.id {
                return Err(profile(format!(
                    "service `{}` names its own Port `{peer}` as a peer",
                    step.id
                )));
            }
            if !matches!(port.protocol.as_str(), HTTP_PROTOCOL | TCP_PROTOCOL) {
                return Err(profile(format!(
                    "peer Port `{peer}` must be an HTTP or TCP Port"
                )));
            }
            let provider = derivation
                .steps
                .iter()
                .position(|candidate| candidate.id == port.from)
                .ok_or_else(|| profile(format!("peer Port `{peer}` has no serving step")))?;
            if provider >= index {
                return Err(profile(format!(
                    "service `{}` names peer Port `{peer}` served by a later service",
                    step.id
                )));
            }
        }
    }
    Ok(PortableRealizationKind::ProcessServiceGroup)
}

fn valid_guest_mount(target: &str) -> bool {
    target.starts_with('/')
        && target != "/"
        && !target.contains(['\0', '\\'])
        && target
            .split('/')
            .skip(1)
            .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

fn valid_state_key(value: &str) -> bool {
    let mut bytes = value.bytes();
    matches!(bytes.next(), Some(b'a'..=b'z'))
        && value.len() <= 64
        && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

fn validate_dynamic_surface(
    surface: &ValidatedApplicationSurface,
) -> Result<(), PortableApplicationError> {
    if surface.artifact_ref.is_some()
        || surface.entry.is_some()
        || surface.spa_fallback.is_some()
        || !surface.path.starts_with('/')
        || surface.path.starts_with("//")
        || surface.path.contains(['\0', '?', '#'])
    {
        return Err(profile("dynamic application surface is invalid"));
    }
    Ok(())
}

fn valid_workspace_relative(value: &str) -> bool {
    if value.is_empty() || value == "." {
        return true;
    }
    if value.starts_with('/') || value.starts_with('\\') || value.contains('\0') {
        return false;
    }
    value
        .split(['/', '\\'])
        .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

fn validate_immutable_oci_image(value: &str) -> Result<(), PortableApplicationError> {
    let Some((repository, digest)) = value.rsplit_once("@sha256:") else {
        return Err(profile(
            "OCI image must be a repository reference pinned with @sha256:<digest>",
        ));
    };
    if repository.is_empty()
        || repository.contains(char::is_whitespace)
        || digest.len() != 64
        || !digest
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err(profile("OCI image reference is not immutable"));
    }
    Ok(())
}

fn validate_oci_platform(value: &str) -> Result<(), PortableApplicationError> {
    let Some((os, architecture)) = value.split_once('/') else {
        return Err(profile("OCI platform must be declared as os/architecture"));
    };
    if os != "linux" || !matches!(architecture, "amd64" | "arm64") {
        return Err(profile(format!("unsupported OCI platform `{value}`")));
    }
    Ok(())
}

pub(crate) fn validate_static_http_paths(
    contract: &BoundContract,
    application: &ValidatedApplication,
    tree: &PortableTreeV1,
) -> Result<(), PortableApplicationError> {
    let surface = &application.surfaces[0];
    let entry = surface
        .entry
        .as_deref()
        .ok_or_else(|| profile("static surface omitted its entry"))?;
    for requirement in &contract.requirements {
        if requirement.verifier != HTTP_CONTRACT_VERIFIER {
            continue;
        }
        let path = requirement.path.as_deref().unwrap_or("/");
        let artifact_path = path.strip_prefix('/').unwrap_or(path);
        let artifact_path = if artifact_path.is_empty() {
            entry
        } else {
            artifact_path
        };
        if !tree.entries.iter().any(|entry| entry.path == artifact_path) {
            return Err(profile(
                "HTTP requirement does not name a file in the portable tree",
            ));
        }
        if requirement.body_digest.is_some() && artifact_path == entry {
            return Err(profile(
                "the initial hosted profile cannot preserve an entry-document body digest",
            ));
        }
    }
    Ok(())
}

pub(crate) fn validate_tree(
    bundle: &PortableApplicationBundle,
    tree: &PortableTreeV1,
    expected_schema: &str,
) -> Result<(), PortableApplicationError> {
    if tree.schema != expected_schema || tree.entries.is_empty() {
        return Err(profile("portable tree must contain at least one file"));
    }
    let mut previous: Option<&str> = None;
    for entry in &tree.entries {
        validate_relative_path(&entry.path).map_err(|error| profile(error.to_string()))?;
        if previous.is_some_and(|path| path >= entry.path.as_str()) {
            return Err(profile(
                "portable tree entries must be uniquely sorted by path",
            ));
        }
        previous = Some(&entry.path);
        let expected_media_type = portable_media_type(&entry.path, expected_schema)?;
        if entry.media_type != expected_media_type {
            return Err(profile(format!("media type mismatch for `{}`", entry.path)));
        }
        let reference = parse_ref(&entry.content_ref, "tree entry content_ref")?;
        let descriptor = bundle
            .descriptor(&reference)
            .ok_or_else(|| PortableBundleError::IncompleteClosure(reference.clone()))?;
        if descriptor.kind != PortableBundleObjectKind::Blob
            || descriptor.size != entry.size
            || descriptor.schema.is_some()
        {
            return Err(profile(format!(
                "invalid blob descriptor for `{}`",
                entry.path
            )));
        }
    }
    Ok(())
}

pub fn portable_media_type(
    path: &str,
    tree_schema: &str,
) -> Result<&'static str, PortableApplicationError> {
    if let Some(media_type) = media_type_for(path) {
        return Ok(media_type);
    }
    if tree_schema == PORTABLE_TREE_V2_SCHEMA {
        return Ok("application/octet-stream");
    }
    Err(profile(format!("unsupported media type for `{path}`")))
}

/// The execution-time runtime policy for a sealed Derivation.
///
/// The refusal code is the first token of the message on purpose: the
/// validator agent classifies by message, and a reporting path must be able
/// to say "this bundle pins an affected Node" instead of "unknown failure".
pub(crate) fn validate_runtime_policy(
    derivation: &BoundDerivation,
) -> Result<(), PortableApplicationError> {
    ato_formation::runtime_policy::derivation_runtime_policy(derivation)
        .map_err(|refusal| profile(format!("{}: {}", refusal.code, refusal.message)))
}
