import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import test from "node:test";

const selfhost = path.dirname(import.meta.dirname);
const workspaceTmp = path.join(selfhost, ".tmp");
fs.mkdirSync(workspaceTmp, { recursive: true });

const schema = "ato.oss-export/1";

function sha256(data) {
  return createHash("sha256").update(data).digest("hex");
}

function bytewise(left, right) {
  return Buffer.compare(Buffer.from(left, "utf8"), Buffer.from(right, "utf8"));
}

function toBuffer(data) {
  return Buffer.isBuffer(data) ? data : Buffer.from(String(data), "utf8");
}

// Computed independently of verify-oss-tree.sh; both implementations must agree.
function manifestDigest(files) {
  const paths = Object.keys(files).filter((rel) => rel !== "OSS_EXPORT.json").sort(bytewise);
  const lines = paths.map((rel) => sha256(toBuffer(files[rel])) + "  " + rel + "\n");
  return sha256(Buffer.from(lines.join(""), "utf8"));
}

function exportRecord(files, options = {}) {
  return {
    schema: options.schemaName ?? schema,
    source_commit: "0".repeat(40),
    manifest_sha256: options.manifestSha256 ?? manifestDigest(files),
  };
}

function exportRecordText(record) {
  return [
    "{",
    '  "schema": ' + JSON.stringify(record.schema) + ",",
    '  "source_commit": ' + JSON.stringify(record.source_commit) + ",",
    '  "manifest_sha256": ' + JSON.stringify(record.manifest_sha256),
    "}",
    "",
  ].join("\n");
}

function writeTree(root, files) {
  for (const [rel, data] of Object.entries(files)) {
    const target = path.join(root, ...rel.split("/"));
    fs.mkdirSync(path.dirname(target), { recursive: true });
    fs.writeFileSync(target, data);
  }
}

function writeExportTree(root, files, options = {}) {
  const record = exportRecord(files, options);
  writeTree(root, { ...files, "OSS_EXPORT.json": exportRecordText(record) });
  return record.manifest_sha256;
}

function sortedEntries(files) {
  return [...files.entries()].sort((left, right) => bytewise(left[0], right[0]));
}

function snapshotTree(root) {
  const files = new Map();
  const dirs = [];
  const walk = (dir, prefix) => {
    for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
      const rel = prefix === "" ? entry.name : prefix + "/" + entry.name;
      const target = path.join(dir, entry.name);
      if (entry.isDirectory()) {
        dirs.push(rel);
        walk(target, rel);
      } else if (entry.isFile()) {
        files.set(rel, fs.readFileSync(target).toString("base64"));
      } else {
        throw new Error("unexpected entry " + rel);
      }
    }
  };
  walk(root, "");
  dirs.sort(bytewise);
  return { files: sortedEntries(files), dirs };
}

function assertSameTree(actualRoot, expectedRoot) {
  const actual = snapshotTree(actualRoot);
  const expected = snapshotTree(expectedRoot);
  assert.deepEqual(actual.files, expected.files);
  assert.deepEqual(actual.dirs, expected.dirs);
}

function run(command, args, options = {}) {
  const result = spawnSync(command, args, { encoding: "utf8", ...options });
  if (result.error) throw result.error;
  if (result.status !== 0) {
    throw new Error(command + " " + args.join(" ") + " failed (" + result.status + "): " + result.stderr);
  }
  return result;
}

function git(root, args) {
  return run("git", args, { cwd: root });
}

const testIdentity = ["-c", "user.name=test", "-c", "user.email=test@example.com"];

function commitRepository(root) {
  git(root, ["init", "-q"]);
  git(root, ["add", "-A"]);
  git(root, [...testIdentity, "commit", "-q", "-m", "fixture"]);
  return git(root, ["rev-parse", "HEAD"]).stdout.trim();
}

function makeRepository(root, files) {
  writeTree(root, files);
  return commitRepository(root);
}

function newCase(t) {
  const dir = fs.mkdtempSync(path.join(workspaceTmp, "prepare-test."));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  return dir;
}

// prepare.sh reads versions.env and init-runtime.sh from its own directory and
// archives the Runner pins from the repository that contains that directory.
function makeSite(caseDir, pins) {
  const repository = path.join(caseDir, "repository");
  const commit = makeRepository(repository, { "README.md": "site repository\n" });
  const site = path.join(repository, "site");
  fs.mkdirSync(site, { recursive: true });
  fs.copyFileSync(path.join(selfhost, "prepare.sh"), path.join(site, "prepare.sh"));
  fs.copyFileSync(path.join(selfhost, "verify-oss-tree.sh"), path.join(site, "verify-oss-tree.sh"));
  fs.chmodSync(path.join(site, "verify-oss-tree.sh"), 0o755);
  fs.writeFileSync(
    path.join(site, "versions.env"),
    [
      "ATO_RUNNER_REV=" + commit,
      "ATO_VALIDATOR_REV=" + commit,
      "ATO_API_REV=" + pins.apiPin,
      "ATO_PWA_REV=" + pins.pwaPin,
      "",
    ].join("\n"),
  );
  fs.writeFileSync(
    path.join(site, "init-runtime.sh"),
    ["#!/bin/sh", "set -eu", ': > "$(dirname -- "$0")/.tmp/init-runtime-ran"', ""].join("\n"),
  );
  fs.chmodSync(path.join(site, "init-runtime.sh"), 0o755);
  return { repository, commit, site };
}

function runPrepare(site) {
  return spawnSync("sh", [path.join(site, "prepare.sh")], { cwd: site, encoding: "utf8" });
}

function assertPrepared(result) {
  assert.equal(result.status, 0, "prepare.sh failed\nstdout:\n" + result.stdout + "\nstderr:\n" + result.stderr);
}

function sampleApiTree() {
  return {
    "README.md": "Ato open-source API tree\n",
    "src/main.ts": "export const answer = 42;\n",
    "src/nested/data.json": '{"ok": true}\n',
    "docs/guide.md": "# guide\n",
  };
}

function sampleWebTree() {
  return {
    "index.html": "<!doctype html>\n",
    "src/app.js": "console.log('web');\n",
  };
}

function exportedSources(caseDir) {
  const apiSource = path.join(caseDir, "ato-api");
  const pwaSource = path.join(caseDir, "ato-pwa");
  const apiPin = writeExportTree(apiSource, sampleApiTree());
  const pwaPin = writeExportTree(pwaSource, sampleWebTree());
  return { apiSource, pwaSource, apiPin, pwaPin };
}

test("an exported tree at a 64-hex pin is prepared", (t) => {
  const caseDir = newCase(t);
  const { apiSource, pwaSource, apiPin, pwaPin } = exportedSources(caseDir);
  const { site } = makeSite(caseDir, { apiPin, pwaPin });

  const result = runPrepare(site);
  assertPrepared(result);

  assertSameTree(path.join(site, ".tmp", "src", apiPin), apiSource);
  assertSameTree(path.join(site, ".tmp", "src", pwaPin), pwaSource);
  assert.equal(fs.readFileSync(path.join(site, ".tmp", "init-runtime-ran"), "utf8"), "");
});

test("a git checkout holding the open-source tree at a 40-hex pin is prepared", (t) => {
  const caseDir = newCase(t);
  const apiSource = path.join(caseDir, "ato-api");
  const files = sampleApiTree();
  const record = exportRecord(files);
  writeTree(apiSource, { ...files, "OSS_EXPORT.json": exportRecordText(record) });
  const expected = snapshotTree(apiSource);
  const apiPin = commitRepository(apiSource);
  const pwaSource = path.join(caseDir, "ato-pwa");
  const pwaPin = writeExportTree(pwaSource, sampleWebTree());
  const { site } = makeSite(caseDir, { apiPin, pwaPin });

  const result = runPrepare(site);
  assertPrepared(result);

  const prepared = snapshotTree(path.join(site, ".tmp", "src", apiPin));
  assert.deepEqual(prepared.files, expected.files);
  assert.deepEqual(prepared.dirs, expected.dirs);
});

test("a git checkout without OSS_EXPORT.json is refused with the documented message", (t) => {
  const caseDir = newCase(t);
  const apiSource = path.join(caseDir, "ato-api");
  const apiPin = makeRepository(apiSource, { "src/index.ts": "export {};\n" });
  const pwaSource = path.join(caseDir, "ato-pwa");
  const pwaPin = writeExportTree(pwaSource, sampleWebTree());
  const { site } = makeSite(caseDir, { apiPin, pwaPin });

  const result = runPrepare(site);
  assert.equal(result.status, 1);
  assert.match(result.stderr, /not an open-source source tree/);
  assert.match(result.stderr, /private ato-api \/ ato-pwa repositories cannot be used directly/);
  assert.match(result.stderr, /oss:export/);
  assert.match(result.stderr, /pnpm oss:export/);
  assert.match(result.stderr, /npm run oss:export/);
  assert.match(result.stderr, /public repository/);
  assert.deepEqual(fs.readdirSync(path.join(site, ".tmp", "src")), []);
});

test("an exported tree modified after the export is refused", (t) => {
  const caseDir = newCase(t);
  const { apiSource, apiPin, pwaPin } = exportedSources(caseDir);
  fs.appendFileSync(path.join(apiSource, "README.md"), "local edit\n");
  const { site } = makeSite(caseDir, { apiPin, pwaPin });

  const result = runPrepare(site);
  assert.equal(result.status, 1);
  assert.match(result.stderr, /manifest_sha256/);
  assert.deepEqual(fs.readdirSync(path.join(site, ".tmp", "src")), []);
});

test("an exported tree with an extra file is refused", (t) => {
  const caseDir = newCase(t);
  const { apiSource, apiPin, pwaPin } = exportedSources(caseDir);
  fs.writeFileSync(path.join(apiSource, "EXTRA.txt"), "not in the manifest\n");
  const { site } = makeSite(caseDir, { apiPin, pwaPin });

  const result = runPrepare(site);
  assert.equal(result.status, 1);
  assert.match(result.stderr, /manifest_sha256/);
  assert.deepEqual(fs.readdirSync(path.join(site, ".tmp", "src")), []);
});

test("an exported tree whose digest differs from the 64-hex pin is refused", (t) => {
  const caseDir = newCase(t);
  const { apiSource, pwaPin } = exportedSources(caseDir);
  writeExportTree(apiSource, sampleApiTree());
  const otherPin = sha256("another tree");
  const { site } = makeSite(caseDir, { apiPin: otherPin, pwaPin });

  const result = runPrepare(site);
  assert.equal(result.status, 1);
  assert.match(result.stderr, /pinned digest/);
  assert.deepEqual(fs.readdirSync(path.join(site, ".tmp", "src")), []);
});

test("a tree with a symlink is refused", (t) => {
  const caseDir = newCase(t);
  const { apiSource, apiPin, pwaPin } = exportedSources(caseDir);
  fs.symlinkSync("README.md", path.join(apiSource, "link.md"));
  const { site } = makeSite(caseDir, { apiPin, pwaPin });

  const result = runPrepare(site);
  assert.equal(result.status, 1);
  assert.match(result.stderr, /not a regular file or directory/);
  assert.deepEqual(fs.readdirSync(path.join(site, ".tmp", "src")), []);
});

test("a tree with the wrong schema is refused", (t) => {
  const caseDir = newCase(t);
  const apiSource = path.join(caseDir, "ato-api");
  const apiPin = writeExportTree(apiSource, sampleApiTree(), { schemaName: "ato.oss-export/2" });
  const pwaSource = path.join(caseDir, "ato-pwa");
  const pwaPin = writeExportTree(pwaSource, sampleWebTree());
  const { site } = makeSite(caseDir, { apiPin, pwaPin });

  const result = runPrepare(site);
  assert.equal(result.status, 1);
  assert.match(result.stderr, /schema/);
  assert.deepEqual(fs.readdirSync(path.join(site, ".tmp", "src")), []);
});

for (const pin of ["not-a-revision", "a".repeat(41)]) {
  test("the pin " + JSON.stringify(pin) + " is refused", (t) => {
    const caseDir = newCase(t);
    const pwaSource = path.join(caseDir, "ato-pwa");
    const pwaPin = writeExportTree(pwaSource, sampleWebTree());
    const { site } = makeSite(caseDir, { apiPin: pin, pwaPin });

    const result = runPrepare(site);
    assert.equal(result.status, 1);
    assert.match(result.stderr, /Unsupported ATO_API_REV/);
    assert.deepEqual(fs.readdirSync(path.join(site, ".tmp", "src")), []);
  });
}

test("a prepared tree is reused, and a tampered prepared tree is refused", (t) => {
  const caseDir = newCase(t);
  const { apiSource, pwaSource, apiPin, pwaPin } = exportedSources(caseDir);
  const { site } = makeSite(caseDir, { apiPin, pwaPin });

  assertPrepared(runPrepare(site));

  fs.rmSync(apiSource, { recursive: true, force: true });
  fs.rmSync(pwaSource, { recursive: true, force: true });
  assertPrepared(runPrepare(site));

  fs.appendFileSync(path.join(site, ".tmp", "src", apiPin, "README.md"), "tampered\n");
  const result = runPrepare(site);
  assert.equal(result.status, 1);
  assert.match(result.stderr, /manifest_sha256/);
});

test("file names with spaces and non-ASCII characters are handled", (t) => {
  const caseDir = newCase(t);
  const files = {
    "ascii file.txt": "plain\n",
    "ディレクトリ 名/ファイル 名.txt": "spaces and Japanese\n",
    "x😀.txt": "non-BMP\n",
    "x･.txt": "U+FF65; bytewise it sorts before the non-BMP name\n",
  };
  const apiSource = path.join(caseDir, "ato-api");
  const apiPin = writeExportTree(apiSource, files);
  const pwaSource = path.join(caseDir, "ato-pwa");
  const pwaPin = writeExportTree(pwaSource, sampleWebTree());
  const { site } = makeSite(caseDir, { apiPin, pwaPin });

  const result = runPrepare(site);
  assertPrepared(result);

  assert.equal(apiPin.length, 64);
  assertSameTree(path.join(site, ".tmp", "src", apiPin), apiSource);
});

test("verify-oss-tree.sh prints the digest and rejects a mismatched expected digest", (t) => {
  const caseDir = newCase(t);
  const tree = path.join(caseDir, "tree");
  const digest = writeExportTree(tree, sampleApiTree());
  const script = path.join(selfhost, "verify-oss-tree.sh");

  const good = spawnSync("sh", [script, tree], { encoding: "utf8" });
  assert.equal(good.status, 0, good.stderr);
  assert.equal(good.stdout, digest + "\n");

  const matching = spawnSync("sh", [script, tree, digest], { encoding: "utf8" });
  assert.equal(matching.status, 0, matching.stderr);
  assert.equal(matching.stdout, digest + "\n");

  const mismatched = spawnSync("sh", [script, tree, "0".repeat(64)], { encoding: "utf8" });
  assert.equal(mismatched.status, 1);
  assert.equal(mismatched.stdout, "");
  assert.match(mismatched.stderr, /pinned digest/);
});
