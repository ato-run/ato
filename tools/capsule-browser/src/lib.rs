//! Browser-side inspection of a portable application bundle (.capsule).
//!
//! The module decodes the bundle with ato-portable-bundle, checks the declared
//! Contract and Derivation content addresses, verifies every embedded OCI
//! archive, and runs the bundle-level closure and per-Derivation route-profile
//! validation with ato-portable-validation. No process, filesystem, network or
//! runtime is linked into this crate.

use ato_computation::ContentRef;
use ato_formation::authoring::{
    BOUND_CONTRACT_SCHEMA, BOUND_DERIVATION_SCHEMA, BoundContract, BoundDerivation,
};
use ato_portable_bundle::{
    PORTABLE_APPLICATION_BUNDLE_VERSION, PORTABLE_APPLICATION_BUNDLE_VERSION_V4,
    PortableApplicationBundle, PortableBundleError, PortableBundleObjectKind,
    decode_portable_application_bundle,
};
use ato_portable_validation::{
    PortableApplicationError, oci_archive::verify_oci_archive, validate_bundle_closure,
    validate_selected_derivation,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

mod archive;
mod run_plan;

/// The ABI version mirrored by capsule_abi_version.
pub const ABI_VERSION: u32 = 1;
/// The portable bundle bound. capsule_prepare refuses larger inputs.
pub const MAX_BUNDLE_BYTES: usize = 768 * 1024 * 1024;

/// The structured schema of a static application object. Its surfaces name no
/// logical Port, so the report keeps them empty.
const APPLICATION_SCHEMA: &str = "ato.application/1";

/// One image layer copied from the verified image manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayerDescriptor {
    pub digest: String,
    pub size: u64,
    pub media_type: Option<String>,
}

/// One regular file of a decoded archive. The offset is relative to the start
/// of the archive and addresses the member's content, not its tar header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveMember {
    pub path: String,
    pub offset: u64,
    pub size: u64,
}

/// One verified archive of portability.oci_archives.
#[derive(Debug, Clone)]
pub struct DecodedArchive {
    pub image: String,
    pub platform: String,
    pub manifest_digest: String,
    pub config_digest: String,
    pub layers: Vec<LayerDescriptor>,
    pub members: Vec<ArchiveMember>,
    /// Offset of the archive's bytes in Inspection::archive_memory.
    pub offset: usize,
    /// Length of the archive in bytes.
    pub len: usize,
}

/// One inspection: the report the ABI returns and the archives it describes.
pub struct Inspection {
    /// The report object; capsule_inspect returns its UTF-8 JSON bytes.
    pub report: Value,
    /// The decoded archives in report order.
    pub archives: Vec<DecodedArchive>,
    /// Concatenated decoded archive bytes. Each report tar.ptr is an offset
    /// into this buffer; the wasm glue re-bases it onto module memory.
    pub archive_memory: Vec<u8>,
}

impl Inspection {
    fn new(report: Value, archives: Vec<DecodedArchive>, archive_memory: Vec<u8>) -> Self {
        Self {
            report,
            archives,
            archive_memory,
        }
    }
}

/// Inspect one bundle. Errors are reported in Inspection::report; the call
/// itself never fails and never panics on malformed input.
pub fn inspect(bytes: &[u8]) -> Inspection {
    let bundle_sha256 = format!("sha256:{:x}", Sha256::digest(bytes));
    let mut checks = Checks::default();
    let mut fields = Map::new();

    if let Some(version) = bundle_version(bytes)
        && version != PORTABLE_APPLICATION_BUNDLE_VERSION
        && version != PORTABLE_APPLICATION_BUNDLE_VERSION_V4
    {
        checks.format = CheckStatus::Fail;
        let detail =
            format!("bundle wire version {version} is not a portable application profile (3 or 4)");
        return failed_inspection(
            &bundle_sha256,
            checks,
            fields,
            CheckFailure::new("unsupported_bundle_version", detail),
        );
    }

    let bundle = match decode_portable_application_bundle(bytes) {
        Ok(bundle) => bundle,
        Err(error) => {
            checks.format = CheckStatus::Fail;
            let rejected = CheckFailure::new(format_error_code(&error), error.to_string());
            return failed_inspection(&bundle_sha256, checks, fields, rejected);
        }
    };
    checks.format = CheckStatus::Pass;
    fields.insert("version".to_owned(), json!(bundle.index.version));
    fields.insert("profile".to_owned(), json!(bundle.index.profile));
    fields.insert(
        "portability".to_owned(),
        match bundle.portability.as_ref() {
            Some(portability) => serde_json::to_value(portability.profile).unwrap_or(Value::Null),
            None => Value::Null,
        },
    );
    fields.insert(
        "contract_ref".to_owned(),
        json!(bundle.index.root_contract_ref),
    );
    fields.insert(
        "application_ref".to_owned(),
        json!(bundle.index.application_ref),
    );
    fields.insert(
        "instance_snapshot_ref".to_owned(),
        json!(bundle.index.instance_snapshot_ref),
    );
    fields.insert("application".to_owned(), application_projection(&bundle));

    match contract_check(&bundle) {
        Ok(contract) => {
            checks.contract_ref = CheckStatus::Pass;
            let (observations, other_requirements) = run_plan::requirements(&contract);
            fields.insert("observations".to_owned(), json!(observations));
            fields.insert("other_requirements".to_owned(), json!(other_requirements));
        }
        Err(rejected) => {
            checks.contract_ref = CheckStatus::Fail;
            return failed_inspection(&bundle_sha256, checks, fields, rejected);
        }
    }

    let mut derivations = Vec::with_capacity(bundle.index.derivations.len());
    for reference in &bundle.index.derivations {
        match derivation_check(&bundle, reference) {
            Ok(entry) => derivations.push(entry),
            Err(rejected) => {
                checks.derivation_refs = CheckStatus::Fail;
                return failed_inspection(&bundle_sha256, checks, fields, rejected);
            }
        }
    }
    checks.derivation_refs = CheckStatus::Pass;
    fields.insert("derivations".to_owned(), json!(derivations));

    let mut archives = Vec::new();
    let mut archive_memory = Vec::new();
    if let Some(portability) = bundle.portability.as_ref() {
        for spec in &portability.oci_archives {
            let verified = match verify_oci_archive(spec) {
                Ok(verified) => verified,
                Err(error) => {
                    checks.oci_archives = CheckStatus::Fail;
                    let rejected = CheckFailure::new("oci_archive", format!("{error:#}"));
                    return failed_inspection(&bundle_sha256, checks, fields, rejected);
                }
            };
            let description = match archive::describe(&spec.image, &verified.bytes) {
                Ok(description) => description,
                Err(detail) => {
                    checks.oci_archives = CheckStatus::Fail;
                    let rejected = CheckFailure::new("oci_archive_layout", detail);
                    return failed_inspection(&bundle_sha256, checks, fields, rejected);
                }
            };
            let offset = archive_memory.len();
            let len = verified.bytes.len();
            if archives.is_empty() {
                archive_memory = verified.bytes;
            } else {
                archive_memory.extend_from_slice(&verified.bytes);
            }
            archives.push(DecodedArchive {
                image: spec.image.clone(),
                platform: spec.platform.clone(),
                manifest_digest: description.manifest_digest,
                config_digest: description.config_digest,
                layers: description.layers,
                members: description.members,
                offset,
                len,
            });
        }
    }
    checks.oci_archives = CheckStatus::Pass;

    // The CLI's bundle-level closure check: the reachable object closure, the
    // snapshot binding and the embedded OCI archive graph for every Derivation.
    // It repeats the archive verification the check above already ran; like the
    // CLI, this runs it again rather than special-casing the browser's order.
    if let Err(error) = validate_bundle_closure(&bundle) {
        checks.closure = CheckStatus::Fail;
        let rejected = CheckFailure::new(validation_error_code(&error), error.to_string());
        return failed_inspection(&bundle_sha256, checks, fields, rejected);
    }
    checks.closure = CheckStatus::Pass;

    // The CLI's per-Derivation route-profile check: the declared serving shape
    // of every index.derivations entry, through the same function
    // validate_all_derivations maps over. An entry an earlier check already
    // covered is still validated here, exactly as a Run validates it.
    for reference in &bundle.index.derivations {
        if let Err(error) = validate_selected_derivation(&bundle, reference) {
            checks.route_profile = CheckStatus::Fail;
            let rejected = CheckFailure::new(validation_error_code(&error), error.to_string());
            return failed_inspection(&bundle_sha256, checks, fields, rejected);
        }
    }
    checks.route_profile = CheckStatus::Pass;

    let archive_reports = archives
        .iter()
        .map(|archive| {
            json!({
                "image": archive.image,
                "platform": archive.platform,
                "manifest_digest": archive.manifest_digest,
                "config_digest": archive.config_digest,
                "layers": archive
                    .layers
                    .iter()
                    .map(|layer| json!({
                        "digest": layer.digest,
                        "size": layer.size,
                        "media_type": layer.media_type,
                    }))
                    .collect::<Vec<_>>(),
                "tar": { "ptr": archive.offset, "len": archive.len },
                "members": archive
                    .members
                    .iter()
                    .map(|member| json!({
                        "path": member.path,
                        "offset": member.offset,
                        "size": member.size,
                    }))
                    .collect::<Vec<_>>(),
            })
        })
        .collect::<Vec<_>>();
    fields.insert("oci_archives".to_owned(), json!(archive_reports));

    Inspection::new(
        finish_report(&bundle_sha256, checks, fields, None),
        archives,
        archive_memory,
    )
}

fn failed_inspection(
    bundle_sha256: &str,
    checks: Checks,
    fields: Map<String, Value>,
    failure: CheckFailure,
) -> Inspection {
    let check = checks
        .first_failure()
        .expect("a failed check names the first failure");
    Inspection::new(
        finish_report(
            bundle_sha256,
            checks,
            fields,
            Some(json!({
                "check": check,
                "code": failure.code,
                "detail": failure.detail,
            })),
        ),
        Vec::new(),
        Vec::new(),
    )
}

fn finish_report(
    bundle_sha256: &str,
    checks: Checks,
    fields: Map<String, Value>,
    error: Option<Value>,
) -> Value {
    let mut report = Map::new();
    report.insert("abi".to_owned(), json!(ABI_VERSION));
    report.insert("ok".to_owned(), json!(!checks.has_failure()));
    report.insert("complete".to_owned(), json!(checks.is_complete()));
    report.insert("checks".to_owned(), checks.value());
    report.insert("error".to_owned(), error.unwrap_or(Value::Null));
    report.insert("bundle_sha256".to_owned(), json!(bundle_sha256));
    for (key, value) in fields {
        report.insert(key, value);
    }
    Value::Object(report)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum CheckStatus {
    #[default]
    NotRun,
    Pass,
    Fail,
}

#[derive(Debug, Clone, Copy, Default)]
struct Checks {
    format: CheckStatus,
    contract_ref: CheckStatus,
    derivation_refs: CheckStatus,
    oci_archives: CheckStatus,
    closure: CheckStatus,
    route_profile: CheckStatus,
}

impl Checks {
    fn ordered(&self) -> [(&'static str, CheckStatus); 6] {
        [
            ("format", self.format),
            ("contract_ref", self.contract_ref),
            ("derivation_refs", self.derivation_refs),
            ("oci_archives", self.oci_archives),
            ("closure", self.closure),
            ("route_profile", self.route_profile),
        ]
    }

    fn first_failure(&self) -> Option<&'static str> {
        self.ordered()
            .into_iter()
            .find(|(_, status)| *status == CheckStatus::Fail)
            .map(|(check, _)| check)
    }

    fn has_failure(&self) -> bool {
        self.first_failure().is_some()
    }

    fn is_complete(&self) -> bool {
        !self
            .ordered()
            .into_iter()
            .any(|(_, status)| status == CheckStatus::NotRun)
    }

    fn value(self) -> Value {
        let label = |status: CheckStatus| match status {
            CheckStatus::NotRun => "not_run",
            CheckStatus::Pass => "pass",
            CheckStatus::Fail => "fail",
        };
        let mut checks = Map::new();
        for (check, status) in self.ordered() {
            checks.insert(check.to_owned(), json!(label(status)));
        }
        Value::Object(checks)
    }
}

/// The first failure of one check, as the report records it.
struct CheckFailure {
    code: &'static str,
    detail: String,
}

impl CheckFailure {
    fn new(code: &'static str, detail: impl Into<String>) -> Self {
        Self {
            code,
            detail: detail.into(),
        }
    }
}

#[derive(Deserialize)]
struct VersionEnvelope {
    index: VersionField,
}

#[derive(Deserialize)]
struct VersionField {
    version: u32,
}

fn bundle_version(bytes: &[u8]) -> Option<u32> {
    serde_json::from_slice::<VersionEnvelope>(bytes)
        .ok()
        .map(|envelope| envelope.index.version)
}

fn contract_check(bundle: &PortableApplicationBundle) -> Result<BoundContract, CheckFailure> {
    let reference = ContentRef::parse(bundle.index.root_contract_ref.clone())
        .map_err(|error| CheckFailure::new("invalid_reference", error.to_string()))?;
    let contract: BoundContract = structured_object(bundle, &reference, BOUND_CONTRACT_SCHEMA)
        .map_err(|detail| CheckFailure::new("contract_object", detail))?;
    let actual = contract
        .contract_ref()
        .map_err(|error| CheckFailure::new("contract_ref", error.to_string()))?;
    if actual != bundle.index.root_contract_ref {
        return Err(CheckFailure::new(
            "contract_ref_mismatch",
            format!(
                "root_contract_ref {} is not the canonical Contract {actual}",
                bundle.index.root_contract_ref
            ),
        ));
    }
    Ok(contract)
}

fn derivation_check(
    bundle: &PortableApplicationBundle,
    reference: &str,
) -> Result<Value, CheckFailure> {
    let parsed = ContentRef::parse(reference.to_owned())
        .map_err(|error| CheckFailure::new("invalid_reference", error.to_string()))?;
    let derivation: BoundDerivation =
        structured_object(bundle, &parsed, BOUND_DERIVATION_SCHEMA)
            .map_err(|detail| CheckFailure::new("derivation_object", detail))?;
    let actual = derivation
        .derivation_ref()
        .map_err(|error| CheckFailure::new("derivation_ref", error.to_string()))?;
    if actual != reference {
        return Err(CheckFailure::new(
            "derivation_ref_mismatch",
            format!("derivation {reference} is not the canonical Derivation {actual}"),
        ));
    }
    Ok(run_plan::derivation(reference, &derivation))
}

/// Decode one structured bundle object with its declared schema.
///
/// The same guard ato_portable_application uses, restated here because that
/// helper returns that crate's own error type and cannot move without changing
/// its error variants. Shape and digest checks already ran in the reader; this
/// is typed decoding of an object the bundle declares.
fn structured_object<T: DeserializeOwned>(
    bundle: &PortableApplicationBundle,
    reference: &ContentRef,
    expected_schema: &str,
) -> Result<T, String> {
    let descriptor = bundle
        .descriptor(reference)
        .ok_or_else(|| format!("{reference} is not declared by the bundle"))?;
    if descriptor.kind != PortableBundleObjectKind::Structured {
        return Err(format!("{reference} is not a structured object"));
    }
    if descriptor.schema.as_deref() != Some(expected_schema) {
        return Err(format!(
            "{reference} is not a declared {expected_schema} object"
        ));
    }
    let bytes = bundle
        .payload_bytes(reference)
        .map_err(|error| error.to_string())?;
    serde_json::from_slice(&bytes)
        .map_err(|error| format!("decode {expected_schema} object: {error}"))
}

/// The application projection of the report: the schema, the title when the
/// object declares one, and the surfaces the object declares. A v1 application
/// names no logical Ports, so its surfaces stay empty.
fn application_projection(bundle: &PortableApplicationBundle) -> Value {
    let declared = ContentRef::parse(bundle.index.application_ref.clone())
        .ok()
        .and_then(|reference| {
            bundle
                .descriptor(&reference)
                .map(|descriptor| (reference, descriptor.schema.clone()))
        });
    let Some((reference, declared_schema)) = declared else {
        return json!({ "schema": Value::Null, "surfaces": [] });
    };
    let value = bundle
        .payload_bytes(&reference)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    let Some(value) = value else {
        return json!({ "schema": declared_schema, "surfaces": [] });
    };
    let schema = value
        .get("schema")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or(declared_schema);
    let mut application = Map::new();
    application.insert(
        "schema".to_owned(),
        schema
            .as_deref()
            .map_or(Value::Null, |schema| Value::String(schema.to_owned())),
    );
    if let Some(title) = value.get("title").and_then(Value::as_str) {
        application.insert("title".to_owned(), json!(title));
    }
    let surfaces = if schema.as_deref() == Some(APPLICATION_SCHEMA) {
        Vec::new()
    } else {
        value
            .get("surfaces")
            .and_then(Value::as_array)
            .map(|surfaces| {
                surfaces
                    .iter()
                    .map(|surface| {
                        json!({
                            "id": surface.get("id").and_then(Value::as_str),
                            "port": surface.get("port").and_then(Value::as_str),
                            "path": surface.get("path").and_then(Value::as_str),
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    application.insert("surfaces".to_owned(), json!(surfaces));
    Value::Object(application)
}

/// Stable short codes for the portable validator's error variants. The
/// closure and route-profile checks read the same error type.
fn validation_error_code(error: &PortableApplicationError) -> &'static str {
    match error {
        PortableApplicationError::Bundle(error) => format_error_code(error),
        PortableApplicationError::Io { .. } => "io",
        PortableApplicationError::Json(_) => "json",
        PortableApplicationError::CapsuleToml(_) => "capsule_toml",
        PortableApplicationError::Binding(_) => "binding",
        PortableApplicationError::Profile(_) => "profile",
        PortableApplicationError::Transformation { .. } => "transformation",
    }
}

/// Stable short codes for the portable reader's error variants.
fn format_error_code(error: &PortableBundleError) -> &'static str {
    match error {
        PortableBundleError::Json(_) => "json",
        PortableBundleError::BundleTooLarge { .. } => "bundle_too_large",
        PortableBundleError::TooManyObjects(_) => "too_many_objects",
        PortableBundleError::UnsupportedVersion(_) => "unsupported_version",
        PortableBundleError::UnsupportedProfile(_) => "unsupported_profile",
        PortableBundleError::NonCanonical => "non_canonical",
        PortableBundleError::InvalidReference { .. } => "invalid_reference",
        PortableBundleError::NonSha256Reference(_) => "non_sha256_reference",
        PortableBundleError::NonCanonicalOrder => "non_canonical_order",
        PortableBundleError::DuplicateObject(_) => "duplicate_object",
        PortableBundleError::DescriptorMismatch(_) => "descriptor_mismatch",
        PortableBundleError::InvalidExternalObject(_) => "invalid_external_object",
        PortableBundleError::OfflineExternalObject(_) => "offline_external_object",
        PortableBundleError::OversizedObject { .. } => "oversized_object",
        PortableBundleError::DecodedContentTooLarge { .. } => "decoded_content_too_large",
        PortableBundleError::ObjectDigestMismatch(_) => "object_digest_mismatch",
        PortableBundleError::StructuredObjectNonCanonical(_) => "structured_object_non_canonical",
        PortableBundleError::StructuredSchemaMismatch { .. } => "structured_schema_mismatch",
        PortableBundleError::InvalidObjectKind(_) => "invalid_object_kind",
        PortableBundleError::MissingDerivation => "missing_derivation",
        PortableBundleError::DuplicateRoot(_) => "duplicate_root",
        PortableBundleError::IncompleteClosure(_) => "incomplete_closure",
        PortableBundleError::UnreachableObject(_) => "unreachable_object",
        PortableBundleError::MissingExtractor(_) => "missing_extractor",
        PortableBundleError::DuplicateSchema(_) => "duplicate_schema",
        PortableBundleError::UnsupportedSignature => "unsupported_signature",
        PortableBundleError::ReferenceExtraction { .. } => "reference_extraction",
    }
}

// Each JS call creates a fresh instance. Buffers remain Rust-owned for the
// lifetime of that instance: the host writes the prepared input range and reads
// the returned report and archive ranges without any Rust reference spanning
// the write.
#[cfg(target_arch = "wasm32")]
mod abi {
    use std::cell::RefCell;

    thread_local! {
        static INPUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
        static REPORT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
        static ARCHIVE: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn capsule_abi_version() -> u32 {
        super::ABI_VERSION
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn capsule_prepare(length: usize) -> usize {
        // Drop the previous input, report and archives: no pointer from an
        // earlier call stays readable after this one.
        INPUT.with(|input| input.borrow_mut().clear());
        REPORT.with(|report| report.borrow_mut().clear());
        ARCHIVE.with(|archive| archive.borrow_mut().clear());
        if length == 0 || length > super::MAX_BUNDLE_BYTES {
            return 0;
        }
        INPUT.with(|input| {
            let mut input = input.borrow_mut();
            input.resize(length, 0);
            input.as_mut_ptr() as usize
        })
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn capsule_inspect() -> u64 {
        let inspection = INPUT.with(|input| super::inspect(&input.borrow()));
        let super::Inspection {
            mut report,
            archive_memory,
            ..
        } = inspection;
        let base = ARCHIVE.with(|archive| {
            let mut archive = archive.borrow_mut();
            *archive = archive_memory;
            archive.as_ptr() as u64
        });
        rebase_archives(&mut report, base);
        let Ok(bytes) = serde_json::to_vec(&report) else {
            return 0;
        };
        REPORT.with(|output| {
            let mut output = output.borrow_mut();
            *output = bytes;
            ((output.len() as u64) << 32) | output.as_ptr() as u64
        })
    }

    /// The report records native offsets into the archive buffer; the ABI
    /// reports absolute offsets into memory.buffer.
    fn rebase_archives(report: &mut serde_json::Value, base: u64) {
        let Some(archives) = report
            .get_mut("oci_archives")
            .and_then(serde_json::Value::as_array_mut)
        else {
            return;
        };
        for archive in archives {
            let Some(pointer) = archive
                .get("tar")
                .and_then(|tar| tar.get("ptr"))
                .and_then(serde_json::Value::as_u64)
            else {
                continue;
            };
            if let Some(ptr) = archive.get_mut("tar").and_then(|tar| tar.get_mut("ptr")) {
                *ptr = serde_json::json!(base.saturating_add(pointer));
            }
        }
    }
}
