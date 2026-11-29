use std::sync::Arc;

use ato_computation::ContentRef;
use ato_formation::authoring::{
    BOUND_CONTRACT_SCHEMA, BOUND_DERIVATION_SCHEMA, BoundContract, BoundDerivation,
    INSTANCE_SNAPSHOT_CONTRACT_VERIFIER, SCENARIO_CONTRACT_VERIFIER,
};
use ato_formation::scenario::{SCENARIO_SCHEMA, ScenarioV1};
use ato_portable_bundle::{
    PortableBundleError, PortableReferenceExtractor, PortableReferenceRegistry,
};
use serde::de::DeserializeOwned;

use crate::PortableApplicationError;
use crate::application::{ApplicationV1, ApplicationV2};
use crate::snapshot::{INSTANCE_SNAPSHOT_SCHEMA, InstanceSnapshotV1, validate_snapshot};
use crate::tree::PortableTreeV1;
use crate::{
    APPLICATION_SCHEMA, APPLICATION_V2_SCHEMA, NATIVE_PROTOCOL, PORTABLE_TREE_SCHEMA,
    PORTABLE_TREE_V2_SCHEMA,
};

pub fn portable_reference_registry() -> Result<PortableReferenceRegistry, PortableApplicationError>
{
    let mut registry = PortableReferenceRegistry::default();
    registry.register(Arc::new(ContractReferences))?;
    registry.register(Arc::new(ApplicationReferences))?;
    registry.register(Arc::new(ApplicationV2References))?;
    registry.register(Arc::new(DerivationReferences))?;
    registry.register(Arc::new(TreeReferences))?;
    registry.register(Arc::new(TreeV2References))?;
    registry.register(Arc::new(InstanceSnapshotReferences))?;
    registry.register(Arc::new(ModelSetReferences))?;
    registry.register(Arc::new(ScenarioReferences))?;
    Ok(registry)
}

struct ContractReferences;

impl PortableReferenceExtractor for ContractReferences {
    fn schema(&self) -> &str {
        BOUND_CONTRACT_SCHEMA
    }

    fn outgoing(&self, bytes: &[u8]) -> Result<Vec<ContentRef>, PortableBundleError> {
        let contract = parse_for_extraction::<BoundContract>(BOUND_CONTRACT_SCHEMA, bytes)?;
        contract
            .requirements
            .into_iter()
            .filter(|requirement| {
                requirement.verifier == INSTANCE_SNAPSHOT_CONTRACT_VERIFIER
                    || requirement.verifier == SCENARIO_CONTRACT_VERIFIER
            })
            .map(|requirement| {
                let digest =
                    requirement
                        .digest
                        .ok_or_else(|| PortableBundleError::ReferenceExtraction {
                            schema: BOUND_CONTRACT_SCHEMA.to_owned(),
                            reason: format!("{} requirement omitted digest", requirement.verifier),
                        })?;
                parse_for_extraction_ref(BOUND_CONTRACT_SCHEMA, &digest)
            })
            .collect()
    }
}

struct ApplicationReferences;

impl PortableReferenceExtractor for ApplicationReferences {
    fn schema(&self) -> &str {
        APPLICATION_SCHEMA
    }

    fn outgoing(&self, bytes: &[u8]) -> Result<Vec<ContentRef>, PortableBundleError> {
        let application = parse_for_extraction::<ApplicationV1>(APPLICATION_SCHEMA, bytes)?;
        application
            .surfaces
            .into_iter()
            .map(|surface| parse_for_extraction_ref(APPLICATION_SCHEMA, &surface.artifact_ref))
            .collect()
    }
}

struct DerivationReferences;

struct ApplicationV2References;

impl PortableReferenceExtractor for ApplicationV2References {
    fn schema(&self) -> &str {
        APPLICATION_V2_SCHEMA
    }

    fn outgoing(&self, bytes: &[u8]) -> Result<Vec<ContentRef>, PortableBundleError> {
        parse_for_extraction::<ApplicationV2>(APPLICATION_V2_SCHEMA, bytes)?;
        Ok(Vec::new())
    }
}

impl PortableReferenceExtractor for DerivationReferences {
    fn schema(&self) -> &str {
        BOUND_DERIVATION_SCHEMA
    }

    fn outgoing(&self, bytes: &[u8]) -> Result<Vec<ContentRef>, PortableBundleError> {
        let derivation = parse_for_extraction::<BoundDerivation>(BOUND_DERIVATION_SCHEMA, bytes)?;
        let mut outgoing = derivation
            .inputs
            .into_iter()
            .map(|input| parse_for_extraction_ref(BOUND_DERIVATION_SCHEMA, &input.content_ref))
            .collect::<Result<Vec<_>, PortableBundleError>>()?;
        // A native serving step pins its executable artifact as a bundle
        // payload. Emitting it here is what puts the blob in the verified
        // closure: without it the artifact would be an unreachable object and
        // the route would have nothing to materialize.
        for step in &derivation.steps {
            if step.protocol != NATIVE_PROTOCOL {
                continue;
            }
            let descriptor = ato_formation::native_desktop::NativeDescriptor::from_step(step)
                .map_err(|error| PortableBundleError::ReferenceExtraction {
                    schema: BOUND_DERIVATION_SCHEMA.to_owned(),
                    reason: format!("ato.native@1 descriptor: {}", error.0),
                })?;
            // A remote or source route carries no artifact blob, so there is
            // no reference to extract and no closure edge to add.
            if let Some(artifact) = descriptor.bundled_artifact() {
                outgoing.push(parse_for_extraction_ref(BOUND_DERIVATION_SCHEMA, artifact)?);
            }
        }
        Ok(outgoing)
    }
}

struct TreeReferences;

impl PortableReferenceExtractor for TreeReferences {
    fn schema(&self) -> &str {
        PORTABLE_TREE_SCHEMA
    }

    fn outgoing(&self, bytes: &[u8]) -> Result<Vec<ContentRef>, PortableBundleError> {
        let tree = parse_for_extraction::<PortableTreeV1>(PORTABLE_TREE_SCHEMA, bytes)?;
        tree.entries
            .into_iter()
            .map(|entry| parse_for_extraction_ref(PORTABLE_TREE_SCHEMA, &entry.content_ref))
            .collect()
    }
}

struct TreeV2References;

/// A Model Set manifest references nothing inside the bundle: the objects it
/// lists are resolved by digest through the data plane (`BoundInput` is
/// resolved per protocol). The manifest itself must still be canonical.
struct ModelSetReferences;

impl PortableReferenceExtractor for ModelSetReferences {
    fn schema(&self) -> &str {
        ato_formation::model_set::MODEL_SET_SCHEMA
    }

    fn outgoing(&self, bytes: &[u8]) -> Result<Vec<ContentRef>, PortableBundleError> {
        ato_formation::model_set::ModelSetManifest::from_canonical_bytes(bytes).map_err(
            |error| PortableBundleError::ReferenceExtraction {
                schema: ato_formation::model_set::MODEL_SET_SCHEMA.to_owned(),
                reason: error.to_string(),
            },
        )?;
        Ok(Vec::new())
    }
}

/// A Scenario is a leaf: its steps name no bundle object. Parsing it here is
/// what makes a malformed scenario object fail closure validation rather than
/// pass through as opaque bytes.
struct ScenarioReferences;

impl PortableReferenceExtractor for ScenarioReferences {
    fn schema(&self) -> &str {
        SCENARIO_SCHEMA
    }

    fn outgoing(&self, bytes: &[u8]) -> Result<Vec<ContentRef>, PortableBundleError> {
        ScenarioV1::from_canonical_bytes(bytes).map_err(|error| {
            PortableBundleError::ReferenceExtraction {
                schema: SCENARIO_SCHEMA.to_owned(),
                reason: error.to_string(),
            }
        })?;
        Ok(Vec::new())
    }
}

struct InstanceSnapshotReferences;

impl PortableReferenceExtractor for InstanceSnapshotReferences {
    fn schema(&self) -> &str {
        INSTANCE_SNAPSHOT_SCHEMA
    }

    fn outgoing(&self, bytes: &[u8]) -> Result<Vec<ContentRef>, PortableBundleError> {
        let snapshot = parse_for_extraction::<InstanceSnapshotV1>(INSTANCE_SNAPSHOT_SCHEMA, bytes)?;
        validate_snapshot(&snapshot).map_err(|error| PortableBundleError::ReferenceExtraction {
            schema: INSTANCE_SNAPSHOT_SCHEMA.to_owned(),
            reason: error.to_string(),
        })
    }
}

impl PortableReferenceExtractor for TreeV2References {
    fn schema(&self) -> &str {
        PORTABLE_TREE_V2_SCHEMA
    }

    fn outgoing(&self, bytes: &[u8]) -> Result<Vec<ContentRef>, PortableBundleError> {
        let tree = parse_for_extraction::<PortableTreeV1>(PORTABLE_TREE_V2_SCHEMA, bytes)?;
        tree.entries
            .into_iter()
            .map(|entry| parse_for_extraction_ref(PORTABLE_TREE_V2_SCHEMA, &entry.content_ref))
            .collect()
    }
}

fn parse_for_extraction<T: DeserializeOwned>(
    schema: &str,
    bytes: &[u8],
) -> Result<T, PortableBundleError> {
    serde_json::from_slice(bytes).map_err(|error| PortableBundleError::ReferenceExtraction {
        schema: schema.to_owned(),
        reason: error.to_string(),
    })
}

fn parse_for_extraction_ref(schema: &str, value: &str) -> Result<ContentRef, PortableBundleError> {
    ContentRef::parse(value.to_owned()).map_err(|error| PortableBundleError::ReferenceExtraction {
        schema: schema.to_owned(),
        reason: error.to_string(),
    })
}
