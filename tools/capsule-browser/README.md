# capsule-browser

A WebAssembly module that inspects a portable application bundle (`.capsule`)
with the repository's own Rust readers. A browser calls the same
`ato-portable-bundle` decoder and `ato-portable-validation` verifier the CLI
uses; it does not canonicalize JSON or decide Contract semantics in TypeScript.

## What the module checks

Checks run in this order; a check after the first failure is `not_run`.

| check | what it proves |
| --- | --- |
| `format` | The bytes are a canonical JCS portable application bundle, wire version 3 or 4, with a valid object shape. A v2 or unknown version fails here. |
| `contract_ref` | `index.root_contract_ref` is the canonical digest of the bundled `ato.contract/1` object. |
| `derivation_refs` | Every entry of `index.derivations` decodes as a canonical `ato.derivation/1` object whose digest is its reference. |
| `oci_archives` | Every archive of `portability.oci_archives` is a pinned Docker/OCI-layout tar whose manifest, config, layers and Docker load manifest agree. |
| `closure` | The reachable object closure from K, D and the indexed roots is complete and canonical: every reference resolves, no declared object is unreachable, the Instance snapshot binding holds, and every embedded OCI archive matches a declared Derivation. |

Not checked yet: `route_profile` (that every declared Derivation's runtime shape
is admissible). It stays `"not_run"`, so `complete` is always `false` today.
Those validators still live in `ato-portable-application` and use helpers from
`ato-adapter-oci`, `ato-ipc` and `ato-materializer-static-web`; `tools/arch-check`
forbids both directions of that dependency for the wasm-clean `portable` layer,
so they cannot move yet. **A caller must treat `complete: false` as "not fully
validated".**

## Report

`inspect(bytes)` returns one JSON object with `abi`, `ok`, `complete`,
`checks`, `error` and, when the format check passes, the bundle identity and
run plan: `bundle_sha256`, `version`, `profile`, `portability`,
`contract_ref`, `application_ref`, `instance_snapshot_ref`, `application`,
`observations`, `other_requirements`, `derivations` and `oci_archives`.
`ok` is true when no check failed. `error` is the first failing check as
`{ "check", "code", "detail" }`.

Each `oci_archives` entry reports the verified image graph and the archive
member table. `tar.ptr` is an absolute offset into `memory.buffer`;
`members[].offset` is relative to `tar.ptr` and addresses the member's content.
The bytes stay valid until the instance is dropped or `capsule_prepare` is
called again.

## ABI (version 1)

Only compiled for `wasm32`. Buffers are Rust-owned; the host never writes
through a Rust reference.

- `capsule_abi_version() -> u32` returns 1.
- `capsule_prepare(len: usize) -> usize` allocates the input buffer and returns
  its pointer. Returns 0 when `len` is 0 or larger than 768 MiB. Drops the
  previous input, report and archives.
- `capsule_inspect() -> u64` inspects the prepared input and returns
  `(len << 32) | ptr` of the UTF-8 JSON report.

```js
const { instance } = await WebAssembly.instantiate(bytes);
const input = instance.exports.capsule_prepare(data.length);
new Uint8Array(instance.exports.memory.buffer, input, data.length).set(data);
const packed = instance.exports.capsule_inspect();
const len = Number(packed >> 32n);
const ptr = Number(packed & 0xffffffffn);
const report = JSON.parse(
  new TextDecoder().decode(
    new Uint8Array(instance.exports.memory.buffer, ptr, len),
  ),
);
```

## Build

```sh
sh tools/capsule-browser/build.sh
```

The script prints the artifact path, byte size and SHA-256. The artifact is not
committed.

## Smoke test

```sh
node tools/capsule-browser/smoke.mjs <wasm> <capsule>
```

The smoke test runs the ABI over one bundle, checks that every member offset
lies inside its archive, re-hashes every `blobs/sha256/<hex>` member with
`node:crypto` and compares it with its name, and prints a one-line JSON summary.
It exits non-zero unless the module reports `ok: true` and all of those hold.
