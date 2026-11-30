use std::collections::{BTreeMap, BTreeSet};

use ato_computation::ContentRef;
use ato_formation::authoring::{
    BOUND_CONTRACT_SCHEMA, BOUND_DERIVATION_SCHEMA, BoundContract, BoundDerivation,
    INSTANCE_SNAPSHOT_CONTRACT_VERIFIER, STATE_FILESYSTEM_PROTOCOL,
};
use ato_portable_bundle::{
    PORTABLE_APPLICATION_BUNDLE_VERSION_V4, PortableApplicationBundle, PortableBundleError,
    PortableBundleObjectKind, PortableDependencyProfile, decode_portable_application_bundle,
    validate_portable_application_closure,
};
use serde::de::DeserializeOwned;

use crate::error::PortableApplicationError;
use crate::oci_archive;
use crate::registry::portable_reference_registry;
use crate::route::{
    PortableRealizationKind, ValidatedPortableApplication, validate_initial_route_with_bundle,
    validate_runtime_policy, validate_static_http_paths, validate_tree, validated_application,
    validated_model_sets, validated_scenarios, workspace_input,
};
use crate::snapshot::{
    INSTANCE_SNAPSHOT_SCHEMA, InstanceSnapshotV1, validate_asset_bindings, validate_snapshot,
    validate_snapshot_resource_bytes,
};
use crate::{
    OCI_IMAGE_RUNTIME, OCI_PLATFORM_RUNTIME, OCI_PROTOCOL, PORTABLE_TREE_SCHEMA,
    PORTABLE_TREE_V2_SCHEMA, PortableTreeV1,
};

pub fn validate_bundle_closure(
    bundle: &PortableApplicationBundle,
) -> Result<(), PortableApplicationError> {
    let registry = portable_reference_registry()?;
    validate_portable_application_closure(bundle, &registry)?;
    validate_instance_snapshot_binding(bundle)?;
    if let Some(portability) = bundle.portability.as_ref() {
        let mut oci_dependencies = BTreeMap::new();
        for value in &bundle.index.derivations {
            let reference = parse_ref(value, "derivation")?;
            let derivation: BoundDerivation =
                structured(bundle, &reference, BOUND_DERIVATION_SCHEMA)?;
            // A single OCI route names its image route-wide; each step of a
            // service group names its own. The platform is always shared.
            for step in derivation
                .steps
                .iter()
                .filter(|step| step.protocol == OCI_PROTOCOL)
            {
                let image = step
                    .runtimes
                    .get(OCI_IMAGE_RUNTIME)
                    .or_else(|| derivation.runtimes.get(OCI_IMAGE_RUNTIME))
                    .ok_or_else(|| profile("OCI derivation has no image"))?;
                let platform = derivation
                    .runtimes
                    .get(OCI_PLATFORM_RUNTIME)
                    .ok_or_else(|| profile("OCI derivation has no platform"))?;
                oci_dependencies.insert(image.clone(), platform.clone());
            }
        }
        let mut supplied = BTreeSet::new();
        for archive in &portability.oci_archives {
            if oci_dependencies.get(&archive.image) != Some(&archive.platform)
                || !supplied.insert(&archive.image)
            {
                return Err(profile(
                    "OCI archive is duplicate or not declared by a Derivation",
                ));
            }
            oci_archive::verify_oci_archive(archive)
                .map_err(|error| profile(format!("OCI archive verification failed: {error:#}")))?;
        }
        if portability.profile == PortableDependencyProfile::Offline
            && supplied.len() != oci_dependencies.len()
        {
            return Err(profile(
                "offline OCI bundle lacks a verified embedded image manifest/layer graph",
            ));
        }
    }
    Ok(())
}

pub fn validate_instance_snapshot_binding(
    bundle: &PortableApplicationBundle,
) -> Result<(), PortableApplicationError> {
    let contract_ref = parse_ref(&bundle.index.root_contract_ref, "root_contract_ref")?;
    let contract: BoundContract = structured(bundle, &contract_ref, BOUND_CONTRACT_SCHEMA)?;
    let requirements = contract
        .requirements
        .iter()
        .filter(|requirement| requirement.verifier == INSTANCE_SNAPSHOT_CONTRACT_VERIFIER)
        .collect::<Vec<_>>();
    let Some(reference) = bundle.index.instance_snapshot_ref.as_deref() else {
        if requirements.is_empty() {
            return Ok(());
        }
        return Err(profile(
            "Contract observes an Instance snapshot but the v4 index names none",
        ));
    };
    if bundle.index.version != PORTABLE_APPLICATION_BUNDLE_VERSION_V4 {
        return Err(profile("Instance snapshots require portable bundle v4"));
    }
    let [requirement] = requirements.as_slice() else {
        return Err(profile(
            "snapshot-bearing Contract must contain exactly one Instance snapshot requirement",
        ));
    };
    if requirement.digest.as_deref() != Some(reference)
        || requirement.id.is_empty()
        || requirement.port.is_some()
        || requirement.method.is_some()
        || requirement.path.is_some()
        || requirement.status.is_some()
        || requirement.body_digest.is_some()
        || requirement.input.is_some()
    {
        return Err(profile(
            "Instance snapshot Contract requirement does not bind the indexed snapshot",
        ));
    }
    let snapshot_ref = parse_ref(reference, "instance_snapshot_ref")?;
    let snapshot: InstanceSnapshotV1 = structured(bundle, &snapshot_ref, INSTANCE_SNAPSHOT_SCHEMA)?;
    if snapshot.resources.is_empty() && snapshot.assets.is_empty() {
        return Err(profile("Instance snapshot is empty"));
    }
    validate_snapshot(&snapshot)?;
    let mut snapshot_content = BTreeMap::new();
    for resource in &snapshot.resources {
        let reference = parse_ref(&resource.content_ref, "snapshot resource")?;
        let descriptor = bundle
            .descriptor(&reference)
            .ok_or_else(|| profile("snapshot resource is absent from the bundle"))?;
        if descriptor.kind != PortableBundleObjectKind::Blob {
            return Err(profile("snapshot resource must be an opaque blob"));
        }
        let bytes = bundle.payload_bytes(&reference)?;
        validate_snapshot_resource_bytes(&resource.protocol, &bytes)?;
        snapshot_content.insert(resource.content_ref.clone(), bytes);
    }
    for asset in &snapshot.assets {
        let reference = parse_ref(&asset.content_ref, "snapshot Asset")?;
        let descriptor = bundle
            .descriptor(&reference)
            .ok_or_else(|| profile("snapshot Asset is absent from the bundle"))?;
        if descriptor.kind != PortableBundleObjectKind::Blob || descriptor.size != asset.size {
            return Err(profile("snapshot Asset size or object kind is invalid"));
        }
        bundle.payload_bytes(&reference)?;
    }
    validate_asset_bindings(&snapshot, &snapshot_content)?;
    Ok(())
}

pub fn structured<T: DeserializeOwned>(
    bundle: &PortableApplicationBundle,
    reference: &ContentRef,
    expected_schema: &str,
) -> Result<T, PortableApplicationError> {
    let descriptor = bundle
        .descriptor(reference)
        .ok_or_else(|| PortableBundleError::IncompleteClosure(reference.clone()))?;
    if descriptor.kind != PortableBundleObjectKind::Structured
        || descriptor.schema.as_deref() != Some(expected_schema)
    {
        return Err(profile(format!(
            "{} must name a structured {expected_schema} object",
            reference
        )));
    }
    Ok(serde_json::from_slice(&bundle.payload_bytes(reference)?)?)
}

pub fn parse_ref(value: &str, field: &str) -> Result<ContentRef, PortableApplicationError> {
    let reference = ContentRef::parse(value.to_owned())
        .map_err(|error| profile(format!("{field}: {error}")))?;
    if reference.algorithm() != "sha256" {
        return Err(profile(format!("{field} must use SHA-256")));
    }
    Ok(reference)
}

pub fn profile(message: impl Into<String>) -> PortableApplicationError {
    PortableApplicationError::Profile(message.into())
}
pub fn validate_selected_derivation(
    bundle: &PortableApplicationBundle,
    selected_derivation_ref: &str,
) -> Result<ValidatedPortableApplication, PortableApplicationError> {
    let contract_ref = parse_ref(&bundle.index.root_contract_ref, "root_contract_ref")?;
    let application_ref = parse_ref(&bundle.index.application_ref, "application_ref")?;
    let derivation_ref = parse_ref(selected_derivation_ref, "derivation")?;
    let instance_snapshot_ref = bundle
        .index
        .instance_snapshot_ref
        .as_deref()
        .map(|reference| parse_ref(reference, "instance_snapshot_ref"))
        .transpose()?;
    let contract: BoundContract = structured(bundle, &contract_ref, BOUND_CONTRACT_SCHEMA)?;
    let application = validated_application(bundle, &application_ref)?;
    let derivation: BoundDerivation = structured(bundle, &derivation_ref, BOUND_DERIVATION_SCHEMA)?;

    if contract
        .contract_ref()
        .map_err(|error| profile(error.to_string()))?
        != contract_ref.as_str()
    {
        return Err(profile(
            "root_contract_ref does not name the canonical Contract",
        ));
    }
    if derivation
        .derivation_ref()
        .map_err(|error| profile(error.to_string()))?
        != derivation_ref.as_str()
    {
        return Err(profile("derivation reference is not its canonical digest"));
    }
    if !derivation.runtime_port_operations.is_empty() {
        return Err(profile(
            "HTTP Port operation grants are not bound in this portable profile",
        ));
    }
    // A bundle is a sealed Derivation. Import and Run validate its shape but
    // never re-resolve its runtimes, so the execution-time runtime policy has
    // to be applied here too: a `.capsule` pinned to a Node affected by
    // CVE-2026-111497 is not admitted, whichever entry reads it.
    validate_runtime_policy(&derivation)?;
    let validation =
        validate_initial_route_with_bundle(bundle, &contract, &application, &derivation)?;
    let realization = validation.realization;
    if let Some(snapshot_ref) = instance_snapshot_ref.as_ref() {
        let snapshot: InstanceSnapshotV1 =
            structured(bundle, snapshot_ref, INSTANCE_SNAPSHOT_SCHEMA)?;
        let filesystem = snapshot
            .resources
            .iter()
            .filter(|resource| resource.protocol == STATE_FILESYSTEM_PROTOCOL)
            .collect::<Vec<_>>();
        match filesystem.as_slice() {
            [] => {}
            [resource]
                if derivation.state.len() == 1
                    && derivation.state[0].id == resource.slot
                    && derivation.state[0].protocol == resource.protocol => {}
            [_] => {
                return Err(profile(
                    "filesystem snapshot resource must match the selected Derivation state slot",
                ));
            }
            _ => {
                return Err(profile(
                    "the initial profile permits at most one filesystem snapshot resource",
                ));
            }
        }
    }

    let surface = &application.surfaces[0];
    let tree_reference = surface
        .artifact_ref
        .as_deref()
        .or_else(|| workspace_input(&derivation).map(|input| input.content_ref.as_str()))
        .ok_or_else(|| profile("portable derivation omitted its workspace input"))?;
    let tree_ref = parse_ref(tree_reference, "workspace tree reference")?;
    let tree_schema = bundle
        .descriptor(&tree_ref)
        .and_then(|descriptor| descriptor.schema.clone())
        .ok_or_else(|| profile("workspace input must name a structured portable tree"))?;
    if tree_schema != PORTABLE_TREE_SCHEMA && tree_schema != PORTABLE_TREE_V2_SCHEMA {
        return Err(profile(format!(
            "workspace input uses unsupported tree schema `{tree_schema}`"
        )));
    }
    let tree: PortableTreeV1 = structured(bundle, &tree_ref, &tree_schema)?;
    validate_tree(bundle, &tree, &tree_schema)?;
    if realization == PortableRealizationKind::StaticWeb {
        validate_static_http_paths(&contract, &application, &tree)?;
    }
    let model_sets = validated_model_sets(bundle, &derivation)?;
    if !model_sets.is_empty()
        && !matches!(
            realization,
            PortableRealizationKind::LocalProcess
                | PortableRealizationKind::OciContainer
                | PortableRealizationKind::OciServiceGroup
        )
    {
        return Err(profile(
            "v0 delivers a Model Set only to a process or explicitly assigned OCI route",
        ));
    }
    let scenarios = validated_scenarios(bundle, &contract, &derivation)?;

    Ok(ValidatedPortableApplication {
        contract_ref,
        application_ref,
        derivation_ref,
        instance_snapshot_ref,
        contract,
        application,
        derivation,
        tree_ref,
        tree,
        tree_schema,
        realization,
        model_sets,
        scenarios,
        native: validation.native,
    })
}

/// The transport digest of a byte string: "sha256:<lowercase hex>".
///
/// The same function names the bundle's transport equality in the CLI, the
/// native agent and the wasm step API; it is not bundle identity.
pub fn sha256_ref(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("sha256:{:x}", Sha256::digest(bytes))
}

/// Decode every declared Derivation and validate the whole bundle.
pub fn validate_bytes_all(
    bytes: &[u8],
) -> Result<(PortableApplicationBundle, Vec<ValidatedPortableApplication>), PortableApplicationError>
{
    let bundle = decode_portable_application_bundle(bytes)?;
    let validated = validate_all_derivations(&bundle)?;
    Ok((bundle, validated))
}

/// Validate exactly the selected declared Derivation.
pub fn validate_bytes_for_derivation(
    bytes: &[u8],
    derivation_ref: &str,
) -> Result<(PortableApplicationBundle, ValidatedPortableApplication), PortableApplicationError> {
    let bundle = decode_portable_application_bundle(bytes)?;
    let validated = validate_bundle_for_derivation(&bundle, derivation_ref)?;
    Ok((bundle, validated))
}

/// Validate the one Derivation of a single-route bundle.
pub fn validate_bundle(
    bundle: &PortableApplicationBundle,
) -> Result<ValidatedPortableApplication, PortableApplicationError> {
    if bundle.index.derivations.len() != 1 {
        return Err(profile(
            "bundle has multiple derivations; select one explicitly",
        ));
    }
    validate_bundle_for_derivation(bundle, &bundle.index.derivations[0])
}

/// Validate the closure once, then every Derivation the index declares.
pub fn validate_all_derivations(
    bundle: &PortableApplicationBundle,
) -> Result<Vec<ValidatedPortableApplication>, PortableApplicationError> {
    validate_bundle_closure(bundle)?;
    bundle
        .index
        .derivations
        .iter()
        .map(|reference| validate_selected_derivation(bundle, reference))
        .collect()
}

/// Validate the closure and the explicitly selected Derivation.
pub fn validate_bundle_for_derivation(
    bundle: &PortableApplicationBundle,
    derivation_ref: &str,
) -> Result<ValidatedPortableApplication, PortableApplicationError> {
    validate_bundle_closure(bundle)?;
    if !bundle
        .index
        .derivations
        .iter()
        .any(|candidate| candidate == derivation_ref)
    {
        return Err(profile(format!(
            "selected derivation {derivation_ref} is not declared by this bundle"
        )));
    }
    validate_selected_derivation(bundle, derivation_ref)
}

/// Decode and validate the one Derivation of a single-route bundle.
pub fn validate_bytes(
    bytes: &[u8],
) -> Result<(PortableApplicationBundle, ValidatedPortableApplication), PortableApplicationError> {
    let bundle = decode_portable_application_bundle(bytes)?;
    let validated = validate_bundle(&bundle)?;
    Ok((bundle, validated))
}
