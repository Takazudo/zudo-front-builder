// Read-only cross-check of independently collected evidence, never publication authority.
import { REQUIRED_CONTEXTS } from "../release/verify-source-ci.mjs";
import { policyForCommit } from "../release/npm-publication-policy.mjs";
import { execFileSync } from "node:child_process";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
const git = (...args) => execFileSync("git", args, { encoding: "utf8" }).trim();

export function next(round) {
  const { target, authorized, head, base, proof, accepted, develop, packages, version } = round;
  if (target !== "main" || authorized !== true) return "no publication";
  for (const sha of [head, base, develop, accepted])
    assert(/^[a-f0-9]{40}$/.test(sha), "missing immutable identity");
  assert.equal(
    git("show", "-s", "--format=%P", accepted),
    base + " " + head,
    "wrong merge parents",
  );
  git("merge-base", "--is-ancestor", develop, head);
  const tree = git("rev-parse", accepted + "^{tree}");
  const policy = policyForCommit(accepted, { mode: round.mode });
  assert.deepEqual(
    packages.map((p) => p.name),
    policy.names,
    "source package set or order differs",
  );
  assert(typeof version === "string" && version.length, "missing release version");
  for (const { dir } of policy.packages) {
    const manifest = JSON.parse(git("show", accepted + ":" + dir + "/package.json"));
    assert.equal(manifest.version, version, "source version mismatch " + dir);
  }
  function verify(record, result, merged = false) {
    assert(record?.id && record.result === result, "missing or unsuccessful evidence");
    for (const [key, value] of Object.entries({ head, base, develop, tree, version }))
      assert.equal(record[key], value, "stale " + key);
    if (merged) assert.equal(record.accepted, accepted, "stale source evidence");
  }
  verify(proof.approval, "approved");
  verify(proof.audit, "success");
  for (const { context, workflow } of REQUIRED_CONTEXTS) {
    const check = proof.checks[context];
    verify(check, "success");
    assert.equal(check.workflow, workflow, context);
    assert.equal(check.context, context);
  }
  verify(proof.sourceCI, "success", true);
  verify(proof.admission, "success", true);
  for (const p of packages) {
    assert(["absent", "verified"].includes(p.state), "reconcile " + p.name);
    assert.equal(p.version, version, "package version mismatch");
    if (p.state === "verified") assert.equal(p.source, accepted, "identity mismatch");
  }
  const missing = packages.find((p) => p.state === "absent");
  return missing
    ? "verify publication prerequisites for " + missing.name
    : "verify delivery and sync";
}
if (import.meta.main) console.log(next(JSON.parse(readFileSync(process.argv[2], "utf8"))));
