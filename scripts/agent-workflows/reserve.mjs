// One independent reservation per origin. Only an explicit approved claim writes.
import { execFileSync } from "node:child_process";
import { mergeTree } from "./candidate.mjs";
import { randomUUID } from "node:crypto";
import { readFileSync } from "node:fs";
import assert from "node:assert/strict";

const ref = "refs/heads/release/reservation";
const git = (...args) =>
  execFileSync("git", args, { encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] }).trim();
const current = () => git("ls-remote", "--refs", "origin", ref).split(/\s/)[0];
function claim({ base, develop, tree, targets, authorized, confirm, confirmed }) {
  assert(
    authorized === true && typeof confirm === "boolean" && (!confirm || confirmed === true),
    "owner confirmation required",
  );
  assert(
    Array.isArray(targets) &&
      targets.length &&
      targets.every((t) => ["npm", "binaries", "docs", "showcase"].includes(t)),
    "invalid destinations",
  );
  assert.equal(mergeTree(base, develop), tree, "approved tree required");
  const existing = current();
  if (existing) return { claimed: false, reservation: existing };
  for (const [branch, sha] of Object.entries({ main: base, develop })) {
    assert.equal(
      git("ls-remote", "--refs", "origin", "refs/heads/" + branch).split(/\s/)[0],
      sha,
      "refresh proposal",
    );
  }
  // An unrelated root with a unique nonce cannot fast-forward another claimant.
  const message = JSON.stringify({ base, develop, tree, targets, id: randomUUID() });
  const oid = git("commit-tree", git("rev-parse", base + "^{tree}"), "-m", message);
  try {
    git("push", "origin", oid + ":" + ref);
  } catch (error) {
    const winner = current();
    if (!winner) throw error;
    return { claimed: false, reservation: winner };
  }
  assert.equal(current(), oid, "lost reservation");
  return { claimed: true, reservation: oid };
}
if (import.meta.main) {
  assert(
    process.argv.length === 4 && process.argv[2] === "--claim",
    "expected --claim proposal.json",
  );
  console.log(JSON.stringify(claim(JSON.parse(readFileSync(process.argv[3], "utf8")))));
}
