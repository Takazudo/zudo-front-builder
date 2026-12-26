import { spawn } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, it } from "vite-plus/test";
import {
  buildOfficialRoute,
  parseArgs,
  parseDryRun,
  provision,
  runBounded,
} from "../install-playwright-linux.mjs";

// Linux-only: this suite drives scripts/install-playwright-linux.mjs (apt-get,
// Ubuntu sources, /proc process groups, POSIX receipt paths). Windows CI does
// not run that helper.
const describeLinux = process.platform === "linux" ? describe : describe.skip;

// Verbatim shape of a GitHub-hosted Ubuntu 24.04 runner after
// actions/runner-images configure-apt-sources.sh (both stanzas on the mirror list).
const RUNNER_SOURCES = `## Ubuntu distribution repository
Types: deb
URIs: mirror+file:/etc/apt/apt-mirrors.txt
Suites: noble noble-updates noble-backports
Components: main universe restricted multiverse
Signed-By: /usr/share/keyrings/ubuntu-archive-keyring.gpg

## Ubuntu security updates.
Types: deb
URIs: mirror+file:/etc/apt/apt-mirrors.txt
Suites: noble-security
Components: main universe restricted multiverse
Signed-By: /usr/share/keyrings/ubuntu-archive-keyring.gpg
`;
const RUNNER_MIRRORS =
  "http://azure.archive.ubuntu.com/ubuntu/\tpriority:1\nhttps://archive.ubuntu.com/ubuntu/\tpriority:2\nhttps://security.ubuntu.com/ubuntu/\tpriority:3\n";
const AWS_MIRRORS =
  "http://us-east-2.ec2.archive.ubuntu.com/ubuntu/\tpriority:1\nhttps://archive.ubuntu.com/ubuntu/\tpriority:2\nhttps://security.ubuntu.com/ubuntu/\tpriority:3\n";
const EAST_1_MIRRORS = AWS_MIRRORS.replace("us-east-2", "us-east-1");
const WEST_MIRRORS = AWS_MIRRORS.replace("us-east-2", "us-west-2");
const THIRD_PARTY =
  "deb [arch=amd64,arm64,armhf signed-by=/etc/apt/keyrings/microsoft.gpg] https://packages.microsoft.com/repos/azure-cli/ noble main\n";

const LOCKED = "1.61.0";
const NODE = "/usr/bin/node";
const CLI = "/repo/node_modules/playwright-core/cli.js";

const satisfied = { exitCode: 0, stdout: "All system dependencies are installed.\n" };
const missing = (...names) => ({
  exitCode: 1,
  stdout: `Missing system dependencies (${names.length}):\n${names.map((name) => `  ${name}`).join("\n")}\n`,
});
const success = { exitCode: 0 };
const ROUTE_DIR = "/tmp/zfb-apt-route-test";
const RUNNER_ROUTE_DIR = `${ROUTE_DIR}-runner`;
const HOST_SOURCES = "/etc/apt/sources.list";
const HOST_PARTS = "/etc/apt/sources.list.d";
const KEYRING = "/usr/share/keyrings/ubuntu-archive-keyring.gpg";
const NOBLE = 'ID=ubuntu\nVERSION_ID="24.04"\nVERSION_CODENAME=noble\n';
const RESOLUTE = 'ID=ubuntu\nVERSION_ID="26.04"\nVERSION_CODENAME=resolute\n';
const aptShell = ({ sourcesList, sourceParts, lists, architecture = "amd64", insecure = "0" }) => ({
  exitCode: 0,
  stdout: `sourcesList='${sourcesList}'\nsourceParts='${sourceParts}/'\nlists='${lists}/'\narchitecture='${architecture}'\ninsecure='${insecure}'\n`,
});
const effectiveRoute = aptShell({
  sourcesList: `${ROUTE_DIR}/sources.list`,
  sourceParts: `${ROUTE_DIR}/sources.list.d`,
  lists: `${ROUTE_DIR}/lists`,
});
const systemConfig = aptShell({
  sourcesList: HOST_SOURCES,
  sourceParts: HOST_PARTS,
  lists: "/var/lib/apt/lists",
});
const fetchFailure = (exitCode = 100) => ({
  exitCode,
  tail: "E: Failed to fetch http://azure.archive.ubuntu.com/ubuntu/pool/main/n/nss/libnss3.deb  Connection timed out\n",
});

function aptVerb(args) {
  const index = args.indexOf("apt-get");
  if (index < 0) return null;
  const rest = args.slice(index + 1);
  if (rest[0] === "update") return "update";
  if (rest.includes("--simulate")) return "simulate";
  if (rest.includes("--download-only")) return "download";
  if (rest.includes("--no-download")) return "install";
  return "other";
}

// Scripted collaborators. `script` maps a call kind to a queue of outcomes;
// each outcome may carry `durationMs`, which advances the fake clock.
function fakeDeps({
  script = {},
  files = runnerFiles,
  processes = [[]],
  playwright = {},
  existing,
} = {}) {
  let clock = 1_000_000;
  const calls = [];
  let routeIndex = 0;
  const written = new Map();
  const processQueue = [...processes];
  const queues = Object.fromEntries(
    Object.entries(script).map(([key, value]) => [key, [...value]]),
  );
  const take = (kind) => {
    const queue = queues[kind];
    if (!queue || queue.length === 0) throw new Error(`unexpected ${kind} call`);
    return queue.shift();
  };
  const executables =
    playwright.executables ?? ((engine) => [{ name: engine, path: `/browsers/${engine}` }]);
  return {
    calls,
    written,
    get clock() {
      return clock;
    },
    deps: {
      now: () => clock,
      env: { GITHUB_SHA: "a".repeat(40), ImageOS: "ubuntu24", ImageVersion: "20261101.360.1" },
      isRoot: false,
      nodePath: NODE,
      gitHead: () => "a".repeat(40),
      sleep: async (ms) => {
        clock += ms;
      },
      listProcesses: () => (processQueue.length > 1 ? processQueue.shift() : processQueue[0]),
      readText: (file) => files[file] ?? (written.has(file) ? written.get(file) : null),
      listDir: (dir) =>
        [...Object.keys(files), ...written.keys()]
          .filter((file) => file.startsWith(`${dir}/`))
          .map((file) => file.slice(dir.length + 1))
          .sort(),
      exists: existing ?? (() => true),
      readableKeyring: (file) => files[file] === "keyring",
      makeTempDir: () => (routeIndex++ === 0 ? RUNNER_ROUTE_DIR : ROUTE_DIR),
      mkdir: () => {},
      writeText: (file, text) => written.set(file, text),
      appendText: () => {},
      playwright: () => ({
        coreVersion: LOCKED,
        testVersion: LOCKED,
        playwrightVersion: LOCKED,
        lockVersions: [LOCKED],
        hostPlatform: "ubuntu24.04-x64",
        officiallySupported: true,
        cli: CLI,
        coreDir: "/repo/node_modules/playwright-core",
        executables,
        ...playwright,
      }),
      run: async (spec) => {
        let kind;
        if (spec.command === NODE && spec.args.includes("--dry-run")) kind = "dryRun";
        else if (spec.command === NODE && spec.args[1] === "install") kind = "browsers";
        else if (spec.command === NODE && spec.args[0] === "-e") kind = "launch";
        else if (spec.command === "dpkg-query") kind = "straceStatus";
        else if (spec.command === "strace") kind = "strace";
        else if (spec.command === "apt-config") kind = "runnerConfig";
        else if (spec.args.includes("apt-config")) {
          const config = spec.args.find((arg) => arg.startsWith("APT_CONFIG="))?.slice(11);
          kind = config === `${ROUTE_DIR}/apt.conf` ? "aptConfig" : "runnerConfig";
        } else kind = aptVerb(spec.args) ?? "unknown";
        const outcome = (() => {
          if (kind === "aptConfig" || kind === "runnerConfig") {
            if (queues[kind]?.length) return take(kind);
            const file =
              spec.env?.APT_CONFIG ??
              spec.args.find((arg) => arg.startsWith("APT_CONFIG="))?.slice(11);
            if (!file) return systemConfig;
            const config = written.get(file);
            const value = (key) => config.match(new RegExp(`^${key} "([^"]+)";$`, "m"))?.[1];
            return aptShell({
              sourcesList: value("Dir::Etc::SourceList"),
              sourceParts: value("Dir::Etc::SourceParts"),
              lists: value("Dir::State::Lists"),
            });
          }
          return take(kind);
        })();
        if (kind === "update" && outcome.exitCode === 0 && !outcome.noIndex) {
          const config = spec.args.find((arg) => arg.startsWith("APT_CONFIG="))?.slice(11);
          const lists = config.replace(/apt\.conf$/, "lists");
          const codename = files["/etc/os-release"].match(/^VERSION_CODENAME=(.*)$/m)[1];
          const indexArchitecture = outcome.indexArchitecture ?? "amd64";
          written.set(
            `${lists}/archive.ubuntu.com_ubuntu_dists_${codename}_main_binary-${indexArchitecture}_Packages.lz4`,
            "",
          );
        }
        calls.push({ kind, spec, at: clock });
        clock += outcome.durationMs ?? 1000;
        return {
          signal: null,
          timedOut: false,
          durationMs: outcome.durationMs ?? 1000,
          tail: "",
          stdout: "",
          ...outcome,
        };
      },
    },
  };
}

const options = (overrides = {}) => ({
  label: "health-chromium",
  engines: ["chromium"],
  acquireTimeoutMs: 240_000,
  installTimeoutMs: 300_000,
  browserTimeoutMs: 300_000,
  totalTimeoutMs: 1_800_000,
  receiptDir: "/receipts",
  quiescenceMs: 30_000,
  ...overrides,
});

const runnerFiles = {
  "/etc/os-release": NOBLE,
  [KEYRING]: "keyring",
  "/etc/apt/sources.list.d/ubuntu.sources": RUNNER_SOURCES,
  "/etc/apt/sources.list.d/azure-cli.list": THIRD_PARTY,
  "/etc/apt/apt-mirrors.txt": RUNNER_MIRRORS,
};

const provisioningCalls = (fake) => fake.calls.filter((call) => call.kind !== "runnerConfig");
const kinds = (fake) => provisioningCalls(fake).map((call) => call.kind);
const timeoutSeconds = (call) =>
  Number(call.spec.args.find((arg) => /^\d+s$/.test(arg)).slice(0, -1));

describeLinux("argument contract", () => {
  it("selects engines in canonical order and requires explicit bounds", () => {
    const parsed = parseArgs([
      "--label",
      "health-wind-full",
      "--engines",
      "webkit,chromium",
      "--engines",
      "firefox",
      "--acquire-timeout",
      "360",
      "--browser-timeout",
      "420",
      "--total-timeout",
      "1200",
    ]);
    expect(parsed.engines).toEqual(["chromium", "firefox", "webkit"]);
    expect(parsed.acquireTimeoutMs).toBe(360_000);
    expect(parsed.installTimeoutMs).toBe(300_000);
    expect(parsed.totalTimeoutMs).toBe(1_200_000);
    expect(() =>
      parseArgs([
        "--label",
        "x",
        "--engines",
        "chrome",
        "--acquire-timeout",
        "1",
        "--browser-timeout",
        "1",
        "--total-timeout",
        "9",
      ]),
    ).toThrow(/unknown engine: chrome/);
    expect(() =>
      parseArgs([
        "--label",
        "x",
        "--engines",
        "chromium,chromium",
        "--acquire-timeout",
        "1",
        "--browser-timeout",
        "1",
        "--total-timeout",
        "9",
      ]),
    ).toThrow(/twice/);
    expect(() =>
      parseArgs(["--label", "x", "--engines", "chromium", "--browser-timeout", "1"]),
    ).toThrow(/--acquire-timeout/);
    expect(() =>
      parseArgs([
        "--engines",
        "chromium",
        "--acquire-timeout",
        "1",
        "--browser-timeout",
        "1",
        "--total-timeout",
        "9",
      ]),
    ).toThrow(/--label/);
  });
});

describeLinux("Playwright dependency report", () => {
  it("accepts only the exact satisfied or missing-package forms", () => {
    expect(parseDryRun(satisfied)).toEqual({ satisfied: true, packages: [] });
    expect(parseDryRun(missing("libgtk-4-1", "libavif16", "xvfb"))).toEqual({
      satisfied: false,
      packages: ["libgtk-4-1", "libavif16", "xvfb"],
    });
  });

  it.each([
    [
      "simulation failure",
      {
        exitCode: 1,
        stdout:
          "Failed to install browser dependencies\nError: 'apt-get install -s' exited with code 100:\nE: Unable to locate package libgtk-4-1\n",
      },
    ],
    [
      "unknown platform warning",
      {
        exitCode: 0,
        stdout: "Cannot install dependencies for ubuntu30.04-x64 with Playwright 1.61.0!\n",
      },
    ],
    ["count mismatch", { exitCode: 1, stdout: "Missing system dependencies (2):\n  libgtk-4-1\n" }],
    [
      "malformed package line",
      { exitCode: 1, stdout: "Missing system dependencies (1):\n  libgtk-4-1 extra\n" },
    ],
    [
      "satisfied text with failure exit",
      { exitCode: 1, stdout: "All system dependencies are installed.\n" },
    ],
    [
      "extra output",
      {
        exitCode: 0,
        stdout:
          "BEWARE: your OS is not officially supported\nAll system dependencies are installed.\n",
      },
    ],
  ])("rejects %s", (_name, outcome) => {
    expect(() => parseDryRun(outcome)).toThrow(/unrecognised Playwright dependency report/);
  });
});

describeLinux("official-archive route", () => {
  it("accepts the AWS EC2 mirror list and rewrites it to the fixed official hosts", () => {
    const route = buildOfficialRoute({
      sourcesList: null,
      parts: [{ name: "ubuntu.sources", content: RUNNER_SOURCES }],
      mirrorList: AWS_MIRRORS,
    });
    expect(route.rewritten).toBe(2);
    const ubuntu = route.parts[0].content;
    expect(ubuntu).toContain(
      "URIs: https://archive.ubuntu.com/ubuntu/\nSuites: noble noble-updates",
    );
    expect(ubuntu).toContain("URIs: https://security.ubuntu.com/ubuntu/\nSuites: noble-security\n");
    expect(ubuntu).not.toContain("ec2.archive");
    expect(ubuntu).not.toContain("mirror+file");
  });

  it.each([
    ["Azure", RUNNER_MIRRORS],
    ["AWS", AWS_MIRRORS],
  ])(
    "reroutes the %s runner mirror stanzas, keeps their fields and drops other sources",
    (_name, mirrorList) => {
      const route = buildOfficialRoute({
        sourcesList: "# Ubuntu sources have moved to /etc/apt/sources.list.d/ubuntu.sources\n",
        parts: [
          { name: "ubuntu.sources", content: RUNNER_SOURCES },
          { name: "azure-cli.list", content: THIRD_PARTY },
          { name: "ignored.save", content: "deb http://example.invalid/ x y\n" },
        ],
        mirrorList,
      });
      expect(route.rewritten).toBe(2);
      const ubuntu = route.parts.find((part) => part.name === "ubuntu.sources").content;
      expect(ubuntu).toContain(
        "Types: deb\nURIs: https://archive.ubuntu.com/ubuntu/\nSuites: noble noble-updates noble-backports\nComponents: main universe restricted multiverse\nSigned-By: /usr/share/keyrings/ubuntu-archive-keyring.gpg",
      );
      expect(ubuntu).toContain(
        "URIs: https://security.ubuntu.com/ubuntu/\nSuites: noble-security\n",
      );
      expect(ubuntu).not.toContain("mirror+file");
      expect(ubuntu.match(/Signed-By:/g)).toHaveLength(2);
      // The retry contacts only Ubuntu's own hosts.
      expect(route.parts.map((part) => part.name)).toEqual(["ubuntu.sources"]);
      expect(route.sourcesList).toBe("");
    },
  );

  it.each([
    ["Azure", "http://azure.archive.ubuntu.com/ubuntu/"],
    ["AWS", "http://us-east-2.ec2.archive.ubuntu.com/ubuntu"],
  ])(
    "splits a direct %s deb822 stanza so security suites stay on the security host",
    (_name, uri) => {
      const route = buildOfficialRoute({
        sourcesList: null,
        parts: [
          {
            name: "ubuntu.sources",
            content: `Types: deb\nURIs: ${uri}\nSuites: resolute resolute-updates resolute-security\nComponents: main universe\nArchitectures: amd64\nSigned-By: /usr/share/keyrings/ubuntu-archive-keyring.gpg\n`,
          },
        ],
        mirrorList: null,
      });
      const content = route.parts[0].content;
      expect(content).toContain(
        "URIs: https://archive.ubuntu.com/ubuntu/\nSuites: resolute resolute-updates\nComponents: main universe\nArchitectures: amd64\nSigned-By:",
      );
      expect(content).toContain(
        "URIs: https://security.ubuntu.com/ubuntu/\nSuites: resolute-security\nComponents: main universe\nArchitectures: amd64\nSigned-By:",
      );
    },
  );

  it.each([
    ["Azure", RUNNER_MIRRORS],
    ["AWS", AWS_MIRRORS],
  ])(
    "rewrites legacy one-line sources from the %s mirror list and keeps their options",
    (_name, mirrorList) => {
      const route = buildOfficialRoute({
        sourcesList:
          "deb [arch=amd64] mirror+file:/etc/apt/apt-mirrors.txt jammy main restricted\ndeb mirror+file:/etc/apt/apt-mirrors.txt jammy-security main\n# deb-src http://archive.ubuntu.com/ubuntu jammy main\n",
        parts: [],
        mirrorList,
      });
      expect(route.sourcesList).toBe(
        "deb [arch=amd64] https://archive.ubuntu.com/ubuntu/ jammy main restricted\ndeb https://security.ubuntu.com/ubuntu/ jammy-security main\n",
      );
    },
  );

  it.each([
    ["Azure", RUNNER_MIRRORS],
    ["AWS", AWS_MIRRORS],
  ])(
    "accepts the triple-slash mirror spelling with the %s list and skips disabled stanzas",
    (_name, mirrorList) => {
      const route = buildOfficialRoute({
        sourcesList: null,
        parts: [
          {
            name: "ubuntu.sources",
            content:
              "Types: deb\nURIs: mirror+file:///etc/apt/apt-mirrors.txt\nSuites: noble\nComponents: main\n\nTypes: deb\nURIs: http://archive.ubuntu.com/ubuntu/\nSuites: noble-proposed\nComponents: main\nEnabled: false\n",
          },
        ],
        mirrorList,
      });
      expect(route.rewritten).toBe(1);
      expect(route.parts[0].content).toBe(
        "Types: deb\nURIs: https://archive.ubuntu.com/ubuntu/\nSuites: noble\nComponents: main\n",
      );
    },
  );

  it("rewrites a direct AWS one-line source and keeps its options", () => {
    const route = buildOfficialRoute({
      sourcesList:
        "deb [arch=amd64] http://us-east-2.ec2.archive.ubuntu.com/ubuntu/ jammy main restricted\ndeb https://us-east-2.ec2.archive.ubuntu.com/ubuntu jammy-security main\n",
      parts: [],
      mirrorList: null,
    });
    expect(route.sourcesList).toBe(
      "deb [arch=amd64] https://archive.ubuntu.com/ubuntu/ jammy main restricted\ndeb https://security.ubuntu.com/ubuntu/ jammy-security main\n",
    );
    expect(route.sourcesList).not.toContain("ec2.archive");
  });

  it.each([
    [
      "a non-official mirror list",
      { mirrorList: "http://mirror.example.invalid/ubuntu/\tpriority:1\n" },
      /non-official mirror/,
    ],
    ["a missing mirror list", { mirrorList: null }, /missing/],
    [
      "an otherwise valid AWS list that also names an unrelated mirror",
      {
        mirrorList: `${AWS_MIRRORS}http://mirror.example.invalid/ubuntu/\tpriority:9\n`,
      },
      /non-official mirror/,
    ],
    [
      "an EC2 hostname lookalike",
      { mirrorList: "http://us-east-2.ec2.archive.ubuntu.com.evil/ubuntu/\n" },
      /non-official mirror/,
    ],
    [
      "another EC2 region",
      { mirrorList: "http://us-west-1.ec2.archive.ubuntu.com/ubuntu/\n" },
      /non-official mirror/,
    ],
    [
      "user-info on the AWS host",
      { mirrorList: "http://user:pass@us-east-2.ec2.archive.ubuntu.com/ubuntu/\n" },
      /^\/etc\/apt\/apt-mirrors\.txt names a non-official mirror \(host: us-east-2\.ec2\.archive\.ubuntu\.com\)$/,
    ],
    [
      "a wrong path on the AWS host",
      { mirrorList: "http://us-east-2.ec2.archive.ubuntu.com/debian/\n" },
      /non-official mirror/,
    ],
  ])("refuses %s", (_name, override, pattern) => {
    expect(() =>
      buildOfficialRoute({
        sourcesList: null,
        parts: [{ name: "ubuntu.sources", content: RUNNER_SOURCES }],
        ...override,
      }),
    ).toThrow(pattern);
  });

  it("refuses sources that disable authentication or have nothing to reroute", () => {
    expect(() =>
      buildOfficialRoute({
        sourcesList: "deb [arch=amd64 trusted=true] http://archive.ubuntu.com/ubuntu/ noble main\n",
        parts: [],
        mirrorList: null,
      }),
    ).toThrow(/disables authentication/);
    expect(() =>
      buildOfficialRoute({
        sourcesList: "deb [trusted=yes] http://archive.ubuntu.com/ubuntu/ noble main\n",
        parts: [],
        mirrorList: null,
      }),
    ).toThrow(/disables authentication/);
    expect(() =>
      buildOfficialRoute({
        sourcesList: null,
        parts: [
          {
            name: "u.sources",
            content:
              "Types: deb\nURIs: http://archive.ubuntu.com/ubuntu/\nSuites: noble\nComponents: main\nTrusted: on\n",
          },
        ],
        mirrorList: null,
      }),
    ).toThrow(/disables authentication/);
    expect(() =>
      buildOfficialRoute({
        sourcesList:
          "deb [trusted=yes] http://us-east-2.ec2.archive.ubuntu.com/ubuntu/ noble main\n",
        parts: [],
        mirrorList: null,
      }),
    ).toThrow(/disables authentication/);
    expect(() =>
      buildOfficialRoute({
        sourcesList: null,
        parts: [
          {
            name: "aws.sources",
            content:
              "Types: deb\nURIs: https://us-east-2.ec2.archive.ubuntu.com/ubuntu/\nSuites: noble\nComponents: main\nAllow-Insecure: yes\n",
          },
        ],
        mirrorList: null,
      }),
    ).toThrow(/disables authentication/);
    expect(() =>
      buildOfficialRoute({
        sourcesList: null,
        parts: [
          { name: "azure-cli.list", content: THIRD_PARTY },
          {
            name: "off.sources",
            content:
              "Types: deb\nURIs: http://archive.ubuntu.com/ubuntu/\nSuites: noble\nComponents: main\nEnabled: no\n",
          },
        ],
        mirrorList: null,
      }),
    ).toThrow(/no allowlisted Ubuntu source/);
  });
});

describeLinux("provisioning flow", () => {
  it("reuses already-satisfied dependencies and installs exactly the selected browsers", async () => {
    const fake = fakeDeps({
      script: { dryRun: [satisfied], browsers: [success], launch: [success, success, success] },
    });
    const { receipt, exitCode, receiptPath } = await provision(
      options({ label: "health-wind-full", engines: ["chromium", "firefox", "webkit"] }),
      fake.deps,
    );
    expect(exitCode).toBe(0);
    expect(receiptPath).toBe("/receipts/health-wind-full.json");
    expect(kinds(fake)).toEqual(["dryRun", "browsers", "launch", "launch", "launch"]);
    expect(provisioningCalls(fake)[0].spec.args).toEqual([
      CLI,
      "install-deps",
      "--dry-run",
      "chromium",
      "firefox",
      "webkit",
    ]);
    expect(provisioningCalls(fake)[1].spec.args).toEqual([
      CLI,
      "install",
      "chromium",
      "firefox",
      "webkit",
    ]);
    expect(fake.calls.slice(2).map((call) => call.spec.args[1])).toEqual([
      expect.stringContaining("const { chromium }"),
      expect.stringContaining("const { firefox }"),
      expect.stringContaining("const { webkit }"),
    ]);
    expect(receipt.dependencies.reused).toBe(true);
    expect(receipt.result).toBe("success");
    expect(JSON.parse(fake.written.get(receiptPath)).result).toBe("success");
  });

  it("acquires completely before installing from the acquired archives", async () => {
    const fake = fakeDeps({
      script: {
        dryRun: [
          { exitCode: 1, stdout: "Failed to install browser dependencies\n" },
          missing("libnss3", "xvfb"),
          satisfied,
        ],
        update: [success],
        download: [success],
        install: [success],
        browsers: [success],
        launch: [success],
      },
    });
    const { receipt, exitCode } = await provision(options(), fake.deps);
    expect(exitCode).toBe(0);
    expect(kinds(fake)).toEqual([
      "dryRun",
      "update",
      "dryRun",
      "download",
      "install",
      "dryRun",
      "browsers",
      "launch",
    ]);
    const download = provisioningCalls(fake)[3].spec.args;
    const install = provisioningCalls(fake)[4].spec.args;
    expect(download.slice(0, 2)).toEqual(["-n", "--"]);
    expect(download.slice(download.indexOf("apt-get"))).toEqual([
      "apt-get",
      "install",
      "-y",
      "--download-only",
      "--no-install-recommends",
      "libnss3",
      "xvfb",
    ]);
    expect(install.slice(install.indexOf("apt-get"))).toEqual([
      "apt-get",
      "install",
      "-y",
      "--no-download",
      "--no-install-recommends",
      "libnss3",
      "xvfb",
    ]);
    expect(download).toContain(`APT_CONFIG=${RUNNER_ROUTE_DIR}/apt.conf`);
    expect(install).toContain(`APT_CONFIG=${RUNNER_ROUTE_DIR}/apt.conf`);
    expect(provisioningCalls(fake)[5].spec.env.APT_CONFIG).toBe(`${RUNNER_ROUTE_DIR}/apt.conf`);
    expect(fake.written.get(`${RUNNER_ROUTE_DIR}/apt.conf`)).toContain(
      `Dir::State::Lists "${RUNNER_ROUTE_DIR}/lists";`,
    );
    expect(receipt.dependencies).toMatchObject({
      reused: false,
      route: "runner-default",
      packages: ["libnss3", "xvfb"],
    });
    expect(receipt.firstTransportFailure).toBeNull();
    expect(receipt.phases.map((phase) => phase.stage)).toEqual([
      "probe",
      "acquire:configuration",
      "acquire:configuration",
      "acquire:metadata",
      "acquire:resolve",
      "acquire:download",
      "install",
      "validate",
      "browsers",
      "launch:chromium",
    ]);
  });

  it("bounds the whole acquisition attempt by elapsed time, not per command", async () => {
    const fake = fakeDeps({
      script: {
        dryRun: [missing("libnss3"), missing("libnss3"), satisfied],
        update: [{ exitCode: 0, durationMs: 100_000 }],
        download: [success],
        install: [success],
        browsers: [success],
        launch: [success],
      },
    });
    await provision(options({ acquireTimeoutMs: 240_000 }), fake.deps);
    const [update, download] = fake.calls.filter(
      (call) => call.kind === "update" || call.kind === "download",
    );
    expect(timeoutSeconds(update)).toBe(240);
    expect(timeoutSeconds(download)).toBeLessThanOrEqual(140);
    expect(timeoutSeconds(download)).toBeGreaterThan(130);
  });

  it("stops at the total deadline instead of starting the fallback", async () => {
    const fake = fakeDeps({
      files: runnerFiles,
      script: {
        dryRun: [missing("libnss3"), missing("libnss3")],
        update: [success],
        download: [{ exitCode: 124, durationMs: 240_000 }],
      },
    });
    const { receipt, exitCode } = await provision(options({ totalTimeoutMs: 260_000 }), fake.deps);
    expect(exitCode).toBe(1);
    expect(kinds(fake)).toEqual(["dryRun", "update", "dryRun", "download"]);
    expect(receipt.error).toMatch(/total provisioning deadline reached/);
    expect(receipt.firstTransportFailure.error).toBe(
      "package download reached the acquisition deadline",
    );
    // Clipped to the total: 260 s minus the 20 s receipt reserve.
    expect(timeoutSeconds(provisioningCalls(fake)[1])).toBeLessThanOrEqual(240);
  });

  it.each([
    ["Azure", RUNNER_MIRRORS],
    ["AWS east-2", AWS_MIRRORS],
    ["AWS east-1", EAST_1_MIRRORS],
    ["AWS west-2", WEST_MIRRORS],
  ])(
    "retries once on the official archive after a slow download reaches its deadline (%s)",
    async (_name, mirrors) => {
      const fake = fakeDeps({
        files: { ...runnerFiles, "/etc/apt/apt-mirrors.txt": mirrors },
        processes: [[{ pid: 41, args: "/usr/lib/apt/methods/http" }], []],
        script: {
          dryRun: [missing("libnss3"), missing("libnss3"), missing("libnss3"), satisfied],
          update: [success, success],
          download: [{ exitCode: 124, durationMs: 230_000, tail: "Get:15 ... [8998 kB]" }, success],
          aptConfig: [effectiveRoute],
          install: [success],
          browsers: [success],
          launch: [success],
        },
      });
      const { receipt, exitCode } = await provision(options(), fake.deps);
      expect(exitCode).toBe(0);
      expect(kinds(fake)).toEqual([
        "dryRun",
        "update",
        "dryRun",
        "download",
        "aptConfig",
        "update",
        "dryRun",
        "download",
        "install",
        "dryRun",
        "browsers",
        "launch",
      ]);
      const firstDownloadEnd = provisioningCalls(fake)[3].at + 230_000;
      expect(provisioningCalls(fake)[4].at).toBeGreaterThan(firstDownloadEnd);
      expect(provisioningCalls(fake)[4].spec.args).toContain(`APT_CONFIG=${ROUTE_DIR}/apt.conf`);
      const aptConfig = "APT_CONFIG=/tmp/zfb-apt-route-test/apt.conf";
      for (const call of provisioningCalls(fake).slice(5, 10)) {
        if (call.kind === "dryRun")
          expect(call.spec.env.APT_CONFIG).toBe("/tmp/zfb-apt-route-test/apt.conf");
        else expect(call.spec.args).toContain(aptConfig);
      }
      expect(provisioningCalls(fake)[0].spec.env.APT_CONFIG).toBeUndefined();
      const rewritten = fake.written.get("/tmp/zfb-apt-route-test/sources.list.d/ubuntu.sources");
      expect(rewritten).toContain("URIs: https://archive.ubuntu.com/ubuntu/");
      expect(rewritten).not.toContain("ec2.archive");
      expect(rewritten).not.toContain("azure.archive");
      expect(fake.written.has("/tmp/zfb-apt-route-test/sources.list.d/azure-cli.list")).toBe(false);
      expect(fake.written.get("/tmp/zfb-apt-route-test/apt.conf")).toContain(
        'Dir::State::Lists "/tmp/zfb-apt-route-test/lists";',
      );
      expect(receipt.firstTransportFailure).toEqual({
        attempt: 1,
        route: "runner-default",
        error: "package download reached the acquisition deadline",
      });
      const downloads = receipt.phases.filter((phase) => phase.stage === "acquire:download");
      expect(downloads).toMatchObject([
        { attempt: 1, route: "runner-default", exitCode: 124, outputTail: "Get:15 ... [8998 kB]" },
        { attempt: 2, route: "official-archive", exitCode: 0 },
      ]);
      expect(receipt.dependencies.route).toBe("official-archive");
      expect(
        receipt.phases.find(
          (phase) => phase.stage === "acquire:configuration" && phase.attempt === 2,
        ),
      ).toMatchObject({
        exitCode: 0,
        note: "effective",
      });
    },
  );

  it("does not retry when local APT configuration overrides the official route", async () => {
    const fake = fakeDeps({
      files: runnerFiles,
      script: {
        dryRun: [missing("libnss3"), missing("libnss3")],
        update: [success],
        download: [fetchFailure()],
        aptConfig: [
          {
            exitCode: 0,
            stdout: effectiveRoute.stdout.replace(
              `${ROUTE_DIR}/sources.list.d`,
              "/etc/apt/sources.list.d",
            ),
          },
        ],
      },
    });
    const { receipt, exitCode } = await provision(options(), fake.deps);
    expect(exitCode).toBe(1);
    expect(kinds(fake)).toEqual(["dryRun", "update", "dryRun", "download", "aptConfig"]);
    expect(receipt.failedStage).toBe("acquire:configuration");
    expect(receipt.error).toMatch(/ineffective APT configuration overrides/);
    expect(receipt.phases.at(-1)).toMatchObject({
      stage: "acquire:configuration",
      note: "ineffective APT configuration overrides: Dir::Etc::sourceparts/d",
    });
  });

  it("does not retry a download failure that is not a transport failure", async () => {
    const fake = fakeDeps({
      files: runnerFiles,
      script: {
        dryRun: [missing("libnss3"), missing("libnss3")],
        update: [success],
        download: [
          {
            exitCode: 100,
            tail: "E: Unable to correct problems, you have held broken packages.\n",
          },
        ],
      },
    });
    const { receipt, exitCode } = await provision(options(), fake.deps);
    expect(exitCode).toBe(1);
    expect(kinds(fake)).toEqual(["dryRun", "update", "dryRun", "download"]);
    expect(receipt.failedStage).toBe("acquire:download");
    expect(receipt.firstTransportFailure).toBeNull();
  });

  it("treats a resolution timeout as a transport failure", async () => {
    const fake = fakeDeps({
      files: runnerFiles,
      script: {
        dryRun: [missing("libnss3"), { exitCode: null, timedOut: true }, satisfied, satisfied],
        update: [success, success],
        aptConfig: [effectiveRoute],
        browsers: [success],
        launch: [success],
      },
    });
    const { receipt, exitCode } = await provision(options(), fake.deps);
    expect(exitCode).toBe(0);
    expect(receipt.firstTransportFailure.error).toBe(
      "dependency resolution reached the acquisition deadline",
    );
    expect(receipt.dependencies).toMatchObject({ route: "official-archive", packages: [] });
  });

  it("fails after the single fallback is exhausted, without installing", async () => {
    const fake = fakeDeps({
      files: runnerFiles,
      script: {
        dryRun: [missing("libnss3"), missing("libnss3")],
        update: [success, { exitCode: 124, durationMs: 240_000 }],
        download: [fetchFailure()],
        aptConfig: [effectiveRoute],
      },
    });
    const { receipt, exitCode } = await provision(options(), fake.deps);
    expect(exitCode).toBe(1);
    expect(kinds(fake)).toEqual(["dryRun", "update", "dryRun", "download", "aptConfig", "update"]);
    expect(receipt.failedStage).toBe("acquire:metadata");
    expect(receipt.error).toBe(
      "apt-get install --download-only exited 100; retry: apt-get update reached the acquisition deadline",
    );
    expect(receipt.firstTransportFailure.error).toBe("apt-get install --download-only exited 100");
  });

  it("refuses an overlapping retry while acquisition processes survive", async () => {
    const fake = fakeDeps({
      files: runnerFiles,
      processes: [[{ pid: 77, args: "apt-get install -y --download-only libnss3" }]],
      script: {
        dryRun: [missing("libnss3"), missing("libnss3")],
        update: [success],
        download: [{ exitCode: 124, durationMs: 240_000 }],
      },
    });
    const { receipt, exitCode } = await provision(options(), fake.deps);
    expect(exitCode).toBe(1);
    expect(kinds(fake)).toEqual(["dryRun", "update", "dryRun", "download"]);
    expect(receipt.failedStage).toBe("acquire");
    expect(receipt.error).toMatch(/refusing an overlapping retry: 77 apt-get install/);
  });

  it("propagates an installation failure without a transport retry", async () => {
    const fake = fakeDeps({
      files: runnerFiles,
      script: {
        dryRun: [missing("libnss3"), missing("libnss3")],
        update: [success],
        download: [success],
        install: [{ exitCode: 100, tail: "dpkg: error processing" }],
      },
    });
    const { receipt, exitCode } = await provision(options(), fake.deps);
    expect(exitCode).toBe(1);
    expect(kinds(fake)).toEqual(["dryRun", "update", "dryRun", "download", "install"]);
    expect(receipt.failedStage).toBe("install");
    expect(receipt.firstTransportFailure).toBeNull();
  });

  it("fails clearly when resolution after metadata is unrecognised, without a retry", async () => {
    const fake = fakeDeps({
      files: runnerFiles,
      script: {
        dryRun: [
          missing("libnss3"),
          {
            exitCode: 0,
            stdout: "Cannot install dependencies for ubuntu24.04-x64 with Playwright 1.61.0!\n",
          },
        ],
        update: [success],
      },
    });
    const { receipt, exitCode } = await provision(options(), fake.deps);
    expect(exitCode).toBe(1);
    expect(kinds(fake)).toEqual(["dryRun", "update", "dryRun"]);
    expect(receipt.failedStage).toBe("acquire:resolve");
  });

  it("does not report success when the post-install check still finds missing packages", async () => {
    const fake = fakeDeps({
      script: {
        dryRun: [missing("libnss3"), missing("libnss3"), missing("libnss3")],
        update: [success],
        download: [success],
        install: [success],
      },
    });
    const { receipt, exitCode } = await provision(options(), fake.deps);
    expect(exitCode).toBe(1);
    expect(receipt.failedStage).toBe("validate");
    expect(kinds(fake)).not.toContain("browsers");
  });

  it.each([
    ["Ubuntu 24.04", NOBLE, "noble", "ubuntu24.04-x64"],
    ["Ubuntu 26.04", RESOLUTE, "resolute", "ubuntu26.04-x64"],
  ])(
    "recovers a Microsoft-only %s runner and acquires strace and Chromium together",
    async (_name, osRelease, codename, hostPlatform) => {
      const straceMissing = {
        exitCode: 1,
        tail: "dpkg-query: no packages found matching strace",
      };
      const fake = fakeDeps({
        files: {
          "/etc/os-release": osRelease,
          [KEYRING]: "keyring",
          [`${HOST_PARTS}/microsoft.list`]: THIRD_PARTY,
          [`${HOST_PARTS}/ignored.sources.save`]: RUNNER_SOURCES,
        },
        playwright: { hostPlatform },
        script: {
          dryRun: [missing("libnss3"), missing("libnss3"), satisfied],
          straceStatus: [straceMissing, straceMissing, { exitCode: 0, stdout: "installed" }],
          update: [success],
          simulate: [success],
          download: [success],
          install: [success],
          strace: [success],
          browsers: [success],
          launch: [success],
        },
      });
      const { receipt, exitCode } = await provision(options({ withStrace: true }), fake.deps);
      expect(exitCode).toBe(0);
      expect(receipt.dependencies).toMatchObject({
        packages: ["libnss3", "strace"],
        route: "official-archive",
        configuration: {
          status: "ubuntu-sources-absent",
          codename,
          arch: "amd64",
          keyring: KEYRING,
        },
      });
      const source = fake.written.get(`${RUNNER_ROUTE_DIR}/sources.list.d/ubuntu.sources`);
      expect(source).toContain(`Suites: ${codename} ${codename}-updates ${codename}-backports`);
      expect(source).toContain(`Suites: ${codename}-security`);
      expect(
        source.match(/Signed-By: \/usr\/share\/keyrings\/ubuntu-archive-keyring\.gpg/g),
      ).toHaveLength(2);
      expect([...fake.written.keys()].some((file) => file.startsWith("/etc/apt/"))).toBe(false);
      expect(fake.written.has(`${RUNNER_ROUTE_DIR}/sources.list.d/microsoft.list`)).toBe(false);
      expect(receipt.firstTransportFailure).toBeNull();
      expect(receipt.phases.filter((phase) => phase.stage === "acquire:metadata")).toMatchObject([
        { attempt: 1, route: "official-archive", exitCode: 0 },
      ]);
      for (const kind of ["simulate", "download", "install"]) {
        expect(fake.calls.find((call) => call.kind === kind).spec.args).toEqual(
          expect.arrayContaining(["libnss3", "strace", `APT_CONFIG=${RUNNER_ROUTE_DIR}/apt.conf`]),
        );
      }
      expect(kinds(fake)).toEqual([
        "dryRun",
        "straceStatus",
        "update",
        "dryRun",
        "straceStatus",
        "simulate",
        "download",
        "install",
        "dryRun",
        "straceStatus",
        "strace",
        "browsers",
        "launch",
      ]);
    },
  );

  it("does not download or retry after joint Scaffold prerequisites fail to resolve", async () => {
    const absent = { exitCode: 1, tail: "dpkg-query: no packages found matching strace" };
    const fake = fakeDeps({
      script: {
        dryRun: [missing("libnss3"), missing("libnss3")],
        straceStatus: [absent, absent],
        update: [success],
        simulate: [{ exitCode: 100, tail: "E: Unable to locate package strace" }],
      },
    });
    const { exitCode, receipt } = await provision(options({ withStrace: true }), fake.deps);
    expect(exitCode).toBe(1);
    expect(receipt.failedStage).toBe("acquire:resolve");
    expect(receipt.firstTransportFailure).toBeNull();
    expect(receipt.phases.at(-1)).toMatchObject({
      stage: "acquire:prerequisites",
      outputTail: "E: Unable to locate package strace",
    });
    expect(kinds(fake)).toEqual([
      "dryRun",
      "straceStatus",
      "update",
      "dryRun",
      "straceStatus",
      "simulate",
    ]);
  });

  it.each([null, "# no endpoints configured\n"])(
    "diagnoses missing mirror data and preserves valid Ubuntu source fields (%j)",
    async (mirrors) => {
      const fake = fakeDeps({
        files: {
          ...runnerFiles,
          "/etc/apt/apt-mirrors.txt": mirrors,
          [`${HOST_PARTS}/ubuntu.sources`]: RUNNER_SOURCES.replaceAll(
            "Components:",
            "Architectures: amd64\nComponents:",
          ),
        },
        script: {
          dryRun: [missing("libnss3"), missing("libnss3"), satisfied],
          update: [success],
          download: [success],
          install: [success],
          browsers: [success],
          launch: [success],
        },
      });
      const { receipt, exitCode } = await provision(options(), fake.deps);
      expect(exitCode).toBe(0);
      expect(receipt.dependencies.configuration).toMatchObject({
        status: "ubuntu-mirror-data-missing",
        ubuntuStanzas: 2,
      });
      expect(receipt.dependencies.officialRoute.sources["ubuntu.sources"]).toContain(
        "Architectures: amd64\nComponents: main universe restricted multiverse",
      );
      expect(receipt.dependencies.officialRoute.sources["ubuntu.sources"]).not.toContain(
        "mirror+file",
      );
    },
  );

  it("uses the effective source locations and pins the archive signer on a legacy default route", async () => {
    const sourcesList = "/etc/apt/effective.list";
    const sourceParts = "/etc/apt/effective.d";
    const fake = fakeDeps({
      files: {
        ...runnerFiles,
        [sourcesList]:
          "deb [arch=amd64] http://us-west-2.ec2.archive.ubuntu.com/ubuntu noble main universe\n",
        [`${sourceParts}/vendor.list`]: "deb https://vendor.example/ stable/\n",
      },
      script: {
        runnerConfig: [aptShell({ sourcesList, sourceParts, lists: "/var/lib/apt/lists" })],
        dryRun: [missing("libnss3"), satisfied, satisfied],
        update: [success],
        browsers: [success],
        launch: [success],
      },
    });
    const result = await provision(options(), fake.deps);
    expect(result.exitCode).toBe(0);
    expect(result.receipt.dependencies.configuration).toMatchObject({
      sourcesList,
      sourceParts,
      status: "ubuntu-sources-enabled",
      ubuntuStanzas: 1,
    });
    expect(fake.written.get(`${RUNNER_ROUTE_DIR}/sources.list`)).toBe(
      `deb [arch=amd64 signed-by=${KEYRING}] http://us-west-2.ec2.archive.ubuntu.com/ubuntu noble main universe\n`,
    );
    expect(fake.written.has(`${RUNNER_ROUTE_DIR}/sources.list.d/vendor.list`)).toBe(false);
  });

  it("reads and retains the Deb822 syntax of an effective main source with parts disabled", async () => {
    const sourcesList = "/etc/apt/main.sources";
    const sourceParts = "/dev/null";
    const fake = fakeDeps({
      files: { ...runnerFiles, [sourcesList]: RUNNER_SOURCES },
      script: {
        runnerConfig: [aptShell({ sourcesList, sourceParts, lists: "/var/lib/apt/lists" })],
        dryRun: [missing("libnss3"), satisfied, satisfied],
        update: [success],
        browsers: [success],
        launch: [success],
      },
    });
    const { exitCode, receipt } = await provision(options(), fake.deps);
    expect(exitCode).toBe(0);
    expect(receipt.dependencies.configuration).toMatchObject({
      sourcesList,
      sourceParts,
      status: "ubuntu-sources-enabled",
      ubuntuStanzas: 2,
    });
    expect(fake.written.get(`${RUNNER_ROUTE_DIR}/main.sources`)).toBe(RUNNER_SOURCES);
    expect(fake.written.get(`${RUNNER_ROUTE_DIR}/apt.conf`)).toContain(
      `Dir::Etc::SourceList "${RUNNER_ROUTE_DIR}/main.sources";`,
    );
  });

  it.each([
    ["missing keyring", { [KEYRING]: null }, /missing or unreadable Ubuntu archive keyring/],
    [
      "unsupported release",
      { "/etc/os-release": NOBLE.replace("24.04", "25.10") },
      /unsupported or inconsistent Ubuntu release/,
    ],
    [
      "mismatched codename",
      { "/etc/os-release": NOBLE.replace("noble", "resolute") },
      /unsupported or inconsistent Ubuntu release/,
    ],
    [
      "unexpected suite",
      { [`${HOST_PARTS}/ubuntu.sources`]: RUNNER_SOURCES.replaceAll("noble", "resolute") },
      /source suite does not match noble/,
    ],
    [
      "mixed URI stanza",
      {
        [`${HOST_PARTS}/ubuntu.sources`]: RUNNER_SOURCES.replace(
          "apt-mirrors.txt",
          "apt-mirrors.txt https://example.net/ubuntu/",
        ),
      },
      /mixes official and other URIs/,
    ],
    [
      "unsafe mirror list",
      { "/etc/apt/apt-mirrors.txt": WEST_MIRRORS.replace("ubuntu.com", "ubuntu.com.example.net") },
      /names a non-official mirror/,
    ],
    [
      "an unrecognized Ubuntu archive host",
      {
        [`${HOST_PARTS}/ubuntu.sources`]: RUNNER_SOURCES.replaceAll(
          "mirror+file:/etc/apt/apt-mirrors.txt",
          "http://unrelated.example/ubuntu/",
        ),
      },
      /unsupported Ubuntu archive URI/,
    ],
    [
      "an unrecognized mirror method configuration",
      {
        [`${HOST_PARTS}/ubuntu.sources`]: RUNNER_SOURCES.replaceAll(
          "mirror+file:/etc/apt/apt-mirrors.txt",
          "mirror+file:/etc/apt/custom.txt",
        ),
      },
      /unsupported Ubuntu archive URI/,
    ],
    [
      "invalid mirror attributes",
      { "/etc/apt/apt-mirrors.txt": WEST_MIRRORS.replace("priority:1", "garbage") },
      /malformed mirror attributes/,
    ],
    [
      "unsafe direct URI",
      {
        [`${HOST_PARTS}/ubuntu.sources`]: RUNNER_SOURCES.replace(
          "mirror+file:/etc/apt/apt-mirrors.txt",
          "http://user@us-west-2.ec2.archive.ubuntu.com:8080/ubuntu/",
        ),
      },
      /unsupported Ubuntu archive URI/,
    ],
    [
      "duplicate source field",
      {
        [`${HOST_PARTS}/ubuntu.sources`]: RUNNER_SOURCES.replace(
          "Types: deb",
          "Types: deb\nTypes: deb-src",
        ),
      },
      /malformed or duplicate Deb822 field/,
    ],
    [
      "disabled authentication",
      {
        [`${HOST_PARTS}/ubuntu.sources`]: RUNNER_SOURCES.replace(
          "Types: deb",
          "Types: deb\nTrusted: yes",
        ),
      },
      /disables authentication/,
    ],
  ])("fails configuration before network acquisition with %s", async (_name, files, diagnostic) => {
    const fake = fakeDeps({
      files: { ...runnerFiles, ...files },
      script: { dryRun: [missing("libnss3")] },
    });
    const { receipt, exitCode } = await provision(options(), fake.deps);
    expect(exitCode).toBe(1);
    expect(receipt.failedStage).toBe("acquire:configuration");
    expect(receipt.error).toMatch(diagnostic);
    expect(kinds(fake)).toEqual(["dryRun"]);
  });

  it.each([
    [
      "a foreign APT architecture",
      systemConfig.stdout.replace("architecture='amd64'", "architecture='arm64'"),
      /unsupported effective APT architecture: arm64/,
    ],
    [
      "global trust override",
      systemConfig.stdout.replace("insecure='0'", "insecure='true'"),
      /unsafe effective APT options: Acquire::AllowInsecureRepositories/,
    ],
    [
      "binary-specific lists override",
      `${systemConfig.stdout}aptGet_lists='/unexpected/lists'\n`,
      /unsupported effective APT override: Binary::apt-get::Dir::State::lists/,
    ],
  ])("rejects %s in effective config", async (_name, stdout, diagnostic) => {
    const fake = fakeDeps({
      script: { dryRun: [missing("libnss3")], runnerConfig: [{ exitCode: 0, stdout }] },
    });
    const { receipt, exitCode } = await provision(options(), fake.deps);
    expect(exitCode).toBe(1);
    expect(receipt.failedStage).toBe("acquire:configuration");
    expect(receipt.error).toMatch(diagnostic);
    expect(kinds(fake)).toEqual(["dryRun"]);
  });

  it("classifies zero-exit partial metadata before resolving on the official retry", async () => {
    const output =
      "W: Failed to fetch https://mirror.example.invalid/ubuntu/dists/noble/InRelease  Connection timed out\nW: Some index files failed to download.";
    const fake = fakeDeps({
      script: {
        dryRun: [missing("libnss3"), satisfied, satisfied],
        update: [{ exitCode: 0, tail: output }, success],
        browsers: [success],
        launch: [success],
      },
    });
    const { exitCode, receipt } = await provision(options(), fake.deps);
    expect(exitCode).toBe(0);
    expect(kinds(fake)).toEqual([
      "dryRun",
      "update",
      "aptConfig",
      "update",
      "dryRun",
      "dryRun",
      "browsers",
      "launch",
    ]);
    expect(
      fake.calls
        .filter((call) => call.kind === "update")
        .every((call) => call.spec.args.includes("--error-on=any")),
    ).toBe(true);
    expect(receipt.firstTransportFailure.error).toMatch(/incomplete APT index acquisition/);
    expect(receipt.phases.filter((phase) => phase.stage === "acquire:metadata")).toMatchObject([
      { attempt: 1, route: "runner-default", exitCode: 0, failed: true, outputTail: output },
      { attempt: 2, route: "official-archive", exitCode: 0 },
    ]);
  });

  it("rejects a zero-exit update that produced no native base-suite Packages index", async () => {
    const fake = fakeDeps({
      script: {
        dryRun: [missing("libnss3")],
        update: [{ exitCode: 0, noIndex: true, stdout: "APT::Get::Print-URIs was enabled" }],
      },
    });
    const { exitCode, receipt } = await provision(options(), fake.deps);
    expect(exitCode).toBe(1);
    expect(receipt.failedStage).toBe("acquire:metadata");
    expect(receipt.firstTransportFailure).toBeNull();
    expect(receipt.error).toMatch(/without a native Packages index for noble\/amd64/);
    expect(receipt.phases.at(-1)).toMatchObject({
      stage: "acquire:metadata",
      exitCode: 0,
      failed: true,
      outputTail: "APT::Get::Print-URIs was enabled",
    });
    expect(kinds(fake)).toEqual(["dryRun", "update"]);
  });

  it("accepts the native Resolute amd64v3 Packages index for an amd64 runner", async () => {
    const fake = fakeDeps({
      files: {
        ...runnerFiles,
        "/etc/os-release": RESOLUTE,
        [`${HOST_PARTS}/ubuntu.sources`]: RUNNER_SOURCES.replaceAll("noble", "resolute"),
      },
      playwright: { hostPlatform: "ubuntu26.04-x64" },
      script: {
        dryRun: [missing("libnss3"), satisfied, satisfied],
        update: [{ ...success, indexArchitecture: "amd64v3" }],
        browsers: [success],
        launch: [success],
      },
    });
    const { exitCode, receipt } = await provision(options(), fake.deps);
    expect(exitCode).toBe(0);
    expect(receipt.dependencies.route).toBe("runner-default");
    expect(receipt.phases.find((phase) => phase.stage === "acquire:metadata")).toMatchObject({
      attempt: 1,
      exitCode: 0,
    });
  });

  it("stops at failed official metadata instead of treating it as unresolved dependencies", async () => {
    const fake = fakeDeps({
      files: { ...runnerFiles, "/etc/apt/apt-mirrors.txt": null },
      script: {
        dryRun: [missing("libnss3")],
        update: [{ exitCode: 100, tail: "E: The repository is not signed." }],
      },
    });
    const { exitCode, receipt } = await provision(options(), fake.deps);
    expect(exitCode).toBe(1);
    expect(receipt.failedStage).toBe("acquire:metadata");
    expect(receipt.firstTransportFailure).toBeNull();
    expect(kinds(fake)).toEqual(["dryRun", "update"]);
  });

  it("requires the installed strace binary before installing the browser", async () => {
    const fake = fakeDeps({
      script: {
        dryRun: [satisfied],
        straceStatus: [{ exitCode: 0, stdout: "installed" }],
        strace: [{ exitCode: 127, tail: "not executable" }],
      },
    });
    const { exitCode, receipt } = await provision(options({ withStrace: true }), fake.deps);
    expect(exitCode).toBe(1);
    expect(receipt.failedStage).toBe("validate:strace");
    expect(kinds(fake)).toEqual(["dryRun", "straceStatus", "strace"]);
  });

  it.each([
    ["a version that differs from the lockfile", { coreVersion: "1.62.0" }],
    ["two locked versions", { lockVersions: ["1.61.0", "1.60.0"] }],
    ["an unsupported platform", { officiallySupported: false, hostPlatform: "ubuntu24.04-x64" }],
    ["a non-Ubuntu platform", { hostPlatform: "debian12-x64" }],
  ])("refuses %s before touching APT", async (_name, playwright) => {
    const fake = fakeDeps({ playwright });
    const { receipt, exitCode } = await provision(options(), fake.deps);
    expect(exitCode).toBe(1);
    expect(receipt.failedStage).toBe("identity");
    expect(fake.calls).toEqual([]);
  });

  it("fails on a browser download failure or a missing executable", async () => {
    const failedDownload = fakeDeps({
      script: { dryRun: [satisfied], browsers: [{ exitCode: 1 }] },
    });
    expect((await provision(options(), failedDownload.deps)).receipt.failedStage).toBe("browsers");

    const absent = fakeDeps({
      script: { dryRun: [satisfied], browsers: [success] },
      existing: (file) => file !== "/browsers/chromium",
    });
    const { receipt, exitCode } = await provision(options(), absent.deps);
    expect(exitCode).toBe(1);
    expect(receipt.failedStage).toBe("verify");
    expect(kinds(absent)).not.toContain("launch");
  });

  it("fails when a browser cannot launch", async () => {
    const fake = fakeDeps({
      script: { dryRun: [satisfied], browsers: [success], launch: [{ exitCode: 1 }] },
    });
    const { receipt, exitCode } = await provision(options(), fake.deps);
    expect(exitCode).toBe(1);
    expect(receipt.failedStage).toBe("launch");
  });

  it("records source, runner and Playwright identity in the receipt", async () => {
    const fake = fakeDeps({
      script: { dryRun: [satisfied], browsers: [success], launch: [success] },
    });
    const { receipt } = await provision(options(), fake.deps);
    expect(receipt).toMatchObject({
      schema: "zfb-playwright-linux-provisioning/v1",
      engines: ["chromium"],
      source: { githubSha: "a".repeat(40), checkoutHead: "a".repeat(40) },
      runner: { imageOs: "ubuntu24", imageVersion: "20261101.360.1" },
      playwright: { version: LOCKED, hostPlatform: "ubuntu24.04-x64" },
      limits: { acquireTimeoutMs: 240_000, maxAcquisitionAttempts: 2 },
    });
  });
});

// ── /proc state observation (test support) ────────────────────────────────

// Only these mean "no longer runs": gone (no /proc entry), zombie, dead.
// Every other state, including R/S/D/T, is live and fails the wait.
const TERMINAL_STATES = new Set(["gone", "Z", "X"]);

// Reads the state letter from /proc/<pid>/stat in one read (no exists-then-read
// TOCTOU). Only ENOENT/ESRCH mean the process is gone; any other error, or
// content that is not a stat line for this pid, throws. It never signals.
function readProcState(pid, readFile = readFileSync) {
  let text;
  try {
    text = readFile(`/proc/${pid}/stat`, "utf8");
  } catch (error) {
    if (error?.code === "ENOENT" || error?.code === "ESRCH") return "gone";
    throw error;
  }
  // comm may itself contain ") ", so the greedy match anchors on the last one.
  const match = /^(\d+) \(.*\) ([A-Za-z]) /s.exec(text);
  if (!match || Number(match[1]) !== pid)
    throw new Error(`malformed /proc/${pid}/stat: ${JSON.stringify(text.slice(0, 200))}`);
  return match[2];
}

// Bounded condition wait for a terminal state. It proves the process reached
// gone/Z/X within deadlineMs after the call, not that it was already terminal
// when the caller started waiting.
async function waitForTerminalState(
  pid,
  {
    deadlineMs,
    intervalMs = 5,
    read = readProcState,
    now = () => performance.now(),
    sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms)),
  },
) {
  const started = now();
  let state = "unread";
  for (;;) {
    try {
      state = read(pid);
    } catch (error) {
      throw new Error(
        `pid ${pid}: /proc read failed after ${(now() - started).toFixed(1)} ms (last state ${state}): ${error.message}`,
        { cause: error },
      );
    }
    const elapsedMs = now() - started;
    if (TERMINAL_STATES.has(state)) return { state, elapsedMs };
    if (elapsedMs >= deadlineMs)
      throw new Error(
        `pid ${pid} still in state ${state} after ${elapsedMs.toFixed(1)} ms (deadline ${deadlineMs} ms)`,
      );
    await sleep(intervalMs);
  }
}

// The observation deadline sits inside the existing liveness envelope: a run
// settles in under 10 s (the durationMs bound below) and the scripts-subprocess
// project guard is 90 s, so settle + 2 s observation fails with the pid and
// state named here, not as a bare project timeout. The exit tail after the pipes
// close measured <= 8.8 ms even with ~19k fds widening it (receipt:
// https://github.com/Takazudo/zudo-front-builder/issues/4614#issuecomment-6705926701),
// so 2 s is a hang guard, not a budget.
const OBSERVE_DEADLINE_MS = 2_000;

const errno = (code) => Object.assign(new Error(code), { code });
const fakeClock = () => {
  let t = 0;
  return { now: () => t, sleep: async (ms) => void (t += ms) };
};
const statLine = (pid, comm, state) => `${pid} (${comm}) ${state} 1 ${pid} ${pid} 0 -1\n`;

describeLinux("/proc state observer", () => {
  it("accepts a transient live state that becomes terminal within the deadline", async () => {
    const states = ["R", "R", "Z"];
    const result = await waitForTerminalState(42, {
      deadlineMs: 100,
      read: () => states.shift(),
      ...fakeClock(),
    });
    expect(result).toEqual({ state: "Z", elapsedMs: 10 });
  });

  it.each(["R", "S", "D", "T"])(
    "fails a process that stays in %s, naming pid, state and time",
    async (live) => {
      await expect(
        waitForTerminalState(42, { deadlineMs: 50, read: () => live, ...fakeClock() }),
      ).rejects.toThrow(`pid 42 still in state ${live} after 50.0 ms (deadline 50 ms)`);
    },
  );

  it("counts a process that disappears during the read as gone", async () => {
    const reads = [
      () => statLine(42, "sleep", "R"),
      () => {
        throw errno("ESRCH");
      },
    ];
    const read = (pid) => readProcState(pid, () => reads.shift()());
    const result = await waitForTerminalState(42, { deadlineMs: 100, read, ...fakeClock() });
    expect(result.state).toBe("gone");
    expect(
      readProcState(42, () => {
        throw errno("ENOENT");
      }),
    ).toBe("gone");
  });

  it("fails on an unexpected read error instead of treating it as gone", async () => {
    const read = (pid) =>
      readProcState(pid, () => {
        throw errno("EACCES");
      });
    await expect(
      waitForTerminalState(42, { deadlineMs: 100, read, ...fakeClock() }),
    ).rejects.toThrow("pid 42: /proc read failed after 0.0 ms (last state unread): EACCES");
  });

  it("fails on malformed or mismatched stat content", () => {
    expect(() => readProcState(42, () => "")).toThrow("malformed /proc/42/stat");
    expect(() => readProcState(42, () => "42 sleep R 1\n")).toThrow("malformed /proc/42/stat");
    expect(() => readProcState(42, () => statLine(43, "sleep", "Z"))).toThrow(
      "malformed /proc/42/stat",
    );
  });

  it("parses the state after a comm that contains ') '", () => {
    expect(readProcState(42, () => statLine(42, "a) S (b", "Z"))).toBe("Z");
  });
});

// ── bounded subprocess ────────────────────────────────────────────────────

const onLinux = process.platform === "linux";

describeLinux("bounded subprocess", () => {
  const directories = [];
  afterEach(() => {
    for (const directory of directories.splice(0))
      rmSync(directory, { recursive: true, force: true });
  });
  const scratch = () => {
    const directory = mkdtempSync(join(tmpdir(), "bounded-run-"));
    directories.push(directory);
    return directory;
  };
  const writeScript = (name, body) => {
    const file = join(scratch(), name);
    writeFileSync(file, body, { mode: 0o755 });
    return file;
  };
  const slowGroup = () => writeScript("slow.sh", '#!/bin/sh\nsleep 60 &\necho "child $!"\nwait\n');

  it("reads the support flag from the installed Playwright bundle", async () => {
    const receiptDir = scratch();
    const result = await runBounded({
      command: process.execPath,
      args: [
        "scripts/install-playwright-linux.mjs",
        "--label",
        "native-identity",
        "--engines",
        "chromium",
        "--acquire-timeout",
        "5",
        "--browser-timeout",
        "5",
        "--total-timeout",
        "30",
        "--receipt-dir",
        receiptDir,
      ],
      // Playwright marks explicitly overridden host platforms unsupported.
      env: { ...process.env, PLAYWRIGHT_HOST_PLATFORM_OVERRIDE: "ubuntu24.04-x64" },
      timeoutMs: 5_000,
      echo: false,
    });
    expect(result.exitCode).toBe(1);
    const receipt = JSON.parse(readFileSync(join(receiptDir, "native-identity.json"), "utf8"));
    expect(receipt.failedStage).toBe("identity");
    expect(receipt.playwright).toMatchObject({
      hostPlatform: "ubuntu24.04-x64",
      officiallySupported: false,
    });
    expect(receipt.phases).toEqual([]);
  });

  it("times out a slow process group and settles within the liveness bound", async () => {
    const result = await runBounded({
      command: slowGroup(),
      timeoutMs: 300,
      killGraceMs: 200,
      echo: false,
    });
    expect(result.timedOut).toBe(true);
    // Settling waits for every holder of the output pipes, so a surviving
    // grandchild would hold this open for its full 60 seconds.
    expect(result.durationMs).toBeLessThan(10_000);
  });

  it("settles once a SIGTERMed group empties instead of waiting out the grace", async () => {
    const timeoutMs = 300;
    const killGraceMs = 10_000;
    const result = await runBounded({ command: slowGroup(), timeoutMs, killGraceMs, echo: false });
    expect(result.timedOut).toBe(true);
    // The orphaned grandchild dies of SIGTERM at once but stays a group member
    // until its reaper collects the zombie (measured ~1.7 s on a host whose init
    // reaps on a ~2 s cycle); waiting for the SIGKILL timer would take 10.3 s.
    expect(result.durationMs).toBeLessThan(timeoutMs + killGraceMs - 5_000);
  });

  it("reports a missing command as a failure, never a success", async () => {
    const result = await runBounded({
      command: "/nonexistent/apt-get",
      timeoutMs: 1000,
      echo: false,
    });
    expect(result.exitCode).not.toBe(0);
  });

  // Only these read /proc. On Linux an unusable /proc fails the first case
  // instead of skipping, and absence of /proc never counts as exit proof.
  describe.skipIf(!onLinux)("on Linux /proc", () => {
    // Fixture-owned cleanup: runs after the assertions have decided the
    // outcome, only signals a pid that still runs `sleep`, and asserts nothing.
    const leftovers = [];
    afterEach(() => {
      for (const pid of leftovers.splice(0)) {
        try {
          const state = readProcState(pid);
          if (
            !TERMINAL_STATES.has(state) &&
            readFileSync(`/proc/${pid}/comm`, "utf8").trim() === "sleep"
          )
            process.kill(pid, "SIGKILL");
        } catch {
          // already gone
        }
      }
    });

    it("is usable: this process reads as live", () => {
      expect(["R", "S"]).toContain(readProcState(process.pid));
    });

    it("rejects a deliberately live process (negative control)", async () => {
      const live = spawn("sleep", ["60"], { stdio: "ignore" });
      leftovers.push(live.pid);
      try {
        await expect(waitForTerminalState(live.pid, { deadlineMs: 200 })).rejects.toThrow(
          new RegExp(
            `^pid ${live.pid} still in state [RS] after \\d+\\.\\d ms \\(deadline 200 ms\\)$`,
          ),
        );
      } finally {
        live.kill("SIGKILL");
      }
    });

    it("after the deadline, the grandchild reaches a terminal state within the observation bound", async () => {
      const result = await runBounded({
        command: slowGroup(),
        timeoutMs: 300,
        killGraceMs: 200,
        echo: false,
      });
      expect(result.timedOut).toBe(true);
      expect(result.durationMs).toBeLessThan(10_000);
      const childPid = Number(result.stdout.match(/child (\d+)/)[1]);
      leftovers.push(childPid);
      // #4614: a task releases its pipes in do_exit before it is a zombie, so
      // one read straight after settling can still see R. This bounded wait
      // proves the grandchild stopped running within the observation bound
      // after settlement; it does not prove it was already terminal at the
      // moment the promise settled.
      const { state } = await waitForTerminalState(childPid, { deadlineMs: OBSERVE_DEADLINE_MS });
      expect([...TERMINAL_STATES]).toContain(state);
    });

    it("still SIGKILLs a TERM-resistant descendant that released the output pipes", async () => {
      const directory = scratch();
      const ready = join(directory, "ready");
      // The descendant ignores SIGTERM, then records its pid (readiness) and
      // swaps its stdout/stderr away from runBounded's pipes. Once the shell
      // dies of SIGTERM nothing holds the pipes, so `close` fires while the
      // descendant still runs in the group.
      const script = writeScript(
        "resist.sh",
        `#!/bin/sh\nsh -c 'trap "" TERM; echo $$ > "${ready}.tmp"; mv "${ready}.tmp" "${ready}"; exec sleep 60 >/dev/null 2>&1' &\nwait\n`,
      );
      const timeoutMs = 1_000;
      const killGraceMs = 300;
      const started = performance.now();
      const pending = runBounded({ command: script, timeoutMs, killGraceMs, echo: false });
      let readyAt = null;
      while (readyAt === null && performance.now() - started < timeoutMs) {
        if (existsSync(ready)) readyAt = performance.now() - started;
        else await new Promise((resolve) => setTimeout(resolve, 5));
      }
      const result = await pending;
      // Readiness (trap installed) had to be seen before the SIGTERM deadline.
      expect(readyAt, `descendant not ready within ${timeoutMs} ms`).not.toBeNull();
      const pid = Number(readFileSync(ready, "utf8"));
      leftovers.push(pid);
      expect(result.timedOut).toBe(true);
      // Settlement waited for the grace period instead of cancelling SIGKILL.
      // -1: a Node timer can fire 1 ms early as measured by Date.now().
      expect(result.durationMs).toBeGreaterThanOrEqual(timeoutMs + killGraceMs - 1);
      expect(result.durationMs).toBeLessThan(10_000);
      // sleep 60 ignoring SIGTERM can only have stopped by the SIGKILL.
      const { state } = await waitForTerminalState(pid, { deadlineMs: OBSERVE_DEADLINE_MS });
      expect([...TERMINAL_STATES]).toContain(state);
    });
  });
});
