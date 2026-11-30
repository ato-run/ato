use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use ato_formation::authoring::{ClientAddressTransport, HTTP_PROTOCOL, StateAccess};
use ato_formation::preset::{AppPreset, synthesize_authoring};
use ato_formation::verify::{
    ContractVerificationReceipt, RuntimeHttpObservation, VerificationExecutionEvidence,
    VerificationTargetKind,
};
use ato_materializer_static_web::{
    STATIC_WEB_MANIFEST_V1_SCHEMA, StaticWebFileV1, StaticWebManifestV1, StaticWebRoutingV1,
    StaticWebSecurityV1, validate_relative_path,
};
use ato_objects::{PortableDependencyProfile, PortableOciArchive};
use ato_runtime_attempt::verification::{
    HTTP_OBSERVATION_METHOD, ReceiptContext, probe_tls_start, required_http_observations,
    required_tls_observations, runtime_tls_observation, runtime_tls_probe_failure,
    verify_observed_candidate,
};
use base64::Engine;
use reqwest::blocking::{Client, RequestBuilder, Response};
use reqwest::header::HeaderValue;
use serde::{Deserialize, Serialize};

use crate::dependency_transport::{discover_wheel_sources, hydrate_external_objects};
use crate::hosted_export::{
    HostedInstanceCaptureV1, build_hosted_export, portable_bundle_from_bytes,
};
use crate::instance_snapshot::{
    InstanceSnapshotAssetBindingV1, InstanceSnapshotV1, validated_snapshot,
};
use crate::{
    PORTABLE_TREE_SCHEMA, PORTABLE_TREE_V2_SCHEMA, PortableRealizationKind,
    ValidatedPortableApplication, application_binding_environment_name,
    build_static_bundle_with_draft, bundle_sha256, validate_bytes_all,
    validate_bytes_for_derivation,
};

#[derive(Debug, Clone)]
pub struct ValidatorAgentConfig {
    pub api_url: String,
    pub token: String,
    pub agent_id: String,
    pub work_root: PathBuf,
    pub poll_interval: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValidatorRunOutcome {
    Idle,
    Verified {
        bundle_id: String,
    },
    Rejected {
        bundle_id: String,
        rejection_code: String,
    },
    HostedVerified {
        bundle_id: String,
        fully_satisfied: bool,
    },
    /// The attempt could not be observed (relay unreachable past its budget,
    /// or a terminal relay rejection). The app was never judged; the control
    /// plane records an interrupted attempt, which a wake may retry.
    HostedAbandoned {
        bundle_id: String,
        failure_code: String,
    },
    Exported {
        export_id: String,
        bundle_sha256: String,
    },
    ExportFailed {
        export_id: String,
        failure_code: String,
    },
}

impl ValidatorRunOutcome {
    /// One line naming what a pass did. Ids and codes only.
    pub fn summary(&self) -> String {
        match self {
            Self::Idle => "idle".to_owned(),
            Self::Verified { bundle_id } => format!("verified bundle={bundle_id}"),
            Self::Rejected {
                bundle_id,
                rejection_code,
            } => format!("rejected bundle={bundle_id} code={rejection_code}"),
            Self::HostedVerified {
                bundle_id,
                fully_satisfied,
            } => format!("hosted-verified bundle={bundle_id} fully_satisfied={fully_satisfied}"),
            Self::HostedAbandoned {
                bundle_id,
                failure_code,
            } => format!("hosted-abandoned bundle={bundle_id} code={failure_code}"),
            Self::Exported {
                export_id,
                bundle_sha256,
            } => format!("exported export={export_id} bundle_sha256={bundle_sha256}"),
            Self::ExportFailed {
                export_id,
                failure_code,
            } => format!("export-failed export={export_id} code={failure_code}"),
        }
    }
}

pub struct ValidatorAgent {
    api: HttpValidatorApi,
    #[allow(dead_code)]
    work_root: PathBuf,
    poll_interval: Duration,
}

impl ValidatorAgent {
    pub fn new(config: ValidatorAgentConfig) -> Result<Self> {
        std::fs::create_dir_all(&config.work_root).with_context(|| {
            format!("create validator work root {}", config.work_root.display())
        })?;
        Ok(Self {
            api: HttpValidatorApi::new(&config.api_url, config.token, config.agent_id)?,
            work_root: config.work_root,
            poll_interval: config.poll_interval,
        })
    }

    pub fn run_once(&self) -> Result<ValidatorRunOutcome> {
        if let Some(job) = self.api.claim()? {
            return self.validate_bundle(job);
        }
        if let Some(job) = self.api.claim_runtime()? {
            return self.verify_hosted(job);
        }
        if let Some(job) = self.api.claim_export()? {
            return self.export_hosted(job);
        }
        Ok(ValidatorRunOutcome::Idle)
    }

    fn validate_bundle(&self, job: ValidationJob) -> Result<ValidatorRunOutcome> {
        let bytes = self.api.download(&job)?;
        let result = (|| -> Result<PortableBundleVerificationReport> {
            if bytes.len() as u64 != job.size_bytes {
                bail!("bundle size mismatch");
            }
            let digest = bundle_sha256(&bytes);
            if digest != job.transport_digest {
                bail!("bundle transport digest mismatch");
            }
            let (bundle, validated) = validate_bytes_all(&bytes)?;
            if let Some(static_route) = optional_static_route(&validated)? {
                for entry in &static_route.tree.entries {
                    let reference = ato_computation::ContentRef::parse(&entry.content_ref)?;
                    self.api.upload_blob(
                        &job,
                        &entry.content_ref,
                        &bundle.payload_bytes(&reference)?,
                    )?;
                }
            }
            if let Some((_, snapshot)) = validated_snapshot(&bundle)? {
                for reference in snapshot_content_refs(&snapshot).collect::<BTreeSet<_>>() {
                    let reference = ato_computation::ContentRef::parse(reference)?;
                    self.api.upload_snapshot_blob(
                        &job,
                        reference.as_str(),
                        &bundle.payload_bytes(&reference)?,
                    )?;
                }
            }
            let (mut report, workspace_bytes) =
                report_with_workspace_bytes(&job, &bundle, &validated, bytes.len() as u64)?;
            if let Some(workspace_bytes) = workspace_bytes {
                match workspace_artifact_transport(workspace_bytes.len()) {
                    WorkspaceArtifactTransport::Inline => {
                        report.workspace.artifact_base64 = Some(
                            base64::engine::general_purpose::STANDARD.encode(&workspace_bytes),
                        );
                    }
                    WorkspaceArtifactTransport::Separate => {
                        // Above the inline bound the tar travels as bytes so the
                        // ack stays inside the API's base64 ceiling. An API that
                        // predates the lane answers 404/405; keep the old inline
                        // form then, because that API only accepted inline.
                        if self.api.upload_workspace(
                            &job,
                            &report.workspace.artifact_digest,
                            &workspace_bytes,
                        )? == WorkspaceUpload::LegacyEndpoint
                        {
                            report.workspace.artifact_base64 = Some(
                                base64::engine::general_purpose::STANDARD.encode(&workspace_bytes),
                            );
                        }
                    }
                }
            }
            Ok(report)
        })();
        match result {
            Ok(report) => {
                self.api.ack_verified(&job, &report)?;
                Ok(ValidatorRunOutcome::Verified {
                    bundle_id: job.bundle_id,
                })
            }
            Err(error) => {
                let rejection_code = classify_rejection(&error).to_owned();
                self.api.ack_rejected(&job, &rejection_code)?;
                Ok(ValidatorRunOutcome::Rejected {
                    bundle_id: job.bundle_id,
                    rejection_code,
                })
            }
        }
    }

    /// Verify a Run the Hosted runtime already started and still owns: observe
    /// it through the API and decide K with the Runtime's common verification.
    /// Nothing here starts, stops or cleans up the candidate; the receipt says
    /// what this observation of it established, and nothing about its lifecycle.
    fn verify_hosted(&self, job: ValidationJob) -> Result<ValidatorRunOutcome> {
        let bytes = self.api.download(&job)?;
        if bytes.len() as u64 != job.size_bytes {
            bail!("bundle size mismatch");
        }
        let transport = bundle_sha256(&bytes);
        if transport != job.transport_digest {
            bail!("bundle transport digest mismatch");
        }
        let selected_derivation_ref = job
            .selected_derivation_ref
            .as_deref()
            .context("runtime job omitted selected_derivation_ref")?;
        // K, D and the workspace identity are the validated bundle's. The job
        // only selects one of the bundle's declared Derivations and reports the
        // Instance snapshot the Hosted Run restored, which K's snapshot
        // observation is decided against.
        let (_, validated) = validate_bytes_for_derivation(&bytes, selected_derivation_ref)?;
        let spec = validated.attempt_spec(job.instance_snapshot_ref.as_deref());
        // Observations go through the Hosted relay, so a Run that is briefly
        // unreachable is a retryable condition of the relay — not the app's
        // Contract failing and not a reason to kill this agent. Retry inside
        // the job's remaining budget; when it runs out, report the attempt as
        // abandoned so the control plane can judge it honestly.
        let deadline = retry_deadline(&job, Duration::from_secs(6 * 60));
        let mut http = Vec::new();
        for required in required_http_observations(&spec) {
            let observed = match with_retry(deadline, || {
                self.api.observe(
                    &job,
                    &required.port_id,
                    HTTP_OBSERVATION_METHOD,
                    &required.path,
                )
            }) {
                Ok(observed) => observed,
                Err(failure) => {
                    let code = if failure.retryable {
                        "observation_unreachable"
                    } else {
                        "observation_rejected"
                    };
                    // A failed report must not crash the agent either: the job
                    // will be requeued after its claim expires, and the next
                    // pass verifies again.
                    if let Err(report_error) =
                        self.api.report_runtime_failure(&job, code, &failure.reason)
                    {
                        eprintln!(
                            "[validator] could not report abandonment for {}: {report_error:#}",
                            job.job_id
                        );
                    }
                    return Ok(ValidatorRunOutcome::HostedAbandoned {
                        bundle_id: job.bundle_id.clone(),
                        failure_code: code.to_owned(),
                    });
                }
            };
            http.push(RuntimeHttpObservation::from_response(
                observed.port,
                observed.method,
                observed.path,
                observed.status,
                &observed.body,
            ));
        }
        // Certificates are observed on the Run's public fixed-TCP endpoints,
        // which the control plane names. An endpoint the job does not supply is
        // never guessed at: the requirement stays unobserved and fails closed.
        let mut tls = Vec::new();
        for required in required_tls_observations(&spec) {
            let Some(endpoint) = job
                .tcp_endpoints
                .iter()
                .find(|endpoint| endpoint.port == required.port_id)
            else {
                continue;
            };
            let Some(address) = endpoint_address(&endpoint.address) else {
                continue;
            };
            // A certificate endpoint is decided on its own, inside its own
            // budget: an address this agent cannot reach is that observation's
            // failure, not a reason to hold the job until its deadline.
            let observed = match observe_tls_within(
                deadline.min(Instant::now() + TLS_OBSERVATION_BUDGET),
                |timeout| {
                    ato_tls_observe::observe_tls(
                        address,
                        &required.server_name,
                        probe_tls_start(required.start),
                        timeout,
                        ato_tls_observe::TrustAnchors::PublicRoots,
                    )
                },
            ) {
                Ok(facts) => runtime_tls_observation(&required, facts),
                Err(error) => {
                    eprintln!(
                        "[validator] job {} TLS observation {} failed: {}: {}",
                        job.job_id,
                        required.requirement_id,
                        error.class().as_str(),
                        error.reason()
                    );
                    runtime_tls_probe_failure(&required, &error)
                }
            };
            tls.push(observed);
        }
        let mut execution =
            job.execution_evidence
                .clone()
                .unwrap_or(VerificationExecutionEvidence {
                    realization: job
                        .realization
                        .clone()
                        .unwrap_or_else(|| "static_web".to_owned()),
                    runtime_executable: None,
                    runtime_version: None,
                    pid: None,
                    container_id: None,
                    image: None,
                    platform: None,
                    endpoint: None,
                    run_id: None,
                    lease_id: None,
                    attempt_id: None,
                    request_id: None,
                    dependency_fetches: Vec::new(),
                    portability_profile: None,
                    embedded_oci_image_loaded: None,
                    services: Vec::new(),
                    ..Default::default()
                });
        execution.endpoint = job.endpoint.clone();
        execution.lease_id = job.lease_id.clone();
        execution.attempt_id = job.attempt_id.clone();
        let point = verify_observed_candidate(
            &spec,
            http,
            // Hosted validation observes through a GET-only relay; it cannot
            // execute a Scenario in v1, so a scenario requirement fails
            // closed as unobserved instead of being claimed.
            Vec::new(),
            tls,
            execution,
            &ReceiptContext {
                target: VerificationTargetKind::AtoRunHosted,
                bundle_sha256: Some(&transport),
                // The Hosted receipt is schema /1 — or /3 when it carries
                // certificate evidence — and never names a dependency
                // profile, whatever the transport declares.
                portability_profile: None,
                run_id: job.run_id.as_deref(),
            },
        );
        // The receipt leaves this process only if it is internally consistent
        // with the frozen K and the attempt it names: certificate evidence must
        // belong to THIS requirement, a satisfied TLS verdict must be a public,
        // unexpired, completed observation, and the observation set must be
        // exactly K's. This is the same Rust authority the receiver uses.
        let assignment = ato_formation::receipt::ReceiptAssignment {
            contract: spec.contract,
            contract_ref: spec.contract_ref,
            derivation_ref: spec.derivation_ref,
            attempt_id: job
                .attempt_id
                .as_deref()
                .context("runtime job omitted attempt_id")?,
            request_id: None,
        };
        if let Err(rejection) = ato_formation::receipt::accept_receipt(&assignment, &point.receipt)
        {
            let code = "receipt_inconsistent";
            if let Err(report_error) = self.api.report_runtime_failure(
                &job,
                code,
                &format!("{}: {}", rejection.code, rejection.detail),
            ) {
                eprintln!(
                    "[validator] could not report {code} for {}: {report_error:#}",
                    job.job_id
                );
            }
            return Ok(ValidatorRunOutcome::HostedAbandoned {
                bundle_id: job.bundle_id.clone(),
                failure_code: code.to_owned(),
            });
        }
        // Publication has a separate ingress-protection gate. Ask the control
        // plane to probe this exact live Run while this claim is still held;
        // it persists the result independently of the Contract receipt. Older
        // control planes may not implement the endpoint, and a failed probe
        // must not change an otherwise valid private Run's Contract verdict.
        if point.receipt.fully_satisfied
            && job.run_id.is_some()
            && job.lease_id.is_some()
            && deadline.saturating_duration_since(Instant::now()) > Duration::from_secs(10)
            && let Err(error) = self.api.probe_ingress_protection(&job)
        {
            eprintln!("[validator] ingress protection was not recorded: {error}");
        }
        self.api.ack_runtime(&job, &point.receipt)?;
        Ok(ValidatorRunOutcome::HostedVerified {
            bundle_id: job.bundle_id,
            fully_satisfied: point.receipt.fully_satisfied,
        })
    }

    fn export_hosted(&self, job: ExportJob) -> Result<ValidatorRunOutcome> {
        let result = (|| -> Result<(Vec<u8>, ato_objects::PortableApplicationBundle)> {
            // The source is named explicitly; a bundle and a static
            // materialization are different transports, never a fallback for
            // one another.
            let source_bytes = match job.export_source()? {
                ExportSource::Bundle {
                    sha256,
                    size_bytes,
                    download_url,
                } => {
                    let bytes = self.api.download_export_source(&job, &download_url)?;
                    if bytes.len() as u64 != size_bytes || bundle_sha256(&bytes) != sha256 {
                        bail!("export source bundle digest/size mismatch");
                    }
                    bytes
                }
                ExportSource::StaticMaterialization(source) => {
                    self.form_static_source_bundle(&job, &source)?
                }
            };
            let source = portable_bundle_from_bytes(&source_bytes)?;
            let (source, external_sources) = match job.portability {
                PortableDependencyProfile::Thin => {
                    let sources = discover_wheel_sources(&source)?;
                    (source, sources)
                }
                PortableDependencyProfile::Cached | PortableDependencyProfile::Offline => {
                    (hydrate_external_objects(&source)?.0, BTreeMap::new())
                }
            };
            let archives = if job.portability == PortableDependencyProfile::Offline {
                source
                    .portability
                    .as_ref()
                    .map(|portability| portability.oci_archives.clone())
                    .unwrap_or_default()
            } else {
                Vec::<PortableOciArchive>::new()
            };
            let mut captured = BTreeMap::new();
            for (object_id, download_url) in &job.capture_downloads {
                captured.insert(
                    object_id.clone(),
                    self.api.download_export_object(&job, download_url)?,
                );
            }
            build_hosted_export(
                &source,
                job.capture.as_ref(),
                &captured,
                job.portability,
                &external_sources,
                &archives,
            )
            .map_err(Into::into)
        })();

        match result {
            Ok((bytes, _bundle)) => {
                let digest = bundle_sha256(&bytes);
                let prepared = self.api.prepare_export_output(&job, &digest, bytes.len())?;
                self.api.upload_export_output(&job, &prepared, bytes)?;
                self.api.ack_export_uploaded(&job)?;
                Ok(ValidatorRunOutcome::Exported {
                    export_id: job.job_id,
                    bundle_sha256: digest,
                })
            }
            Err(error) => {
                let failure_code = classify_export_failure(&error).to_owned();
                self.api.ack_export_failed(&job, &failure_code)?;
                Ok(ValidatorRunOutcome::ExportFailed {
                    export_id: job.job_id,
                    failure_code,
                })
            }
        }
    }

    /// Form the v3 source bundle for a static materialization: download
    /// exactly the files the job declared, verify each against its declared
    /// digest and size, then bind the tree with the App Preset the
    /// materialization fits. From here on this is the pipeline a bundle source
    /// goes through, unchanged.
    fn form_static_source_bundle(
        &self,
        job: &ExportJob,
        source: &StaticMaterializationSource,
    ) -> Result<Vec<u8>> {
        let workspace = tempfile::TempDir::new().context("create static export workspace")?;
        for file in &source.files {
            let bytes = self
                .api
                .download_static_source_file(job, &file.download_url)?;
            if bytes.len() as u64 != file.size_bytes {
                bail!("static source file `{}` size mismatch", file.path);
            }
            if bundle_sha256(&bytes) != file.sha256 {
                bail!("static source file `{}` digest mismatch", file.path);
            }
            let target = workspace.path().join(&file.path);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("create directory for `{}`", file.path))?;
            }
            std::fs::write(&target, &bytes)
                .with_context(|| format!("write static source file `{}`", file.path))?;
        }
        // Exactly one file that is the entry is the `single-html/v1` shape;
        // any other tree is `static-files/v1`. These are the same presets the
        // CLI offers, not a new default.
        let preset = if source.files.len() == 1 && source.files[0].path == source.entry {
            AppPreset::SingleHtml
        } else {
            AppPreset::StaticFiles
        };
        let mut draft = synthesize_authoring(preset);
        let step = draft
            .derivation
            .steps
            .first_mut()
            .context("the synthesized preset carries no serving step")?;
        // The materialization's entry and fallback are the delivered
        // behaviour; the preset's `index.html`/`false` are only its canonical
        // defaults.
        step.entry = Some(source.entry.clone());
        step.spa_fallback = Some(source.spa_fallback);
        let tree_schema = match source.tree_schema {
            2 => PORTABLE_TREE_V2_SCHEMA,
            _ => PORTABLE_TREE_SCHEMA,
        };
        let (bytes, _) =
            build_static_bundle_with_draft(workspace.path(), &source.title, tree_schema, draft)
                .with_context(|| "form the static export's source bundle")?;
        Ok(bytes)
    }

    pub fn run_forever(&self) -> Result<()> {
        loop {
            // One job's failure is not the agent's death sentence. It used to
            // be: a single 500 from the observation relay exited the process,
            // leaving the job claimed and the attempt to be judged as
            // interrupted minutes later. Log, back off, keep serving.
            match self.run_once() {
                Ok(ValidatorRunOutcome::Idle) => thread::sleep(self.poll_interval),
                Ok(outcome) => eprintln!("[validator] job outcome: {}", outcome.summary()),
                Err(error) => {
                    eprintln!("[validator] job failed, continuing: {error:#}");
                    thread::sleep(self.poll_interval);
                }
            }
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PortableBundleVerificationReport {
    pub format_version: u32,
    pub bundle_sha256: String,
    pub profile: String,
    pub root_contract_ref: String,
    pub application_ref: String,
    pub derivation_refs: Vec<String>,
    pub requirement_ids: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub http_observations: Vec<ato_formation::authoring::BoundRequirement>,
    pub required_bindings: Vec<PortableBindingReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub static_derivation_ref: Option<String>,
    pub title: String,
    pub surface: PortableSurfaceReport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact: Option<PortableStaticArtifactReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_snapshot: Option<PortableInstanceSnapshotReport>,
    pub routes: Vec<PortableRouteReport>,
    pub workspace: PortableWorkspaceReport,
    pub object_count: usize,
    pub decoded_size: u64,
    pub validation: ValidationStatus,
}

#[derive(Debug, Clone, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PortableSurfaceReport {
    /// Present only for explicit native routes. Omitted for legacy Web reports.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<&'static str>,
    pub id: String,
    pub port: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spa_fallback: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PortableBindingReport {
    pub id: String,
    pub protocol: String,
    pub required: bool,
    pub environment: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PortableRouteReport {
    /// Rust-authored descriptor of this exact selected D; no access credential.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_surface: Option<ato_ipc::session_surface::SessionSurfaceDescriptor>,
    /// Adapter declaration of this exact D, never a launch authorization.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_surface: Option<ato_formation::native_surface::NativeSurfaceAdapter>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_ports: Option<Vec<ato_formation::authoring::BoundPort>>,
    pub derivation_ref: String,
    pub realization: &'static str,
    pub runtimes: BTreeMap<String, String>,
    pub argv: Vec<String>,
    pub cwd: String,
    pub env: BTreeMap<String, String>,
    pub port: String,
    pub guest_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<PortableStateReport>,
    /// Present only for `oci_service_group`, whose execution is per service.
    /// The route-level `argv`/`cwd`/`env` are then empty, `port` names the
    /// Surface Port and `guest_port` is null.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub services: Vec<PortableServiceReport>,
    /// The route's canonical `requirements.host`, projected unchanged. The
    /// Coordinator reads placement from this and never infers it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<ato_formation::requirements::HostRequirement>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub startup: Option<ato_formation::requirements::StartupRequirement>,
    /// The route's `ato.model-set@1` inputs, projected from the verified
    /// manifests. The Coordinator reads what a Run must be granted from here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_sets: Vec<PortableModelSetReport>,
}

impl PortableRouteReport {
    /// Project only this validator-selected D into an OCI launch. The physical
    /// declaration is digested by IPC; it does not change K or authorize launch.
    pub fn lower_native_surface(
        &self,
        oci: &mut ato_ipc::runtime_launch::OciRealizationV1,
    ) -> Result<()> {
        match (&self.native_surface, self.realization) {
            (Some(adapter), "native_oci_container") => {
                let declaration = ato_runtime_attempt::native_launch::NativeLaunchDeclaration::new(
                    self.derivation_ref.clone(),
                    adapter.clone(),
                )?
                .with_ports(
                    self.native_ports
                        .clone()
                        .context("native validator report omitted selected D Ports")?,
                )?;
                ensure!(
                    oci.native_surface.is_none(),
                    "OCI already has a native declaration"
                );
                oci.native_surface = Some(serde_json::to_value(declaration)?);
            }
            (None, "native_oci_container") | (Some(_), _) => {
                anyhow::bail!("native validator route/declaration mismatch")
            }
            (None, _) => ensure!(
                oci.native_surface.is_none(),
                "non-native route has a native declaration"
            ),
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PortableModelSetReport {
    pub input_id: String,
    pub content_ref: String,
    pub object_count: usize,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PortableServiceReport {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_ids: Option<Vec<String>>,
    pub runtimes: BTreeMap<String, String>,
    pub argv: Vec<String>,
    pub cwd: String,
    pub env: BTreeMap<String, String>,
    pub ports: Vec<PortableServicePortReport>,
    /// State keys mounted into this service only.
    pub state: Vec<String>,
    /// Binding ids injected into this service only.
    pub bindings: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PortableServicePortReport {
    pub id: String,
    pub guest_port: u16,
    /// `surface` is loopback-forwarded to the Application Surface; `internal`
    /// is reachable only by sibling services and is never forwarded.
    pub exposure: &'static str,
    /// Present only when the Contract declares it, so a bundle that predates
    /// the field still reports exactly what it used to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_address_transport: Option<ClientAddressTransport>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PortableStateReport {
    pub state_key: String,
    pub protocol: String,
    pub mount_target: String,
    pub access: &'static str,
}

#[derive(Debug, Clone, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PortableWorkspaceReport {
    pub tree_ref: String,
    pub artifact_digest: String,
    /// Inline workspace tar (base64). Omitted when the artifact traveled over
    /// the separate binary upload lane, which the API accepts when the inline
    /// form would exceed the ack payload bound.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_base64: Option<String>,
    pub file_count: usize,
    pub total_size: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PortableStaticArtifactReport {
    pub manifest_digest: String,
    pub manifest_base64: String,
    pub files: Vec<PortableStaticFileReport>,
    pub file_count: usize,
    pub total_size: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PortableStaticFileReport {
    pub path: String,
    pub digest: String,
    pub size: u64,
    pub media_type: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PortableInstanceSnapshotReport {
    pub snapshot_ref: String,
    pub resources: Vec<PortableInstanceSnapshotResourceReport>,
    pub assets: Vec<PortableInstanceSnapshotAssetReport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub asset_bindings: Vec<InstanceSnapshotAssetBindingV1>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PortableInstanceSnapshotResourceReport {
    pub slot: String,
    pub protocol: String,
    pub content_ref: String,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PortableInstanceSnapshotAssetReport {
    pub alias: String,
    pub content_ref: String,
    pub filename: String,
    pub content_type: String,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ValidationStatus {
    pub status: &'static str,
}

/// Packed workspace artifact larger than this travels over the separate binary
/// upload lane instead of riding inside the ack payload as base64. The API's
/// ack schema bounds `report.workspace.artifact_base64` at 24 MiB of characters
/// (~18 MiB of bytes), so 8 MiB keeps the rest of the report inside the bound.
const WORKSPACE_INLINE_MAX_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkspaceArtifactTransport {
    /// Keep the tar in `report.workspace.artifact_base64`.
    Inline,
    /// Upload the tar to `.../validation-jobs/:job/workspace` and omit base64.
    Separate,
}

fn workspace_artifact_transport(workspace_bytes: usize) -> WorkspaceArtifactTransport {
    if workspace_bytes > WORKSPACE_INLINE_MAX_BYTES {
        WorkspaceArtifactTransport::Separate
    } else {
        WorkspaceArtifactTransport::Inline
    }
}

/// Build the verification report and return the packed workspace tar beside it
/// so the caller can choose the transport. `artifact_base64` is left unset here:
/// `validate_bundle` fills it for the inline path and leaves it unset when the
/// separate upload succeeded.
fn report_with_workspace_bytes(
    job: &ValidationJob,
    bundle: &ato_objects::PortableApplicationBundle,
    validated: &[ValidatedPortableApplication],
    decoded_size: u64,
) -> Result<(PortableBundleVerificationReport, Option<Vec<u8>>)> {
    let all_routes = validated;
    let first = validated
        .first()
        .context("bundle declares no derivations")?;
    if validated
        .iter()
        .any(|route| route.tree_ref != first.tree_ref)
    {
        bail!("portable hosted profile requires one shared workspace tree");
    }
    let static_route = optional_static_route(validated)?;
    let validated = static_route.unwrap_or(first);
    let materialization_id = format!("portable_{}", job.bundle_id);
    let surface = &validated.application.surfaces[0];
    let artifact = if static_route.is_some() {
        let entry = surface
            .entry
            .as_deref()
            .context("static surface omitted entry")?;
        let spa_fallback = surface
            .spa_fallback
            .context("static surface omitted spa_fallback")?;
        let files = validated
            .tree
            .entries
            .iter()
            .map(|entry| {
                (
                    entry.path.clone(),
                    StaticWebFileV1 {
                        blob: entry.content_ref.clone(),
                        size: entry.size,
                        media_type: entry.media_type.clone(),
                    },
                )
            })
            .collect();
        let manifest = StaticWebManifestV1 {
            schema: STATIC_WEB_MANIFEST_V1_SCHEMA.to_owned(),
            materialization_id,
            entry_path: entry.to_owned(),
            routing: StaticWebRoutingV1 { spa_fallback },
            files,
            security: StaticWebSecurityV1::producer_policy(Vec::new())?,
        };
        let manifest_bytes = manifest.canonical_bytes()?;
        let artifact_files = validated
            .tree
            .entries
            .iter()
            .map(|entry| PortableStaticFileReport {
                path: entry.path.clone(),
                digest: entry.content_ref.clone(),
                size: entry.size,
                media_type: entry.media_type.clone(),
            })
            .collect::<Vec<_>>();
        Some(PortableStaticArtifactReport {
            manifest_digest: bundle_sha256(&manifest_bytes),
            manifest_base64: base64::engine::general_purpose::STANDARD.encode(manifest_bytes),
            file_count: artifact_files.len(),
            total_size: artifact_files.iter().map(|file| file.size).sum(),
            files: artifact_files,
        })
    } else {
        None
    };
    let workspace_bytes = pack_workspace(bundle, validated)?;
    let routes = validated_routes(all_routes)?;
    let instance_snapshot = snapshot_report(bundle)?;
    let report = PortableBundleVerificationReport {
        format_version: bundle.index.version,
        bundle_sha256: job.transport_digest.clone(),
        profile: bundle.index.profile.clone(),
        root_contract_ref: validated.contract_ref.to_string(),
        application_ref: validated.application_ref.to_string(),
        derivation_refs: bundle.index.derivations.clone(),
        requirement_ids: validated
            .contract
            .requirements
            .iter()
            .map(|requirement| requirement.id.clone())
            .collect(),
        http_observations: if validated.contract.requirements.iter().any(|requirement| {
            requirement.verifier == ato_formation::authoring::HTTP_CONTRACT_VERIFIER
                && requirement.port.as_deref() != Some(surface.port.as_str())
        }) {
            validated
                .contract
                .requirements
                .iter()
                .filter(|requirement| {
                    requirement.verifier == ato_formation::authoring::HTTP_CONTRACT_VERIFIER
                })
                .cloned()
                .collect()
        } else {
            Vec::new()
        },
        required_bindings: validated
            .application
            .bindings
            .iter()
            .map(|binding| PortableBindingReport {
                id: binding.id.clone(),
                protocol: binding.protocol.clone(),
                required: binding.required,
                environment: application_binding_environment_name(binding),
            })
            .collect(),
        static_derivation_ref: static_route.map(|route| route.derivation_ref.to_string()),
        title: validated.application.title.clone(),
        surface: PortableSurfaceReport {
            kind: validated
                .derivation
                .native_surface
                .as_ref()
                .map(|native| native.surface.kind()),
            profile: validated
                .derivation
                .native_surface
                .as_ref()
                .map(|native| native.surface.profile()),
            id: surface.id.clone(),
            port: surface.port.clone(),
            path: surface.path.clone(),
            artifact_ref: surface.artifact_ref.clone(),
            entry: surface.entry.clone(),
            spa_fallback: surface.spa_fallback,
        },
        artifact,
        instance_snapshot,
        routes,
        workspace: PortableWorkspaceReport {
            tree_ref: validated.tree_ref.to_string(),
            artifact_digest: bundle_sha256(&workspace_bytes),
            artifact_base64: None,
            file_count: validated.tree.entries.len(),
            total_size: validated.tree.entries.iter().map(|entry| entry.size).sum(),
        },
        object_count: bundle.index.objects.len(),
        decoded_size,
        validation: ValidationStatus { status: "valid" },
    };
    Ok((report, Some(workspace_bytes)))
}

/// Build the report with the workspace tar inline in the ack payload.
#[cfg(test)]
fn report(
    job: &ValidationJob,
    bundle: &ato_objects::PortableApplicationBundle,
    validated: &[ValidatedPortableApplication],
    decoded_size: u64,
) -> Result<PortableBundleVerificationReport> {
    let (mut report, workspace_bytes) =
        report_with_workspace_bytes(job, bundle, validated, decoded_size)?;
    if let Some(workspace_bytes) = workspace_bytes {
        report.workspace.artifact_base64 =
            Some(base64::engine::general_purpose::STANDARD.encode(&workspace_bytes));
    }
    Ok(report)
}

fn snapshot_content_refs(snapshot: &InstanceSnapshotV1) -> impl Iterator<Item = &str> {
    snapshot
        .resources
        .iter()
        .map(|resource| resource.content_ref.as_str())
        .chain(
            snapshot
                .assets
                .iter()
                .map(|asset| asset.content_ref.as_str()),
        )
}

fn snapshot_report(
    bundle: &ato_objects::PortableApplicationBundle,
) -> Result<Option<PortableInstanceSnapshotReport>> {
    let Some((snapshot_ref, snapshot)) = validated_snapshot(bundle)? else {
        return Ok(None);
    };
    let resources = snapshot
        .resources
        .into_iter()
        .map(|resource| {
            let reference = ato_computation::ContentRef::parse(&resource.content_ref)?;
            let descriptor = bundle
                .descriptor(&reference)
                .context("snapshot resource descriptor missing after validation")?;
            Ok(PortableInstanceSnapshotResourceReport {
                slot: resource.slot,
                protocol: resource.protocol,
                content_ref: resource.content_ref,
                size: descriptor.size,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let assets = snapshot
        .assets
        .into_iter()
        .map(|asset| PortableInstanceSnapshotAssetReport {
            alias: asset.alias,
            content_ref: asset.content_ref,
            filename: asset.filename,
            content_type: asset.content_type,
            size: asset.size,
        })
        .collect();
    Ok(Some(PortableInstanceSnapshotReport {
        snapshot_ref,
        resources,
        assets,
        asset_bindings: snapshot.asset_bindings,
    }))
}

#[cfg(test)]
pub(crate) mod tests_support {
    pub(crate) fn route_reports(
        validated: &[crate::ValidatedPortableApplication],
    ) -> anyhow::Result<Vec<super::PortableRouteReport>> {
        super::validated_routes(validated)
    }
}

fn validated_routes(
    validated: &[ValidatedPortableApplication],
) -> Result<Vec<PortableRouteReport>> {
    validated
        .iter()
        .map(|route| {
            let state = route
                .derivation
                .state
                .first()
                .map(|state| PortableStateReport {
                    state_key: state.id.clone(),
                    protocol: state.protocol.clone(),
                    mount_target: state.mount.clone(),
                    access: match state.access {
                        StateAccess::ReadOnly => "read_only",
                        StateAccess::ReadWrite => "read_write",
                    },
                });
            if route.realization == PortableRealizationKind::OciServiceGroup {
                let surface = route
                    .derivation
                    .ports
                    .iter()
                    .find(|port| port.protocol == HTTP_PROTOCOL)
                    .context("service group omitted its Surface Port")?;
                return Ok(PortableRouteReport {
                    session_surface: None,
                    native_surface: None,
                    native_ports: None,
                    derivation_ref: route.derivation_ref.to_string(),
                    realization: "oci_service_group",
                    runtimes: route.derivation.runtimes.clone(),
                    argv: Vec::new(),
                    cwd: String::new(),
                    env: BTreeMap::new(),
                    port: surface.id.clone(),
                    guest_port: None,
                    host: route.derivation.requirements.host.clone(),
                    startup: route.derivation.requirements.startup.clone(),
                    model_sets: model_set_reports(route),
                    state,
                    services: route
                        .derivation
                        .steps
                        .iter()
                        .map(|step| {
                            Ok(PortableServiceReport {
                                name: step.id.clone(),
                                input_ids: step
                                    .runtimes
                                    .get(ato_ipc::oci_component_inputs::OCI_INPUT_IDS_RUNTIME)
                                    .map(|raw| {
                                        ato_ipc::oci_component_inputs::parse_input_ids(raw)
                                            .map_err(anyhow::Error::msg)
                                    })
                                    .transpose()?,
                                runtimes: step.runtimes.clone(),
                                argv: step.argv.clone(),
                                cwd: step.cwd.clone(),
                                env: step.env.clone(),
                                ports: route
                                    .derivation
                                    .ports
                                    .iter()
                                    .filter(|port| port.from == step.id)
                                    .map(|port| {
                                        Ok(PortableServicePortReport {
                                            id: port.id.clone(),
                                            guest_port: port
                                                .guest_port
                                                .context("service Port omitted its guest port")?,
                                            exposure: if port.id == surface.id {
                                                "surface"
                                            } else {
                                                "internal"
                                            },
                                            client_address_transport: port.client_address_transport,
                                        })
                                    })
                                    .collect::<Result<_>>()?,
                                state: step.state.clone(),
                                bindings: step.bindings.clone(),
                            })
                        })
                        .collect::<Result<_>>()?,
                });
            }
            let step = route
                .derivation
                .steps
                .first()
                .context("route omitted step")?;
            let port = route
                .derivation
                .ports
                .iter()
                .find(|port| port.id == route.application.surfaces[0].port)
                .context("route omitted port")?;
            Ok(PortableRouteReport {
                session_surface: route
                    .derivation
                    .native_surface
                    .as_ref()
                    .map(|adapter| -> Result<_> {
                        ato_runtime_attempt::native_launch::NativeLaunchDeclaration::new(
                            route.derivation_ref.to_string(),
                            adapter.clone(),
                        )?
                        .with_ports(route.derivation.ports.clone())?
                        .session_surface_descriptor(
                            &route
                                .application
                                .surfaces
                                .first()
                                .context("native route omitted authored Surface")?
                                .id,
                        )
                    })
                    .transpose()?,
                native_surface: route.derivation.native_surface.clone(),
                native_ports: route
                    .derivation
                    .native_surface
                    .as_ref()
                    .map(|_| route.derivation.ports.clone()),
                derivation_ref: route.derivation_ref.to_string(),
                realization: match route.realization {
                    PortableRealizationKind::StaticWeb => "static_web",
                    PortableRealizationKind::LocalProcess => "process",
                    // Old control planes must refuse rather than discard the
                    // native declaration and launch this as an ordinary Web OCI.
                    PortableRealizationKind::OciContainer
                        if route.derivation.native_surface.is_some() =>
                    {
                        "native_oci_container"
                    }
                    PortableRealizationKind::OciContainer => "oci",
                    PortableRealizationKind::OciServiceGroup => "oci_service_group",
                    PortableRealizationKind::ProcessServiceGroup => "process_service_group",
                    PortableRealizationKind::NativeDesktop => "native_desktop",
                },
                runtimes: route.derivation.runtimes.clone(),
                argv: step.argv.clone(),
                cwd: step.cwd.clone(),
                env: step.env.clone(),
                port: port.id.clone(),
                guest_port: port.guest_port,
                state,
                services: Vec::new(),
                host: route.derivation.requirements.host.clone(),
                startup: route.derivation.requirements.startup.clone(),
                model_sets: model_set_reports(route),
            })
        })
        .collect()
}

fn model_set_reports(route: &ValidatedPortableApplication) -> Vec<PortableModelSetReport> {
    route
        .model_sets
        .iter()
        .map(|set| PortableModelSetReport {
            input_id: set.input_id.clone(),
            content_ref: set.reference.clone(),
            object_count: set.manifest.objects.len(),
            total_bytes: set.manifest.total_bytes(),
        })
        .collect()
}

fn pack_workspace(
    bundle: &ato_objects::PortableApplicationBundle,
    route: &ValidatedPortableApplication,
) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    {
        let mut archive = tar::Builder::new(&mut bytes);
        for entry in &route.tree.entries {
            let reference = ato_computation::ContentRef::parse(&entry.content_ref)?;
            let contents = bundle.payload_bytes(&reference)?;
            let mut header = tar::Header::new_ustar();
            header.set_size(contents.len() as u64);
            header.set_mode(0o644);
            header.set_mtime(0);
            header.set_uid(0);
            header.set_gid(0);
            header.set_entry_type(tar::EntryType::Regular);
            archive.append_data(&mut header, &entry.path, Cursor::new(contents))?;
        }
        archive.finish()?;
    }
    Ok(bytes)
}

fn optional_static_route(
    validated: &[ValidatedPortableApplication],
) -> Result<Option<&ValidatedPortableApplication>> {
    let routes = validated
        .iter()
        .filter(|route| route.realization == PortableRealizationKind::StaticWeb)
        .collect::<Vec<_>>();
    match routes.as_slice() {
        [] => Ok(None),
        [route] => Ok(Some(*route)),
        _ => bail!(
            "portable hosted profile permits at most one static-web derivation; found {}",
            routes.len()
        ),
    }
}

/// Outcome of the separate workspace-artifact upload lane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkspaceUpload {
    Uploaded,
    /// The API predates the lane (404/405): fall back to the inline ack form.
    LegacyEndpoint,
}

struct HttpValidatorApi {
    client: Client,
    base_url: String,
    token: String,
    agent_id: HeaderValue,
}

impl HttpValidatorApi {
    fn new(base_url: &str, token: String, agent_id: String) -> Result<Self> {
        let parsed = reqwest::Url::parse(base_url).context("invalid validator API URL")?;
        if parsed.scheme() != "https" && parsed.host_str() != Some("localhost") {
            bail!("validator API must use HTTPS except for localhost");
        }
        if parsed.query().is_some() || parsed.fragment().is_some() {
            bail!("validator API URL cannot contain a query or fragment");
        }
        if token.trim().is_empty() {
            bail!("validator token cannot be empty");
        }
        Ok(Self {
            client: Client::builder()
                .timeout(Duration::from_secs(180))
                .build()?,
            base_url: base_url.trim_end_matches('/').to_owned(),
            token,
            agent_id: HeaderValue::from_str(&agent_id)?,
        })
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    fn resolved_url(&self, value: &str) -> String {
        if value.starts_with("https://") || value.starts_with("http://") {
            value.to_owned()
        } else {
            self.url(value)
        }
    }

    fn authenticated(&self, request: RequestBuilder) -> RequestBuilder {
        request.bearer_auth(&self.token)
    }

    fn claimed(&self, request: RequestBuilder, claim_id: &str) -> RequestBuilder {
        self.authenticated(request)
            .header("x-ato-validator-agent-id", self.agent_id.clone())
            .header("x-ato-validation-claim-id", claim_id)
    }

    fn claim(&self) -> Result<Option<ValidationJob>> {
        // Keep wire v3 claimable while the v4 queue is introduced. Version is
        // explicit so an older validator cannot accidentally claim v4 bytes.
        for version in [
            ato_objects::PORTABLE_APPLICATION_BUNDLE_VERSION_V4,
            ato_objects::PORTABLE_APPLICATION_BUNDLE_VERSION,
        ] {
            let response = self
                .authenticated(
                    self.client
                        .post(self.url("/v1/capsule-bundles/validation-jobs/claim"))
                        .json(&serde_json::json!({
                            "agent_id": self.agent_id.to_str().expect("validated agent id"),
                            "format_version": version
                        })),
                )
                .send()?;
            if response.status().as_u16() == 204 {
                continue;
            }
            return Ok(Some(
                decode_json::<ValidationJobEnvelope>(response, "validator claim")?.job,
            ));
        }
        Ok(None)
    }

    fn claim_runtime(&self) -> Result<Option<ValidationJob>> {
        let response = self
            .authenticated(
                self.client
                    .post(self.url("/v1/capsule-bundles/runtime-verification-jobs/claim"))
                    .json(&serde_json::json!({
                        "agent_id": self.agent_id.to_str().expect("validated agent id")
                    })),
            )
            .send()?;
        if response.status().as_u16() == 204 {
            return Ok(None);
        }
        Ok(Some(
            decode_json::<ValidationJobEnvelope>(response, "runtime verifier claim")?.job,
        ))
    }

    fn claim_export(&self) -> Result<Option<ExportJob>> {
        let response = self
            .authenticated(
                self.client
                    .post(self.url("/v1/portable-application-exports/jobs/claim"))
                    .json(&serde_json::json!({
                        "agent_id": self.agent_id.to_str().expect("validated agent id")
                    })),
            )
            .send()?;
        if response.status().as_u16() == 204 {
            return Ok(None);
        }
        Ok(Some(
            decode_json::<ExportJobEnvelope>(response, "portable export claim")?.job,
        ))
    }

    fn download(&self, job: &ValidationJob) -> Result<Vec<u8>> {
        let response = self
            .claimed(self.client.get(self.url(&job.download_url)), &job.claim_id)
            .send()?;
        decode_bytes(response, "bundle download")
    }

    fn download_export_source(&self, job: &ExportJob, download_url: &str) -> Result<Vec<u8>> {
        let response = self
            .claimed(
                self.client.get(self.resolved_url(download_url)),
                &job.claim_id,
            )
            .send()?;
        decode_bytes(response, "portable export source download")
    }

    /// A delivered static-materialization file travels on the same
    /// authenticated claim as the bundle source.
    fn download_static_source_file(&self, job: &ExportJob, download_url: &str) -> Result<Vec<u8>> {
        let response = self
            .claimed(
                self.client.get(self.resolved_url(download_url)),
                &job.claim_id,
            )
            .send()?;
        decode_bytes(response, "portable export static source download")
    }

    fn download_export_object(&self, job: &ExportJob, path: &str) -> Result<Vec<u8>> {
        let response = self
            .claimed(self.client.get(self.resolved_url(path)), &job.claim_id)
            .send()?;
        decode_bytes(response, "portable export capture download")
    }

    fn prepare_export_output(
        &self,
        job: &ExportJob,
        digest: &str,
        size: usize,
    ) -> Result<ExportOutputPreparation> {
        let path = format!(
            "/v1/portable-application-exports/jobs/{}/output/prepare",
            job.job_id
        );
        let response = self
            .claimed(
                self.client.post(self.url(&path)).json(&serde_json::json!({
                    "transport_digest": digest,
                    "size_bytes": size,
                })),
                &job.claim_id,
            )
            .send()?;
        decode_json(response, "portable export output prepare")
    }

    fn upload_export_output(
        &self,
        job: &ExportJob,
        prepared: &ExportOutputPreparation,
        bytes: Vec<u8>,
    ) -> Result<()> {
        let target = self.resolved_url(&prepared.upload_url);
        let mut request = self.client.put(target).body(bytes);
        for (name, value) in &prepared.upload_headers {
            request = request.header(name, value);
        }
        if !prepared.upload_direct {
            request = self.claimed(request, &job.claim_id);
        }
        let response = request.send()?;
        if !response.status().is_success() {
            bail!(
                "portable export output upload returned {}: {}",
                response.status(),
                response.text().unwrap_or_default()
            );
        }
        Ok(())
    }

    fn ack_export_uploaded(&self, job: &ExportJob) -> Result<()> {
        self.ack_export(job, &serde_json::json!({ "status": "uploaded" }))
    }

    fn ack_export_failed(&self, job: &ExportJob, failure_code: &str) -> Result<()> {
        self.ack_export(
            job,
            &serde_json::json!({
                "status": "failed",
                "failure_code": failure_code,
            }),
        )
    }

    fn ack_export(&self, job: &ExportJob, body: &serde_json::Value) -> Result<()> {
        let path = format!("/v1/portable-application-exports/jobs/{}/ack", job.job_id);
        let response = self
            .claimed(self.client.post(self.url(&path)).json(body), &job.claim_id)
            .send()?;
        if !response.status().is_success() {
            bail!(
                "portable export acknowledgement returned {}: {}",
                response.status(),
                response.text().unwrap_or_default()
            );
        }
        Ok(())
    }

    fn upload_blob(&self, job: &ValidationJob, digest: &str, bytes: &[u8]) -> Result<()> {
        self.upload_validation_blob(job, "blobs", digest, bytes)
    }

    fn upload_snapshot_blob(&self, job: &ValidationJob, digest: &str, bytes: &[u8]) -> Result<()> {
        self.upload_validation_blob(job, "snapshot-blobs", digest, bytes)
    }

    fn upload_validation_blob(
        &self,
        job: &ValidationJob,
        lane: &str,
        digest: &str,
        bytes: &[u8],
    ) -> Result<()> {
        let path = format!(
            "/v1/capsule-bundles/validation-jobs/{}/{lane}/{}",
            job.job_id, digest,
        );
        let response = self
            .claimed(
                self.client
                    .put(self.url(&path))
                    .header("content-type", "application/octet-stream")
                    .body(bytes.to_vec()),
                &job.claim_id,
            )
            .send()?;
        if !response.status().is_success() {
            bail!(
                "blob upload returned {}: {}",
                response.status(),
                response.text().unwrap_or_default()
            );
        }
        Ok(())
    }

    /// Upload the packed workspace tar for a claimed job.
    ///
    /// Returns `LegacyEndpoint` when the API does not expose the lane (404/405);
    /// that is the caller's signal to keep the artifact inline in the ack.
    fn upload_workspace(
        &self,
        job: &ValidationJob,
        digest: &str,
        bytes: &[u8],
    ) -> Result<WorkspaceUpload> {
        let path = format!(
            "/v1/capsule-bundles/validation-jobs/{}/workspace",
            job.job_id
        );
        let response = self
            .claimed(
                self.client
                    .put(self.url(&path))
                    .header("content-type", "application/octet-stream")
                    .header("x-ato-workspace-digest", digest)
                    .body(bytes.to_vec()),
                &job.claim_id,
            )
            .send()?;
        if response.status().is_success() {
            return Ok(WorkspaceUpload::Uploaded);
        }
        let status = response.status();
        if status == reqwest::StatusCode::NOT_FOUND
            || status == reqwest::StatusCode::METHOD_NOT_ALLOWED
        {
            return Ok(WorkspaceUpload::LegacyEndpoint);
        }
        bail!(
            "workspace upload returned {status}: {}",
            response.text().unwrap_or_default()
        );
    }

    fn ack_verified(
        &self,
        job: &ValidationJob,
        report: &PortableBundleVerificationReport,
    ) -> Result<()> {
        self.ack(job, &ValidationAck::Verified { report })
    }

    fn ack_rejected(&self, job: &ValidationJob, rejection_code: &str) -> Result<()> {
        self.ack(
            job,
            &ValidationAck::Rejected {
                rejection_code: rejection_code.to_owned(),
            },
        )
    }

    fn ack(&self, job: &ValidationJob, body: &ValidationAck<'_>) -> Result<()> {
        let path = format!("/v1/capsule-bundles/validation-jobs/{}/ack", job.job_id);
        let response = self
            .claimed(self.client.post(self.url(&path)).json(body), &job.claim_id)
            .send()?;
        if !response.status().is_success() {
            bail!(
                "validator ack returned {}: {}",
                response.status(),
                response.text().unwrap_or_default()
            );
        }
        Ok(())
    }

    fn observe(
        &self,
        job: &ValidationJob,
        port: &str,
        method: &str,
        path: &str,
    ) -> std::result::Result<HostedObservation, RetryableFailure> {
        let Some(observe_url) = job.observe_url.as_deref() else {
            return Err(RetryableFailure::terminal(
                "runtime job omitted observe_url",
            ));
        };
        let response = self
            .claimed(
                self.client.get(self.url(observe_url)).query(&[
                    ("port", port),
                    ("method", method),
                    ("path", path),
                ]),
                &job.claim_id,
            )
            .send()
            .map_err(|error| classify_send_error(&error))?;
        if let Some(failure) = classify_status(response.status(), response.headers()) {
            return Err(failure);
        }
        let wire = decode_json::<HostedObservationWire>(response, "hosted observation")
            .map_err(|error| RetryableFailure::terminal(format!("{error:#}")))?;
        Ok(HostedObservation {
            port: wire.port,
            method: wire.method,
            path: wire.path,
            status: wire.status,
            body: base64::engine::general_purpose::STANDARD
                .decode(wire.body_base64)
                .map_err(|error| {
                    RetryableFailure::terminal(format!(
                        "hosted observation body is not canonical base64: {error}"
                    ))
                })?,
        })
    }

    /// Tell the control plane that this attempt cannot be observed. The API
    /// terminalizes the attempt as `interrupted` (retryable by a wake) with our
    /// typed code — the app's Contract was never judged, so it must not be
    /// reported as failed.
    fn report_runtime_failure(&self, job: &ValidationJob, code: &str, message: &str) -> Result<()> {
        let path = format!(
            "/v1/capsule-bundles/runtime-verification-jobs/{}/fail",
            job.job_id
        );
        let response = self
            .claimed(
                self.client
                    .post(self.url(&path))
                    .json(&serde_json::json!({ "code": code, "message": message })),
                &job.claim_id,
            )
            .send()?;
        if !response.status().is_success() {
            bail!(
                "runtime verifier fail report returned {}",
                response.status()
            );
        }
        Ok(())
    }

    /// Request independent, server-owned publication evidence. The response
    /// body is deliberately not treated as a Contract observation or as proof:
    /// only the control plane's persisted evidence can satisfy publication.
    fn probe_ingress_protection(&self, job: &ValidationJob) -> Result<()> {
        let path = format!(
            "/v1/capsule-bundles/runtime-verification-jobs/{}/ingress-protection",
            job.job_id
        );
        let response = self
            .claimed(
                self.client
                    .post(self.url(&path))
                    .timeout(Duration::from_secs(8)),
                &job.claim_id,
            )
            .send()
            .map_err(|_| anyhow::anyhow!("probe transport failed"))?;
        ensure!(
            response.status().is_success(),
            "probe returned {}",
            response.status()
        );
        Ok(())
    }

    fn ack_runtime(
        &self,
        job: &ValidationJob,
        receipt: &ContractVerificationReceipt,
    ) -> Result<()> {
        let path = format!(
            "/v1/capsule-bundles/runtime-verification-jobs/{}/ack",
            job.job_id
        );
        let response = self
            .claimed(
                self.client
                    .post(self.url(&path))
                    .json(&serde_json::json!({ "receipt": receipt })),
                &job.claim_id,
            )
            .send()?;
        if !response.status().is_success() {
            bail!(
                "runtime verifier ack returned {}: {}",
                response.status(),
                response.text().unwrap_or_default()
            );
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ValidationJobEnvelope {
    job: ValidationJob,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportJobEnvelope {
    job: ExportJob,
}

/// The export source an `ExportJob` names.
///
/// The discriminator is explicit: a bundle and a static materialization are
/// different transports and neither is a fallback for the other.
#[derive(Debug)]
enum ExportSource {
    /// The source is already a portable bundle the API captured.
    Bundle {
        sha256: String,
        size_bytes: u64,
        download_url: String,
    },
    /// The source is the static materialization the Instance served.
    StaticMaterialization(StaticMaterializationSource),
}

/// The delivered static tree an export job names, file by file.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct StaticMaterializationSource {
    title: String,
    entry: String,
    spa_fallback: bool,
    tree_schema: u32,
    files: Vec<StaticSourceFile>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct StaticSourceFile {
    path: String,
    /// The media type the Instance served. The packer derives the portable
    /// tree's media type from the path with the one shared table, so this
    /// stays informational: it is parsed to keep the payload strict, not
    /// trusted as identity.
    #[allow(dead_code)]
    media_type: String,
    sha256: String,
    size_bytes: u64,
    download_url: String,
}

impl StaticMaterializationSource {
    /// The most files a static materialization may deliver.
    const MAX_FILES: usize = 2000;
    /// The interface's title bound, in characters.
    const MAX_TITLE_CHARS: usize = 120;

    /// Every descriptor-level rule the interface states, checked before a
    /// byte is downloaded.
    fn validate(&self) -> Result<()> {
        let title_chars = self.title.chars().count();
        if title_chars == 0 || title_chars > Self::MAX_TITLE_CHARS || self.title.trim().is_empty() {
            return Err(invalid_export_source(format!(
                "static_source.title must be 1..={} characters",
                Self::MAX_TITLE_CHARS
            )));
        }
        if self.files.is_empty() {
            return Err(invalid_export_source(
                "static_source.files must carry at least one file",
            ));
        }
        if self.files.len() > Self::MAX_FILES {
            return Err(invalid_export_source(format!(
                "static_source.files carries more than {} files",
                Self::MAX_FILES
            )));
        }
        let mut paths = BTreeSet::new();
        for file in &self.files {
            if !paths.insert(file.path.as_str()) {
                return Err(invalid_export_source(format!(
                    "static_source repeats the path `{}`",
                    file.path
                )));
            }
            validate_relative_path(&file.path).map_err(|_| {
                invalid_export_source(format!(
                    "static_source path `{}` is not a safe relative path",
                    file.path
                ))
            })?;
        }
        if !paths.contains(self.entry.as_str()) {
            return Err(invalid_export_source(
                "static_source.entry must name one of its files",
            ));
        }
        match self.tree_schema {
            1 | 2 => Ok(()),
            other => Err(invalid_export_source(format!(
                "static_source.tree_schema {other} is not 1 or 2"
            ))),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportJob {
    job_id: String,
    claim_id: String,
    #[allow(dead_code)]
    claim_expires_at: String,
    /// Explicit source discriminator; absent means the historical bundle
    /// source. Unknown values fail; they never fall back.
    #[serde(default)]
    source_kind: Option<String>,
    // `source_kind = "bundle"`: the captured portable bundle (today's
    // payload).
    #[serde(default)]
    source_bundle_sha256: Option<String>,
    #[serde(default)]
    source_size_bytes: Option<u64>,
    #[serde(default)]
    source_download_url: Option<String>,
    // `source_kind = "static_materialization"`: the served static tree.
    #[serde(default)]
    static_source: Option<StaticMaterializationSource>,
    #[allow(dead_code)]
    include_saved_data: bool,
    portability: PortableDependencyProfile,
    capture: Option<HostedInstanceCaptureV1>,
    capture_downloads: BTreeMap<String, String>,
}

impl ExportJob {
    /// Validate the payload's source discriminator and combination rules.
    fn export_source(&self) -> Result<ExportSource> {
        match self.source_kind.as_deref().unwrap_or("bundle") {
            "bundle" => {
                if self.static_source.is_some() {
                    return Err(invalid_export_source(
                        "a bundle source must not carry static_source",
                    ));
                }
                let sha256 = self.source_bundle_sha256.clone().ok_or_else(|| {
                    invalid_export_source("a bundle source requires source_bundle_sha256")
                })?;
                let size_bytes = self.source_size_bytes.ok_or_else(|| {
                    invalid_export_source("a bundle source requires source_size_bytes")
                })?;
                let download_url = self.source_download_url.clone().ok_or_else(|| {
                    invalid_export_source("a bundle source requires source_download_url")
                })?;
                Ok(ExportSource::Bundle {
                    sha256,
                    size_bytes,
                    download_url,
                })
            }
            "static_materialization" => {
                if self.source_bundle_sha256.is_some()
                    || self.source_size_bytes.is_some()
                    || self.source_download_url.is_some()
                {
                    return Err(invalid_export_source(
                        "a static_materialization source must not carry bundle source fields",
                    ));
                }
                let source = self.static_source.clone().ok_or_else(|| {
                    invalid_export_source("a static_materialization source requires static_source")
                })?;
                source.validate()?;
                Ok(ExportSource::StaticMaterialization(source))
            }
            other => Err(invalid_export_source(format!(
                "unknown source_kind `{other}`"
            ))),
        }
    }
}

/// A source descriptor the job payload itself cannot satisfy. The code is part
/// of the wire contract with the control plane and is acked verbatim.
fn invalid_export_source(detail: impl std::fmt::Display) -> anyhow::Error {
    anyhow::anyhow!("portable_export_source_invalid: {detail}")
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportOutputPreparation {
    #[allow(dead_code)]
    bundle_id: String,
    upload_url: String,
    upload_direct: bool,
    upload_headers: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ValidationJob {
    job_id: String,
    claim_id: String,
    #[allow(dead_code)]
    claim_expires_at: String,
    /// Remaining time before the control plane judges the attempt expired.
    /// Computed by the API from the job deadline so the agent needs no clock
    /// parsing of its own. Absent on an older API: the local cap below applies.
    #[serde(default)]
    retry_budget_ms: Option<u64>,
    bundle_id: String,
    transport_digest: String,
    size_bytes: u64,
    #[serde(default)]
    #[allow(dead_code)]
    claimed_parent_root: Option<String>,
    download_url: String,
    #[serde(default)]
    observe_url: Option<String>,
    #[serde(default)]
    selected_derivation_ref: Option<String>,
    #[serde(default)]
    run_id: Option<String>,
    #[serde(default)]
    lease_id: Option<String>,
    #[serde(default)]
    attempt_id: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    execution_id: Option<String>,
    #[serde(default)]
    realization: Option<String>,
    #[serde(default)]
    endpoint: Option<String>,
    #[serde(default)]
    execution_evidence: Option<VerificationExecutionEvidence>,
    #[serde(default)]
    instance_snapshot_ref: Option<String>,
    /// Public fixed-TCP endpoints for observations that are not HTTP, by
    /// logical Port. Supplied by the control plane; an observation that needs
    /// one of these and does not find it stays unobserved.
    #[serde(default)]
    tcp_endpoints: Vec<HostedTcpEndpoint>,
}

/// One public fixed-TCP endpoint of the Run being observed.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct HostedTcpEndpoint {
    /// The logical Port this address serves.
    port: String,
    /// `host:port` the observation connects to.
    address: String,
}

/// The address a TCP observation connects to, resolved once.
fn endpoint_address(value: &str) -> Option<std::net::SocketAddr> {
    use std::net::ToSocketAddrs;
    let (host, port) = value.rsplit_once(':')?;
    let port = port.parse::<u16>().ok()?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    (host, port).to_socket_addrs().ok()?.next()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct HostedObservationWire {
    port: String,
    method: String,
    path: String,
    status: u16,
    body_base64: String,
    #[allow(dead_code)]
    instance_id: String,
}

/// Why one HTTP call could not produce a verdict, and whether waiting could
/// change that. The distinction is the whole point: a surface that is briefly
/// unreachable is not the app's failure, and it must not be recorded as one.
#[derive(Debug)]
struct RetryableFailure {
    retryable: bool,
    retry_after: Option<Duration>,
    reason: String,
}

impl RetryableFailure {
    fn terminal(reason: impl Into<String>) -> Self {
        Self {
            retryable: false,
            retry_after: None,
            reason: reason.into(),
        }
    }

    fn retryable(reason: impl Into<String>, retry_after: Option<Duration>) -> Self {
        Self {
            retryable: true,
            retry_after,
            reason: reason.into(),
        }
    }
}

/// The header the relay uses to ask for a pause, parsed without a date library:
/// it is either delta-seconds or an HTTP-date we do not need to honour exactly.
fn retry_after_from(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let raw = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?;
    let seconds = raw.trim().parse::<u64>().ok()?;
    Some(Duration::from_secs(seconds.min(30)))
}

fn classify_status(
    status: reqwest::StatusCode,
    headers: &reqwest::header::HeaderMap,
) -> Option<RetryableFailure> {
    if status.is_success() {
        return None;
    }
    let code = status.as_u16();
    let retryable = matches!(code, 408 | 425 | 429) || status.is_server_error();
    Some(if retryable {
        RetryableFailure::retryable(
            format!("relay returned {status}"),
            retry_after_from(headers),
        )
    } else {
        RetryableFailure::terminal(format!("relay returned {status}"))
    })
}

fn classify_send_error(error: &reqwest::Error) -> RetryableFailure {
    // Timeouts and connection failures mean "try again while the surface comes
    // up"; anything else (bad request construction) will not improve.
    if error.is_timeout() || error.is_connect() || error.is_request() {
        RetryableFailure::retryable(format!("relay transport error: {error}"), None)
    } else {
        RetryableFailure::terminal(format!("relay request failed: {error}"))
    }
}

fn retry_deadline(job: &ValidationJob, fallback: Duration) -> Instant {
    let budget = job
        .retry_budget_ms
        .map(|ms| Duration::from_millis(ms.min(10 * 60_000)))
        .unwrap_or(fallback);
    Instant::now() + budget
}

/// Retry a relay call that may be transiently unavailable. Bounded by the
/// job's remaining budget: after that, the attempt is reported as abandoned
/// rather than retried forever. No unbounded loop, no fixed sleep storm.
fn with_retry<T>(
    deadline: Instant,
    mut attempt: impl FnMut() -> Result<T, RetryableFailure>,
) -> Result<T, RetryableFailure> {
    let mut backoff = Duration::from_millis(250);
    loop {
        match attempt() {
            Ok(value) => return Ok(value),
            Err(failure) if !failure.retryable => return Err(failure),
            Err(failure) => {
                let pause = failure
                    .retry_after
                    .unwrap_or(backoff)
                    .min(Duration::from_secs(5));
                if Instant::now() + pause >= deadline {
                    return Err(RetryableFailure {
                        retryable: true,
                        retry_after: None,
                        reason: format!("{} (retry budget exhausted)", failure.reason),
                    });
                }
                thread::sleep(pause);
                backoff = (backoff * 2).min(Duration::from_secs(5));
            }
        }
    }
}

/// One attempt at a certificate endpoint, and the whole budget one TLS
/// observation may spend before it is decided as failed.
const TLS_PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const TLS_OBSERVATION_BUDGET: Duration = Duration::from_secs(30);

/// Probe a certificate endpoint until it answers or its budget is spent.
///
/// Only a failure that waiting can change is asked again: a listener that is
/// still coming up refuses or presents nothing. No route to the address and a
/// spent attempt timeout are answers about where this agent runs; repeating
/// them only delays every other observation of the job.
fn observe_tls_within(
    deadline: Instant,
    mut probe: impl FnMut(Duration) -> Result<ato_tls_observe::TlsFacts, ato_tls_observe::TlsProbeError>,
) -> Result<ato_tls_observe::TlsFacts, ato_tls_observe::TlsProbeError> {
    use ato_tls_observe::TlsProbeFailureClass as Class;
    let mut backoff = Duration::from_millis(250);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        // The probe rejects a zero budget; the last attempt still runs.
        let timeout = TLS_PROBE_TIMEOUT.min(remaining.max(Duration::from_millis(1)));
        let error = match probe(timeout) {
            Ok(facts) => return Ok(facts),
            Err(error) => error,
        };
        let may_change = matches!(
            error.class(),
            Class::Refused | Class::ConnectFailed | Class::NoCertificate
        );
        if !may_change || Instant::now() + backoff >= deadline {
            return Err(error);
        }
        thread::sleep(backoff);
        backoff = (backoff * 2).min(Duration::from_secs(5));
    }
}

struct HostedObservation {
    port: String,
    method: String,
    path: String,
    status: u16,
    body: Vec<u8>,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum ValidationAck<'a> {
    Verified {
        report: &'a PortableBundleVerificationReport,
    },
    Rejected {
        rejection_code: String,
    },
}

fn decode_json<T: for<'de> Deserialize<'de>>(response: Response, operation: &str) -> Result<T> {
    let status = response.status();
    if !status.is_success() {
        bail!(
            "{operation} returned {status}: {}",
            response.text().unwrap_or_default()
        );
    }
    response
        .json()
        .with_context(|| format!("{operation} returned malformed JSON"))
}

fn decode_bytes(response: Response, operation: &str) -> Result<Vec<u8>> {
    let status = response.status();
    if !status.is_success() {
        bail!(
            "{operation} returned {status}: {}",
            response.text().unwrap_or_default()
        );
    }
    Ok(response.bytes()?.to_vec())
}

fn classify_rejection(error: &anyhow::Error) -> &'static str {
    let message = format!("{error:#}");
    // The runtime policy codes are stable and must survive classification
    // verbatim; folding them into `unsupported_version` would lose the
    // "not patched" statement the uploader and the API need.
    if message.contains("runtime_version_not_patched") {
        "runtime_version_not_patched"
    } else if message.contains("runtime_version_unverifiable") {
        "runtime_version_unverifiable"
    } else if message.contains("digest") || message.contains("identity") {
        "hash_mismatch"
    } else if message.contains("closure") || message.contains("unreachable") {
        "unreachable_objects"
    } else if message.contains("version") || message.contains("profile") {
        "unsupported_version"
    } else if message.contains("size") || message.contains("too many") {
        "excessive_decoded_size"
    } else {
        "validator_failed"
    }
}

fn classify_export_failure(error: &anyhow::Error) -> &'static str {
    let message = format!("{error:#}");
    if message.contains("portable_export_source_invalid") {
        "portable_export_source_invalid"
    } else if message.contains("dependency unavailable") {
        "portable_export_dependency_unavailable"
    } else if message.contains("digest") || message.contains("size") {
        "portable_export_integrity_failure"
    } else if message.contains("offline OCI") {
        "portable_export_offline_incomplete"
    } else if message.contains("snapshot") || message.contains("capture") {
        "portable_export_snapshot_invalid"
    } else {
        "portable_export_failed"
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use super::*;

    fn probe_error(address: std::net::SocketAddr) -> ato_tls_observe::TlsProbeError {
        ato_tls_observe::observe_tls(
            address,
            "mail.example",
            ato_tls_observe::TlsStart::Implicit,
            Duration::from_millis(500),
            ato_tls_observe::TrustAnchors::PublicRoots,
        )
        .expect_err("the fixture address presents no certificate")
    }

    fn refused() -> ato_tls_observe::TlsProbeError {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        probe_error(address)
    }

    /// Accepts and never speaks: the probe spends its attempt timeout.
    fn timed_out() -> ato_tls_observe::TlsProbeError {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let error = probe_error(address);
        drop(listener);
        error
    }

    /// The selfhost incident: every probe failure used to be retried until
    /// the job's deadline. A failure that asking again cannot change is
    /// decided after one attempt.
    #[test]
    fn a_tls_failure_that_waiting_cannot_change_is_decided_after_one_attempt() {
        let error = timed_out();
        assert_eq!(error.class().as_str(), "timeout");
        let mut attempts = 0;
        let mut failure = Some(error);
        let started = Instant::now();
        let result = observe_tls_within(started + Duration::from_secs(600), |_| {
            attempts += 1;
            Err(failure.take().expect("asked again"))
        });
        assert_eq!(result.unwrap_err().class().as_str(), "timeout");
        assert_eq!(attempts, 1);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn a_refused_tls_endpoint_is_retried_only_inside_its_own_budget() {
        let mut attempts = 0;
        let started = Instant::now();
        let result = observe_tls_within(started + Duration::from_millis(700), |timeout| {
            attempts += 1;
            assert!(timeout <= TLS_PROBE_TIMEOUT && !timeout.is_zero());
            Err(refused())
        });
        assert_eq!(result.unwrap_err().class().as_str(), "refused");
        assert!(attempts >= 2, "a listener still coming up is asked again");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn an_elapsed_budget_still_makes_one_bounded_attempt() {
        let mut attempts = 0;
        let result = observe_tls_within(Instant::now(), |timeout| {
            attempts += 1;
            assert!(!timeout.is_zero());
            Err(refused())
        });
        assert!(result.is_err());
        assert_eq!(attempts, 1);
    }

    #[test]
    fn every_job_outcome_has_a_one_line_summary() {
        assert_eq!(
            ValidatorRunOutcome::HostedVerified {
                bundle_id: "bnd_1".to_owned(),
                fully_satisfied: false,
            }
            .summary(),
            "hosted-verified bundle=bnd_1 fully_satisfied=false"
        );
        assert_eq!(
            ValidatorRunOutcome::HostedAbandoned {
                bundle_id: "bnd_1".to_owned(),
                failure_code: "observation_unreachable".to_owned(),
            }
            .summary(),
            "hosted-abandoned bundle=bnd_1 code=observation_unreachable"
        );
    }
    use crate::instance_snapshot::{
        DATA_JSON_PROTOCOL, INSTANCE_SNAPSHOT_SCHEMA, InstanceSnapshotAssetV1,
        InstanceSnapshotResourceV1, attach_instance_snapshot,
    };
    use crate::portability_export::repack_portable_dependencies;
    use crate::{PortableRealizationKind, build_multi_derivation_bundle, build_static_bundle};
    use ato_objects::PortableDependencyProfile;

    #[test]
    fn route_report_carries_validated_filesystem_state_without_host_paths() {
        let source =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/interop-multi-derivation");
        let (_, bundle) = build_multi_derivation_bundle(&source, "State report").unwrap();
        let mut route =
            validate_bytes_all(&ato_objects::encode_portable_application_bundle(&bundle).unwrap())
                .unwrap()
                .1
                .into_iter()
                .find(|route| route.realization == PortableRealizationKind::LocalProcess)
                .unwrap();
        route
            .derivation
            .state
            .push(ato_formation::authoring::BoundState {
                id: "data".to_owned(),
                protocol: ato_formation::authoring::STATE_FILESYSTEM_PROTOCOL.to_owned(),
                mount: "/data".to_owned(),
                access: StateAccess::ReadWrite,
                save: None,
                mount_required: None,
            });
        let report = validated_routes(&[route]).unwrap().remove(0);
        assert_eq!(report.state.as_ref().unwrap().state_key, "data");
        assert_eq!(report.state.as_ref().unwrap().mount_target, "/data");
        assert_eq!(report.state.as_ref().unwrap().access, "read_write");
        assert!(!serde_json::to_string(&report).unwrap().contains("/.ato/"));
        assert!(serde_json::to_value(&report).unwrap().get("host").is_none());
    }

    #[test]
    fn route_report_projects_the_verified_model_set() {
        let source =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/portable-model-set-probe");
        let (_, bundle) = crate::build_authored_bundle_v2(&source).unwrap();
        let routes = crate::validate_all_derivations(&bundle).unwrap();
        let report = validated_routes(&routes).unwrap().remove(0);
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["model_sets"][0]["input_id"], "models");
        assert_eq!(
            json["model_sets"][0]["content_ref"],
            routes[0].model_sets[0].reference
        );
        assert_eq!(json["model_sets"][0]["object_count"], 2);
        assert_eq!(json["model_sets"][0]["total_bytes"], 1_048_596);
        assert!(json["host"].is_object());
    }

    #[test]
    fn route_report_projects_the_canonical_host_condition_unchanged() {
        let source =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/interop-multi-derivation");
        let (_, bundle) = build_multi_derivation_bundle(&source, "Host report").unwrap();
        let mut route =
            validate_bytes_all(&ato_objects::encode_portable_application_bundle(&bundle).unwrap())
                .unwrap()
                .1
                .into_iter()
                .find(|route| route.realization == PortableRealizationKind::LocalProcess)
                .unwrap();
        let host: ato_formation::requirements::HostRequirement =
            serde_json::from_value(serde_json::json!({
                "os": "linux", "arch": "x86_64", "min_memory_mib": 30000,
                "accelerators": [{ "vendor": "nvidia", "count": 1, "min_vram_mib": 16000 }]
            }))
            .unwrap();
        route.derivation.requirements.host = Some(host.clone());
        let report = validated_routes(&[route]).unwrap().remove(0);
        assert_eq!(
            serde_json::to_value(&report).unwrap()["host"],
            serde_json::to_value(&host).unwrap()
        );
    }

    #[test]
    fn report_contains_portable_identity_and_static_artifact() {
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/interop-static-k");
        let (bytes, bundle) = build_static_bundle(&source, "Ato portability proof").unwrap();
        let (_, validated) = validate_bytes_all(&bytes).unwrap();
        let job = ValidationJob {
            job_id: "bvj_test".to_owned(),
            claim_id: "claim".to_owned(),
            claim_expires_at: "2026-09-16T00:00:00Z".to_owned(),
            retry_budget_ms: None,
            bundle_id: "bnd_01TEST".to_owned(),
            transport_digest: bundle_sha256(&bytes),
            size_bytes: bytes.len() as u64,
            claimed_parent_root: None,
            download_url: "/bundle".to_owned(),
            observe_url: None,
            selected_derivation_ref: None,
            run_id: None,
            lease_id: None,
            attempt_id: None,
            execution_id: None,
            realization: None,
            endpoint: None,
            execution_evidence: None,
            instance_snapshot_ref: None,
            tcp_endpoints: Vec::new(),
        };
        let report = report(&job, &bundle, &validated, bytes.len() as u64).unwrap();
        assert_eq!(report.format_version, 3);
        assert_eq!(report.profile, "ato.portable-application/1");
        assert_eq!(report.root_contract_ref, bundle.index.root_contract_ref);
        assert_eq!(report.derivation_refs, bundle.index.derivations);
        assert_eq!(report.artifact.as_ref().unwrap().files.len(), 2);
        let wire = serde_json::to_value(&report).unwrap();
        assert!(wire["surface"].get("kind").is_none());
        assert!(wire["surface"].get("profile").is_none());
        assert!(wire["routes"][0].get("native_surface").is_none());
        assert!(wire["routes"][0].get("session_surface").is_none());
    }

    #[test]
    fn workspace_artifact_above_the_inline_bound_is_uploaded_separately() {
        assert_eq!(WORKSPACE_INLINE_MAX_BYTES, 8 * 1024 * 1024);
        // At or below the bound the artifact stays inline (unchanged behavior).
        assert_eq!(
            workspace_artifact_transport(0),
            WorkspaceArtifactTransport::Inline
        );
        assert_eq!(
            workspace_artifact_transport(WORKSPACE_INLINE_MAX_BYTES),
            WorkspaceArtifactTransport::Inline
        );
        // One byte past the bound takes the separate binary upload lane.
        assert_eq!(
            workspace_artifact_transport(WORKSPACE_INLINE_MAX_BYTES + 1),
            WorkspaceArtifactTransport::Separate
        );
    }

    #[test]
    fn separate_workspace_upload_ack_omits_the_inline_base64() {
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/interop-static-k");
        let (bytes, bundle) = build_static_bundle(&source, "Ato workspace transport").unwrap();
        let (_, validated) = validate_bytes_all(&bytes).unwrap();
        let job = ValidationJob {
            job_id: "bvj_workspace".to_owned(),
            claim_id: "claim".to_owned(),
            claim_expires_at: "2026-10-29T00:00:00Z".to_owned(),
            retry_budget_ms: None,
            bundle_id: "bnd_01WORKSPACE".to_owned(),
            transport_digest: bundle_sha256(&bytes),
            size_bytes: bytes.len() as u64,
            claimed_parent_root: None,
            download_url: "/bundle".to_owned(),
            observe_url: None,
            selected_derivation_ref: None,
            run_id: None,
            lease_id: None,
            attempt_id: None,
            execution_id: None,
            realization: None,
            endpoint: None,
            execution_evidence: None,
            instance_snapshot_ref: None,
            tcp_endpoints: Vec::new(),
        };

        // Inline path (report()): base64 present in the ack, as before this change.
        let inline = report(&job, &bundle, &validated, bytes.len() as u64).unwrap();
        assert!(inline.workspace.artifact_base64.is_some());
        let inline_wire =
            serde_json::to_value(ValidationAck::Verified { report: &inline }).unwrap();
        assert!(inline_wire["report"]["workspace"]["artifact_base64"].is_string());

        // Separate path: artifact_base64 is omitted and artifact_digest is exactly
        // the digest the upload lane presents as x-ato-workspace-digest.
        let (separate, workspace_bytes) =
            report_with_workspace_bytes(&job, &bundle, &validated, bytes.len() as u64).unwrap();
        let workspace_bytes = workspace_bytes.unwrap();
        assert_eq!(
            separate.workspace.artifact_digest,
            bundle_sha256(&workspace_bytes)
        );
        assert!(separate.workspace.artifact_base64.is_none());
        let separate_wire =
            serde_json::to_value(ValidationAck::Verified { report: &separate }).unwrap();
        assert!(
            separate_wire["report"]["workspace"]
                .get("artifact_base64")
                .is_none()
        );
        // Only the removed field differs: every other ack byte stays identical.
        let mut inline_without_base64 = inline_wire;
        inline_without_base64["report"]["workspace"]
            .as_object_mut()
            .unwrap()
            .remove("artifact_base64");
        assert_eq!(inline_without_base64, separate_wire);
    }

    #[test]
    fn native_report_names_the_surface_profile_and_exact_private_observations() {
        for (pixel, kind, profile) in [
            (
                false,
                "terminal",
                ato_ipc::session_surface::TERMINAL_SURFACE_PROFILE,
            ),
            (
                true,
                "pixel_stream",
                ato_ipc::session_surface::PIXEL_STREAM_PROFILE,
            ),
        ] {
            let bundle = crate::native_surface_tests::fixture(pixel);
            let bytes = ato_objects::encode_portable_application_bundle(&bundle).unwrap();
            let (_, validated) = validate_bytes_all(&bytes).unwrap();
            let job: ValidationJob = serde_json::from_value(serde_json::json!({
                "job_id":"bvj_native", "claim_id":"claim", "claim_expires_at":"2026-10-24T00:00:00Z",
                "bundle_id":"bnd_native", "transport_digest":bundle_sha256(&bytes),
                "size_bytes":bytes.len(), "download_url":"/bundle"
            })).unwrap();
            let report = report(&job, &bundle, &validated, bytes.len() as u64).unwrap();
            assert_eq!(report.surface.kind, Some(kind));
            assert_eq!(report.surface.profile, Some(profile));
            assert_eq!(report.surface.port, "app.native");
            assert_eq!(report.http_observations.len(), 1);
            assert_eq!(
                report.http_observations[0].port.as_deref(),
                Some("app.probe")
            );
            assert_eq!(report.routes[0].realization, "native_oci_container");
            let mut spec = ato_ipc::runtime_launch::RuntimeLaunchSpecV1::parse(include_str!(
                "../../../lib/ipc/tests/fixtures/runtime-launch-spec-v1/fastapi-oci.json"
            ))
            .unwrap();
            let ato_ipc::runtime_launch::LaunchRealizationV1::Oci(oci) = &mut spec.realization
            else {
                unreachable!()
            };
            report.routes[0].lower_native_surface(oci).unwrap();
            let declaration = ato_runtime_attempt::native_launch::NativeLaunchDeclaration::decode(
                oci.native_surface.as_ref().unwrap(),
            )
            .unwrap();
            assert_eq!(declaration.derivation_ref, report.routes[0].derivation_ref);
            assert_eq!(declaration.ports, report.routes[0].native_ports);
            let descriptor = report.routes[0].session_surface.as_ref().unwrap();
            declaration
                .validate_selection(&report.routes[0].derivation_ref, descriptor)
                .unwrap();
            assert_eq!(descriptor.surface_id(), Some(report.surface.id.as_str()));
            let wire = serde_json::to_value(descriptor).unwrap();
            if pixel {
                assert_eq!(
                    wire["viewport"],
                    serde_json::json!({"width":640,"height":480})
                );
            } else {
                assert_eq!(wire["capabilities"]["cols"], 80);
                assert_eq!(wire["capabilities"]["rows"], 24);
            }
            assert_eq!(
                Some(&declaration.adapter),
                report.routes[0].native_surface.as_ref()
            );
            assert!(report.routes[0].lower_native_surface(oci).is_err());
            oci.native_surface = None;
            let mut wrong = report.routes[0].clone();
            wrong.realization = "oci";
            assert!(wrong.lower_native_surface(oci).is_err());
            wrong = report.routes[0].clone();
            wrong.derivation_ref = "sha256:invalid".to_owned();
            assert!(wrong.lower_native_surface(oci).is_err());
            assert!(oci.native_surface.is_none());

            assert_eq!(report.root_contract_ref, bundle.index.root_contract_ref);
        }
    }

    #[test]
    fn v4_report_preserves_contract_and_derivation_refs() {
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/interop-static-k");
        let (_, original) = build_static_bundle(&source, "Ato portability proof").unwrap();
        let (bytes, bundle) = repack_portable_dependencies(
            &original,
            PortableDependencyProfile::Cached,
            &BTreeMap::new(),
        )
        .unwrap();
        let (_, validated) = validate_bytes_all(&bytes).unwrap();
        let job = ValidationJob {
            job_id: "bvj_v4".to_owned(),
            claim_id: "claim".to_owned(),
            claim_expires_at: "2026-09-16T00:00:00Z".to_owned(),
            retry_budget_ms: None,
            bundle_id: "bnd_01V4".to_owned(),
            transport_digest: bundle_sha256(&bytes),
            size_bytes: bytes.len() as u64,
            claimed_parent_root: None,
            download_url: "/bundle".to_owned(),
            observe_url: None,
            selected_derivation_ref: None,
            run_id: None,
            lease_id: None,
            attempt_id: None,
            execution_id: None,
            realization: None,
            endpoint: None,
            execution_evidence: None,
            instance_snapshot_ref: None,
            tcp_endpoints: Vec::new(),
        };
        let report = report(&job, &bundle, &validated, bytes.len() as u64).unwrap();
        assert_eq!(report.format_version, 4);
        assert_eq!(report.profile, "ato.portable-application/2");
        assert_eq!(report.root_contract_ref, original.index.root_contract_ref);
        assert_eq!(report.derivation_refs, original.index.derivations);
        assert!(report.instance_snapshot.is_none());
    }

    #[test]
    fn v4_report_authenticates_snapshot_content_for_hosted_restore() {
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/interop-static-k");
        let (_, original) = build_static_bundle(&source, "Ato portability proof").unwrap();
        let (_, original) = repack_portable_dependencies(
            &original,
            PortableDependencyProfile::Cached,
            &BTreeMap::new(),
        )
        .unwrap();
        let resource = br#"{"todos":["one","two"]}"#.to_vec();
        let asset = b"portable-photo-bytes".to_vec();
        let resource_size = resource.len() as u64;
        let asset_size = asset.len() as u64;
        let resource_ref = bundle_sha256(&resource);
        let asset_ref = bundle_sha256(&asset);
        let snapshot = InstanceSnapshotV1 {
            schema: INSTANCE_SNAPSHOT_SCHEMA.to_owned(),
            resources: vec![InstanceSnapshotResourceV1 {
                slot: "main".to_owned(),
                protocol: DATA_JSON_PROTOCOL.to_owned(),
                content_ref: resource_ref.clone(),
                save: None,
            }],
            assets: vec![InstanceSnapshotAssetV1 {
                alias: "asset-1".to_owned(),
                content_ref: asset_ref.clone(),
                filename: "photo.jpg".to_owned(),
                content_type: "image/jpeg".to_owned(),
                size: asset_size,
            }],
            asset_bindings: vec![],
        };
        let (bytes, bundle) = attach_instance_snapshot(
            &original,
            snapshot,
            &BTreeMap::from([(resource_ref.clone(), resource), (asset_ref.clone(), asset)]),
        )
        .unwrap();
        let (_, validated) = validate_bytes_all(&bytes).unwrap();
        let job = ValidationJob {
            job_id: "bvj_snapshot".to_owned(),
            claim_id: "claim".to_owned(),
            claim_expires_at: "2026-09-17T00:00:00Z".to_owned(),
            retry_budget_ms: None,
            bundle_id: "bnd_01SNAPSHOT".to_owned(),
            transport_digest: bundle_sha256(&bytes),
            size_bytes: bytes.len() as u64,
            claimed_parent_root: None,
            download_url: "/bundle".to_owned(),
            observe_url: None,
            selected_derivation_ref: None,
            run_id: None,
            lease_id: None,
            attempt_id: None,
            execution_id: None,
            realization: None,
            endpoint: None,
            execution_evidence: None,
            instance_snapshot_ref: None,
            tcp_endpoints: Vec::new(),
        };

        let report = report(&job, &bundle, &validated, bytes.len() as u64).unwrap();
        let restored = report.instance_snapshot.unwrap();
        assert_eq!(
            Some(restored.snapshot_ref.as_str()),
            bundle.index.instance_snapshot_ref.as_deref()
        );
        assert_eq!(restored.resources[0].content_ref, resource_ref);
        assert_eq!(restored.resources[0].size, resource_size);
        assert_eq!(restored.assets[0].content_ref, asset_ref);
        assert_eq!(restored.assets[0].size, asset_size);
    }
}
