import { PUBLISHED_PACKAGES } from "../retire-next-dist-tag.mjs";
// Tests for scripts/verify-npm-provenance-expectations.mjs over an injected fake
// `npm view`. Output shapes mirror the live registry: an attested version prints
// a JSON object with provenance.predicateType; an unattested one prints nothing
// and exits 0; a missing version fails with E404.

import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { prependPath, writeWin32CmdShim } from "../win32-cli.mjs";
import { fileURLToPath } from "node:url";

import { describe, expect, it } from "vite-plus/test";

import {
  SLSA_PROVENANCE_V1,
  classifyNpmError,
  parseExpectations,
  verifyExpectations,
} from "../verify-npm-provenance-expectations.mjs";

const ATTESTED = JSON.stringify({
  url: "https://registry.npmjs.org/-/npm/v1/attestations/@takazudo%2fzfb@9.9.9",
  provenance: { predicateType: SLSA_PROVENANCE_V1 },
});

function npmError(message) {
  const error = new Error(`Command failed: npm view\n${message}`);
  error.stdout = "";
  return error;
}

// responses: name@version → array of results consumed per call (last repeats).
function fakeNpm(responses) {
  const calls = [];
  return {
    calls,
    npm: async (args) => {
      calls.push(args);
      const queue = responses[args[1]];
      const next = queue.length > 1 ? queue.shift() : queue[0];
      if (next instanceof Error) throw next;
      return next;
    },
  };
}

const opts = (npm, extra = {}) => ({
  npm,
  wait: async () => {},
  attempts: 3,
  delayMs: 0,
  log: () => {},
  ...extra,
});

describe("verifyExpectations", () => {
  it("passes when every package matches (attested and explicitly unattested)", async () => {
    const { npm } = fakeNpm({
      "@takazudo/zfb@9.9.9": [ATTESTED],
      "@takazudo/zfb-darwin-x64@9.9.9": [""],
    });
    const { failed } = await verifyExpectations(
      [
        {
          name: "@takazudo/zfb",
          version: "9.9.9",
          expected: "attested",
          outcome: "publish-attempted",
        },
        {
          name: "@takazudo/zfb-darwin-x64",
          version: "9.9.9",
          expected: "none",
          outcome: "publish-attempted",
        },
      ],
      opts(npm),
    );
    expect(failed).toBe(0);
  });

  it("fails when an expected attestation is missing", async () => {
    const { npm, calls } = fakeNpm({ "@takazudo/zfb@9.9.9": [""] });
    const lines = [];
    const { results, failed } = await verifyExpectations(
      [
        {
          name: "@takazudo/zfb",
          version: "9.9.9",
          expected: "attested",
          outcome: "already-present",
        },
      ],
      opts(npm, { log: (l) => lines.push(l) }),
    );
    expect(failed).toBe(1);
    expect(results[0].verdict).toBe("mismatch");
    expect(calls).toHaveLength(3); // retried within the budget before failing
    expect(lines[0]).toMatch(/^::error title=npm provenance expectation \(mismatch\)::/);
  });

  it("fails at once when an attestation exists but none was expected", async () => {
    const { npm, calls } = fakeNpm({ "@takazudo/zfb-darwin-x64@9.9.9": [ATTESTED] });
    const { results } = await verifyExpectations(
      [
        {
          name: "@takazudo/zfb-darwin-x64",
          version: "9.9.9",
          expected: "none",
          outcome: "publish-attempted",
        },
      ],
      opts(npm),
    );
    expect(results[0]).toMatchObject({ ok: false, verdict: "mismatch" });
    expect(calls).toHaveLength(1);
  });

  it("fails on an attestation of an unexpected predicate type", async () => {
    const other = JSON.stringify({
      provenance: { predicateType: "https://slsa.dev/provenance/v0.2" },
    });
    const { npm } = fakeNpm({ "@takazudo/zfb@9.9.9": [other] });
    const { results } = await verifyExpectations(
      [{ name: "@takazudo/zfb", version: "9.9.9", expected: "attested", outcome: "x" }],
      opts(npm),
    );
    expect(results[0]).toMatchObject({ ok: false, verdict: "mismatch" });
  });

  it("retries read-after-write lag (E404) and then verifies", async () => {
    const { npm } = fakeNpm({
      "@takazudo/zfb@9.9.9": [
        npmError("npm error code E404\nnpm error 404 No match found for version 9.9.9"),
        ATTESTED,
      ],
    });
    const { failed } = await verifyExpectations(
      [{ name: "@takazudo/zfb", version: "9.9.9", expected: "attested", outcome: "x" }],
      opts(npm),
    );
    expect(failed).toBe(0);
  });

  it("reports a version that never becomes visible distinctly from a mismatch", async () => {
    const { npm } = fakeNpm({ "@takazudo/zfb@9.9.9": [npmError("npm error code E404")] });
    const { results } = await verifyExpectations(
      [{ name: "@takazudo/zfb", version: "9.9.9", expected: "none", outcome: "x" }],
      opts(npm),
    );
    expect(results[0].verdict).toBe("not-visible");
  });

  it("reports a persistent network error as registry-error, never as absent", async () => {
    const { npm } = fakeNpm({ "@takazudo/zfb@9.9.9": [npmError("npm error code ECONNRESET")] });
    const { results } = await verifyExpectations(
      [{ name: "@takazudo/zfb", version: "9.9.9", expected: "none", outcome: "x" }],
      opts(npm),
    );
    expect(results[0].verdict).toBe("registry-error");
  });

  it("does not retry an auth error", async () => {
    const { npm, calls } = fakeNpm({ "@takazudo/zfb@9.9.9": [npmError("npm error code E401")] });
    const { results } = await verifyExpectations(
      [{ name: "@takazudo/zfb", version: "9.9.9", expected: "attested", outcome: "x" }],
      opts(npm),
    );
    expect(results[0].verdict).toBe("auth-error");
    expect(calls).toHaveLength(1);
  });
});

describe("parseExpectations / classifyNpmError", () => {
  it("parses the publish helper's TSV and rejects malformed lines", () => {
    expect(
      parseExpectations(
        "a\t1.0.0\tattested\tpublish-attempted\n\nb\t1.0.0\tnone\talready-present\n",
      ),
    ).toEqual([
      { name: "a", version: "1.0.0", expected: "attested", outcome: "publish-attempted" },
      { name: "b", version: "1.0.0", expected: "none", outcome: "already-present" },
    ]);
    expect(() => parseExpectations("a\t1.0.0\tmaybe\n")).toThrow(/malformed/);
  });

  it("classifies npm errors", () => {
    expect(classifyNpmError("npm error code E404")).toBe("not-visible");
    expect(classifyNpmError("npm error code ETARGET")).toBe("not-visible");
    expect(classifyNpmError("npm error code E403")).toBe("auth");
    expect(classifyNpmError("npm error code ETIMEDOUT")).toBe("transient");
  });
});

// npm 12.2.1 (release.yml publish job) wraps `npm view <spec> dist.attestations --json`
// in an array; release run 43396497614 read nine attested v6.1.2 packages as mismatches.
describe("npm 12 array output", () => {
  const row = {
    name: "@takazudo/zfb",
    version: "9.9.9",
    expected: "attested",
    outcome: "publish-attempted",
  };

  it("accepts a one-element array carrying the SLSA provenance predicate", async () => {
    const { npm } = fakeNpm({ "@takazudo/zfb@9.9.9": [`[${ATTESTED}]`] });
    const { failed } = await verifyExpectations([row], opts(npm));
    expect(failed).toBe(0);
  });

  it("still rejects an array whose record lacks the SLSA predicate", async () => {
    const other = JSON.stringify([{ url: "x", provenance: { predicateType: "other" } }]);
    const { npm } = fakeNpm({ "@takazudo/zfb@9.9.9": [other] });
    const { failed } = await verifyExpectations([row], opts(npm));
    expect(failed).toBe(1);
  });

  it("still rejects an empty array", async () => {
    const { npm } = fakeNpm({ "@takazudo/zfb@9.9.9": ["[]"] });
    const { failed } = await verifyExpectations([row], opts(npm));
    expect(failed).toBe(1);
  });
});

describe("processing rows (accepted by npm, still E404)", () => {
  const E404 = () => npmError("npm error code E404");
  const processingRow = (outcome, name = "@takazudo/zfb-linux-arm64-gnu") => ({
    name,
    version: "9.9.9",
    expected: "attested",
    outcome,
  });

  for (const outcome of ["publish-accepted", "processing"]) {
    it(`reports a ${outcome} row that stays E404 as processing, not never-visible`, async () => {
      const { npm } = fakeNpm({ "@takazudo/zfb-linux-arm64-gnu@9.9.9": [E404()] });
      const { results, processingOnly } = await verifyExpectations(
        [processingRow(outcome)],
        opts(npm),
      );
      expect(results[0].verdict).toBe("processing");
      expect(results[0].detail).toContain("still processing");
      expect(results[0].detail).not.toContain("never became visible");
      expect(processingOnly).toBe(true);
    });
  }

  it("keeps the legacy publish-attempted row on the not-visible failure", async () => {
    const { npm } = fakeNpm({ "@takazudo/zfb-linux-arm64-gnu@9.9.9": [E404()] });
    const { results, processingOnly } = await verifyExpectations(
      [processingRow("publish-attempted")],
      opts(npm),
    );
    expect(results[0].verdict).toBe("not-visible");
    expect(processingOnly).toBe(false);
  });

  it("is not processing-only when a real mismatch coexists", async () => {
    const { npm } = fakeNpm({
      "@takazudo/zfb-linux-arm64-gnu@9.9.9": [E404()],
      "@takazudo/zfb@9.9.9": [""],
    });
    const { results, processingOnly, failed } = await verifyExpectations(
      [processingRow("processing"), processingRow("publish-accepted", "@takazudo/zfb")],
      opts(npm),
    );
    expect(results.map((r) => r.verdict)).toEqual(["processing", "mismatch"]);
    expect(failed).toBe(2);
    expect(processingOnly).toBe(false);
  });

  it("checks a processing row that became visible exactly as before", async () => {
    const { npm } = fakeNpm({ "@takazudo/zfb-linux-arm64-gnu@9.9.9": [E404(), ATTESTED] });
    const { failed, processingOnly } = await verifyExpectations(
      [processingRow("processing")],
      opts(npm),
    );
    expect(failed).toBe(0);
    expect(processingOnly).toBe(false);
  });
});

describe("CLI exit codes", () => {
  const script = fileURLToPath(
    new URL("../verify-npm-provenance-expectations.mjs", import.meta.url),
  );
  const run = (tsv) => {
    const dir = mkdtempSync(join(tmpdir(), "receipts-"));
    try {
      const file = join(dir, "r.tsv");
      writeFileSync(file, tsv);
      const bin = join(dir, "bin");
      mkdirSync(bin);
      writeFileSync(join(bin, "npm"), "#!/bin/sh\necho 'npm error code E404' >&2\nexit 1\n", {
        mode: 0o755,
      });
      writeFileSync(
        join(bin, "gh"),
        `#!/bin/sh\necho '{"truncated":false,"tree":[{"path":"packages/zfb-slugify/package.json","type":"blob"}]}'\n`,
        { mode: 0o755 },
      );
      writeWin32CmdShim(bin, "npm");
      writeWin32CmdShim(bin, "gh");
      return spawnSync(process.execPath, [script, "--expectations", file], {
        encoding: "utf8",
        env: {
          ...process.env,
          PATH: prependPath(bin),
          ZFB_RELEASE_SOURCE_COMMIT: "a".repeat(40),
          ZFB_RELEASE_VERSION: "1.0.0",
          NPM_PROVENANCE_VERIFY_ATTEMPTS: "1",
        },
      });
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  };

  it("exits 3 when only processing rows are unresolved", () => {
    const r = run(
      PUBLISHED_PACKAGES.map((name) => `${name}\t1.0.0\tattested\tprocessing\n`).join(""),
    );
    expect(r.status).toBe(3);
    expect(r.stdout).toContain(
      `PROCESSING_PACKAGES=${PUBLISHED_PACKAGES.map((name) => `${name}@1.0.0`).join(",")}`,
    );
  });

  it("exits 1 when a processing row coexists with a real failure", () => {
    const r = run(
      "@takazudo/a\t1.0.0\tattested\tprocessing\n@takazudo/b\t1.0.0\tattested\tpublish-attempted\n",
    );
    expect(r.status).toBe(1);
  });
});
