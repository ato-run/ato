//! Dispatch a bundle document to its wire-version reader.
//!
//! The v2 computation bundle keeps its own reader in this crate. The portable
//! application reader is embedded from `ato-portable-bundle` so the wire format
//! stays wasm-clean; this module owns only the version envelope and the v2
//! branch.

use ato_portable_bundle::{
    PORTABLE_APPLICATION_BUNDLE_VERSION, PORTABLE_APPLICATION_BUNDLE_VERSION_V4,
    PortableApplicationBundle, decode_portable_application_bundle,
};
use serde::Deserialize;
use thiserror::Error;

use crate::{BundleError, CapsuleBundle, decode_bundle};

#[derive(Debug)]
pub enum CapsuleBundleDocument {
    ComputationV2(CapsuleBundle),
    PortableApplicationV3(PortableApplicationBundle),
    PortableApplicationV4(PortableApplicationBundle),
}

#[derive(Debug, Error)]
pub enum CapsuleBundleDocumentError {
    #[error(transparent)]
    BundleV2(#[from] BundleError),
    #[error(transparent)]
    PortableV3(#[from] ato_portable_bundle::PortableBundleError),
    #[error("bundle JSON failed: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unsupported bundle version {0}")]
    UnsupportedVersion(u32),
}

pub fn decode_capsule_bundle_document(
    bytes: &[u8],
) -> Result<CapsuleBundleDocument, CapsuleBundleDocumentError> {
    #[derive(Deserialize)]
    struct Envelope {
        index: Version,
    }

    #[derive(Deserialize)]
    struct Version {
        version: u32,
    }

    let version = serde_json::from_slice::<Envelope>(bytes)?.index.version;
    match version {
        2 => Ok(CapsuleBundleDocument::ComputationV2(decode_bundle(bytes)?)),
        PORTABLE_APPLICATION_BUNDLE_VERSION => Ok(CapsuleBundleDocument::PortableApplicationV3(
            decode_portable_application_bundle(bytes)?,
        )),
        PORTABLE_APPLICATION_BUNDLE_VERSION_V4 => Ok(CapsuleBundleDocument::PortableApplicationV4(
            decode_portable_application_bundle(bytes)?,
        )),
        version => Err(CapsuleBundleDocumentError::UnsupportedVersion(version)),
    }
}

#[cfg(test)]
mod tests {
    use ato_portable_bundle::{
        PORTABLE_APPLICATION_PROFILE, PortableApplicationBundle, PortableBundleIndex,
        PortableBundleObjectDescriptor, PortableBundleObjectKind, PortableBundlePayload,
    };
    use base64::Engine;
    use sha2::{Digest, Sha256};

    use super::*;

    fn structured(
        schema: &str,
        name: &str,
    ) -> (PortableBundleObjectDescriptor, PortableBundlePayload) {
        let bytes =
            serde_jcs::to_vec(&serde_json::json!({"name": name, "schema": schema})).unwrap();
        let reference = format!("sha256:{:x}", Sha256::digest(&bytes));
        (
            PortableBundleObjectDescriptor {
                reference: reference.clone(),
                kind: PortableBundleObjectKind::Structured,
                schema: Some(schema.to_owned()),
                size: bytes.len() as u64,
            },
            PortableBundlePayload {
                reference,
                bytes: base64::engine::general_purpose::STANDARD.encode(bytes),
            },
        )
    }

    fn fixture() -> PortableApplicationBundle {
        let mut pairs = vec![
            structured("ato.application/1", "app"),
            structured("ato.contract/1", "contract"),
            structured("ato.derivation/1", "derivation"),
        ];
        pairs.sort_by(|left, right| left.0.reference.cmp(&right.0.reference));
        let contract = pairs
            .iter()
            .find(|pair| pair.0.schema.as_deref() == Some("ato.contract/1"))
            .unwrap()
            .0
            .reference
            .clone();
        let application = pairs
            .iter()
            .find(|pair| pair.0.schema.as_deref() == Some("ato.application/1"))
            .unwrap()
            .0
            .reference
            .clone();
        let derivation = pairs
            .iter()
            .find(|pair| pair.0.schema.as_deref() == Some("ato.derivation/1"))
            .unwrap()
            .0
            .reference
            .clone();
        PortableApplicationBundle {
            index: PortableBundleIndex {
                version: PORTABLE_APPLICATION_BUNDLE_VERSION,
                profile: PORTABLE_APPLICATION_PROFILE.to_owned(),
                root_contract_ref: contract,
                application_ref: application,
                instance_snapshot_ref: None,
                derivations: vec![derivation],
                objects: pairs.iter().map(|pair| pair.0.clone()).collect(),
            },
            payloads: pairs.into_iter().map(|pair| pair.1).collect(),
            portability: None,
            signatures: Vec::new(),
        }
    }

    #[test]
    fn v3_rejects_an_unsupported_profile_without_v2_fallback() {
        let mut bundle = fixture();
        bundle.index.profile = "ato.portable-application/999".to_owned();
        let bytes = serde_jcs::to_vec(&bundle).unwrap();
        assert!(matches!(
            decode_capsule_bundle_document(&bytes),
            Err(CapsuleBundleDocumentError::PortableV3(_))
        ));
    }

    #[test]
    fn dispatcher_preserves_the_v2_reader() {
        let bytes = format!(
            "{{\"index\":{{\"objects\":[],\"root\":\"blake3:{}\",\"version\":2}},\"payloads\":[]}}",
            "0".repeat(64)
        );
        assert!(matches!(
            decode_capsule_bundle_document(bytes.as_bytes()).unwrap(),
            CapsuleBundleDocument::ComputationV2(_)
        ));
    }
}
