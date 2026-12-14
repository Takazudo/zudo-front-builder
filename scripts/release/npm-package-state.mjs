#!/usr/bin/env node
// npm-package-state.mjs — read-only per-package registry state for one release
// version, bound to the release SOURCE commit (#4690).
//
//   node scripts/release/npm-package-state.mjs --version V --source-commit SHA
//        [--admission verdict.json] [--hosted-identity identity.json] [--package NAME ...] [--tarball-integrity SRI] [--json | --tsv]
//        [--require-all-verified] [--expectations-out FILE] [--registry URL]
//        [--tag vX.Y.Z (or env ZFB_RELEASE_TAG)] [--repo owner/name]
//
// Env ZFB_NPM_STATE_TARBALL_WAIT_MS (default 0) opts into a bounded wait for a
// registry tarball that answers HTTP 404 (npm's CDN can serve the metadata
// minutes before a large carrier tarball, epic #5013). One budget is shared by
// every package of the invocation; only a tarball 404 is retried, and an
// exhausted budget keeps the row `uncertain` with the unchanged
// `GET <tarball> answered HTTP 404` detail. Attempts and elapsed time go to
// stderr and the JSON `tarballWait` field, never into that detail.
//
// States:
//   absent              every bounded re-read answered a definitive 404
//                       (E404/ETARGET); nothing else is ever called absent.
//   present-verified    the version exists AND its identity matches the source
//                       commit (see below) and its tarball contents passed inspection.
//   present-unverified  the version exists but nothing ties it to the source
//                       commit, or something contradicts it. Fail closed.
//   processing          npm accepted the publish but the version still reads
//                       E404: a receipt says publish-accepted/processing, or
//                       the authenticated status API answers a known
//                       non-published status (e.g. validating). Never absent,
//                       never republished (E409 "previously staged").
//   uncertain           a network/5xx/auth/parse failure; the original error is
//                       kept in `error`. Fail closed. A status-API 401/403 is
//                       uncertain too: a rejected credential proves nothing
//                       about presence (#4719).
//
// Identity, in order:
//   1. SLSA provenance: the attestation bundle's DSSE payload subject digest
//      equals dist.integrity and its resolvedDependencies gitCommit equals SHA.
//      An attestation naming another commit is present-unverified.
//   2. otherwise, with --tarball-integrity, the registry dist.integrity equals
//      the locally packed tarball's (an exact byte match);
//   3. otherwise `gitHead` equals SHA (npm records it for platform carriers).
//   4. otherwise, for a Darwin carrier with --admission, the packed `zfb` and
//      `zfb-css.node` equal the admitted binary/addon digests.
//   With --admission, a Darwin carrier must ALSO match the admitted digests even
//   when (1)-(3) matched: its bytes come only from the owner-Mac admission.
//   With --hosted-identity (#5037), a hosted carrier (linux x64/arm64, win32)
//   must ALSO match the identity's binary/addon digests: the registry carrier
//   and the Release archive must hold the same CLI bytes.
//
// This proves binding, not authenticity: the attestation signature is checked
// by scripts/verify-release-delivery.mjs, not here.
//
// Exit 0 evaluated (and, with --require-all-verified, every package is
// present-verified); 1 --require-all-verified not satisfied; 2 usage error.
import { createHash } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
import { PUBLISHED_PACKAGES } from "../retire-next-dist-tag.mjs";
import { readBoundedResponse, ResponseSizeError } from "./bounded-response.mjs";
import { execGh, isMain, repoFromEnv } from "./gh.mjs";
import { NPM_TARBALL_LIMITS, readNpmPayload } from "./npm-tarball-members.mjs";
import {
  hostedCarrierProblems,
  identityProblems,
  targetForPackage,
} from "./hosted-cli-contract.mjs";
import {
  PROCESSING_OUTCOMES,
  loadReceipts,
  resolveNpmToken,
  supportDeadline,
} from "./publish-receipts.mjs";

import { policyForRelease } from "./source-publication-policy.mjs";

export const DEFAULT_REGISTRY = "https://registry.npmjs.org";
export const SLSA_PROVENANCE_V1 = "https://slsa.dev/provenance/v1";

export const DARWIN_CARRIERS = Object.freeze({
  "@takazudo/zfb-darwin-arm64": "aarch64-apple-darwin",
  "@takazudo/zfb-darwin-x64": "x86_64-apple-darwin",
});

export const STATES = Object.freeze([
  "absent",
  "present-verified",
  "present-unverified",
  "processing",
  "uncertain",
]);

// GET /-/package/{name}/version/{v}/status (authenticated) answers
// {"status":"validating"} while npm holds a version in pre-publication
// processing. Only statuses listed here count as processing.
const PROCESSING_STATUSES = Object.freeze(["validating"]);

class ReadError extends Error {
  constructor(message, { status = null, cause } = {}) {
    super(message);
    this.status = status;
    this.cause = cause;
  }
}

function registryPath(name) {
  return name.startsWith("@") ? `@${encodeURIComponent(name.slice(1))}` : encodeURIComponent(name);
}

function sleep(ms) {
  return ms > 0 ? new Promise((resolve) => setTimeout(resolve, ms)) : Promise.resolve();
}

/**
 * Tarball-404 wait shape: 15 s doubling to at most 120 s between GETs. A retry
 * starts only while the shared budget still covers its pause plus the full
 * `requestTimeoutMs` (defaultRequest's own timeout), so the remaining-budget
 * cap on a retry's timeout never binds: no retry is ever a shortened request,
 * and a timeout inside that full window is a genuine failure (epic #5013 D5).
 */
export const TARBALL_WAIT_DEFAULTS = Object.freeze({
  backoffMs: 15000,
  maxBackoffMs: 120000,
  requestTimeoutMs: 30000,
});

/** Strict non-negative integer milliseconds; unset or empty is 0, anything else null. */
export function parseWaitMs(value) {
  if (value === undefined || value === null || value === "") return 0;
  return /^\d+$/.test(String(value)) ? Number(value) : null;
}

/** Default HTTP reader for registry metadata and tarball bytes. */
export async function defaultRequest(url, { timeoutMs = 30000, headers, maxBytes } = {}) {
  let response;
  try {
    response = await fetch(url, { signal: AbortSignal.timeout(timeoutMs), headers });
  } catch (error) {
    throw new ReadError(`GET ${url} failed: ${error.message}`, { cause: error });
  }
  if (maxBytes !== undefined) {
    if (response.status !== 200) {
      await response.body?.cancel().catch(() => {});
      return { status: response.status, body: Buffer.alloc(0) };
    }
    return { status: response.status, body: await readBoundedResponse(response, maxBytes) };
  }
  const body = Buffer.from(await response.arrayBuffer());
  return { status: response.status, body };
}

/**
 * Bounded read of <name>@<version>. Returns { record } or { absent: true }.
 * A non-404 failure throws ReadError (→ uncertain) and is never retried into
 * "absent".
 */
export async function readVersion(name, version, { registry, request, absentReads, delayMs }) {
  const url = `${registry}/${registryPath(name)}/${encodeURIComponent(version)}`;
  let lastNotFound = "";
  for (let attempt = 1; attempt <= absentReads; attempt++) {
    const response = await request(url);
    if (response.status === 200) {
      try {
        return { record: JSON.parse(response.body.toString("utf8")) };
      } catch (error) {
        throw new ReadError(`GET ${url}: malformed JSON: ${error.message}`, { status: 200 });
      }
    }
    if (response.status !== 404) {
      throw new ReadError(
        `GET ${url} answered HTTP ${response.status}: ${response.body.toString("utf8").slice(0, 300)}`,
        { status: response.status },
      );
    }
    lastNotFound = response.body.toString("utf8").slice(0, 200);
    if (attempt < absentReads) await sleep(delayMs);
  }
  return { absent: true, detail: `E404 on ${absentReads} read(s): ${lastNotFound}` };
}

function integrityHex(integrity) {
  const match = /^sha512-(.+)$/.exec(integrity ?? "");
  return match ? Buffer.from(match[1], "base64").toString("hex") : null;
}

/** Pure: extract { subjectSha512, gitCommit } from an attestations body. */
export function provenanceIdentity(body) {
  const entries = (body?.attestations ?? []).filter(
    (entry) => entry?.predicateType === SLSA_PROVENANCE_V1,
  );
  if (entries.length !== 1) {
    throw new Error(`expected one SLSA provenance attestation, found ${entries.length}`);
  }
  const envelope = entries[0].bundle?.dsseEnvelope;
  if (envelope?.payloadType !== "application/vnd.in-toto+json" || !envelope.payload) {
    throw new Error("provenance bundle has no in-toto DSSE payload");
  }
  const statement = JSON.parse(Buffer.from(envelope.payload, "base64").toString("utf8"));
  if (statement.predicateType !== SLSA_PROVENANCE_V1) {
    throw new Error(`DSSE statement predicateType is ${statement.predicateType}`);
  }
  const subjects = statement.subject ?? [];
  if (subjects.length !== 1) throw new Error(`statement has ${subjects.length} subjects`);
  const commits = (statement.predicate?.buildDefinition?.resolvedDependencies ?? [])
    .map((dependency) => dependency?.digest?.gitCommit)
    .filter(Boolean);
  if (commits.length !== 1) throw new Error(`statement names ${commits.length} git commits`);
  return {
    subjectName: subjects[0].name,
    subjectSha512: subjects[0].digest?.sha512 ?? null,
    gitCommit: commits[0],
  };
}

/** Pure: compare a packed Darwin carrier to the admission verdict. */
export function darwinDigestProblems(files, verdict, triple) {
  const target = verdict?.targets?.[triple];
  if (!verdict?.admitted || !target?.binary?.sha256 || !target?.addon?.sha256) {
    return [`admission verdict has no admitted ${triple} binary/addon digests`];
  }
  const problems = [];
  for (const [path, expected] of [
    ["zfb", target.binary.sha256],
    ["zfb-css.node", target.addon.sha256],
  ]) {
    const entry = files.get(path);
    if (!entry) problems.push(`package/${path} is missing from the packed carrier`);
    else {
      const actual = createHash("sha256").update(entry.data).digest("hex");
      if (actual !== expected)
        problems.push(`package/${path} sha256 ${actual} != admitted ${expected}`);
    }
  }
  return problems;
}

function processingResult(name, { evidence, acceptedAt, outcome, expected, status }) {
  const deadline = supportDeadline(acceptedAt);
  return {
    name,
    state: "processing",
    evidence,
    outcome: outcome ?? null,
    status: status ?? null,
    acceptedAt: acceptedAt ?? null,
    supportDeadline: deadline,
    expected: expected ?? "none",
    detail: `npm accepted the publish (${evidence}${status ? `: ${status}` : ""}); version still not visible, accepted ${acceptedAt ?? "unknown"}`,
  };
}

async function absentOrProcessing(name, read, ctx) {
  if (ctx.receiptsProvider) {
    let receipts;
    try {
      receipts = await ctx.receiptsProvider();
    } catch (error) {
      return { name, state: "uncertain", error: `publish receipts unreadable: ${error.message}` };
    }
    const receipt = receipts.get(`${name}@${ctx.version}`);
    if (receipt && PROCESSING_OUTCOMES.includes(receipt.outcome)) {
      return processingResult(name, { evidence: "receipt", ...receipt });
    }
  }
  if (ctx.statusToken) {
    const url = `${ctx.registry}/-/package/${registryPath(name)}/version/${encodeURIComponent(ctx.version)}/status`;
    let response;
    try {
      response = await ctx.request(url, {
        headers: { authorization: `Bearer ${ctx.statusToken}` },
      });
    } catch (error) {
      return { name, state: "uncertain", error: `version status unreadable: ${error.message}` };
    }
    if (response.status === 200) {
      let status;
      try {
        status = JSON.parse(response.body.toString("utf8")).status;
      } catch {
        status = undefined;
      }
      if (PROCESSING_STATUSES.includes(status)) {
        return processingResult(name, { evidence: "status-api", status });
      }
      return {
        name,
        state: "uncertain",
        error: `unknown npm version status ${JSON.stringify(String(status).slice(0, 40))}`,
      };
    }
    if (response.status === 401 || response.status === 403) {
      return {
        name,
        state: "uncertain",
        error: `version status API rejected the local npm credential (NPM_TOKEN or the npm user config) with HTTP ${response.status}; an authentication failure does not prove the version is absent and is never grounds to republish. Sign in to npm again and re-run to obtain valid status evidence`,
      };
    }
    if (response.status !== 404) {
      return {
        name,
        state: "uncertain",
        error: `version status API answered HTTP ${response.status}`,
      };
    }
  }
  return { name, state: "absent", detail: read.detail };
}

function waitReport(trace, ctx) {
  return {
    outcome: trace.outcome ?? "recovered",
    attempts: trace.attempts,
    elapsedMs: ctx.tarballWait.now() - trace.firstNotFoundAt,
  };
}

/**
 * GET the registry tarball. Without ctx.tarballWait this is one GET. With it,
 * only an HTTP 404 is retried, against the invocation's shared deadline (set by
 * the first tarball 404 of the run); every other failure, and a 404 once the
 * budget cannot fit another request, ends the read with its own error.
 */
async function fetchTarball(name, tarball, ctx, trace) {
  const wait = ctx.tarballWait;
  let backoff = wait?.backoffMs;
  for (;;) {
    const options = { maxBytes: NPM_TARBALL_LIMITS.compressed };
    if (trace.attempts > 0) options.timeoutMs = wait.requestTimeoutMs;
    trace.attempts++;
    let response;
    try {
      response = await ctx.request(tarball, options);
    } catch (error) {
      if (trace.firstNotFoundAt !== null) trace.outcome = "failed";
      throw error;
    }
    if (response.status === 200) return response.body;
    const error = new ReadError(`GET ${tarball} answered HTTP ${response.status}`, {
      status: response.status,
    });
    if (response.status !== 404 || !wait) {
      if (trace.firstNotFoundAt !== null) trace.outcome = "failed";
      throw error;
    }
    const now = wait.now();
    trace.firstNotFoundAt ??= now;
    wait.deadline ??= now + wait.budgetMs;
    const remaining = wait.deadline - now;
    // Stop unless a full first-interval pause and a full-length request fit.
    if (remaining - wait.requestTimeoutMs < wait.backoffMs) {
      trace.outcome = "exhausted";
      throw error;
    }
    const pause = Math.min(backoff, remaining - wait.requestTimeoutMs);
    ctx.log(
      `npm-package-state: ${name} tarball answered HTTP 404 (GET ${trace.attempts}); retrying in ${Math.round(pause / 1000)}s, ${Math.round(remaining / 1000)}s of the shared wait budget left\n`,
    );
    await wait.sleep(pause);
    backoff = Math.min(backoff * 2, wait.maxBackoffMs);
    // A pause that overran the budget ends the wait on this 404 rather than
    // issuing a request the budget would have to cut short.
    if (wait.deadline - wait.now() < wait.requestTimeoutMs) {
      trace.outcome = "exhausted";
      throw error;
    }
  }
}

export async function packageState(name, ctx) {
  const { version, sourceCommit, verdict, registry, request } = ctx;
  let read;
  try {
    read = await readVersion(name, version, ctx);
  } catch (error) {
    return { name, state: "uncertain", error: error.message };
  }
  if (read.absent) return absentOrProcessing(name, read, ctx);
  const record = read.record;
  const base = {
    name,
    gitHead: record.gitHead ?? null,
    integrity: record.dist?.integrity ?? null,
    attested: Boolean(record.dist?.attestations?.url),
  };
  if (record.name !== name || record.version !== version) {
    return { ...base, state: "present-unverified", detail: "registry name/version differ" };
  }

  let method = null;
  const integrityMatch =
    Boolean(ctx.tarballIntegrity) && record.dist?.integrity === ctx.tarballIntegrity;
  base.observedProvenance = "none";
  const attestations = record.dist?.attestations;
  if (attestations?.url && attestations.provenance?.predicateType === SLSA_PROVENANCE_V1) {
    let body;
    try {
      const response = await request(attestations.url);
      if (response.status !== 200) {
        throw new ReadError(`GET ${attestations.url} answered HTTP ${response.status}`);
      }
      body = JSON.parse(response.body.toString("utf8"));
    } catch (error) {
      return { ...base, state: "uncertain", error: error.message };
    }
    let identity;
    try {
      identity = provenanceIdentity(body);
    } catch (error) {
      return { ...base, state: "present-unverified", detail: `attestation: ${error.message}` };
    }
    base.provenanceCommit = identity.gitCommit;
    if (identity.subjectSha512 !== integrityHex(record.dist.integrity)) {
      return {
        ...base,
        state: "present-unverified",
        detail: "attestation subject digest differs from dist.integrity",
      };
    }
    if (identity.gitCommit !== sourceCommit) {
      return {
        ...base,
        state: "present-unverified",
        detail: `attested to commit ${identity.gitCommit}, not source ${sourceCommit}`,
      };
    }
    method = "attestation";
    base.observedProvenance = "attested";
    if (integrityMatch) method = "attestation+integrity";
  } else if (integrityMatch) {
    // The registry holds exactly the tarball the pack job built from the
    // source commit: the strongest binding available.
    method = "integrity";
  } else if (record.gitHead) {
    if (record.gitHead !== sourceCommit) {
      return {
        ...base,
        state: "present-unverified",
        detail: `gitHead ${record.gitHead} is not source ${sourceCommit}`,
      };
    }
    method = "gitHead";
  }

  const triple = DARWIN_CARRIERS[name];
  if (!method && !(triple && verdict)) {
    return {
      ...base,
      state: "present-unverified",
      detail: "no attestation, gitHead or admitted digest ties it to the source commit",
    };
  }
  const tarball = record.dist?.tarball;
  const expectedDigest = integrityHex(record.dist?.integrity);
  if (!tarball || !expectedDigest) {
    return {
      ...base,
      state: "present-unverified",
      detail: "registry tarball or integrity missing",
    };
  }
  let bytes;
  const trace = { attempts: 0, firstNotFoundAt: null, outcome: null };
  try {
    bytes = await fetchTarball(name, tarball, ctx, trace);
  } catch (error) {
    if (trace.firstNotFoundAt !== null) base.tarballWait = waitReport(trace, ctx);
    if (error instanceof ResponseSizeError) {
      return { ...base, state: "present-unverified", detail: `tarball size: ${error.message}` };
    }
    return { ...base, state: "uncertain", error: error.message };
  }
  if (trace.firstNotFoundAt !== null) base.tarballWait = waitReport(trace, ctx);
  if (createHash("sha512").update(bytes).digest("hex") !== expectedDigest) {
    return {
      ...base,
      state: "present-unverified",
      detail: "tarball bytes differ from dist.integrity",
    };
  }
  let files;
  try {
    files = readNpmPayload(bytes, { maxOutputLength: NPM_TARBALL_LIMITS.unpacked });
  } catch (error) {
    return { ...base, state: "present-unverified", detail: `tarball contents: ${error.message}` };
  }
  if (triple && verdict) {
    const problems = darwinDigestProblems(files, verdict, triple);
    if (problems.length) {
      return { ...base, state: "present-unverified", detail: problems.join("; ") };
    }
    method = method ? `${method}+darwin-digest` : "darwin-digest";
  }
  const hostedTarget = targetForPackage(name);
  if (hostedTarget && ctx.hostedIdentity) {
    const problems = hostedCarrierProblems(files, ctx.hostedIdentity, hostedTarget);
    if (problems.length) {
      return { ...base, state: "present-unverified", detail: problems.join("; ") };
    }
    method = `${method}+hosted-identity`;
  }

  const result = { ...base, state: "present-verified", method };
  // The hosted identity resolver reads the verified carrier's payload; kept
  // out of JSON/TSV output.
  if (ctx.keepFiles) Object.defineProperty(result, "files", { value: files, enumerable: false });
  return result;
}

/**
 * Expected provenance per already-published package: attested exactly when
 * its attestation names the source commit, none otherwise; Darwin carriers are
 * always none (owner-Mac bytes are never attested).
 */
export function expectationShape(results) {
  return results.map((result) => ({
    name: result.name,
    // Per package, from what the registry observably carries for the source
    // commit: a partial normal publish resumed by recovery is mixed (#4690).
    expected:
      !DARWIN_CARRIERS[result.name] && result.observedProvenance === "attested"
        ? "attested"
        : "none",
  }));
}

export async function collectStates({
  version,
  sourceCommit,
  verdict = null,
  hostedIdentity = null,
  keepFiles = false,
  packages = PUBLISHED_PACKAGES,
  registry = DEFAULT_REGISTRY,
  request = defaultRequest,
  absentReads = 3,
  delayMs = 2000,
  tarballIntegrity = null,
  receiptsLoader = null,
  statusToken = null,
  tarballWaitMs = 0,
  sleep: waitSleep = sleep,
  now = Date.now,
  log = () => {},
}) {
  let receiptsPromise;
  const ctx = {
    receiptsProvider: receiptsLoader
      ? () => (receiptsPromise ??= Promise.resolve().then(receiptsLoader))
      : null,
    statusToken,
    version,
    sourceCommit,
    verdict,
    hostedIdentity,
    keepFiles,
    registry,
    request,
    absentReads,
    delayMs,
    tarballIntegrity,
    // One deadline for the whole invocation: the collector is serial, so a
    // per-package budget would multiply the gate's worst-case duration.
    tarballWait:
      tarballWaitMs > 0
        ? {
            ...TARBALL_WAIT_DEFAULTS,
            budgetMs: tarballWaitMs,
            deadline: null,
            sleep: waitSleep,
            now,
          }
        : null,
    log,
  };
  const results = [];
  for (const name of packages) results.push(await packageState(name, ctx));
  const byState = Object.fromEntries(STATES.map((state) => [state, []]));
  for (const result of results) byState[result.state].push(result.name);
  const processing = results
    .filter((result) => result.state === "processing")
    .map(({ name, acceptedAt, supportDeadline }) => ({ name, acceptedAt, supportDeadline }));
  return {
    schema: "zfb-npm-package-state/v1",
    version,
    sourceCommit,
    admission: verdict ? { admitted: Boolean(verdict.admitted) } : null,
    packages: results,
    summary: byState,
    processing,
    allVerified: byState["present-verified"].length === results.length,
  };
}

const SHA_RE = /^[0-9a-f]{40}$/;

export function parseArgs(argv) {
  const opts = { packages: [], format: "text", requireAllVerified: false };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--json") opts.format = "json";
    else if (arg === "--tsv") opts.format = "tsv";
    else if (arg === "--require-all-verified") opts.requireAllVerified = true;
    else if (
      [
        "--version",
        "--source-commit",
        "--admission",
        "--hosted-identity",
        "--package",
        "--registry",
        "--tarball-integrity",
        "--tag",
        "--repo",
      ].includes(arg) ||
      arg === "--expectations-out"
    ) {
      const value = argv[++i];
      if (!value) return null;
      if (arg === "--package") opts.packages.push(value);
      else opts[arg.slice(2).replace(/-([a-z])/g, (_, c) => c.toUpperCase())] = value;
    } else return null;
  }
  if (!opts.version || !opts.sourceCommit || !SHA_RE.test(opts.sourceCommit)) return null;
  for (const name of opts.packages) if (!PUBLISHED_PACKAGES.includes(name)) return null;
  // One local tarball describes one package.
  if (opts.tarballIntegrity && opts.packages.length !== 1) return null;
  return opts;
}

/** Stderr lines reporting each package's tarball wait (never part of the TSV detail). */
export function tarballWaitLines(report) {
  return report.packages
    .filter((result) => result.tarballWait)
    .map(
      ({ name, tarballWait: wait }) =>
        `npm-package-state: ${name}@${report.version} tarball wait ${wait.outcome}: ${wait.attempts} GET(s) over ${Math.round(wait.elapsedMs / 1000)}s\n`,
    );
}

export async function main(
  argv,
  {
    env = process.env,
    out = process.stdout,
    err = process.stderr,
    request,
    gh = execGh,
    sleep: waitSleep,
    now,
  } = {},
) {
  const opts = parseArgs(argv);
  if (!opts) {
    err.write(
      "usage: npm-package-state.mjs --version V --source-commit <40-hex> [--admission FILE] [--hosted-identity FILE] [--package NAME ...] [--tarball-integrity sha512-… (one --package)] [--json|--tsv] [--require-all-verified] [--expectations-out FILE] [--registry URL] [--tag vX.Y.Z] [--repo owner/name]\n",
    );
    return 2;
  }
  let verdict = null;
  if (opts.admission) {
    try {
      verdict = JSON.parse(readFileSync(opts.admission, "utf8"));
    } catch (error) {
      err.write(`npm-package-state: cannot read --admission: ${error.message}\n`);
      return 2;
    }
  }
  let hostedIdentity = null;
  if (opts.hostedIdentity) {
    try {
      hostedIdentity = JSON.parse(readFileSync(opts.hostedIdentity, "utf8"));
    } catch (error) {
      err.write(`npm-package-state: cannot read --hosted-identity: ${error.message}\n`);
      return 2;
    }
    const problems = identityProblems(hostedIdentity, {
      version: opts.version,
      sourceCommit: opts.sourceCommit,
    });
    if (problems.length) {
      err.write(`npm-package-state: --hosted-identity rejected: ${problems.join("; ")}\n`);
      return 2;
    }
  }
  const tag = opts.tag ?? env.ZFB_RELEASE_TAG ?? null;
  if (tag && tag !== `v${opts.version}`) {
    err.write(`npm-package-state: --tag ${tag} does not match --version ${opts.version}\n`);
    return 2;
  }
  const tarballWaitMs = parseWaitMs(env.ZFB_NPM_STATE_TARBALL_WAIT_MS);
  if (tarballWaitMs === null) {
    err.write(
      `npm-package-state: ZFB_NPM_STATE_TARBALL_WAIT_MS must be a non-negative integer (got '${env.ZFB_NPM_STATE_TARBALL_WAIT_MS}')\n`,
    );
    return 2;
  }
  const registry = opts.registry ?? env.ZFB_NPM_REGISTRY ?? DEFAULT_REGISTRY;
  const repo = opts.repo ?? repoFromEnv(env);
  const report = await collectStates({
    version: opts.version,
    sourceCommit: opts.sourceCommit,
    verdict,
    hostedIdentity,
    packages: opts.packages.length
      ? opts.packages
      : policyForRelease(opts.sourceCommit, { gh, repo }).packages.map((p) => p.name),
    registry,
    request: request ?? defaultRequest,
    receiptsLoader: tag ? () => loadReceipts({ tag, repo, gh }) : null,
    statusToken: registry === DEFAULT_REGISTRY ? resolveNpmToken(env) : null,
    absentReads: Number(env.ZFB_NPM_STATE_ABSENT_READS ?? 3),
    delayMs: Number(env.ZFB_NPM_STATE_DELAY_MS ?? 2000),
    tarballIntegrity: opts.tarballIntegrity ?? null,
    tarballWaitMs,
    ...(waitSleep ? { sleep: waitSleep } : {}),
    ...(now ? { now } : {}),
    log: (line) => err.write(line),
  });
  for (const line of tarballWaitLines(report)) err.write(line);
  if (opts.expectationsOut) {
    const processingNames = new Map(report.packages.map((result) => [result.name, result]));
    const lines = expectationShape(report.packages).map(({ name, expected }) => {
      const result = processingNames.get(name);
      return result.state === "processing"
        ? `${name}\t${opts.version}\t${result.expected}\tprocessing\n`
        : `${name}\t${opts.version}\t${expected}\talready-present\n`;
    });
    writeFileSync(opts.expectationsOut, lines.join(""));
  }
  if (opts.format === "json") out.write(`${JSON.stringify(report, null, 2)}\n`);
  else if (opts.format === "tsv") {
    for (const result of report.packages) {
      const detail = (result.error ?? result.detail ?? result.method ?? "").replace(/\s+/g, " ");
      out.write(
        `${result.name}\t${result.state}\t${detail}\t${result.observedProvenance ?? "none"}\n`,
      );
    }
  } else {
    for (const result of report.packages) {
      const detail = result.error ?? result.detail ?? result.method ?? "";
      out.write(`  ${result.state.padEnd(19)} ${result.name}@${opts.version}  ${detail}\n`);
    }
  }
  if (opts.requireAllVerified && !report.allVerified) return 1;
  return 0;
}

if (isMain(import.meta.url)) {
  process.exitCode = await main(process.argv.slice(2));
}
