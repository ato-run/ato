#!/usr/bin/env node
// Run the capsule-browser ABI over one bundle and verify the reported archive
// tables against the bytes the module exposes.
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";

const [wasmPath, capsulePath] = process.argv.slice(2);
if (!wasmPath || !capsulePath) {
  console.error("usage: node smoke.mjs <wasm> <capsule>");
  process.exit(2);
}

function fail(message) {
  console.error(`smoke failed: ${message}`);
  process.exit(1);
}

const wasm = await WebAssembly.compile(readFileSync(wasmPath));
const instance = await WebAssembly.instantiate(wasm, {});
const exports = instance.exports;
if (typeof exports.capsule_abi_version !== "function") {
  fail("capsule_abi_version is missing");
}
if (exports.capsule_abi_version() !== 1) {
  fail(`unexpected ABI version ${exports.capsule_abi_version()}`);
}

const bundle = readFileSync(capsulePath);
const input = exports.capsule_prepare(bundle.length);
if (input === 0) {
  fail("capsule_prepare refused the bundle");
}
new Uint8Array(exports.memory.buffer, input, bundle.length).set(bundle);

const packed = exports.capsule_inspect();
if (packed === 0n || packed === 0) {
  fail("capsule_inspect returned no report");
}
const reportLength = Number(BigInt.asUintN(64, BigInt(packed)) >> 32n);
const reportPointer = Number(BigInt.asUintN(64, BigInt(packed)) & 0xffffffffn);
const reportBytes = new Uint8Array(
  exports.memory.buffer,
  reportPointer,
  reportLength,
);
const report = JSON.parse(new TextDecoder().decode(reportBytes));

const memory = () => new Uint8Array(exports.memory.buffer);
const summary = {
  ok: report.ok,
  complete: report.complete,
  checks: report.checks,
  contract_ref: report.contract_ref ?? null,
  derivations: (report.derivations ?? []).map((entry) => entry.ref),
  archives: [],
};
if (report.ok !== true) {
  console.error(JSON.stringify({ ...summary, error: report.error }, null, 2));
  fail("the module did not accept the bundle");
}

for (const archive of report.oci_archives ?? []) {
  const { ptr, len } = archive.tar;
  const tar = memory().subarray(ptr, ptr + len);
  if (ptr < 0 || len < 0 || ptr + len > exports.memory.buffer.byteLength) {
    fail(`archive ${archive.image} is outside module memory`);
  }
  let blobCount = 0;
  let totalBytes = 0;
  for (const member of archive.members) {
    if (
      member.offset < 0 ||
      member.size < 0 ||
      member.offset + member.size > len
    ) {
      fail(
        `member ${member.path} of ${archive.image} is outside its archive`,
      );
    }
    totalBytes += member.size;
    const name = member.path.match(/^blobs\/sha256\/([0-9a-f]{64})$/);
    if (!name) {
      continue;
    }
    blobCount += 1;
    const content = tar.subarray(member.offset, member.offset + member.size);
    const digest = createHash("sha256").update(content).digest("hex");
    if (digest !== name[1]) {
      fail(`blob ${member.path} of ${archive.image} does not match its name`);
    }
  }
  summary.archives.push({
    image: archive.image,
    platform: archive.platform,
    members: archive.members.length,
    blobs: blobCount,
    bytes: totalBytes,
  });
}

console.log(JSON.stringify(summary));
