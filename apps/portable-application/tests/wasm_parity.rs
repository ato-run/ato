//! The Hosted wasm step API and the native agent decide the same job.
//!
//! One fixture job is driven twice: the long-running native agent performs the
//! I/O against a Hosted-like API and acks a receipt, then the wasm step API
//! (called through its plain Rust entry points, the same code Node calls)
//! decides the same job from the same bundle and observations. The receipts
//! must serialize to the same bytes: one implementation decides K in both.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ato_formation::verify::ContractVerificationReceipt;
use ato_portable_application::validate_bytes_for_derivation;
use ato_portable_application::validator_agent::{
    ValidatorAgent, ValidatorAgentConfig, ValidatorRunOutcome,
};
use ato_portable_application::{
    ValidatedPortableApplicationExt, build_static_bundle, bundle_sha256,
};
use ato_portable_verification::verification::required_http_observations;
use base64::Engine;
use serde_json::{Value, json};

const RUNTIME_JOBS: &str = "/v1/capsule-bundles/runtime-verification-jobs";

fn samples() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples")
}

#[derive(Default)]
struct Recorded {
    observations: Vec<(String, String, String)>,
    ack: Option<Value>,
}

struct FakeApi {
    base_url: String,
    stopped: Arc<AtomicBool>,
    recorded: Arc<Mutex<Recorded>>,
    thread: Option<std::thread::JoinHandle<()>>,
    port: u16,
}

impl Drop for FakeApi {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl FakeApi {
    fn start(job: Value, bundle: Vec<u8>, proof: Vec<u8>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let stopped = Arc::new(AtomicBool::new(false));
        let recorded = Arc::new(Mutex::new(Recorded::default()));
        let thread = {
            let stopped = stopped.clone();
            let recorded = recorded.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    if stopped.load(Ordering::SeqCst) {
                        return;
                    }
                    let Ok(mut stream) = stream else { continue };
                    let Some(request) = read_request(&mut stream) else {
                        continue;
                    };
                    let (status, content_type, body) =
                        route(&request, &job, &bundle, &proof, &recorded);
                    respond(&mut stream, status, content_type, &body);
                }
            })
        };
        Self {
            base_url: format!("http://localhost:{port}"),
            stopped,
            recorded,
            thread: Some(thread),
            port,
        }
    }
}

struct Request {
    method: String,
    path: String,
    query: BTreeMap<String, String>,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

fn read_request(stream: &mut TcpStream) -> Option<Request> {
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .ok()?;
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_owned();
    let target = parts.next()?.to_owned();
    let mut headers = BTreeMap::new();
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).ok()?;
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
        }
    }
    let length = headers
        .get("content-length")
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    let (path, query) = match target.split_once('?') {
        Some((path, query)) => (path.to_owned(), query),
        None => (target.clone(), ""),
    };
    let query = query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .filter_map(|pair| pair.split_once('='))
        .map(|(name, value)| (percent_decode(name), percent_decode(value)))
        .collect();
    Some(Request {
        method,
        path,
        query,
        headers,
        body,
    })
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' if index + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap();
                decoded.push(u8::from_str_radix(hex, 16).unwrap());
                index += 3;
            }
            b'+' => {
                decoded.push(b' ');
                index += 1;
            }
            byte => {
                decoded.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8(decoded).unwrap()
}

fn respond(stream: &mut TcpStream, status: u16, content_type: &str, body: &[u8]) {
    let _ = write!(
        stream,
        "HTTP/1.1 {status} Fixture\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn json_body(value: Value) -> (u16, &'static str, Vec<u8>) {
    (200, "application/json", serde_json::to_vec(&value).unwrap())
}

fn route(
    request: &Request,
    job: &Value,
    bundle: &[u8],
    proof: &[u8],
    recorded: &Mutex<Recorded>,
) -> (u16, &'static str, Vec<u8>) {
    let job_id = job["job_id"].as_str().unwrap();
    let claim_id = job["claim_id"].as_str().unwrap();
    let fenced = || {
        request
            .headers
            .get("x-ato-validation-claim-id")
            .map(String::as_str)
            != Some(claim_id)
    };
    match (request.method.as_str(), request.path.as_str()) {
        ("POST", "/v1/capsule-bundles/validation-jobs/claim") => (204, "text/plain", Vec::new()),
        ("POST", "/v1/capsule-bundles/runtime-verification-jobs/claim") => {
            json_body(json!({ "job": job }))
        }
        ("GET", "/bundle") => (200, "application/octet-stream", bundle.to_vec()),
        ("GET", "/observe") => {
            if fenced() {
                return (403, "text/plain", b"claim fence".to_vec());
            }
            let port = request.query.get("port").cloned().unwrap_or_default();
            let method = request.query.get("method").cloned().unwrap_or_default();
            let path = request.query.get("path").cloned().unwrap_or_default();
            recorded.lock().unwrap().observations.push((
                port.clone(),
                method.clone(),
                path.clone(),
            ));
            json_body(json!({
                "port": port,
                "method": method,
                "path": path,
                "status": 200,
                "body_base64": base64::engine::general_purpose::STANDARD.encode(proof),
                "instance_id": "inst_wasm_parity",
            }))
        }
        (_, path) if path == format!("{RUNTIME_JOBS}/{job_id}/ack") => {
            if fenced() {
                return (403, "text/plain", b"claim fence".to_vec());
            }
            let ack: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
            recorded.lock().unwrap().ack = Some(ack);
            json_body(json!({ "ok": true }))
        }
        _ => (404, "text/plain", b"unknown fixture route".to_vec()),
    }
}

/// Build the fixture job the native agent claims and the wasm steps decide.
fn fixture_job(bundle_bytes: &[u8], derivation_ref: &str) -> Value {
    json!({
        "job_id": "rtj_wasm_parity",
        "claim_id": "claim_wasm_parity",
        "claim_expires_at": "2026-11-30T00:10:00Z",
        "bundle_id": "bnd_wasm_parity",
        "transport_digest": bundle_sha256(bundle_bytes),
        "size_bytes": bundle_bytes.len(),
        "download_url": "/bundle",
        "observe_url": "/observe",
        "selected_derivation_ref": derivation_ref,
        "attempt_id": "att_wasm_parity",
        "realization": "static_web",
    })
}

fn observations_json(proof: &[u8], required: &[Value]) -> String {
    let http = required
        .iter()
        .map(|required| {
            json!({
                "port": required["port_id"],
                "method": "GET",
                "path": required["path"],
                "status": 200,
                "body_base64": base64::engine::general_purpose::STANDARD.encode(proof),
                "instance_id": "inst_wasm_parity",
            })
        })
        .collect::<Vec<_>>();
    json!({"schema": "ato.hosted-observations/1", "http": http, "tls": []}).to_string()
}

#[test]
fn the_wasm_steps_and_the_native_agent_produce_the_same_receipt_bytes() {
    let source = samples().join("interop-static-k");
    let (bundle_bytes, bundle) = build_static_bundle(&source, "Ato portability proof").unwrap();
    let derivation_ref = bundle.index.derivations[0].clone();
    let proof = std::fs::read(source.join("proof.txt")).unwrap();
    let job = fixture_job(&bundle_bytes, &derivation_ref);

    let api = FakeApi::start(job.clone(), bundle_bytes.clone(), proof.clone());
    let work_root = tempfile::tempdir().unwrap();
    let agent = ValidatorAgent::new(ValidatorAgentConfig {
        api_url: api.base_url.clone(),
        token: "fixture-token".to_owned(),
        agent_id: "fixture-agent".to_owned(),
        work_root: work_root.path().to_path_buf(),
        poll_interval: Duration::from_millis(1),
    })
    .unwrap();
    let outcome = agent.run_once().unwrap();
    let ValidatorRunOutcome::HostedVerified {
        fully_satisfied, ..
    } = outcome
    else {
        panic!("native agent did not verify the fixture: {outcome:?}");
    };
    assert!(fully_satisfied);

    let native_ack = api.recorded.lock().unwrap().ack.clone().expect("ack");
    let native_receipt: ContractVerificationReceipt =
        serde_json::from_value(native_ack["receipt"].clone()).unwrap();

    // The wasm-exported steps, called through the same plain functions Node
    // calls, decide the same job from the same bundle and observations.
    let begin =
        ato_portable_application_wasm::begin_hosted_verification(&job.to_string(), &bundle_bytes);
    let begin: Value = serde_json::from_str(&begin).unwrap();
    assert_eq!(begin["status"], "planned", "{begin}");
    assert_eq!(begin["attempt_spec_digest"].as_str().unwrap().len(), 71);
    let required = begin["required_http_observations"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(required.len(), 1, "{begin}");
    assert_eq!(required[0]["path"], "/proof.txt");

    // The native agent observed exactly the obligations the begin names.
    let recorded = api.recorded.lock().unwrap().observations.clone();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].0, required[0]["port_id"].as_str().unwrap());
    assert_eq!(recorded[0].2, "/proof.txt");

    let finish = ato_portable_application_wasm::finish_hosted_verification(
        begin["state"].as_str().unwrap(),
        &observations_json(&proof, &required),
    );
    let finish: Value = serde_json::from_str(&finish).unwrap();
    assert_eq!(finish["status"], "verified", "{finish}");
    assert_eq!(finish["fully_satisfied"], true);
    let wasm_receipt: ContractVerificationReceipt =
        serde_json::from_value(finish["receipt"].clone()).unwrap();

    assert_eq!(
        serde_json::to_vec(&native_receipt).unwrap(),
        serde_json::to_vec(&wasm_receipt).unwrap(),
        "one implementation must produce one receipt"
    );
    assert_eq!(
        native_receipt, wasm_receipt,
        "the receipt values, not only their bytes, must agree"
    );
}

#[test]
fn the_wasm_begin_refuses_a_transport_that_does_not_match_the_job() {
    let source = samples().join("interop-static-k");
    let (bundle_bytes, bundle) = build_static_bundle(&source, "Ato portability proof").unwrap();
    let derivation_ref = bundle.index.derivations[0].clone();
    let mut job = fixture_job(&bundle_bytes, &derivation_ref);
    job["transport_digest"] = json!(format!("sha256:{}", "0".repeat(64)));

    let begin =
        ato_portable_application_wasm::begin_hosted_verification(&job.to_string(), &bundle_bytes);
    let begin: Value = serde_json::from_str(&begin).unwrap();
    assert_eq!(begin["status"], "rejected");
    assert_eq!(begin["code"], "bundle_transport_digest_mismatch");
}

#[test]
fn the_wasm_finish_fails_closed_when_a_required_observation_is_missing() {
    let source = samples().join("interop-static-k");
    let (bundle_bytes, bundle) = build_static_bundle(&source, "Ato portability proof").unwrap();
    let derivation_ref = bundle.index.derivations[0].clone();
    let proof = std::fs::read(source.join("proof.txt")).unwrap();
    let job = fixture_job(&bundle_bytes, &derivation_ref);
    let begin =
        ato_portable_application_wasm::begin_hosted_verification(&job.to_string(), &bundle_bytes);
    let begin: Value = serde_json::from_str(&begin).unwrap();
    let mut required = begin["required_http_observations"]
        .as_array()
        .unwrap()
        .clone();
    required[0]["port_id"] = json!("app.other");

    let finish = ato_portable_application_wasm::finish_hosted_verification(
        begin["state"].as_str().unwrap(),
        &observations_json(&proof, &required),
    );
    let finish: Value = serde_json::from_str(&finish).unwrap();
    // The wrong port answered a Port K never named, so the required
    // observation is absent: the receipt says unsatisfied, never satisfied.
    assert_eq!(finish["status"], "unsatisfied", "{finish}");
    assert_eq!(finish["fully_satisfied"], false);
    assert_eq!(finish["receipt"]["fully_satisfied"], false);
}

#[test]
fn the_native_agent_observation_list_is_the_begin_list() {
    let source = samples().join("interop-static-k");
    let (bundle_bytes, bundle) = build_static_bundle(&source, "Ato portability proof").unwrap();
    let derivation_ref = bundle.index.derivations[0].clone();
    let (_, validated) = validate_bytes_for_derivation(&bundle_bytes, &derivation_ref).unwrap();
    let spec = validated.attempt_spec(None);
    let native = required_http_observations(&spec);
    let native_pairs = native
        .iter()
        .map(|required| (required.port_id.clone(), required.path.clone()))
        .collect::<Vec<_>>();

    let begin = ato_portable_application_wasm::begin_hosted_verification(
        &fixture_job(&bundle_bytes, &derivation_ref).to_string(),
        &bundle_bytes,
    );
    let begin: Value = serde_json::from_str(&begin).unwrap();
    let wasm_pairs = begin["required_http_observations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|required| {
            (
                required["port_id"].as_str().unwrap().to_owned(),
                required["path"].as_str().unwrap().to_owned(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(native_pairs, wasm_pairs);
    assert_eq!(
        native_pairs,
        vec![("app.http".to_owned(), "/proof.txt".to_owned())]
    );
}
