import { spawnSync } from "node:child_process";
import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { bashPath, prependPath } from "../win32-cli.mjs";
import { afterEach, beforeAll, describe, expect, it } from "vite-plus/test";

const script = resolve("scripts/smoke-clean-room.sh");
const ghPreload = pathToFileURL(resolve("scripts/__tests__/helpers/smoke-gh-preload.mjs")).href;
const platforms = [
  "@takazudo/zfb-darwin-arm64",
  "@takazudo/zfb-darwin-x64",
  "@takazudo/zfb-linux-arm64-gnu",
  "@takazudo/zfb-linux-x64-gnu",
  "@takazudo/zfb-win32-x64-msvc",
];
const fixtures = [];

function scenario({
  responses = ["2.20.3"],
  metadataResponses = [],
  curlResponses = [],
  expected = "",
  installed = "2.20.3",
  runtime = installed,
  cli = installed,
  deadlineSeconds = "900",
  versionAdvanceSeconds = "0",
  metadataAdvanceSeconds = "0",
  curlAdvanceSeconds = "0",
  suspended = false,
  sourceCommit = "",
  sourceVersion = "2.20.3",
  policyFailure = false,
  malformedPolicy = false,
  missingPackage = "",
} = {}) {
  const dir = mkdtempSync(join(tmpdir(), "zfb-smoke-identity-"));
  fixtures.push(dir);
  const bin = join(dir, "bin");
  mkdirSync(bin);
  const stubLogic = `set -euo pipefail
if [[ "$name" != now ]]; then printf '%s %s\\n' "$name" "$*" >> "$STUB_LOG"; fi
pick_response() {
  local script="$1" count="$2" fallback="$3"
  if [[ -z "$script" ]]; then printf '%s' "$fallback"; return; fi
  IFS=',' read -ra values <<< "$script"
  local index=$((count - 1))
  if (( index >= \${#values[@]} )); then index=$((\${#values[@]} - 1)); fi
  printf '%s' "\${values[$index]}"
}
advance_clock() {
  local seconds="$1" current
  if (( seconds > 0 )); then
    current=$(<"$STUB_CLOCK")
    echo $((current + seconds)) > "$STUB_CLOCK"
  fi
}
case "$name" in
  gh)
    case "$2" in
      */commits/*) printf '{"sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}\\n' ;;
      */contents/packages/zfb/package.json*) printf '{"encoding":"base64","content":"%s"}\\n' "$STUB_SDK_MANIFEST" ;;
      */git/trees/*)
        if [[ "$STUB_POLICY_FAILURE" == true ]]; then exit 1; fi
        if [[ "$STUB_SUSPENDED" == true ]]; then
          printf '{"tree":[{"path":"packages/zfb-slugify/package.json","type":"blob"},{"path":"release/npm-publication-policy.json","type":"blob","mode":"100644","sha":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}]}\\n'
        else
          printf '{"tree":[{"path":"packages/zfb-slugify/package.json","type":"blob"}]}\\n'
        fi ;;
      */git/blobs/*) printf '{"encoding":"base64","content":"%s"}\\n' "$STUB_POLICY_BLOB" ;;
      *) exit 1 ;;
    esac
    ;;
  npm)
    if [[ "$1" == view && "$3" == version ]]; then
      count=$(<"$STUB_COUNT")
      count=$((count + 1))
      echo "$count" > "$STUB_COUNT"
      response=$(pick_response "$STUB_RESPONSES" "$count" "2.20.3")
      advance_clock "$STUB_VERSION_ADVANCE_SECONDS"
      case "$response" in
        ERROR) exit 1 ;;
        ERROR_VERSION) printf '2.20.3\\n'; exit 1 ;;
        EMPTY) exit 0 ;;
        *) printf '%s\\n' "$response" ;;
      esac
    elif [[ "$1" == view && "$3" == dist.tarball ]]; then
      if [[ -n "$STUB_MISSING_PACKAGE" && "$2" == "$STUB_MISSING_PACKAGE@"* ]]; then exit 1; fi
      count=$(<"$STUB_METADATA_COUNT")
      count=$((count + 1))
      echo "$count" > "$STUB_METADATA_COUNT"
      response=$(pick_response "$STUB_METADATA_RESPONSES" "$count" "OK")
      advance_clock "$STUB_METADATA_ADVANCE_SECONDS"
      case "$response" in
        ERROR) exit 1 ;;
        EMPTY) exit 0 ;;
        OK) printf 'https://registry.test/tarball/%s.tgz\\n' "$count" ;;
        *) printf '%s\\n' "$response" ;;
      esac
    fi
    ;;
  curl)
    count=$(<"$STUB_CURL_COUNT")
    count=$((count + 1))
    echo "$count" > "$STUB_CURL_COUNT"
    response=$(pick_response "$STUB_CURL_RESPONSES" "$count" "0:206")
    advance_clock "$STUB_CURL_ADVANCE_SECONDS"
    exit_code=\${response%%:*}
    http_code=\${response#*:}
    printf '%s' "$http_code"
    printf 'curl-result %s %s\\n' "$exit_code" "$http_code" >> "$STUB_LOG"
    exit "$exit_code"
    ;;
  now) printf '%s\\n' "$(<"$STUB_CLOCK")" ;;
  npx) mkdir -p smoke-site ;;
  pnpm)
    if [[ "$1" == install ]]; then
      for pkg in zfb zfb-runtime; do
        mkdir -p "node_modules/@takazudo/$pkg"
        version="$STUB_INSTALLED"
        if [[ "$pkg" == zfb-runtime ]]; then version="$STUB_RUNTIME"; fi
        printf '{"version":"%s"}\\n' "$version" > "node_modules/@takazudo/$pkg/package.json"
      done
    elif [[ "$1" == exec ]]; then
      printf 'zfb %s\\n' "$STUB_CLI"
    elif [[ "$1" == build ]]; then
      mkdir -p dist
      printf 'basic-blog Hello, zfb\\n' > dist/index.html
    fi
    ;;
  sleep)
    current=$(<"$STUB_CLOCK")
    echo $((current + $1)) > "$STUB_CLOCK"
    ;;
esac
`;
  const stub = `#!/bin/bash
name=\${0##*/}
name=\${name##*\\\\}
${stubLogic}`;
  if (process.platform !== "win32") {
    for (const name of ["npm", "curl", "now", "npx", "pnpm", "sleep", "gh"]) {
      writeFileSync(join(bin, name), stub, { mode: 0o755 });
    }
  }
  // Resolve node directly: version-manager shims (nodenv/asdf) re-enter bash and cost seconds per call on macOS.
  writeFileSync(join(bin, "node"), `#!/bin/sh\nexec "${process.execPath}" "$@"\n`, { mode: 0o755 });
  const log = join(dir, "log");
  const count = join(dir, "count");
  const metadataCount = join(dir, "metadata-count");
  const curlCount = join(dir, "curl-count");
  const clock = join(dir, "clock");
  writeFileSync(log, "");
  writeFileSync(count, "0\n");
  writeFileSync(metadataCount, "0\n");
  writeFileSync(curlCount, "0\n");
  writeFileSync(clock, "1000\n");
  const encodeResponses = (items) => items.map((item) => (item === "" ? "EMPTY" : item)).join(",");
  const stubNames = ["npm", "curl", "now", "npx", "pnpm", "sleep", "gh"];
  // Git Bash prepends /usr/bin and /ucrt64/bin, so PATH stubs named sleep/curl
  // never win. Exported functions override those lookups. Subshells are avoided:
  // Windows bash fork emulation made each stubbed now/npm/curl call cost tens of
  // milliseconds and pushed the loaded 5s suite over the hang guard.
  // Command substitutions in the smoke script (`$(npm view)`, `$(curl)`,
  // `$(now)`) already run each stub in a subshell, so counters must stay on
  // disk. Use `read` rather than `$(<file)` so those subshells do not fork
  // again for every counter and clock lookup.
  const stubLogicFn = stubLogic
    .replace("set -euo pipefail\n", "")
    .replaceAll(/\bexit\b/g, "return")
    .replace('count=$(<"$STUB_COUNT")', 'read -r count < "$STUB_COUNT"')
    .replace('count=$(<"$STUB_METADATA_COUNT")', 'read -r count < "$STUB_METADATA_COUNT"')
    .replace('count=$(<"$STUB_CURL_COUNT")', 'read -r count < "$STUB_CURL_COUNT"')
    .replaceAll('current=$(<"$STUB_CLOCK")', 'read -r current < "$STUB_CLOCK"')
    .replace(
      'now) printf \'%s\\n\' "$(<"$STUB_CLOCK")" ;;',
      'now) read -r current < "$STUB_CLOCK"; printf \'%s\\n\' "$current" ;;',
    );
  const windowsFns =
    process.platform === "win32"
      ? [
          `zfb_smoke_stub() { local name=$1; shift; ${stubLogicFn}\n}`,
          ...stubNames.map((name) => `${name}() { zfb_smoke_stub ${name} "$@"; }`),
          `node() { "${bashPath(process.execPath)}" "$@"; }`,
          `export -f zfb_smoke_stub ${stubNames.join(" ")} node`,
          'exec bash "$@"',
        ].join("\n")
      : null;
  const result = spawnSync("bash", windowsFns ? ["-c", windowsFns, "bash", script] : [script], {
    cwd: dir,
    encoding: "utf8",
    env: {
      ...process.env,
      PATH: prependPath(bin),
      TMPDIR: bashPath(dir),
      DIST_TAG: "latest",
      EXPECTED_VERSION: expected,
      SMOKE_PROPAGATION_DEADLINE_SECONDS: deadlineSeconds,
      SMOKE_NOW_CMD: process.platform === "win32" ? "now" : bashPath(join(bin, "now")),
      ZFB_RELEASE_SOURCE_COMMIT: sourceCommit,
      STUB_SUSPENDED: String(suspended),
      STUB_POLICY_FAILURE: String(policyFailure),
      STUB_MISSING_PACKAGE: missingPackage,
      STUB_SDK_MANIFEST: Buffer.from(JSON.stringify({ version: sourceVersion })).toString("base64"),
      STUB_POLICY_BLOB: Buffer.from(
        malformedPolicy
          ? "{}"
          : JSON.stringify({
              schema: "zfb-npm-publication-policy/v1",
              suspended: ["@takazudo/zfb-linux-arm64-gnu"],
            }),
      ).toString("base64"),
      STUB_LOG: bashPath(log),
      STUB_COUNT: bashPath(count),
      STUB_METADATA_COUNT: bashPath(metadataCount),
      STUB_CURL_COUNT: bashPath(curlCount),
      STUB_CLOCK: bashPath(clock),
      STUB_RESPONSES: encodeResponses(responses),
      STUB_METADATA_RESPONSES: encodeResponses(metadataResponses),
      STUB_CURL_RESPONSES: encodeResponses(curlResponses),
      STUB_VERSION_ADVANCE_SECONDS: versionAdvanceSeconds,
      STUB_METADATA_ADVANCE_SECONDS: metadataAdvanceSeconds,
      STUB_CURL_ADVANCE_SECONDS: curlAdvanceSeconds,
      STUB_INSTALLED: installed,
      STUB_RUNTIME: runtime,
      STUB_CLI: cli,
      ...(process.platform === "win32"
        ? {
            NODE_OPTIONS: `${process.env.NODE_OPTIONS ?? ""} --import ${ghPreload}`.trim(),
          }
        : {}),
    },
  });
  return {
    ...result,
    log: readFileSync(log, "utf8"),
    count: Number(readFileSync(count, "utf8")),
    metadataCount: Number(readFileSync(metadataCount, "utf8")),
    curlCount: Number(readFileSync(curlCount, "utf8")),
    elapsed: Number(readFileSync(clock, "utf8")) - 1000,
  };
}

afterEach(() => {
  for (const dir of fixtures.splice(0)) rmSync(dir, { recursive: true, force: true });
});

// `pnpm test:workspace` runs this 5s suite while package tests are in flight.
// The first scenario pays Git Bash plus Node's cold import of the release
// policy modules; later scenarios reuse that cache and stay under the hang
// guard. Warm one full scenario on Windows so the first test measures the
// smoke script, not the cold start.
beforeAll(() => {
  if (process.platform !== "win32") return;
  scenario();
  for (const dir of fixtures.splice(0)) rmSync(dir, { recursive: true, force: true });
});

describe("real clean-room script with offline registry and CLI stubs", () => {
  it("accepts absent suspended Linux arm64 under the new source policy", () => {
    const run = scenario({
      suspended: true,
      responses: ["7.0.0"],
      expected: "7.0.0",
      installed: "7.0.0",
      sourceVersion: "7.0.0",
      sourceCommit: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
      missingPackage: "@takazudo/zfb-linux-arm64-gnu",
    });
    expect(run.status, run.stderr).toBe(0);
    expect(run.log).not.toContain("npm view @takazudo/zfb-linux-arm64-gnu");
    expect(run.metadataCount).toBe(4);
    expect(run.curlCount).toBe(4);
    expect(run.log).toContain("npx --yes create-zfb@7.0.0 smoke-site");
  });

  it("still fails an active missing carrier under the new policy", () => {
    const run = scenario({
      suspended: true,
      missingPackage: "@takazudo/zfb-linux-x64-gnu",
      deadlineSeconds: "10",
    });
    expect(run.status).toBe(1);
    expect(run.stderr).toContain("@takazudo/zfb-linux-x64-gnu@2.20.3 metadata unavailable");
    expect(run.log).not.toContain("npx ");
  });

  it("preserves the old source's required Linux arm64 carrier", () => {
    const run = scenario({
      missingPackage: "@takazudo/zfb-linux-arm64-gnu",
      deadlineSeconds: "10",
    });
    expect(run.status).toBe(1);
    expect(run.stderr).toContain("@takazudo/zfb-linux-arm64-gnu@2.20.3 metadata unavailable");
  });

  it("binds scheduled resolution to the version tag, never current main", () => {
    const run = scenario({ suspended: true, responses: ["2.20.3", "2.20.4"] });
    expect(run.status, run.stderr).toBe(0);
    expect(run.log).toContain("commits/refs%2Ftags%2Fv2.20.3");
    expect(run.log).toContain("?ref=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
    expect(run.log).not.toContain("main");
    expect(run.count).toBe(1);
  });

  it.each([
    { sourceCommit: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb" },
    { sourceVersion: "2.20.2" },
    { policyFailure: true },
    { suspended: true, malformedPolicy: true },
  ])("rejects source/policy failure before platform probes: %j", (options) => {
    const run = scenario(options);
    expect(run.status).toBe(1);
    expect(run.stderr).toContain("Cannot establish source-bound");
    expect(run.metadataCount).toBe(0);
    expect(run.log).not.toContain("npx ");
  });

  it("waits for the intended release, then pins all probes and npx", () => {
    const run = scenario({ responses: ["2.20.2", "2.20.3", "2.20.4"], expected: "2.20.3" });
    expect(run.status).toBe(0);
    expect(run.count).toBe(2);
    expect(run.log.match(/npm view @takazudo\/zfb-[^ ]+@2\.20\.3 dist\.tarball/g)).toHaveLength(5);
    expect(
      run.log.match(
        /curl -fsSL --connect-timeout 10 --max-time 60 -r 0-0 -o \/dev\/null -w %\{http_code\} https:\/\/registry\.test\/tarball\/\d+\.tgz/g,
      ),
    ).toHaveLength(5);
    expect(run.log).toContain("npx --yes create-zfb@2.20.3 smoke-site");
    expect(run.log).not.toContain("npm pack");
    expect(run.log).not.toContain("--cache");
  });

  it("fails a permanently stale release channel before install", () => {
    const run = scenario({ responses: ["2.20.2"], expected: "2.20.3", deadlineSeconds: "30" });
    expect(run.status).toBe(1);
    expect(run.count).toBe(3);
    expect(run.stderr).toContain("before the shared propagation deadline");
    expect(run.log).not.toContain("npx ");
  });

  it.each(["", "ERROR", "ERROR_VERSION", "not-a-version"])(
    "rejects unavailable or invalid registry response %s",
    (response) => {
      const run = scenario({ responses: [response], expected: "2.20.3", deadlineSeconds: "10" });
      expect(run.status).toBe(1);
      expect(run.log).not.toContain("npx ");
    },
  );

  it("rejects unexpected installed package version", () => {
    const run = scenario({ expected: "2.20.3", installed: "2.20.2" });
    expect(run.status).toBe(1);
    expect(run.stderr).toContain("Installed @takazudo/zfb@2.20.2");
    expect(run.log).not.toContain("pnpm build");
  });

  it("rejects unexpected CLI version", () => {
    const run = scenario({ expected: "2.20.3", cli: "2.20.2" });
    expect(run.status).toBe(1);
    expect(run.stderr).toContain("Installed zfb CLI reports");
  });

  it("rejects unexpected runtime version", () => {
    const run = scenario({ expected: "2.20.3", runtime: "2.20.2" });
    expect(run.status).toBe(1);
    expect(run.stderr).toContain("Installed @takazudo/zfb-runtime@2.20.2");
  });

  it("pins a scheduled moving channel after one resolution", () => {
    const run = scenario({ responses: ["2.20.3", "2.20.4"] });
    expect(run.status).toBe(0);
    expect(run.count).toBe(1);
    expect(run.log).toContain("npx --yes create-zfb@2.20.3 smoke-site");
  });

  it("wires normal and recovery smoke to the verified tag and skips dry runs", () => {
    const release = readFileSync(resolve(".github/workflows/release.yml"), "utf8");
    const reusable = readFileSync(
      resolve(".github/workflows/reusable-smoke-clean-room.yml"),
      "utf8",
    );
    // release-context's verify step runs scripts/release/verify-release-source.sh (#4690).
    const verifySource = readFileSync(resolve("scripts/release/verify-release-source.sh"), "utf8");
    expect(release).toContain("release_version: ${{ steps.verify.outputs.release_version }}");
    expect(release).toContain("scripts/release/verify-release-source.sh");
    expect(verifySource).toContain('RELEASE_VERSION="$EXPECTED_VERSION"');
    expect(verifySource).toContain('echo "release_version=$RELEASE_VERSION"');
    expect(release).toMatch(
      /smoke-clean-room:[\s\S]*?needs: \[publish, finalize, release-context\][\s\S]*?if: \$\{\{ always\(\) && inputs\.dry_run != true && [^\n]*\}\}[\s\S]*?expected_version: \$\{\{ needs\.release-context\.outputs\.release_version \}\}/,
    );
    expect(reusable).toContain("EXPECTED_VERSION: ${{ inputs.expected_version }}");
  });

  it("fails at the shared deadline when package metadata never resolves", () => {
    const run = scenario({ metadataResponses: ["ERROR"], deadlineSeconds: "20" });
    expect(run.status).toBe(1);
    expect(run.metadataCount).toBe(2);
    expect(run.curlCount).toBe(0);
    expect(run.stderr).toContain("metadata unavailable (elapsed 20s, last: npm view failed)");
  });

  it("waits through a tarball 404 and accepts a later HTTP 200", () => {
    const run = scenario({ curlResponses: ["22:404", "0:200"], deadlineSeconds: "20" });
    expect(run.status).toBe(0);
    expect(run.curlCount).toBe(6);
    expect(run.log).toContain("curl-result 22 404");
    expect(run.log).toContain("curl-result 0 200");
    expect(
      run.log.match(
        /curl -fsSL --connect-timeout 10 --max-time 60 -r 0-0 -o \/dev\/null -w %\{http_code\}/g,
      ),
    ).toHaveLength(6);
    expect(run.log).not.toContain("npm pack");
    expect(run.log).not.toContain("--cache");
    expect(run.stdout).toContain("tarball unavailable (elapsed 0s, last HTTP 404)");
    expect(run.stdout).toContain(
      "tarball probe passed for @takazudo/zfb-darwin-arm64@2.20.3 (HTTP 200)",
    );
  });

  it("fails at the deadline when metadata exists but the tarball never fetches", () => {
    const run = scenario({ curlResponses: ["22:404"], deadlineSeconds: "20" });
    expect(run.status).toBe(1);
    expect(run.curlCount).toBe(2);
    expect(run.stderr).toContain(
      "metadata present, tarball unavailable (elapsed 20s, last HTTP 404)",
    );
  });

  it("shares one deadline across version resolution and delayed platform metadata", () => {
    const run = scenario({
      responses: ["ERROR", "2.20.3"],
      metadataResponses: ["ERROR", "OK", "ERROR", "OK"],
      deadlineSeconds: "25",
    });
    expect(run.status).toBe(1);
    expect(run.count).toBe(2);
    expect(run.metadataCount).toBe(3);
    expect(run.elapsed).toBe(25);
    expect(run.log).toContain("npm view @takazudo/zfb-darwin-arm64@2.20.3 dist.tarball");
    expect(run.log).toContain("npm view @takazudo/zfb-darwin-x64@2.20.3 dist.tarball");
    expect(run.stderr).toContain(
      "@takazudo/zfb-darwin-x64@2.20.3 metadata unavailable (elapsed 25s",
    );
    expect(run.log).not.toContain("npx ");
  });

  it("rejects an empty dist.tarball value", () => {
    const run = scenario({ metadataResponses: ["EMPTY"], deadlineSeconds: "10" });
    expect(run.status).toBe(1);
    expect(run.metadataCount).toBe(1);
    expect(run.stderr).toContain("metadata unavailable (elapsed 10s, last: empty dist.tarball)");
  });

  it("checks all five platform tarballs before scaffolding", () => {
    const run = scenario();
    expect(run.status).toBe(0);
    const firstScaffold = run.log.indexOf("npx --yes create-zfb@2.20.3 smoke-site");
    expect(firstScaffold).toBeGreaterThan(0);
    for (const pkg of platforms) {
      const metadata = run.log.indexOf(`npm view ${pkg}@2.20.3 dist.tarball`);
      const probe = run.log.indexOf("curl -fsSL", metadata);
      expect(metadata).toBeGreaterThanOrEqual(0);
      expect(probe).toBeGreaterThan(metadata);
      expect(probe).toBeLessThan(firstScaffold);
    }
  });

  it("rejects version and tarball responses that finish after the shared deadline", () => {
    const versionRun = scenario({ versionAdvanceSeconds: "6", deadlineSeconds: "5" });
    expect(versionRun.status).toBe(1);
    expect(versionRun.count).toBe(1);
    expect(versionRun.metadataCount).toBe(0);
    expect(versionRun.stderr).toContain(
      "version metadata arrived after the shared propagation deadline",
    );

    const tarballRun = scenario({ curlAdvanceSeconds: "6", deadlineSeconds: "5" });
    expect(tarballRun.status).toBe(1);
    expect(tarballRun.curlCount).toBe(1);
    expect(tarballRun.stderr).toContain(
      "tarball probe finished after the shared propagation deadline",
    );
    expect(tarballRun.log).not.toContain("npx ");
  });

  it("rejects package metadata that resolves after the shared deadline", () => {
    const run = scenario({ metadataAdvanceSeconds: "6", deadlineSeconds: "5" });
    expect(run.status).toBe(1);
    expect(run.metadataCount).toBe(1);
    expect(run.curlCount).toBe(0);
    expect(run.stderr).toContain("metadata resolved after the shared propagation deadline");
  });

  it.each(["0.5", "", "0", "-1"])(
    "rejects invalid shared deadline %s before registry access",
    (deadlineSeconds) => {
      const run = scenario({ deadlineSeconds });
      expect(run.status).toBe(1);
      expect(run.stderr).toContain("SMOKE_PROPAGATION_DEADLINE_SECONDS must be");
      expect(run.count).toBe(0);
      expect(run.metadataCount).toBe(0);
    },
  );
});
