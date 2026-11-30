use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};

use ato_formation::authoring::{
    BOUND_CONTRACT_SCHEMA, BoundContract, BoundRequirement, INSTANCE_SNAPSHOT_CONTRACT_VERIFIER,
    STATE_FILESYSTEM_PROTOCOL,
};
use ato_objects::{
    PORTABLE_APPLICATION_BUNDLE_VERSION_V4, PortableApplicationBundle,
    PortableBundleObjectDescriptor, PortableBundleObjectKind, PortableBundlePayload,
    encode_portable_application_bundle, reachable_portable_application_objects,
};
use ato_portable_validation::snapshot::{
    BrowserStateEntryV1, BrowserStateV1, alias_uri, canonical_state_path, snapshot_ref,
};
pub(crate) use ato_portable_validation::snapshot::{
    validate_asset_bindings, validate_snapshot, validate_snapshot_resource_bytes,
};
use base64::Engine;

use crate::{
    PortableApplicationError, bundle_sha256, parse_ref, portable_reference_registry, profile,
    structured, validate_all_derivations,
};

// Every public item of the validation subset moved to ato-portable-validation;
// these re-exports keep the historical instance_snapshot paths working.
pub use ato_portable_validation::snapshot::{
    ASSET_ALIAS_URI_PREFIX, BROWSER_INSTANCE_STATE_PROTOCOL, DATA_JSON_PROTOCOL,
    INSTANCE_SNAPSHOT_SCHEMA, InstanceSnapshotAssetBindingV1, InstanceSnapshotAssetLocationV1,
    InstanceSnapshotAssetV1, InstanceSnapshotResourceV1, InstanceSnapshotSaveV1,
    InstanceSnapshotV1, MAX_FILESYSTEM_STATE_BYTES,
};

pub(crate) fn capture_filesystem_state(root: &Path) -> Result<Vec<u8>, PortableApplicationError> {
    let metadata = fs::symlink_metadata(root).map_err(|source| PortableApplicationError::Io {
        path: root.to_path_buf(),
        source,
    })?;
    if !metadata.file_type().is_dir() {
        return Err(profile("filesystem state working copy is not a directory"));
    }

    let mut directories = Vec::new();
    let mut files = Vec::new();
    collect_filesystem_state(root, root, &mut directories, &mut files)?;
    directories.sort_by(|left, right| left.0.cmp(&right.0));
    files.sort_by(|left, right| left.0.cmp(&right.0));

    let mut bytes = Vec::new();
    {
        let mut archive = tar::Builder::new(&mut bytes);
        for (path, _) in &directories {
            let header = canonical_tar_header(path, 0, 0o755, tar::EntryType::Directory)?;
            archive.append(&header, Cursor::new([])).map_err(|source| {
                PortableApplicationError::Io {
                    path: root.to_path_buf(),
                    source,
                }
            })?;
        }
        let mut expanded = 0u64;
        for (path, source_path) in &files {
            let mut file =
                fs::File::open(source_path).map_err(|source| PortableApplicationError::Io {
                    path: source_path.clone(),
                    source,
                })?;
            let metadata = file
                .metadata()
                .map_err(|source| PortableApplicationError::Io {
                    path: source_path.clone(),
                    source,
                })?;
            if !metadata.file_type().is_file() {
                return Err(profile(
                    "filesystem state changed to a non-regular entry during capture",
                ));
            }
            expanded = expanded.saturating_add(metadata.len());
            if expanded > MAX_FILESYSTEM_STATE_BYTES as u64 {
                return Err(profile("filesystem state expands past its byte limit"));
            }
            let header = canonical_tar_header(
                path,
                metadata.len(),
                canonical_file_mode(&metadata),
                tar::EntryType::Regular,
            )?;
            archive
                .append(&header, &mut file)
                .map_err(|source| PortableApplicationError::Io {
                    path: source_path.clone(),
                    source,
                })?;
        }
        archive
            .finish()
            .map_err(|source| PortableApplicationError::Io {
                path: root.to_path_buf(),
                source,
            })?;
    }
    validate_snapshot_resource_bytes(STATE_FILESYSTEM_PROTOCOL, &bytes)?;
    Ok(bytes)
}

pub(crate) fn restore_filesystem_state(
    bytes: &[u8],
    destination: &Path,
) -> Result<(), PortableApplicationError> {
    validate_snapshot_resource_bytes(STATE_FILESYSTEM_PROTOCOL, bytes)?;
    fs::create_dir_all(destination).map_err(|source| PortableApplicationError::Io {
        path: destination.to_path_buf(),
        source,
    })?;
    let mut existing =
        fs::read_dir(destination).map_err(|source| PortableApplicationError::Io {
            path: destination.to_path_buf(),
            source,
        })?;
    if existing
        .next()
        .transpose()
        .map_err(|source| PortableApplicationError::Io {
            path: destination.to_path_buf(),
            source,
        })?
        .is_some()
    {
        return Err(profile(
            "filesystem state restore destination must be empty",
        ));
    }

    let mut archive = tar::Archive::new(Cursor::new(bytes));
    for entry in archive
        .entries()
        .map_err(|_| profile("snapshot filesystem state archive is unreadable"))?
    {
        let mut entry =
            entry.map_err(|_| profile("snapshot filesystem state entry is unreadable"))?;
        let relative = entry
            .path()
            .map_err(|_| profile("snapshot filesystem state path is invalid"))?;
        let relative = canonical_state_path(relative.as_ref())?;
        let target = destination.join(&relative);
        let mode = entry
            .header()
            .mode()
            .map_err(|_| profile("snapshot filesystem state mode is invalid"))?;
        if entry.header().entry_type().is_dir() {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|source| PortableApplicationError::Io {
                    path: parent.to_path_buf(),
                    source,
                })?;
            }
            fs::create_dir(&target).map_err(|source| PortableApplicationError::Io {
                path: target.clone(),
                source,
            })?;
        } else {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|source| PortableApplicationError::Io {
                    path: parent.to_path_buf(),
                    source,
                })?;
            }
            let mut output = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&target)
                .map_err(|source| PortableApplicationError::Io {
                    path: target.clone(),
                    source,
                })?;
            std::io::copy(&mut entry, &mut output).map_err(|source| {
                PortableApplicationError::Io {
                    path: target.clone(),
                    source,
                }
            })?;
            output
                .flush()
                .map_err(|source| PortableApplicationError::Io {
                    path: target.clone(),
                    source,
                })?;
        }
        set_portable_mode(&target, mode)?;
    }
    Ok(())
}

fn collect_filesystem_state(
    root: &Path,
    directory: &Path,
    directories: &mut Vec<(String, PathBuf)>,
    files: &mut Vec<(String, PathBuf)>,
) -> Result<(), PortableApplicationError> {
    let entries = fs::read_dir(directory).map_err(|source| PortableApplicationError::Io {
        path: directory.to_path_buf(),
        source,
    })?;
    for entry in entries {
        let entry = entry.map_err(|source| PortableApplicationError::Io {
            path: directory.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        let metadata =
            fs::symlink_metadata(&path).map_err(|source| PortableApplicationError::Io {
                path: path.clone(),
                source,
            })?;
        let relative = path
            .strip_prefix(root)
            .map_err(|_| profile("filesystem state path escapes its working copy"))?;
        let normalized = canonical_state_path(relative)?;
        if metadata.file_type().is_dir() {
            directories.push((normalized, path.clone()));
            collect_filesystem_state(root, &path, directories, files)?;
        } else if metadata.file_type().is_file() {
            files.push((normalized, path));
        } else {
            return Err(profile(
                "filesystem state contains a symlink or non-regular entry",
            ));
        }
    }
    Ok(())
}

fn canonical_tar_header(
    path: &str,
    size: u64,
    mode: u32,
    entry_type: tar::EntryType,
) -> Result<tar::Header, PortableApplicationError> {
    let mut header = tar::Header::new_ustar();
    header.set_size(size);
    header.set_mode(mode);
    header.set_mtime(0);
    header.set_uid(0);
    header.set_gid(0);
    header.set_entry_type(entry_type);
    header
        .set_path(path)
        .map_err(|_| profile("filesystem state path cannot be represented in ustar"))?;
    header.set_cksum();
    Ok(header)
}

#[cfg(unix)]
fn canonical_file_mode(metadata: &fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;

    if metadata.permissions().mode() & 0o111 == 0 {
        0o644
    } else {
        0o755
    }
}

#[cfg(not(unix))]
fn canonical_file_mode(_metadata: &fs::Metadata) -> u32 {
    0o644
}

#[cfg(unix)]
fn set_portable_mode(path: &Path, mode: u32) -> Result<(), PortableApplicationError> {
    use std::os::unix::fs::PermissionsExt;

    fs::set_permissions(path, fs::Permissions::from_mode(mode)).map_err(|source| {
        PortableApplicationError::Io {
            path: path.to_path_buf(),
            source,
        }
    })
}

#[cfg(not(unix))]
fn set_portable_mode(_path: &Path, _mode: u32) -> Result<(), PortableApplicationError> {
    Ok(())
}

pub fn decode_browser_state(
    bytes: &[u8],
) -> Result<BTreeMap<String, String>, PortableApplicationError> {
    validate_snapshot_resource_bytes(BROWSER_INSTANCE_STATE_PROTOCOL, bytes)?;
    let state: BrowserStateV1 = serde_json::from_slice(bytes)?;
    Ok(state
        .local_storage
        .into_iter()
        .map(|entry| (entry.key, entry.value))
        .collect())
}

pub fn encode_browser_state(
    local_storage: &BTreeMap<String, String>,
) -> Result<Vec<u8>, PortableApplicationError> {
    let state = BrowserStateV1 {
        version: 1,
        local_storage: local_storage
            .iter()
            .map(|(key, value)| BrowserStateEntryV1 {
                key: key.clone(),
                value: value.clone(),
            })
            .collect(),
    };
    let bytes = serde_jcs::to_vec(&state)?;
    validate_snapshot_resource_bytes(BROWSER_INSTANCE_STATE_PROTOCOL, &bytes)?;
    Ok(bytes)
}

pub(crate) fn rebind_snapshot_resource_assets(
    snapshot: &InstanceSnapshotV1,
    resource: &InstanceSnapshotResourceV1,
    bytes: &[u8],
    asset_uris: &BTreeMap<String, String>,
) -> Result<Vec<u8>, PortableApplicationError> {
    let bindings = snapshot
        .asset_bindings
        .iter()
        .filter(|binding| binding.resource_slot == resource.slot)
        .collect::<Vec<_>>();
    if bindings.is_empty() {
        return Ok(bytes.to_vec());
    }
    if resource.protocol == DATA_JSON_PROTOCOL {
        let mut value: serde_json::Value = serde_json::from_slice(bytes)?;
        for binding in bindings {
            let InstanceSnapshotAssetLocationV1::DataJson { pointer } = &binding.location else {
                return Err(profile("snapshot Asset binding protocol mismatch"));
            };
            let target = value
                .pointer_mut(pointer)
                .ok_or_else(|| profile("snapshot Asset binding JSON pointer is missing"))?;
            let expected = alias_uri(&binding.alias);
            if target.as_str() != Some(expected.as_str()) {
                return Err(profile("snapshot Asset binding value changed"));
            }
            *target = serde_json::Value::String(
                asset_uris
                    .get(&binding.alias)
                    .ok_or_else(|| profile("snapshot Asset alias was not materialized"))?
                    .clone(),
            );
        }
        return Ok(serde_jcs::to_vec(&value)?);
    }

    let mut state: BrowserStateV1 = serde_json::from_slice(bytes)?;
    for binding in bindings {
        let InstanceSnapshotAssetLocationV1::BrowserLocalStorage {
            key,
            pointer,
            json_encoded,
        } = &binding.location
        else {
            return Err(profile("snapshot Asset binding protocol mismatch"));
        };
        let entry = state
            .local_storage
            .iter_mut()
            .find(|entry| entry.key == *key)
            .ok_or_else(|| profile("snapshot browser Asset binding key is missing"))?;
        let expected = alias_uri(&binding.alias);
        let replacement = asset_uris
            .get(&binding.alias)
            .ok_or_else(|| profile("snapshot Asset alias was not materialized"))?;
        if !json_encoded {
            if entry.value != expected {
                return Err(profile("snapshot browser Asset binding value changed"));
            }
            entry.value = replacement.clone();
        } else {
            let mut value: serde_json::Value = serde_json::from_str(&entry.value)?;
            let target = value
                .pointer_mut(pointer)
                .ok_or_else(|| profile("snapshot browser Asset binding JSON pointer is missing"))?;
            if target.as_str() != Some(expected.as_str()) {
                return Err(profile("snapshot browser Asset binding value changed"));
            }
            *target = serde_json::Value::String(replacement.clone());
            entry.value = serde_jcs::to_string(&value)?;
        }
    }
    Ok(serde_jcs::to_vec(&state)?)
}

pub(crate) fn capture_snapshot_resource_assets(
    snapshot: &InstanceSnapshotV1,
    resource: &InstanceSnapshotResourceV1,
    bytes: &[u8],
    asset_uris: &BTreeMap<String, String>,
) -> Result<Vec<u8>, PortableApplicationError> {
    let bindings = snapshot
        .asset_bindings
        .iter()
        .filter(|binding| binding.resource_slot == resource.slot)
        .collect::<Vec<_>>();
    if bindings.is_empty() {
        validate_snapshot_resource_bytes(&resource.protocol, bytes)?;
        return Ok(bytes.to_vec());
    }
    if resource.protocol == DATA_JSON_PROTOCOL {
        let mut value: serde_json::Value = serde_json::from_slice(bytes)?;
        for binding in bindings {
            let InstanceSnapshotAssetLocationV1::DataJson { pointer } = &binding.location else {
                return Err(profile("snapshot Asset binding protocol mismatch"));
            };
            let target = value
                .pointer_mut(pointer)
                .ok_or_else(|| profile("snapshot Asset binding JSON pointer is missing"))?;
            let local_uri = asset_uris
                .get(&binding.alias)
                .ok_or_else(|| profile("snapshot Asset alias was not materialized"))?;
            if target.as_str() != Some(local_uri.as_str()) {
                return Err(profile("local snapshot Asset binding value changed"));
            }
            *target = serde_json::Value::String(alias_uri(&binding.alias));
        }
        let bytes = serde_jcs::to_vec(&value)?;
        validate_snapshot_resource_bytes(&resource.protocol, &bytes)?;
        return Ok(bytes);
    }

    let mut state: BrowserStateV1 = serde_json::from_slice(bytes)?;
    for binding in bindings {
        let InstanceSnapshotAssetLocationV1::BrowserLocalStorage {
            key,
            pointer,
            json_encoded,
        } = &binding.location
        else {
            return Err(profile("snapshot Asset binding protocol mismatch"));
        };
        let entry = state
            .local_storage
            .iter_mut()
            .find(|entry| entry.key == *key)
            .ok_or_else(|| profile("snapshot browser Asset binding key is missing"))?;
        let local_uri = asset_uris
            .get(&binding.alias)
            .ok_or_else(|| profile("snapshot Asset alias was not materialized"))?;
        let alias_uri = alias_uri(&binding.alias);
        if !json_encoded {
            if entry.value != *local_uri {
                return Err(profile(
                    "local snapshot browser Asset binding value changed",
                ));
            }
            entry.value = alias_uri;
        } else {
            let mut value: serde_json::Value = serde_json::from_str(&entry.value)?;
            let target = value
                .pointer_mut(pointer)
                .ok_or_else(|| profile("snapshot browser Asset binding JSON pointer is missing"))?;
            if target.as_str() != Some(local_uri.as_str()) {
                return Err(profile(
                    "local snapshot browser Asset binding value changed",
                ));
            }
            *target = serde_json::Value::String(alias_uri);
            entry.value = serde_jcs::to_string(&value)?;
        }
    }
    let bytes = serde_jcs::to_vec(&state)?;
    validate_snapshot_resource_bytes(&resource.protocol, &bytes)?;
    Ok(bytes)
}

pub(crate) fn validated_snapshot(
    bundle: &PortableApplicationBundle,
) -> Result<Option<(String, InstanceSnapshotV1)>, PortableApplicationError> {
    let Some(reference) = bundle.index.instance_snapshot_ref.as_deref() else {
        return Ok(None);
    };
    let reference = snapshot_ref(reference)?;
    let snapshot: InstanceSnapshotV1 = structured(bundle, &reference, INSTANCE_SNAPSHOT_SCHEMA)?;
    validate_snapshot(&snapshot)?;
    Ok(Some((reference.to_string(), snapshot)))
}

/// Bind or replace a portable saved-state snapshot in a v4 bundle and mint K.
///
/// Derivations are not rewritten: only the snapshot object, its embedded blob
/// closure, and the Contract requirement that identifies that snapshot change.
pub fn attach_instance_snapshot(
    source: &PortableApplicationBundle,
    snapshot: InstanceSnapshotV1,
    content: &BTreeMap<String, Vec<u8>>,
) -> Result<(Vec<u8>, PortableApplicationBundle), PortableApplicationError> {
    validate_all_derivations(source)?;
    if source.index.version != PORTABLE_APPLICATION_BUNDLE_VERSION_V4 {
        return Err(profile("Instance snapshots require portable bundle v4"));
    }
    let references = validate_snapshot(&snapshot)?;
    if references.is_empty() {
        return Err(profile("Instance snapshot is empty"));
    }
    let expected = references
        .iter()
        .map(ToString::to_string)
        .collect::<BTreeSet<_>>();
    if content.keys().cloned().collect::<BTreeSet<_>>() != expected {
        return Err(profile(
            "snapshot content map must equal the declared resource/Asset closure",
        ));
    }
    for resource in &snapshot.resources {
        validate_snapshot_resource_bytes(
            &resource.protocol,
            content
                .get(&resource.content_ref)
                .ok_or_else(|| profile("snapshot resource content is missing"))?,
        )?;
    }
    validate_asset_bindings(&snapshot, content)?;

    let old_contract_ref = parse_ref(&source.index.root_contract_ref, "root_contract_ref")?;
    let mut contract: BoundContract = structured(source, &old_contract_ref, BOUND_CONTRACT_SCHEMA)?;
    let snapshot_requirement_id = contract
        .requirements
        .iter()
        .find(|requirement| requirement.verifier == INSTANCE_SNAPSHOT_CONTRACT_VERIFIER)
        .map_or_else(
            || "instance-snapshot".to_owned(),
            |requirement| requirement.id.clone(),
        );
    if contract.requirements.iter().any(|requirement| {
        requirement.id == snapshot_requirement_id
            && requirement.verifier != INSTANCE_SNAPSHOT_CONTRACT_VERIFIER
    }) {
        return Err(profile(
            "Contract already contains requirement id `instance-snapshot`",
        ));
    }
    contract
        .requirements
        .retain(|requirement| requirement.verifier != INSTANCE_SNAPSHOT_CONTRACT_VERIFIER);

    let mut bundle = source.clone();
    for (reference, bytes) in content {
        if bundle_sha256(bytes) != *reference {
            return Err(profile(format!(
                "snapshot bytes do not match declared reference `{reference}`"
            )));
        }
        insert_object(&mut bundle, reference, None, bytes)?;
    }
    let snapshot_bytes = serde_jcs::to_vec(&snapshot)?;
    let snapshot_ref = bundle_sha256(&snapshot_bytes);
    insert_object(
        &mut bundle,
        &snapshot_ref,
        Some(INSTANCE_SNAPSHOT_SCHEMA),
        &snapshot_bytes,
    )?;

    contract.requirements.push(BoundRequirement {
        id: snapshot_requirement_id,
        verifier: INSTANCE_SNAPSHOT_CONTRACT_VERIFIER.to_owned(),
        port: None,
        method: None,
        path: None,
        status: None,
        body_digest: None,
        input: None,
        digest: Some(snapshot_ref.clone()),

        server_name: None,
        start: None,
    });
    contract
        .requirements
        .sort_by(|left, right| left.id.cmp(&right.id));
    let contract_bytes = serde_jcs::to_vec(&contract)?;
    let contract_ref = bundle_sha256(&contract_bytes);
    remove_object(&mut bundle, old_contract_ref.as_str());
    insert_object(
        &mut bundle,
        &contract_ref,
        Some(BOUND_CONTRACT_SCHEMA),
        &contract_bytes,
    )?;
    bundle.index.root_contract_ref = contract_ref;
    bundle.index.instance_snapshot_ref = Some(snapshot_ref);
    bundle
        .index
        .objects
        .sort_by(|left, right| left.reference.cmp(&right.reference));
    bundle
        .payloads
        .sort_by(|left, right| left.reference.cmp(&right.reference));
    prune_unreachable_objects(&mut bundle)?;
    validate_all_derivations(&bundle)?;
    let bytes = encode_portable_application_bundle(&bundle)?;
    Ok((bytes, bundle))
}

fn prune_unreachable_objects(
    bundle: &mut PortableApplicationBundle,
) -> Result<(), PortableApplicationError> {
    let registry = portable_reference_registry()?;
    let reachable = reachable_portable_application_objects(bundle, &registry)?;
    let reachable = reachable
        .iter()
        .map(ToString::to_string)
        .collect::<BTreeSet<_>>();
    bundle
        .index
        .objects
        .retain(|descriptor| reachable.contains(descriptor.reference.as_str()));
    bundle
        .payloads
        .retain(|payload| reachable.contains(payload.reference.as_str()));
    if let Some(portability) = bundle.portability.as_mut() {
        portability
            .external_objects
            .retain(|external| reachable.contains(external.reference.as_str()));
    }
    Ok(())
}

fn insert_object(
    bundle: &mut PortableApplicationBundle,
    reference: &str,
    schema: Option<&str>,
    bytes: &[u8],
) -> Result<(), PortableApplicationError> {
    let expected_kind = if schema.is_some() {
        PortableBundleObjectKind::Structured
    } else {
        PortableBundleObjectKind::Blob
    };
    if let Some(descriptor) = bundle
        .index
        .objects
        .iter()
        .find(|descriptor| descriptor.reference == reference)
    {
        if descriptor.kind != expected_kind
            || descriptor.schema.as_deref() != schema
            || descriptor.size != bytes.len() as u64
        {
            return Err(profile(format!(
                "bundle already declares `{reference}` with incompatible object metadata"
            )));
        }
        if let Some(payload) = bundle
            .payloads
            .iter()
            .find(|payload| payload.reference == reference)
        {
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(&payload.bytes)
                .map_err(|_| profile(format!("invalid payload for `{reference}`")))?;
            if decoded != bytes {
                return Err(profile(format!(
                    "bundle already contains different bytes for `{reference}`"
                )));
            }
            return Ok(());
        }
        if let Some(portability) = bundle.portability.as_mut() {
            portability
                .external_objects
                .retain(|external| external.reference != reference);
        }
        bundle.payloads.push(PortableBundlePayload {
            reference: reference.to_owned(),
            bytes: base64::engine::general_purpose::STANDARD.encode(bytes),
        });
        return Ok(());
    }
    bundle.index.objects.push(PortableBundleObjectDescriptor {
        reference: reference.to_owned(),
        kind: expected_kind,
        schema: schema.map(ToOwned::to_owned),
        size: bytes.len() as u64,
    });
    bundle.payloads.push(PortableBundlePayload {
        reference: reference.to_owned(),
        bytes: base64::engine::general_purpose::STANDARD.encode(bytes),
    });
    Ok(())
}

fn remove_object(bundle: &mut PortableApplicationBundle, reference: &str) {
    bundle
        .index
        .objects
        .retain(|descriptor| descriptor.reference != reference);
    bundle
        .payloads
        .retain(|payload| payload.reference != reference);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A restore is only evidence when the restored tree re-captures to the
    /// saved archive: that digest is what a receiving Run observes.
    #[test]
    fn restored_filesystem_state_recaptures_to_the_same_archive() {
        let source = tempfile::tempdir().unwrap();
        fs::create_dir(source.path().join("nested")).unwrap();
        fs::write(source.path().join("notes.sqlite"), b"database").unwrap();
        fs::write(source.path().join("nested/value.txt"), b"saved").unwrap();

        let captured = capture_filesystem_state(source.path()).unwrap();
        let restored = tempfile::tempdir().unwrap();
        restore_filesystem_state(&captured, restored.path()).unwrap();

        assert_eq!(
            capture_filesystem_state(restored.path()).unwrap(),
            captured,
            "the restored tree must observe the saved archive's digest"
        );
    }

    #[test]
    fn filesystem_state_capture_is_deterministic_and_restorable() {
        let source = tempfile::tempdir().unwrap();
        fs::create_dir(source.path().join("nested")).unwrap();
        fs::write(source.path().join("notes.sqlite"), b"database").unwrap();
        fs::write(source.path().join("nested/value.txt"), b"saved").unwrap();

        let first = capture_filesystem_state(source.path()).unwrap();
        let second = capture_filesystem_state(source.path()).unwrap();
        let restored = tempfile::tempdir().unwrap();
        restore_filesystem_state(&first, restored.path()).unwrap();

        assert_eq!(first, second);
        assert_eq!(
            fs::read(restored.path().join("notes.sqlite")).unwrap(),
            b"database"
        );
        assert_eq!(
            fs::read(restored.path().join("nested/value.txt")).unwrap(),
            b"saved"
        );
    }

    #[cfg(unix)]
    #[test]
    fn filesystem_state_capture_rejects_symlinks() {
        use std::os::unix::fs::symlink;

        let source = tempfile::tempdir().unwrap();
        fs::write(source.path().join("target"), b"saved").unwrap();
        symlink("target", source.path().join("link")).unwrap();

        let error = capture_filesystem_state(source.path()).unwrap_err();

        assert!(error.to_string().contains("symlink or non-regular"));
    }
}
