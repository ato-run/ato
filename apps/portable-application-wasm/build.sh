#!/bin/sh
# Run from this checkout; the artifact is reproducible for the pinned toolchain
# and lockfile. The wasm module is the portable validator's Rust decisions: it
# has no filesystem, network, thread or clock imports.
set -eu
cd "$(dirname "$0")/../.."
export SOURCE_DATE_EPOCH=0
export RUSTFLAGS="--remap-path-prefix=$PWD=/ato"
cargo build --locked -p ato-portable-application-wasm --target wasm32-unknown-unknown --profile validator-wasm
artifact="${CARGO_TARGET_DIR:-target}/wasm32-unknown-unknown/validator-wasm/ato_portable_application_wasm.wasm"
printf 'artifact=%s\n' "$artifact"
printf 'bytes=%s\n' "$(wc -c < "$artifact" | tr -d ' ')"
printf 'gzip_bytes=%s\n' "$(gzip -9 -c "$artifact" | wc -c | tr -d ' ')"
printf 'sha256=%s\n' "$(shasum -a 256 "$artifact" | cut -d ' ' -f1)"
