//! The Hosted portable validator's pure decisions, shared by the long-running
//! native agent and by the wasm step API a Cloudflare Worker calls.
//!
//! Everything here is a decision over bytes: transport equality, bundle
//! validation, the attempt spec, the observations K requires, and the receipt
//! that states K's verdict. Claiming a job, downloading the bundle, reaching an
//! observation relay and acknowledging the result stay with the caller, so the
//! wasm module holds no capability the native agent does not already have.
//!
//! The wire types are the ones the agent and the API already exchange. They are
//! defined once, here, so replacing the process with a Worker does not change
//! either side of that boundary.

#![forbid(unsafe_code)]

use ato_formation::receipt::{ReceiptAssignment, accept_receipt};
use ato_formation::verify::{
    ContractVerificationReceipt, RuntimeHttpObservation, RuntimeTlsObservation,
    VerificationExecutionEvidence, VerificationTargetKind,
};
use ato_portable_validation::{
    PortableRealizationKind, ValidatedPortableApplication, sha256_ref,
    validate_bytes_for_derivation,
};
use ato_portable_verification::spec::{
    AttemptScenarioV1, AttemptSpec, CandidateShape, OwnedAttemptSpec,
};
use ato_portable_verification::verification::{
    ReceiptContext, RequiredObservation, RequiredTlsObservation, required_http_observations,
    required_tls_observations, verify_observed_candidate,
};
use base64::Engine;
use serde::{Deserialize, Serialize};

pub const HOSTED_VERIFICATION_STATE_SCHEMA: &str = "ato.hosted-verification-state/1";
pub const HOSTED_OBSERVATIONS_SCHEMA: &str = "ato.hosted-observations/1";

/// A Hosted decision that could not be made. Every variant is a refusal of the
/// input, never a judgement about the candidate: an unobservable attempt is not
/// the app's Contract failing.
#[derive(Debug, thiserror::Error)]
pub enum HostedError {
    #[error("hosted job payload is invalid: {0}")]
    Job(String),
    #[error("hosted step state is invalid: {0}")]
    State(String),
    #[error("hosted observations are invalid: {0}")]
    Observations(String),
    #[error("bundle size mismatch")]
    SizeMismatch,
    #[error("bundle transport digest mismatch")]
    TransportDigestMismatch,
    #[error("runtime job omitted selected_derivation_ref")]
    MissingSelectedDerivation,
    #[error("runtime job omitted attempt_id")]
    MissingAttemptId,
    #[error("portable bundle is invalid: {0}")]
    Validation(String),
    #[error("receipt is inconsistent with the frozen K: {code}: {detail}")]
    ReceiptInconsistent { code: String, detail: String },
    #[error("hosted step result could not be encoded: {0}")]
    Encoding(String),
}

impl HostedError {
    /// The stable code the native agent and the Worker report for this refusal.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Job(_) => "hosted_job_invalid",
            Self::State(_) => "hosted_state_invalid",
            Self::Observations(_) => "hosted_observations_invalid",
            Self::SizeMismatch => "bundle_size_mismatch",
            Self::TransportDigestMismatch => "bundle_transport_digest_mismatch",
            Self::MissingSelectedDerivation => "selected_derivation_ref_required",
            Self::MissingAttemptId => "attempt_id_required",
            Self::Validation(_) => "bundle_invalid",
            Self::ReceiptInconsistent { .. } => "receipt_inconsistent",
            Self::Encoding(_) => "hosted_result_encoding_failed",
        }
    }
}

/// One public fixed-TCP endpoint of the Run being observed. The control plane
/// names it by logical Port; the native agent resolves it for a TLS probe.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HostedTcpEndpoint {
    /// The logical Port this address serves.
    pub port: String,
    /// host:port the observation connects to.
    pub address: String,
}

/// The runtime verification job the API claims. Field for field the payload the
/// native agent already parses; the wasm step API takes this same JSON.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidationJob {
    pub job_id: String,
    pub claim_id: String,
    #[allow(dead_code)]
    pub claim_expires_at: String,
    /// Remaining time before the control plane judges the attempt expired.
    /// Computed by the API from the job deadline so the agent needs no clock
    /// parsing of its own. Absent on an older API: the local cap applies.
    #[serde(default)]
    pub retry_budget_ms: Option<u64>,
    pub bundle_id: String,
    pub transport_digest: String,
    pub size_bytes: u64,
    #[serde(default)]
    #[allow(dead_code)]
    pub claimed_parent_root: Option<String>,
    pub download_url: String,
    #[serde(default)]
    pub observe_url: Option<String>,
    #[serde(default)]
    pub selected_derivation_ref: Option<String>,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub lease_id: Option<String>,
    #[serde(default)]
    pub attempt_id: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    pub execution_id: Option<String>,
    #[serde(default)]
    pub realization: Option<String>,
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub execution_evidence: Option<VerificationExecutionEvidence>,
    #[serde(default)]
    pub instance_snapshot_ref: Option<String>,
    /// Public fixed-TCP endpoints for observations that are not HTTP, by
    /// logical Port. Supplied by the control plane; an observation that needs
    /// one of these and does not find it stays unobserved.
    #[serde(default)]
    pub tcp_endpoints: Vec<HostedTcpEndpoint>,
}

impl ValidationJob {
    /// Parse the job payload the claim returns.
    pub fn parse(bytes: &[u8]) -> Result<Self, HostedError> {
        serde_json::from_slice(bytes).map_err(|error| HostedError::Job(error.to_string()))
    }
}

/// What a Run of a validated route verifies: the bundle's own canonical K and D,
/// the tree it runs from, and the Instance snapshot restored before it starts.
/// The route is pure; this is the one construction its Run plan needs, shared by
/// the CLI, the native agent and the wasm validator.
pub fn attempt_spec<'a>(
    validated: &'a ValidatedPortableApplication,
    restored_snapshot_ref: Option<&str>,
) -> AttemptSpec<'a> {
    AttemptSpec {
        contract: &validated.contract,
        contract_ref: validated.contract_ref.as_str(),
        derivation: &validated.derivation,
        derivation_ref: validated.derivation_ref.as_str(),
        shape: match validated.realization {
            PortableRealizationKind::StaticWeb => CandidateShape::StaticWeb,
            PortableRealizationKind::LocalProcess
            | PortableRealizationKind::OciContainer
            | PortableRealizationKind::OciServiceGroup
            | PortableRealizationKind::ProcessServiceGroup
            | PortableRealizationKind::NativeDesktop => CandidateShape::Process,
        },
        input_refs: validated
            .derivation
            .inputs
            .iter()
            .filter(|input| input.protocol == ato_formation::authoring::WORKSPACE_PROTOCOL)
            .map(|input| (input.id.clone(), validated.tree_ref.to_string()))
            .collect(),
        instance_snapshot_ref: restored_snapshot_ref.map(str::to_owned),
        scenarios: validated
            .scenarios
            .iter()
            .map(|scenario| AttemptScenarioV1 {
                requirement_id: scenario.requirement_id.clone(),
                port: scenario.port.clone(),
                scenario_ref: scenario.scenario_ref.to_string(),
                scenario: scenario.scenario.clone(),
            })
            .collect(),
    }
}

/// The part of a claimed job a finish needs after the bundle is gone: the
/// attempt assignment and the execution evidence the receipt names.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostedVerificationAttempt {
    pub job_id: String,
    pub bundle_id: String,
    pub transport_digest: String,
    pub attempt_id: String,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub lease_id: Option<String>,
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub realization: Option<String>,
    #[serde(default)]
    pub execution_evidence: Option<VerificationExecutionEvidence>,
}

impl HostedVerificationAttempt {
    /// The execution evidence of this attempt: what the job carried, with the
    /// endpoint, lease and attempt the receipt is about.
    pub fn execution_evidence(&self) -> VerificationExecutionEvidence {
        let mut execution =
            self.execution_evidence
                .clone()
                .unwrap_or(VerificationExecutionEvidence {
                    realization: self
                        .realization
                        .clone()
                        .unwrap_or_else(|| "static_web".to_owned()),
                    ..Default::default()
                });
        execution.endpoint = self.endpoint.clone();
        execution.lease_id = self.lease_id.clone();
        execution.attempt_id = Some(self.attempt_id.clone());
        execution
    }
}

/// The state a begin returns and a finish must present unchanged. It carries the
/// owned attempt spec, so a finish needs no second bundle download and no second
/// validation.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostedVerificationState {
    pub schema: String,
    /// The digest of the canonical attempt spec, bound into the state so a
    /// finish cannot be handed a different spec than the begin produced.
    pub attempt_spec_digest: String,
    pub spec: OwnedAttemptSpec,
    pub attempt: HostedVerificationAttempt,
}

impl HostedVerificationState {
    fn validate(&self) -> Result<(), HostedError> {
        if self.schema != HOSTED_VERIFICATION_STATE_SCHEMA {
            return Err(HostedError::State(format!(
                "unsupported hosted state schema {}",
                self.schema
            )));
        }
        let actual = attempt_spec_digest(&self.spec)?;
        if actual != self.attempt_spec_digest {
            return Err(HostedError::State(
                "attempt spec digest does not match the state".to_owned(),
            ));
        }
        if self.attempt.attempt_id.is_empty() {
            return Err(HostedError::State("attempt id is empty".to_owned()));
        }
        Ok(())
    }
}

/// The digest of an attempt spec: SHA-256 over its canonical JCS bytes.
pub fn attempt_spec_digest(spec: &OwnedAttemptSpec) -> Result<String, HostedError> {
    let canonical =
        serde_jcs::to_string(spec).map_err(|error| HostedError::Encoding(error.to_string()))?;
    Ok(sha256_ref(canonical.as_bytes()))
}

/// What a begin decided: the observations the caller must make and the opaque
/// state to hand back to a finish.
#[derive(Debug, Clone, Serialize)]
pub struct HostedVerificationBegin {
    pub status: &'static str,
    pub contract_ref: String,
    pub derivation_ref: String,
    pub transport_digest: String,
    pub attempt_spec_digest: String,
    pub required_http_observations: Vec<RequiredObservation>,
    pub required_tls_observations: Vec<RequiredTlsObservation>,
    pub state: String,
}

/// Decide what this job verifies and which observations K needs. Performs the
/// transport checks the agent performs before any I/O, then validates exactly
/// the selected declared Derivation.
pub fn begin_hosted_verification(
    job: &ValidationJob,
    bundle_bytes: &[u8],
) -> Result<HostedVerificationBegin, HostedError> {
    if bundle_bytes.len() as u64 != job.size_bytes {
        return Err(HostedError::SizeMismatch);
    }
    let transport = sha256_ref(bundle_bytes);
    if transport != job.transport_digest {
        return Err(HostedError::TransportDigestMismatch);
    }
    let selected = job
        .selected_derivation_ref
        .as_deref()
        .ok_or(HostedError::MissingSelectedDerivation)?;
    let (_, validated) = validate_bytes_for_derivation(bundle_bytes, selected)
        .map_err(|error| HostedError::Validation(error.to_string()))?;
    let attempt_id = job
        .attempt_id
        .clone()
        .ok_or(HostedError::MissingAttemptId)?;
    let spec = attempt_spec(&validated, job.instance_snapshot_ref.as_deref());
    let from_begin = required_http_observations(&spec);
    let tls_from_begin = required_tls_observations(&spec);
    let owned = OwnedAttemptSpec::from(&spec);
    let attempt_spec_digest = attempt_spec_digest(&owned)?;
    let state = HostedVerificationState {
        schema: HOSTED_VERIFICATION_STATE_SCHEMA.to_owned(),
        attempt_spec_digest: attempt_spec_digest.clone(),
        spec: owned,
        attempt: HostedVerificationAttempt {
            job_id: job.job_id.clone(),
            bundle_id: job.bundle_id.clone(),
            transport_digest: transport.clone(),
            attempt_id,
            run_id: job.run_id.clone(),
            lease_id: job.lease_id.clone(),
            endpoint: job.endpoint.clone(),
            realization: job.realization.clone(),
            execution_evidence: job.execution_evidence.clone(),
        },
    };
    let state =
        serde_json::to_string(&state).map_err(|error| HostedError::Encoding(error.to_string()))?;
    Ok(HostedVerificationBegin {
        status: "planned",
        contract_ref: validated.contract_ref.to_string(),
        derivation_ref: validated.derivation_ref.to_string(),
        transport_digest: transport,
        attempt_spec_digest,
        required_http_observations: from_begin,
        required_tls_observations: tls_from_begin,
        state,
    })
}

/// Parse a job JSON before deciding it.
pub fn begin_hosted_verification_json(
    job_json: &[u8],
    bundle_bytes: &[u8],
) -> Result<HostedVerificationBegin, HostedError> {
    let job = ValidationJob::parse(job_json)?;
    begin_hosted_verification(&job, bundle_bytes)
}

/// One observation the relay answered, in the payload the API relay already
/// returns to the agent.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HostedObservationWire {
    pub port: String,
    pub method: String,
    pub path: String,
    pub status: u16,
    pub body_base64: String,
    /// The Instance the relay observed, when it names one. It is relay
    /// metadata, never part of K or the receipt.
    #[serde(default)]
    pub instance_id: String,
}

/// The observations a finish decides K against. HTTP bodies travel as canonical
/// base64; certificate evidence keeps the exact measured shape the native probe
/// produces, so one receipt schema covers both paths.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HostedObservations {
    pub schema: String,
    #[serde(default)]
    pub http: Vec<HostedObservationWire>,
    #[serde(default)]
    pub tls: Vec<RuntimeTlsObservation>,
}

/// What one Hosted verification point established.
#[derive(Debug, Clone, Serialize)]
pub struct HostedVerificationOutcome {
    pub status: &'static str,
    pub fully_satisfied: bool,
    pub receipt: ContractVerificationReceipt,
}

/// Decide K against the observations a caller made, then check the receipt the
/// same Rust authority the receiver uses: certificate evidence must belong to
/// this requirement and the observation set must be exactly K's.
pub fn finish_hosted_verification_with_evidence(
    state_json: &[u8],
    http: Vec<RuntimeHttpObservation>,
    tls: Vec<RuntimeTlsObservation>,
) -> Result<HostedVerificationOutcome, HostedError> {
    let state: HostedVerificationState = serde_json::from_slice(state_json)
        .map_err(|error| HostedError::State(error.to_string()))?;
    state.validate()?;
    let spec = state.spec.as_spec();
    let execution = state.attempt.execution_evidence();
    let point = verify_observed_candidate(
        &spec,
        http,
        // Hosted validation observes through a GET-only relay; it cannot
        // execute a Scenario in v1, so a scenario requirement fails closed as
        // unobserved instead of being claimed.
        Vec::new(),
        tls,
        execution,
        &ReceiptContext {
            target: VerificationTargetKind::AtoRunHosted,
            bundle_sha256: Some(&state.attempt.transport_digest),
            // The Hosted receipt is schema /1 - or /3 when it carries
            // certificate evidence - and never names a dependency profile,
            // whatever the transport declares.
            portability_profile: None,
            run_id: state.attempt.run_id.as_deref(),
        },
    );
    let assignment = ReceiptAssignment {
        contract: spec.contract,
        contract_ref: spec.contract_ref,
        derivation_ref: spec.derivation_ref,
        attempt_id: &state.attempt.attempt_id,
        request_id: None,
    };
    if let Err(rejection) = accept_receipt(&assignment, &point.receipt) {
        return Err(HostedError::ReceiptInconsistent {
            code: rejection.code.to_owned(),
            detail: rejection.detail,
        });
    }
    Ok(HostedVerificationOutcome {
        status: if point.receipt.fully_satisfied {
            "verified"
        } else {
            "unsatisfied"
        },
        fully_satisfied: point.receipt.fully_satisfied,
        receipt: point.receipt,
    })
}

/// Parse the observation JSON a Worker transports, then decide K. The native
/// agent calls the evidence form above; both reach the same decision function.
pub fn finish_hosted_verification_json(
    state_json: &[u8],
    observations_json: &[u8],
) -> Result<HostedVerificationOutcome, HostedError> {
    let observations: HostedObservations = serde_json::from_slice(observations_json)
        .map_err(|error| HostedError::Observations(error.to_string()))?;
    if observations.schema != HOSTED_OBSERVATIONS_SCHEMA {
        return Err(HostedError::Observations(format!(
            "unsupported observations schema {}",
            observations.schema
        )));
    }
    let mut http = Vec::with_capacity(observations.http.len());
    for wire in observations.http {
        let body = base64::engine::general_purpose::STANDARD
            .decode(wire.body_base64)
            .map_err(|error| {
                HostedError::Observations(format!(
                    "hosted observation body is not canonical base64: {error}"
                ))
            })?;
        http.push(RuntimeHttpObservation::from_response(
            wire.port,
            wire.method,
            wire.path,
            wire.status,
            &body,
        ));
    }
    finish_hosted_verification_with_evidence(state_json, http, observations.tls)
}

/// Build the JSON a wasm caller receives for a successful begin.
pub fn begin_response_json(begin: &HostedVerificationBegin) -> Result<String, HostedError> {
    serde_json::to_string(begin).map_err(|error| HostedError::Encoding(error.to_string()))
}

/// Build the JSON a wasm caller receives for a successful finish.
pub fn outcome_response_json(outcome: &HostedVerificationOutcome) -> Result<String, HostedError> {
    serde_json::to_string(outcome).map_err(|error| HostedError::Encoding(error.to_string()))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[test]
    fn state_round_trip_rejects_a_changed_attempt_spec_digest() {
        let state = HostedVerificationState {
            schema: HOSTED_VERIFICATION_STATE_SCHEMA.to_owned(),
            attempt_spec_digest: format!("sha256:{}", "0".repeat(64)),
            spec: OwnedAttemptSpec {
                contract: serde_json::from_value(serde_json::json!({
                    "schema": "ato.contract/1",
                    "requirements": []
                }))
                .unwrap(),
                contract_ref: format!("sha256:{}", "1".repeat(64)),
                derivation: serde_json::from_value(serde_json::json!({
                    "schema": "ato.derivation/1",
                    "inputs": [], "runtimes": {}, "steps": [], "ports": [],
                    "state": [], "effects": "pure"
                }))
                .unwrap(),
                derivation_ref: format!("sha256:{}", "2".repeat(64)),
                shape: CandidateShape::StaticWeb,
                input_refs: BTreeMap::new(),
                instance_snapshot_ref: None,
                scenarios: Vec::new(),
            },
            attempt: HostedVerificationAttempt {
                job_id: "job".to_owned(),
                bundle_id: "bundle".to_owned(),
                transport_digest: format!("sha256:{}", "3".repeat(64)),
                attempt_id: "attempt".to_owned(),
                run_id: None,
                lease_id: None,
                endpoint: None,
                realization: None,
                execution_evidence: None,
            },
        };
        let error = state.validate().unwrap_err();
        assert!(matches!(error, HostedError::State(_)));
    }
}
