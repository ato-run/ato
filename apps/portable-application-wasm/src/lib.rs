//! WebAssembly step API for the portable validator's Rust decisions.
//!
//! A Cloudflare Worker performs the I/O - claim a job, download the bundle,
//! reach the observation relay, acknowledge - and calls these steps for each
//! decision. The steps call the same ato-portable-hosted functions the native
//! agent calls, so one implementation of bundle validation, attempt planning,
//! observation comparison and receipt issuance runs in both deployments.
//!
//! The module is also compiled natively for tests. The wasm exports and the
//! plain functions below are the same code; only the JSON-facing wrappers turn
//! a decision into the JSON a Worker consumes.

// The raw C ABI below needs no_mangle declarations, which the unsafe_code lint
// counts as unsafe even though the functions contain no unsafe operations.
// Everything outside that module keeps the same denial.
#![deny(unsafe_code)]

use serde::Serialize;
use wasm_bindgen::prelude::*;

/// The ABI version of this module. A Worker refuses a module it does not know.
pub const ABI_VERSION: u32 = 1;

/// The largest transport this step API accepts. A Worker isolate has 128 MB of
/// memory total and validation holds the transport bytes plus the decoded
/// object graph, so an oversized bundle is refused rather than failing halfway
/// through a decision. The native agent has no such bound; the API decides how
/// to route a larger job.
pub const MAX_BUNDLE_BYTES: usize = 32 * 1024 * 1024;

/// The largest observation envelope this step API accepts.
pub const MAX_OBSERVATIONS_BYTES: usize = 32 * 1024 * 1024;

/// The stable refusal payload. It carries no bundle bytes and no observation
/// body, so an error can be logged and returned without leaking input.
#[derive(Debug, Serialize)]
struct StepError {
    status: &'static str,
    code: &'static str,
    detail: String,
}

fn reject_json(code: &'static str, detail: &str) -> String {
    serde_json::json!({
        "status": "rejected",
        "code": code,
        "detail": detail,
    })
    .to_string()
}

fn error_json(error: &ato_portable_hosted::HostedError) -> String {
    serde_json::to_string(&StepError {
        status: "rejected",
        code: error.code(),
        detail: error.to_string(),
    })
    .unwrap_or_else(|_| {
        reject_json(
            "hosted_result_encoding_failed",
            "error detail lost in encoding",
        )
    })
}

/// Begin a Hosted verification: check transport equality, validate the selected
/// Derivation and return the observations K needs plus the opaque finish state.
///
/// job_json is the job object the claim returned, bundle_bytes the downloaded
/// transport bytes. The returned JSON is one of:
/// - {"status":"planned", contract_ref, derivation_ref, transport_digest,
///   attempt_spec_digest, required_http_observations, required_tls_observations,
///   state}
/// - {"status":"rejected", code, detail}
pub fn begin_hosted_verification_step(job_json: &[u8], bundle_bytes: &[u8]) -> String {
    if bundle_bytes.len() > MAX_BUNDLE_BYTES {
        return reject_json(
            "bundle_too_large_for_worker",
            "bundle exceeds the wasm step API transport bound",
        );
    }
    match ato_portable_hosted::begin_hosted_verification_json(job_json, bundle_bytes) {
        Ok(begin) => ato_portable_hosted::begin_response_json(&begin)
            .unwrap_or_else(|error| error_json(&error)),
        Err(error) => error_json(&error),
    }
}

/// Finish a Hosted verification: decide K against the observations and return
/// the receipt the same Rust authority accepts and the native agent acks.
///
/// state_json is the state field of a planned begin, unchanged.
/// observations_json is the observation envelope the Worker transported:
/// {"schema":"ato.hosted-observations/1","http":[...],"tls":[...]}.
pub fn finish_hosted_verification_step(state_json: &[u8], observations_json: &[u8]) -> String {
    if state_json.len() + observations_json.len() > MAX_OBSERVATIONS_BYTES {
        return reject_json(
            "observations_too_large_for_worker",
            "observations exceed the wasm step API transport bound",
        );
    }
    match ato_portable_hosted::finish_hosted_verification_json(state_json, observations_json) {
        Ok(outcome) => ato_portable_hosted::outcome_response_json(&outcome)
            .unwrap_or_else(|error| error_json(&error)),
        Err(error) => error_json(&error),
    }
}

/// The ABI version, so a Worker can refuse a module it does not know.
#[wasm_bindgen]
pub fn abi_version() -> u32 {
    ABI_VERSION
}

/// Step 1 of a Hosted verification job. See begin_hosted_verification_step.
#[wasm_bindgen]
pub fn begin_hosted_verification(job_json: &str, bundle_bytes: &[u8]) -> String {
    begin_hosted_verification_step(job_json.as_bytes(), bundle_bytes)
}

/// Step 2 of a Hosted verification job. See finish_hosted_verification_step.
#[wasm_bindgen]
pub fn finish_hosted_verification(state_json: &str, observations_json: &str) -> String {
    finish_hosted_verification_step(state_json.as_bytes(), observations_json.as_bytes())
}

/// A raw ABI for hosts that instantiate the module without wasm-bindgen glue,
/// such as the Node smoke test. It performs the same decisions as the exported
/// functions above; it exists so the built artifact can be executed and checked
/// without a generated JS shim.
#[cfg(target_arch = "wasm32")]
#[allow(unsafe_code)]
mod abi {
    use std::cell::RefCell;

    thread_local! {
        static INPUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
        static OUTPUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    }

    fn output(bytes: String) -> u64 {
        let bytes = bytes.into_bytes();
        OUTPUT.with(|output| {
            let mut output = output.borrow_mut();
            *output = bytes;
            ((output.len() as u64) << 32) | output.as_ptr() as u64
        })
    }

    /// Allocate the input buffer of the next step. Returns its pointer.
    #[unsafe(no_mangle)]
    pub extern "C" fn validator_prepare(length: usize) -> usize {
        INPUT.with(|input| {
            let mut input = input.borrow_mut();
            input.resize(length, 0);
            input.as_mut_ptr() as usize
        })
    }

    /// Run the begin step over the prepared input:
    /// u32 LE job_json length, job JSON, bundle bytes.
    #[unsafe(no_mangle)]
    pub extern "C" fn validator_begin() -> u64 {
        let bytes = INPUT.with(|input| input.borrow().clone());
        if bytes.len() < 4 {
            return output(super::reject_json(
                "invalid_input",
                "begin input is too short",
            ));
        }
        let job_len = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
        if 4 + job_len > bytes.len() {
            return output(super::reject_json(
                "invalid_input",
                "begin input job length is out of range",
            ));
        }
        output(super::begin_hosted_verification_step(
            &bytes[4..4 + job_len],
            &bytes[4 + job_len..],
        ))
    }

    /// Run the finish step over the prepared input:
    /// u32 LE state_json length, state JSON, observations JSON.
    #[unsafe(no_mangle)]
    pub extern "C" fn validator_finish() -> u64 {
        let bytes = INPUT.with(|input| input.borrow().clone());
        if bytes.len() < 4 {
            return output(super::reject_json(
                "invalid_input",
                "finish input is too short",
            ));
        }
        let state_len = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
        if 4 + state_len > bytes.len() {
            return output(super::reject_json(
                "invalid_input",
                "finish input state length is out of range",
            ));
        }
        output(super::finish_hosted_verification_step(
            &bytes[4..4 + state_len],
            &bytes[4 + state_len..],
        ))
    }

    /// The module ABI version, readable without any glue.
    #[unsafe(no_mangle)]
    pub extern "C" fn validator_abi_version() -> u32 {
        super::ABI_VERSION
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_malformed_job_is_refused_with_a_stable_code() {
        let response: serde_json::Value =
            serde_json::from_str(&begin_hosted_verification_step(b"{}", b"x")).unwrap();
        assert_eq!(response["status"], "rejected");
        assert_eq!(response["code"], "hosted_job_invalid");
    }

    #[test]
    fn a_bundle_over_the_worker_bound_is_refused_before_decoding() {
        let response: serde_json::Value = serde_json::from_str(&begin_hosted_verification_step(
            b"{}",
            &vec![0u8; MAX_BUNDLE_BYTES + 1],
        ))
        .unwrap();
        assert_eq!(response["code"], "bundle_too_large_for_worker");
    }

    #[test]
    fn the_abi_version_is_stable() {
        assert_eq!(abi_version(), 1);
    }
}
