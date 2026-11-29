//! Reporting view of a verified OCI-layout archive.
//!
//! ato_portable_validation::oci_archive decides whether an archive is the
//! pinned image. This module only reads the values it has already checked: the
//! image graph the pinned manifest names and the member table a host copies
//! into an emulator.

use std::collections::BTreeMap;
use std::io::{Cursor, Read};

use ato_portable_validation::oci_archive::blob_path;
use serde_json::Value;

use crate::{ArchiveMember, LayerDescriptor};

/// Members up to this size are kept for reading the layout documents; layer
/// blobs are hashed by the verifier and are never needed here.
const KEEP_MEMBER_BYTES: u64 = 4 * 1024 * 1024;

pub(crate) struct Description {
    pub manifest_digest: String,
    pub config_digest: String,
    pub layers: Vec<LayerDescriptor>,
    pub members: Vec<ArchiveMember>,
}

pub(crate) fn describe(image: &str, tar: &[u8]) -> Result<Description, String> {
    let manifest_digest = pinned_manifest_digest(image)?;
    let scan = scan(tar)?;
    let graph = image_graph(&scan, &manifest_digest)?;
    Ok(Description {
        manifest_digest,
        config_digest: graph.config_digest,
        layers: graph.layers,
        members: scan.members,
    })
}

fn pinned_manifest_digest(image: &str) -> Result<String, String> {
    let (_, digest) = image
        .rsplit_once("@sha256:")
        .ok_or_else(|| format!("OCI image {image} is not SHA-256 pinned"))?;
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err(format!("OCI image {image} has an invalid digest"));
    }
    Ok(format!("sha256:{digest}"))
}

struct Scan {
    members: Vec<ArchiveMember>,
    bytes: BTreeMap<String, Vec<u8>>,
}

fn scan(tar: &[u8]) -> Result<Scan, String> {
    let mut archive = tar::Archive::new(Cursor::new(tar));
    let entries = archive
        .entries()
        .map_err(|error| format!("read OCI archive: {error}"))?;
    let mut members = Vec::new();
    let mut bytes = BTreeMap::new();
    for entry in entries {
        let mut entry = entry.map_err(|error| format!("read OCI archive entry: {error}"))?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry
            .path()
            .map_err(|error| format!("read OCI archive member path: {error}"))?
            .into_owned();
        let path = path
            .to_str()
            .ok_or_else(|| "OCI archive path is not UTF-8".to_owned())?
            .to_owned();
        let size = entry.size();
        let offset = entry.raw_file_position();
        members.push(ArchiveMember {
            path: path.clone(),
            offset,
            size,
        });
        if size <= KEEP_MEMBER_BYTES {
            let mut content = Vec::with_capacity(size as usize);
            entry
                .read_to_end(&mut content)
                .map_err(|error| format!("read OCI archive member {path}: {error}"))?;
            bytes.insert(path, content);
        }
    }
    Ok(Scan { members, bytes })
}

struct Graph {
    config_digest: String,
    layers: Vec<LayerDescriptor>,
}

fn image_graph(scan: &Scan, manifest_digest: &str) -> Result<Graph, String> {
    let manifest_path = blob_path(manifest_digest).map_err(|error| error.to_string())?;
    let manifest = layout_json(scan, &manifest_path, "pinned OCI manifest")?;
    let config_digest = manifest
        .get("config")
        .and_then(|config| config.get("digest"))
        .and_then(Value::as_str)
        .ok_or_else(|| "OCI manifest names no config".to_owned())?
        .to_owned();
    let layers = manifest
        .get("layers")
        .and_then(Value::as_array)
        .ok_or_else(|| "OCI manifest names no layers".to_owned())?
        .iter()
        .map(|layer| {
            let digest = layer
                .get("digest")
                .and_then(Value::as_str)
                .ok_or_else(|| "OCI layer has no digest".to_owned())?
                .to_owned();
            let size = layer
                .get("size")
                .and_then(Value::as_u64)
                .ok_or_else(|| "OCI layer has no size".to_owned())?;
            let media_type = layer
                .get("mediaType")
                .and_then(Value::as_str)
                .map(str::to_owned);
            Ok(LayerDescriptor {
                digest,
                size,
                media_type,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(Graph {
        config_digest,
        layers,
    })
}

fn layout_json(scan: &Scan, path: &str, what: &str) -> Result<Value, String> {
    let bytes = scan
        .bytes
        .get(path)
        .ok_or_else(|| format!("{what} {path} is not a bounded member"))?;
    serde_json::from_slice(bytes).map_err(|error| format!("decode {what}: {error}"))
}
