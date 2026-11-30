//! Instance snapshot objects and their pure format validation.
//!
//! The save/restore half stays in `ato-portable-application`; this module
//! decides only whether the declared bytes are canonical and bound.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;
use std::path::{Component, Path};

use ato_computation::ContentRef;
use ato_formation::authoring::{STATE_FILESYSTEM_PROTOCOL, StateSaveDeclaration};
use serde::{Deserialize, Serialize};

use crate::error::PortableApplicationError;
use crate::profile;

pub const INSTANCE_SNAPSHOT_SCHEMA: &str = "ato.portable-instance-snapshot/1";
pub const BROWSER_INSTANCE_STATE_PROTOCOL: &str = "ato.browser-instance-state@1";
pub const DATA_JSON_PROTOCOL: &str = "ato.data.json@1";
pub const ASSET_ALIAS_URI_PREFIX: &str = "ato-asset-alias://";
const MAX_DATA_JSON_BYTES: usize = 1024 * 1024;
const MAX_BROWSER_STATE_BYTES: usize = 16 * 1024 * 1024;
const MAX_BROWSER_STATE_ITEMS: usize = 4096;
pub const MAX_FILESYSTEM_STATE_BYTES: usize = 64 * 1024 * 1024;
const MAX_ASSET_BYTES: u64 = 50 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstanceSnapshotV1 {
    pub schema: String,
    pub resources: Vec<InstanceSnapshotResourceV1>,
    pub assets: Vec<InstanceSnapshotAssetV1>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub asset_bindings: Vec<InstanceSnapshotAssetBindingV1>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstanceSnapshotResourceV1 {
    pub slot: String,
    pub protocol: String,
    pub content_ref: String,
    /// The save format this resource is written in, declared by the Derivation
    /// that wrote it. Omitted, and absent from the canonical snapshot bytes,
    /// when the writer declared nothing — every snapshot formed before this
    /// field existed keeps its exact bytes and restores exactly as it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub save: Option<InstanceSnapshotSaveV1>,
}

/// The save format + version one saved resource declares.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstanceSnapshotSaveV1 {
    /// Stable identifier of the save format, e.g. `ato.state.filesystem@1`.
    pub format: String,
    /// The version of `format` the bytes were written as.
    pub version: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstanceSnapshotAssetV1 {
    pub alias: String,
    pub content_ref: String,
    pub filename: String,
    pub content_type: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstanceSnapshotAssetBindingV1 {
    pub alias: String,
    pub resource_slot: String,
    pub location: InstanceSnapshotAssetLocationV1,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum InstanceSnapshotAssetLocationV1 {
    DataJson {
        pointer: String,
    },
    BrowserLocalStorage {
        key: String,
        pointer: String,
        json_encoded: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserStateV1 {
    pub version: u32,
    pub local_storage: Vec<BrowserStateEntryV1>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserStateEntryV1 {
    pub key: String,
    pub value: String,
}

pub fn validate_snapshot(
    snapshot: &InstanceSnapshotV1,
) -> Result<Vec<ContentRef>, PortableApplicationError> {
    if snapshot.schema != INSTANCE_SNAPSHOT_SCHEMA {
        return Err(profile(format!(
            "unsupported Instance snapshot schema `{}`",
            snapshot.schema
        )));
    }
    let mut references = Vec::with_capacity(snapshot.resources.len() + snapshot.assets.len());
    let mut previous_slot = None;
    for resource in &snapshot.resources {
        if !valid_slot(&resource.slot)
            || !matches!(
                resource.protocol.as_str(),
                BROWSER_INSTANCE_STATE_PROTOCOL | DATA_JSON_PROTOCOL | STATE_FILESYSTEM_PROTOCOL
            )
            || previous_slot.is_some_and(|previous: &str| previous >= resource.slot.as_str())
        {
            return Err(profile(
                "Instance snapshot resources must use a supported protocol and sorted unique slots",
            ));
        }
        previous_slot = Some(resource.slot.as_str());
        if let Some(save) = &resource.save {
            // A save declaration describes the bytes of a filesystem state
            // slot. Declaring one for another protocol would claim a format the
            // protocol does not carry.
            let declaration = StateSaveDeclaration {
                format: save.format.clone(),
                version: save.version,
                compatible_versions: Vec::new(),
            };
            if resource.protocol != STATE_FILESYSTEM_PROTOCOL || declaration.validate().is_err() {
                return Err(profile(
                    "Instance snapshot save declaration is invalid or names a non-filesystem \
                     state resource",
                ));
            }
        }
        references.push(snapshot_ref(&resource.content_ref)?);
    }
    let mut previous_alias = None;
    for asset in &snapshot.assets {
        if asset.alias.is_empty()
            || asset.alias.len() > 128
            || asset.filename.is_empty()
            || asset.filename.len() > 255
            || asset.filename.contains('/')
            || asset.filename.contains('\\')
            || asset.filename.contains('\0')
            || asset.content_type.is_empty()
            || asset.content_type.len() > 255
            || asset.size > MAX_ASSET_BYTES
            || previous_alias.is_some_and(|previous: &str| previous >= asset.alias.as_str())
        {
            return Err(profile(
                "Instance snapshot Assets must have sorted unique aliases and safe metadata",
            ));
        }
        previous_alias = Some(asset.alias.as_str());
        references.push(snapshot_ref(&asset.content_ref)?);
    }
    let aliases = snapshot
        .assets
        .iter()
        .map(|asset| asset.alias.as_str())
        .collect::<BTreeSet<_>>();
    let resources = snapshot
        .resources
        .iter()
        .map(|resource| (resource.slot.as_str(), resource.protocol.as_str()))
        .collect::<BTreeMap<_, _>>();
    if snapshot
        .asset_bindings
        .windows(2)
        .any(|bindings| bindings[0] >= bindings[1])
    {
        return Err(profile(
            "Instance snapshot Asset bindings must be sorted and unique",
        ));
    }
    for binding in &snapshot.asset_bindings {
        if !aliases.contains(binding.alias.as_str()) {
            return Err(profile(format!(
                "Instance snapshot Asset binding references unknown alias `{}`",
                binding.alias
            )));
        }
        let expected_protocol = match &binding.location {
            InstanceSnapshotAssetLocationV1::DataJson { pointer } => {
                validate_json_pointer(pointer)?;
                DATA_JSON_PROTOCOL
            }
            InstanceSnapshotAssetLocationV1::BrowserLocalStorage {
                key,
                pointer,
                json_encoded,
            } => {
                if key.is_empty() || key.len() > 16 * 1024 {
                    return Err(profile(
                        "Instance snapshot browser Asset binding key is invalid",
                    ));
                }
                validate_json_pointer(pointer)?;
                if !json_encoded && !pointer.is_empty() {
                    return Err(profile(
                        "plain browser Asset binding cannot contain a JSON pointer",
                    ));
                }
                BROWSER_INSTANCE_STATE_PROTOCOL
            }
        };
        if resources.get(binding.resource_slot.as_str()).copied() != Some(expected_protocol) {
            return Err(profile(format!(
                "Instance snapshot Asset binding references incompatible resource `{}`",
                binding.resource_slot
            )));
        }
    }
    Ok(references)
}

fn validate_json_pointer(pointer: &str) -> Result<(), PortableApplicationError> {
    if pointer.len() > 4096 || (!pointer.is_empty() && !pointer.starts_with('/')) {
        return Err(profile(
            "Instance snapshot Asset binding JSON pointer is invalid",
        ));
    }
    let mut characters = pointer.chars();
    while let Some(character) = characters.next() {
        if character == '~' && !matches!(characters.next(), Some('0' | '1')) {
            return Err(profile(
                "Instance snapshot Asset binding JSON pointer is invalid",
            ));
        }
    }
    Ok(())
}

fn valid_slot(value: &str) -> bool {
    let mut characters = value.chars();
    characters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic())
        && value.len() <= 128
        && characters.all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '_' | '.' | '-')
        })
}

pub fn validate_snapshot_resource_bytes(
    protocol: &str,
    bytes: &[u8],
) -> Result<(), PortableApplicationError> {
    let limit = match protocol {
        DATA_JSON_PROTOCOL => MAX_DATA_JSON_BYTES,
        BROWSER_INSTANCE_STATE_PROTOCOL => MAX_BROWSER_STATE_BYTES,
        STATE_FILESYSTEM_PROTOCOL => MAX_FILESYSTEM_STATE_BYTES,
        _ => {
            return Err(profile(format!(
                "unsupported snapshot protocol `{protocol}`"
            )));
        }
    };
    if bytes.len() > limit {
        return Err(profile(format!(
            "snapshot resource for `{protocol}` exceeds its byte limit"
        )));
    }
    if protocol == STATE_FILESYSTEM_PROTOCOL {
        return validate_filesystem_state(bytes);
    }
    if protocol == DATA_JSON_PROTOCOL {
        let value: serde_json::Value = serde_json::from_slice(bytes)?;
        if serde_jcs::to_vec(&value)? != bytes {
            return Err(profile("snapshot Data Resource JSON must be canonical"));
        }
        return Ok(());
    }
    let state: BrowserStateV1 = serde_json::from_slice(bytes)?;
    if state.version != 1 || state.local_storage.len() > MAX_BROWSER_STATE_ITEMS {
        return Err(profile(
            "snapshot browser state version or item count is invalid",
        ));
    }
    if state
        .local_storage
        .windows(2)
        .any(|entries| entries[0].key >= entries[1].key)
        || serde_jcs::to_vec(&state)? != bytes
    {
        return Err(profile(
            "snapshot browser state must be canonical with sorted unique keys",
        ));
    }
    Ok(())
}

fn validate_filesystem_state(bytes: &[u8]) -> Result<(), PortableApplicationError> {
    if bytes.len() < 1024
        || !bytes.len().is_multiple_of(512)
        || !bytes[bytes.len() - 1024..].iter().all(|byte| *byte == 0)
    {
        return Err(profile(
            "snapshot filesystem state must be an uncompressed canonical tar archive",
        ));
    }
    let mut archive = tar::Archive::new(Cursor::new(bytes));
    let mut directories = BTreeSet::new();
    let mut files = BTreeSet::new();
    let mut previous_directory: Option<String> = None;
    let mut previous_file: Option<String> = None;
    let mut saw_file = false;
    let mut expanded = 0u64;
    for entry in archive
        .entries()
        .map_err(|_| profile("snapshot filesystem state archive is unreadable"))?
    {
        let mut entry =
            entry.map_err(|_| profile("snapshot filesystem state entry is unreadable"))?;
        let header = entry.header();
        let entry_type = header.entry_type();
        if !entry_type.is_dir() && !entry_type.is_file() {
            return Err(profile(
                "snapshot filesystem state contains a non-regular entry",
            ));
        }
        if header.mtime().ok() != Some(0)
            || header.uid().ok() != Some(0)
            || header.gid().ok() != Some(0)
        {
            return Err(profile(
                "snapshot filesystem state contains non-canonical ownership or time metadata",
            ));
        }
        let path = entry
            .path()
            .map_err(|_| profile("snapshot filesystem state path is invalid"))?;
        let normalized = canonical_state_path(path.as_ref())?;
        if entry_type.is_dir() {
            if saw_file
                || previous_directory
                    .as_deref()
                    .is_some_and(|previous| previous >= normalized.as_str())
                || !directories.insert(normalized.clone())
                || header.mode().ok() != Some(0o755)
                || header.size().ok() != Some(0)
            {
                return Err(profile(
                    "snapshot filesystem state directory entries are not canonical",
                ));
            }
            previous_directory = Some(normalized);
        } else {
            saw_file = true;
            if previous_file
                .as_deref()
                .is_some_and(|previous| previous >= normalized.as_str())
                || directories.contains(&normalized)
                || !files.insert(normalized.clone())
                || !matches!(header.mode().ok(), Some(0o644 | 0o755))
            {
                return Err(profile(
                    "snapshot filesystem state file entries are not canonical",
                ));
            }
            let size = header
                .size()
                .map_err(|_| profile("snapshot filesystem state file size is invalid"))?;
            expanded = expanded.saturating_add(size);
            if expanded > MAX_FILESYSTEM_STATE_BYTES as u64 {
                return Err(profile(
                    "snapshot filesystem state expands past its byte limit",
                ));
            }
            previous_file = Some(normalized);
        }
        std::io::copy(&mut entry, &mut std::io::sink())
            .map_err(|_| profile("snapshot filesystem state entry is truncated"))?;
    }
    Ok(())
}

pub fn canonical_state_path(path: &Path) -> Result<String, PortableApplicationError> {
    let mut normalized = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(value) => normalized.push(
                value
                    .to_str()
                    .ok_or_else(|| profile("snapshot filesystem state path is not UTF-8"))?,
            ),
            Component::CurDir
            | Component::ParentDir
            | Component::RootDir
            | Component::Prefix(_) => {
                return Err(profile(
                    "snapshot filesystem state path escapes or is not canonical",
                ));
            }
        }
    }
    if normalized.is_empty() {
        return Err(profile("snapshot filesystem state path is empty"));
    }
    Ok(normalized.join("/"))
}

pub fn alias_uri(alias: &str) -> String {
    format!("{ASSET_ALIAS_URI_PREFIX}{alias}")
}

fn count_alias_values(value: &serde_json::Value) -> Result<usize, PortableApplicationError> {
    match value {
        serde_json::Value::String(value) => {
            if value.starts_with(ASSET_ALIAS_URI_PREFIX) {
                if value.len() == ASSET_ALIAS_URI_PREFIX.len() {
                    return Err(profile(
                        "Instance snapshot contains an empty Asset alias URI",
                    ));
                }
                Ok(1)
            } else if value.contains(ASSET_ALIAS_URI_PREFIX) {
                Err(profile(
                    "Instance snapshot Asset alias URI must occupy a complete JSON string",
                ))
            } else {
                Ok(0)
            }
        }
        serde_json::Value::Array(values) => {
            values.iter().try_fold(
                0usize,
                |count, value| Ok(count + count_alias_values(value)?),
            )
        }
        serde_json::Value::Object(values) => {
            values.values().try_fold(
                0usize,
                |count, value| Ok(count + count_alias_values(value)?),
            )
        }
        _ => Ok(0),
    }
}

pub fn validate_asset_bindings(
    snapshot: &InstanceSnapshotV1,
    content: &BTreeMap<String, Vec<u8>>,
) -> Result<(), PortableApplicationError> {
    let resources = snapshot
        .resources
        .iter()
        .map(|resource| (resource.slot.as_str(), resource))
        .collect::<BTreeMap<_, _>>();
    let mut found_aliases = 0usize;
    for resource in &snapshot.resources {
        let bytes = content
            .get(&resource.content_ref)
            .ok_or_else(|| profile("snapshot resource content is missing"))?;
        if resource.protocol == DATA_JSON_PROTOCOL {
            let value: serde_json::Value = serde_json::from_slice(bytes)?;
            found_aliases += count_alias_values(&value)?;
        } else if resource.protocol == BROWSER_INSTANCE_STATE_PROTOCOL {
            let state: BrowserStateV1 = serde_json::from_slice(bytes)?;
            for entry in state.local_storage {
                if entry.value.starts_with(ASSET_ALIAS_URI_PREFIX) {
                    if entry.value.len() == ASSET_ALIAS_URI_PREFIX.len() {
                        return Err(profile(
                            "Instance snapshot contains an empty Asset alias URI",
                        ));
                    }
                    found_aliases += 1;
                } else if let Ok(value) = serde_json::from_str::<serde_json::Value>(&entry.value) {
                    found_aliases += count_alias_values(&value)?;
                } else if entry.value.contains(ASSET_ALIAS_URI_PREFIX) {
                    return Err(profile(
                        "Instance snapshot Asset alias URI must occupy a complete value",
                    ));
                }
            }
        }
    }
    for binding in &snapshot.asset_bindings {
        let resource = resources
            .get(binding.resource_slot.as_str())
            .ok_or_else(|| profile("snapshot Asset binding resource is missing"))?;
        let bytes = content
            .get(&resource.content_ref)
            .ok_or_else(|| profile("snapshot Asset binding content is missing"))?;
        let expected = alias_uri(&binding.alias);
        let actual = match &binding.location {
            InstanceSnapshotAssetLocationV1::DataJson { pointer } => {
                let value: serde_json::Value = serde_json::from_slice(bytes)?;
                value
                    .pointer(pointer)
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            }
            InstanceSnapshotAssetLocationV1::BrowserLocalStorage {
                key,
                pointer,
                json_encoded,
            } => {
                let state: BrowserStateV1 = serde_json::from_slice(bytes)?;
                let value = state
                    .local_storage
                    .into_iter()
                    .find(|entry| entry.key == *key)
                    .map(|entry| entry.value)
                    .ok_or_else(|| profile("snapshot browser Asset binding key is missing"))?;
                if !json_encoded {
                    Some(value)
                } else {
                    serde_json::from_str::<serde_json::Value>(&value)
                        .ok()
                        .and_then(|value| {
                            value
                                .pointer(pointer)
                                .and_then(serde_json::Value::as_str)
                                .map(str::to_owned)
                        })
                }
            }
        };
        if actual.as_deref() != Some(expected.as_str()) {
            return Err(profile(format!(
                "Instance snapshot Asset binding for `{}` does not resolve to its alias URI",
                binding.alias
            )));
        }
    }
    if found_aliases != snapshot.asset_bindings.len() {
        return Err(profile(
            "Instance snapshot contains an undeclared or multiply bound Asset alias URI",
        ));
    }
    Ok(())
}

pub fn snapshot_ref(value: &str) -> Result<ContentRef, PortableApplicationError> {
    let reference = ContentRef::parse(value).map_err(|error| profile(error.to_string()))?;
    if reference.algorithm() != "sha256" || reference.to_string() != value {
        return Err(profile(format!(
            "Instance snapshot content reference must be canonical SHA-256: `{value}`"
        )));
    }
    Ok(reference)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filesystem_archive(path: &str, entry_type: tar::EntryType) -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let mut archive = tar::Builder::new(&mut bytes);
            let mut header = tar::Header::new_ustar();
            let contents = if entry_type.is_file() {
                b"saved".as_slice()
            } else {
                &[]
            };
            header.set_size(contents.len() as u64);
            header.set_mode(if entry_type.is_dir() { 0o755 } else { 0o644 });
            header.set_mtime(0);
            header.set_uid(0);
            header.set_gid(0);
            header.set_entry_type(entry_type);
            header.set_path_absolute(path).unwrap();
            header.set_cksum();
            archive.append(&header, Cursor::new(contents)).unwrap();
            archive.finish().unwrap();
        }
        bytes
    }

    #[test]
    fn filesystem_state_accepts_a_canonical_regular_tree() {
        let bytes = filesystem_archive("data.sqlite", tar::EntryType::Regular);
        validate_snapshot_resource_bytes(STATE_FILESYSTEM_PROTOCOL, &bytes).unwrap();
    }

    #[test]
    fn filesystem_state_rejects_links_and_path_traversal() {
        let link = filesystem_archive("link", tar::EntryType::Symlink);
        assert!(validate_snapshot_resource_bytes(STATE_FILESYSTEM_PROTOCOL, &link).is_err());

        let traversal = filesystem_archive("/escape", tar::EntryType::Regular);
        assert!(validate_snapshot_resource_bytes(STATE_FILESYSTEM_PROTOCOL, &traversal).is_err());
    }
}
