use std::collections::{BTreeMap, BTreeSet};

use ato_computation::ContentRef;
use ato_formation::authoring::{
    BOUND_CONTRACT_SCHEMA, BOUND_DERIVATION_SCHEMA, BoundContract, BoundDerivation,
    INSTANCE_SNAPSHOT_CONTRACT_VERIFIER,
};
use ato_portable_bundle::{
    PORTABLE_APPLICATION_BUNDLE_VERSION_V4, PortableApplicationBundle, PortableBundleError,
    PortableBundleObjectKind, PortableDependencyProfile, validate_portable_application_closure,
};
use serde::de::DeserializeOwned;

use crate::error::PortableApplicationError;
use crate::oci_archive;
use crate::registry::portable_reference_registry;
use crate::snapshot::{
    INSTANCE_SNAPSHOT_SCHEMA, InstanceSnapshotV1, validate_asset_bindings, validate_snapshot,
    validate_snapshot_resource_bytes,
};
use crate::{OCI_IMAGE_RUNTIME, OCI_PLATFORM_RUNTIME, OCI_PROTOCOL};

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
