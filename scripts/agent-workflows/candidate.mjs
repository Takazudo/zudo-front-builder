// Compute Git objects locally. Never move a ref, edit the checkout or contact a remote.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
const git = (...args) =>
  execFileSync("git", args, {
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
    stdio: ["ignore", "pipe", "pipe"],
  });
function commit(sha) {
  assert(
    /^[a-f0-9]{40}$/.test(sha) && git("cat-file", "-t", sha).trim() === "commit",
    "expected full commit ID",
  );
}
export function mergeTree(base, develop) {
  commit(base);
  commit(develop);
  // merge-tree also prints a tree on conflicts. Only exit status zero is usable.
  const tree = git("merge-tree", "--write-tree", base, develop).trim();
  assert(/^[a-f0-9]{40}$/.test(tree), "ambiguous merge result");
  return tree;
}
export function analyze(base, develop, delivered) {
  commit(delivered);
  assert.equal(
    git("rev-parse", "--is-shallow-repository").trim(),
    "false",
    "fetch complete history first",
  );
  const tree = mergeTree(base, develop);
  const history = git(
    "log",
    "--topo-order",
    "--format=%H%n%B",
    base,
    develop,
    "^" + delivered,
    "--",
  );
  const paths = git("diff", "--no-renames", "--name-only", "-z", delivered, tree, "--")
    .split("\0")
    .filter(Boolean);
  return { base, develop, delivered, tree, history, paths };
}
export function verifyMerge(base, develop, approved) {
  assert.equal(mergeTree(base, develop), approved, "proposal changed");
  const head = git("rev-parse", "HEAD").trim();
  if (head === base) git("merge-base", "--is-ancestor", develop, base);
  else
    assert.equal(
      git("show", "-s", "--format=%P", head).trim(),
      base + " " + develop,
      "wrong merge parents",
    );
  assert.equal(git("rev-parse", "HEAD^{tree}").trim(), approved, "merge differs from proposal");
  assert.equal(git("status", "--porcelain"), "", "dirty merge checkout");
}
if (import.meta.main) {
  const [mode, ...args] = process.argv.slice(2);
  assert(
    args.length === 3 && ["analyze", "verify"].includes(mode),
    "expected analyze MAIN DEVELOP DELIVERED or verify MAIN DEVELOP TREE",
  );
  if (mode === "analyze") console.log(JSON.stringify(analyze(...args), null, 2));
  else verifyMerge(...args);
}
