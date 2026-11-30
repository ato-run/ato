//! Native adapter around the pure verification point.
//!
//! The decision and the receipt live in `ato-portable-verification`; the Hosted
//! wasm validator calls the same functions. This module re-exports them at their
//! historical path and adds the one conversion that needs the TLS probe's native
//! types (rustls/ring), which cannot be linked into wasm.

#![forbid(unsafe_code)]

pub use ato_portable_verification::verification::*;

use ato_formation::authoring::TlsStart;
use ato_formation::verify::RuntimeTlsObservation;

/// The probe's start mode for a Contract's TLS start mode.
///
/// The probe is a leaf crate that may not depend on the Contract layer, so the
/// two enums exist separately and this is their one conversion.
pub fn probe_tls_start(start: TlsStart) -> ato_tls_observe::TlsStart {
    match start {
        TlsStart::Implicit => ato_tls_observe::TlsStart::Implicit,
        TlsStart::SmtpStarttls => ato_tls_observe::TlsStart::SmtpStarttls,
    }
}

fn contract_tls_start(start: ato_tls_observe::TlsStart) -> TlsStart {
    match start {
        ato_tls_observe::TlsStart::Implicit => TlsStart::Implicit,
        ato_tls_observe::TlsStart::SmtpStarttls => TlsStart::SmtpStarttls,
    }
}

/// What the probe measured, in the Runtime's own observation shape. The
/// requirement only supplies the ids this attempt answers.
pub fn runtime_tls_observation(
    requirement: &RequiredTlsObservation,
    facts: ato_tls_observe::TlsFacts,
) -> RuntimeTlsObservation {
    RuntimeTlsObservation {
        requirement_id: requirement.requirement_id.clone(),
        port: requirement.port_id.clone(),
        server_name: facts.server_name,
        start: contract_tls_start(facts.start),
        presented_serial: facts.presented_serial,
        san: facts.san,
        not_before: facts.not_before,
        not_after: facts.not_after,
        days_remaining: facts.days_remaining,
        chain_length: facts.chain_length,
        trust_anchor: facts.trust_anchor,
        trusted: facts.trusted,
        handshake_completed: facts.handshake_completed,
        server_name_matches: facts.server_name_matches,
        within_validity: facts.within_validity,
    }
}
