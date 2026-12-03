//! Browser-scenario requirements in the Contract: authoring, binding, the
//! document schema, and the fact that nothing local claims a success.
//!
//! A Browser Scenario is a content-addressed Contract requirement in the
//! Scenario's shape. The steps live in an `ato.browser-scenario/1` object; the
//! Contract carries only its `sha256:` reference in the existing `digest`
//! field. This build has no browser executor, so the local verifier reports a
//! browser-scenario requirement as not verifiable here and never as Satisfied.

use ato_formation::authoring::{
    AuthoringDraft, BROWSER_SCENARIO_CONTRACT_VERIFIER, BindingContext, BoundContract,
    BrowserScenarioRequirement, ObservationDraft, Observed, RequirementDraft, bind,
};
use ato_formation::browser_scenario::{
    BROWSER_SCENARIO_SCHEMA, BrowserScenarioLimits, BrowserScenarioStepV1, BrowserScenarioV1,
    MAX_STEP_TIMEOUT_MS, MAX_STEPS, MAX_VIEWPORT, MAX_WAIT_MS,
};
use ato_formation::capsule_toml::{parse_capsule_toml, render_capsule_toml};
use ato_formation::capsule_toml_v2::parse_capsule_toml_v2;
use ato_formation::receipt::{ReceiptAssignment, accept_receipt};
use ato_formation::verify::{
    CandidateObservation, ContractVerification, ContractVerificationReceipt, ObservationOutcome,
    ObservationVerdict, RuntimeObservation, verify, verify_runtime,
};

const BROWSER_REF: &str = "sha256:3333333333333333333333333333333333333333333333333333333333333333";

fn ctx() -> BindingContext<'static> {
    BindingContext {
        source_closure_ref: "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    }
}

fn route(contract: &str) -> String {
    format!(
        r#"
schema = "ato.capsule/1"

[[input]]
id = "workspace"
use = "ato.workspace@1"
path = "."

[[runtime]]
name = "python"
version = "3.12.7"

[[derive.step]]
id = "app"
use = "ato.process@1"
op = "serve"
argv = ["python3", "-B", "app.py"]
cwd = "."

[[port]]
id = "app.http"
use = "ato.http@1"
from = "app"
guest_port = 8000

{contract}
"#
    )
}

fn browser_contract() -> String {
    format!(
        r#"[[contract.require]]
id = "journey"
use = "ato.contract.browser-scenario@1"
port = "app.http"
scenario = "{BROWSER_REF}"
"#
    )
}

fn bound_browser_contract() -> BoundContract {
    bind(
        &parse_capsule_toml(&route(&browser_contract())).unwrap(),
        &ctx(),
    )
    .unwrap()
    .0
}

#[test]
fn a_browser_scenario_requirement_binds_the_content_reference_into_k() {
    let draft = parse_capsule_toml(&route(&browser_contract())).expect("parses");
    let (contract, derivation) = bind(&draft, &ctx()).expect("binds");
    assert_eq!(contract.requirements.len(), 1);
    let requirement = &contract.requirements[0];
    assert_eq!(requirement.id, "journey");
    assert_eq!(requirement.verifier, BROWSER_SCENARIO_CONTRACT_VERIFIER);
    assert_eq!(requirement.port.as_deref(), Some("app.http"));
    assert_eq!(requirement.digest.as_deref(), Some(BROWSER_REF));
    assert!(requirement.method.is_none());
    assert!(requirement.path.is_none());
    assert!(requirement.status.is_none());
    assert!(requirement.body_digest.is_none());
    assert!(requirement.input.is_none());
    // The requirement is inside K, not D.
    let json = String::from_utf8(serde_jcs::to_vec(&contract).unwrap()).unwrap();
    assert!(json.contains(BROWSER_REF), "{json}");
    assert!(!json.contains("python"), "{json}");
    assert!(derivation.derivation_ref().is_ok());
}

#[test]
fn a_browser_scenario_contract_is_a_different_capsule_than_an_http_only_one() {
    let http_only = route(
        r#"[[contract.require]]
id = "root"
use = "ato.contract.http@1"
port = "app.http"
method = "GET"
path = "/"

[contract.require.expect]
status = 200
"#,
    );
    let http_contract = bind(&parse_capsule_toml(&http_only).unwrap(), &ctx())
        .unwrap()
        .0;
    let browser = bound_browser_contract();
    assert_ne!(
        http_contract.contract_ref().unwrap(),
        browser.contract_ref().unwrap(),
        "a browser-scenario observation is part of K"
    );
    // Re-binding the same reference is byte-identical.
    assert_eq!(bound_browser_contract(), browser);
}

#[test]
fn the_v1_grammar_round_trips_a_browser_scenario_requirement() {
    let draft = parse_capsule_toml(&route(&browser_contract())).expect("parses");
    let rendered = render_capsule_toml(&draft).expect("renders");
    assert!(
        rendered.contains(r#"use = "ato.contract.browser-scenario@1""#),
        "{rendered}"
    );
    assert!(rendered.contains(BROWSER_REF), "{rendered}");
    let reparsed = parse_capsule_toml(&rendered).expect("reparses");
    assert_eq!(reparsed.contract, draft.contract);
    assert_eq!(reparsed.derivation, draft.derivation);
    assert_eq!(
        bind(&reparsed, &ctx()).unwrap().0.contract_ref().unwrap(),
        bind(&draft, &ctx()).unwrap().0.contract_ref().unwrap()
    );
}

#[test]
fn a_browser_scenario_requirement_refuses_an_undeclared_port() {
    let contract = browser_contract().replace(r#"port = "app.http""#, r#"port = "missing""#);
    let draft = parse_capsule_toml(&route(&contract)).expect("grammar accepts");
    let error = bind(&draft, &ctx()).expect_err("must refuse");
    assert_eq!(error.code(), "authoring_unresolved_reference");
    assert!(error.to_string().contains("missing"), "{error}");
}

#[test]
fn a_browser_scenario_reference_must_be_a_content_address() {
    // The grammar accepts the string; binding refuses a non-sha256 reference.
    for invalid in ["sha256:ABC", "scenarios/journey.json"] {
        let contract = browser_contract().replace(BROWSER_REF, invalid);
        let draft = parse_capsule_toml(&route(&contract)).expect("grammar accepts");
        let error = bind(&draft, &ctx()).expect_err("must refuse");
        assert_eq!(error.code(), "authoring_malformed", "{invalid:?}");
    }
}

#[test]
fn a_captured_browser_scenario_is_refused_by_grammar_and_by_binding() {
    let contract = browser_contract().replace(BROWSER_REF, "capture");
    let error = parse_capsule_toml(&route(&contract)).expect_err("grammar refuses");
    assert_eq!(error.code(), "authoring_malformed");

    // A draft built without the grammar still cannot bind a capture.
    let mut draft = parse_capsule_toml(&route(&browser_contract())).unwrap();
    draft.contract.requirements.push(ObservationDraft {
        id: "captured".to_owned(),
        requirement: RequirementDraft::BrowserScenario(BrowserScenarioRequirement {
            port: "app.http".to_owned(),
            scenario: Observed::Capture,
        }),
    });
    let error = bind(&draft, &ctx()).expect_err("binding refuses");
    assert_eq!(error.code(), "authoring_capture_unresolvable");
}

#[test]
fn a_browser_scenario_requirement_rejects_http_only_keys() {
    for extra in ["method = \"GET\"", "path = \"/\"", "input = \"workspace\""] {
        let contract = format!("{}{extra}\n", browser_contract());
        let error = parse_capsule_toml(&route(&contract)).expect_err("grammar refuses");
        assert_eq!(error.code(), "authoring_malformed", "{extra}");
    }
}

#[test]
fn behavioral_identity_is_compatible_with_a_browser_scenario_observation() {
    let contract = format!(
        "[contract]\nidentity = \"behavioral\"\n\n{}",
        browser_contract()
    );
    let draft = parse_capsule_toml(&route(&contract)).expect("parses");
    bind(&draft, &ctx()).expect("a behavioral Contract may observe a browser scenario");
}

#[test]
fn a_source_bound_identity_still_requires_the_workspace_observation() {
    let contract = format!(
        "[contract]\nidentity = \"source-bound\"\n\n{}",
        browser_contract()
    );
    let draft = parse_capsule_toml(&route(&contract)).expect("parses");
    let error = bind(&draft, &ctx()).expect_err("must refuse");
    assert_eq!(
        error.code(),
        "source_bound_contract_has_no_source_requirement"
    );
}

#[test]
fn the_v2_grammar_refuses_a_browser_scenario_observation() {
    // The v2 frontend carries a scenario as its own observation with a
    // source-relative file, and it has no browser-scenario observation at all.
    // It refuses the verifier by name rather than silently binding nothing.
    let base = include_str!("../../../samples/portable-model-set-probe/capsule.toml");
    let with_browser = format!(
        r#"{base}
[[contract.observation]]
id = "journey"
use = "ato.contract.browser-scenario@1"
port = "app.http"
scenario = "{BROWSER_REF}"
"#
    );
    let error = parse_capsule_toml_v2(&with_browser).expect_err("v2 refuses the verifier");
    assert!(
        error.to_string().contains("portable v0 supports"),
        "{error}"
    );
    // An HTTP observation still cannot smuggle a browser scenario.
    let smuggled = base.replace(
        "status = 200",
        &format!("status = 200\nscenario = \"{BROWSER_REF}\""),
    );
    assert!(parse_capsule_toml_v2(&smuggled).is_err());
}

#[test]
fn a_bound_browser_scenario_contract_serializes_only_the_existing_fields() {
    let contract = bound_browser_contract();
    let value = serde_json::to_value(&contract).unwrap();
    let requirement = &value["requirements"][0];
    assert_eq!(requirement["verifier"], BROWSER_SCENARIO_CONTRACT_VERIFIER);
    assert_eq!(requirement["digest"], BROWSER_REF);
    assert_eq!(requirement["port"], "app.http");
    for absent in ["method", "path", "status", "body_digest", "input"] {
        assert!(
            requirement.get(absent).is_none(),
            "{absent} must stay absent: {requirement}"
        );
    }
    // Authoring drafts are not the bound Contract; binding is deterministic.
    let draft: AuthoringDraft = parse_capsule_toml(&route(&browser_contract())).unwrap();
    assert_eq!(
        bind(&draft, &ctx()).unwrap().0.contract_ref().unwrap(),
        contract.contract_ref().unwrap()
    );
}

fn document_json() -> String {
    format!(
        r#"{{"schema":"{BROWSER_SCENARIO_SCHEMA}","viewports":[375,1280],"fixtures":{{"member_email":"member@example.test"}},"steps":[{{"goto":"/"}},{{"fill":"input[type=email]","value":"${{fixture.member_email}}"}},{{"click":"text=Sign in"}},{{"expect_visible":"text=Inbox"}},{{"expect_text":"Welcome"}},{{"expect_count":"li.item","count":3}},{{"wait_ms":250}}],"limits":{{"step_timeout_ms":5000,"total_timeout_ms":120000}}}}"#
    )
}

fn document_limits() -> BrowserScenarioLimits {
    BrowserScenarioLimits {
        step_timeout_ms: 5_000,
        total_timeout_ms: 120_000,
    }
}

#[test]
fn a_browser_scenario_document_has_a_stable_content_address() {
    let text = document_json();
    let scenario = BrowserScenarioV1::parse_json(text.as_bytes()).expect("valid document");
    let reference = scenario.browser_scenario_ref().expect("content address");
    assert!(
        reference.starts_with("sha256:") && reference.len() == 71,
        "{reference}"
    );
    let canonical = scenario.canonical_bytes().expect("canonical bytes");
    assert_eq!(
        BrowserScenarioV1::from_canonical_bytes(&canonical).expect("canonical document"),
        (scenario.clone(), reference.clone())
    );
    // Pretty-printed authoring input canonicalises to the same address.
    let pretty = serde_json::to_vec_pretty(&scenario).unwrap();
    let reparsed = BrowserScenarioV1::parse_json(&pretty).unwrap();
    assert_eq!(
        reparsed.browser_scenario_ref().unwrap(),
        reference,
        "a document's address is of its canonical bytes, not of its formatting"
    );
}

#[test]
fn the_document_schema_refuses_each_invalid_shape() {
    let valid = BrowserScenarioV1::parse_json(document_json().as_bytes()).expect("valid");
    assert!(valid.validate().is_ok());

    // Structural mistakes are refused at parse time: an unknown field, an
    // unknown step kind and an eval-like step all name keys this grammar does
    // not have.
    let unknown_top = document_json().replace('{', r#"{"extra":true,"#);
    let unknown_step = document_json().replace(r#"{"goto":"/"}"#, r#"{"goto":"/","focus":"x"}"#);
    let eval_step = document_json().replace(r#"{"goto":"/"}"#, r#"{"eval":"document.cookie"}"#);
    let script_step = document_json().replace(r#"{"goto":"/"}"#, r#"{"script":"alert(1)"}"#);
    for (what, text) in [
        ("unknown field", unknown_top),
        ("unknown step kind", unknown_step),
        ("eval-like step", eval_step),
        ("script step", script_step),
    ] {
        let error = BrowserScenarioV1::parse_json(text.as_bytes()).expect_err(what);
        assert_eq!(error.0, "browser_scenario_malformed", "{what}");
    }

    // Policy mistakes are refused by code, after the shape parses.
    let too_many_steps = BrowserScenarioV1 {
        steps: vec![
            BrowserScenarioStepV1 {
                goto: Some("/".to_owned()),
                ..Default::default()
            };
            MAX_STEPS + 1
        ],
        ..valid.clone()
    };
    let undeclared_fixture = BrowserScenarioV1 {
        steps: vec![BrowserScenarioStepV1 {
            fill: Some("input".to_owned()),
            value: Some("${fixture.undeclared}".to_owned()),
            ..Default::default()
        }],
        ..valid.clone()
    };
    let cases: Vec<(&str, BrowserScenarioV1)> = vec![
        ("browser_scenario_viewport_invalid", {
            let mut s = valid.clone();
            s.viewports = vec![MAX_VIEWPORT + 1];
            s
        }),
        ("browser_scenario_viewport_invalid", {
            let mut s = valid.clone();
            s.viewports = vec![];
            s
        }),
        ("browser_scenario_step_count", too_many_steps),
        (
            "browser_scenario_fixture_reference_invalid",
            undeclared_fixture,
        ),
        ("browser_scenario_limits_invalid", {
            let mut s = valid.clone();
            s.limits = BrowserScenarioLimits {
                step_timeout_ms: MAX_STEP_TIMEOUT_MS + 1,
                total_timeout_ms: document_limits().total_timeout_ms,
            };
            s
        }),
        ("browser_scenario_limits_invalid", {
            let mut s = valid.clone();
            s.limits = BrowserScenarioLimits {
                step_timeout_ms: MAX_STEP_TIMEOUT_MS,
                total_timeout_ms: 600_001,
            };
            s
        }),
        ("browser_scenario_step_invalid", {
            let mut s = valid.clone();
            s.steps = vec![BrowserScenarioStepV1 {
                wait_ms: Some(MAX_WAIT_MS + 1),
                ..Default::default()
            }];
            s
        }),
        ("browser_scenario_step_invalid", {
            let mut s = valid.clone();
            s.steps = vec![BrowserScenarioStepV1 {
                goto: Some("relative".to_owned()),
                ..Default::default()
            }];
            s
        }),
    ];
    for (code, invalid) in cases {
        assert_eq!(invalid.validate().unwrap_err().0, code, "{invalid:?}");
    }
}

#[test]
fn the_local_verifier_never_reports_a_browser_scenario_satisfied() {
    let contract = bound_browser_contract();

    // Seal-time verification may admit the candidate by naming the gate that
    // will decide it, and must never claim the scenario was satisfied.
    let formation = verify(&contract, &CandidateObservation::default());
    assert_eq!(formation.verdicts.len(), 1);
    assert_eq!(
        formation.verdicts[0].outcome,
        ObservationOutcome::Deferred {
            by: "platform browser scenario verifier journey".to_owned(),
        }
    );
    assert!(formation.passed(), "seal admission may defer this gate");
    assert!(!formation.fully_satisfied());
    assert_eq!(formation.summary(), "0 satisfied, 1 deferred, 0 failed");

    // The local runner has no browser executor: it fails closed with a reason,
    // rather than reporting a success nothing observed.
    let runtime = verify_runtime(&contract, &RuntimeObservation::default());
    assert_eq!(runtime.verdicts.len(), 1);
    match &runtime.verdicts[0].outcome {
        ObservationOutcome::Failed { code, detail } => {
            assert_eq!(*code, "browser_scenario_executor_unavailable");
            assert!(detail.contains("platform verifier"), "{detail}");
        }
        other => panic!("expected a fail-closed verdict, got {other:?}"),
    }
    assert!(!runtime.fully_satisfied());
    assert_eq!(runtime.summary(), "0 satisfied, 0 deferred, 1 failed");

    // A receipt that claims the observation was satisfied is refused: the
    // local authority cannot accept a verdict nothing produced evidence for.
    let mut receipt = ContractVerificationReceipt::from_attempt(
        "sha256:kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk",
        "sha256:dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd",
        &contract,
        &RuntimeObservation::default(),
        ContractVerification {
            verdicts: vec![ObservationVerdict {
                id: "journey".to_owned(),
                outcome: ObservationOutcome::Satisfied,
            }],
        },
    );
    receipt.execution = Some(ato_formation::verify::VerificationExecutionEvidence {
        realization: "cli-local".to_owned(),
        attempt_id: Some("attempt-1".to_owned()),
        ..Default::default()
    });
    let assignment = ReceiptAssignment {
        contract: &contract,
        contract_ref: "sha256:kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk",
        derivation_ref: "sha256:dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd",
        attempt_id: "attempt-1",
        request_id: None,
    };
    let rejection = accept_receipt(&assignment, &receipt)
        .expect_err("a claimed browser-scenario success has no evidence to rest on");
    assert!(
        ["receipt_evidence_inconsistent", "receipt_verifier_unknown"].contains(&rejection.code),
        "{rejection:?}"
    );
}
