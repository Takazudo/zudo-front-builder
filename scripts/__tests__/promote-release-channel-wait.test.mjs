// #5014: scripts/promote-release-channel.sh passes a bounded tarball-404 wait
// to npm-package-state.mjs (ZFB_PROMOTION_TARBALL_WAIT_MS, default 20 min,
// sized in epic #5013) while its refusal lines stay byte-stable and the
// source-policy and all-verified checks still precede any dist-tag write.
//
// Runs the real script with stub `gh` (source policy tree), a stub state
// helper (records the wait it was given) and a stub `npm` that records any
// write attempt.
import { execFile } from "node:child_process";
import { chmodSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { bashPath, prependPath, writeWin32CmdShim } from "../win32-cli.mjs";
import { promisify } from "node:util";
import { afterAll, describe, expect, it } from "vite-plus/test";
import { PUBLISHED_PACKAGES } from "../retire-next-dist-tag.mjs";
import { scriptsDir } from "./helpers/darwin-fixture.mjs";

const run = promisify(execFile);
const SCRIPT = join(scriptsDir, "promote-release-channel.sh");
const SOURCE = "0123456789abcdef0123456789abcdef01234567";
const LAGGING = "@takazudo/zfb-win32-x64-msvc";
const VERSION = "8.3.0";
const ROW_404 = `GET https://registry.npmjs.org/${LAGGING}/-/zfb-win32-x64-msvc-${VERSION}.tgz answered HTTP 404`;

const dir = mkdtempSync(join(tmpdir(), "promote-wait-"));
afterAll(() => rmSync(dir, { recursive: true, force: true }));
const bin = join(dir, "bin");
const stateLog = join(dir, "state.log");
const npmLog = join(dir, "npm.log");

function stub(name, body) {
  const path = join(dir, name);
  writeFileSync(path, `#!/bin/sh\n${body}`);
  chmodSync(path, 0o755);
  return path;
}
mkdirSync(bin);
// Pre-policy source tree with the slugify package: the legacy 11-package set.
writeFileSync(
  join(bin, "gh"),
  `#!/bin/sh\nprintf '%s\\n' '{"truncated":false,"tree":[{"path":"packages/zfb-slugify/package.json","type":"blob"}]}'\n`,
);
chmodSync(join(bin, "gh"), 0o755);
writeWin32CmdShim(bin, "gh");
writeFileSync(
  join(bin, "npm"),
  `#!/bin/sh\nprintf 'npm %s\\n' "$*" >>"${bashPath(npmLog)}"\nexit 1\n`,
);
chmodSync(join(bin, "npm"), 0o755);
writeWin32CmdShim(bin, "npm");
const stateNode = stub(
  "state-node",
  `printf 'wait=%s\\n' "\${ZFB_NPM_STATE_TARBALL_WAIT_MS-unset}" >>"${bashPath(stateLog)}"
echo "npm-package-state: ${LAGGING}@${VERSION} tarball wait exhausted: 9 GET(s) over 1185s" >&2
for n in ${PUBLISHED_PACKAGES.join(" ")}; do
  if [ "$n" = "${LAGGING}" ]; then
    printf '%s\\tuncertain\\t%s\\tattested\\n' "$n" "${ROW_404}"
  else
    printf '%s\\tpresent-verified\\tattestation\\tattested\\n' "$n"
  fi
done
exit 1
`,
);

async function promote(env = {}) {
  rmSync(stateLog, { force: true });
  rmSync(npmLog, { force: true });
  const base = { ...process.env };
  delete base.ZFB_PROMOTION_TARBALL_WAIT_MS;
  delete base.ZFB_NPM_STATE_TARBALL_WAIT_MS;
  try {
    const { stdout, stderr } = await run("bash", [SCRIPT, VERSION], {
      env: {
        ...base,
        PATH: prependPath(bin),
        DIST_TAG: "latest",
        ZFB_RELEASE_SOURCE_COMMIT: SOURCE,
        ZFB_NPM_PACKAGE_STATE_NODE: bashPath(stateNode),
        GITHUB_REPOSITORY: "Takazudo/zudo-front-builder",
        ...env,
      },
    });
    return { code: 0, stdout, stderr };
  } catch (error) {
    return { code: error.code, stdout: error.stdout, stderr: error.stderr };
  }
}
const read = (path) => {
  try {
    return readFileSync(path, "utf8");
  } catch {
    return "";
  }
};

describe("promote-release-channel.sh tarball wait (#5014)", () => {
  it("defaults the gate wait to 20 minutes with its derivation next to it", () => {
    const text = readFileSync(SCRIPT, "utf8");
    const lines = text.split("\n");
    const at = lines.findIndex((l) =>
      l.startsWith('PROMOTION_TARBALL_WAIT_MS="${ZFB_PROMOTION_TARBALL_WAIT_MS:-1200000}"'),
    );
    expect(at).toBeGreaterThan(0);
    expect(lines[at - 1]).toMatch(/^# Epic #5013: .*3x .*~7 min.*not a measured distribution/);
    // Source policy, then the all-verified gate, then the only tag writer.
    const policy = text.indexOf("source-publication-policy.mjs");
    const gate = text.indexOf('ZFB_NPM_STATE_TARBALL_WAIT_MS="$PROMOTION_TARBALL_WAIT_MS"');
    const refusal = text.indexOf("Channel promotion refused: ${VERIFIED}");
    const write = text.indexOf('advance-latest-dist-tag.sh" ');
    expect(policy).toBeGreaterThan(0);
    expect(gate).toBeGreaterThan(policy);
    expect(refusal).toBeGreaterThan(gate);
    expect(write).toBeGreaterThan(refusal);
  });

  it("passes the default budget and keeps the v8.3.0 refusal byte-stable", async () => {
    const result = await promote();
    expect(result.code).toBe(1);
    expect(read(stateLog)).toBe("wait=1200000\n");
    expect(read(npmLog)).toBe("");
    expect(result.stdout).toContain(`  | ${LAGGING}\tuncertain\t${ROW_404}\tattested\n`);
    expect(result.stdout.split("\n").filter((l) => l.startsWith("::error::"))).toEqual([
      "::error::Channel promotion refused: 10/11 packages present-verified (state helper exit 1, 11 rows). No dist-tag was moved.",
    ]);
    expect(result.stderr).toContain("tarball wait exhausted: 9 GET(s) over 1185s");
  });

  it("honors an explicit ZFB_PROMOTION_TARBALL_WAIT_MS, including 0", async () => {
    await promote({ ZFB_PROMOTION_TARBALL_WAIT_MS: "0" });
    expect(read(stateLog)).toBe("wait=0\n");
    await promote({ ZFB_PROMOTION_TARBALL_WAIT_MS: "60000" });
    expect(read(stateLog)).toBe("wait=60000\n");
  });

  it("a caller's ZFB_NPM_STATE_TARBALL_WAIT_MS never overrides the promotion budget", async () => {
    await promote({ ZFB_NPM_STATE_TARBALL_WAIT_MS: "0" });
    expect(read(stateLog)).toBe("wait=1200000\n");
  });

  it.each(["20m", "-1", "1.5"])("refuses %s before reading any state", async (value) => {
    const result = await promote({ ZFB_PROMOTION_TARBALL_WAIT_MS: value });
    expect(result.code).toBe(1);
    expect(read(stateLog)).toBe("");
    expect(read(npmLog)).toBe("");
    expect(result.stdout).toBe(
      `::error::promote-release-channel.sh: ZFB_PROMOTION_TARBALL_WAIT_MS must be a non-negative integer of milliseconds (got '${value}'). No dist-tag was moved.\n`,
    );
  });
});
