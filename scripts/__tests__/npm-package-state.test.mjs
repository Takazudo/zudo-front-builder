// scripts/release/npm-package-state.mjs: per-package registry state bound to
// the release source commit (#4690). In-process with an injected HTTP reader;
// the attestation fixture is a trimmed real registry capture.
import { createHash } from "node:crypto";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { gzipSync } from "node:zlib";
import { describe, expect, it, vi } from "vite-plus/test";
import { finalizeDecision, main as finalizeMain } from "../release/finalize-gate.mjs";
import * as npmPackageState from "../release/npm-package-state.mjs";
import { ResponseSizeError } from "../release/bounded-response.mjs";
import * as npmTarball from "../release/npm-tarball-members.mjs";
import {
  collectStates,
  darwinDigestProblems,
  defaultRequest,
  expectationShape,
  main,
  packageState,
  parseArgs,
  provenanceIdentity,
  parseWaitMs,
  SLSA_PROVENANCE_V1,
  TARBALL_WAIT_DEFAULTS,
} from "../release/npm-package-state.mjs";
import {
  loadReceipts,
  parseReceipts,
  resolveNpmToken,
  supportDeadline,
} from "../release/publish-receipts.mjs";
import { scriptsDir } from "./helpers/darwin-fixture.mjs";

const REG = "https://registry.test";
// Real @takazudo/zfb@6.0.1 (registry, 2026-11-12).
const REAL = {
  name: "@takazudo/zfb",
  version: "6.0.1",
  commit: "e6bd0a7c6864a2211fe4d846ec8511b2b7f300bd",
  integrity:
    "sha512-ApV742DBH847yPpLHIpEfpx+mTr1pKX5SxQU76p9sImAH0rhC9Yvw9Exh0APzqLs2UVs/bFiUYzpJa1LrN9pKg==",
};
const FIXTURE = readFileSync(
  join(scriptsDir, "__tests__/fixtures/npm-attestations-zfb-6.0.1.json"),
  "utf8",
);
const OTHER = "f".repeat(40);

const ok = (body) => ({
  status: 200,
  body: Buffer.isBuffer(body)
    ? body
    : Buffer.from(typeof body === "string" ? body : JSON.stringify(body)),
});
const notFound = () => ({ status: 404, body: Buffer.from('"version not found"') });

function tarGz(files) {
  const parts = [];
  for (const [name, data] of Object.entries(files)) {
    const bytes = Buffer.from(data);
    const h = Buffer.alloc(512);
    h.write(`package/${name}`, 0);
    h.write("0000755\0", 100);
    h.write("0000000\0", 108);
    h.write("0000000\0", 116);
    h.write(`${bytes.length.toString(8).padStart(11, "0")}\0`, 124);
    h.write("00000000000\0", 136);
    h.write("        ", 148);
    h.write("0", 156);
    h.write("ustar\0", 257);
    h.write("00", 263);
    let sum = 0;
    for (const b of h) sum += b;
    h.write(`${sum.toString(8).padStart(6, "0")}\0 `, 148);
    parts.push(h, bytes, Buffer.alloc((512 - (bytes.length % 512)) % 512));
  }
  parts.push(Buffer.alloc(1024));
  return gzipSync(Buffer.concat(parts));
}
const integrityOf = (bytes) => `sha512-${createHash("sha512").update(bytes).digest("base64")}`;
const sha256 = (data) => createHash("sha256").update(Buffer.from(data)).digest("hex");

/** A fake registry: routes keyed by URL → response or function. */
function registry(routes) {
  const calls = [];
  const request = async (url) => {
    calls.push(url);
    const route = routes[url];
    if (route === undefined) return notFound();
    if (typeof route === "function") return route(url);
    return route;
  };
  return { request, calls };
}
const versionUrl = (name, version) =>
  `${REG}/${name.startsWith("@") ? `@${encodeURIComponent(name.slice(1))}` : name}/${version}`;
const ctx = (request, extra = {}) => ({
  version: REAL.version,
  sourceCommit: REAL.commit,
  verdict: null,
  registry: REG,
  request,
  absentReads: 3,
  delayMs: 0,
  ...extra,
});

const tarballUrl = `${REG}/package.tgz`;
const packageTarball = tarGz({ "readme.txt": "package-state fixture" });
const packageIntegrity = integrityOf(packageTarball);
const packageDist = { integrity: packageIntegrity, tarball: tarballUrl };

function attestationForTestTarball() {
  const bundle = JSON.parse(FIXTURE);
  const attestation = bundle.attestations.find(
    (entry) => entry.predicateType === SLSA_PROVENANCE_V1,
  );
  const envelope = attestation.bundle.dsseEnvelope;
  const statement = JSON.parse(Buffer.from(envelope.payload, "base64").toString("utf8"));
  statement.subject[0].digest.sha512 = createHash("sha512").update(packageTarball).digest("hex");
  envelope.payload = Buffer.from(JSON.stringify(statement)).toString("base64");
  return bundle;
}

function attestedRecord(overrides = {}) {
  return {
    name: REAL.name,
    version: REAL.version,
    dist: {
      ...packageDist,
      attestations: {
        url: `${REG}/att/zfb`,
        provenance: { predicateType: "https://slsa.dev/provenance/v1" },
      },
    },
    ...overrides,
  };
}

describe("provenanceIdentity (real 6.0.1 bundle)", () => {
  it("decodes the DSSE payload's subject digest and resolved gitCommit", () => {
    const identity = provenanceIdentity(JSON.parse(FIXTURE));
    expect(identity.gitCommit).toBe(REAL.commit);
    expect(identity.subjectName).toBe("pkg:npm/%40takazudo/zfb@6.0.1");
    expect(identity.subjectSha512).toBe(
      Buffer.from(REAL.integrity.slice("sha512-".length), "base64").toString("hex"),
    );
  });

  it("refuses a body without exactly one SLSA provenance attestation", () => {
    expect(() => provenanceIdentity({ attestations: [] })).toThrow(/expected one/);
  });
});

describe("packageState", () => {
  it("present-verified by attestation gitCommit and inspected tarball", async () => {
    const { request } = registry({
      [versionUrl(REAL.name, REAL.version)]: ok(attestedRecord()),
      [`${REG}/att/zfb`]: ok(attestationForTestTarball()),
      [tarballUrl]: ok(packageTarball),
    });
    const result = await packageState(REAL.name, ctx(request));
    expect(result).toMatchObject({ state: "present-verified", method: "attestation" });
  });

  it("present-unverified when the attestation names another commit", async () => {
    const { request } = registry({
      [versionUrl(REAL.name, REAL.version)]: ok(attestedRecord()),
      [`${REG}/att/zfb`]: ok(attestationForTestTarball()),
      [tarballUrl]: ok(packageTarball),
    });
    const result = await packageState(REAL.name, ctx(request, { sourceCommit: OTHER }));
    expect(result.state).toBe("present-unverified");
    expect(result.detail).toContain(`attested to commit ${REAL.commit}`);
  });

  it("present-unverified when the attestation subject is not this tarball", async () => {
    const { request } = registry({
      [versionUrl(REAL.name, REAL.version)]: ok(
        attestedRecord({
          dist: { ...attestedRecord().dist, integrity: integrityOf(Buffer.from("x")) },
        }),
      ),
      [`${REG}/att/zfb`]: ok(attestationForTestTarball()),
      [tarballUrl]: ok(packageTarball),
    });
    expect((await packageState(REAL.name, ctx(request))).detail).toContain("subject digest");
  });

  it("uncertain when the attestation bundle cannot be read", async () => {
    const { request } = registry({
      [versionUrl(REAL.name, REAL.version)]: ok(attestedRecord()),
      [`${REG}/att/zfb`]: { status: 502, body: Buffer.from("bad gateway") },
    });
    const result = await packageState(REAL.name, ctx(request));
    expect(result.state).toBe("uncertain");
    expect(result.error).toContain("HTTP 502");
  });

  it("present-verified by gitHead when there is no attestation", async () => {
    const { request } = registry({
      [tarballUrl]: ok(packageTarball),
      [versionUrl("@takazudo/zfb-linux-x64-gnu", REAL.version)]: ok({
        name: "@takazudo/zfb-linux-x64-gnu",
        version: REAL.version,
        gitHead: REAL.commit,
        dist: packageDist,
      }),
    });
    const result = await packageState("@takazudo/zfb-linux-x64-gnu", ctx(request));
    expect(result).toMatchObject({ state: "present-verified", method: "gitHead" });
  });

  it("present-unverified for a foreign gitHead or no identity at all", async () => {
    const record = (extra) =>
      ok({
        name: "create-zfb",
        version: REAL.version,
        dist: packageDist,
        ...extra,
      });
    let { request } = registry({
      [versionUrl("create-zfb", REAL.version)]: record({ gitHead: OTHER }),
    });
    expect((await packageState("create-zfb", ctx(request))).state).toBe("present-unverified");
    ({ request } = registry({ [versionUrl("create-zfb", REAL.version)]: record({}) }));
    const none = await packageState("create-zfb", ctx(request));
    expect(none.state).toBe("present-unverified");
    expect(none.detail).toContain("no attestation, gitHead or admitted digest");
  });

  it("keeps structurally rejected content out of registry and finalization admission", async () => {
    const name = "create-zfb";
    const { request, calls } = registry({
      [versionUrl(name, REAL.version)]: ok({
        name,
        version: REAL.version,
        gitHead: REAL.commit,
        dist: packageDist,
      }),
      [tarballUrl]: ok(packageTarball),
    });
    const inspect = vi.spyOn(npmTarball, "readNpmPayload").mockImplementationOnce(() => {
      throw new Error("npm tarball duplicate file destination: package/readme.txt");
    });
    try {
      const report = await collectStates({
        ...ctx(request),
        packages: [name],
        tarballIntegrity: packageIntegrity,
      });
      expect(report.packages[0]).toMatchObject({
        state: "present-unverified",
        detail: "tarball contents: npm tarball duplicate file destination: package/readme.txt",
      });
      expect(report.allVerified).toBe(false);
      expect(
        finalizeDecision({
          inventory: { ci: { missing: [] }, darwin: { missing: [] }, conflicting: [] },
          npm: report,
          admission: { admitted: true },
        }),
      ).toEqual({
        cleared: false,
        reasons: ["blocked: npm packages present-unverified (create-zfb)"],
      });
      expect(calls).toEqual([versionUrl(name, REAL.version), tarballUrl]);
    } finally {
      inspect.mockRestore();
    }
  });

  it("refuses a registry tarball above the compressed bound", async () => {
    const name = "create-zfb";
    const { compressed } = npmTarball.NPM_TARBALL_LIMITS;
    const cancel = vi.fn();
    const fetchMock = vi.spyOn(globalThis, "fetch").mockImplementation(async (url) => {
      if (url === tarballUrl) {
        return new Response(new ReadableStream({ cancel }), {
          headers: { "content-length": String(compressed + 1) },
        });
      }
      return Response.json({
        name,
        version: REAL.version,
        gitHead: REAL.commit,
        dist: packageDist,
      });
    });
    try {
      expect(await packageState(name, ctx(defaultRequest))).toMatchObject({
        state: "present-unverified",
        detail: `tarball size: ${compressed + 1} bytes exceeds the ${compressed}-byte bound`,
      });
      expect(cancel).toHaveBeenCalledOnce();
    } finally {
      fetchMock.mockRestore();
    }
  });

  it("bounds the streamed registry body when content-length is absent", async () => {
    const cancel = vi.fn();
    const fetchMock = vi.spyOn(globalThis, "fetch").mockResolvedValue(
      new Response(
        new ReadableStream({
          start(controller) {
            controller.enqueue(Buffer.from("hi"));
            controller.enqueue(Buffer.from("bye"));
          },
          cancel,
        }),
      ),
    );
    try {
      await expect(defaultRequest(tarballUrl, { maxBytes: 4 })).rejects.toThrow(
        "body exceeds the 4-byte bound",
      );
      expect(cancel).toHaveBeenCalledOnce();
    } finally {
      fetchMock.mockRestore();
    }
  });

  it("uses bounded decompression before admitting a registry tarball", async () => {
    const name = "create-zfb";
    const { request } = registry({
      [versionUrl(name, REAL.version)]: ok({
        name,
        version: REAL.version,
        gitHead: REAL.commit,
        dist: packageDist,
      }),
      [tarballUrl]: ok(packageTarball),
    });
    const read = npmTarball.readNpmPayload;
    const inspect = vi
      .spyOn(npmTarball, "readNpmPayload")
      .mockImplementationOnce((bytes, options) => {
        expect(options.maxOutputLength).toBe(npmTarball.NPM_TARBALL_LIMITS.unpacked);
        return read(bytes, { maxOutputLength: 16 });
      });
    try {
      expect(await packageState(name, ctx(request))).toMatchObject({
        state: "present-unverified",
        detail: expect.stringMatching(/^tarball contents: .*16/),
      });
    } finally {
      inspect.mockRestore();
    }
  });

  it("reports unavailable registry tarball bytes as uncertain", async () => {
    const name = "create-zfb";
    const { request } = registry({
      [versionUrl(name, REAL.version)]: ok({
        name,
        version: REAL.version,
        gitHead: REAL.commit,
        dist: packageDist,
      }),
      [tarballUrl]: notFound(),
    });
    expect(await packageState(name, ctx(request))).toMatchObject({
      state: "uncertain",
      error: `GET ${tarballUrl} answered HTTP 404`,
    });
  });

  it("absent only after every bounded re-read answers 404", async () => {
    const { request, calls } = registry({});
    const result = await packageState("create-zfb", ctx(request));
    expect(result.state).toBe("absent");
    expect(calls).toHaveLength(3);
  });

  it("a 404 followed by a 200 (registry lag) is present, not absent", async () => {
    let n = 0;
    const { request } = registry({
      [tarballUrl]: ok(packageTarball),
      [versionUrl("create-zfb", REAL.version)]: () =>
        ++n === 1
          ? notFound()
          : ok({
              name: "create-zfb",
              version: REAL.version,
              gitHead: REAL.commit,
              dist: packageDist,
            }),
    });
    expect((await packageState("create-zfb", ctx(request))).state).toBe("present-verified");
  });

  it.each([
    ["a 5xx", () => ({ status: 503, body: Buffer.from("unavailable") }), /HTTP 503/],
    ["an auth failure", () => ({ status: 401, body: Buffer.from("unauthorized") }), /HTTP 401/],
    [
      "a network error",
      () => {
        throw new Error("GET x failed: ECONNRESET");
      },
      /ECONNRESET/,
    ],
    ["malformed JSON", () => ({ status: 200, body: Buffer.from("{nope") }), /malformed JSON/],
  ])("uncertain (never absent) on %s, keeping the original error", async (_label, route, error) => {
    const { request, calls } = registry({ [versionUrl("create-zfb", REAL.version)]: route });
    const result = await packageState("create-zfb", ctx(request));
    expect(result.state).toBe("uncertain");
    expect(result.error).toMatch(error);
    expect(calls).toHaveLength(1);
  });

  describe("Darwin carrier against the admission verdict", () => {
    const name = "@takazudo/zfb-darwin-x64";
    const binary = "admitted zfb bytes";
    const addon = "admitted addon bytes";
    const verdict = (b = binary, a = addon) => ({
      admitted: true,
      targets: {
        "x86_64-apple-darwin": { binary: { sha256: sha256(b) }, addon: { sha256: sha256(a) } },
      },
    });
    const setup = (files, extra = {}) => {
      const tarball = tarGz(files);
      return registry({
        [versionUrl(name, REAL.version)]: ok({
          name,
          version: REAL.version,
          gitHead: REAL.commit,
          dist: { integrity: integrityOf(tarball), tarball: `${REG}/carrier.tgz` },
          ...extra,
        }),
        [`${REG}/carrier.tgz`]: ok(tarball),
      }).request;
    };

    it("verified when gitHead AND the packed bytes match the admitted digests", async () => {
      const request = setup({ "package.json": "{}", zfb: binary, "zfb-css.node": addon });
      const result = await packageState(name, ctx(request, { verdict: verdict() }));
      expect(result).toMatchObject({ state: "present-verified", method: "gitHead+darwin-digest" });
    });

    it("unverified when the packed binary differs, even though gitHead matches", async () => {
      const request = setup({ "package.json": "{}", zfb: "other bytes", "zfb-css.node": addon });
      const result = await packageState(name, ctx(request, { verdict: verdict() }));
      expect(result.state).toBe("present-unverified");
      expect(result.detail).toContain("package/zfb sha256");
    });

    it("verified by admitted digests alone when no gitHead was recorded", async () => {
      const request = setup(
        { "package.json": "{}", zfb: binary, "zfb-css.node": addon },
        { gitHead: undefined },
      );
      const result = await packageState(name, ctx(request, { verdict: verdict() }));
      expect(result).toMatchObject({ state: "present-verified", method: "darwin-digest" });
    });

    it("reports digest problems for a missing addon or a non-admitted verdict", () => {
      expect(
        darwinDigestProblems(new Map(), { admitted: false }, "x86_64-apple-darwin")[0],
      ).toContain("no admitted");
      const files = new Map([["zfb", { data: Buffer.from(binary) }]]);
      expect(darwinDigestProblems(files, verdict(), "x86_64-apple-darwin")).toEqual([
        "package/zfb-css.node is missing from the packed carrier",
      ]);
    });
  });
});

describe("collectStates / expectations / CLI", () => {
  it("summarizes a partial publish: some verified, one absent, one unverified", async () => {
    const { request } = registry({
      [versionUrl("@takazudo/zfb", REAL.version)]: ok(attestedRecord()),
      [`${REG}/att/zfb`]: ok(attestationForTestTarball()),
      [tarballUrl]: ok(packageTarball),
      [versionUrl("create-zfb", REAL.version)]: ok({
        name: "create-zfb",
        version: REAL.version,
        gitHead: OTHER,
        dist: {},
      }),
    });
    const report = await collectStates({
      version: REAL.version,
      sourceCommit: REAL.commit,
      packages: ["@takazudo/zfb", "create-zfb", "@takazudo/zfb-runtime"],
      registry: REG,
      request,
      delayMs: 0,
    });
    expect(report.summary).toMatchObject({
      "present-verified": ["@takazudo/zfb"],
      "present-unverified": ["create-zfb"],
      absent: ["@takazudo/zfb-runtime"],
    });
    expect(report.allVerified).toBe(false);
  });

  it("expectations are per package from observed provenance (mixed partial + recovery/finalize)", () => {
    const shape = expectationShape([
      { name: "@takazudo/zfb", observedProvenance: "attested" }, // first normal attempt
      { name: "create-zfb", observedProvenance: "none" }, // published by the recovery
      { name: "@takazudo/zfb-runtime", observedProvenance: "attested" },
      { name: "@takazudo/zfb-darwin-arm64", observedProvenance: "attested" }, // never expected
      { name: "@takazudo/zfb-darwin-x64", observedProvenance: "none" },
    ]);
    expect(shape.map((e) => e.expected)).toEqual(["attested", "none", "attested", "none", "none"]);
  });

  it("finalize after a mixed partial publish: observed provenance flows into the expectations", async () => {
    const { request } = registry({
      [versionUrl("@takazudo/zfb", REAL.version)]: ok(attestedRecord()),
      [`${REG}/att/zfb`]: ok(attestationForTestTarball()),
      [tarballUrl]: ok(packageTarball),
      [versionUrl("create-zfb", REAL.version)]: ok({
        name: "create-zfb",
        version: REAL.version,
        gitHead: REAL.commit,
        dist: packageDist,
      }),
    });
    const report = await collectStates({
      version: REAL.version,
      sourceCommit: REAL.commit,
      packages: ["@takazudo/zfb", "create-zfb"],
      registry: REG,
      request,
      delayMs: 0,
    });
    expect(report.allVerified).toBe(true);
    expect(expectationShape(report.packages).map((e) => e.expected)).toEqual(["attested", "none"]);
  });

  describe("--tarball-integrity (exact byte match with the packed tarball)", () => {
    const record = (extra = {}) => ({
      name: "create-zfb",
      version: REAL.version,
      dist: packageDist,
      ...extra,
    });
    it("verifies on an exact dist.integrity match without gitHead or attestation", async () => {
      const { request } = registry({
        [versionUrl("create-zfb", REAL.version)]: ok(record()),
        [tarballUrl]: ok(packageTarball),
      });
      const result = await packageState(
        "create-zfb",
        ctx(request, { tarballIntegrity: packageIntegrity }),
      );
      expect(result).toMatchObject({
        state: "present-verified",
        method: "integrity",
        observedProvenance: "none",
      });
    });
    it("an exact match outranks a foreign gitHead", async () => {
      const { request } = registry({
        [versionUrl("create-zfb", REAL.version)]: ok(record({ gitHead: OTHER })),
        [tarballUrl]: ok(packageTarball),
      });
      const result = await packageState(
        "create-zfb",
        ctx(request, { tarballIntegrity: packageIntegrity }),
      );
      expect(result.method).toBe("integrity");
    });
    it("a mismatch falls back to gitHead (a recovery rebuild differs byte-wise)", async () => {
      const { request } = registry({
        [versionUrl("create-zfb", REAL.version)]: ok(record({ gitHead: REAL.commit })),
        [tarballUrl]: ok(packageTarball),
      });
      const result = await packageState(
        "create-zfb",
        ctx(request, { tarballIntegrity: integrityOf(Buffer.from("rebuilt")) }),
      );
      expect(result).toMatchObject({ state: "present-verified", method: "gitHead" });
    });
    it("never overrides an attestation that names another commit", async () => {
      const { request } = registry({
        [versionUrl(REAL.name, REAL.version)]: ok(attestedRecord()),
        [`${REG}/att/zfb`]: ok(attestationForTestTarball()),
        [tarballUrl]: ok(packageTarball),
      });
      const result = await packageState(
        REAL.name,
        ctx(request, { sourceCommit: OTHER, tarballIntegrity: packageIntegrity }),
      );
      expect(result.state).toBe("present-unverified");
    });
    it("is accepted only with exactly one --package", () => {
      const base = [
        "--version",
        "1.0.0",
        "--source-commit",
        REAL.commit,
        "--tarball-integrity",
        "sha512-x",
      ];
      expect(parseArgs(base)).toBeNull();
      expect(parseArgs([...base, "--package", "create-zfb"])).toMatchObject({
        tarballIntegrity: "sha512-x",
      });
    });
  });

  it("parses arguments strictly", () => {
    expect(parseArgs(["--version", "1.0.0", "--source-commit", REAL.commit])).toMatchObject({
      version: "1.0.0",
    });
    expect(parseArgs(["--version", "1.0.0", "--source-commit", "abc"])).toBeNull();
    expect(
      parseArgs(["--version", "1.0.0", "--source-commit", REAL.commit, "--package", "left-pad"]),
    ).toBeNull();
  });

  it("prints one TSV line per package and honors --require-all-verified", async () => {
    let text = "";
    const out = { write: (chunk) => (text += chunk) };
    const { request } = registry({});
    const args = [
      "--version",
      REAL.version,
      "--source-commit",
      REAL.commit,
      "--package",
      "create-zfb",
      "--tsv",
    ];
    const env = { ZFB_NPM_REGISTRY: REG, ZFB_NPM_STATE_DELAY_MS: "0" };
    expect(await main(args, { env, out, request })).toBe(0);
    expect(text).toMatch(/^create-zfb\tabsent\tE404 on 3 read\(s\)[^\t]*\tnone\n/);
    expect(await main([...args, "--require-all-verified"], { env, out, request })).toBe(1);
    expect(await main(["--version", REAL.version], { env, out, request })).toBe(2);
  });
});

describe("tarball-404 wait (#5014)", () => {
  const gitHeadRecord = (name, tarball = tarballUrl) => ({
    name,
    version: REAL.version,
    gitHead: REAL.commit,
    dist: { integrity: packageIntegrity, tarball },
  });
  /**
   * Fake clock + registry. `tarballs` maps a tarball URL to a list of
   * responses served in order (a function entry runs; the last one repeats).
   * Each request may advance the clock by `requestMs`.
   */
  function lagRegistry(tarballs, { names = ["create-zfb"], requestMs = 0 } = {}) {
    const clock = { t: 0 };
    const slept = [];
    const gets = [];
    const served = new Map();
    const records = Object.fromEntries(
      names.map((name, i) => [
        versionUrl(name, REAL.version),
        gitHeadRecord(name, Object.keys(tarballs)[i] ?? tarballUrl),
      ]),
    );
    const request = async (url, options = {}) => {
      clock.t += requestMs;
      if (records[url]) return ok(records[url]);
      const plan = tarballs[url];
      if (!plan) return notFound();
      gets.push({ url, options, at: clock.t });
      const index = served.get(url) ?? 0;
      served.set(url, index + 1);
      const entry = plan[Math.min(index, plan.length - 1)];
      return typeof entry === "function" ? entry() : entry;
    };
    const sleep = async (ms) => {
      slept.push(ms);
      clock.t += ms;
    };
    return { request, sleep, now: () => clock.t, slept, gets, clock };
  }
  const collect = (fake, extra = {}) =>
    collectStates({
      version: REAL.version,
      sourceCommit: REAL.commit,
      packages: ["create-zfb"],
      registry: REG,
      request: fake.request,
      delayMs: 0,
      sleep: fake.sleep,
      now: fake.now,
      ...extra,
    });
  const detail404 = (url = tarballUrl) => `GET ${url} answered HTTP 404`;

  it("parses the wait budget strictly", () => {
    expect(parseWaitMs(undefined)).toBe(0);
    expect(parseWaitMs("")).toBe(0);
    expect(parseWaitMs("1200000")).toBe(1200000);
    for (const bad of ["-1", "1e3", "20m", " 5", "1.5"]) expect(parseWaitMs(bad)).toBeNull();
    expect(TARBALL_WAIT_DEFAULTS).toMatchObject({ backoffMs: 15000, maxBackoffMs: 120000 });
  });

  it("default budget 0 keeps exactly one tarball GET and no wait report", async () => {
    const fake = lagRegistry({ [tarballUrl]: [notFound(), ok(packageTarball)] });
    const report = await collect(fake);
    expect(fake.gets).toHaveLength(1);
    expect(fake.slept).toEqual([]);
    expect(report.packages[0]).toMatchObject({ state: "uncertain", error: detail404() });
    expect(report.packages[0]).not.toHaveProperty("tarballWait");
  });

  it("a 404 then a 200 is present-verified after one backoff", async () => {
    const fake = lagRegistry({ [tarballUrl]: [notFound(), ok(packageTarball)] });
    const lines = [];
    const report = await collect(fake, {
      tarballWaitMs: 1200000,
      log: (line) => lines.push(line),
    });
    expect(report.packages[0]).toMatchObject({
      state: "present-verified",
      method: "gitHead",
      tarballWait: { outcome: "recovered", attempts: 2, elapsedMs: 15000 },
    });
    expect(fake.slept).toEqual([15000]);
    expect(fake.gets[0].options).not.toHaveProperty("timeoutMs");
    expect(fake.gets[1].options).toMatchObject({
      timeoutMs: 30000,
      maxBytes: npmTarball.NPM_TARBALL_LIMITS.compressed,
    });
    expect(lines).toEqual([
      "npm-package-state: create-zfb tarball answered HTTP 404 (GET 1); retrying in 15s, 1200s of the shared wait budget left\n",
    ]);
  });

  it("an exhausted budget stays uncertain with the byte-identical 404 detail", async () => {
    const fake = lagRegistry({ [tarballUrl]: [notFound()] }, { requestMs: 1000 });
    const report = await collect(fake, { tarballWaitMs: 300000 });
    const row = report.packages[0];
    expect(row.state).toBe("uncertain");
    expect(row.error).toBe(detail404());
    expect(row.tarballWait.outcome).toBe("exhausted");
    expect(row.tarballWait.attempts).toBe(fake.gets.length);
    expect(fake.gets.length).toBeGreaterThan(3);
    // Backoff doubles from 15 s and never exceeds 120 s; time is counted from
    // the first 404 and never runs past the budget.
    expect(fake.slept.slice(0, 3)).toEqual([15000, 30000, 60000]);
    expect(Math.max(...fake.slept)).toBeLessThanOrEqual(120000);
    expect(row.tarballWait.elapsedMs).toBeLessThanOrEqual(300000);
    // Every retry gets the full normal timeout and still ends inside the budget.
    const deadline = fake.gets[0].at + 300000;
    for (const get of fake.gets.slice(1)) {
      expect(get.options.timeoutMs).toBe(30000);
      expect(get.at - 1000 + 30000).toBeLessThanOrEqual(deadline);
    }
    // The detail, the TSV and the text renderings carry no attempt counts.
    expect(row.error).not.toMatch(/attempt|GET\(s\)|\d+s\b/);
  });

  it("a budget that runs out mid-backoff issues no shortened request", async () => {
    const fake = lagRegistry({ [tarballUrl]: [notFound(), ok(packageTarball)] });
    // The pause overruns (a slow timer): 20 s more than asked for.
    const sleep = async (ms) => {
      fake.slept.push(ms);
      fake.clock.t += ms + 20000;
    };
    const report = await collect({ ...fake, sleep }, { tarballWaitMs: 60000 });
    expect(fake.slept).toEqual([15000]);
    // 25 s left after the pause is short of a full 30 s request: no retry.
    expect(fake.gets).toHaveLength(1);
    expect(report.packages[0]).toMatchObject({
      state: "uncertain",
      error: detail404(),
      tarballWait: { outcome: "exhausted", attempts: 1, elapsedMs: 35000 },
    });
  });

  it("stops before a pause that would leave less than a full request window", async () => {
    const fake = lagRegistry({ [tarballUrl]: [notFound()] });
    const report = await collect(fake, { tarballWaitMs: 50000 });
    // 50 s: one 15 s pause + one full 30 s GET fit; 35 s left cannot fit 15 + 30.
    expect(fake.slept).toEqual([15000]);
    expect(fake.gets.map((get) => get.options.timeoutMs)).toEqual([undefined, 30000]);
    expect(report.packages[0]).toMatchObject({ state: "uncertain", error: detail404() });
  });

  it("caps backoff intervals at 120 s on a long budget", async () => {
    const fake = lagRegistry({ [tarballUrl]: [notFound()] });
    await collect(fake, { tarballWaitMs: 1200000 });
    expect(fake.slept.slice(0, 5)).toEqual([15000, 30000, 60000, 120000, 120000]);
    expect(Math.max(...fake.slept)).toBe(120000);
    expect(fake.slept.reduce((a, b) => a + b, 0)).toBeLessThanOrEqual(1200000);
  });

  it("two lagging packages share one budget", async () => {
    const urlA = `${REG}/a.tgz`;
    const urlB = `${REG}/b.tgz`;
    const fake = lagRegistry(
      { [urlA]: [notFound()], [urlB]: [notFound()] },
      { names: ["create-zfb", "@takazudo/zfb-runtime"] },
    );
    const report = await collect(fake, {
      packages: ["create-zfb", "@takazudo/zfb-runtime"],
      tarballWaitMs: 300000,
    });
    expect(report.packages.map((row) => [row.state, row.error])).toEqual([
      ["uncertain", detail404(urlA)],
      ["uncertain", detail404(urlB)],
    ]);
    expect(fake.slept.reduce((a, b) => a + b, 0)).toBeLessThanOrEqual(300000);
    // The second package finds the shared budget spent: one GET, no pause.
    expect(fake.gets.filter((get) => get.url === urlB)).toHaveLength(1);
    expect(report.packages[1].tarballWait).toMatchObject({ outcome: "exhausted", attempts: 1 });
  });

  it("a later package waits only for what the first left of the shared budget", async () => {
    const urlA = `${REG}/a.tgz`;
    const urlB = `${REG}/b.tgz`;
    const fake = lagRegistry(
      { [urlA]: [notFound(), notFound(), ok(packageTarball)], [urlB]: [notFound()] },
      { names: ["create-zfb", "@takazudo/zfb-runtime"] },
    );
    const report = await collect(fake, {
      packages: ["create-zfb", "@takazudo/zfb-runtime"],
      tarballWaitMs: 120000,
    });
    expect(report.packages.map((row) => row.state)).toEqual(["present-verified", "uncertain"]);
    expect(report.packages[1].error).toBe(detail404(urlB));
    expect(fake.slept.reduce((a, b) => a + b, 0)).toBeLessThanOrEqual(120000);
  });

  it("a 404 then a 500 stops at once and reports the 500", async () => {
    const fake = lagRegistry({
      [tarballUrl]: [notFound(), { status: 500, body: Buffer.from("boom") }, ok(packageTarball)],
    });
    const report = await collect(fake, { tarballWaitMs: 1200000 });
    expect(fake.gets).toHaveLength(2);
    expect(report.packages[0]).toMatchObject({
      state: "uncertain",
      error: `GET ${tarballUrl} answered HTTP 500`,
      tarballWait: { outcome: "failed", attempts: 2 },
    });
  });

  it("a 404 then a network error reports the network error", async () => {
    const fake = lagRegistry({
      [tarballUrl]: [
        notFound(),
        () => {
          throw new Error(`GET ${tarballUrl} failed: ECONNRESET`);
        },
      ],
    });
    const report = await collect(fake, { tarballWaitMs: 1200000 });
    expect(fake.gets).toHaveLength(2);
    expect(report.packages[0]).toMatchObject({
      state: "uncertain",
      error: `GET ${tarballUrl} failed: ECONNRESET`,
      tarballWait: { outcome: "failed" },
    });
  });

  it.each([
    ["a non-404 status", () => ({ status: 503, body: Buffer.from("x") }), "uncertain", /HTTP 503/],
    [
      "a network error",
      () => {
        throw new Error("GET x failed: ETIMEDOUT");
      },
      "uncertain",
      /ETIMEDOUT/,
    ],
    [
      "a size refusal",
      () => {
        throw new ResponseSizeError("9 bytes exceeds the 4-byte bound");
      },
      "present-unverified",
      /^tarball size: /,
    ],
    [
      "an integrity mismatch",
      () => ok(tarGz({ "readme.txt": "other bytes" })),
      "present-unverified",
      /^tarball bytes differ from dist\.integrity$/,
    ],
  ])("%s gets no retry even with a budget", async (_label, first, state, message) => {
    const fake = lagRegistry({ [tarballUrl]: [first, ok(packageTarball)] });
    const row = (await collect(fake, { tarballWaitMs: 1200000 })).packages[0];
    expect(fake.gets).toHaveLength(1);
    expect(fake.slept).toEqual([]);
    expect(row.state).toBe(state);
    expect(row.error ?? row.detail).toMatch(message);
    expect(row).not.toHaveProperty("tarballWait");
  });

  it.each([
    [
      "a size refusal",
      () => {
        throw new ResponseSizeError("9 bytes exceeds the 4-byte bound");
      },
      /^tarball size: /,
    ],
    [
      "an integrity mismatch",
      () => ok(tarGz({ "readme.txt": "other bytes" })),
      /^tarball bytes differ from dist\.integrity$/,
    ],
  ])("a 404 then %s stops at once and reports it", async (_label, second, message) => {
    const fake = lagRegistry({ [tarballUrl]: [notFound(), second, ok(packageTarball)] });
    const row = (await collect(fake, { tarballWaitMs: 1200000 })).packages[0];
    expect(fake.gets).toHaveLength(2);
    expect(row.state).toBe("present-unverified");
    expect(row.detail).toMatch(message);
  });

  it("a content problem after a recovered 404 is not retried", async () => {
    const inspect = vi.spyOn(npmTarball, "readNpmPayload").mockImplementation(() => {
      throw new Error("npm tarball duplicate file destination: package/readme.txt");
    });
    try {
      const fake = lagRegistry({ [tarballUrl]: [notFound(), ok(packageTarball)] });
      const row = (await collect(fake, { tarballWaitMs: 1200000 })).packages[0];
      expect(fake.gets).toHaveLength(2);
      expect(row).toMatchObject({
        state: "present-unverified",
        detail: "tarball contents: npm tarball duplicate file destination: package/readme.txt",
        tarballWait: { outcome: "recovered", attempts: 2 },
      });
    } finally {
      inspect.mockRestore();
    }
  });

  it("CLI: env budget, unchanged TSV detail, attempts and elapsed on stderr only", async () => {
    const fake = lagRegistry({ [tarballUrl]: [notFound()] });
    let text = "";
    let errText = "";
    const out = { write: (chunk) => (text += chunk) };
    const err = { write: (chunk) => (errText += chunk) };
    const args = [
      "--version",
      REAL.version,
      "--source-commit",
      REAL.commit,
      "--package",
      "create-zfb",
      "--tsv",
      "--require-all-verified",
    ];
    const env = {
      ZFB_NPM_REGISTRY: REG,
      ZFB_NPM_STATE_DELAY_MS: "0",
      ZFB_NPM_STATE_TARBALL_WAIT_MS: "60000",
    };
    expect(
      await main(args, { env, out, err, request: fake.request, sleep: fake.sleep, now: fake.now }),
    ).toBe(1);
    expect(text).toBe(`create-zfb\tuncertain\t${detail404()}\tnone\n`);
    expect(errText).toContain(
      `npm-package-state: create-zfb@${REAL.version} tarball wait exhausted: 3 GET(s) over 30s\n`,
    );
    expect(fake.slept).toEqual([15000, 15000]);

    let jsonText = "";
    const fakeJson = lagRegistry({ [tarballUrl]: [notFound(), ok(packageTarball)] });
    expect(
      await main([...args.slice(0, 6), "--json"], {
        env,
        out: { write: (chunk) => (jsonText += chunk) },
        err: { write: () => {} },
        request: fakeJson.request,
        sleep: fakeJson.sleep,
        now: fakeJson.now,
      }),
    ).toBe(0);
    expect(JSON.parse(jsonText).packages[0].tarballWait).toEqual({
      outcome: "recovered",
      attempts: 2,
      elapsedMs: 15000,
    });

    errText = "";
    expect(
      await main(args, {
        env: { ...env, ZFB_NPM_STATE_TARBALL_WAIT_MS: "20m" },
        out,
        err,
        request: fake.request,
      }),
    ).toBe(2);
    expect(errText).toMatch(/ZFB_NPM_STATE_TARBALL_WAIT_MS must be a non-negative integer/);
  });

  it("CLI default (no env) performs one tarball GET", async () => {
    const fake = lagRegistry({ [tarballUrl]: [notFound(), ok(packageTarball)] });
    const args = [
      "--version",
      REAL.version,
      "--source-commit",
      REAL.commit,
      "--package",
      "create-zfb",
      "--tsv",
    ];
    let errText = "";
    await main(args, {
      env: { ZFB_NPM_REGISTRY: REG, ZFB_NPM_STATE_DELAY_MS: "0" },
      out: { write: () => {} },
      err: { write: (chunk) => (errText += chunk) },
      request: fake.request,
      sleep: fake.sleep,
      now: fake.now,
    });
    expect(fake.gets).toHaveLength(1);
    expect(errText).toBe("");
  });
});

describe("finalize-gate opts into the tarball wait (#5014)", () => {
  async function finalizeWith(env) {
    const dir = mkdtempSync(join(tmpdir(), "finalize-wait-"));
    const admission = join(dir, "admission.json");
    writeFileSync(admission, JSON.stringify({ admitted: true }));
    const collect = vi.spyOn(npmPackageState, "collectStates").mockResolvedValue({
      packages: [],
      summary: Object.fromEntries(
        ["absent", "present-verified", "present-unverified", "processing", "uncertain"].map(
          (state) => [state, []],
        ),
      ),
    });
    const gh = (args) =>
      args[0] === "release"
        ? JSON.stringify({ assets: [] })
        : JSON.stringify({ tree: [{ path: "packages/zfb-slugify/package.json", type: "blob" }] });
    let errText = "";
    try {
      const rc = await finalizeMain(
        [
          "--tag",
          `v${REAL.version}`,
          "--source-commit",
          REAL.commit,
          "--admission",
          admission,
          "--expectations-out",
          join(dir, "expectations.tsv"),
        ],
        { gh, env, err: { write: (chunk) => (errText += chunk) } },
      );
      return { rc, calls: collect.mock.calls, errText };
    } finally {
      collect.mockRestore();
      rmSync(dir, { recursive: true, force: true });
    }
  }

  it("defaults to no wait and passes ZFB_FINALIZE_TARBALL_WAIT_MS through", async () => {
    expect((await finalizeWith({})).calls[0][0].tarballWaitMs).toBe(0);
    expect(
      (await finalizeWith({ ZFB_FINALIZE_TARBALL_WAIT_MS: "1200000" })).calls[0][0].tarballWaitMs,
    ).toBe(1200000);
  });

  it("refuses a malformed budget before reading the registry", async () => {
    const result = await finalizeWith({ ZFB_FINALIZE_TARBALL_WAIT_MS: "20m" });
    expect(result.rc).toBe(2);
    expect(result.calls).toHaveLength(0);
    expect(result.errText).toMatch(/ZFB_FINALIZE_TARBALL_WAIT_MS must be a non-negative integer/);
  });
});

describe("processing: accepted by npm but still not visible", () => {
  const NAME = "@takazudo/zfb-linux-arm64-gnu";
  const SECRET = "npm_SECRETTOKENVALUE0123456789";
  const KEY = `${NAME}@${REAL.version}`;
  const receipts =
    (outcome, acceptedAt = "2026-11-13T04:00:00Z") =>
    async () =>
      new Map([[KEY, { expected: "attested", outcome, acceptedAt }]]);
  const statusUrl = `${REG}/-/package/@takazudo%2Fzfb-linux-arm64-gnu/version/${REAL.version}/status`;
  const statusReply = (status) => ok({ status });

  it.each(["publish-accepted", "processing"])("receipt outcome %s is processing", async (o) => {
    const { request } = registry({});
    const result = await packageState(
      NAME,
      ctx(request, { receiptsProvider: receipts(o), statusToken: null }),
    );
    expect(result).toMatchObject({
      state: "processing",
      evidence: "receipt",
      acceptedAt: "2026-11-13T04:00:00Z",
      supportDeadline: "2026-11-14T04:00:00.000Z",
    });
  });

  it.each(["already-present", "publish-attempted"])(
    "receipt outcome %s does not make an E404 version processing",
    async (o) => {
      const { request } = registry({});
      const result = await packageState(NAME, ctx(request, { receiptsProvider: receipts(o) }));
      expect(result.state).toBe("absent");
    },
  );

  it("an unknown accept time prints unknown and invents no deadline", async () => {
    const { request } = registry({});
    const result = await packageState(
      NAME,
      ctx(request, { receiptsProvider: receipts("processing", null) }),
    );
    expect(result.supportDeadline).toBeNull();
    expect(result.detail).toContain("accepted unknown");
  });

  it("status API validating is processing (mocked fetch sends the bearer token)", async () => {
    const seen = [];
    const request = async (url, options) => {
      seen.push({ url, options });
      return url === statusUrl ? statusReply("validating") : notFound();
    };
    const result = await packageState(NAME, ctx(request, { statusToken: SECRET }));
    expect(result).toMatchObject({ state: "processing", evidence: "status-api" });
    expect(seen.find((call) => call.url === statusUrl).options.headers.authorization).toBe(
      `Bearer ${SECRET}`,
    );
  });

  it("an unknown status string, an HTTP error or a throw is uncertain, never absent", async () => {
    for (const reply of [statusReply("quarantined"), { status: 500, body: Buffer.from("x") }]) {
      const request = async (url) => (url === statusUrl ? reply : notFound());
      const result = await packageState(NAME, ctx(request, { statusToken: SECRET }));
      expect(result.state).toBe("uncertain");
    }
    const failing = async (url) => {
      if (url === statusUrl) throw new Error("socket hang up");
      return notFound();
    };
    expect((await packageState(NAME, ctx(failing, { statusToken: SECRET }))).state).toBe(
      "uncertain",
    );
  });

  it.each([401, 403])(
    "a status-API HTTP %i stays uncertain with a non-secret diagnostic (#4719)",
    async (code) => {
      const echo = { status: code, body: Buffer.from(`invalid token ${SECRET}`) };
      const request = async (url) => (url === statusUrl ? echo : notFound());
      const result = await packageState(NAME, ctx(request, { statusToken: SECRET }));
      expect(result.state).toBe("uncertain");
      expect(result.error).toContain(`HTTP ${code}`);
      expect(result.error).toContain("does not prove the version is absent");
      expect(result.error).toContain("never grounds to republish");
      expect(JSON.stringify(result)).not.toContain(SECRET);

      let text = "";
      const out = { write: (chunk) => (text += chunk) };
      const env = {
        ZFB_NPM_STATE_DELAY_MS: "0",
        ZFB_NPM_STATE_ABSENT_READS: "1",
        NPM_TOKEN: SECRET,
      };
      const args = [
        "--version",
        REAL.version,
        "--source-commit",
        REAL.commit,
        "--package",
        NAME,
        "--tsv",
      ];
      const regRequest = async (url) =>
        url.startsWith("https://registry.npmjs.org/-/package/") ? echo : notFound();
      expect(await main(args, { env, out, request: regRequest })).toBe(0);
      expect(text).toMatch(new RegExp(`^${NAME}\\tuncertain\\t[^\\t]*HTTP ${code}`));
      expect(text).not.toContain(SECRET);
    },
  );

  it("a 404 from the status API leaves the version absent", async () => {
    const { request } = registry({});
    const result = await packageState(NAME, ctx(request, { statusToken: SECRET }));
    expect(result.state).toBe("absent");
  });

  it("without a token the status API is never called", async () => {
    const { request, calls } = registry({});
    await packageState(NAME, ctx(request));
    expect(calls.some((url) => url.endsWith("/status"))).toBe(false);
  });

  it("unreadable receipts are uncertain (fail closed), not absent", async () => {
    const { request } = registry({});
    const result = await packageState(
      NAME,
      ctx(request, {
        receiptsProvider: async () => {
          throw new Error("gh run list failed");
        },
      }),
    );
    expect(result).toMatchObject({ state: "uncertain" });
    expect(result.error).toContain("receipts unreadable");
  });

  it("a visible version ignores receipts", async () => {
    const { request } = registry({
      [versionUrl(REAL.name, REAL.version)]: ok({ ...attestedRecord(), gitHead: REAL.commit }),
      [`${REG}/att/zfb`]: ok(attestationForTestTarball()),
      [tarballUrl]: ok(packageTarball),
    });
    const result = await packageState(REAL.name, {
      ...ctx(request),
      receiptsProvider: async () =>
        new Map([[`${REAL.name}@${REAL.version}`, { outcome: "processing" }]]),
    });
    expect(result.state).toBe("present-verified");
  });

  it("collectStates summarizes processing and loads receipts once", async () => {
    const { request } = registry({});
    let loads = 0;
    const report = await collectStates({
      version: REAL.version,
      sourceCommit: REAL.commit,
      packages: [NAME, "create-zfb"],
      registry: REG,
      request,
      absentReads: 1,
      delayMs: 0,
      receiptsLoader: async () => {
        loads++;
        return new Map([
          [KEY, { outcome: "publish-accepted", acceptedAt: "2026-11-13T04:00:00Z" }],
        ]);
      },
    });
    expect(report.summary.processing).toEqual([NAME]);
    expect(report.summary.absent).toEqual(["create-zfb"]);
    expect(report.processing[0].supportDeadline).toBe("2026-11-14T04:00:00.000Z");
    expect(report.allVerified).toBe(false);
    expect(loads).toBe(1);
  });

  it("CLI: reads the receipt through gh, exits 0, and never prints the npm credential", async () => {
    let text = "";
    let stderr = "";
    const out = { write: (chunk) => (text += chunk) };
    const realStderr = process.stderr.write.bind(process.stderr);
    process.stderr.write = (chunk) => {
      stderr += chunk;
      return true;
    };
    const ghCalls = [];
    const gh = (args) => {
      ghCalls.push(args.join(" "));
      if (args[0] === "run" && args[1] === "list")
        return JSON.stringify([
          {
            databaseId: 7,
            attempt: 1,
            headBranch: "main",
            displayTitle: `Release v${REAL.version}`,
            createdAt: "2026-11-13T04:00:00Z",
            startedAt: "2026-11-13T04:00:05Z",
          },
        ]);
      if (args[0] === "api")
        return JSON.stringify({
          artifacts: [{ name: "npm-publish-receipts", created_at: "2026-11-13T04:10:00Z" }],
        });
      if (args[0] === "run" && args[1] === "download") {
        const dir = args[args.indexOf("--dir") + 1];
        writeFileSync(join(dir, "r.tsv"), `${NAME}\t${REAL.version}\tattested\tpublish-accepted\n`);
        return "";
      }
      throw new Error(`unexpected gh ${args.join(" ")}`);
    };
    try {
      const code = await main(
        [
          "--version",
          REAL.version,
          "--source-commit",
          REAL.commit,
          "--package",
          NAME,
          "--tag",
          `v${REAL.version}`,
          "--tsv",
        ],
        {
          env: { ZFB_NPM_REGISTRY: REG, ZFB_NPM_STATE_DELAY_MS: "0", NPM_TOKEN: SECRET },
          out,
          request: registry({}).request,
          gh,
        },
      );
      expect(code).toBe(0);
    } finally {
      process.stderr.write = realStderr;
    }
    expect(text).toMatch(new RegExp(`^${NAME}\\tprocessing\\t`));
    expect(text).toContain("2026-11-13T04:10:00Z");
    expect(text + stderr + ghCalls.join("\n")).not.toContain(SECRET);
  });

  it("the CLI with the default registry reads the credential but still prints nothing of it", async () => {
    let text = "";
    const out = { write: (chunk) => (text += chunk) };
    const request = async (url, options) => {
      if (url.endsWith("/status")) {
        expect(options.headers.authorization).toBe(`Bearer ${SECRET}`);
        return statusReply("validating");
      }
      return notFound();
    };
    const code = await main(
      ["--version", REAL.version, "--source-commit", REAL.commit, "--package", NAME, "--json"],
      { env: { ZFB_NPM_STATE_DELAY_MS: "0", NPM_TOKEN: SECRET }, out, request },
    );
    expect(code).toBe(0);
    expect(JSON.parse(text).summary.processing).toEqual([NAME]);
    expect(text).not.toContain(SECRET);
  });
});

describe("resolveNpmToken", () => {
  it("prefers NPM_TOKEN, then the npmrc line, and ignores an unexpanded placeholder", () => {
    expect(resolveNpmToken({ NPM_TOKEN: " tok " })).toBe("tok");
    const rc = (text) => () => text;
    expect(resolveNpmToken({ HOME: "/h" }, rc("//registry.npmjs.org/:_authToken=abc\n"))).toBe(
      "abc",
    );
    expect(
      resolveNpmToken({ HOME: "/h" }, rc("//registry.npmjs.org/:_authToken=${NODE_AUTH_TOKEN}\n")),
    ).toBeNull();
    expect(resolveNpmToken({ HOME: "/h" }, rc("//other.test/:_authToken=abc\n"))).toBeNull();
    expect(
      resolveNpmToken({ HOME: "/h" }, () => {
        throw new Error("ENOENT");
      }),
    ).toBeNull();
  });
});

describe("parseReceipts / supportDeadline", () => {
  it("reads the 4-column TSV and ignores blanks and comments", () => {
    const map = parseReceipts(
      "# x\n\na\t1.0.0\tnone\tprocessing\nb\t1.0.0\tattested\tpublish-attempted\n",
    );
    expect(map.get("a@1.0.0")).toEqual({ expected: "none", outcome: "processing" });
    expect(map.get("b@1.0.0").outcome).toBe("publish-attempted");
  });
  it("prefers the acknowledged publish time and falls back for legacy or malformed rows", () => {
    const timestamp = "2026-11-13T04:00:00Z";
    const fallback = "2026-11-13T04:21:00Z";
    const gh = (args) => {
      if (args[0] === "run" && args[1] === "list")
        return JSON.stringify([{ databaseId: 1, headBranch: "v1.0.0", createdAt: fallback }]);
      if (args[0] === "api")
        return JSON.stringify({
          artifacts: [{ name: "npm-publish-receipts", created_at: fallback }],
        });
      const dir = args[args.indexOf("--dir") + 1];
      writeFileSync(
        join(dir, "receipts.tsv"),
        [
          `fresh\t1.0.0\tnone\tpublish-accepted\t${timestamp}`,
          "legacy\t1.0.0\tnone\tpublish-accepted",
          "invalid\t1.0.0\tnone\tpublish-accepted\t2026-02-30T04:00:00Z",
          `processing\t1.0.0\tnone\tprocessing\t${timestamp}`,
        ].join("\n"),
      );
      return "";
    };
    const rows = loadReceipts({ tag: "v1.0.0", repo: "owner/repo", gh });
    expect(rows.get("fresh@1.0.0").acceptedAt).toBe(timestamp);
    expect(supportDeadline(rows.get("fresh@1.0.0").acceptedAt)).toBe("2026-11-14T04:00:00.000Z");
    for (const name of ["legacy", "invalid", "processing"]) {
      expect(rows.get(`${name}@1.0.0`).acceptedAt).toBe(fallback);
    }
  });
  it("recovers the original acceptance time behind a newer E409 receipt", () => {
    const original = "2026-11-13T04:00:00Z";
    const later = "2026-11-14T04:21:00Z";
    const gh = (args) => {
      if (args[0] === "run" && args[1] === "list")
        return JSON.stringify([
          { databaseId: 2, headBranch: "v1.0.0", createdAt: later },
          { databaseId: 1, headBranch: "v1.0.0", createdAt: original },
        ]);
      if (args[0] === "api")
        return JSON.stringify({ artifacts: [{ name: "npm-publish-receipts", created_at: later }] });
      const dir = args[args.indexOf("--dir") + 1];
      writeFileSync(
        join(dir, "receipts.tsv"),
        args[2] === "2"
          ? "a\t1.0.0\tnone\tprocessing\n"
          : `a\t1.0.0\tattested\tpublish-accepted\t${original}\n`,
      );
      return "";
    };
    expect(loadReceipts({ tag: "v1.0.0", repo: "owner/repo", gh }).get("a@1.0.0")).toEqual({
      expected: "none",
      outcome: "processing",
      acceptedAt: original,
      runId: 2,
    });
  });
  it("is null for an unknown time", () => {
    expect(supportDeadline(null)).toBeNull();
    expect(supportDeadline("nonsense")).toBeNull();
  });
});
