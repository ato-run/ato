# Run the portable validator's decisions in a Cloudflare Worker

Status: Draft

The ato-api Worker must be able to verify a Hosted portable-application Run
without a separate long-running validator process. This RFC moves the
validator's decision logic into the Worker as WebAssembly and leaves only I/O
to the Worker. The Rust functions that decide K, produce the receipt and accept
it are the same functions the native agent calls; TypeScript transports bytes
and JSON and never canonicalizes identity or decides Contract satisfaction.

## Decision

1. The validator's pure decision logic is extracted into crates that compile for
   `wasm32-unknown-unknown` and are shared with the native agent:
   `ato-portable-bundle`, `ato-portable-route`, `ato-portable-validation`,
   `ato-portable-verification` and `ato-portable-hosted`. The extraction of the
   first three follows the Draft PR ato#1934 approach; this RFC extends it with
   the attempt/verification layer and the Hosted step decisions.
2. A new wasm crate, `apps/portable-application-wasm`, exports a two-step API
   for Hosted runtime verification: `begin` checks transport equality and
   bundle validity and returns the observations K needs; `finish` decides K
   from the transported observations and returns the receipt.
3. The Worker performs claim, download, relay observations, TLS evidence
   collection where available, and acknowledgement. It does not interpret a
   receipt or compare an observation by itself.
4. The native agent remains for work a Worker cannot do: filesystem staging of
   a static-materialization export, wheel/dependency fetching for the thin
   profile, raw TLS certificate observation, and any job whose transport
   exceeds the Worker's memory bound. A silent fallback between the two paths
   is not introduced; the API routes a job to one path and the module refuses
   what it cannot decide.

## What the native agent does today

`apps/portable-application/src/validator_agent.rs` claims one job per
`run_once` call from three queues:

| job | claim endpoint | source | decision the job needs |
| --- | --- | --- | --- |
| bundle validation | `POST /v1/capsule-bundles/validation-jobs/claim` (v4 then v3) | uploaded `.capsule` transport | validate the whole bundle, enumerate its static-route and snapshot blobs, assemble the verification report |
| hosted runtime verification | `POST /v1/capsule-bundles/runtime-verification-jobs/claim` | a Run the Hosted runtime already started | validate the selected Derivation, compute the attempt spec, name the observations K needs, decide K from the API relay's observations, issue and check the receipt |
| export build | `POST /v1/portable-application-exports/jobs/claim` | a captured bundle or a served static materialization | bind saved data, repack dependency transport, re-encode the v4 bundle and compute its digest |

The wire payloads are already the shared contract with the API. They are kept
byte-for-byte; the wasm step API takes the same JSON objects, not a new schema.

### Runtime verification job (`ValidationJob`)

The type now lives in `ato-portable-hosted`, field for field the payload the
agent parsed before:

    job_id, claim_id, claim_expires_at, retry_budget_ms,
    bundle_id, transport_digest, size_bytes, claimed_parent_root,
    download_url, observe_url, selected_derivation_ref,
    run_id, lease_id, attempt_id, execution_id,
    realization, endpoint, execution_evidence, instance_snapshot_ref,
    tcp_endpoints[{ port, address }]

Unknown fields are refused (`deny_unknown_fields`), as in the agent today.

### Observation and receipt payloads

One relay answer, unchanged from `HostedObservationWire`:

    { "port": "app.http", "method": "GET", "path": "/proof.txt",
      "status": 200, "body_base64": "...", "instance_id": "..." }

The receipt is the shared `ContractVerificationReceipt` (`/1`, or `/3` when it
carries certificate evidence). It is built by
`ato::portable_verification::verification::verify_observed_candidate` and
checked by `ato_formation::receipt::accept_receipt` before it leaves the
decision point, exactly as the agent did.

The validation-job ack (`{"status":"verified","report":...}` or
`{"status":"rejected","rejection_code":...}`) and the export-job ack
(`{"status":"uploaded"}` / `{"status":"failed","failure_code":...}`) are
unchanged. The validation report itself
(`PortableBundleVerificationReport`) is not yet produced by wasm; see
Follow-ups.

## Pure steps versus I/O

### Hosted runtime verification

| step | kind | what happens |
| --- | --- | --- |
| claim | I/O | the Worker holds the claim and its fencing headers |
| download | I/O | bundle bytes from the API |
| `begin_hosted_verification` | pure | size check, transport digest check, `selected_derivation_ref` required, `validate_bytes_for_derivation`, attempt spec, required HTTP/TLS observations, attempt-spec digest, opaque state |
| observe (HTTP) | I/O | Worker calls `observe_url?port=&method=&path=` per required observation and transports the bodies as canonical base64 |
| observe (TLS) | I/O, native | raw certificate facts; a Worker cannot read the certificate it fetched, so TLS requirements are either supplied as evidence by a native lane or the requirement stays unobserved and fails closed |
| `finish_hosted_verification` | pure | rebuild the attempt spec from the state, `verify_observed_candidate`, `accept_receipt`, receipt JSON |
| abort / retry | I/O | Worker-side retry budget; a failure to observe is reported as interrupted, never as the app's Contract failing |
| ack | I/O | Worker posts `{"receipt": ...}` |
| ingress protection probe | I/O | unchanged publication gate owned by the Worker, independent of the receipt |

### Bundle validation (not in wasm yet)

The pure part is now available: `validate_bytes_all`, the static-route and
snapshot object enumeration, and the workspace tar packer (`tar` builds for
wasm). The remaining blockers are the report's Static Web manifest types, which
currently live in the native `ato-materializer-static-web` crate, and the
base64/binary upload orchestration. Those are mechanical moves, not new
decisions; the step API for this job is the next milestone.

### Export build (not in wasm yet)

The pure decisions are `portable_bundle_from_bytes`, capture-to-snapshot
binding, `attach_instance_snapshot`, `repack_portable_dependencies_with_archives`
and `build_hosted_export`. They need an I/O plan for two inputs a Worker cannot
produce on its own: the static-materialization source tree (staged files today)
and the thin profile's wheel URLs (fetched with blocking reqwest today). A
Worker-side `plan_export` / `finish_export` pair (JS fetches, wasm decides) is
feasible and is the second milestone. Publishing an export step that silently
supports only part of the source kinds would let a job succeed under different
semantics, so it is not done here.

## What compiles to wasm today

Verified with `cargo build --offline --target wasm32-unknown-unknown` on the
pinned toolchain (Rust 1.96.0):

| crate | wasm | note |
| --- | --- | --- |
| `ato-computation` | yes | identity values only |
| `ato-formation` (`default-features = false`) | yes | `planning` (flate2/tar/zstd source planning) is off; the Contract, Derivation, receipt and verifier code is pure |
| `ato-ipc` | yes | serde-only boundary DTOs; no runtime module is linked |
| `ato-portable-bundle` | yes | v3/v4 wire reader, JCS, digests |
| `ato-portable-route` | yes | route vocabulary, path/media table, OCI identity parsing |
| `ato-portable-validation` | yes | closure, route profile, snapshot binding, OCI archive verifier; `tar` with `default-features = false` |
| `ato-portable-verification` | yes | attempt spec, required observations, receipt decision |
| `ato-portable-hosted` | yes | begin/finish steps and the wire job type |
| `ato-portable-application-wasm` | yes | the wasm-bindgen step API |

Blocked, and deliberately kept out of the module:

| dependency | blocker |
| --- | --- |
| `ato-runtime-attempt` | `reqwest` (blocking + rustls), `rustix`/`fs2`/`libc`, `tempfile`, `rand`; only its `spec` and verification modules were extracted, and the TLS-enum conversion remains in its native module |
| `ato-tls-observe` | `rustls` + `ring` + `webpki-roots`; `getrandom` 0.2 needs its `js` feature for `wasm32-unknown-unknown` and `ring` does not currently build for that target |
| `ato-materializer-static-web` | `tempfile` and the filesystem tree walk; only its manifest types are needed for the validation report |
| `ato-objects` | `blake3`, archive/signature dependencies; the wasm path uses `ato-portable-bundle` directly |
| agent I/O | `reqwest`, `tokio`, `std::thread`, `tempfile`, `clap`, `netd`, process/OCI/PTY adapters, `std::net` probing |

No filesystem, network, thread or clock is used by the decisions themselves.
`begin`/`finish` do not read the clock: retry budgets stay with the Worker,
which owns wall time. `tar` is wasm-buildable but the staged static tree is I/O,
so it is not in this module.

## Worker limits versus bundle sizes

Cloudflare documents 128 MB of memory per Worker isolate and a per-request CPU
budget (10 ms on the Free plan; 30 s by default on paid plans, configurable up
to 5 minutes). The compressed script limit is 3 MiB on Free and 10 MiB on paid
plans. Confirm the current limits against the platform documentation before
fixing deployment numbers; they are product limits, not part of this ABI.

Measured for this implementation (pinned toolchain, `validator-wasm` profile):

| artifact | size |
| --- | --- |
| `ato_portable_application_wasm.wasm` | 1,587,893 bytes (1.51 MiB) |
| same, gzip -9 | 500,491 bytes (489 KiB) |
| sha256 | `e56e0d3e2c72b0d8b78a74abe1a55dd0e5537de8ccf2851489fe078cefad45a1` (local build; the artifact is not committed) |

The module fits both script-size tiers. Memory, not script size, is the
constraint for a job: validation holds the transport bytes, the decoded object
graph (JCS payloads), and the re-encoded evidence for the receipt at once.
The step API therefore refuses a transport above 32 MiB
(`MAX_BUNDLE_BYTES`) and an observation envelope above 32 MiB
(`MAX_OBSERVATIONS_BYTES`) instead of growing until the isolate dies. That
bound is a deployment decision: start at 16 MiB, measure a representative
bundle mix under the real plan, then raise it only with evidence. A bundle that
exceeds the chosen bound stays with the native agent; the API decides the route
before claiming the job.

CPU per decision is linear in the transported bytes: SHA-256 of the transport,
JCS/digest checks of every reachable object, raw/base64 copies, and the
observation digest. For the repository's interop fixtures the four native
parity tests complete begin+finish in well under a second including the fixture
build; the wasm module's cost is dominated by the same decode/hash work. The
per-request CPU budget must be validated against the largest admitted bundle
with a Worker CPU-time measurement before the queue is switched over.

## Step API

The wasm-bindgen exports (natively callable, which is how the parity tests call
them) are:

    abi_version() -> u32
    begin_hosted_verification(job_json: &str, bundle_bytes: &[u8]) -> String
    finish_hosted_verification(state_json: &str, observations_json: &str) -> String

`begin` returns either

    { "status": "planned",
      "contract_ref": "sha256:...", "derivation_ref": "sha256:...",
      "transport_digest": "sha256:...",
      "attempt_spec_digest": "sha256:...",
      "required_http_observations": [ { "port_id": "app.http", "path": "/proof.txt" } ],
      "required_tls_observations": [ { "requirement_id": "...", "port_id": "...",
                                       "server_name": "...", "start": "implicit" } ],
      "state": "<opaque state JSON>" }

or `{"status":"rejected","code":"...","detail":"..."}`. The state carries the
owned attempt spec (canonical Contract and Derivation plus input refs, restored
snapshot ref and scenarios) and the attempt assignment, so `finish` needs no
second download and no second validation. `attempt_spec_digest` is SHA-256 over
the JCS bytes of that owned spec and is re-checked in `finish`.

`finish` takes the state string unchanged and an observation envelope:

    { "schema": "ato.hosted-observations/1",
      "http": [ <HostedObservationWire>, ... ],
      "tls": [ <RuntimeTlsObservation>, ... ] }

and returns

    { "status": "verified" | "unsatisfied", "fully_satisfied": bool,
      "receipt": <ContractVerificationReceipt> }

or a rejection object. The two error families are separated by code: input
refusals (`hosted_job_invalid`, `hosted_state_invalid`,
`hosted_observations_invalid`, `bundle_size_mismatch`,
`bundle_transport_digest_mismatch`, `selected_derivation_ref_required`,
`attempt_id_required`, `bundle_invalid`, `bundle_too_large_for_worker`, ...)
and a receipt that fails the Rust acceptance check (`receipt_inconsistent`).
A refused input was never judged; an unsatisfied receipt is a judgement.

The module also exports a raw `extern "C"` ABI
(`validator_prepare`, `validator_begin`, `validator_finish`,
`validator_abi_version`) so the built artifact can be instantiated and executed
without the wasm-bindgen glue. The Node smoke test uses it;
`apps/portable-application-wasm/smoke.mjs` is the committed check.

The byte order of a raw input is: `u32 LE job_json length | job_json |
bundle_bytes` for `begin`, and `u32 LE state_json length | state_json |
observations_json` for `finish`; each returns `(len << 32) | ptr` of a UTF-8
JSON answer.

## Security model

- The receipt is still produced by the same Rust code. `verify_observed_candidate`
  builds it from K and the observations; `accept_receipt` refuses a receipt whose
  observation set or evidence does not belong to exactly this K, D and attempt.
  TypeScript may route the JSON, never decide it.
- The Worker holds no capability the native agent did not already have: it
  already holds the validator token and claim fence and already performs the
  download, the relay observations and the ack. The wasm module itself has no
  filesystem, network, thread or clock imports; it can only decide over bytes
  passed to it.
- The transport digest is checked, but it is transport equality, not identity.
  K and D are recomputed from the canonical bundled objects on every `begin`, so
  a bundle cannot assert its own ContractRef.
- A compromised Worker can lie about what it observed, exactly as a compromised
  agent process could. The mitigation is unchanged and lives on the control
  plane: the relay and the claim fence, the persisted attempt evidence, and the
  fact that a receipt names the attempt it belongs to and grants nothing by
  itself.
- Oversized input is refused before decoding, and refusals do not echo bundle
  bytes or observation bodies.

## Compatibility and rollout

- The wire types and receipt schemas are unchanged. A Worker and the native
  agent can serve different jobs from the same queues during migration.
- The module version is pinned by the ABI (`abi_version` returns 1) and by the
  artifact digest recorded in the deployment. An incompatible change bumps the
  ABI and refuses the old module rather than guessing.
- Rollout order: shadow mode (the Worker decides a copy of the claim and
  compares the receipt bytes with the native agent's ack), then a small share of
  hosted-verification jobs, then the full queue. The validation and export
  queues keep the native agent until their step APIs exist.
- Do not remove the native agent until both public paths have run in shadow
  mode on production-shaped jobs and the CPU/memory measurements exist.

## Verification performed

- `cargo test -p ato-portable-application --test wasm_parity`: four native
  tests. The central one drives one fixture job through the real
  `ValidatorAgent` against a Hosted-like API, then through the wasm-exported
  `begin`/`finish`, and asserts the two receipts serialize to identical bytes.
  The others assert transport-digest refusal, fail-closed behaviour for a
  missing required observation, and that the begin observation list matches the
  native spec.
- `sh apps/portable-application-wasm/build.sh` builds the artifact and prints
  size, gzip size and SHA-256 (numbers above).
- `node apps/portable-application-wasm/smoke.mjs <artifact>` instantiates the
  raw wasm and exercises the ABI: `abi_version` = 1, malformed job refused with
  `hosted_job_invalid`, malformed state refused with `hosted_state_invalid`.
  The built module imports only wasm-bindgen's three internal describe/externref
  helpers; it has no host import for filesystem, network, clock or threads.
- Not verified here: `wasm-pack test --node` (the locally installed
  wasm-bindgen CLI is 0.2.100 while the crate graph is pinned to 0.2.127, and
  the tool does not install or match a CLI offline); real Worker CPU/memory
  under the production plan; any TLS-bearing job; the validation-report and
  export step APIs.

## Follow-ups

1. Validation-report step: move the Static Web manifest types into
   `ato-portable-route` (they are pure), then expose
   `begin_validation`/`finish_validation` (report + workspace tar + blob
   enumeration) and keep the API uploads in the Worker.
2. Export step: move `hosted_export`, `portability_export` and
   `attach_instance_snapshot` into `ato-portable-hosted`, define
   `plan_export` (URLs to fetch) / `finish_export` (fetched bytes), and cover the
   static-materialization source with a staged file map supplied by the Worker.
3. TLS evidence: a native observer lane (or an API-side secretary) supplies
   `RuntimeTlsObservation` records; until then a TLS requirement stays
   unobserved and fails closed in the Worker. The step API already accepts the
   evidence shape.
4. Measure CPU and peak memory per bundle size under the target Workers plan and
   set `MAX_BUNDLE_BYTES` from that measurement; add an abort path that reports
   a clean oversized-job failure rather than an isolate kill.
5. Define where the module artifact lives (R2, Worker module rule, versioned
   import) and how the deployment pins its digest.
