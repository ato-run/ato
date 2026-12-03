//! `capsule.toml` → `AuthoringDraft`. One of two frontends; the other is a
//! Preset.
//!
//! ## What this file is for
//!
//! `capsule.toml` is an authoring format for a **Contract** — the observable
//! conditions that decide what counts as the same resumable point — and a
//! **Derivation** that proposes one way to reach it. It is not a software
//! manifest, not a build description, not a lockfile, and not the Capsule's
//! identity bytes. It is a route proposal plus, when a new Capsule is being
//! formed, the identity that route is trying to satisfy.
//!
//! ## Grammar ownership
//!
//! This parser owns exactly one document type: `schema = "ato.capsule/1"`.
//!
//! The legacy store Unified Manifest — `schema_version = "1"`, with its
//! `build` / `run` / `outputs` / `surface` tables — is a different grammar with
//! a different owner, and is never fed to this parser. Deciding by shape rather
//! than by declared schema is what produced the last regression: a store
//! manifest that happened to sit in a folder was read as though it described a
//! route, and refused a build that had worked.
//!
//! A document that declares neither schema is refused by name. It is never
//! quietly handed to a Preset — an author who supplied a route and a contract
//! must not have them silently replaced by a guess.
//!
//! ## Strict, and strict all the way down
//!
//! Unknown fields are refused at every level, not only the top. A key nobody
//! reads is a decision the author believes they made.

use std::collections::BTreeMap;

use toml::Value;

use crate::authoring::{
    AuthoringDraft, AuthoringError, AuthoringProvenance, BROWSER_PROTOCOL,
    BROWSER_SCENARIO_CONTRACT_VERIFIER, BrowserScenarioRequirement, ContractDraft,
    ContractIdentity, DerivationDraft, EffectClass, HTTP_PROTOCOL, HttpRequirement, InputDraft,
    InputIdentityRequirement, ObservationDraft, Observed, PROCESS_PROTOCOL, PlatformDraft,
    PortDraft, RequirementDraft, RuntimeDraft, SCENARIO_CONTRACT_VERIFIER,
    STATE_FILESYSTEM_PROTOCOL, ScenarioRequirement, StateAccess, StateDraft, StateSaveDeclaration,
    StepDraft, StepNetwork, TLS_CONTRACT_VERIFIER, TlsRequirement, TlsStart, WORKSPACE_PROTOCOL,
    malformed, validate_tls_server_name,
};
use crate::native_surface::{
    NativePresentation, NativeProbeOperation, NativeSurfaceAdapter, PIXEL_PORT_PROTOCOL,
    TERMINAL_PORT_PROTOCOL, terminal_size_in_bounds,
};

/// The file an author writes, at the root of the source they upload.
pub const CAPSULE_FILE_NAME: &str = "capsule.toml";

/// This parser's document type.
pub const CAPSULE_SCHEMA_V1: &str = "ato.capsule/1";

/// The legacy store manifest's discriminator. Recognised here ONLY so it can be
/// handed back to its own owner by name instead of being misread.
pub const LEGACY_STORE_SCHEMA_KEY: &str = "schema_version";

/// The contract verifiers an author may name, spelled as the `use` key.
const USE_HTTP_CONTRACT: &str = "ato.contract.http@1";
const USE_WORKSPACE_CONTRACT: &str = "ato.contract.workspace@1";
const USE_SCENARIO_CONTRACT: &str = SCENARIO_CONTRACT_VERIFIER;
const USE_BROWSER_SCENARIO_CONTRACT: &str = BROWSER_SCENARIO_CONTRACT_VERIFIER;
const USE_TLS_CONTRACT: &str = TLS_CONTRACT_VERIFIER;

/// The only address a workload may bind for anything outside to reach it.
const REQUIRED_BIND: &str = "0.0.0.0";

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CapsuleTomlError {
    #[error("capsule.toml is not valid TOML: {detail}")]
    Syntax { detail: String },
    #[error("capsule.toml declares no `schema`; this build reads {CAPSULE_SCHEMA_V1} documents")]
    NoSchema,
    #[error(
        "capsule.toml declares schema {found:?}, which this build does not read; \
         it reads {CAPSULE_SCHEMA_V1}"
    )]
    UnsupportedSchema { found: String },
    /// The legacy store manifest, recognised and declined rather than misread.
    #[error(
        "capsule.toml is a store submission manifest (schema_version), which is a \
         different grammar with a different owner and is not a Capsule route"
    )]
    LegacyStoreManifest,
    #[error("{0}")]
    Authoring(#[from] AuthoringError),
}

impl CapsuleTomlError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Syntax { .. } => "capsule_toml_syntax",
            Self::NoSchema | Self::UnsupportedSchema { .. } => "unsupported_capsule_schema",
            Self::LegacyStoreManifest => "legacy_store_manifest",
            Self::Authoring(error) => error.code(),
        }
    }
}

/// Which grammar a `capsule.toml` belongs to, decided by what it declares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapsuleDocumentKind {
    /// `schema = "ato.capsule/1"` — this parser's.
    CapsuleV1,
    /// `schema_version = "1"` — the store submission manifest's.
    LegacyStoreManifest,
    /// Neither. Refused; never guessed at.
    Unknown,
}

/// Read the discriminator, and nothing else.
///
/// Separated from parsing so a caller that only routes documents — the control
/// plane does — never has to load this grammar to know a document is not its.
pub fn classify(text: &str) -> Result<CapsuleDocumentKind, CapsuleTomlError> {
    let parsed: Value = text.parse().map_err(|error| CapsuleTomlError::Syntax {
        detail: format!("{error}"),
    })?;
    let Some(table) = parsed.as_table() else {
        return Ok(CapsuleDocumentKind::Unknown);
    };
    if let Some(schema) = table.get("schema").and_then(Value::as_str) {
        return Ok(if schema == CAPSULE_SCHEMA_V1 {
            CapsuleDocumentKind::CapsuleV1
        } else {
            CapsuleDocumentKind::Unknown
        });
    }
    if table.contains_key(LEGACY_STORE_SCHEMA_KEY) {
        return Ok(CapsuleDocumentKind::LegacyStoreManifest);
    }
    Ok(CapsuleDocumentKind::Unknown)
}

/// The `schema` a document declares, parsed but not interpreted.
///
/// Routing only: the control plane and the Formation worker must decide which
/// frontend owns a document before loading either grammar. This reads the
/// discriminator and nothing else, so a document claiming a grammar this build
/// does not read is routed (and refused) by name rather than by a parse error
/// from the wrong parser.
pub fn declared_schema(text: &str) -> Result<Option<String>, CapsuleTomlError> {
    let parsed: Value = text.parse().map_err(|error| CapsuleTomlError::Syntax {
        detail: format!("{error}"),
    })?;
    Ok(parsed
        .as_table()
        .and_then(|table| table.get("schema"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned))
}

/// Read the file at a source root, if there is one.
///
/// `Ok(None)` means the author wrote no `capsule.toml`, which is the ordinary
/// case and the only case a Preset may synthesize for. It never means "there
/// was one and it did not parse".
pub fn read_capsule_toml(
    source_root: &std::path::Path,
) -> Result<Option<String>, CapsuleTomlError> {
    match std::fs::read_to_string(source_root.join(CAPSULE_FILE_NAME)) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(CapsuleTomlError::Syntax {
            detail: format!("cannot read {CAPSULE_FILE_NAME}: {error}"),
        }),
    }
}

/// Strict-parse an `ato.capsule/1` document into a draft.
pub fn parse_capsule_toml(text: &str) -> Result<AuthoringDraft, CapsuleTomlError> {
    match classify(text)? {
        CapsuleDocumentKind::CapsuleV1 => {}
        CapsuleDocumentKind::LegacyStoreManifest => {
            return Err(CapsuleTomlError::LegacyStoreManifest);
        }
        CapsuleDocumentKind::Unknown => {
            let parsed: Value = text.parse().map_err(|error| CapsuleTomlError::Syntax {
                detail: format!("{error}"),
            })?;
            return Err(match parsed.get("schema").and_then(Value::as_str) {
                Some(found) => CapsuleTomlError::UnsupportedSchema {
                    found: found.to_owned(),
                },
                None => CapsuleTomlError::NoSchema,
            });
        }
    }

    let parsed: Value = text.parse().map_err(|error| CapsuleTomlError::Syntax {
        detail: format!("{error}"),
    })?;
    let table = parsed.as_table().expect("classify accepted a table");

    let mut derivation = DerivationDraft::default();
    let mut contract = ContractDraft::default();
    // Read before the key loop: an `ato.pty@1` Port is only meaningful beside
    // a declared native Surface, and TOML does not promise key order.
    let native_declared = table
        .get("derive")
        .and_then(Value::as_table)
        .is_some_and(|derive| derive.contains_key("native_surface"));
    let native_pixel_port = table
        .get("derive")
        .and_then(Value::as_table)
        .and_then(|derive| derive.get("native_surface"))
        .and_then(Value::as_table)
        .filter(|native| native.get("kind").and_then(Value::as_str) == Some("pixel_stream"))
        .and_then(|native| native.get("port"))
        .and_then(Value::as_str);

    for (key, value) in table {
        match key.as_str() {
            "schema" => {}
            "input" => derivation.inputs = read_inputs(value)?,
            "runtime" => derivation.runtimes = read_runtimes(value)?,
            "derive" => {
                let (steps, native_surface) = read_derive(value)?;
                derivation.steps = steps;
                derivation.native_surface = native_surface;
            }
            "port" => derivation.ports = read_ports(value, native_declared, native_pixel_port)?,
            "state" => derivation.state = read_state(value)?,
            "contract" => {
                let (identity, requirements) = read_contract(value)?;
                contract.identity = identity;
                contract.requirements = requirements;
            }
            "effects" => derivation.effects = read_effects(value)?,
            "runtime_port_operations" => {
                derivation.runtime_port_operations = value
                    .clone()
                    .try_into()
                    .map_err(|e| malformed("runtime_port_operations", format!("{e}")))?;
            }
            "variable_bindings" => {
                derivation.variable_bindings = value
                    .clone()
                    .try_into()
                    .map_err(|e| malformed("variable_bindings", format!("{e}")))?;
                crate::variables::validate(&derivation.variable_bindings)
                    .map_err(|e| malformed("variable_bindings", e))?;
            }
            "requirements" => {
                derivation.requirements = value
                    .clone()
                    .try_into()
                    .map_err(|e| malformed("requirements", format!("{e}")))?;
            }
            "source_oci" => {
                let recipe: crate::source_oci_plan::SourceOciRecipe = value
                    .clone()
                    .try_into()
                    .map_err(|e| malformed("source_oci", format!("{e}")))?;
                recipe.validate().map_err(|e| malformed("source_oci", e))?;
                derivation.source_oci = Some(recipe);
            }
            "platform" => derivation.platforms = read_platforms(value)?,
            other => {
                return Err(malformed(
                    other,
                    "this build reads schema, input, runtime, platform, derive, port, state, \
                     contract and effects",
                )
                .into());
            }
        }
    }

    Ok(AuthoringDraft {
        contract,
        derivation,
        provenance: AuthoringProvenance::Authored,
    })
}

/// Lossless rendering for already representable authoring. It deliberately
/// rejects internal-only preset fields rather than dropping execution behavior.
pub fn render_capsule_toml(draft: &AuthoringDraft) -> Result<String, CapsuleTomlError> {
    use serde_json::{Value as Json, json};
    let d = &draft.derivation;
    if d.workspace_build.is_some()
        || d.workspace_compiler.is_some()
        || d.ports.iter().any(|p| p.client_address_transport.is_some())
    {
        return Err(malformed(
            "derivation",
            "internal preset fields are not representable by this authoring grammar",
        )
        .into());
    }
    let observed = |v: &Observed<String>| match v {
        Observed::Capture => "capture".to_owned(),
        Observed::Stated(v) => v.clone(),
    };
    let requirements: Vec<_>=draft.contract.requirements.iter().map(|r|match &r.requirement {
        RequirementDraft::Http(h)=>json!({"id":r.id,"use":USE_HTTP_CONTRACT,"port":h.port,"method":h.method,"path":h.path,"expect":{"status":h.status,"body_digest":h.body_digest.as_ref().map(&observed)}}),
        RequirementDraft::InputIdentity(i)=>json!({"id":r.id,"use":USE_WORKSPACE_CONTRACT,"input":i.input,"expect":{"digest":observed(&i.digest)}}),
        RequirementDraft::Scenario(s)=>json!({"id":r.id,"use":USE_SCENARIO_CONTRACT,"port":s.port,"scenario":observed(&s.scenario)}),
        RequirementDraft::BrowserScenario(s)=>json!({"id":r.id,"use":USE_BROWSER_SCENARIO_CONTRACT,"port":s.port,"scenario":observed(&s.scenario)}),
        RequirementDraft::Tls(t)=>json!({"id":r.id,"use":USE_TLS_CONTRACT,"port":t.port,"server_name":t.server_name,"start":t.start.as_str()})
    }).collect();
    let mut contract_doc = json!({"require":requirements});
    // Only an explicit identity is written. A document that never stated one
    // must render exactly as it did before this key existed.
    if draft.contract.identity.is_explicit() {
        contract_doc["identity"] = json!(draft.contract.identity.as_str());
    }
    let mut doc = json!({"schema":CAPSULE_SCHEMA_V1,
        "input":d.inputs.iter().map(|i|json!({"id":i.id,"use":i.protocol,"path":i.path})).collect::<Vec<_>>(),
        "runtime":d.runtimes.iter().map(|r|json!({"name":r.name,"version":r.version})).collect::<Vec<_>>(),
        "derive":{"step":d.steps.iter().map(|t|{
            let mut value=json!({"id":t.id,"use":t.protocol,"op":t.op,"cwd":t.cwd,"env":t.env,"source":t.source,"root":t.root,"entry":t.entry,"spa_fallback":t.spa_fallback});
            if t.protocol == PROCESS_PROTOCOL || !t.argv.is_empty() {value["argv"]=json!(t.argv);}
            if !t.network.is_denied() {value["network"]=json!(t.network);}
            value
        }).collect::<Vec<_>>()},
        "port":d.ports.iter().map(|p|json!({"id":p.id,"use":p.protocol,"from":p.from,"guest_port":p.guest_port})).collect::<Vec<_>>(),
        "state":d.state.iter().map(|s|{
            let mut value=json!({"id":s.id,"use":s.protocol,"mount":s.mount,"access":s.access});
            // A slot that declares no save format renders exactly as it did
            // before this table existed.
            if let Some(save) = &s.save {
                let mut declaration = json!({"format":save.format,"version":save.version});
                if !save.compatible_versions.is_empty() {
                    declaration["compatible_versions"] = json!(save.compatible_versions);
                }
                value["save"] = declaration;
            }
            value
        }).collect::<Vec<_>>(),
        "platform":d.platforms,"effects":{"default":d.effects},"requirements":d.requirements,"source_oci":d.source_oci,
        "contract":contract_doc});
    if !d.runtime_port_operations.is_empty() {
        doc["runtime_port_operations"] = json!(d.runtime_port_operations);
    }
    if !d.variable_bindings.is_empty() {
        doc["variable_bindings"] = json!(d.variable_bindings);
    }
    if let Some(native) = &d.native_surface {
        doc["derive"]["native_surface"] = render_native_surface(native)?;
    }
    fn omit_nulls(value: &mut Json) {
        match value {
            Json::Object(o) => {
                o.retain(|_, v| !v.is_null());
                for v in o.values_mut() {
                    omit_nulls(v);
                }
            }
            Json::Array(a) => {
                for v in a {
                    omit_nulls(v);
                }
            }
            _ => {}
        }
    }
    omit_nulls(&mut doc);
    let value = Value::try_from(doc).map_err(|e| CapsuleTomlError::Syntax {
        detail: e.to_string(),
    })?;
    let text = toml::to_string(&value).map_err(|e| CapsuleTomlError::Syntax {
        detail: e.to_string(),
    })?;
    let restored = parse_capsule_toml(&text)?;
    if restored.contract != draft.contract || restored.derivation != draft.derivation {
        return Err(malformed("derivation", "authoring render was not lossless").into());
    }
    Ok(text)
}

/// Reverse of [`read_native_surface`] for the shape this grammar authored.
/// Anything richer is refused rather than silently dropped.
fn render_native_surface(
    native: &NativeSurfaceAdapter,
) -> Result<serde_json::Value, CapsuleTomlError> {
    if let NativePresentation::PixelStream {
        port,
        width,
        height,
    } = &native.surface
    {
        let [
            NativeProbeOperation::PixelKeyFrame {
                path,
                keysyms,
                max_frame_bytes,
                timeout_ms,
                settle_ms,
            },
        ] = native.operations.as_slice()
        else {
            return Err(malformed(
                "derive.native_surface",
                "this grammar represents exactly one pixel_key_frame operation",
            )
            .into());
        };
        let mut table = serde_json::json!({
            "kind": native.surface.kind(), "profile": native.surface.profile(),
            "width": width, "height": height, "port": port,
            "probe_port": native.probe_port.clone(), "probe_path": path,
            "probe_keysyms": keysyms, "probe_max_frame_bytes": max_frame_bytes,
            "probe_timeout_ms": timeout_ms,
        });
        if *settle_ms != 0 {
            table["probe_settle_ms"] = (*settle_ms).into();
        }
        return Ok(table);
    }
    let NativePresentation::Terminal { port, cols, rows } = &native.surface else {
        return Err(malformed(
            "derive.native_surface",
            "only a Terminal Surface is representable by this authoring grammar",
        )
        .into());
    };
    let [
        NativeProbeOperation::TerminalExchange {
            path,
            input,
            output_delimiter,
            max_output_bytes,
            timeout_ms,
            ready_output,
        },
    ] = native.operations.as_slice()
    else {
        return Err(malformed(
            "derive.native_surface",
            "this grammar represents exactly one terminal_exchange operation",
        )
        .into());
    };
    let text = |field: &str, bytes: &[u8]| -> Result<String, CapsuleTomlError> {
        std::str::from_utf8(bytes).map(str::to_owned).map_err(|_| {
            CapsuleTomlError::from(malformed(
                format!("derive.native_surface.{field}"),
                "is not UTF-8",
            ))
        })
    };
    let mut table = serde_json::json!({
        "kind": native.surface.kind(),
        "profile": native.surface.profile(),
        "cols": cols,
        "rows": rows,
        "port": port,
        "probe_port": native.probe_port.clone(),
        "probe_path": path,
        "probe_input": text("probe_input", input)?,
        "probe_output_delimiter": text("probe_output_delimiter", output_delimiter)?,
        "probe_max_output_bytes": max_output_bytes,
        "probe_timeout_ms": timeout_ms,
    });
    if !ready_output.is_empty() {
        table["probe_ready_output"] = text("probe_ready_output", ready_output)?.into();
    }
    Ok(table)
}

// ─────────────────────────────────────────────────────────────────── the tables

fn array_of_tables<'a>(
    value: &'a Value,
    what: &str,
) -> Result<Vec<&'a toml::map::Map<String, Value>>, AuthoringError> {
    let items = value
        .as_array()
        .ok_or_else(|| malformed(what, format!("expected [[{what}]] entries")))?;
    items
        .iter()
        .map(|item| {
            item.as_table()
                .ok_or_else(|| malformed(what, "expected a table"))
        })
        .collect()
}

fn required_str(
    table: &toml::map::Map<String, Value>,
    field: &str,
    what: &str,
) -> Result<String, AuthoringError> {
    table
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| malformed(format!("{what}.{field}"), "is required"))
}

/// An optional string field: absent is `None`, present-but-not-a-string is
/// malformed. Never coerced to a default — a declared value of the wrong type
/// is a statement nobody can read, not an omission.
fn optional_str<'a>(
    table: &'a toml::map::Map<String, Value>,
    field: &str,
    what: &str,
) -> Result<Option<&'a str>, AuthoringError> {
    match table.get(field) {
        None => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.as_str())),
        Some(_) => Err(malformed(format!("{what}.{field}"), "expected a string")),
    }
}

/// [`optional_str`] for a boolean field.
fn optional_bool(
    table: &toml::map::Map<String, Value>,
    field: &str,
    what: &str,
) -> Result<Option<bool>, AuthoringError> {
    match table.get(field) {
        None => Ok(None),
        Some(Value::Boolean(value)) => Ok(Some(*value)),
        Some(_) => Err(malformed(
            format!("{what}.{field}"),
            "expected true or false",
        )),
    }
}

/// Refuse a key nobody reads.
fn only(
    table: &toml::map::Map<String, Value>,
    what: &str,
    allowed: &[&str],
) -> Result<(), AuthoringError> {
    for key in table.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(malformed(
                format!("{what}.{key}"),
                format!("is not read here; this table takes {}", allowed.join(", ")),
            ));
        }
    }
    Ok(())
}

fn read_inputs(value: &Value) -> Result<Vec<InputDraft>, AuthoringError> {
    array_of_tables(value, "input")?
        .into_iter()
        .map(|table| {
            only(table, "input", &["id", "use", "path"])?;
            let id = required_str(table, "id", "input")?;
            let protocol = required_str(table, "use", "input")?;
            if protocol != WORKSPACE_PROTOCOL {
                return Err(malformed(
                    format!("input.{id}.use"),
                    format!("{protocol:?} is not a protocol this build resolves; use {WORKSPACE_PROTOCOL}"),
                ));
            }
            let path = optional_str(table, "path", &format!("input.{id}"))?
                .unwrap_or(".")
                .to_owned();
            Ok(InputDraft { id, protocol, path })
        })
        .collect()
}

fn read_runtimes(value: &Value) -> Result<Vec<RuntimeDraft>, AuthoringError> {
    array_of_tables(value, "runtime")?
        .into_iter()
        .map(|table| {
            only(table, "runtime", &["name", "version"])?;
            Ok(RuntimeDraft {
                name: required_str(table, "name", "runtime")?,
                version: required_str(table, "version", "runtime")?,
            })
        })
        .collect()
}

/// `[[platform]] os = "linux" arch = "x86_64"`: where this route can run.
fn read_platforms(value: &Value) -> Result<Vec<PlatformDraft>, AuthoringError> {
    array_of_tables(value, "platform")?
        .into_iter()
        .map(|table| {
            only(table, "platform", &["os", "arch"])?;
            let os = required_str(table, "os", "platform")?;
            let arch = required_str(table, "arch", "platform")?;
            if !matches!(os.as_str(), "linux" | "macos" | "windows") {
                return Err(malformed(
                    "platform.os",
                    format!("{os:?} is not linux, macos or windows"),
                ));
            }
            if !matches!(arch.as_str(), "x86_64" | "aarch64") {
                return Err(malformed(
                    "platform.arch",
                    format!("{arch:?} is not x86_64 or aarch64"),
                ));
            }
            Ok(PlatformDraft { os, arch })
        })
        .collect()
}

/// `[derive.native_surface]`: one bounded Terminal or Pixel Adapter.
///
/// The wire type is deliberately richer (several probe operations), but
/// a key that promised what this frontend cannot render would be a decision the
/// author only believed they made.
fn read_native_surface(
    table: &toml::map::Map<String, Value>,
) -> Result<NativeSurfaceAdapter, AuthoringError> {
    const WHAT: &str = "derive.native_surface";
    if required_str(table, "kind", WHAT)? == "pixel_stream" {
        return read_pixel_surface(table);
    }
    only(
        table,
        WHAT,
        &[
            "kind",
            "profile",
            "cols",
            "rows",
            "port",
            "probe_port",
            "probe_path",
            "probe_input",
            "probe_output_delimiter",
            "probe_max_output_bytes",
            "probe_timeout_ms",
            "probe_ready_output",
        ],
    )?;
    let integer = |field: &str| -> Result<i64, AuthoringError> {
        table
            .get(field)
            .and_then(Value::as_integer)
            .ok_or_else(|| malformed(format!("{WHAT}.{field}"), "expected an integer"))
    };
    let geometry = || {
        malformed(
            WHAT,
            "terminal geometry must be 2..=500 columns and 2..=200 rows",
        )
    };
    let (Ok(cols), Ok(rows)) = (
        u16::try_from(integer("cols")?),
        u16::try_from(integer("rows")?),
    ) else {
        return Err(geometry());
    };
    if !terminal_size_in_bounds(cols, rows) {
        return Err(geometry());
    }

    let surface = NativePresentation::Terminal {
        port: required_str(table, "port", WHAT)?,
        cols,
        rows,
    };
    let kind = required_str(table, "kind", WHAT)?;
    if kind != surface.kind() {
        return Err(malformed(
            format!("{WHAT}.kind"),
            format!(
                "this build authors the {:?} Surface only; {kind:?} has no table here",
                surface.kind()
            ),
        ));
    }
    let profile = required_str(table, "profile", WHAT)?;
    if profile != surface.profile() {
        return Err(malformed(
            format!("{WHAT}.profile"),
            format!("a {:?} Surface is {:?}", surface.kind(), surface.profile()),
        ));
    }
    let max_output_bytes = u32::try_from(integer("probe_max_output_bytes")?).map_err(|_| {
        malformed(
            format!("{WHAT}.probe_max_output_bytes"),
            "expected a positive byte bound",
        )
    })?;
    let timeout_ms = u64::try_from(integer("probe_timeout_ms")?).map_err(|_| {
        malformed(
            format!("{WHAT}.probe_timeout_ms"),
            "expected a millisecond bound",
        )
    })?;
    let adapter = NativeSurfaceAdapter {
        surface,
        probe_port: Some(required_str(table, "probe_port", WHAT)?),
        operations: vec![NativeProbeOperation::TerminalExchange {
            path: required_str(table, "probe_path", WHAT)?,
            input: required_str(table, "probe_input", WHAT)?.into_bytes(),
            output_delimiter: required_str(table, "probe_output_delimiter", WHAT)?.into_bytes(),
            max_output_bytes,
            timeout_ms,
            ready_output: match table.get("probe_ready_output") {
                None => Vec::new(),
                Some(_) => required_str(table, "probe_ready_output", WHAT)?.into_bytes(),
            },
        }],
    };
    adapter
        .validate_catalog()
        .map_err(|error| malformed(WHAT, error))?;
    Ok(adapter)
}

fn read_pixel_surface(
    table: &toml::map::Map<String, Value>,
) -> Result<NativeSurfaceAdapter, AuthoringError> {
    const WHAT: &str = "derive.native_surface";
    only(
        table,
        WHAT,
        &[
            "kind",
            "profile",
            "width",
            "height",
            "port",
            "probe_port",
            "probe_path",
            "probe_keysyms",
            "probe_max_frame_bytes",
            "probe_timeout_ms",
            "probe_settle_ms",
        ],
    )?;
    let integer = |field: &str| {
        table
            .get(field)
            .and_then(Value::as_integer)
            .ok_or_else(|| malformed(format!("{WHAT}.{field}"), "expected an integer"))
    };
    let width =
        u16::try_from(integer("width")?).map_err(|_| malformed(WHAT, "invalid pixel width"))?;
    let height =
        u16::try_from(integer("height")?).map_err(|_| malformed(WHAT, "invalid pixel height"))?;
    let surface = NativePresentation::PixelStream {
        port: required_str(table, "port", WHAT)?,
        width,
        height,
    };
    if required_str(table, "profile", WHAT)? != surface.profile() {
        return Err(malformed(
            format!("{WHAT}.profile"),
            "invalid pixel Surface profile",
        ));
    }
    let keysyms = table
        .get("probe_keysyms")
        .and_then(Value::as_array)
        .ok_or_else(|| malformed(format!("{WHAT}.probe_keysyms"), "expected an integer array"))?
        .iter()
        .map(|value| {
            value
                .as_integer()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| {
                    malformed(
                        format!("{WHAT}.probe_keysyms"),
                        "expected unsigned integers",
                    )
                })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let max_frame_bytes = u32::try_from(integer("probe_max_frame_bytes")?)
        .map_err(|_| malformed(WHAT, "invalid frame bound"))?;
    let timeout_ms = u64::try_from(integer("probe_timeout_ms")?)
        .map_err(|_| malformed(WHAT, "invalid timeout"))?;
    let settle_ms = match table.get("probe_settle_ms") {
        None => 0,
        Some(_) => u64::try_from(integer("probe_settle_ms")?)
            .map_err(|_| malformed(WHAT, "invalid settle time"))?,
    };
    let adapter = NativeSurfaceAdapter {
        surface,
        probe_port: Some(required_str(table, "probe_port", WHAT)?),
        operations: vec![NativeProbeOperation::PixelKeyFrame {
            path: required_str(table, "probe_path", WHAT)?,
            keysyms,
            max_frame_bytes,
            timeout_ms,
            settle_ms,
        }],
    };
    adapter
        .validate_catalog()
        .map_err(|error| malformed(WHAT, error))?;
    Ok(adapter)
}

fn read_derive(
    value: &Value,
) -> Result<(Vec<StepDraft>, Option<NativeSurfaceAdapter>), AuthoringError> {
    let table = value
        .as_table()
        .ok_or_else(|| malformed("derive", "expected [[derive.step]] entries"))?;
    only(table, "derive", &["step", "native_surface"])?;
    let native_surface = match table.get("native_surface") {
        None => None,
        Some(Value::Table(native)) => Some(read_native_surface(native)?),
        Some(_) => {
            return Err(malformed(
                "derive.native_surface",
                "expected a [derive.native_surface] table",
            ));
        }
    };
    let native = native_surface.is_some();
    let steps = table
        .get("step")
        .ok_or_else(|| malformed("derive", "declares no [[derive.step]]"))?;

    let steps = array_of_tables(steps, "derive.step")?
        .into_iter()
        .map(|step| {
            only(
                step,
                "derive.step",
                &[
                    "id",
                    "use",
                    "op",
                    "argv",
                    "cwd",
                    "env",
                    "source",
                    "root",
                    "entry",
                    "spa_fallback",
                    "network",
                ],
            )?;
            let id = required_str(step, "id", "derive.step")?;
            let protocol = required_str(step, "use", "derive.step")?;
            let op = required_str(step, "op", "derive.step")?;
            let what = format!("derive.step.{id}");

            let argv = match step.get("argv") {
                None => Vec::new(),
                Some(Value::Array(items)) => items
                    .iter()
                    .map(|item| {
                        item.as_str().map(str::to_owned).ok_or_else(|| {
                            malformed(format!("{what}.argv"), "every element must be a string")
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()?,
                Some(_) => {
                    return Err(malformed(
                        format!("{what}.argv"),
                        "expected an array of strings — a launch is argv, never a command line \
                         somebody's shell has to interpret",
                    ));
                }
            };

            let mut env = BTreeMap::new();
            if let Some(declared) = step.get("env") {
                let declared = declared
                    .as_table()
                    .ok_or_else(|| malformed(format!("{what}.env"), "expected a table"))?;
                for (name, item) in declared {
                    let text = item.as_str().ok_or_else(|| {
                        malformed(format!("{what}.env.{name}"), "expected a string")
                    })?;
                    env.insert(name.clone(), text.to_owned());
                }
            }

            // What network a preparation step needs. Only `exec` states one:
            // a serving step's network is the Run's business, not the build's,
            // and v0 has no rule for it — so it is refused rather than ignored.
            let network = match step.get("network") {
                None => StepNetwork::Denied,
                Some(_) if !(protocol == PROCESS_PROTOCOL && op == "exec") => {
                    return Err(malformed(
                        format!("{what}.network"),
                        format!("only a {PROCESS_PROTOCOL} `exec` step declares a network"),
                    ));
                }
                Some(Value::String(value)) if value == "denied" => StepNetwork::Denied,
                Some(Value::String(value)) if value == "scoped-dependencies" => {
                    StepNetwork::ScopedDependencies
                }
                Some(Value::String(value)) if value == "scoped-build" => StepNetwork::ScopedBuild,
                Some(Value::String(value)) if value == "scoped-runtime" => {
                    StepNetwork::ScopedRuntime
                }
                Some(Value::String(value)) if value == "dependency-resolution" => {
                    StepNetwork::DependencyResolution
                }
                Some(_) => {
                    return Err(malformed(
                        format!("{what}.network"),
                        "expected \"denied\" or \"dependency-resolution\"",
                    ));
                }
            };

            match protocol.as_str() {
                PROCESS_PROTOCOL => {
                    if !matches!(op.as_str(), "exec" | "serve") {
                        return Err(malformed(
                            format!("{what}.op"),
                            format!("{PROCESS_PROTOCOL} performs `exec` and `serve`"),
                        ));
                    }
                    if argv.is_empty() {
                        return Err(malformed(
                            format!("{what}.argv"),
                            "a launch is declared, never inferred from a framework or a filename",
                        ));
                    }
                }
                crate::source_oci_plan::OCI_PROTOCOL => {
                    if op != "serve" {
                        return Err(malformed(
                            &what,
                            "source OCI requires ImageDefault command and a workspace input",
                        ));
                    }
                    if native {
                        // A native Surface runs one immutable image with a
                        // declared launch argv; there is no build input to
                        // resolve at this layer.
                        if argv.is_empty() {
                            return Err(malformed(
                                format!("{what}.argv"),
                                "a native OCI route declares the launch argv it runs",
                            ));
                        }
                        if step.get("source").is_some() {
                            return Err(malformed(
                                format!("{what}.source"),
                                "a native OCI route runs its digested image, not a source input",
                            ));
                        }
                    } else if !argv.is_empty() || step.get("source").is_none() {
                        return Err(malformed(
                            &what,
                            "source OCI requires ImageDefault command and a workspace input",
                        ));
                    }
                }
                BROWSER_PROTOCOL => {
                    if op != "serve" {
                        return Err(malformed(
                            format!("{what}.op"),
                            format!("{BROWSER_PROTOCOL} performs `serve`"),
                        ));
                    }
                    if step.get("source").is_none() {
                        return Err(malformed(
                            format!("{what}.source"),
                            "names the input whose tree is served",
                        ));
                    }
                }
                other => {
                    return Err(malformed(
                        format!("{what}.use"),
                        format!(
                            "{other:?} is not a protocol this build executes; \
                             use {PROCESS_PROTOCOL} or {BROWSER_PROTOCOL}"
                        ),
                    ));
                }
            }

            Ok(StepDraft {
                id,
                protocol,
                op,
                argv,
                cwd: optional_str(step, "cwd", &what)?.unwrap_or("").to_owned(),
                env,
                source: optional_str(step, "source", &what)?.map(str::to_owned),
                root: optional_str(step, "root", &what)?.map(str::to_owned),
                entry: optional_str(step, "entry", &what)?.map(str::to_owned),
                spa_fallback: optional_bool(step, "spa_fallback", &what)?,
                network,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok((steps, native_surface))
}

fn read_ports(
    value: &Value,
    native_declared: bool,
    native_pixel_port: Option<&str>,
) -> Result<Vec<PortDraft>, AuthoringError> {
    array_of_tables(value, "port")?
        .into_iter()
        .map(|table| {
            only(table, "port", &["id", "use", "from", "guest_port", "bind"])?;
            let id = required_str(table, "id", "port")?;
            let protocol = required_str(table, "use", "port")?;
            // `ato.pty@1` is the Surface Port of a declared native Adapter.
            // Every other Port this grammar exports is logical HTTP.
            if protocol != HTTP_PROTOCOL
                && !(native_declared && protocol == TERMINAL_PORT_PROTOCOL)
                && !(protocol == PIXEL_PORT_PROTOCOL && native_pixel_port == Some(id.as_str()))
            {
                return Err(malformed(
                    format!("port.{id}.use"),
                    format!(
                        "{protocol:?} is not a port protocol this build exports; use \
                         {HTTP_PROTOCOL}, {TERMINAL_PORT_PROTOCOL} beside a declared native Surface, \
                         or {PIXEL_PORT_PROTOCOL} for the declared Pixel Surface Port"
                    ),
                ));
            }
            // Checked rather than ignored: a workload bound to loopback cannot
            // be reached from outside its sandbox, and the failure arrives as a
            // readiness timeout that says nothing about why.
            if let Some(bind) = optional_str(table, "bind", &format!("port.{id}"))?
                && bind != REQUIRED_BIND
            {
                return Err(malformed(
                    format!("port.{id}.bind"),
                    format!("must be {REQUIRED_BIND}; {bind:?} is unreachable from outside the sandbox"),
                ));
            }
            let guest_port = match table.get("guest_port") {
                None => None,
                Some(value) => Some(
                    value
                        .as_integer()
                        .filter(|port| (1..=65_535).contains(port))
                        .map(|port| port as u16)
                        .ok_or_else(|| {
                            malformed(
                                format!("port.{id}.guest_port"),
                                "expected a port between 1 and 65535",
                            )
                        })?,
                ),
            };
            Ok(PortDraft {
                id,
                protocol,
                from: required_str(table, "from", "port")?,
                guest_port,
                // wire v1 authoring has no Port transport metadata.
                client_address_transport: None,
            })
        })
        .collect()
}

fn read_state(value: &Value) -> Result<Vec<StateDraft>, AuthoringError> {
    array_of_tables(value, "state")?
        .into_iter()
        .map(|table| {
            only(table, "state", &["id", "use", "mount", "access", "save"])?;
            let id = required_str(table, "id", "state")?;
            let protocol = required_str(table, "use", "state")?;
            if protocol != STATE_FILESYSTEM_PROTOCOL {
                return Err(malformed(
                    format!("state.{id}.use"),
                    format!("{protocol:?} is not a state protocol this build carries; use {STATE_FILESYSTEM_PROTOCOL}"),
                ));
            }
            let access = match optional_str(table, "access", &format!("state.{id}"))? {
                None | Some("read-write") => StateAccess::ReadWrite,
                Some("read-only") => StateAccess::ReadOnly,
                Some(other) => {
                    return Err(malformed(
                        format!("state.{id}.access"),
                        format!("{other:?} is not an access mode; use read-write or read-only"),
                    ));
                }
            };
            Ok(StateDraft {
                id,
                protocol,
                mount: required_str(table, "mount", "state")?,
                access,
                save: read_state_save(table)?,
            })
        })
        .collect()
}

/// `[state.save]` inside a `[[state]]` entry: the format this route writes for
/// the slot. Omitted means the route declares nothing and saves exactly as it
/// did before this table existed.
fn read_state_save(
    table: &toml::map::Map<String, Value>,
) -> Result<Option<StateSaveDeclaration>, AuthoringError> {
    let Some(save) = table.get("save") else {
        return Ok(None);
    };
    let save = save
        .as_table()
        .ok_or_else(|| malformed("state.save", "expected a [state.save] table"))?;
    only(
        save,
        "state.save",
        &["format", "version", "compatible_versions"],
    )?;
    let version = save
        .get("version")
        .and_then(Value::as_integer)
        .and_then(|value| u32::try_from(value).ok())
        .filter(|value| *value >= 1)
        .ok_or_else(|| {
            malformed(
                "state.save.version",
                "is required and must be a positive integer",
            )
        })?;
    let compatible_versions = match save.get("compatible_versions") {
        None => Vec::new(),
        Some(Value::Array(values)) => values
            .iter()
            .map(|value| {
                value
                    .as_integer()
                    .and_then(|value| u32::try_from(value).ok())
                    .filter(|value| *value >= 1)
                    .ok_or_else(|| {
                        malformed(
                            "state.save.compatible_versions",
                            "each entry must be a positive integer",
                        )
                    })
            })
            .collect::<Result<Vec<_>, AuthoringError>>()?,
        Some(_) => {
            return Err(malformed(
                "state.save.compatible_versions",
                "expected an array of integers",
            ));
        }
    };
    let declaration = StateSaveDeclaration {
        format: required_str(save, "format", "state.save")?,
        version,
        compatible_versions,
    };
    declaration
        .validate()
        .map_err(|error| malformed("state.save", error))?;
    Ok(Some(declaration))
}

fn read_contract(
    value: &Value,
) -> Result<(ContractIdentity, Vec<ObservationDraft>), AuthoringError> {
    let table = value
        .as_table()
        .ok_or_else(|| malformed("contract", "expected [[contract.require]] entries"))?;
    only(table, "contract", &["require", "identity"])?;
    // Absent is `Unspecified`: bind exactly as authored, which is what every
    // document written before this key existed means.
    let identity = match optional_str(table, "identity", "contract")? {
        None => ContractIdentity::Unspecified,
        Some("behavioral") => ContractIdentity::Behavioral,
        Some("source-bound") => ContractIdentity::SourceBound,
        Some(other) => {
            return Err(malformed(
                "contract.identity",
                format!(
                    "{other:?} is not a Contract identity; use behavioral or source-bound, \
                     or omit the key"
                ),
            ));
        }
    };
    let requires = table
        .get("require")
        .ok_or_else(|| malformed("contract", "declares no [[contract.require]]"))?;

    let requirements = array_of_tables(requires, "contract.require")?
        .into_iter()
        .map(|require| {
            only(
                require,
                "contract.require",
                &[
                    "id",
                    "use",
                    "port",
                    "method",
                    "path",
                    "input",
                    "expect",
                    "scenario",
                    "server_name",
                    "start",
                ],
            )?;
            let id = required_str(require, "id", "contract.require")?;
            let verifier = required_str(require, "use", "contract.require")?;
            let what = format!("contract.require.{id}");
            let expect = match require.get("expect") {
                None => &toml::map::Map::new() as &toml::map::Map<String, Value>,
                Some(value) => value
                    .as_table()
                    .ok_or_else(|| malformed(format!("{what}.expect"), "expected a table"))?,
            };

            let requirement = match verifier.as_str() {
                USE_HTTP_CONTRACT => {
                    if require.contains_key("scenario") {
                        return Err(malformed(
                            what.clone(),
                            "an HTTP requirement does not take `scenario`",
                        ));
                    }
                    if require.contains_key("server_name") || require.contains_key("start") {
                        return Err(malformed(
                            what.clone(),
                            "only a TLS requirement names `server_name` or `start`",
                        ));
                    }
                    only(
                        expect,
                        &format!("{what}.expect"),
                        &["status", "body_digest"],
                    )?;
                    let method = optional_str(require, "method", &what)?
                        .unwrap_or("GET")
                        .to_owned();
                    if method != "GET" {
                        return Err(malformed(
                            format!("{what}.method"),
                            "this build observes GET; another method would change the \
                             continuation it claims to be observing",
                        ));
                    }
                    let path = optional_str(require, "path", &what)?
                        .unwrap_or("/")
                        .to_owned();
                    if !path.starts_with('/') {
                        return Err(malformed(
                            format!("{what}.path"),
                            "expected an absolute request path",
                        ));
                    }
                    let status = expect
                        .get("status")
                        .and_then(Value::as_integer)
                        .filter(|status| (100..=599).contains(status))
                        .map(|status| status as u16)
                        .ok_or_else(|| {
                            malformed(
                                format!("{what}.expect.status"),
                                "an HTTP observation states the status it expects",
                            )
                        })?;
                    let body_digest = match expect.get("body_digest") {
                        None => None,
                        Some(Value::String(value)) if value == "capture" => Some(Observed::Capture),
                        Some(Value::String(value)) => Some(Observed::Stated(value.clone())),
                        Some(_) => {
                            return Err(malformed(
                                format!("{what}.expect.body_digest"),
                                "expected a digest, or \"capture\"",
                            ));
                        }
                    };
                    RequirementDraft::Http(HttpRequirement {
                        port: required_str(require, "port", &what)?,
                        method,
                        path,
                        status,
                        body_digest,
                    })
                }
                USE_SCENARIO_CONTRACT => {
                    // A scenario requirement states a port and a content
                    // reference, and nothing else: the steps live in the
                    // object the reference names, not in the Contract.
                    if require.contains_key("method")
                        || require.contains_key("path")
                        || require.contains_key("input")
                        || require.contains_key("server_name")
                        || require.contains_key("start")
                    {
                        return Err(malformed(
                            what.clone(),
                            "a scenario requirement states only `port` and `scenario`",
                        ));
                    }
                    only(expect, &format!("{what}.expect"), &[])?;
                    let raw = required_str(require, "scenario", &what)?;
                    if raw == "capture" {
                        return Err(malformed(
                            format!("{what}.scenario"),
                            "a scenario is content-addressed; state its sha256 reference, \
                             not \"capture\"",
                        ));
                    }
                    RequirementDraft::Scenario(ScenarioRequirement {
                        port: required_str(require, "port", &what)?,
                        scenario: Observed::Stated(raw),
                    })
                }
                USE_BROWSER_SCENARIO_CONTRACT => {
                    // A browser-scenario requirement has the scenario form: a
                    // port and a content reference, with the steps in the
                    // object the reference names. The document schema is
                    // ato.browser-scenario/1, not ato.scenario/1.
                    if require.contains_key("method")
                        || require.contains_key("path")
                        || require.contains_key("input")
                        || require.contains_key("server_name")
                        || require.contains_key("start")
                    {
                        return Err(malformed(
                            what.clone(),
                            "a browser-scenario requirement states only `port` and `scenario`",
                        ));
                    }
                    only(expect, &format!("{what}.expect"), &[])?;
                    let raw = required_str(require, "scenario", &what)?;
                    if raw == "capture" {
                        return Err(malformed(
                            format!("{what}.scenario"),
                            "a browser scenario is content-addressed; state its sha256 reference, \
                             not \"capture\"",
                        ));
                    }
                    RequirementDraft::BrowserScenario(BrowserScenarioRequirement {
                        port: required_str(require, "port", &what)?,
                        scenario: Observed::Stated(raw),
                    })
                }
                USE_TLS_CONTRACT => {
                    // A certificate requirement observes a port, the name the
                    // certificate must cover, and how TLS starts there. It
                    // states no expected value: the serial changes on every
                    // renewal and is evidence, never identity.
                    if require.contains_key("method")
                        || require.contains_key("path")
                        || require.contains_key("input")
                        || require.contains_key("scenario")
                    {
                        return Err(malformed(
                            what.clone(),
                            "a TLS requirement states only `port`, `server_name` and `start`",
                        ));
                    }
                    only(expect, &format!("{what}.expect"), &[])?;
                    let server_name = required_str(require, "server_name", &what)?;
                    validate_tls_server_name(&server_name)
                        .map_err(|detail| malformed(format!("{what}.server_name"), detail))?;
                    let start = match optional_str(require, "start", &what)? {
                        None | Some("implicit") => TlsStart::Implicit,
                        Some("smtp-starttls") => TlsStart::SmtpStarttls,
                        Some(other) => {
                            return Err(malformed(
                                format!("{what}.start"),
                                format!(
                                    "{other:?} is not a TLS start mode; use implicit or \
                                     smtp-starttls"
                                ),
                            ));
                        }
                    };
                    RequirementDraft::Tls(TlsRequirement {
                        port: required_str(require, "port", &what)?,
                        server_name,
                        start,
                    })
                }
                USE_WORKSPACE_CONTRACT => {
                    if require.contains_key("scenario") {
                        return Err(malformed(
                            what.clone(),
                            "a workspace requirement does not take `scenario`",
                        ));
                    }
                    if require.contains_key("server_name") || require.contains_key("start") {
                        return Err(malformed(
                            what.clone(),
                            "only a TLS requirement names `server_name` or `start`",
                        ));
                    }
                    only(expect, &format!("{what}.expect"), &["digest"])?;
                    let digest = match expect.get("digest") {
                        Some(Value::String(value)) if value == "capture" => Observed::Capture,
                        Some(Value::String(value)) => Observed::Stated(value.clone()),
                        _ => {
                            return Err(malformed(
                                format!("{what}.expect.digest"),
                                "expected a digest, or \"capture\" to freeze the one observed \
                                 when this Capsule is sealed",
                            ));
                        }
                    };
                    RequirementDraft::InputIdentity(InputIdentityRequirement {
                        input: required_str(require, "input", &what)?,
                        digest,
                    })
                }
                other => {
                    return Err(malformed(
                        format!("{what}.use"),
                        format!(
                            "{other:?} is not a verifier this build can decide; \
                             use {USE_HTTP_CONTRACT}, {USE_WORKSPACE_CONTRACT}, \
                             {USE_SCENARIO_CONTRACT}, {USE_BROWSER_SCENARIO_CONTRACT} or \
                             {USE_TLS_CONTRACT}"
                        ),
                    ));
                }
            };
            Ok(ObservationDraft { id, requirement })
        })
        .collect::<Result<Vec<_>, AuthoringError>>()?;
    Ok((identity, requirements))
}

fn read_effects(value: &Value) -> Result<EffectClass, AuthoringError> {
    let table = value
        .as_table()
        .ok_or_else(|| malformed("effects", "expected a table"))?;
    only(table, "effects", &["default"])?;
    match optional_str(table, "default", "effects")? {
        None => Ok(EffectClass::Pure),
        Some("pure") => Ok(EffectClass::Pure),
        Some("idempotent") => Ok(EffectClass::Idempotent),
        Some("record-substitutable") => Ok(EffectClass::RecordSubstitutable),
        Some("requires-confirmation") => Ok(EffectClass::RequiresConfirmation),
        Some("non-repeatable") => Ok(EffectClass::NonRepeatable),
        Some(other) => Err(malformed(
            "effects.default",
            format!(
                "{other:?} is not an effect class; use pure, idempotent, \
                 record-substitutable, requires-confirmation or non-repeatable"
            ),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_store_submission_manifest_is_declined_by_name_not_misread() {
        // The regression that started this: a store manifest sitting in a
        // folder was read as though it described a route. It has its own
        // grammar and its own owner, and this parser says so rather than
        // guessing.
        let error = parse_capsule_toml(
            "schema_version = \"1\"\nname = \"x\"\nversion = \"1\"\n[run]\ncommand = [\"x\"]\n",
        )
        .unwrap_err();
        assert_eq!(error.code(), "legacy_store_manifest");
        assert_eq!(
            classify("schema_version = \"1\"\n").unwrap(),
            CapsuleDocumentKind::LegacyStoreManifest
        );
    }

    #[test]
    fn a_document_declaring_neither_schema_is_refused_rather_than_guessed_at() {
        for text in ["name = \"x\"\n", "schema = \"ato.capsule/2\"\n"] {
            let error = parse_capsule_toml(text).unwrap_err();
            assert_eq!(error.code(), "unsupported_capsule_schema", "{text}");
        }
    }

    #[test]
    fn an_unknown_field_is_refused_at_every_level() {
        for text in [
            // top level
            "schema = \"ato.capsule/1\"\nbuild = {}\n",
            // inside an array of tables
            "schema = \"ato.capsule/1\"\n[[input]]\nid=\"w\"\nuse=\"ato.workspace@1\"\nnope=1\n",
            // inside a nested expect table
            "schema = \"ato.capsule/1\"\n[[contract.require]]\nid=\"r\"\nuse=\"ato.contract.http@1\"\nport=\"p\"\n[contract.require.expect]\nstatus=200\nnope=1\n",
        ] {
            let error = parse_capsule_toml(text).unwrap_err();
            assert_eq!(error.code(), "authoring_malformed", "{text}");
        }
    }

    #[test]
    fn a_process_step_without_argv_is_refused_and_never_inferred() {
        let error = parse_capsule_toml(
            "schema = \"ato.capsule/1\"\n[[derive.step]]\nid=\"a\"\nuse=\"ato.process@1\"\nop=\"serve\"\n",
        )
        .unwrap_err();
        assert!(format!("{error}").contains("never inferred"), "{error}");
    }

    #[test]
    fn a_command_line_string_is_refused_in_favour_of_argv() {
        let error = parse_capsule_toml(
            "schema = \"ato.capsule/1\"\n[[derive.step]]\nid=\"a\"\nuse=\"ato.process@1\"\nop=\"serve\"\nargv=\"python3 -m x\"\n",
        )
        .unwrap_err();
        assert!(
            format!("{error}").contains("never a command line"),
            "{error}"
        );
    }

    #[test]
    fn an_invented_protocol_is_refused() {
        for text in [
            "schema = \"ato.capsule/1\"\n[[input]]\nid=\"w\"\nuse=\"ato.magic@1\"\n",
            "schema = \"ato.capsule/1\"\n[[derive.step]]\nid=\"a\"\nuse=\"ato.magic@1\"\nop=\"go\"\n",
            "schema = \"ato.capsule/1\"\n[[port]]\nid=\"p\"\nuse=\"ato.magic@1\"\nfrom=\"a\"\n",
            "schema = \"ato.capsule/1\"\n[[contract.require]]\nid=\"r\"\nuse=\"ato.magic@1\"\n",
        ] {
            assert_eq!(
                parse_capsule_toml(text).unwrap_err().code(),
                "authoring_malformed",
                "{text}"
            );
        }
    }

    #[test]
    fn an_effect_class_is_carried_and_never_invented() {
        let base = "schema = \"ato.capsule/1\"\n";
        assert_eq!(
            parse_capsule_toml(base).unwrap().derivation.effects,
            EffectClass::Pure,
            "a route that declares no external effect claims none"
        );
        let declared =
            parse_capsule_toml(&format!("{base}[effects]\ndefault = \"non-repeatable\"\n"))
                .unwrap();
        assert_eq!(declared.derivation.effects, EffectClass::NonRepeatable);
        assert!(parse_capsule_toml(&format!("{base}[effects]\ndefault = \"safe\"\n")).is_err());
    }

    #[test]
    fn a_state_save_declaration_is_parsed_and_renders_back() {
        let text = "schema = \"ato.capsule/1\"\n[[state]]\nid=\"data\"\nuse=\"ato.state.filesystem@1\"\nmount=\"/data\"\n[state.save]\nformat=\"app.notes.save\"\nversion=2\ncompatible_versions=[1]\n";
        let draft = parse_capsule_toml(text).unwrap();
        let save = draft.derivation.state[0]
            .save
            .clone()
            .expect("the save declaration is carried");
        assert_eq!(save.format, "app.notes.save");
        assert_eq!(save.version, 2);
        assert_eq!(save.compatible_versions, vec![1]);

        let rendered = render_capsule_toml(&draft).unwrap();
        let reparsed = parse_capsule_toml(&rendered).unwrap();
        assert_eq!(reparsed.derivation.state[0].save, Some(save));

        // A slot that declares nothing binds and renders exactly as before.
        let minimal = parse_capsule_toml(
            "schema = \"ato.capsule/1\"\n[[state]]\nid=\"data\"\nuse=\"ato.state.filesystem@1\"\nmount=\"/data\"\n",
        )
        .unwrap();
        assert_eq!(minimal.derivation.state[0].save, None);
        assert!(
            !render_capsule_toml(&minimal)
                .unwrap()
                .contains("[state.save]")
        );
    }

    #[test]
    fn a_declared_optional_field_of_the_wrong_type_is_refused_not_defaulted() {
        let schema = "schema = \"ato.capsule/1\"\n";
        let exec =
            "[[derive.step]]\nid=\"a\"\nuse=\"ato.process@1\"\nop=\"exec\"\nargv=[\"true\"]\n";
        let serve =
            "[[derive.step]]\nid=\"s\"\nuse=\"ato.browser@1\"\nop=\"serve\"\nsource=\"w\"\n";
        let http = "[[contract.require]]\nid=\"r\"\nuse=\"ato.contract.http@1\"\nport=\"p\"\n";
        let mut cases: Vec<String> = ["false", "7", "[]"]
            .iter()
            .map(|value| format!("{schema}{exec}cwd={value}\n"))
            .collect();
        cases.extend([
            format!("{schema}[effects]\ndefault = 7\n"),
            format!("{schema}[[input]]\nid=\"w\"\nuse=\"ato.workspace@1\"\npath=1\n"),
            format!("{schema}{serve}root=1\n"),
            format!("{schema}{serve}entry=[]\n"),
            format!("{schema}{serve}spa_fallback=\"yes\"\n"),
            format!("{schema}[[derive.step]]\nid=\"s\"\nuse=\"ato.browser@1\"\nop=\"serve\"\nsource=1\n"),
            format!("{schema}[[port]]\nid=\"p\"\nuse=\"ato.http@1\"\nfrom=\"a\"\nbind=0\n"),
            format!("{schema}[[state]]\nid=\"d\"\nuse=\"ato.state.filesystem@1\"\nmount=\"/d\"\naccess=true\n"),
            format!("{schema}{http}method=1\n[contract.require.expect]\nstatus=200\n"),
            format!("{schema}{http}path=false\n[contract.require.expect]\nstatus=200\n"),
        ]);
        for text in cases {
            let error = parse_capsule_toml(&text).unwrap_err();
            assert_eq!(error.code(), "authoring_malformed", "{text}");
        }
        // Omission keeps its default.
        let omitted = parse_capsule_toml(&format!("{schema}{exec}")).unwrap();
        assert_eq!(omitted.derivation.steps[0].cwd, "");
    }

    #[test]
    fn parsing_records_that_a_person_wrote_this() {
        let draft = parse_capsule_toml("schema = \"ato.capsule/1\"\n").unwrap();
        assert_eq!(draft.provenance, AuthoringProvenance::Authored);
    }

    #[test]
    fn a_source_tree_without_a_capsule_toml_reads_as_none() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(read_capsule_toml(dir.path()), Ok(None));
    }

    #[test]
    fn a_tls_requirement_parses_and_renders_without_losing_its_fields() {
        let doc = r#"schema = "ato.capsule/1"

[[input]]
id = "workspace"
use = "ato.workspace@1"
path = "."

[[derive.step]]
id = "site"
use = "ato.browser@1"
op = "serve"
source = "workspace"
entry = "index.html"

[[port]]
id = "app.http"
use = "ato.http@1"
from = "site"

[[contract.require]]
id = "imaps"
use = "ato.contract.tls@1"
port = "app.http"
server_name = "mail.example"
start = "smtp-starttls"
"#;
        let draft = parse_capsule_toml(doc).unwrap();
        let requirement = draft
            .contract
            .requirements
            .iter()
            .find(|requirement| requirement.id == "imaps")
            .expect("the tls requirement is parsed");
        match &requirement.requirement {
            RequirementDraft::Tls(tls) => {
                assert_eq!(tls.port, "app.http");
                assert_eq!(tls.server_name, "mail.example");
                assert_eq!(tls.start, TlsStart::SmtpStarttls);
            }
            other => panic!("expected a TLS requirement, got {other:?}"),
        }
        let rendered = render_capsule_toml(&draft).unwrap();
        assert!(rendered.contains("ato.contract.tls@1"));
        assert!(rendered.contains("server_name = \"mail.example\""));
        let reparsed = parse_capsule_toml(&rendered).unwrap();
        assert_eq!(reparsed.contract, draft.contract);

        // A TLS requirement states only its own three keys, and no other
        // requirement may borrow them.
        for (what, text) in [
            (
                "unknown start",
                doc.replace("start = \"smtp-starttls\"", "start = \"opportunistic\""),
            ),
            (
                "expectation",
                doc.replace(
                    "start = \"smtp-starttls\"",
                    "start = \"smtp-starttls\"\n[contract.require.expect]\nstatus = 200",
                ),
            ),
            (
                "tls keys on an http requirement",
                doc.replace(
                    "use = \"ato.contract.tls@1\"\nport = \"app.http\"",
                    "use = \"ato.contract.http@1\"\nport = \"app.http\"",
                ),
            ),
        ] {
            assert!(parse_capsule_toml(&text).is_err(), "{what}");
        }
    }
}
