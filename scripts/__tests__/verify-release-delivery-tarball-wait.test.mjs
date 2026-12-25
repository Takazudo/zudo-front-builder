// #5014: the promotion gate may now wait for a tarball that answers HTTP 404.
// When that wait is exhausted, the publish log must still qualify for the
// processing-then-finalize promotion-lag rule (#5006): the gate row keeps its
// byte-identical `GET <tarball> answered HTTP 404` detail and the wait's
// attempts/elapsed lines (stderr) add no row or error the verifier rejects.
//
// The lagging row is produced by npm-package-state.mjs itself (fake registry,
// injected clock) and spliced into the real v8.3.0 publish-step capture.
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vite-plus/test";
import { main as packageStateMain, SLSA_PROVENANCE_V1 } from "../release/npm-package-state.mjs";
import { PUBLISHED_PACKAGES } from "../retire-next-dist-tag.mjs";
import { promotionLagProof } from "../verify-release-delivery.mjs";
import { scriptsDir } from "./helpers/darwin-fixture.mjs";

const V83_SOURCE = "507aa086aba1e30591b22642d82e36bb1ecc7e90";
const V83_PUBLISH_LOG = readFileSync(
  new URL("./fixtures/v8.3.0-publish-promotion-lag-step.log", import.meta.url),
  "utf8",
);
const NPM = "https://registry.npmjs.org";
const NAME = "@takazudo/zfb-win32-x64-msvc";
const VERSION = "8.3.0";
const TARBALL = `${NPM}/${NAME}/-/zfb-win32-x64-msvc-${VERSION}.tgz`;

const cleaned = (text) =>
  text
    .replace(/^﻿/, "")
    .split(/\r?\n/)
    // oxlint-disable-next-line no-control-regex -- strips ANSI color codes
    .map((l) => l.replace(/^\d{4}-\d\d-\d\dT[\d:.]+Z ?/, "").replace(/\x1b\[[0-9;]*m/g, ""));

/** Attestation bundle (real 6.0.1 capture) re-pointed at `bytes`; names its own commit. */
function attestationFor(bytes) {
  const bundle = JSON.parse(
    readFileSync(join(scriptsDir, "__tests__/fixtures/npm-attestations-zfb-6.0.1.json"), "utf8"),
  );
  const entry = bundle.attestations.find((a) => a.predicateType === SLSA_PROVENANCE_V1);
  const envelope = entry.bundle.dsseEnvelope;
  const statement = JSON.parse(Buffer.from(envelope.payload, "base64").toString("utf8"));
  statement.subject[0].digest.sha512 = createHash("sha512").update(bytes).digest("hex");
  envelope.payload = Buffer.from(JSON.stringify(statement)).toString("base64");
  const commit = statement.predicate.buildDefinition.resolvedDependencies.find(
    (d) => d?.digest?.gitCommit,
  ).digest.gitCommit;
  return { bundle, commit };
}

/** Run the state helper for the lagging carrier until its wait budget is spent. */
async function exhaustedGateOutput(budgetMs) {
  const bytes = Buffer.from("never served");
  const { bundle, commit } = attestationFor(bytes);
  const integrity = `sha512-${createHash("sha512").update(bytes).digest("base64")}`;
  const record = {
    name: NAME,
    version: VERSION,
    dist: {
      integrity,
      tarball: TARBALL,
      attestations: { url: `${NPM}/att`, provenance: { predicateType: SLSA_PROVENANCE_V1 } },
    },
  };
  const clock = { t: 0 };
  let tarballGets = 0;
  const request = async (url) => {
    clock.t += 500;
    if (url === `${NPM}/@takazudo%2Fzfb-win32-x64-msvc/${VERSION}`) {
      return { status: 200, body: Buffer.from(JSON.stringify(record)) };
    }
    if (url === `${NPM}/att`) return { status: 200, body: Buffer.from(JSON.stringify(bundle)) };
    if (url === TARBALL) tarballGets++;
    return { status: 404, body: Buffer.from('"Not Found"') };
  };
  let stdout = "";
  let stderr = "";
  const rc = await packageStateMain(
    ["--version", VERSION, "--source-commit", commit, "--package", NAME, "--tsv"],
    {
      env: { ZFB_NPM_STATE_DELAY_MS: "0", ZFB_NPM_STATE_TARBALL_WAIT_MS: String(budgetMs) },
      out: { write: (chunk) => (stdout += chunk) },
      err: { write: (chunk) => (stderr += chunk) },
      request,
      sleep: async (ms) => {
        clock.t += ms;
      },
      now: () => clock.t,
    },
  );
  return { rc, stdout, stderr, tarballGets };
}

/** Splice the helper's stderr after the gate header and its row in place of the fixture's. */
function logWithWait({ stdout, stderr }) {
  const lines = V83_PUBLISH_LOG.split("\n");
  const header = lines.findIndex((l) => l.includes("== Channel promotion gate:"));
  const stamp = lines[header].slice(0, lines[header].indexOf(" ") + 1);
  const row = lines.findIndex((l) => l.includes(`| ${NAME}\t`));
  lines[row] = `${lines[row].slice(0, lines[row].indexOf("| ") + 2)}${stdout.trimEnd()}`;
  const waitLines = stderr
    .trimEnd()
    .split("\n")
    .map((l) => stamp + l);
  lines.splice(header + 1, 0, ...waitLines);
  return lines.join("\n");
}

describe("promotion-lag proof after an exhausted gate wait (#5014)", () => {
  const opts = { version: VERSION, packages: PUBLISHED_PACKAGES, commit: V83_SOURCE };

  it("the exhausted helper row is byte-identical to the v8.3.0 gate row", async () => {
    const gate = await exhaustedGateOutput(1200000);
    expect(gate.rc).toBe(0);
    expect(gate.tarballGets).toBeGreaterThan(1);
    const fixtureRow = V83_PUBLISH_LOG.split("\n")
      .find((l) => l.includes(`| ${NAME}\t`))
      .split("| ")[1];
    expect(gate.stdout).toBe(`${fixtureRow}\n`);
    expect(gate.stderr).toMatch(
      new RegExp(`tarball wait exhausted: ${gate.tarballGets} GET\\(s\\) over \\d+s\\n$`),
    );
  });

  it("a gate log with the wait's stderr lines still qualifies as promotion lag", async () => {
    const gate = await exhaustedGateOutput(1200000);
    const proof = promotionLagProof(cleaned(logWithWait(gate)), opts);
    expect(proof.reasons).toEqual([]);
    expect(proof.ok).toBe(true);
    expect(proof.evidence.processing).toEqual([`${NAME}@${VERSION}`]);
    expect(proof.evidence.promotionVerified).toBe(10);
  });

  it("a 404 that ended in a hard failure does not qualify", async () => {
    const gate = await exhaustedGateOutput(1200000);
    const failed = {
      ...gate,
      stdout: gate.stdout.replace("answered HTTP 404", "answered HTTP 500"),
    };
    expect(promotionLagProof(cleaned(logWithWait(failed)), opts).ok).toBe(false);
  });
});
