import { execFileSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterAll, describe, expect, it } from "vitest";
import { checkSelection } from "../check-nextest-selection.mjs";

const script = join(dirname(fileURLToPath(import.meta.url)), "..", "check-nextest-selection.mjs");
const binary = "zfb::dev_sibling_watch_1678_e2e";
const a = "e2e_3163_nested_site_compiled_dist_sibling_edit_is_served";
const b = "e2e_3926_ignored_undeclared_sibling_writes_do_not_tick";
const expected = [`${binary}::${a}`, `${binary}::${b}`];

// Shape of `cargo nextest list --message-format json` (nextest 0.9.140):
// non-matching testcases stay listed with a `mismatch` filter-match status.
function testcase(ignored, matches) {
  return {
    kind: "test",
    ignored,
    "filter-match": matches ? { status: "matches" } : { status: "mismatch", reason: "expression" },
  };
}
function list(testcases, { kind = "test", binaryName = "dev_sibling_watch_1678_e2e" } = {}) {
  return {
    "test-count": Object.keys(testcases).length + 1,
    "rust-suites": {
      zfb: { "package-name": "zfb", "binary-name": "zfb", kind: "lib", testcases: {} },
      [`zfb::${binaryName}`]: {
        "package-name": "zfb",
        "binary-name": binaryName,
        kind,
        testcases,
      },
    },
  };
}
const options = { expect: expected, ignored: true };

describe("check-nextest-selection", () => {
  it("accepts exactly the two expected ignored tests", () => {
    const result = checkSelection(
      list({ [a]: testcase(true, true), [b]: testcase(true, true), other: testcase(true, false) }),
      options,
    );
    expect(result.errors).toEqual([]);
    expect(result.selected.map((test) => test.id)).toEqual(expected);
  });

  it.each([
    ["zero", {}, [`missing: ${expected[0]}`, `missing: ${expected[1]}`]],
    ["one", { [a]: testcase(true, true) }, [`missing: ${expected[1]}`]],
    [
      "an extra",
      { [a]: testcase(true, true), [b]: testcase(true, true), extra: testcase(true, true) },
      [`unexpected: ${binary}::extra`],
    ],
    [
      "a renamed",
      { [a]: testcase(true, true), [`${b}_v2`]: testcase(true, true) },
      [`missing: ${expected[1]}`, `unexpected: ${binary}::${b}_v2`],
    ],
    [
      "a non-ignored",
      { [a]: testcase(true, true), [b]: testcase(false, true) },
      [`not #[ignore]d: ${expected[1]}`],
    ],
  ])("rejects %s selection", (_label, testcases, errors) => {
    expect(checkSelection(list(testcases), options).errors).toEqual(errors);
  });

  it("rejects a same-named test in another binary", () => {
    const result = checkSelection(
      list({ [a]: testcase(true, true), [b]: testcase(true, true) }, { binaryName: "decoy" }),
      options,
    );
    expect(result.errors).toHaveLength(4);
  });

  it("rejects malformed input and empty expectations", () => {
    expect(() => checkSelection({}, options)).toThrow(/rust-suites/);
    expect(() => checkSelection(list({}), { expect: [], ignored: true })).toThrow(/no expected/);
  });

  const directory = mkdtempSync(join(tmpdir(), "nextest-selection-"));
  afterAll(() => rmSync(directory, { recursive: true, force: true }));
  const cli = (testcases) => {
    const path = join(directory, `${Object.keys(testcases).length}.json`);
    writeFileSync(path, JSON.stringify(list(testcases)));
    const args = [script, path, "--ignored", ...expected.flatMap((id) => ["--expect", id])];
    return execFileSync(process.execPath, args, { encoding: "utf8", stdio: "pipe" });
  };

  it("exits 0 on the exact set and nonzero otherwise", () => {
    expect(cli({ [a]: testcase(true, true), [b]: testcase(true, true) })).toContain(
      "matches the 2 expected test(s)",
    );
    expect(() => cli({ [a]: testcase(true, true) })).toThrow();
  });
});
