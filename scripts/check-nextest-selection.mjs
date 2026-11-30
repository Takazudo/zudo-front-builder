#!/usr/bin/env node
// Assert that a `cargo nextest list --message-format json` selection is
// exactly the expected set of tests (#4926). A filter that matches 0, 1, an
// extra or a renamed test must fail before `cargo nextest run` can report a
// partial selection as success.
//
//   node scripts/check-nextest-selection.mjs <list.json> \
//     --ignored --expect <package>::<binary>::<test> [--expect ...]
import { readFileSync } from "node:fs";

export function selectedTests(list) {
  const suites = list?.["rust-suites"];
  if (!suites || typeof suites !== "object") throw Error("nextest list JSON has no rust-suites");
  const selected = [];
  for (const suite of Object.values(suites)) {
    for (const [name, testcase] of Object.entries(suite.testcases ?? {})) {
      if (testcase?.["filter-match"]?.status !== "matches") continue;
      selected.push({
        id: `${suite["package-name"]}::${suite["binary-name"]}::${name}`,
        kind: suite.kind,
        ignored: testcase.ignored === true,
      });
    }
  }
  return selected.sort((a, b) => a.id.localeCompare(b.id));
}

export function checkSelection(list, { expect, ignored }) {
  if (!Array.isArray(expect) || expect.length === 0) throw Error("no expected tests given");
  const wanted = [...new Set(expect)].sort();
  if (wanted.length !== expect.length) throw Error("duplicate expected test");
  const selected = selectedTests(list);
  const errors = [];
  const ids = selected.map((test) => test.id);
  for (const id of wanted) if (!ids.includes(id)) errors.push(`missing: ${id}`);
  for (const test of selected) {
    if (!wanted.includes(test.id)) errors.push(`unexpected: ${test.id}`);
    else if (test.kind !== "test") errors.push(`not an integration test binary: ${test.id}`);
    else if (ignored && !test.ignored) errors.push(`not #[ignore]d: ${test.id}`);
  }
  return { selected, errors };
}

function parseArgs(argv) {
  const [path, ...rest] = argv;
  const options = { expect: [], ignored: false };
  for (let i = 0; i < rest.length; i++) {
    if (rest[i] === "--ignored") options.ignored = true;
    else if (rest[i] === "--expect" && rest[i + 1]) options.expect.push(rest[++i]);
    else throw Error(`unknown argument: ${rest[i]}`);
  }
  if (!path) throw Error("missing nextest list JSON path");
  return { path, options };
}

function main() {
  const { path, options } = parseArgs(process.argv.slice(2));
  const { selected, errors } = checkSelection(JSON.parse(readFileSync(path, "utf8")), options);
  for (const test of selected)
    console.log(`selected: ${test.id}${test.ignored ? " (ignored)" : ""}`);
  if (errors.length) {
    for (const error of errors) console.error(`::error::nextest selection ${error}`);
    process.exit(1);
  }
  console.log(`nextest selection matches the ${selected.length} expected test(s)`);
}

if (process.argv[1] && import.meta.filename === process.argv[1]) main();
