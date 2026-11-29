//! Run-plan projection of a verified bundle. Values are reported, not judged:
//! route-profile validity is a later stage.

use std::collections::BTreeMap;

use ato_formation::authoring::{BoundContract, BoundDerivation, BoundStep, HTTP_CONTRACT_VERIFIER};
use serde_json::{Value, json};

// Same wire strings as ato-portable-application's OCI constants, which live in
// a native-only crate this module cannot link.
const OCI_PROTOCOL: &str = "ato.oci@1";
const OCI_IMAGE_RUNTIME: &str = "oci.image";
const OCI_PLATFORM_RUNTIME: &str = "oci.platform";
const OCI_USER_RUNTIME: &str = "oci.user";
const OCI_MEMORY_BYTES_RUNTIME: &str = "oci.memory_bytes";
const OCI_CPU_MILLIS_RUNTIME: &str = "oci.cpu_limit_millis";
const OCI_PIDS_LIMIT_RUNTIME: &str = "oci.pids_limit";
const OCI_ENTRYPOINT_RUNTIME: &str = "oci.entrypoint";
const OCI_WORKING_DIR_RUNTIME: &str = "oci.working_dir";

pub(crate) fn derivation(reference: &str, derivation: &BoundDerivation) -> Value {
    let protocol = match derivation.steps.as_slice() {
        [step] => Value::String(step.protocol.clone()),
        _ => Value::Null,
    };
    let oci = match derivation.steps.as_slice() {
        [step] if step.protocol == OCI_PROTOCOL => oci_route(derivation, step),
        _ => Value::Null,
    };
    json!({
        "ref": reference,
        "protocol": protocol,
        "oci": oci,
        "host": serde_json::to_value(&derivation.requirements.host).unwrap_or(Value::Null),
        "startup": serde_json::to_value(&derivation.requirements.startup).unwrap_or(Value::Null),
    })
}

pub(crate) fn requirements(contract: &BoundContract) -> (Vec<Value>, Vec<Value>) {
    let mut observations = Vec::new();
    let mut other_requirements = Vec::new();
    for requirement in &contract.requirements {
        if requirement.verifier == HTTP_CONTRACT_VERIFIER {
            observations.push(json!({
                "id": requirement.id,
                "verifier": requirement.verifier,
                "port": requirement.port,
                "method": requirement.method,
                "path": requirement.path,
                "status": requirement.status,
                "body_digest": requirement.body_digest,
            }));
        } else {
            other_requirements.push(json!({
                "id": requirement.id,
                "verifier": requirement.verifier,
            }));
        }
    }
    (observations, other_requirements)
}

fn oci_route(derivation: &BoundDerivation, step: &BoundStep) -> Value {
    let runtimes = &derivation.runtimes;
    json!({
        "image": runtimes.get(OCI_IMAGE_RUNTIME),
        "platform": runtimes.get(OCI_PLATFORM_RUNTIME),
        "entrypoint": runtimes.get(OCI_ENTRYPOINT_RUNTIME),
        "argv": step.argv,
        "env": step.env,
        "working_dir": runtimes.get(OCI_WORKING_DIR_RUNTIME),
        "user": runtimes.get(OCI_USER_RUNTIME),
        "memory_bytes": runtime_u64(runtimes, OCI_MEMORY_BYTES_RUNTIME),
        "cpu_limit_millis": runtime_u64(runtimes, OCI_CPU_MILLIS_RUNTIME),
        "pids_limit": runtime_u64(runtimes, OCI_PIDS_LIMIT_RUNTIME),
        "ports": derivation
            .ports
            .iter()
            .map(|port| json!({
                "id": port.id,
                "protocol": port.protocol,
                "guest_port": port.guest_port,
            }))
            .collect::<Vec<_>>(),
        "state": derivation
            .state
            .iter()
            .map(|state| json!({
                "id": state.id,
                "protocol": state.protocol,
                "mount": state.mount,
                "access": state.access,
            }))
            .collect::<Vec<_>>(),
    })
}

fn runtime_u64(runtimes: &BTreeMap<String, String>, key: &str) -> Option<u64> {
    runtimes.get(key).and_then(|value| value.parse().ok())
}
