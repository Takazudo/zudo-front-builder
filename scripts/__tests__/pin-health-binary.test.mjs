// #4930: health's branch-binary consumers read one pinned build_binary copy.
import { chmodSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vite-plus/test";
import { parse } from "yaml";

import {
  BINARY_NAME,
  RECEIPT_NAME,
  pinBinary,
  recordBinary,
  sha256File,
  verifyPinned,
} from "../pin-health-binary.mjs";

const root = join(dirname(fileURLToPath(import.meta.url)), "..", "..");
const identity = { sourceSha: "abc123", rustc: "rustc 0.0.0", cargo: "cargo 0.0.0" };

let temp;
afterEach(() => {
  if (temp) {
    chmodSync(join(temp, "pinned", BINARY_NAME), 0o755);
    rmSync(temp, { recursive: true, force: true });
  }
  temp = undefined;
});

function setup() {
  temp = mkdtempSync(join(tmpdir(), "pin-health-binary-"));
  const source = join(temp, "zfb");
  writeFileSync(source, "build_binary bytes");
  return { source, dir: join(temp, "pinned") };
}

describe("pin-health-binary", () => {
  it("keeps the pinned copy, receipt and verified bytes identical after the source is relinked", () => {
    const { source, dir } = setup();
    const built = sha256File(source);
    const receipt = pinBinary({ source, dir, buildCommand: "cargo build", identity });
    expect(receipt).toMatchObject({ sha256: built, sourceSha: "abc123", binary: "zfb" });
    expect(receipt.build.command).toBe("cargo build");

    // A later cargo step relinks the original location.
    writeFileSync(source, "relinked by nextest");
    const result = verifyPinned({ dir, source });
    expect(result).toMatchObject({ ok: true, expected: built, actual: built });
    expect(result.sourceRelinked).toBe(true);
    expect(sha256File(join(dir, BINARY_NAME))).toBe(built);
    expect(JSON.parse(readFileSync(join(dir, RECEIPT_NAME), "utf8")).sha256).toBe(built);
  });

  it("reports an unchanged source as not relinked", () => {
    const { source, dir } = setup();
    pinBinary({ source, dir, buildCommand: "cargo build", identity });
    expect(verifyPinned({ dir, source }).sourceRelinked).toBe(false);
  });

  it("fails verification when the pinned bytes no longer match the receipt", () => {
    const { source, dir } = setup();
    pinBinary({ source, dir, buildCommand: "cargo build", identity });
    const pinned = join(dir, BINARY_NAME);
    chmodSync(pinned, 0o755);
    writeFileSync(pinned, "tampered");
    expect(verifyPinned({ dir }).ok).toBe(false);
  });

  it("refuses to pin twice or without a build command", () => {
    const { source, dir } = setup();
    expect(() => pinBinary({ source, dir, identity })).toThrow(/build-command/);
    pinBinary({ source, dir, buildCommand: "cargo build", identity });
    expect(() => pinBinary({ source, dir, buildCommand: "cargo build", identity })).toThrow(
      /already exists/,
    );
  });

  it("records a labelled binary identity line", () => {
    const { source, dir } = setup();
    pinBinary({ source, dir, buildCommand: "cargo build", identity });
    const out = join(temp, "linked.txt");
    recordBinary({ source, out, label: "after-workspace-nextest" });
    expect(readFileSync(out, "utf8")).toMatch(
      new RegExp(`^after-workspace-nextest .+ sha256=${sha256File(source)}\\n$`),
    );
  });
});

describe("health.yml wiring (#4930)", () => {
  const jobs = parse(readFileSync(join(root, ".github/workflows/health.yml"), "utf8")).jobs;
  const steps = jobs.health.steps;
  const at = (predicate) => steps.findIndex(predicate);
  const named = (fragment) => steps.find((step) => String(step.name ?? "").includes(fragment));
  const pinIndex = at((step) => step.id === "pin_binary");

  it("pins immediately after build_binary, so no cargo step can relink in between", () => {
    expect(pinIndex).toBe(at((step) => step.id === "build_binary") + 1);
    expect(steps[pinIndex].run).toContain("--source target/debug/zfb");
    expect(steps[pinIndex].run).toContain('--dir "$RUNNER_TEMP/zfb-pinned"');
    expect(steps[pinIndex].run).toContain(
      '--build-command "cargo build --workspace --all-targets"',
    );
  });

  it("points every branch-binary consumer at the pinned copy", () => {
    expect(named("ZW016").run).toContain('"$ZFB_PINNED_BIN"');
    expect(named("SDK alias packed consumer").run).toContain('ZFB_BINARY="$ZFB_PINNED_BIN"');
    expect(named("Linked-package token identity probe").env.ZFB_PROBE_BINARY).toBe(
      "${{ runner.temp }}/zfb-pinned/zfb",
    );
    expect(named("Published-preset runtime identity fixture").env.ZFB_BIN).toBe(
      "${{ runner.temp }}/zfb-pinned/zfb",
    );
    expect(named("Collect Linux x64 island-size measurements").run).toContain(
      'ZFB_SIZE_BIN="$ZFB_PINNED_BIN"',
    );
    for (const step of steps.slice(pinIndex + 1)) {
      const text = JSON.stringify({ run: step.run, env: step.env, with: step.with });
      // The dispatch-only #4012 checkpoint records the binary its own cargo
      // nextest run links, so it keeps naming the build location.
      if (text.includes("target/debug/zfb") && !String(step.name).includes("(#4012)")) {
        // Only the pre-upload verifier and the nextest-linked record name the original path.
        expect(String(step.run)).toMatch(/pin-health-binary\.mjs (verify|record)/);
      }
    }
    // The probe falls back to target/debug/zfb for local runs; CI must override it.
    expect(readFileSync(join(root, "scripts/linked-package-token-probe.mjs"), "utf8")).toContain(
      "process.env.ZFB_PROBE_BINARY",
    );
  });

  it("verifies, then uploads the pinned copy with its receipt; the browser job re-verifies", () => {
    const upload = at((step) => step.with?.name === "zfb-debug-linux-x64");
    expect(steps[upload].with.path).toBe("${{ runner.temp }}/zfb-pinned/");
    expect(steps[upload - 1].run).toContain("pin-health-binary.mjs verify");
    const browser = jobs["wasm-md-browser"].steps;
    const download = browser.findIndex((step) => step.with?.name === "zfb-debug-linux-x64");
    const verify = browser.findIndex((step) =>
      String(step.run ?? "").includes(
        "pin-health-binary.mjs verify --dir wasm-md-browser-artifacts/zfb",
      ),
    );
    const build = browser.findIndex((step) =>
      String(step.run ?? "").includes("wasm-md-browser-artifacts/zfb/zfb build"),
    );
    expect(download).toBeGreaterThanOrEqual(0);
    expect(verify).toBeGreaterThan(download);
    expect(build).toBeGreaterThan(verify);
  });
});
