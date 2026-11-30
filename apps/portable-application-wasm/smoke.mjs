// Execute the built wasm module without wasm-bindgen glue.
//
// The module exports the raw validator_* ABI in addition to the wasm-bindgen
// functions, so a plain WebAssembly instance is enough to prove the artifact
// loads and runs the shared Rust decisions. This is the smoke test for the
// committed build, not a substitute for the native unit tests.
//
// usage: node smoke.mjs <artifact.wasm>
import { readFile } from "node:fs/promises";

const path = process.argv[2];
if (!path) {
  console.error("usage: node smoke.mjs <artifact.wasm>");
  process.exit(2);
}

const bytes = await readFile(path);
const module = new WebAssembly.Module(bytes);
const imports = {};
for (const entry of WebAssembly.Module.imports(module)) {
  imports[entry.module] ??= {};
  imports[entry.module][entry.name] = () => 0;
}
const instance = new WebAssembly.Instance(module, imports);
const exports = instance.exports;
const memory = exports.memory;
if (!memory) {
  throw new Error("the module exports no linear memory");
}

const abi = exports.validator_abi_version();
if (abi !== 1) {
  throw new Error("unexpected ABI version: " + abi);
}

function run(step, packed) {
  const length = Number(packed >> 32n);
  const pointer = Number(packed & 0xffffffffn);
  const text = new TextDecoder().decode(
    new Uint8Array(memory.buffer, pointer, length),
  );
  return JSON.parse(text);
}

function prepare(parts) {
  const length = parts.reduce((sum, part) => sum + part.length, 0);
  const pointer = exports.validator_prepare(length);
  const view = new Uint8Array(memory.buffer, pointer, length);
  let offset = 0;
  for (const part of parts) {
    view.set(part, offset);
    offset += part.length;
  }
}

function u32(value) {
  const bytes = new Uint8Array(4);
  new DataView(bytes.buffer).setUint32(0, value, true);
  return bytes;
}

const encoder = new TextEncoder();
const job = encoder.encode("{}");
prepare([u32(job.length), job, new Uint8Array([0])]);
const begin = run("begin", exports.validator_begin());
if (begin.status !== "rejected" || begin.code !== "hosted_job_invalid") {
  throw new Error("begin did not refuse a malformed job: " + JSON.stringify(begin));
}

const state = encoder.encode("{}");
const observations = encoder.encode(
  JSON.stringify({ schema: "ato.hosted-observations/1", http: [], tls: [] }),
);
prepare([u32(state.length), state, observations]);
const finish = run("finish", exports.validator_finish());
if (finish.status !== "rejected" || finish.code !== "hosted_state_invalid") {
  throw new Error("finish did not refuse a malformed state: " + JSON.stringify(finish));
}

console.log(
  JSON.stringify({
    smoke: "ok",
    abi,
    bytes: bytes.length,
    begin_code: begin.code,
    finish_code: finish.code,
  }),
);
