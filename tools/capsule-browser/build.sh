#!/bin/sh
# Run from this checkout; the artifact is reproducible for the pinned toolchain
# and lockfile. No --max-memory link argument: the module grows linear memory
# to hold a decoded archive.
set -eu
cd "$(dirname "$0")/../.."
export SOURCE_DATE_EPOCH=0
export RUSTFLAGS="--remap-path-prefix=$PWD=/ato"
cargo build --locked -p ato-capsule-browser --target wasm32-unknown-unknown --profile capsule-wasm
artifact="${CARGO_TARGET_DIR:-target}/wasm32-unknown-unknown/capsule-wasm/ato_capsule_browser.wasm"
printf 'artifact=%s\n' "$artifact"
printf 'bytes=%s\n' "$(wc -c < "$artifact" | tr -d ' ')"
printf 'sha256=%s\n' "$(shasum -a 256 "$artifact" | cut -d ' ' -f1)"
