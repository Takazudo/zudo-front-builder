#!/usr/bin/env node
import { policyForRelease } from "./source-publication-policy.mjs";
// finalize-gate.mjs — admission for release.yml's finalization-only recovery
// (`finalize_only=true`, #4690). Finalization never builds or publishes a
// package; it only reconciles dist-tags, the MD/WASM digest asset, provenance
// expectations and the smoke. It may run only when the publication itself is
// already complete:
//   - every one of the 11 packages is present-verified for the source commit;
//   - every build asset (3 CI archive pairs + the 10 Darwin inputs) is on the
//     Release. A missing build asset is "blocked": use the normal recovery
//     dispatch, which rebuilds and reconciles assets.
//   - every published hosted carrier holds the binary of its Release archive,
//     and each Release .sha256 states that archive's digest (#5037). The
//     resulting hosted CLI identity is written to --hosted-identity-out for
//     the promotion step's recheck.
//
//   node scripts/release/finalize-gate.mjs --tag vX.Y.Z --source-commit SHA
//        --admission verdict.json --expectations-out FILE
//        [--hosted-identity-out FILE] [--repo owner/name]
//
// Env ZFB_FINALIZE_TARBALL_WAIT_MS (default 0): shared budget (ms) to wait for a
// registry tarball that still answers HTTP 404 (npm-package-state.mjs, #5013).
//
// Exit 0 cleared, 1 blocked, 2 usage or read error.
import { readFileSync, writeFileSync } from "node:fs";
import { execGh, isMain, repoFromEnv } from "./gh.mjs";
import { finalizeIdentity, sourceExportsCss } from "./hosted-cli-identity.mjs";
import {
  DEFAULT_REGISTRY,
  collectStates,
  expectationShape,
  parseWaitMs,
  tarballWaitLines,
} from "./npm-package-state.mjs";
import { loadReceipts, resolveNpmToken } from "./publish-receipts.mjs";
import { assetInventory } from "./release-assets-contract.mjs";

/** Pure: the finalization decision. */
export function finalizeDecision({ inventory, npm, admission }) {
  const reasons = [];
  const missingBuild = [...inventory.ci.missing, ...inventory.darwin.missing];
  if (missingBuild.length) {
    reasons.push(
      `blocked: Release build assets missing (${missingBuild.join(", ")}); use the normal recovery dispatch (release_tag without finalize_only)`,
    );
  }
  if (inventory.conflicting.length) {
    reasons.push(
      `blocked: ambiguous or not-uploaded Release assets: ${inventory.conflicting.join(", ")}`,
    );
  }
  if (!admission?.admitted) reasons.push("blocked: Darwin inputs are not admitted");
  if (npm.summary.processing?.length) {
    reasons.push(
      `blocked: npm is still processing: wait, then dispatch finalize_only (${npm.summary.processing.join(", ")})`,
    );
  }
  for (const state of ["absent", "present-unverified", "uncertain"]) {
    const names = npm.summary[state];
    if (names.length) {
      reasons.push(
        state === "absent"
          ? `blocked: npm packages not published (${names.join(", ")}); use the normal recovery dispatch`
          : `blocked: npm packages ${state} (${names.join(", ")})`,
      );
    }
  }
  return { cleared: reasons.length === 0, reasons };
}

export async function main(
  argv,
  { gh = execGh, env = process.env, request, err = process.stderr, sleep, now } = {},
) {
  const opts = {};
  for (let i = 0; i < argv.length; i += 2) {
    const key = argv[i]?.replace(/^--/, "");
    if (
      ![
        "tag",
        "source-commit",
        "admission",
        "expectations-out",
        "hosted-identity-out",
        "repo",
      ].includes(key) ||
      !argv[i + 1]
    ) {
      opts.bad = true;
      break;
    }
    opts[key] = argv[i + 1];
  }
  if (
    opts.bad ||
    !/^v\d/.test(opts.tag ?? "") ||
    !/^[0-9a-f]{40}$/.test(opts["source-commit"] ?? "") ||
    !opts.admission ||
    !opts["expectations-out"]
  ) {
    process.stderr.write(
      "usage: finalize-gate.mjs --tag vX.Y.Z --source-commit <40-hex> --admission FILE --expectations-out FILE [--hosted-identity-out FILE] [--repo owner/name]\n",
    );
    return 2;
  }
  const tarballWaitMs = parseWaitMs(env.ZFB_FINALIZE_TARBALL_WAIT_MS);
  if (tarballWaitMs === null) {
    err.write(
      `finalize-gate: ZFB_FINALIZE_TARBALL_WAIT_MS must be a non-negative integer (got '${env.ZFB_FINALIZE_TARBALL_WAIT_MS}')\n`,
    );
    return 2;
  }
  const version = opts.tag.slice(1);
  const repo = opts.repo ?? repoFromEnv(env);
  let admission;
  let assets;
  try {
    admission = JSON.parse(readFileSync(opts.admission, "utf8"));
    assets =
      JSON.parse(gh(["release", "view", opts.tag, "--repo", repo, "--json", "assets"])).assets ??
      [];
  } catch (error) {
    process.stderr.write(`finalize-gate: ${error.message}\n`);
    return 2;
  }
  const activePackages = policyForRelease(opts["source-commit"], { gh, repo }).packages.map(
    (p) => p.name,
  );
  const npm = await collectStates({
    version,
    sourceCommit: opts["source-commit"],
    packages: activePackages,
    verdict: admission,
    keepFiles: true,
    ...(request ? { request } : {}),
    ...(env.ZFB_NPM_REGISTRY ? { registry: env.ZFB_NPM_REGISTRY } : {}),
    receiptsLoader: () => loadReceipts({ tag: opts.tag, repo, gh }),
    statusToken:
      (env.ZFB_NPM_REGISTRY ?? DEFAULT_REGISTRY) === DEFAULT_REGISTRY ? resolveNpmToken(env) : null,
    tarballWaitMs,
    ...(sleep ? { sleep } : {}),
    ...(now ? { now } : {}),
    log: (line) => err.write(line),
  });
  for (const line of tarballWaitLines(npm)) err.write(line);
  for (const result of npm.packages) {
    process.stdout.write(
      `  ${result.state.padEnd(19)} ${result.name}@${version}  ${result.error ?? result.detail ?? result.method ?? ""}\n`,
    );
  }
  const decision = finalizeDecision({ inventory: assetInventory(version, assets), npm, admission });
  let hosted = null;
  if (decision.cleared) {
    // Only once publication is otherwise complete: this downloads the archives.
    try {
      hosted = finalizeIdentity({
        tag: opts.tag,
        repo,
        version,
        sourceCommit: opts["source-commit"],
        registry: npm.packages,
        activePackages,
        hasCss: sourceExportsCss({ repo, sourceCommit: opts["source-commit"], gh }),
        gh,
      });
    } catch (error) {
      process.stderr.write(`finalize-gate: hosted CLI identity: ${error.message}\n`);
      return 2;
    }
    for (const problem of hosted.problems ?? []) {
      decision.cleared = false;
      decision.reasons.push(`blocked: hosted CLI identity: ${problem}`);
    }
  }
  if (!decision.cleared) {
    for (const reason of decision.reasons) process.stdout.write(`::error::${reason}\n`);
    return 1;
  }
  if (opts["hosted-identity-out"])
    writeFileSync(opts["hosted-identity-out"], `${JSON.stringify(hosted.identity, null, 2)}\n`);
  writeFileSync(
    opts["expectations-out"],
    expectationShape(npm.packages)
      .map(({ name, expected }) => `${name}\t${version}\t${expected}\talready-present\n`)
      .join(""),
  );
  process.stdout.write(
    `Finalization cleared for ${opts.tag}: all source-policy packages present-verified, build assets complete, hosted carriers equal their Release archives.\n`,
  );
  return 0;
}

if (isMain(import.meta.url)) {
  process.exitCode = await main(process.argv.slice(2));
}
