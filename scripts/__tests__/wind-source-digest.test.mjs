import { cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vite-plus/test";
import {
  REVIEWED_WIND_SOURCE_DIGEST,
  assertCurrentWindSource,
  windSourceDigest,
} from "../../docs/scripts/wind-compatibility-pages.mjs";
import { WIND_SOURCE_SHA } from "../wind-compatibility/inventory.mjs";

const root = join(dirname(fileURLToPath(import.meta.url)), "..", "..");

const temporary = [];
afterEach(() => {
  for (const directory of temporary.splice(0)) rmSync(directory, { recursive: true, force: true });
});

// A copy of exactly the inputs the Wind source digest reads.
function windInputs() {
  const directory = mkdtempSync(join(tmpdir(), "wind-source-digest-"));
  temporary.push(directory);
  cpSync(join(root, "crates/zudo-wind"), join(directory, "crates/zudo-wind"), { recursive: true });
  for (const file of ["Cargo.toml", "Cargo.lock"]) cpSync(join(root, file), join(directory, file));
  return directory;
}

function edit(directory, file, from, to) {
  const path = join(directory, file);
  const text = readFileSync(path, "utf8");
  expect(text.split(from), `${file} must contain ${JSON.stringify(from)} once`).toHaveLength(2);
  writeFileSync(path, text.replace(from, to));
}

const check = (directory) => () => assertCurrentWindSource(directory, WIND_SOURCE_SHA);

const TOKIO_RECORD = 'name = "tokio"\nversion = "';
const LIGHTNINGCSS_RECORD = 'name = "lightningcss"\nversion = "';

describe("Wind source digest (#5210)", () => {
  it("matches the reviewed pin for the checked-out sources", () => {
    expect(windSourceDigest(root).digest).toBe(REVIEWED_WIND_SOURCE_DIGEST);
    expect(check(windInputs())).not.toThrow();
  });

  it("stays green when a lock record outside the Wind closure changes", () => {
    const directory = windInputs();
    edit(directory, "Cargo.lock", TOKIO_RECORD, `${TOKIO_RECORD}0.0.0-unrelated+`);
    expect(check(directory)).not.toThrow();
  });

  it("stays green when an unrelated workspace dependency changes", () => {
    const directory = windInputs();
    edit(directory, "Cargo.toml", '\nanyhow = "', '\nanyhow = "=');
    expect(check(directory)).not.toThrow();
  });

  it("turns red when the lightningcss lock record changes", () => {
    const directory = windInputs();
    edit(directory, "Cargo.lock", LIGHTNINGCSS_RECORD, `${LIGHTNINGCSS_RECORD}0.0.0-changed+`);
    expect(check(directory)).toThrow("differs");
  });

  it("turns red when the inherited lightningcss requirement changes", () => {
    const directory = windInputs();
    edit(directory, "Cargo.toml", '\nlightningcss = "', '\nlightningcss = "=');
    expect(check(directory)).toThrow("differs");
  });

  it("turns red when a Wind dependency gains an edge into new records", () => {
    const directory = windInputs();
    const before = windSourceDigest(directory);
    edit(
      directory,
      "Cargo.lock",
      /name = "lightningcss"\n[^[]*?dependencies = \[\n/.exec(
        readFileSync(join(directory, "Cargo.lock"), "utf8"),
      )[0],
      /name = "lightningcss"\n[^[]*?dependencies = \[\n/.exec(
        readFileSync(join(directory, "Cargo.lock"), "utf8"),
      )[0] + ' "tokio",\n',
    );
    const after = windSourceDigest(directory);
    expect(after.lockRecordCount).toBeGreaterThan(before.lockRecordCount);
    expect(check(directory)).toThrow("differs");
  });

  it("turns red when a Wind source file changes", () => {
    const directory = windInputs();
    edit(directory, "crates/zudo-wind/Cargo.toml", 'name = "zudo-wind"', 'name = "zudo-wind" ');
    expect(check(directory)).toThrow("differs");
  });
});
