#!/usr/bin/env node
import { policyForRelease } from "./release/source-publication-policy.mjs";
/**
 * retire-next-dist-tag.mjs
 *
 * Keeps the npm `next` dist-tag honest: **`next` exists only while it points at
 * a version strictly newer than `latest`.** Run after a publish; any `next` tag
 * that is no longer ahead of `latest` is removed from the registry.
 *
 * It also sweeps the `release-pending` holding tag (#4717) that every publish
 * uses: once `latest` (or, for a prerelease, `next`) has reached the holding
 * version, the holding tag is removed. A newer holding version — a release in
 * flight, or one npm is still processing — is kept. npm refuses only
 * `dist-tag rm latest`, so removing `release-pending` is allowed. A version
 * that finishes processing after a finalize can set `release-pending` again;
 * the next release's sweep clears it.
 *
 * Why this exists
 * ---------------
 * `latest` is maintained by npm automatically; `next` is not. zfb published its
 * whole 0.1.0-next.N line under `next`, graduated to stable at 1.0.0, shipped one
 * last prerelease (1.1.0-next.1, 2026-07-31) and then never touched the tag
 * again — so `next` sat a full major behind while `latest` walked to 2.7.1.
 * A *frozen* dist-tag is worse than a missing one: it still resolves, so
 * `@takazudo/zfb@next` and any tooling that treats `next` as a live channel
 * silently installed year-old code instead of failing loudly.
 *
 * release.yml already had the forward half of this invariant — the ALSO_LATEST
 * dual-tag gate advances `latest` alongside `next` during the prerelease phase
 * (#481). This is the missing reverse half: the graduation cleanup. Without it
 * every future prerelease line re-freezes its own stale `next` the moment it
 * ships a stable.
 *
 * Design constraints
 * ------------------
 *   - **Never fails a release.** A leftover `next` tag is cosmetic next to a
 *     published artifact; the CLI always exits 0 and reports failures as GitHub
 *     `::warning::` annotations. The invariant self-heals on the next release.
 *     The one exception in *severity* (not exit code) is an authentication
 *     failure: under OIDC-only auth an ENEEDAUTH/E401/E403/EOTP means the
 *     trusted publisher is misconfigured (or "Allow npm dist-tag" is off), which
 *     will equally break the NEXT release's dist-tag writes, so it is reported
 *     as an `::error::` annotation plus a job-summary section. It still exits 0:
 *     the packages are already published, and turning a published release red
 *     would invite a re-run that cannot fix registry-side configuration.
 *   - **OIDC only.** Writes go through npm >= 12.2.0's GitHub OIDC exchange;
 *     scripts/npm-oidc-preflight.mjs refuses (no write attempted) when OIDC is
 *     unavailable or any stored npm credential is visible.
 *   - **Read-compare-write.** The dist-tags are re-read immediately before each
 *     `rm` attempt and the decision is re-made on that fresh state, so a
 *     concurrent publish that moved `next` ahead is left alone; after `rm` they
 *     are re-read once more to confirm `next` is gone. npm offers no
 *     compare-and-swap, so a write racing between that last read and the rm
 *     cannot be excluded — the post-write re-read reports it.
 *   - **Semver-aware, not "always remove".** A genuine soak (latest=2.7.2 stable
 *     while next=3.0.0-next.1 is being tested) must survive a stable patch
 *     release, so a `next` that is still ahead of `latest` is left alone.
 *   - **No semver dependency.** The workspace root does not resolve `semver`, and
 *     a release-time script should not reach for one; the comparison below
 *     implements the semver 2.0.0 precedence rules directly.
 */

import { execFile } from "node:child_process";
import { appendFileSync } from "node:fs";
import { pathToFileURL } from "node:url";
import { promisify } from "node:util";

import { npmOidcPreflight } from "./npm-oidc-preflight.mjs";
import { cliLaunch } from "./win32-cli.mjs";

const execFileAsync = promisify(execFile);

/**
 * Every package this repo publishes, in the same order as
 * scripts/advance-latest-dist-tag.sh (its PACKAGES array). The two lists must stay identical — a
 * package that gets `latest` advanced but never gets `next` retired is exactly
 * the drift this script exists to prevent. scripts/__tests__/retire-next-dist-tag.test.mjs
 * asserts the two lists match each other AND the workspace's set of
 * non-private packages, so adding a package to only one place fails the gate.
 */
export const PUBLISHED_PACKAGES = [
  "@takazudo/zfb-darwin-arm64",
  "@takazudo/zfb-darwin-x64",
  "@takazudo/zfb-linux-arm64-gnu",
  "@takazudo/zfb-linux-x64-gnu",
  "@takazudo/zfb-win32-x64-msvc",
  "@takazudo/zfb-slugify",
  "@takazudo/zfb",
  "@takazudo/zfb-runtime",
  "@takazudo/zfb-adapter-cloudflare",
  "create-zfb",
  "@takazudo/zfb-md-wasm",
];

const SEMVER_RE = /^(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?(?:\+[0-9A-Za-z.-]+)?$/;

/** Split "1.2.3-next.4+build" into its precedence-relevant parts, or null. */
export function parseSemver(version) {
  const match = SEMVER_RE.exec(String(version ?? "").trim());
  if (!match) return null;
  return {
    major: Number(match[1]),
    minor: Number(match[2]),
    patch: Number(match[3]),
    // Build metadata is deliberately dropped — semver 2.0.0 §10: it is ignored
    // when determining version precedence.
    prerelease: match[4] === undefined ? [] : match[4].split("."),
  };
}

function comparePrereleaseIdentifiers(a, b) {
  const aNumeric = /^\d+$/.test(a);
  const bNumeric = /^\d+$/.test(b);
  // semver 2.0.0 §11: numeric identifiers always have lower precedence than
  // alphanumeric ones, and numeric ones compare numerically (so next.10 > next.9,
  // which a plain string compare gets backwards).
  if (aNumeric && bNumeric) return Math.sign(Number(a) - Number(b));
  if (aNumeric) return -1;
  if (bNumeric) return 1;
  return a < b ? -1 : a > b ? 1 : 0;
}

/**
 * Semver 2.0.0 precedence: -1 if a < b, 0 if equal, 1 if a > b.
 * Throws on an unparseable input rather than guessing — a malformed version
 * here would otherwise silently decide whether a tag gets deleted.
 */
export function compareSemver(a, b) {
  const left = parseSemver(a);
  const right = parseSemver(b);
  if (!left) throw new Error(`unparseable version: ${a}`);
  if (!right) throw new Error(`unparseable version: ${b}`);

  for (const field of ["major", "minor", "patch"]) {
    if (left[field] !== right[field]) return Math.sign(left[field] - right[field]);
  }

  // A version WITH a prerelease has lower precedence than one without (§11).
  if (left.prerelease.length === 0 && right.prerelease.length === 0) return 0;
  if (left.prerelease.length === 0) return 1;
  if (right.prerelease.length === 0) return -1;

  const shared = Math.min(left.prerelease.length, right.prerelease.length);
  for (let i = 0; i < shared; i += 1) {
    const cmp = comparePrereleaseIdentifiers(left.prerelease[i], right.prerelease[i]);
    if (cmp !== 0) return cmp;
  }
  // A larger set of prerelease fields wins when all preceding ones are equal.
  return Math.sign(left.prerelease.length - right.prerelease.length);
}

/**
 * The whole policy, as a pure function of one package's dist-tags.
 * Returns { action: "absent" | "keep" | "retire", reason }.
 */
export function decideNextTagAction(distTags) {
  const next = distTags?.next;
  const latest = distTags?.latest;

  if (!next) return { action: "absent", reason: "no 'next' dist-tag" };
  // No stable has ever shipped, so the prerelease line IS the release line.
  if (!latest) return { action: "keep", reason: "no 'latest' yet (prerelease phase)" };

  let cmp;
  try {
    cmp = compareSemver(next, latest);
  } catch (error) {
    // Unparseable on either side: refuse to delete on a guess.
    return { action: "keep", reason: `cannot compare (${error.message})` };
  }

  if (cmp > 0) {
    return {
      action: "keep",
      reason: `next=${next} is ahead of latest=${latest} (active soak)`,
    };
  }
  return {
    action: "retire",
    reason: `next=${next} is not ahead of latest=${latest}`,
  };
}

/**
 * True for npm failures that a retry cannot possibly fix: authentication and
 * permission errors (EOTP was the first one observed — the backoff loop below
 * once burned 75s per package producing identical failures). Under OIDC an
 * ENEEDAUTH means the token exchange did not yield a credential. Only network
 * blips and registry 5xx deserve a retry.
 */
export function isTerminalNpmError(message) {
  return /\bE(OTP|NEEDAUTH|401|403)\b/.test(String(message ?? ""));
}

async function runNpm(args) {
  const launch = cliLaunch("npm", args);
  const { stdout } = await execFileAsync(launch.command, launch.args, {
    encoding: "utf8",
    windowsVerbatimArguments: launch.windowsVerbatimArguments,
  });
  return stdout;
}

// npm 12 emits object-valued `view` fields as a one-element array; npm 11
// emits the object itself. Anything else is unreadable evidence, never absence.
export function parseDistTags(stdout) {
  const parsed = JSON.parse(stdout);
  const tags = Array.isArray(parsed) && parsed.length === 1 ? parsed[0] : parsed;
  if (
    !tags ||
    typeof tags !== "object" ||
    Array.isArray(tags) ||
    Object.values(tags).some((value) => typeof value !== "string" || !value.trim())
  ) {
    throw new Error(
      "npm dist-tags response must be an object or one-element object array with string values",
    );
  }
  return tags;
}

async function readDistTags(pkg, npm) {
  const stdout = await npm(["view", pkg, "dist-tags", "--json", "--prefer-online"]);
  return parseDistTags(stdout);
}

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

function writeAuthFailureSummary(summaryPath, results) {
  if (!summaryPath) return;
  const failedPkgs = results.filter((r) => r.terminal).map((r) => `\`${r.pkg}\``);
  try {
    appendFileSync(
      summaryPath,
      [
        "### :x: npm dist-tag auth failure ('next' / 'release-pending' sweep)",
        "",
        failedPkgs.length > 0
          ? `npm refused \`dist-tag rm\` for ${failedPkgs.join(", ")} with an authentication error, and the sweep stopped.`
          : "The npm OIDC preflight refused (no GitHub OIDC, a stored npm credential, or an npm older than 12.2.0); no dist-tag was touched.",
        "The packages are published; this step still exits 0 by policy, but the next release's dist-tag",
        "writes will fail the same way until the npm trusted publisher is fixed (repository, workflow",
        "`release.yml`, and the **Allow npm dist-tag** option).",
        "",
      ].join("\n"),
    );
  } catch {
    // A summary write must never fail the step.
  }
}

/**
 * The holding dist-tag every package is published under (#4717); `latest` /
 * `next` move only after verification (scripts/promote-release-channel.sh).
 */
export const HOLDING_DIST_TAG = "release-pending";

/**
 * Policy for the holding tag, as a pure function of one package's dist-tags.
 * `release-pending` is retired once the channel has caught up with it: when it
 * points at or below `latest`, or (for a prerelease holding version) at or
 * below `next`. A stable holding version is compared with `latest` only — a
 * prerelease soak on `next` says nothing about whether a stable shipped. A
 * newer holding version is a later release in flight (or one npm is still
 * processing) and is kept. Returns { action: "absent" | "keep" | "retire", reason }.
 */
export function decideReleasePendingAction(distTags) {
  const pending = distTags?.[HOLDING_DIST_TAG];
  if (!pending) return { action: "absent", reason: `no '${HOLDING_DIST_TAG}' dist-tag` };
  const parsed = parseSemver(pending);
  if (!parsed) {
    return {
      action: "keep",
      reason: `cannot compare (unparseable version: ${pending})`,
    };
  }
  const channels = ["latest"];
  if (parsed.prerelease.length > 0) channels.push("next");
  const compared = [];
  for (const channel of channels) {
    const value = distTags?.[channel];
    if (!value) continue;
    let cmp;
    try {
      cmp = compareSemver(pending, value);
    } catch {
      continue; // an unparseable channel version never justifies a delete
    }
    if (cmp <= 0) {
      return {
        action: "retire",
        reason: `${HOLDING_DIST_TAG}=${pending} is at or below ${channel}=${value}`,
      };
    }
    compared.push(`${channel}=${value}`);
  }
  return {
    action: "keep",
    reason: `${HOLDING_DIST_TAG}=${pending} is ahead of ${compared.join(", ") || "every channel tag"} (release in flight)`,
  };
}

/**
 * Remove one dist-tag from one package with read-compare-write and retry.
 * `decide` is re-run on freshly read dist-tags before every `rm`.
 *
 * The write facts (`writeAttempts`, `lastWrite`) are kept apart from the
 * observed state (`observed`): a tag that a later pre-write read shows absent
 * after an unconfirmed `rm` may have been removed by that `rm` (behind a stale
 * registry read) or by another actor, so it is never reported as `retired`.
 *
 * Returns { outcome, terminal, lastError, reason, writeAttempts, lastWrite, observed }
 * with outcome "retired" | "absent-after-attempt" | "absent" | "changed" | null.
 */
async function removeTagWithRetry({ pkg, tag, decide, reason, npm, wait, log, maxAttempts }) {
  const rmArgs = ["dist-tag", "rm", pkg, tag];
  let outcome = null;
  let terminal = false;
  let lastError = "";
  let delay = 5000;
  let currentReason = reason;
  let writeAttempts = 0;
  let lastWrite = "none";
  let observed = "unknown";
  for (let attempt = 1; attempt <= maxAttempts; attempt += 1) {
    try {
      // Re-read immediately before the write and re-decide on fresh state:
      // a concurrent publish may have moved the tag ahead (or removed it).
      const fresh = decide(await readDistTags(pkg, npm));
      if (fresh.action !== "retire") {
        currentReason = fresh.reason;
        if (fresh.action === "absent") {
          observed = "absent";
          outcome = writeAttempts > 0 ? "absent-after-attempt" : "absent";
        } else {
          observed = "retained";
          outcome = "changed";
        }
        break;
      }
      currentReason = fresh.reason;
      writeAttempts += 1;
      lastWrite = "failed";
      await npm(rmArgs);
      lastWrite = "acknowledged";
      const after = await readDistTags(pkg, npm);
      if (!after?.[tag]) {
        log(
          `  ${pkg}: removed '${tag}' (${currentReason}) — OK, confirmed by re-read (attempt ${attempt})`,
        );
        observed = "absent";
        outcome = "retired";
        break;
      }
      observed = "present";
      lastError = `re-read after rm still shows ${tag}=${after[tag]}`;
    } catch (error) {
      lastError = error.message;
      observed = "unknown";
      if (isTerminalNpmError(lastError)) {
        terminal = true;
        break;
      }
    }
    if (attempt < maxAttempts) {
      log(
        `  ${pkg}: dist-tag rm ${tag} not confirmed (attempt ${attempt}/${maxAttempts}: ${lastError}) — retrying in ${delay / 1000}s...`,
      );
      await wait(delay);
      delay *= 2;
    }
  }
  return {
    outcome,
    terminal,
    lastError,
    reason: currentReason,
    writeAttempts,
    lastWrite,
    observed,
  };
}

/**
 * Sweep one tag of one package: decide on `distTags`, then remove when the
 * policy says so. Returns { result, failed, terminal }.
 *
 * Write-path result actions: "retired" (rm acknowledged and the immediate
 * re-read confirmed absence), "absent-after-attempt" (absence first seen on a
 * later pre-write read, so this run does not claim the removal), "absent"
 * (gone before this run wrote anything), "changed" (fresh state says keep:
 * left in place) and "error".
 */
async function sweepTag({ pkg, tag, decide, distTags, dryRun, npm, wait, log, maxAttempts }) {
  const decision = decide(distTags);
  if (decision.action !== "retire") {
    log(`  ${pkg}: ${tag}: ${decision.action} — ${decision.reason}`);
    return { result: { pkg, ...decision }, failed: false, terminal: false };
  }
  if (dryRun) {
    log(`  ${pkg}: would remove '${tag}' — ${decision.reason}`);
    return {
      result: { pkg, action: "retire", dryRun: true, reason: decision.reason },
      failed: false,
      terminal: false,
    };
  }
  const { outcome, terminal, lastError, reason, writeAttempts, lastWrite, observed } =
    await removeTagWithRetry({
      pkg,
      tag,
      decide,
      reason: decision.reason,
      npm,
      wait,
      log,
      maxAttempts,
    });
  const attempt = { writeAttempts, lastWrite, observed };
  if (outcome === "changed") {
    log(`  ${pkg}: left '${tag}' in place — dist-tags changed before the write (${reason}).`);
    return {
      result: { pkg, action: "changed", reason, ...attempt },
      failed: false,
      terminal: false,
    };
  }
  if (outcome === "absent") {
    log(`  ${pkg}: '${tag}' already absent before any removal attempt (${reason}).`);
    return {
      result: { pkg, action: "absent", reason, ...attempt },
      failed: false,
      terminal: false,
    };
  }
  if (outcome === "absent-after-attempt") {
    log(
      `  ${pkg}: '${tag}' observed absent on a later re-read after ${writeAttempts} removal attempt(s) (last rm ${lastWrite}) — absence settled; removal not attributed to this run.`,
    );
    return {
      result: { pkg, action: "absent-after-attempt", reason, ...attempt },
      failed: false,
      terminal: false,
    };
  }
  if (outcome === "retired") {
    return {
      result: { pkg, action: "retired", reason, ...attempt },
      failed: false,
      terminal: false,
    };
  }
  if (terminal) {
    log(
      `::error title=npm dist-tag auth failure::${pkg}: 'npm dist-tag rm ${tag}' was refused with an authentication error (${lastError}). The release workflow authenticates only through GitHub OIDC trusted publishing: check the package's trusted publisher (repository, workflow release.yml) and that its "Allow npm dist-tag" option is enabled. Not retried.`,
    );
    return {
      result: { pkg, action: "error", terminal: true, reason: lastError, ...attempt },
      failed: true,
      terminal: true,
    };
  }
  log(
    `::warning::${pkg}: could not remove the stale '${tag}' dist-tag after ${maxAttempts} attempts (${lastError}). Manual remediation (maintainer's own interactive npm session): npm dist-tag rm ${pkg} ${tag}`,
  );
  return {
    result: { pkg, action: "error", terminal: false, reason: lastError, ...attempt },
    failed: true,
    terminal: false,
  };
}

/**
 * The CLI's final summary line, as a pure function of a sweep report.
 * "retired" counts only confirmed removals; "absent after attempt" counts a
 * settled absence first seen on a later read; a dry run counts "would retire".
 */
export function formatSweepSummary({ results, pendingResults, failed, dryRun = false }) {
  const count = (list, predicate) => list.filter(predicate).length;
  const lane = (tag, list) =>
    dryRun
      ? `'${tag}' ${count(list, (r) => r.dryRun)} would retire`
      : `'${tag}' ${count(list, (r) => r.action === "retired")} retired, ${count(list, (r) => r.action === "absent-after-attempt")} absent after attempt`;
  return `dist-tag sweep complete: ${lane("next", results)}; ${lane(HOLDING_DIST_TAG, pendingResults)}; ${failed} failed.`;
}

/**
 * Retire the `next` dist-tag wherever it is no longer ahead of `latest`, and
 * the `release-pending` holding tag wherever the channel has caught up with it.
 * Callers that write (not dry-run) must have passed the OIDC preflight; the CLI
 * below enforces that before calling this.
 *
 * @param {object} [options]
 * @param {boolean} [options.dryRun]  Decide and report, but never mutate the registry.
 * @param {string[]} [options.packages]
 * @param {(args: string[]) => Promise<string>} [options.npm]  Injected for tests.
 * @param {(ms: number) => Promise<void>} [options.wait]       Injected for tests.
 * @param {(line: string) => void} [options.log]
 * @returns {Promise<{results: Array<object>, pendingResults: Array<object>, failed: number, authFailed: boolean}>}
 *   `results` is the `next` outcome per package, `pendingResults` the
 *   `release-pending` one. Never rejects.
 */
export async function retireNextDistTag(options = {}) {
  const {
    dryRun = false,
    packages = PUBLISHED_PACKAGES,
    npm = runNpm,
    wait = sleep,
    log = console.log,
    maxAttempts = 5,
    summaryPath = process.env.GITHUB_STEP_SUMMARY,
  } = options;

  const results = [];
  const pendingResults = [];
  let failed = 0;
  let authFailed = false;
  const common = { dryRun, npm, wait, log, maxAttempts };

  for (const pkg of packages) {
    let distTags;
    try {
      distTags = await readDistTags(pkg, npm);
    } catch (error) {
      failed += 1;
      log(
        `::warning::${pkg}: could not read dist-tags (${error.message}) — 'next' and '${HOLDING_DIST_TAG}' left as-is.`,
      );
      results.push({ pkg, action: "error", reason: error.message });
      pendingResults.push({ pkg, action: "error", reason: error.message });
      continue;
    }

    for (const [tag, decide, sink] of [
      ["next", decideNextTagAction, results],
      [HOLDING_DIST_TAG, decideReleasePendingAction, pendingResults],
    ]) {
      // The `next` removal may have changed the tags; the holding-tag sweep
      // re-reads before any write, so the first read is only a pre-filter.
      const swept = await sweepTag({ pkg, tag, decide, distTags, ...common });
      sink.push(swept.result);
      if (swept.failed) failed += 1;
      if (swept.terminal) {
        authFailed = true;
        break;
      }
    }
    if (authFailed) {
      // One terminal auth failure means every remaining package will fail the
      // same way. Stop rather than replaying the same error ten times.
      log(
        `::error title=npm dist-tag auth failure::Aborting the dist-tag sweep after an auth failure; remaining packages were not attempted.`,
      );
      break;
    }
  }

  if (authFailed) writeAuthFailureSummary(summaryPath, [...results, ...pendingResults]);
  return { results, pendingResults, failed, authFailed };
}

/** Annotation lines for a preflight refusal (exported for tests). */
export function preflightRefusalLines(problems) {
  return [
    ...problems.map((p) => `::error title=npm dist-tag auth failure::${p}`),
    "::error title=npm dist-tag auth failure::npm OIDC preflight refused; no 'next' or 'release-pending' dist-tag was touched.",
  ];
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const dryRun = process.argv.includes("--dry-run");
  console.log(
    `Retiring stale 'next' and '${HOLDING_DIST_TAG}' dist-tags${dryRun ? " (DRY RUN — no registry writes)" : ""}...`,
  );
  if (!dryRun) {
    const problems = npmOidcPreflight();
    if (problems.length > 0) {
      for (const line of preflightRefusalLines(problems)) console.log(line);
      writeAuthFailureSummary(process.env.GITHUB_STEP_SUMMARY, []);
      // Always 0 (see the header): the refusal is surfaced as ::error::.
      process.exit(0);
    }
  }
  let packages;
  try {
    packages = policyForRelease(process.env.ZFB_RELEASE_SOURCE_COMMIT).names;
  } catch (error) {
    // Always 0 (see the header): a policy load failure (gh error, bad
    // ZFB_RELEASE_SOURCE_COMMIT) skips the sweep instead of reddening the release (#5140).
    console.log(
      `::warning title=npm dist-tag sweep skipped::Could not load the source publication policy (${error.message}); no 'next' or '${HOLDING_DIST_TAG}' dist-tag was touched. The sweep self-heals on the next release.`,
    );
    process.exit(0);
  }
  const { results, pendingResults, failed } = await retireNextDistTag({ dryRun, packages });
  console.log(formatSweepSummary({ results, pendingResults, failed, dryRun }));
  // Always 0: a leftover dist-tag must never redden an otherwise good release.
  // Failures are surfaced as ::warning:: (auth: ::error::) annotations above.
  process.exit(0);
}
