# Stage 2 inventory — pure bundle validation

Base: `origin/dev..HEAD` on `feat/capsule-browser-wasm` (stage 1). Line numbers
refer to the stage-1 commit `cefa4ead7`. The CLI path being extracted is steps
1–5 of `research-c/NOTES.md` §4.1: `decode_portable_application_bundle` →
`validate_bytes_all` / `validate_bytes_for_derivation` → `validate_bundle_closure`
→ `validate_selected_derivation`.

## 1. Foreign-crate wasm checks

`CARGO_TARGET_DIR=.tmp/device-runner/cargo-target`, `--locked --offline`,
`--target wasm32-unknown-unknown`:

| crate | command | exit |
| --- | --- | --- |
| ato-computation | `cargo check -p ato-computation` | 0 |
| ato-portable-bundle | `cargo check -p ato-portable-bundle` | 0 |
| ato-portable-validation | `cargo check -p ato-portable-validation` | 0 |
| ato-formation | `cargo check -p ato-formation --no-default-features` | 0 |
| ato-adapter-oci | `cargo check -p ato-adapter-oci` | 0 |
| ato-ipc | `cargo check -p ato-ipc` | 0 |
| ato-materializer-static-web | `cargo check -p ato-materializer-static-web` | 0 |
| ato-objects | not needed after the stage-1 move (reads were re-pointed at ato-portable-bundle); NOTES records exit 101 on fs2 | — |

So the three "foreign helper" crates named in the brief are wasm-clean in this
checkout. The blocker for reusing their helpers from `ato-portable-validation`
is not wasm but the layer rules in `tools/arch-check` (section 3).

## 2. Helpers the pure path needs from other crates

| helper | current owner | used by (line) | layer rule (source → target) |
| --- | --- | --- | --- |
| `OciUser` (FromStr/validate) | `ato-adapter-oci` (`src/lib.rs:233-269`) | `validate_route_profile` (`lib.rs:3295`), `validate_oci_service_group` (`lib.rs:3887`) | `adapter` → `portable` denied (`adapter` may target adapter-api, computation, objects, ipc, record-writer) |
| `OCI_SERVICE_GROUP_*`, `is_service_name`, `group_totals` | `ato-ipc` (`src/oci_service_group.rs`) | `validate_service_group_structure` (`lib.rs:3612`), `validate_oci_service_group` (`lib.rs:3849`) | `ipc` → `portable` denied (`ipc` may target computation only) |
| `OCI_INPUT_IDS_RUNTIME`, `parse_input_ids`, `input_env_name`, `ASSETS_INPUT_ID` | `ato-ipc` (`src/oci_component_inputs.rs`) | `validate_oci_service_group` (`lib.rs:3912-3960`) | same as above |
| `media_type_for`, `validate_relative_path` | `ato-materializer-static-web` (`src/bundle.rs:335`, `src/manifest.rs:167`) | `portable_media_type` (`lib.rs:4241`), `validate_tree` (`lib.rs:4203`), `validate_static_http_paths` (`lib.rs:4168`) | `materializer` → `portable` denied (`materializer` may target adapter-api, materializer-api, computation, objects) |

The inverse edges (`portable` → `adapter` / `ipc` / `materializer`) are also denied:
`tools/arch-check/src/main.rs:125` allows a `portable` package to target only
`computation`, `lib` and `portable`. The only common dependency layer available
to all four crates is `computation`, which is the Semantic Core and not a home
for MIME tables, path rules or an OCI user parser.

Per the brief's step-2 rule ("if the original crate cannot depend on
ato-portable-validation under tools/arch-check rules, STOP that sub-step, report
the rule, and leave the helper where it is"), every helper move is stopped and
the helpers stay in their current crates. Consequence: the route-profile half of
the pure path (`validate_selected_derivation`, `validate_initial_route_with_bundle`,
`validate_route_profile`, `validate_route_requirements`, the service-group and
native-route validators, `validate_tree`) cannot move without changing the
architecture validator, so `route_profile` stays `not_run` in this stage.

## 3. Movable closure path — apps/portable-application/src/lib.rs

Everything below is pure: no filesystem, network, process, clock or randomness.
The closure path only needs `ato-computation`, `ato-formation` (no default
features), `ato-portable-bundle`, `serde`, `serde_jcs`, `sha2`, `tar`, `base64`.

| item | line | visibility | foreign items used | disposition |
| --- | --- | --- | --- | --- |
| schema/protocol/runtime constants | 71-103 | pub | `ato_formation::native_desktop` | move (re-exported under the same root path) |
| `PortableApplicationError` + `transformation_code` | 105-136 | pub | `ato_portable_bundle::PortableBundleError`, std `io`/`path` | move |
| `ApplicationV1`, `ApplicationSurfaceV1`, `ApplicationV2`, `ApplicationBindingV1`, `ApplicationSurfaceV2`, `default_surface_path` | 138-190 | pub (fn private) | serde | move (application schema objects decoded by the reference extractors) |
| `PortableTreeV1`, `PortableTreeEntryV1` | 212-226 | pub | serde | move (tree objects walked by the reference extractors) |
| `validate_bundle_closure` | 825-877 | private → pub(crate) in the validation crate | `ato_portable_bundle::validate_portable_application_closure`, `PortableDependencyProfile`, `ato_formation::authoring::BOUND_DERIVATION_SCHEMA`, `oci_archive::verify_oci_archive` | move; becomes the browser's `closure` check |
| `validate_instance_snapshot_binding` | 879-949 | private | `ato_formation::authoring`, `ato_portable_bundle`, snapshot validation | move |
| `structured` | 4254-4271 | private | `ato_portable_bundle::{PortableApplicationBundle, PortableBundleObjectKind}` | move; `pub` in the validation crate, imported back |
| `portable_reference_registry` | 4273-4285 | private | `ato_portable_bundle::PortableReferenceRegistry` | move; `pub` in the validation crate, imported back |
| `ContractReferences`, `ApplicationReferences`, `ApplicationV2References`, `DerivationReferences`, `TreeReferences`, `TreeV2References`, `ModelSetReferences`, `ScenarioReferences`, `InstanceSnapshotReferences` | 4287-4472 | private | `ato_formation::{authoring, native_desktop, model_set, scenario}`, `ato_portable_bundle` | move |
| `parse_for_extraction`, `parse_for_extraction_ref` | 4474-4489 | private | `ato_portable_bundle`, `ato_computation::ContentRef` | move |
| `parse_ref` | 4749-4756 | private | `ato_computation::ContentRef` | move; `pub` in the validation crate, imported back |
| `profile` | 4768-4770 | private | — | move; `pub` in the validation crate, imported back |
| route-profile half (`validate_bytes`…`validate_selected_derivation`, `validated_*`, native/route/service-group validators, `validate_tree`, `validate_static_http_paths`, `validate_runtime_policy`) | 758-823, 951-1271, 2651-3600, 3612-4094, 4096-4249 | mixed | `ato-adapter-oci`, `ato-ipc`, `ato-materializer-static-web` | stays (step-2 blocker) |
| builders, materialization, run/instance/hosted code | rest | mixed | fs/process/network crates | stays |

## 4. Movable closure path — apps/portable-application/src/instance_snapshot.rs

The validation subset depends only on `ato-computation`, `ato-formation`,
`serde`, `serde_jcs`, `tar`, `serde_json`; the file's save/restore half stays.

| item | line | visibility | disposition |
| --- | --- | --- | --- |
| snapshot constants | 24-32 | mixed (`INSTANCE_SNAPSHOT_SCHEMA`, `BROWSER_INSTANCE_STATE_PROTOCOL`, `DATA_JSON_PROTOCOL`, `ASSET_ALIAS_URI_PREFIX`, `MAX_FILESYSTEM_STATE_BYTES` pub) | move; public ones re-exported from `instance_snapshot` |
| `InstanceSnapshotV1`, `InstanceSnapshotResourceV1`, `InstanceSnapshotSaveV1`, `InstanceSnapshotAssetV1`, `InstanceSnapshotAssetBindingV1`, `InstanceSnapshotAssetLocationV1` | 34-97 | pub | move (re-exported from `instance_snapshot`) |
| `BrowserStateV1`, `BrowserStateEntryV1` | 99-111 | private | move; `pub` in the validation crate, imported back |
| `validate_snapshot`, `validate_json_pointer`, `valid_slot`, `validate_snapshot_resource_bytes`, `validate_filesystem_state` | 113-395 | private / pub(crate) | move; `pub` in the validation crate, imported back |
| `canonical_state_path` | 650-673 | private | move; used by the staying capture/restore code |
| `alias_uri`, `count_alias_values` | 705-741 | private | move |
| `validate_asset_bindings` | 743-835 | pub(crate) | move; `pub` in the validation crate, imported back |
| `snapshot_ref` | 1007-1015 | private | move; used by the staying `validated_snapshot` |
| capture/restore/attach/rebind browser-state code and tests | rest | mixed | stays (fs, and tests that build native fixtures) |

## 5. Resulting structure

`lib/portable-validation` gains `error.rs`, `application.rs`, `tree.rs`,
`snapshot.rs`, `registry.rs` and `validate.rs`. `apps/portable-application`
re-exports every moved public item at its current path and imports the private
helpers back; `tools/capsule-browser` calls
`ato_portable_validation::validate_bundle_closure` for `closure`. This file is
deleted when the stage is committed.
