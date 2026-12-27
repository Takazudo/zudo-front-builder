// Read-only decision over a reconstructed ledger. The release guide owns all actual writes.
import { REQUIRED_CONTEXTS } from "../release/verify-source-ci.mjs";
import { policyForCommit } from "../release/npm-publication-policy.mjs";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

export function next(round) {
  const { target, authorized, head, base, proof, accepted, develop, packages } = round;
  if (target !== "main" || authorized !== true) return "no publication";
  assert(head && base && develop && accepted && proof, "incomplete ledger");
  assert(
    proof.head === head &&
      proof.base === base &&
      proof.develop === develop &&
      proof.accepted === accepted,
    "refresh evidence",
  );
  for (const { context } of REQUIRED_CONTEXTS)
    assert.equal(proof.checks[context], "success", context);
  assert(
    [proof.sourceCI, proof.admission, proof.audit].every((v) => v === true),
    "verify source, admission and audit",
  );
  assert(
    packages.length > 0 && new Set(packages.map((p) => p.name)).size === packages.length,
    "invalid inventory",
  );
  for (const p of packages) {
    assert(["absent", "verified"].includes(p.state), "reconcile " + p.name);
    if (p.state === "verified")
      assert(p.source === accepted && p.version === round.version, "identity mismatch");
  }
  const missing = packages.find((p) => p.state === "absent");
  return missing
    ? "verify publication prerequisites for " + missing.name
    : "verify delivery and sync";
}
if (import.meta.main) {
  const ledger = JSON.parse(readFileSync(process.argv[2], "utf8"));
  const decision = next(ledger);
  if (decision !== "no publication") {
    const policy = policyForCommit(ledger.accepted, { mode: ledger.mode });
    assert.deepEqual(
      ledger.packages.map((p) => p.name),
      policy.names,
      "source package set or order differs",
    );
  }
  console.log(decision);
}
