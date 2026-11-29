//! Native tests for the browser ABI's inspection report.
//!
//! Each case is also run through `ato_portable_application::validate_bytes_all`
//! so the browser verdict and the CLI validator cannot drift silently on
//! acceptance: the CLI validator accepts exactly the bundles for which every
//! check ran and none failed (`Ok` iff `ok && complete`).

use std::collections::BTreeMap;
use std::path::Path;

use ato_capsule_browser::inspect;
use ato_formation::authoring::EffectClass;
use ato_portable_application::{
    PortableAuthoredBundleSpec, PortableDynamicRouteSpec, PortableExecutionSpec,
    PortableHttpRequirementSpec, PortableRealizationKind, build_dynamic_routes_bundle,
    validate_bytes_all,
};
use ato_portable_bundle::{
    PortableApplicationBundle, PortableBundleObjectDescriptor, PortableBundleObjectKind,
    PortableBundlePayload, PortableDependencyProfile, PortableOciArchive,
    decode_portable_application_bundle,
};
use base64::Engine;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const CONFIG: &[u8] = br#"{"architecture":"amd64","os":"linux"}"#;
const LAYER: &[u8] = b"fixed compressed layer";
const LAYER_MEDIA_TYPE: &str = "application/vnd.oci.image.layer.v1.tar+gzip";

fn sha256(bytes: &[u8]) -> String {
    format!("sha256:{:x}", Sha256::digest(bytes))
}

fn blob_path(reference: &str) -> String {
    format!("blobs/sha256/{}", reference.trim_start_matches("sha256:"))
}

fn append(builder: &mut tar::Builder<Vec<u8>>, path: &str, content: &[u8]) {
    let mut header = tar::Header::new_gnu();
    header.set_size(content.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    builder.append_data(&mut header, path, content).unwrap();
}

struct Fixture {
    archive: PortableOciArchive,
    manifest_digest: String,
    config_digest: String,
    layer_digest: String,
}

fn fixture() -> Fixture {
    let config_digest = sha256(CONFIG);
    let layer_digest = sha256(LAYER);
    let manifest = serde_json::to_vec(&json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.manifest.v1+json",
        "config": {
            "digest": config_digest,
            "size": CONFIG.len(),
            "mediaType": "application/vnd.oci.image.config.v1+json",
        },
        "layers": [{
            "digest": layer_digest,
            "size": LAYER.len(),
            "mediaType": LAYER_MEDIA_TYPE,
        }],
    }))
    .unwrap();
    let manifest_digest = sha256(&manifest);
    let index = serde_json::to_vec(&json!({
        "schemaVersion": 2,
        "manifests": [{ "digest": manifest_digest, "size": manifest.len() }],
    }))
    .unwrap();
    let legacy = serde_json::to_vec(&json!([{
        "Config": blob_path(&config_digest),
        "Layers": [blob_path(&layer_digest)],
        "RepoTags": null,
    }]))
    .unwrap();
    let mut builder = tar::Builder::new(Vec::new());
    for (path, content) in [
        (
            "oci-layout".to_owned(),
            br#"{"imageLayoutVersion":"1.0.0"}"#.as_slice(),
        ),
        ("index.json".to_owned(), index.as_slice()),
        ("manifest.json".to_owned(), legacy.as_slice()),
        (blob_path(&manifest_digest), manifest.as_slice()),
        (blob_path(&config_digest), CONFIG),
        (blob_path(&layer_digest), LAYER),
    ] {
        append(&mut builder, &path, content);
    }
    let bytes = builder.into_inner().unwrap();
    Fixture {
        archive: PortableOciArchive {
            image: format!("docker.io/example/app@{manifest_digest}"),
            platform: "linux/amd64".to_owned(),
            bytes: base64::engine::general_purpose::STANDARD.encode(bytes),
        },
        manifest_digest,
        config_digest,
        layer_digest,
    }
}

fn spec(fixture: &Fixture) -> PortableAuthoredBundleSpec {
    PortableAuthoredBundleSpec {
        title: "Capsule browser fixture".to_owned(),
        surface_path: "/".to_owned(),
        routes: vec![PortableDynamicRouteSpec {
            realization: PortableRealizationKind::OciContainer,
            execution: PortableExecutionSpec {
                runtimes: BTreeMap::from([
                    ("oci.image".to_owned(), fixture.archive.image.clone()),
                    ("oci.platform".to_owned(), fixture.archive.platform.clone()),
                    ("oci.memory_bytes".to_owned(), "536870912".to_owned()),
                    ("oci.cpu_limit_millis".to_owned(), "1000".to_owned()),
                    ("oci.pids_limit".to_owned(), "128".to_owned()),
                ]),
                argv: vec![
                    "/usr/local/app".to_owned(),
                    "--addr".to_owned(),
                    "0.0.0.0".to_owned(),
                ],
                cwd: ".".to_owned(),
                env: BTreeMap::from([("APP_MODE".to_owned(), "test".to_owned())]),
            },
            guest_port: 5230,
            entry: None,
            spa_fallback: None,
            native: None,
            services: Vec::new(),
            host: None,
            startup: None,
        }],
        filesystem_state: None,
        bindings: Vec::new(),
        requirements: vec![PortableHttpRequirementSpec {
            id: "app-ready".to_owned(),
            port: Some("app.http".to_owned()),
            path: "/".to_owned(),
            status: 200,
            body_digest: None,
        }],
        tls_requirements: Vec::new(),
        terminal_requirements: Vec::new(),
        surface_port: "app.http".to_owned(),
        effects: EffectClass::Pure,
        model_sets: Vec::new(),
        scenarios: Vec::new(),
    }
}

fn write_source(root: &Path) {
    std::fs::write(root.join("index.html"), b"<!doctype html>").unwrap();
}

fn valid_bundle() -> (Vec<u8>, PortableApplicationBundle) {
    let fixture = fixture();
    let directory = tempfile::tempdir().unwrap();
    write_source(directory.path());
    let (_, authored) = build_dynamic_routes_bundle(directory.path(), &spec(&fixture)).unwrap();
    ato_portable_application::portability_export::repack_portable_dependencies_with_archives(
        &authored,
        PortableDependencyProfile::Offline,
        &BTreeMap::new(),
        std::slice::from_ref(&fixture.archive),
    )
    .unwrap()
}

const CHECKS: [&str; 6] = [
    "format",
    "contract_ref",
    "derivation_refs",
    "oci_archives",
    "closure",
    "route_profile",
];

fn expected_checks(failed: Option<&str>) -> Value {
    let failed_index = failed.and_then(|failed| CHECKS.iter().position(|check| *check == failed));
    let mut checks = serde_json::Map::new();
    for (index, check) in CHECKS.iter().enumerate() {
        let status = match failed_index {
            Some(failed_index) if index < failed_index => "pass",
            Some(failed_index) if index == failed_index => "fail",
            Some(_) => "not_run",
            None => "pass",
        };
        checks.insert((*check).to_owned(), json!(status));
    }
    Value::Object(checks)
}

fn mutated(mut bundle: PortableApplicationBundle) -> Vec<u8> {
    bundle
        .payloads
        .sort_by(|left, right| left.reference.cmp(&right.reference));
    bundle
        .index
        .objects
        .sort_by(|left, right| left.reference.cmp(&right.reference));
    serde_jcs::to_vec(&bundle).unwrap()
}

fn payload_tamper(bytes: &[u8]) -> Vec<u8> {
    let mut bundle = decode_portable_application_bundle(bytes).unwrap();
    let payload = &mut bundle.payloads[0];
    let mut content = base64::engine::general_purpose::STANDARD
        .decode(&payload.bytes)
        .unwrap();
    content[0] ^= 0x01;
    payload.bytes = base64::engine::general_purpose::STANDARD.encode(content);
    mutated(bundle)
}

fn unknown_top_level_field(bytes: &[u8]) -> Vec<u8> {
    let mut value: Value = serde_json::from_slice(bytes).unwrap();
    value
        .as_object_mut()
        .unwrap()
        .insert("unexpected".to_owned(), json!(true));
    serde_jcs::to_vec(&value).unwrap()
}

fn non_canonical(bytes: &[u8]) -> Vec<u8> {
    let mut non_canonical = Vec::with_capacity(bytes.len() + 1);
    non_canonical.push(b' ');
    non_canonical.extend_from_slice(bytes);
    non_canonical
}

fn wrong_root_contract_ref(bytes: &[u8]) -> Vec<u8> {
    let mut bundle = decode_portable_application_bundle(bytes).unwrap();
    bundle.index.root_contract_ref = bundle.index.derivations[0].clone();
    mutated(bundle)
}

fn altered_archive(bytes: &[u8]) -> Vec<u8> {
    let mut bundle = decode_portable_application_bundle(bytes).unwrap();
    let archive = &mut bundle
        .portability
        .as_mut()
        .unwrap()
        .oci_archives
        .first_mut()
        .unwrap();
    let mut tar = base64::engine::general_purpose::STANDARD
        .decode(&archive.bytes)
        .unwrap();
    let position = tar
        .windows(CONFIG.len())
        .position(|window| window == CONFIG)
        .expect("the config blob is a member of the archive");
    tar[position] ^= 0x01;
    archive.bytes = base64::engine::general_purpose::STANDARD.encode(tar);
    mutated(bundle)
}

/// Add a canonical blob that no root or extractor can reach: the bundle is
/// still shape-valid and every declared digest is correct.
fn unreferenced_object(bytes: &[u8]) -> Vec<u8> {
    let mut bundle = decode_portable_application_bundle(bytes).unwrap();
    let content = b"unreferenced payload".to_vec();
    let reference = sha256(&content);
    bundle.index.objects.push(PortableBundleObjectDescriptor {
        reference: reference.clone(),
        kind: PortableBundleObjectKind::Blob,
        schema: None,
        size: content.len() as u64,
    });
    bundle.payloads.push(PortableBundlePayload {
        reference,
        bytes: base64::engine::general_purpose::STANDARD.encode(content),
    });
    mutated(bundle)
}

/// Remove the workspace blob the portable tree names: every remaining object
/// keeps its digest, but the closure can no longer resolve the tree's entry.
fn missing_closure_object(bytes: &[u8]) -> Vec<u8> {
    let mut bundle = decode_portable_application_bundle(bytes).unwrap();
    let position = bundle
        .index
        .objects
        .iter()
        .position(|descriptor| descriptor.kind == PortableBundleObjectKind::Blob)
        .expect("the workspace tree names at least one blob");
    let reference = bundle.index.objects.remove(position).reference;
    bundle
        .payloads
        .retain(|payload| payload.reference != reference);
    mutated(bundle)
}

/// Change the Derivation's declared platform and re-mint its digest, so the
/// Derivation stays canonical while disagreeing with the embedded archive.
fn wrong_archive_platform(bytes: &[u8]) -> Vec<u8> {
    let mut bundle = decode_portable_application_bundle(bytes).unwrap();
    let derivation_ref = bundle.index.derivations[0].clone();
    let payload = bundle
        .payloads
        .iter_mut()
        .find(|payload| payload.reference == derivation_ref)
        .expect("the indexed derivation is a payload");
    let content = base64::engine::general_purpose::STANDARD
        .decode(&payload.bytes)
        .unwrap();
    let mut value: Value = serde_json::from_slice(&content).unwrap();
    value["runtimes"]["oci.platform"] = json!("linux/arm64");
    let content = serde_jcs::to_vec(&value).unwrap();
    let reference = sha256(&content);
    payload.reference = reference.clone();
    payload.bytes = base64::engine::general_purpose::STANDARD.encode(&content);
    let descriptor = bundle
        .index
        .objects
        .iter_mut()
        .find(|descriptor| descriptor.reference == derivation_ref)
        .expect("the derivation descriptor is declared");
    descriptor.reference = reference.clone();
    descriptor.size = content.len() as u64;
    bundle.index.derivations[0] = reference;
    mutated(bundle)
}

/// Re-mint the indexed Derivation after changing its canonical JSON, so the
/// Derivation stays canonical while the route shape it declares changes.
fn mutate_derivation(bytes: &[u8], mutate: impl FnOnce(&mut Value)) -> Vec<u8> {
    let mut bundle = decode_portable_application_bundle(bytes).unwrap();
    let derivation_ref = bundle.index.derivations[0].clone();
    let payload = bundle
        .payloads
        .iter_mut()
        .find(|payload| payload.reference == derivation_ref)
        .expect("the indexed derivation is a payload");
    let content = base64::engine::general_purpose::STANDARD
        .decode(&payload.bytes)
        .unwrap();
    let mut value: Value = serde_json::from_slice(&content).unwrap();
    mutate(&mut value);
    let content = serde_jcs::to_vec(&value).unwrap();
    let reference = sha256(&content);
    payload.reference = reference.clone();
    payload.bytes = base64::engine::general_purpose::STANDARD.encode(&content);
    let descriptor = bundle
        .index
        .objects
        .iter_mut()
        .find(|descriptor| descriptor.reference == derivation_ref)
        .expect("the derivation descriptor is declared");
    descriptor.reference = reference.clone();
    descriptor.size = content.len() as u64;
    bundle.index.derivations[0] = reference;
    mutated(bundle)
}

/// Re-mint the root Contract after changing one requirement, so K stays
/// canonical while it declares a different observation.
fn mutate_contract(bytes: &[u8], mutate: impl FnOnce(&mut Value)) -> Vec<u8> {
    let mut bundle = decode_portable_application_bundle(bytes).unwrap();
    let contract_ref = bundle.index.root_contract_ref.clone();
    let payload = bundle
        .payloads
        .iter_mut()
        .find(|payload| payload.reference == contract_ref)
        .expect("the root Contract is a payload");
    let content = base64::engine::general_purpose::STANDARD
        .decode(&payload.bytes)
        .unwrap();
    let mut value: Value = serde_json::from_slice(&content).unwrap();
    mutate(&mut value);
    let content = serde_jcs::to_vec(&value).unwrap();
    let reference = sha256(&content);
    payload.reference = reference.clone();
    payload.bytes = base64::engine::general_purpose::STANDARD.encode(&content);
    let descriptor = bundle
        .index
        .objects
        .iter_mut()
        .find(|descriptor| descriptor.reference == contract_ref)
        .expect("the root Contract descriptor is declared");
    descriptor.reference = reference.clone();
    descriptor.size = content.len() as u64;
    bundle.index.root_contract_ref = reference;
    mutated(bundle)
}

/// The declared OCI route no longer states the memory limit its profile
/// requires; the Derivation itself stays canonical.
fn oci_without_memory_limit(bytes: &[u8]) -> Vec<u8> {
    mutate_derivation(bytes, |derivation| {
        derivation["runtimes"]
            .as_object_mut()
            .expect("the derivation declares runtimes")
            .remove("oci.memory_bytes");
    })
}

/// K observes a Port the Derivation does not declare; the Contract stays
/// canonical and the closure is unchanged.
fn observation_of_an_undeclared_port(bytes: &[u8]) -> Vec<u8> {
    mutate_contract(bytes, |contract| {
        let requirement = contract["requirements"]
            .as_array_mut()
            .expect("the Contract declares requirements")
            .iter_mut()
            .find(|requirement| requirement["verifier"] == json!("ato.contract.http@1"))
            .expect("the fixture has one HTTP observation");
        requirement["port"] = json!("undeclared.http");
    })
}

/// A numeric user the OCI execution identity parser refuses.
fn oci_with_a_rejected_user(bytes: &[u8]) -> Vec<u8> {
    mutate_derivation(bytes, |derivation| {
        derivation["runtimes"]["oci.user"] = json!("0:0");
    })
}

fn v2_document() -> Vec<u8> {
    format!(
        "{{\"index\":{{\"objects\":[],\"root\":\"blake3:{}\",\"version\":2}},\"payloads\":[]}}",
        "0".repeat(64)
    )
    .into_bytes()
}

fn assert_failed(bytes: &[u8], failed_check: &str) {
    let inspection = inspect(bytes);
    let report = &inspection.report;
    assert_eq!(report["ok"], json!(false));
    assert_eq!(report["complete"], json!(false));
    assert_eq!(report["checks"], expected_checks(Some(failed_check)));
    assert_eq!(report["error"]["check"], json!(failed_check));
    assert!(inspection.archives.is_empty());
    assert_agreement(bytes);
}

/// The browser verdict and the CLI validator must accept exactly the same
/// bytes: `validate_bytes_all` returns Ok iff every check ran and none failed.
fn assert_agreement(bytes: &[u8]) {
    let inspection = inspect(bytes);
    let accepted =
        inspection.report["ok"] == json!(true) && inspection.report["complete"] == json!(true);
    assert_eq!(
        validate_bytes_all(bytes).is_ok(),
        accepted,
        "the browser report and validate_bytes_all disagree"
    );
}

/// A bundle that reaches the last check and fails it: every check ran, so the
/// report is complete even though it is not ok.
fn assert_route_profile_failed(bytes: &[u8], detail: &str) {
    let inspection = inspect(bytes);
    let report = &inspection.report;
    assert_eq!(report["ok"], json!(false));
    assert_eq!(report["complete"], json!(true));
    assert_eq!(report["checks"], expected_checks(Some("route_profile")));
    assert_eq!(report["error"]["check"], json!("route_profile"));
    assert_eq!(report["error"]["code"], json!("profile"));
    assert!(
        report["error"]["detail"].as_str().unwrap().contains(detail),
        "detail {:?} does not contain {detail:?}",
        report["error"]["detail"]
    );
    assert!(inspection.archives.is_empty());
    assert_agreement(bytes);
}

#[test]
fn a_valid_offline_v4_bundle_reports_the_full_run_plan() {
    let (bytes, bundle) = valid_bundle();
    let inspection = inspect(&bytes);
    let report = &inspection.report;
    let fixture = fixture();

    assert_eq!(report["abi"], json!(1));
    assert_eq!(report["ok"], json!(true));
    assert_eq!(report["complete"], json!(true));
    assert_eq!(report["checks"], expected_checks(None));
    assert_eq!(report["error"], Value::Null);
    assert_eq!(report["bundle_sha256"], json!(sha256(&bytes)));
    assert_eq!(report["version"], json!(4));
    assert_eq!(report["profile"], json!("ato.portable-application/2"));
    assert_eq!(report["portability"], json!("offline"));
    assert_eq!(
        report["contract_ref"],
        json!(bundle.index.root_contract_ref)
    );
    assert_eq!(
        report["application_ref"],
        json!(bundle.index.application_ref)
    );
    assert_eq!(report["instance_snapshot_ref"], Value::Null);
    assert_eq!(
        report["application"],
        json!({
            "schema": "ato.application/2",
            "title": "Capsule browser fixture",
            "surfaces": [{ "id": "main", "port": "app.http", "path": "/" }],
        })
    );
    assert_eq!(
        report["observations"],
        json!([{
            "id": "app-ready",
            "verifier": "ato.contract.http@1",
            "port": "app.http",
            "method": "GET",
            "path": "/",
            "status": 200,
            "body_digest": null,
        }])
    );
    assert_eq!(report["other_requirements"], json!([]));

    let derivation = &report["derivations"][0];
    assert_eq!(derivation["ref"], json!(bundle.index.derivations[0]));
    assert_eq!(derivation["protocol"], json!("ato.oci@1"));
    assert_eq!(derivation["host"], Value::Null);
    assert_eq!(derivation["startup"], Value::Null);
    let oci = &derivation["oci"];
    assert_eq!(oci["image"], json!(fixture.archive.image));
    assert_eq!(oci["platform"], json!("linux/amd64"));
    assert_eq!(oci["entrypoint"], Value::Null);
    assert_eq!(oci["argv"], json!(["/usr/local/app", "--addr", "0.0.0.0"]));
    assert_eq!(oci["env"], json!({ "APP_MODE": "test" }));
    assert_eq!(oci["working_dir"], Value::Null);
    assert_eq!(oci["user"], Value::Null);
    assert_eq!(oci["memory_bytes"].as_u64(), Some(536_870_912));
    assert_eq!(oci["cpu_limit_millis"].as_u64(), Some(1000));
    assert_eq!(oci["pids_limit"].as_u64(), Some(128));
    assert_eq!(
        oci["ports"],
        json!([{ "id": "app.http", "protocol": "ato.http@1", "guest_port": 5230 }])
    );
    assert_eq!(oci["state"], json!([]));

    let archive = &report["oci_archives"][0];
    let tar_len = base64::engine::general_purpose::STANDARD
        .decode(&fixture.archive.bytes)
        .unwrap()
        .len();
    assert_eq!(archive["image"], json!(fixture.archive.image));
    assert_eq!(archive["platform"], json!("linux/amd64"));
    assert_eq!(archive["manifest_digest"], json!(fixture.manifest_digest));
    assert_eq!(archive["config_digest"], json!(fixture.config_digest));
    assert_eq!(
        archive["layers"],
        json!([{
            "digest": fixture.layer_digest,
            "size": LAYER.len(),
            "media_type": LAYER_MEDIA_TYPE,
        }])
    );
    assert_eq!(archive["tar"]["ptr"].as_u64(), Some(0));
    assert_eq!(archive["tar"]["len"].as_u64(), Some(tar_len as u64));
    let members = archive["members"].as_array().unwrap();
    assert_eq!(members.len(), 6);
    assert!(
        members
            .iter()
            .filter(|member| member["path"]
                .as_str()
                .unwrap()
                .starts_with("blobs/sha256/"))
            .count()
            == 3
    );

    assert_eq!(inspection.archives.len(), 1);
    let decoded = &inspection.archives[0];
    assert_eq!(decoded.offset, 0);
    assert_eq!(decoded.len, tar_len);
    assert_eq!(inspection.archive_memory.len(), tar_len);
    assert_eq!(decoded.members.len(), 6);
    for member in &decoded.members {
        assert!(member.offset + member.size <= decoded.len as u64);
    }
    assert!(
        decoded
            .members
            .iter()
            .any(|member| member.path == blob_path(&fixture.layer_digest))
    );

    assert_agreement(&bytes);
    let (_, routes) = validate_bytes_all(&bytes).unwrap();
    assert_eq!(routes.len(), 1);
}

#[test]
fn a_flipped_payload_byte_fails_the_format_check() {
    let (bytes, _) = valid_bundle();
    assert_failed(&payload_tamper(&bytes), "format");
}

#[test]
fn an_unknown_top_level_field_fails_the_format_check() {
    let (bytes, _) = valid_bundle();
    assert_failed(&unknown_top_level_field(&bytes), "format");
}

#[test]
fn non_canonical_json_fails_the_format_check() {
    let (bytes, _) = valid_bundle();
    assert_failed(&non_canonical(&bytes), "format");
}

#[test]
fn a_wrong_root_contract_ref_fails_the_contract_check() {
    let (bytes, _) = valid_bundle();
    assert_failed(&wrong_root_contract_ref(&bytes), "contract_ref");
}

#[test]
fn an_altered_archive_blob_fails_the_archive_check() {
    let (bytes, _) = valid_bundle();
    assert_failed(&altered_archive(&bytes), "oci_archives");
}

#[test]
fn a_v2_document_fails_the_format_check_with_a_named_code() {
    let bytes = v2_document();
    let inspection = inspect(&bytes);
    let report = &inspection.report;
    assert_eq!(report["ok"], json!(false));
    assert_eq!(report["checks"], expected_checks(Some("format")));
    assert_eq!(report["error"]["check"], json!("format"));
    assert_eq!(report["error"]["code"], json!("unsupported_bundle_version"));
    assert!(inspection.archives.is_empty());
    assert_agreement(&bytes);
}
#[test]
fn an_unreferenced_object_fails_the_closure_check() {
    let (bytes, _) = valid_bundle();
    let tampered = unreferenced_object(&bytes);
    let inspection = inspect(&tampered);
    assert_eq!(inspection.report["error"]["check"], json!("closure"));
    assert_eq!(
        inspection.report["error"]["code"],
        json!("unreachable_object")
    );
    assert_failed(&tampered, "closure");
}

#[test]
fn a_missing_closure_object_fails_the_closure_check() {
    let (bytes, _) = valid_bundle();
    let tampered = missing_closure_object(&bytes);
    let inspection = inspect(&tampered);
    assert_eq!(inspection.report["error"]["check"], json!("closure"));
    assert_eq!(
        inspection.report["error"]["code"],
        json!("incomplete_closure")
    );
    assert_failed(&tampered, "closure");
}

#[test]
fn an_archive_platform_that_disagrees_with_the_derivation_fails_the_closure_check() {
    let (bytes, _) = valid_bundle();
    let tampered = wrong_archive_platform(&bytes);
    let inspection = inspect(&tampered);
    assert_eq!(inspection.report["error"]["check"], json!("closure"));
    assert_eq!(inspection.report["error"]["code"], json!("profile"));
    assert_failed(&tampered, "closure");
}

#[test]
fn an_oci_derivation_without_a_memory_limit_fails_the_route_profile_check() {
    let (bytes, _) = valid_bundle();
    assert_route_profile_failed(&oci_without_memory_limit(&bytes), "oci.memory_bytes");
}

#[test]
fn an_observation_of_an_undeclared_port_fails_the_route_profile_check() {
    let (bytes, _) = valid_bundle();
    assert_route_profile_failed(
        &observation_of_an_undeclared_port(&bytes),
        "declared observation Port",
    );
}

#[test]
fn an_oci_user_the_parser_rejects_fails_the_route_profile_check() {
    let (bytes, _) = valid_bundle();
    assert_route_profile_failed(&oci_with_a_rejected_user(&bytes), "oci_user_unauthorized");
}
