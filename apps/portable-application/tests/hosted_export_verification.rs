//! The Hosted `.capsule` exporter against a Hosted-like API.
//!
//! ```text
//! export job ──claim──▶ validator_agent ──GET source──▶ Hosted-like API
//!                        │   (bundle | static materialization)
//!                        ├─ build_hosted_export (Rust is the semantic authority)
//!                        ├─ PUT output
//!                        └─ ack uploaded | failed
//! ```
//!
//! The fixture serves the job payload exactly as the fixed interface describes
//! it. The assertions are about the produced bundle, never about a TypeScript
//! rule: a static materialization app-only export must validate and run as a
//! Static Web application, and every source substitution must fail closed.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ato_formation::preset::{AppPreset, synthesize_authoring};
use ato_objects::{
    PORTABLE_APPLICATION_BUNDLE_VERSION_V4, PORTABLE_APPLICATION_PROFILE_V2,
    PortableApplicationBundle,
};
use ato_portable_application::instance_snapshot::encode_browser_state;
use ato_portable_application::validator_agent::{
    ValidatorAgent, ValidatorAgentConfig, ValidatorRunOutcome,
};
use ato_portable_application::{
    PORTABLE_TREE_SCHEMA, PORTABLE_TREE_V2_SCHEMA, PortableRealizationKind,
    StaticApplicationServer, StaticApplicationServerExt, ValidatedPortableApplication,
    build_static_bundle, build_static_bundle_with_draft, bundle_sha256, materialize_tree,
    validate_bytes_all,
};
use serde_json::{Value, json};

const JOB_ID: &str = "export-1";
const CLAIM_ID: &str = "claim-1";
const EXPORT_JOBS: &str = "/v1/portable-application-exports/jobs";

// ── fixture jobs ────────────────────────────────────────────────────────────

/// A job response plus the bytes the API would serve for it, keyed by the exact
/// request path.
struct FixtureSource {
    job: Value,
    downloads: BTreeMap<String, Vec<u8>>,
}

/// A static materialization the fixture delivers file by file.
struct StaticSource {
    title: String,
    entry: String,
    spa_fallback: bool,
    tree_schema: u32,
    files: Vec<(String, Vec<u8>)>,
}

fn files(entries: &[(&str, &[u8])]) -> Vec<(String, Vec<u8>)> {
    entries
        .iter()
        .map(|(path, bytes)| ((*path).to_owned(), bytes.to_vec()))
        .collect()
}

fn media_type(path: &str) -> &'static str {
    if path.ends_with(".html") {
        "text/html; charset=utf-8"
    } else if path.ends_with(".js") {
        "application/javascript; charset=utf-8"
    } else {
        "application/octet-stream"
    }
}

fn static_export(source: StaticSource) -> FixtureSource {
    let mut downloads = BTreeMap::new();
    let mut ordered = source.files;
    ordered.sort_by(|left, right| left.0.cmp(&right.0));
    let mut descriptors = Vec::with_capacity(ordered.len());
    for (index, (path, bytes)) in ordered.iter().enumerate() {
        let url = format!("{EXPORT_JOBS}/{JOB_ID}/static-source/{index}");
        downloads.insert(url.clone(), bytes.clone());
        descriptors.push(json!({
            "path": path,
            "media_type": media_type(path),
            "sha256": bundle_sha256(bytes),
            "size_bytes": bytes.len(),
            "download_url": url,
        }));
    }
    FixtureSource {
        job: json!({ "job": {
            "job_id": JOB_ID,
            "claim_id": CLAIM_ID,
            "claim_expires_at": "2026-11-30T16:00:00Z",
            "source_kind": "static_materialization",
            "static_source": {
                "title": source.title,
                "entry": source.entry,
                "spa_fallback": source.spa_fallback,
                "tree_schema": source.tree_schema,
                "files": descriptors,
            },
            "include_saved_data": false,
            "portability": "thin",
            "capture": null,
            "capture_downloads": {},
        }}),
        downloads,
    }
}

/// The historical bundle source: no `source_kind`, the three source fields.
fn bundle_export(bytes: &[u8]) -> FixtureSource {
    let url = format!("{EXPORT_JOBS}/{JOB_ID}/source");
    FixtureSource {
        job: json!({ "job": {
            "job_id": JOB_ID,
            "claim_id": CLAIM_ID,
            "claim_expires_at": "2026-11-30T16:00:00Z",
            "source_bundle_sha256": bundle_sha256(bytes),
            "source_size_bytes": bytes.len(),
            "source_download_url": url,
            "include_saved_data": false,
            "portability": "thin",
            "capture": null,
            "capture_downloads": {},
        }}),
        downloads: BTreeMap::from([(url, bytes.to_vec())]),
    }
}

// ── the Hosted-like API ─────────────────────────────────────────────────────

#[derive(Default)]
struct Recorded {
    output: Option<Vec<u8>>,
    ack: Option<Value>,
    download_requests: Vec<String>,
    downloads_missing_claim: usize,
}

struct ExportFixture {
    base_url: String,
    port: u16,
    stopped: Arc<AtomicBool>,
    recorded: Arc<Mutex<Recorded>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for ExportFixture {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl ExportFixture {
    fn start(source: FixtureSource) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let stopped = Arc::new(AtomicBool::new(false));
        let recorded = Arc::new(Mutex::new(Recorded::default()));
        let thread = {
            let stopped = Arc::clone(&stopped);
            let recorded = Arc::clone(&recorded);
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
                        route(&request, &source.job["job"], &source.downloads, &recorded);
                    respond(&mut stream, status, content_type, &body);
                }
            })
        };
        Self {
            // The validator client admits plain HTTP only for `localhost`.
            base_url: format!("http://localhost:{port}"),
            port,
            stopped,
            recorded,
            thread: Some(thread),
        }
    }

    /// Claim the fixture job with a real validator agent and let it finish.
    fn run(&self) -> ValidatorRunOutcome {
        let work = tempfile::tempdir().unwrap();
        let agent = ValidatorAgent::new(ValidatorAgentConfig {
            api_url: self.base_url.clone(),
            token: "fixture-token".to_owned(),
            agent_id: "fixture-agent".to_owned(),
            work_root: work.path().join("work"),
            poll_interval: Duration::from_millis(20),
        })
        .unwrap();
        agent.run_once().unwrap()
    }

    fn recorded(&self) -> std::sync::MutexGuard<'_, Recorded> {
        self.recorded.lock().unwrap()
    }

    fn output(&self) -> Option<Vec<u8>> {
        self.recorded().output.clone()
    }

    fn ack(&self) -> Option<Value> {
        self.recorded().ack.clone()
    }
}

struct Request {
    method: String,
    path: String,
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
    let path = parts.next()?.to_owned();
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
    Some(Request {
        method,
        path,
        headers,
        body,
    })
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
    downloads: &BTreeMap<String, Vec<u8>>,
    recorded: &Mutex<Recorded>,
) -> (u16, &'static str, Vec<u8>) {
    let claim_id = job["claim_id"].as_str().unwrap_or_default();
    match (request.method.as_str(), request.path.as_str()) {
        ("POST", "/v1/capsule-bundles/validation-jobs/claim")
        | ("POST", "/v1/capsule-bundles/runtime-verification-jobs/claim") => {
            (204, "text/plain", Vec::new())
        }
        ("POST", p) if p == format!("{EXPORT_JOBS}/claim") => json_body(json!({ "job": job })),
        ("GET", p) if downloads.contains_key(p) => {
            let mut recorded = recorded.lock().unwrap();
            recorded.download_requests.push(p.to_owned());
            if request
                .headers
                .get("x-ato-validation-claim-id")
                .map(String::as_str)
                != Some(claim_id)
            {
                recorded.downloads_missing_claim += 1;
            }
            (200, "application/octet-stream", downloads[p].clone())
        }
        ("POST", p) if p == format!("{EXPORT_JOBS}/{JOB_ID}/output/prepare") => json_body(json!({
            "bundle_id": "bundle-1",
            "upload_url": format!("{EXPORT_JOBS}/{JOB_ID}/output"),
            "upload_direct": true,
            "upload_headers": {},
        })),
        ("PUT", p) if p == format!("{EXPORT_JOBS}/{JOB_ID}/output") => {
            recorded.lock().unwrap().output = Some(request.body.clone());
            (200, "application/json", br#"{"uploaded":true}"#.to_vec())
        }
        ("POST", p) if p == format!("{EXPORT_JOBS}/{JOB_ID}/ack") => {
            let body: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
            recorded.lock().unwrap().ack = Some(body);
            (200, "application/json", br#"{"status":"ok"}"#.to_vec())
        }
        _ => (
            404,
            "application/json",
            br#"{"error":"not_found"}"#.to_vec(),
        ),
    }
}

// ── expectations ────────────────────────────────────────────────────────────

fn assert_exported(outcome: &ValidatorRunOutcome) -> String {
    match outcome {
        ValidatorRunOutcome::Exported { bundle_sha256, .. } => bundle_sha256.clone(),
        other => panic!("expected a completed export, got {other:?}"),
    }
}

fn validated_export(
    fixture: &ExportFixture,
) -> (PortableApplicationBundle, ValidatedPortableApplication) {
    let output = fixture.output().expect("the export uploaded a bundle");
    let (bundle, mut validated) =
        validate_bytes_all(&output).expect("the export is a valid portable bundle");
    assert_eq!(bundle.index.version, PORTABLE_APPLICATION_BUNDLE_VERSION_V4);
    assert_eq!(bundle.index.profile, PORTABLE_APPLICATION_PROFILE_V2);
    assert_eq!(validated.len(), 1, "the export declares one route");
    (bundle, validated.remove(0))
}

/// The bundle the same tree and preset would form before transport packing.
/// K and D must survive the transport unchanged.
fn expected_static_bundle(
    title: &str,
    entry: &str,
    spa_fallback: bool,
    tree_schema: u32,
    files: &[(String, Vec<u8>)],
) -> PortableApplicationBundle {
    let workspace = tempfile::tempdir().unwrap();
    for (path, bytes) in files {
        let target = workspace.path().join(path);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(target, bytes).unwrap();
    }
    let preset = if files.len() == 1 && files[0].0 == entry {
        AppPreset::SingleHtml
    } else {
        AppPreset::StaticFiles
    };
    let mut draft = synthesize_authoring(preset);
    let step = draft.derivation.steps.first_mut().unwrap();
    step.entry = Some(entry.to_owned());
    step.spa_fallback = Some(spa_fallback);
    let schema = match tree_schema {
        2 => PORTABLE_TREE_V2_SCHEMA,
        _ => PORTABLE_TREE_SCHEMA,
    };
    build_static_bundle_with_draft(workspace.path(), title, schema, draft)
        .unwrap()
        .1
}

fn http_get(server: &StaticApplicationServer, path: &str) -> (u16, Vec<u8>) {
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let response = client
        .get(format!("{}{}", server.base_url(), path))
        .send()
        .unwrap();
    let status = response.status().as_u16();
    (status, response.bytes().unwrap().to_vec())
}

/// Materialize the exported tree and serve it exactly as `ato run` does for a
/// Static Web route. The returned server owns the loopback listener; the
/// caller asserts over real HTTP, not over the bundle's claims.
fn materialize_and_serve(
    bundle: &PortableApplicationBundle,
    route: &ValidatedPortableApplication,
) -> (tempfile::TempDir, StaticApplicationServer) {
    let root = tempfile::tempdir().unwrap();
    let destination = root.path().join("app");
    materialize_tree(bundle, route, &destination).unwrap();
    let server = StaticApplicationServer::start(&destination, route).unwrap();
    (root, server)
}

// ── cases ───────────────────────────────────────────────────────────────────

#[test]
fn a_static_materialization_forms_a_v4_bundle_that_runs_as_static_web() {
    // Contract identity is a new Portable Capsule identity: the export forms it
    // from the formed bundle, never from the Formation contract.
    let html = b"<!doctype html><h1>Family Grocery List</h1>".to_vec();
    let source_files = files(&[("index.html", html.as_slice())]);
    let expected =
        expected_static_bundle("Family Grocery List", "index.html", false, 1, &source_files);
    let fixture = ExportFixture::start(static_export(StaticSource {
        title: "Family Grocery List".to_owned(),
        entry: "index.html".to_owned(),
        spa_fallback: false,
        tree_schema: 1,
        files: source_files,
    }));
    let digest = assert_exported(&fixture.run());
    assert_eq!(digest, bundle_sha256(&fixture.output().unwrap()));
    assert_eq!(fixture.recorded().downloads_missing_claim, 0);

    let (bundle, route) = validated_export(&fixture);
    assert_eq!(
        bundle.index.root_contract_ref,
        expected.index.root_contract_ref
    );
    assert_eq!(bundle.index.derivations, expected.index.derivations);
    assert_eq!(route.realization, PortableRealizationKind::StaticWeb);
    assert_eq!(route.application.surfaces.len(), 1);
    assert_eq!(
        route.application.surfaces[0].entry.as_deref(),
        Some("index.html")
    );
    assert_eq!(route.application.surfaces[0].spa_fallback, Some(false));
    assert_eq!(
        route
            .tree
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        vec!["index.html"]
    );

    let (_root, server) = materialize_and_serve(&bundle, &route);
    let (status, body) = http_get(&server, "/");
    assert_eq!(status, 200, "the exported app is served: {body:?}");
    assert_eq!(body, html);
    let (missing, _) = http_get(&server, "/missing");
    assert_eq!(
        missing, 404,
        "no fallback is invented when none was declared"
    );
}

#[test]
fn a_static_materialization_honours_its_entry_fallback_and_tree_schema() {
    // More than one file is `static-files/v1`, not `single-html/v1`; the
    // declared entry, SPA fallback and binary tree schema are the delivered
    // behaviour and must survive into the bundle.
    let home = b"<!doctype html><h1>Home</h1>".to_vec();
    let script = b"document.body.dataset.ready = 1;".to_vec();
    let blob = vec![0x00, 0x80, 0xff, 0x10];
    let source_files = files(&[
        ("home.html", home.as_slice()),
        ("app.js", script.as_slice()),
        ("asset.xyz", blob.as_slice()),
    ]);
    let expected =
        expected_static_bundle("Family Grocery List", "home.html", true, 2, &source_files);
    let fixture = ExportFixture::start(static_export(StaticSource {
        title: "Family Grocery List".to_owned(),
        entry: "home.html".to_owned(),
        spa_fallback: true,
        tree_schema: 2,
        files: source_files,
    }));
    assert_exported(&fixture.run());

    let (bundle, route) = validated_export(&fixture);
    assert_eq!(
        bundle.index.root_contract_ref,
        expected.index.root_contract_ref
    );
    assert_eq!(bundle.index.derivations, expected.index.derivations);
    assert_eq!(route.tree_schema, PORTABLE_TREE_V2_SCHEMA);
    assert_eq!(
        route
            .tree
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        vec!["app.js", "asset.xyz", "home.html"]
    );
    assert_eq!(
        route.application.surfaces[0].entry.as_deref(),
        Some("home.html")
    );
    assert_eq!(route.application.surfaces[0].spa_fallback, Some(true));

    let (_root, server) = materialize_and_serve(&bundle, &route);
    assert_eq!(http_get(&server, "/"), (200, home.clone()));
    assert_eq!(http_get(&server, "/app.js"), (200, script.clone()));
    assert_eq!(http_get(&server, "/asset.xyz"), (200, blob.clone()));
    assert_eq!(
        http_get(&server, "/missing-page"),
        (200, home),
        "the declared SPA fallback serves the entry"
    );
}

#[test]
fn a_static_source_file_that_is_not_its_declared_digest_is_an_integrity_failure() {
    let html = b"<!doctype html><h1>Tampered</h1>".to_vec();
    let mut source = static_export(StaticSource {
        title: "Tampered".to_owned(),
        entry: "index.html".to_owned(),
        spa_fallback: false,
        tree_schema: 1,
        files: files(&[("index.html", html.as_slice())]),
    });
    source.job["job"]["static_source"]["files"][0]["sha256"] = json!(bundle_sha256(b"other bytes"));
    let fixture = ExportFixture::start(source);
    match fixture.run() {
        ValidatorRunOutcome::ExportFailed { failure_code, .. } => {
            assert_eq!(failure_code, "portable_export_integrity_failure");
        }
        other => panic!("expected an integrity failure, got {other:?}"),
    }
    let ack = fixture.ack().expect("the failure is acked");
    assert_eq!(ack["status"], "failed");
    assert_eq!(ack["failure_code"], "portable_export_integrity_failure");
    assert!(fixture.output().is_none(), "no bundle may be uploaded");
}

fn base_static_job() -> Value {
    let html = b"<!doctype html><h1>Fixture</h1>".to_vec();
    static_export(StaticSource {
        title: "Fixture".to_owned(),
        entry: "index.html".to_owned(),
        spa_fallback: false,
        tree_schema: 1,
        files: files(&[("index.html", html.as_slice())]),
    })
    .job
}

fn expect_source_invalid(job: Value) {
    let fixture = ExportFixture::start(FixtureSource {
        job,
        downloads: BTreeMap::new(),
    });
    match fixture.run() {
        ValidatorRunOutcome::ExportFailed { failure_code, .. } => {
            assert_eq!(failure_code, "portable_export_source_invalid");
        }
        other => panic!("expected a source-invalid failure, got {other:?}"),
    }
    let ack = fixture.ack().expect("the failure is acked");
    assert_eq!(ack["status"], "failed");
    assert_eq!(ack["failure_code"], "portable_export_source_invalid");
    assert!(fixture.output().is_none(), "no bundle may be uploaded");
}

#[test]
fn incomplete_or_contradictory_source_descriptors_fail_closed() {
    // static_materialization without its tree.
    let mut job = base_static_job();
    job["job"]["static_source"] = Value::Null;
    expect_source_invalid(job);

    // static_materialization that also carries bundle fields.
    let mut job = base_static_job();
    job["job"]["source_download_url"] = json!(format!("{EXPORT_JOBS}/{JOB_ID}/source"));
    expect_source_invalid(job);

    // bundle with a static_source.
    let bundle = build_static_bundle(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/interop-static-k"),
        "Fixture",
    )
    .unwrap()
    .0;
    let mut job = bundle_export(&bundle).job;
    job["job"]["source_kind"] = json!("bundle");
    job["job"]["static_source"] = json!({
        "title": "Fixture",
        "entry": "index.html",
        "spa_fallback": false,
        "tree_schema": 1,
        "files": [],
    });
    expect_source_invalid(job);

    // an unrecognised source kind is not a fallback.
    let mut job = base_static_job();
    job["job"]["source_kind"] = json!("static_source");
    expect_source_invalid(job);

    // a bundle job missing its source fields.
    let mut job = bundle_export(b"not a bundle").job;
    job["job"]
        .as_object_mut()
        .unwrap()
        .remove("source_download_url");
    expect_source_invalid(job);
}

#[test]
fn unsafe_or_incomplete_static_file_lists_fail_closed() {
    // entry does not name a delivered file.
    let mut job = base_static_job();
    job["job"]["static_source"]["entry"] = json!("missing.html");
    expect_source_invalid(job);

    // duplicate paths.
    let mut job = base_static_job();
    let duplicate = job["job"]["static_source"]["files"][0].clone();
    job["job"]["static_source"]["files"]
        .as_array_mut()
        .unwrap()
        .push(duplicate);
    expect_source_invalid(job);

    // absolute path.
    let mut job = base_static_job();
    job["job"]["static_source"]["files"][0]["path"] = json!("/index.html");
    job["job"]["static_source"]["entry"] = json!("/index.html");
    expect_source_invalid(job);

    // parent traversal.
    let mut job = base_static_job();
    job["job"]["static_source"]["files"][0]["path"] = json!("../index.html");
    job["job"]["static_source"]["entry"] = json!("../index.html");
    expect_source_invalid(job);

    // an unsupported tree schema.
    let mut job = base_static_job();
    job["job"]["static_source"]["tree_schema"] = json!(3);
    expect_source_invalid(job);

    // more files than the interface allows.
    let mut job = base_static_job();
    let one = job["job"]["static_source"]["files"][0].clone();
    let mut over_limit = Vec::new();
    for index in 0..=2000 {
        let mut file = one.clone();
        file["path"] = json!(format!("file-{index:04}.html"));
        over_limit.push(file);
    }
    job["job"]["static_source"]["files"] = Value::Array(over_limit);
    expect_source_invalid(job);
}

#[test]
fn the_recorded_bundle_source_is_still_exported_unchanged() {
    // The historical payload has no `source_kind`: it must keep working, and
    // app-only transport packing must not rewrite K or D.
    let source_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/interop-static-k");
    let (source_bytes, source_bundle) =
        build_static_bundle(&source_path, "Ato portability proof").unwrap();
    let fixture = ExportFixture::start(bundle_export(&source_bytes));
    let digest = assert_exported(&fixture.run());
    assert_eq!(digest, bundle_sha256(&fixture.output().unwrap()));
    assert_eq!(fixture.recorded().downloads_missing_claim, 0);

    let (bundle, route) = validated_export(&fixture);
    assert_eq!(
        bundle.index.root_contract_ref,
        source_bundle.index.root_contract_ref
    );
    assert_eq!(bundle.index.derivations, source_bundle.index.derivations);
    assert_eq!(route.realization, PortableRealizationKind::StaticWeb);
    let (_root, server) = materialize_and_serve(&bundle, &route);
    assert_eq!(http_get(&server, "/").0, 200);
}

#[test]
fn a_static_materialization_keeps_the_existing_saved_data_capture_path() {
    // No new snapshot protocol: a captured browser state still rides the
    // existing `build_hosted_export` path and is bound into K, while D is
    // unchanged.
    let html = b"<!doctype html><h1>With data</h1>".to_vec();
    let source_files = files(&[("index.html", html.as_slice())]);
    let expected = expected_static_bundle("With data", "index.html", false, 1, &source_files);
    let state = encode_browser_state(&BTreeMap::from([(
        "todo".to_owned(),
        "buy milk".to_owned(),
    )]))
    .unwrap();
    let mut source = static_export(StaticSource {
        title: "With data".to_owned(),
        entry: "index.html".to_owned(),
        spa_fallback: false,
        tree_schema: 1,
        files: source_files,
    });
    source.job["job"]["include_saved_data"] = json!(true);
    source.job["job"]["capture"] = json!({
        "schema": "ato.portable-instance-capture/1",
        "resources": [{
            "object_id": "obj-1",
            "slot": "browser",
            "protocol": "ato.browser-instance-state@1",
            "size": state.len(),
        }],
        "assets": [],
        "asset_bindings": [],
    });
    let capture_url = format!("{EXPORT_JOBS}/{JOB_ID}/capture/0");
    source.job["job"]["capture_downloads"] = json!({ "obj-1": capture_url.clone() });
    source.downloads.insert(capture_url, state);

    let fixture = ExportFixture::start(source);
    assert_exported(&fixture.run());
    let (bundle, route) = validated_export(&fixture);
    assert!(
        bundle.index.instance_snapshot_ref.is_some(),
        "the saved data is bound into the exported bundle"
    );
    assert_ne!(
        bundle.index.root_contract_ref, expected.index.root_contract_ref,
        "saved data is part of K"
    );
    assert_eq!(
        bundle.index.derivations, expected.index.derivations,
        "saved data never rewrites D"
    );
    assert_eq!(route.realization, PortableRealizationKind::StaticWeb);
}
