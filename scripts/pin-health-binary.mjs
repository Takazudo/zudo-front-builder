#!/usr/bin/env node
// Pin the `build_binary` zfb for health's branch-binary consumers (#4930).
//
// Later cargo steps in the same job (`cargo nextest run --workspace`, the
// md-extras `--features test-utils` run) relink `target/debug/zfb` with a
// different feature unification. Consumers that should run the exact
// `build_binary` output read a copy taken right after that step instead, and
// a receipt beside it ties the copy to its source SHA, build command and hash.
//
//   node scripts/pin-health-binary.mjs pin --source target/debug/zfb --dir <dir> \
//     --build-command "cargo build --workspace --all-targets"
//   node scripts/pin-health-binary.mjs verify --dir <dir> [--source target/debug/zfb]
//   node scripts/pin-health-binary.mjs record --source target/debug/zfb --out <file> --label <label>

import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  chmodSync,
  copyFileSync,
  existsSync,
  mkdirSync,
  readFileSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { basename, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

export const RECEIPT_NAME = "receipt.json";
export const BINARY_NAME = "zfb";

export function sha256File(path) {
  return createHash("sha256").update(readFileSync(path)).digest("hex");
}

function capture(command, args) {
  try {
    return execFileSync(command, args, { encoding: "utf8" }).trim();
  } catch {
    return null;
  }
}

/** Environment facts recorded in the receipt; injectable for tests. */
export function defaultIdentity(env = process.env) {
  return {
    sourceSha: capture("git", ["rev-parse", "HEAD"]),
    githubSha: env.GITHUB_SHA ?? null,
    githubRef: env.GITHUB_REF ?? null,
    runId: env.GITHUB_RUN_ID ?? null,
    runAttempt: env.GITHUB_RUN_ATTEMPT ?? null,
    rustc: capture("rustc", ["-vV"]),
    cargo: capture("cargo", ["-V"]),
  };
}

export function pinBinary({ source, dir, buildCommand, identity = defaultIdentity() }) {
  if (!existsSync(source)) throw new Error(`pin: source binary does not exist: ${source}`);
  if (!buildCommand) throw new Error("pin: --build-command is required");
  mkdirSync(dir, { recursive: true });
  const pinned = join(dir, BINARY_NAME);
  if (existsSync(pinned)) throw new Error(`pin: ${pinned} already exists; pin once per job`);
  copyFileSync(source, pinned);
  chmodSync(pinned, 0o555);
  const sha256 = sha256File(pinned);
  if (sha256 !== sha256File(source)) {
    throw new Error("pin: copy does not match the source bytes");
  }
  const receipt = {
    schema: 1,
    binary: BINARY_NAME,
    sha256,
    size: statSync(pinned).size,
    pinnedFrom: resolve(source),
    pinnedAt: new Date().toISOString(),
    build: { command: buildCommand, profile: "debug" },
    ...identity,
  };
  writeFileSync(join(dir, RECEIPT_NAME), JSON.stringify(receipt, null, 2) + "\n");
  return receipt;
}

/**
 * Re-hash the pinned copy against its receipt. `source` (optional) is the
 * original build location; a relink there is expected and only reported.
 */
export function verifyPinned({ dir, source }) {
  const receiptPath = join(dir, RECEIPT_NAME);
  const pinned = join(dir, BINARY_NAME);
  if (!existsSync(receiptPath)) throw new Error(`verify: missing ${receiptPath}`);
  if (!existsSync(pinned)) throw new Error(`verify: missing ${pinned}`);
  const receipt = JSON.parse(readFileSync(receiptPath, "utf8"));
  const actual = sha256File(pinned);
  const result = { ok: actual === receipt.sha256, expected: receipt.sha256, actual };
  if (source !== undefined) {
    result.sourceSha256 = existsSync(source) ? sha256File(source) : null;
    result.sourceRelinked = result.sourceSha256 !== receipt.sha256;
  }
  return result;
}

/** Append one `label path sha256` line identifying a binary at this point. */
export function recordBinary({ source, out, label }) {
  if (!existsSync(source)) throw new Error(`record: source binary does not exist: ${source}`);
  const line = `${label} ${resolve(source)} sha256=${sha256File(source)}\n`;
  writeFileSync(out, line, { flag: "a" });
  return line;
}

function parseArgs(argv) {
  const [command, ...rest] = argv;
  const options = {};
  for (let i = 0; i < rest.length; i += 2) {
    const key = rest[i];
    if (!key?.startsWith("--") || rest[i + 1] === undefined) {
      throw new Error(`unexpected argument: ${key}`);
    }
    options[key.slice(2)] = rest[i + 1];
  }
  return { command, options };
}

export function main(argv) {
  const { command, options } = parseArgs(argv);
  if (command === "pin") {
    const receipt = pinBinary({
      source: options.source,
      dir: options.dir,
      buildCommand: options["build-command"],
    });
    console.log(JSON.stringify(receipt, null, 2));
    return 0;
  }
  if (command === "verify") {
    const result = verifyPinned({ dir: options.dir, source: options.source });
    console.log(JSON.stringify(result, null, 2));
    if (!result.ok) {
      console.error(
        `${basename(options.dir)}/${BINARY_NAME} sha256 ${result.actual} does not match receipt ${result.expected}`,
      );
      return 1;
    }
    return 0;
  }
  if (command === "record") {
    process.stdout.write(recordBinary(options));
    return 0;
  }
  throw new Error(`unknown command: ${command ?? "(none)"} (expected pin, verify or record)`);
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    process.exitCode = main(process.argv.slice(2));
  } catch (error) {
    console.error(error instanceof Error ? error.message : String(error));
    process.exitCode = 2;
  }
}
