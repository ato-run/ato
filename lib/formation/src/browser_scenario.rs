//! Browser scenarios: the immutable, content-addressed sequence of browser
//! operations a Contract requires a browser verifier to perform.
//!
//! A Browser Scenario is one more Contract requirement, not a new semantic root
//! (see `crate::authoring::BROWSER_SCENARIO_CONTRACT_VERIFIER`). The Contract
//! carries only its sha256: reference in the existing `digest` field; the
//! steps themselves are this object in the bundle closure. The object is
//! canonical JCS, so the reference a Contract pins is the digest of the bytes a
//! bundle carries.
//!
//! ## Why the operation set is closed
//!
//! A step is exactly one of `goto`, `fill`, `click`, `expect_visible`,
//! `expect_text`, `expect_count` or `wait_ms`. There is no script, eval or
//! arbitrary-expression step: a Contract states what a browser must observe, it
//! does not ship code that a verifier would have to execute. A step that names
//! anything else is refused at the boundary rather than ignored.
//!
//! ## Where execution happens
//!
//! Not here and not in the local runner. This build validates the plan and
//! binds its reference into `K`; a browser executor does not exist yet.
//! Execution and evidenced verdicts belong to a platform verifier,
//! and the local verifier reports a browser-scenario requirement as not
//! verifiable here instead of claiming a success nothing observed.
//!
//! Fixture values are non-secret test inputs, written into the object and
//! therefore into the Contract underneath it. A real secret belongs in a
//! Binding, never in `K`.
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The schema id a Browser Scenario object carries.
pub const BROWSER_SCENARIO_SCHEMA: &str = "ato.browser-scenario/1";

/// The most viewports one plan may state.
pub const MAX_VIEWPORTS: usize = 4;
/// The narrowest viewport width a plan may state, in CSS pixels.
pub const MIN_VIEWPORT: u64 = 280;
/// The widest viewport width a plan may state, in CSS pixels.
pub const MAX_VIEWPORT: u64 = 2560;
/// The most steps one plan may state.
pub const MAX_STEPS: usize = 100;
/// The longest a single `wait_ms` step may ask the verifier to wait.
pub const MAX_WAIT_MS: u64 = 10_000;
/// The longest per-step timeout a plan may state.
pub const MAX_STEP_TIMEOUT_MS: u64 = 30_000;
/// The longest total timeout a plan may state.
pub const MAX_TOTAL_TIMEOUT_MS: u64 = 600_000;
/// The longest fixture key a plan may state.
pub const MAX_FIXTURE_KEY: usize = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct BrowserScenarioError(pub &'static str);

/// The maximum admitted plan, as authored: canonical JCS is what a Contract
/// pins, not this struct.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserScenarioV1 {
    pub schema: String,
    /// The widths the verifier checks the Run at. One to four CSS pixels.
    pub viewports: Vec<u64>,
    /// Non-secret test inputs, substituted by name into `goto` and `value`.
    /// Always serialised, so an empty map has one canonical spelling.
    #[serde(default)]
    pub fixtures: BTreeMap<String, String>,
    pub steps: Vec<BrowserScenarioStepV1>,
    pub limits: BrowserScenarioLimits,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserScenarioLimits {
    pub step_timeout_ms: u64,
    pub total_timeout_ms: u64,
}

/// One browser operation. Exactly one operation key is present.
///
/// The fields are optional together because a step is one flat JSON object
/// (`BrowserScenarioStepV1::validate` enforces "exactly one");
/// `deny_unknown_fields` is what refuses a step kind this grammar does not
/// have.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserScenarioStepV1 {
    /// Navigate to an origin-relative path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goto: Option<String>,
    /// Fill the input matched by the selector.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill: Option<String>,
    /// The text a `fill` types. A fixture placeholder is substituted by name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// Click the element matched by the selector.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub click: Option<String>,
    /// Require the selector to match a visible element.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect_visible: Option<String>,
    /// Require the text to appear.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect_text: Option<String>,
    /// Require the selector to match exactly `count` elements.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect_count: Option<String>,
    /// The element count an `expect_count` step requires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<u64>,
    /// Wait, bounded by `MAX_WAIT_MS`. Not a sleep primitive for anything else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_ms: Option<u64>,
}

impl BrowserScenarioV1 {
    /// Structure and policy. Step order is semantic and preserved.
    pub fn validate(&self) -> Result<(), BrowserScenarioError> {
        if self.schema != BROWSER_SCENARIO_SCHEMA {
            return Err(BrowserScenarioError("browser_scenario_schema_unsupported"));
        }
        if self.viewports.is_empty()
            || self.viewports.len() > MAX_VIEWPORTS
            || self
                .viewports
                .iter()
                .any(|viewport| !(MIN_VIEWPORT..=MAX_VIEWPORT).contains(viewport))
        {
            return Err(BrowserScenarioError("browser_scenario_viewport_invalid"));
        }
        for key in self.fixtures.keys() {
            if !is_fixture_key(key) {
                return Err(BrowserScenarioError("browser_scenario_fixture_invalid"));
            }
        }
        if self.steps.is_empty() || self.steps.len() > MAX_STEPS {
            return Err(BrowserScenarioError("browser_scenario_step_count"));
        }
        if self.limits.step_timeout_ms == 0
            || self.limits.step_timeout_ms > MAX_STEP_TIMEOUT_MS
            || self.limits.total_timeout_ms == 0
            || self.limits.total_timeout_ms > MAX_TOTAL_TIMEOUT_MS
        {
            return Err(BrowserScenarioError("browser_scenario_limits_invalid"));
        }
        for step in &self.steps {
            step.validate(&self.fixtures)?;
        }
        Ok(())
    }

    /// JCS of the validated plan: deterministic, so the digest is the
    /// Scenario's identity.
    pub fn canonical_bytes(&self) -> Result<Vec<u8>, BrowserScenarioError> {
        self.validate()?;
        serde_jcs::to_vec(self)
            .map_err(|_| BrowserScenarioError("browser_scenario_canonicalization"))
    }

    /// sha256: of the canonical bytes: the Browser Scenario's identity.
    pub fn browser_scenario_ref(&self) -> Result<String, BrowserScenarioError> {
        let bytes = self.canonical_bytes()?;
        Ok(format!("sha256:{:x}", Sha256::digest(&bytes)))
    }

    /// Parse strict JSON, validate it, and require it to already be canonical.
    pub fn from_canonical_bytes(bytes: &[u8]) -> Result<(Self, String), BrowserScenarioError> {
        let plan: Self = serde_json::from_slice(bytes)
            .map_err(|_| BrowserScenarioError("browser_scenario_malformed"))?;
        plan.validate()?;
        if plan.canonical_bytes()? != bytes {
            return Err(BrowserScenarioError("browser_scenario_not_canonical"));
        }
        let reference = plan.browser_scenario_ref()?;
        Ok((plan, reference))
    }

    /// Parse strict JSON and validate it. Authoring files may be pretty-printed;
    /// a packer canonicalises before it stores the object.
    pub fn parse_json(bytes: &[u8]) -> Result<Self, BrowserScenarioError> {
        let plan: Self = serde_json::from_slice(bytes)
            .map_err(|_| BrowserScenarioError("browser_scenario_malformed"))?;
        plan.validate()?;
        Ok(plan)
    }
}

impl BrowserScenarioStepV1 {
    fn validate(&self, fixtures: &BTreeMap<String, String>) -> Result<(), BrowserScenarioError> {
        let operations = [
            self.goto.is_some(),
            self.fill.is_some(),
            self.click.is_some(),
            self.expect_visible.is_some(),
            self.expect_text.is_some(),
            self.expect_count.is_some(),
            self.wait_ms.is_some(),
        ];
        if operations.iter().filter(|present| **present).count() != 1 {
            return Err(BrowserScenarioError("browser_scenario_step_invalid"));
        }
        // `value` belongs to `fill` and `count` to `expect_count`; either one
        // alone is a step the grammar does not have.
        if self.value.is_some() != self.fill.is_some()
            || self.count.is_some() != self.expect_count.is_some()
        {
            return Err(BrowserScenarioError("browser_scenario_step_invalid"));
        }
        if let Some(path) = &self.goto {
            if !path.starts_with('/') {
                return Err(BrowserScenarioError("browser_scenario_step_invalid"));
            }
            validate_fixture_template(path, fixtures)?;
        }
        if let Some(value) = &self.value {
            validate_fixture_template(value, fixtures)?;
        }
        if self.wait_ms.is_some_and(|wait| wait > MAX_WAIT_MS) {
            return Err(BrowserScenarioError("browser_scenario_step_invalid"));
        }
        Ok(())
    }
}

/// A fixture key: `[a-z0-9_]{1,40}`.
pub fn is_fixture_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= MAX_FIXTURE_KEY
        && key
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

/// Every fixture placeholder in `template` must name a declared fixture.
///
/// A literal dollar sign not followed by an open brace is allowed. Anything
/// else inside the braces is refused: a placeholder that resolves to nothing is
/// a plan error, not a runtime one.
fn validate_fixture_template(
    template: &str,
    fixtures: &BTreeMap<String, String>,
) -> Result<(), BrowserScenarioError> {
    let bytes = template.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        let opening = bytes[index] == b'$' && bytes.get(index + 1) == Some(&b'{');
        if !opening {
            index += 1;
            continue;
        }
        let start = index + 2;
        let Some(relative_end) = template[start..].find('}') else {
            return Err(BrowserScenarioError(
                "browser_scenario_fixture_reference_invalid",
            ));
        };
        let Some(key) = template[start..start + relative_end].strip_prefix("fixture.") else {
            return Err(BrowserScenarioError(
                "browser_scenario_fixture_reference_invalid",
            ));
        };
        if !is_fixture_key(key) || !fixtures.contains_key(key) {
            return Err(BrowserScenarioError(
                "browser_scenario_fixture_reference_invalid",
            ));
        }
        index = start + relative_end + 1;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(steps: Vec<BrowserScenarioStepV1>) -> BrowserScenarioV1 {
        BrowserScenarioV1 {
            schema: BROWSER_SCENARIO_SCHEMA.to_owned(),
            viewports: vec![375, 1280],
            fixtures: BTreeMap::from([(
                "member_email".to_owned(),
                "member@example.test".to_owned(),
            )]),
            steps,
            limits: BrowserScenarioLimits {
                step_timeout_ms: 5_000,
                total_timeout_ms: 120_000,
            },
        }
    }

    fn goto(path: &str) -> BrowserScenarioStepV1 {
        BrowserScenarioStepV1 {
            goto: Some(path.to_owned()),
            ..Default::default()
        }
    }

    fn fill(selector: &str, value: &str) -> BrowserScenarioStepV1 {
        BrowserScenarioStepV1 {
            fill: Some(selector.to_owned()),
            value: Some(value.to_owned()),
            ..Default::default()
        }
    }

    #[test]
    fn a_valid_sequence_has_a_stable_content_address() {
        let scenario = plan(vec![
            goto("/"),
            goto("/members/${fixture.member_email}"),
            fill("input[type=email]", "${fixture.member_email}"),
            BrowserScenarioStepV1 {
                click: Some("text=Sign in".to_owned()),
                ..Default::default()
            },
            BrowserScenarioStepV1 {
                expect_visible: Some("text=Inbox".to_owned()),
                ..Default::default()
            },
            BrowserScenarioStepV1 {
                expect_text: Some("Welcome".to_owned()),
                ..Default::default()
            },
            BrowserScenarioStepV1 {
                expect_count: Some("li.item".to_owned()),
                count: Some(3),
                ..Default::default()
            },
            BrowserScenarioStepV1 {
                wait_ms: Some(250),
                ..Default::default()
            },
        ]);
        let reference = scenario.browser_scenario_ref().unwrap();
        let bytes = scenario.canonical_bytes().unwrap();
        assert_eq!(
            BrowserScenarioV1::from_canonical_bytes(&bytes).unwrap(),
            (scenario.clone(), reference.clone())
        );
        assert_eq!(reference, format!("sha256:{:x}", Sha256::digest(&bytes)));
        // Re-serialising the same plan yields the same bytes.
        let reparsed = BrowserScenarioV1::parse_json(&bytes).unwrap();
        assert_eq!(reparsed.canonical_bytes().unwrap(), bytes);
    }

    #[test]
    fn invalid_plans_are_refused_by_code() {
        let cases: Vec<(&str, BrowserScenarioV1)> = vec![
            ("browser_scenario_schema_unsupported", {
                let mut s = plan(vec![goto("/")]);
                s.schema = "ato.browser-scenario/2".to_owned();
                s
            }),
            ("browser_scenario_viewport_invalid", {
                let mut s = plan(vec![goto("/")]);
                s.viewports = Vec::new();
                s
            }),
            ("browser_scenario_viewport_invalid", {
                let mut s = plan(vec![goto("/")]);
                s.viewports = vec![1, 2, 3, 4, 5];
                s
            }),
            ("browser_scenario_viewport_invalid", {
                let mut s = plan(vec![goto("/")]);
                s.viewports = vec![MIN_VIEWPORT - 1];
                s
            }),
            ("browser_scenario_viewport_invalid", {
                let mut s = plan(vec![goto("/")]);
                s.viewports = vec![MAX_VIEWPORT + 1];
                s
            }),
            ("browser_scenario_fixture_invalid", {
                let mut s = plan(vec![goto("/")]);
                s.fixtures.insert("Member-Email".to_owned(), "x".to_owned());
                s
            }),
            ("browser_scenario_step_count", plan(Vec::new())),
            ("browser_scenario_step_count", {
                plan(vec![goto("/"); MAX_STEPS + 1])
            }),
            ("browser_scenario_limits_invalid", {
                let mut s = plan(vec![goto("/")]);
                s.limits.step_timeout_ms = MAX_STEP_TIMEOUT_MS + 1;
                s
            }),
            ("browser_scenario_limits_invalid", {
                let mut s = plan(vec![goto("/")]);
                s.limits.total_timeout_ms = MAX_TOTAL_TIMEOUT_MS + 1;
                s
            }),
            ("browser_scenario_limits_invalid", {
                let mut s = plan(vec![goto("/")]);
                s.limits.total_timeout_ms = 0;
                s
            }),
            (
                "browser_scenario_step_invalid",
                plan(vec![BrowserScenarioStepV1::default()]),
            ),
            (
                "browser_scenario_step_invalid",
                plan(vec![BrowserScenarioStepV1 {
                    goto: Some("/".to_owned()),
                    click: Some("a".to_owned()),
                    ..Default::default()
                }]),
            ),
            (
                "browser_scenario_step_invalid",
                plan(vec![BrowserScenarioStepV1 {
                    value: Some("orphan".to_owned()),
                    click: Some("a".to_owned()),
                    ..Default::default()
                }]),
            ),
            (
                "browser_scenario_step_invalid",
                plan(vec![BrowserScenarioStepV1 {
                    expect_count: Some("li".to_owned()),
                    ..Default::default()
                }]),
            ),
            (
                "browser_scenario_step_invalid",
                plan(vec![goto("relative")]),
            ),
            (
                "browser_scenario_step_invalid",
                plan(vec![BrowserScenarioStepV1 {
                    wait_ms: Some(MAX_WAIT_MS + 1),
                    ..Default::default()
                }]),
            ),
            (
                "browser_scenario_fixture_reference_invalid",
                plan(vec![fill("input", "${fixture.undeclared}")]),
            ),
            (
                "browser_scenario_fixture_reference_invalid",
                plan(vec![goto("/members/${fixture.undeclared}")]),
            ),
            (
                "browser_scenario_fixture_reference_invalid",
                plan(vec![fill("input", "${member_email}")]),
            ),
            (
                "browser_scenario_fixture_reference_invalid",
                plan(vec![fill("input", "${fixture.member_email")]),
            ),
        ];
        for (code, invalid) in cases {
            assert_eq!(invalid.validate().unwrap_err().0, code, "{invalid:?}");
        }
    }

    #[test]
    fn the_operation_set_is_closed_and_exactly_one() {
        // A step kind this grammar does not have is refused at parse time,
        // not ignored.
        for unknown in [
            r#"{"eval":"document.body"}"#,
            r#"{"script":"alert(1)"}"#,
            r#"{"goto":"/","extra":true}"#,
            r#"{"source":"/x"}"#,
        ] {
            let text = format!(
                r#"{{"schema":"ato.browser-scenario/1","viewports":[375],"steps":[{unknown}],"limits":{{"step_timeout_ms":5000,"total_timeout_ms":60000}}}}"#
            );
            assert!(
                BrowserScenarioV1::parse_json(text.as_bytes()).is_err(),
                "{unknown}"
            );
        }
        // The declared operations are each accepted on their own.
        for operation in [
            goto("/"),
            fill("input", "${fixture.member_email}"),
            BrowserScenarioStepV1 {
                click: Some("button".to_owned()),
                ..Default::default()
            },
            BrowserScenarioStepV1 {
                expect_visible: Some("#app".to_owned()),
                ..Default::default()
            },
            BrowserScenarioStepV1 {
                expect_text: Some("Ready".to_owned()),
                ..Default::default()
            },
            BrowserScenarioStepV1 {
                expect_count: Some("li".to_owned()),
                count: Some(0),
                ..Default::default()
            },
            BrowserScenarioStepV1 {
                wait_ms: Some(MAX_WAIT_MS),
                ..Default::default()
            },
        ] {
            assert!(
                plan(vec![operation.clone()]).validate().is_ok(),
                "{operation:?}"
            );
        }
        // A literal dollar sign that starts no placeholder is allowed.
        assert!(
            plan(vec![BrowserScenarioStepV1 {
                expect_text: Some("Cost: $5".to_owned()),
                ..Default::default()
            }])
            .validate()
            .is_ok()
        );
    }

    #[test]
    fn fixture_keys_follow_the_schema() {
        assert!(is_fixture_key("member_email"));
        assert!(is_fixture_key("a"));
        assert!(is_fixture_key("0"));
        assert!(is_fixture_key(&"a".repeat(MAX_FIXTURE_KEY)));
        assert!(!is_fixture_key(""));
        assert!(!is_fixture_key(&"a".repeat(MAX_FIXTURE_KEY + 1)));
        assert!(!is_fixture_key("Member"));
        assert!(!is_fixture_key("member-email"));
        assert!(!is_fixture_key("member.email"));
    }

    #[test]
    fn pretty_printed_json_is_not_its_canonical_bytes() {
        let scenario = plan(vec![goto("/")]);
        let pretty = serde_json::to_vec_pretty(&scenario).unwrap();
        assert_eq!(
            BrowserScenarioV1::from_canonical_bytes(&pretty)
                .unwrap_err()
                .0,
            "browser_scenario_not_canonical"
        );
        let canonical = scenario.canonical_bytes().unwrap();
        assert_eq!(BrowserScenarioV1::parse_json(&pretty).unwrap(), scenario);
        assert_eq!(scenario.canonical_bytes().unwrap(), canonical);
        // Unknown fields are refused, including at the top level.
        let with_unknown = String::from_utf8(canonical)
            .unwrap()
            .replace('{', "{\"extra\":true,");
        assert_eq!(
            BrowserScenarioV1::parse_json(with_unknown.as_bytes())
                .unwrap_err()
                .0,
            "browser_scenario_malformed"
        );
        // An absent fixtures map and an empty one share one canonical form.
        let without = r#"{"schema":"ato.browser-scenario/1","viewports":[375],"steps":[{"goto":"/"}],"limits":{"step_timeout_ms":5000,"total_timeout_ms":60000}}"#;
        let parsed = BrowserScenarioV1::parse_json(without.as_bytes()).unwrap();
        let mut empty = plan(vec![goto("/")]);
        empty.viewports = vec![375];
        empty.fixtures = BTreeMap::new();
        empty.limits.total_timeout_ms = 60_000;
        assert_eq!(parsed, empty);
        assert!(
            String::from_utf8(parsed.canonical_bytes().unwrap())
                .unwrap()
                .contains("\"fixtures\":{}")
        );
    }
}
