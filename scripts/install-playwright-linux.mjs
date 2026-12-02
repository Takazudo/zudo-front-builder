#!/usr/bin/env node
// Linux CI provisioning for the locked Playwright browsers (see the CI section
// of research/development-queue.md, 2026-11-07 checkpoint).
//
// Phases, each recorded in a JSON receipt that is rewritten after every phase:
//   identity  locked Playwright version, host platform, runner/source identity
//   probe     `playwright install-deps --dry-run <engines>` with the current
//             APT state; when it proves every package present, APT is skipped
//   acquire   bounded by elapsed time per attempt: `apt-get update`, a fresh
//             dry-run that names the missing packages, and
//             `apt-get install --download-only` of exactly those packages
//   install   `apt-get install --no-download` from the acquired archives,
//             with the same APT configuration as the acquisition; never retried
//   validate  the dry-run again, which must now report nothing missing
//   browsers  `playwright install <engines>` (the revisions locked by this
//             Playwright version; no system browser or alias is substituted)
//   verify    each registry executable for the engines exists
//   launch    each engine launches headless and renders a page
//
// --total-timeout caps the whole invocation (every phase budget is clipped to
// it), so a workflow can prove the helper exits inside its job deadline.
//
// One acquisition retry is allowed, only after a transport failure or the
// elapsed deadline, only after every apt-get process and method has exited,
// and only against the official Ubuntu archive. That route reuses the runner's
// own source stanzas when possible, or reconstructs a missing archive for an
// identified runner. List state and configuration belong to this invocation; nothing under /etc/apt is modified.

import { spawn, spawnSync } from "node:child_process";
import fs from "node:fs";
import { createRequire } from "node:module";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

export const ENGINES = Object.freeze(["chromium", "firefox", "webkit"]);
export const RECEIPT_SCHEMA = "zfb-playwright-linux-provisioning/v1";
export const OFFICIAL_ARCHIVE = "https://archive.ubuntu.com/ubuntu/";
export const OFFICIAL_SECURITY = "https://security.ubuntu.com/ubuntu/";
// actions/runner-images configure-apt-sources.sh writes this list. Azure images
// put azure.archive.ubuntu.com first. AWS runners use Canonical's region-specific
// EC2 mirror; only the specific runner regions recorded in #4756 and #4944 qualify.
// https://github.com/actions/runner-images/blob/f2f91839f985dcbde42542557c72de8d0c2970a6/images/ubuntu/scripts/build/configure-apt-sources.sh
// Matching a source only makes that stanza eligible to rewrite. Retry URIs stay
// OFFICIAL_ARCHIVE and OFFICIAL_SECURITY.
export const RUNNER_MIRROR_LIST = "/etc/apt/apt-mirrors.txt";
const OFFICIAL_URI =
  /^https?:\/\/(?:azure\.archive|archive|security|us-east-1\.ec2\.archive|us-east-2\.ec2\.archive|us-west-2\.ec2\.archive)\.ubuntu\.com\/ubuntu\/?$/;
const UBUNTU_KEYRING = "/usr/share/keyrings/ubuntu-archive-keyring.gpg";
const UBUNTU_RELEASES = new Map([
  ["24.04", "noble"],
  ["26.04", "resolute"],
]);
const SOURCE_PART = /^[a-zA-Z0-9_.-]+\.(?:list|sources)$/;
const SUITE_SUFFIXES = ["", "-updates", "-backports", "-security", "-proposed"];
const COMPONENTS = new Set(["main", "restricted", "universe", "multiverse"]);
const PACKAGE_NAME = /^[a-z0-9][a-z0-9+.-]+(?::[a-z0-9]+)?$/;
const INSECURE_OPTIONS = ["trusted", "allow-insecure", "allow-weak", "allow-downgrade-to-insecure"];
// apt's boolean spellings (apt-pkg/contrib/strutl.cc StringToBool).
const APT_TRUE = /^(?:yes|true|with|on|enable)$/i;
const APT_FALSE = /^(?:no|false|without|off|disable)$/i;
const RUNNER_MIRROR_URIS = new Set([
  "mirror+file:/etc/apt/apt-mirrors.txt",
  "mirror+file:///etc/apt/apt-mirrors.txt",
]);
// apt's own wording for failures a different endpoint can plausibly fix.
const TRANSPORT_OUTPUT =
  /Failed to fetch|Could not (?:resolve|connect)|Connection (?:timed out|failed|reset)|Unable to fetch some archives|Temporary failure resolving|Unable to connect|Network is unreachable|No route to host|Error reading from server|Hash Sum mismatch|File has unexpected size|Some index files failed to download/i;
const PARTIAL_METADATA =
  /^(?:(?:W|E): (?:Failed to fetch|Some index files failed to download)|Err:)/m;
const DRY_RUN_SATISFIED = "All system dependencies are installed.";
const DRY_RUN_MISSING = /^Missing system dependencies \((\d+)\):$/;
const APT_PROCESS = /(?:^|\/)apt-get(?:\s|$)|\/usr\/lib\/apt\/methods\//;

export class StageError extends Error {
  constructor(stage, message, { transport = false } = {}) {
    super(message);
    this.stage = stage;
    this.transport = transport;
  }
}

// ── arguments ─────────────────────────────────────────────────────────────

function positiveSeconds(name, value, max) {
  if (!/^\d+$/.test(String(value ?? "")))
    throw new Error(`${name} must be a whole number of seconds`);
  const seconds = Number(value);
  if (seconds < 1 || seconds > max) throw new Error(`${name} must be between 1 and ${max} seconds`);
  return seconds;
}

export function parseArgs(argv) {
  const values = { engines: [] };
  for (let index = 0; index < argv.length; index += 1) {
    const flag = argv[index];
    const value = argv[index + 1];
    const take = () => {
      if (value === undefined || value.startsWith("--")) throw new Error(`${flag} needs a value`);
      index += 1;
      return value;
    };
    switch (flag) {
      case "--label":
        values.label = take();
        break;
      case "--engines":
        values.engines.push(...take().split(","));
        break;
      case "--acquire-timeout":
        values.acquireTimeout = take();
        break;
      case "--install-timeout":
        values.installTimeout = take();
        break;
      case "--browser-timeout":
        values.browserTimeout = take();
        break;
      case "--total-timeout":
        values.totalTimeout = take();
        break;
      case "--with-strace":
        values.withStrace = true;
        break;
      case "--receipt-dir":
        values.receiptDir = take();
        break;
      default:
        throw new Error(`unknown argument: ${flag}`);
    }
  }
  if (!/^[a-z0-9][a-z0-9-]*$/.test(values.label ?? "")) {
    throw new Error("--label is required (lowercase letters, digits and dashes)");
  }
  const engines = values.engines.map((engine) => engine.trim()).filter(Boolean);
  if (engines.length === 0) throw new Error("--engines is required");
  for (const engine of engines) {
    if (!ENGINES.includes(engine)) throw new Error(`unknown engine: ${engine}`);
  }
  if (new Set(engines).size !== engines.length) throw new Error("--engines lists an engine twice");
  return {
    label: values.label,
    engines: ENGINES.filter((engine) => engines.includes(engine)),
    acquireTimeoutMs: positiveSeconds("--acquire-timeout", values.acquireTimeout, 3600) * 1000,
    installTimeoutMs:
      positiveSeconds("--install-timeout", values.installTimeout ?? "300", 3600) * 1000,
    browserTimeoutMs: positiveSeconds("--browser-timeout", values.browserTimeout, 3600) * 1000,
    totalTimeoutMs: positiveSeconds("--total-timeout", values.totalTimeout, 7200) * 1000,
    receiptDir: values.receiptDir,
    ...(values.withStrace ? { withStrace: true } : {}),
  };
}

// ── Playwright dry-run output ─────────────────────────────────────────────

export function parseDryRun({ exitCode, stdout, stderr = "" }) {
  const lines = String(stdout ?? "")
    .split("\n")
    .map((line) => line.replace(/\r$/, ""))
    .filter((line) => line.trim() !== "");
  const detail = `exit ${exitCode}; stdout: ${lines.join(" | ").slice(0, 2000)}; stderr: ${String(stderr).trim().slice(-2000)}`;
  if (exitCode === 0 && lines.length === 1 && lines[0].trim() === DRY_RUN_SATISFIED) {
    return { satisfied: true, packages: [] };
  }
  const header = lines[0]?.match(DRY_RUN_MISSING);
  if (exitCode === 1 && header) {
    const count = Number(header[1]);
    const packages = lines.slice(1).map((line) => line.match(/^ {2}(\S+)$/)?.[1]);
    if (
      count > 0 &&
      packages.length === count &&
      packages.every((name) => name && PACKAGE_NAME.test(name)) &&
      new Set(packages).size === count
    ) {
      return { satisfied: false, packages };
    }
  }
  throw new Error(`unrecognised Playwright dependency report (${detail})`);
}

// ── official-archive route ────────────────────────────────────────────────

function officialFor(suite) {
  return suite.endsWith("-security") ? OFFICIAL_SECURITY : OFFICIAL_ARCHIVE;
}

export function parseMirrorList(text) {
  const uris = [];
  for (const raw of String(text).split("\n")) {
    const line = raw.trim();
    if (line === "" || line.startsWith("#")) continue;
    const [uri, ...fields] = line.split(/\s+/);
    if (fields.length > 1 || fields.some((field) => !/^priority:\d+$/.test(field))) {
      throw new Error(`${RUNNER_MIRROR_LIST} contains malformed mirror attributes`);
    }
    uris.push(uri);
  }
  return uris;
}

function sourceUriClassifier(mirrorList, recoverMissingMirror) {
  let mirrorUris;
  const classify = (uri) => {
    if (OFFICIAL_URI.test(uri)) return "official";
    if (RUNNER_MIRROR_URIS.has(uri)) {
      mirrorUris ??= mirrorList == null ? [] : parseMirrorList(mirrorList);
      if (mirrorUris.length === 0) {
        if (!recoverMissingMirror) throw new Error(`${RUNNER_MIRROR_LIST} is missing or empty`);
        classify.missingMirror = true;
      } else {
        const unapproved = mirrorUris.find((entry) => !OFFICIAL_URI.test(entry));
        if (unapproved) {
          const host = URL.parse(unapproved)?.hostname;
          throw new Error(
            `${RUNNER_MIRROR_LIST} names a non-official mirror${host ? ` (host: ${host})` : ""}`,
          );
        }
      }
      return "official";
    }
    if (
      /ubuntu\.com|apt-mirrors\.txt|^mirror(?:[+:])/i.test(uri) ||
      /^[a-z][a-z+.-]*:\/\/[^/]+\/ubuntu\/?(?:[?#].*)?$/i.test(uri)
    ) {
      return "unsupported";
    }
    return "other";
  };
  return classify;
}

function requireSafeOptions(get, file) {
  for (const option of INSECURE_OPTIONS) {
    if (["-add", "-remove", "+", "-"].some((suffix) => get(option + suffix) !== undefined)) {
      throw new Error(`${file}: malformed ${option} modifier`);
    }
    const value = get(option);
    if (value === undefined) continue;
    if (APT_TRUE.test(value) || value === "1") {
      throw new Error(`${file}: refusing to reroute a source that disables authentication`);
    }
    if (!APT_FALSE.test(value) && value !== "0") {
      throw new Error(`${file}: malformed ${option} option`);
    }
  }
}

function validateSuites(suites, file, identity) {
  if (suites.some((suite) => !/^[a-z][a-z0-9-]*$/.test(suite))) {
    throw new Error(`${file}: malformed Ubuntu archive suite`);
  }
  if (
    identity &&
    suites.some((suite) => !SUITE_SUFFIXES.some((suffix) => suite === identity.codename + suffix))
  ) {
    throw new Error(`${file}: Ubuntu source suite does not match ${identity.codename}`);
  }
}

function rewriteOneLine(text, classifyUri, file, identity, retainUris) {
  let rewritten = 0;
  let binary = false;
  const out = [];
  for (const sourceLine of String(text).split(/\r?\n/)) {
    const line = sourceLine.split("#", 1)[0].trimEnd();
    if (!line.trim()) continue;
    const match = line.match(
      /^(\s*)(deb|deb-src)(?:\s+\[([^\]]*)\])?\s+(\S+)\s+(\S+)(?:\s+(\S.*))?$/,
    );
    if (!match) throw new Error(`${file}: malformed one-line APT source`);
    const [, indent, type, options = "", uri, suite, components] = match;
    const archive = classifyUri(uri);
    if (archive === "other") continue;
    if (archive === "unsupported") throw new Error(`${file}: unsupported Ubuntu archive URI`);
    if (!components || components.split(/\s+/).some((component) => !COMPONENTS.has(component))) {
      throw new Error(`${file}: malformed Ubuntu archive components`);
    }
    const values = new Map();
    for (const item of options.trim().split(/\s+/).filter(Boolean)) {
      const option = item.match(/^([a-zA-Z][a-zA-Z-]*(?:[+-])?)=(\S+)$/);
      if (!option || values.has(option[1].toLowerCase())) {
        throw new Error(`${file}: malformed or duplicate one-line source option`);
      }
      values.set(option[1].toLowerCase(), option[2]);
    }
    requireSafeOptions((key) => values.get(key), file);
    validateSuites([suite], file, identity);
    if (identity && values.has("signed-by") && values.get("signed-by") !== UBUNTU_KEYRING) {
      throw new Error(`${file}: unexpected Ubuntu archive Signed-By keyring`);
    }
    if (
      identity &&
      ((values.has("arch") &&
        !values.get("arch").split(",").includes(identity.arch) &&
        !values.get("arch+")?.split(",").includes(identity.arch)) ||
        values.get("arch-")?.split(",").includes(identity.arch))
    ) {
      throw new Error(`${file}: Ubuntu source excludes APT architecture ${identity.arch}`);
    }
    const signedBy = identity && !values.has("signed-by") ? `signed-by=${UBUNTU_KEYRING}` : "";
    const opts = [options, signedBy].filter(Boolean).join(" ");
    const comment = sourceLine.includes("#")
      ? ` #${sourceLine.slice(sourceLine.indexOf("#") + 1)}`
      : "";
    out.push(
      `${indent}${type}${opts ? ` [${opts}]` : ""} ${retainUris ? uri : officialFor(suite)} ${suite} ${components}${comment}`,
    );
    binary ||= type === "deb" && (!identity || suite === identity.codename);
    rewritten += 1;
  }
  return { content: out.length ? `${out.join("\n")}\n` : "", rewritten, binary };
}

function stanzaFields(lines, file) {
  const fields = new Map();
  let current = null;
  for (const line of lines) {
    if (line.startsWith("#")) continue;
    if (/^\s/.test(line) && current) {
      current.push(line);
      continue;
    }
    const key = line.match(/^([a-zA-Z0-9-]+):/)?.[1]?.toLowerCase();
    if (!key || fields.has(key)) throw new Error(`${file}: malformed or duplicate Deb822 field`);
    current = [line];
    fields.set(key, current);
  }
  return fields;
}

function fieldValue(lines) {
  return lines
    ?.map((line, index) => (index === 0 ? line.slice(line.indexOf(":") + 1) : line))
    .join(" ")
    .trim();
}

function rewriteDeb822(text, classifyUri, file, identity, retainUris) {
  let rewritten = 0;
  let binary = false;
  const blocks = String(text)
    .replace(/\r\n/g, "\n")
    .split(/\n[ \t]*\n/);
  const out = blocks.map((block) => {
    const lines = block.split("\n").filter((line) => line.trim() !== "");
    const fields = stanzaFields(lines, file);
    const get = (key) => fieldValue(fields.get(key));
    if (fields.size === 0) return null;
    const enabled = get("enabled");
    if (APT_FALSE.test(enabled) || enabled === "0") return null;
    if (enabled !== undefined && !APT_TRUE.test(enabled) && enabled !== "1") {
      throw new Error(`${file}: malformed Enabled field`);
    }
    const uris = get("uris");
    if (!uris) throw new Error(`${file}: enabled Deb822 stanza has no URIs`);
    const archives = uris.split(/\s+/).map(classifyUri);
    if (!archives.includes("official")) {
      if (archives.includes("unsupported"))
        throw new Error(`${file}: unsupported Ubuntu archive URI`);
      return null;
    }
    if (archives.some((archive) => archive !== "official")) {
      throw new Error(`${file}: stanza mixes official and other URIs`);
    }
    requireSafeOptions(get, file);
    const types = get("types")?.split(/\s+/);
    if (!types?.length || types.some((type) => type !== "deb" && type !== "deb-src")) {
      throw new Error(`${file}: malformed Ubuntu archive Types`);
    }
    const components = get("components");
    if (!components || components.split(/\s+/).some((component) => !COMPONENTS.has(component))) {
      throw new Error(`${file}: malformed Ubuntu archive Components`);
    }
    const suitesValue = get("suites");
    if (!suitesValue) throw new Error(`${file}: stanza has URIs but no Suites`);
    const suites = suitesValue.split(/\s+/);
    validateSuites(suites, file, identity);
    const signedBy = get("signed-by");
    if (identity && signedBy !== undefined && signedBy !== UBUNTU_KEYRING) {
      throw new Error(`${file}: unexpected Ubuntu archive Signed-By keyring`);
    }
    if (
      identity &&
      ((get("architectures") &&
        !get("architectures").split(/\s+/).includes(identity.arch) &&
        !get("architectures-add")?.split(/\s+/).includes(identity.arch)) ||
        get("architectures-remove")?.split(/\s+/).includes(identity.arch))
    ) {
      throw new Error(`${file}: Ubuntu source excludes APT architecture ${identity.arch}`);
    }
    const groups = new Map();
    for (const suite of suites) {
      const target = retainUris ? uris : officialFor(suite);
      groups.set(target, [...(groups.get(target) ?? []), suite]);
    }
    binary ||= types.includes("deb") && (!identity || suites.includes(identity.codename));
    rewritten += 1;
    const replaced = new Set([...fields.get("uris"), ...fields.get("suites")]);
    return [...groups]
      .map(([target, groupSuites]) =>
        [
          ...lines.flatMap((line) => {
            if (line === fields.get("uris")[0]) return [`URIs: ${target}`];
            if (line === fields.get("suites")[0]) return [`Suites: ${groupSuites.join(" ")}`];
            return replaced.has(line) ? [] : [line];
          }),
          ...(identity && signedBy === undefined ? [`Signed-By: ${UBUNTU_KEYRING}`] : []),
        ].join("\n"),
      )
      .join("\n\n");
  });
  const kept = out.filter(Boolean);
  return { content: kept.length ? `${kept.join("\n\n")}\n` : "", rewritten, binary };
}

function ubuntuSources(
  { sourcesList, sourcesName = "sources.list", parts, mirrorList },
  identity,
  retainUris = false,
) {
  const classifyUri = sourceUriClassifier(mirrorList, Boolean(identity));
  const rewriteMain = sourcesName.endsWith(".sources") ? rewriteDeb822 : rewriteOneLine;
  const main = rewriteMain(sourcesList ?? "", classifyUri, sourcesName, identity, retainUris);
  let rewritten = main.rewritten;
  let binary = main.binary;
  const outParts = [];
  for (const part of parts.filter((entry) => SOURCE_PART.test(entry.name))) {
    const rewrite = part.name.endsWith(".sources") ? rewriteDeb822 : rewriteOneLine;
    const result = rewrite(part.content, classifyUri, part.name, identity, retainUris);
    rewritten += result.rewritten;
    binary ||= result.binary;
    if (result.content) outParts.push({ name: part.name, content: result.content });
  }
  return {
    sourcesList: main.content,
    sourcesName: sourcesName.endsWith(".sources") ? "main.sources" : "sources.list",
    parts: outParts,
    rewritten,
    binary,
    missingMirror: Boolean(classifyUri.missingMirror),
  };
}

// Preserves enabled Ubuntu source fields and excludes separate third-party stanzas.
export function buildOfficialRoute(input) {
  const { sourcesList, parts, rewritten } = ubuntuSources(input);
  if (rewritten === 0) throw new Error("no allowlisted Ubuntu source stanza to reroute");
  return { sourcesList, parts, rewritten };
}

function recoverySources({ codename, arch }) {
  const stanza = (uri, suites) =>
    [
      "Types: deb",
      `URIs: ${uri}`,
      `Suites: ${suites.map((suffix) => codename + suffix).join(" ")}`,
      "Components: main restricted universe multiverse",
      `Architectures: ${arch}`,
      `Signed-By: ${UBUNTU_KEYRING}`,
    ].join("\n");
  return {
    sourcesList: "",
    sourcesName: "sources.list",
    parts: [
      {
        name: "ubuntu.sources",
        content: `${stanza(OFFICIAL_ARCHIVE, ["", "-updates", "-backports"])}\n\n${stanza(OFFICIAL_SECURITY, ["-security"])}\n`,
      },
    ],
    rewritten: 0,
  };
}

function ubuntuIdentity(osRelease, arch) {
  const value = (key) => {
    const matches = [
      ...String(osRelease).matchAll(
        new RegExp(`^${key}=(?:"([^"\\n]*)"|'([^'\\n]*)'|([^\\s"'#]+))$`, "gm"),
      ),
    ];
    return matches.length === 1 ? matches[0].slice(1).find((entry) => entry !== undefined) : null;
  };
  const id = value("ID");
  const release = value("VERSION_ID");
  const codename = value("VERSION_CODENAME");
  if (
    id !== "ubuntu" ||
    !UBUNTU_RELEASES.has(release) ||
    UBUNTU_RELEASES.get(release) !== codename ||
    (value("UBUNTU_CODENAME") && value("UBUNTU_CODENAME") !== codename)
  ) {
    throw new Error("unsupported or inconsistent Ubuntu release/codename in /etc/os-release");
  }
  if (arch !== "amd64") throw new Error(`unsupported effective APT architecture: ${arch}`);
  return { release, codename, arch };
}

// ── bounded subprocesses ──────────────────────────────────────────────────

const activeChildren = new Set();

function killGroup(child, signal) {
  try {
    process.kill(-child.pid, signal);
  } catch {
    try {
      child.kill(signal);
    } catch {
      // already gone
    }
  }
}

// Signal 0 probes the group without delivering anything; EPERM means members
// exist that this process may not signal. Unreaped zombies still count.
function groupHasMembers(child) {
  try {
    process.kill(-child.pid, 0);
    return true;
  } catch (error) {
    return error?.code === "EPERM";
  }
}

// Runs a command in its own process group. At the deadline the whole group
// gets SIGTERM, then SIGKILL after the grace period; the promise settles only
// once the child has exited and every holder of its output pipes has closed.
// After a deadline, a group that still has members when the pipes close is
// re-probed until it empties; members left at the end of the grace are
// SIGKILLed before the promise settles.
export function runBounded({
  command,
  args = [],
  env,
  timeoutMs,
  killGraceMs = 15_000,
  echo = true,
}) {
  const started = Date.now();
  return new Promise((resolve) => {
    let tail = "";
    let timedOut = false;
    let killTimer;
    let emptyProbe;
    const child = spawn(command, args, {
      env: env ?? process.env,
      detached: true,
      stdio: ["ignore", "pipe", "pipe"],
    });
    activeChildren.add(child);
    let stdout = "";
    const collect = (chunk, stream) => {
      const text = chunk.toString();
      if (stream === "stdout") stdout += text;
      tail = (tail + text).slice(-8000);
      if (echo) (stream === "stdout" ? process.stdout : process.stderr).write(text);
    };
    child.stdout.on("data", (chunk) => collect(chunk, "stdout"));
    child.stderr.on("data", (chunk) => collect(chunk, "stderr"));
    let killed = false;
    let closed = null;
    const settle = ({ exitCode, signal }) => {
      clearTimeout(deadline);
      clearTimeout(killTimer);
      clearInterval(emptyProbe);
      activeChildren.delete(child);
      resolve({
        exitCode: spawnError ? null : exitCode,
        signal,
        timedOut,
        durationMs: Date.now() - started,
        stdout,
        tail: spawnError ? `${tail}\n${spawnError.message}` : tail,
      });
    };
    const deadline = setTimeout(() => {
      timedOut = true;
      killGroup(child, "SIGTERM");
      killTimer = setTimeout(() => {
        killed = true;
        // Re-probe first: an emptied group's pgid may already belong to another group.
        if (groupHasMembers(child)) killGroup(child, "SIGKILL");
        if (closed) settle(closed);
      }, killGraceMs);
    }, timeoutMs);
    let spawnError = null;
    child.on("error", (error) => {
      spawnError = error;
    });
    child.on("close", (exitCode, signal) => {
      clearTimeout(deadline);
      // A descendant that ignored SIGTERM and released the pipes still belongs
      // to the group: keep its SIGKILL instead of settling past it (#4614).
      // Members still exiting from SIGTERM (or awaiting a reaper) empty the
      // group on their own, so settle as soon as a short re-probe sees it empty.
      if (timedOut && !killed && groupHasMembers(child)) {
        closed = { exitCode, signal };
        emptyProbe = setInterval(() => {
          if (!groupHasMembers(child)) settle(closed);
        }, 25);
      } else settle({ exitCode, signal });
    });
  });
}

export function listProcesses() {
  const result = spawnSync("ps", ["-eo", "pid=,args="], { encoding: "utf8" });
  if (result.status !== 0) throw new Error(`ps failed: ${result.stderr}`);
  return result.stdout
    .split("\n")
    .map((line) => line.trim())
    .filter(Boolean)
    .map((line) => {
      const [pid, ...rest] = line.split(/\s+/);
      return { pid: Number(pid), args: rest.join(" ") };
    });
}

// ── provisioning ──────────────────────────────────────────────────────────

function nodeDeps() {
  const require = createRequire(path.join(process.cwd(), "package.json"));
  const readJson = (file) => JSON.parse(fs.readFileSync(file, "utf8"));
  const lockPath = path.join(process.cwd(), "pnpm-lock.yaml");
  return {
    now: () => Date.now(),
    env: process.env,
    isRoot: typeof process.getuid === "function" && process.getuid() === 0,
    run: runBounded,
    listProcesses,
    sleep: (ms) => new Promise((resolve) => setTimeout(resolve, ms)),
    readText: (file) => (fs.existsSync(file) ? fs.readFileSync(file, "utf8") : null),
    listDir: (dir) => (fs.existsSync(dir) ? fs.readdirSync(dir).sort() : []),
    exists: (file) => fs.existsSync(file),
    readableKeyring: (file) => {
      try {
        fs.accessSync(file, fs.constants.R_OK);
        const stat = fs.statSync(file);
        return stat.isFile() && stat.size > 0;
      } catch {
        return false;
      }
    },
    makeTempDir: () => {
      // The GitHub runner temp directory can be private to the runner user.
      // APT's _apt process needs to traverse the parent of its lists directory.
      const dir = fs.mkdtempSync("/tmp/zfb-apt-route-");
      fs.chmodSync(dir, 0o755);
      return dir;
    },
    writeText: (file, text) => {
      fs.mkdirSync(path.dirname(file), { recursive: true });
      fs.writeFileSync(`${file}.tmp`, text);
      fs.renameSync(`${file}.tmp`, file);
    },
    appendText: (file, text) => fs.appendFileSync(file, text),
    mkdir: (dir) => fs.mkdirSync(dir, { recursive: true, mode: 0o755 }),
    nodePath: process.execPath,
    playwright: () => {
      // Resolved here, inside provision()'s try, so a broken install still
      // produces an identity-stage receipt.
      const testManifestPath = require.resolve("@playwright/test/package.json");
      const playwrightManifestPath =
        createRequire(testManifestPath).resolve("playwright/package.json");
      const coreManifestPath = createRequire(playwrightManifestPath).resolve(
        "playwright-core/package.json",
      );
      const coreDir = path.dirname(coreManifestPath);
      const core = require(coreManifestPath);
      const bundle = createRequire(coreManifestPath)("playwright-core/lib/coreBundle");
      const lockVersions = [
        ...new Set(
          [
            ...fs
              .readFileSync(lockPath, "utf8")
              .matchAll(/^ {2}playwright-core@(\d+\.\d+\.\d+):/gm),
          ].map((match) => match[1]),
        ),
      ];
      return {
        coreVersion: core.version,
        testVersion: readJson(testManifestPath).version,
        playwrightVersion: readJson(playwrightManifestPath).version,
        lockVersions,
        hostPlatform: bundle.utils.hostPlatform,
        officiallySupported: bundle.utils.isOfficiallySupportedPlatform,
        cli: path.join(coreDir, "cli.js"),
        coreDir,
        executables: (engine) =>
          bundle.registry.registry
            .resolveBrowsers([engine], {})
            .filter((executable) => executable.executablePath)
            .map((executable) => ({
              name: executable.name,
              path: executable.executablePath("javascript"),
              browserVersion: executable.browserVersion ?? null,
            })),
      };
    },
    gitHead: () => {
      const result = spawnSync("git", ["rev-parse", "HEAD"], { encoding: "utf8" });
      return result.status === 0 ? result.stdout.trim() : null;
    },
  };
}

function launchScript(coreDir, engine) {
  return [
    `const { ${engine} } = require(${JSON.stringify(coreDir)});`,
    `(async () => {`,
    `  const browser = await ${engine}.launch({ headless: true });`,
    `  const page = await browser.newPage();`,
    `  await page.setContent("<p id=ready>ready</p>");`,
    `  const text = await page.textContent("#ready");`,
    `  await browser.close();`,
    `  if (text !== "ready") throw new Error("unexpected page content: " + text);`,
    `  console.log(${JSON.stringify(engine)} + " " + browser.version() + " launched");`,
    `})().catch((error) => { console.error(error); process.exit(1); });`,
  ].join("\n");
}

export async function provision(options, deps = nodeDeps()) {
  const env = deps.env;
  const receiptDir =
    options.receiptDir ?? path.join(env.RUNNER_TEMP || os.tmpdir(), "playwright-provisioning");
  const receiptPath = path.join(receiptDir, `${options.label}.json`);
  const killGraceMs = options.killGraceMs ?? 15_000;
  const quiescenceMs = options.quiescenceMs ?? 30_000;
  const startedAt = deps.now();
  // Every bounded command may overrun its budget by the kill grace plus the
  // backstop margin, so stop issuing work early enough to still save receipts.
  const totalDeadline = startedAt + options.totalTimeoutMs - killGraceMs - 5_000;
  const within = (stage, ms) => {
    const left = Math.min(ms, totalDeadline - deps.now());
    if (left < 1000) throw new StageError(stage, "total provisioning deadline reached");
    return left;
  };
  const receipt = {
    schema: RECEIPT_SCHEMA,
    label: options.label,
    engines: options.engines,
    limits: {
      acquireTimeoutMs: options.acquireTimeoutMs,
      installTimeoutMs: options.installTimeoutMs,
      browserTimeoutMs: options.browserTimeoutMs,
      totalTimeoutMs: options.totalTimeoutMs,
      maxAcquisitionAttempts: 2,
    },
    source: {
      githubSha: env.GITHUB_SHA ?? null,
      checkoutHead: deps.gitHead(),
      repository: env.GITHUB_REPOSITORY ?? null,
      runId: env.GITHUB_RUN_ID ?? null,
      runAttempt: env.GITHUB_RUN_ATTEMPT ?? null,
      job: env.GITHUB_JOB ?? null,
    },
    runner: {
      imageOs: env.ImageOS ?? null,
      imageVersion: env.ImageVersion ?? null,
      os:
        (deps.readText("/etc/os-release") ?? "").match(/^PRETTY_NAME="?([^"\n]*)"?$/m)?.[1] ?? null,
      arch: process.arch,
    },
    playwright: null,
    dependencies: {
      reused: false,
      packages: [],
      route: null,
      configuration: { status: "not-needed" },
    },
    phases: [],
    firstTransportFailure: null,
    result: "running",
    failedStage: null,
    error: null,
    startedAt: new Date(startedAt).toISOString(),
    durationMs: 0,
  };
  const save = () => {
    receipt.durationMs = deps.now() - startedAt;
    deps.writeText(receiptPath, `${JSON.stringify(receipt, null, 2)}\n`);
  };
  const record = (stage, attempt, route, outcome) => {
    const phase = {
      stage,
      attempt,
      route,
      exitCode: outcome.exitCode ?? null,
      signal: outcome.signal ?? null,
      timedOut: Boolean(outcome.timedOut),
      durationMs: outcome.durationMs ?? 0,
      ...(outcome.failed ? { failed: true } : {}),
      ...(outcome.note ? { note: outcome.note } : {}),
      ...(outcome.exitCode === 0 && !outcome.timedOut && !outcome.failed
        ? {}
        : { outputTail: (outcome.tail ?? "").slice(-4000) }),
    };
    receipt.phases.push(phase);
    save();
    return phase;
  };
  const aptCommand = (program, args, aptConfig, timeoutMs) => {
    const seconds = Math.max(1, Math.ceil(timeoutMs / 1000));
    const command = [
      "env",
      ...(aptConfig ? [`APT_CONFIG=${aptConfig}`] : ["-u", "APT_CONFIG"]),
      "LC_ALL=C",
      "DEBIAN_FRONTEND=noninteractive",
      "timeout",
      `--kill-after=${Math.ceil(killGraceMs / 1000)}s`,
      `${seconds}s`,
      program,
      ...args,
    ];
    return {
      command: deps.isRoot ? command[0] : "sudo",
      args: deps.isRoot ? command.slice(1) : ["-n", "--", ...command],
      // Backstop only: the root-side timeout above owns the deadline.
      timeoutMs: timeoutMs + killGraceMs + 5_000,
      killGraceMs,
    };
  };
  const aptGet = (args, config, budget) => aptCommand("apt-get", args, config, budget);
  const commandEnv = (aptConfig) => {
    const result = { ...env, LC_ALL: "C" };
    if (aptConfig) result.APT_CONFIG = aptConfig;
    else delete result.APT_CONFIG;
    return result;
  };
  const aptTimedOut = (outcome, budgetMs) =>
    outcome.timedOut ||
    outcome.exitCode === 124 ||
    (outcome.exitCode === 137 && outcome.durationMs >= budgetMs);
  const ok = (outcome) => outcome.exitCode === 0 && !outcome.timedOut;

  let playwright;
  const dryRun = async (stage, attempt, route, aptConfig, timeoutMs) => {
    const outcome = await deps.run({
      command: deps.nodePath,
      args: [playwright.cli, "install-deps", "--dry-run", ...options.engines],
      env: commandEnv(aptConfig),
      timeoutMs,
      killGraceMs,
      echo: false,
    });
    let parsed = null;
    let note;
    try {
      if (outcome.timedOut) throw new Error("dependency report timed out");
      parsed = parseDryRun(outcome);
      note = parsed.satisfied ? "satisfied" : `${parsed.packages.length} missing`;
    } catch (error) {
      note = error.message.slice(0, 500);
    }
    if (parsed && options.withStrace) {
      const budget = Math.min(timeoutMs - outcome.durationMs, 5_000, totalDeadline - deps.now());
      if (budget < 1_000) {
        parsed = null;
        note = "dependency deadline reached before checking strace";
      } else {
        const packageState = await deps.run({
          command: "dpkg-query",
          args: ["--show", "--showformat=${db:Status-Status}", "strace"],
          env: commandEnv(aptConfig),
          timeoutMs: budget,
          killGraceMs,
          echo: false,
        });
        const installed = ok(packageState) && packageState.stdout === "installed";
        const absent =
          (ok(packageState) &&
            /^(?:not-installed|config-files|half-installed|unpacked|half-configured|triggers-awaited|triggers-pending)$/.test(
              packageState.stdout,
            )) ||
          (!packageState.timedOut &&
            packageState.exitCode === 1 &&
            /no packages found matching strace/.test(packageState.tail));
        if (absent) {
          parsed.packages = [...new Set([...parsed.packages, "strace"])];
          parsed.satisfied = false;
        }
        if (!installed && !absent) {
          note = `could not read the strace package status: ${packageState.tail.slice(-400)}`;
          parsed = null;
        } else {
          note = `${note}; strace ${installed ? "installed" : "missing"}`;
        }
      }
    }
    // The dry-run's own exit 1 means "missing packages", not a failed command.
    record(stage, attempt, route, {
      ...outcome,
      exitCode: parsed ? 0 : outcome.exitCode || 1,
      note,
    });
    return { parsed, note, timedOut: outcome.timedOut };
  };

  const waitForAptExit = async () => {
    const deadline = deps.now() + Math.min(quiescenceMs, Math.max(0, totalDeadline - deps.now()));
    for (;;) {
      const lingering = deps.listProcesses().filter((entry) => APT_PROCESS.test(entry.args));
      if (lingering.length === 0) return;
      if (deps.now() >= deadline) {
        throw new StageError(
          "acquire",
          `apt processes still running after the attempt; refusing an overlapping retry: ${lingering
            .map((entry) => `${entry.pid} ${entry.args}`)
            .join("; ")}`,
        );
      }
      await deps.sleep(1000);
    }
  };

  const configKeys = {
    sourcesList: "Dir::Etc::sourcelist/f",
    sourceParts: "Dir::Etc::sourceparts/d",
    lists: "Dir::State::lists/d",
    architecture: "APT::Architecture",
    unauthenticated: "APT::Get::AllowUnauthenticated",
    insecure: "Acquire::AllowInsecureRepositories",
    weak: "Acquire::AllowWeakRepositories",
    downgrade: "Acquire::AllowDowngradeToInsecureRepositories",
  };
  const configQuery = [
    ...Object.entries(configKeys),
    ...Object.entries(configKeys).map(([alias, key]) => [
      `aptGet_${alias}`,
      `Binary::apt-get::${key.replace(/\/[df]$/, "")}`,
    ]),
    ["aptGet_root", "Binary::apt-get::Dir"],
    ["aptGet_etc", "Binary::apt-get::Dir::Etc"],
    ["aptGet_state", "Binary::apt-get::Dir::State"],
    ["aptGet_rootDir", "Binary::apt-get::RootDir"],
  ];
  const pathsFromConfig = (values) =>
    Object.fromEntries(
      ["sourcesList", "sourceParts", "lists"].map((key) => [key, values[key]?.replace(/\/$/, "")]),
    );
  const configProblem = (outcome, values, expected) => {
    if (!ok(outcome)) return "apt-config shell failed";
    const override = configQuery.find(([alias]) => alias.startsWith("aptGet_") && values[alias]);
    if (override) return `unsupported effective APT override: ${override[1]}`;
    const insecure = ["unauthenticated", "insecure", "weak", "downgrade"].filter(
      (key) => values[key] !== undefined && !APT_FALSE.test(values[key]) && values[key] !== "0",
    );
    if (insecure.length) {
      return `unsafe effective APT options: ${insecure.map((key) => configKeys[key]).join(", ")}`;
    }
    const actual = { ...pathsFromConfig(values), architecture: values.architecture };
    const wrong = Object.keys(expected ?? {}).filter((key) => actual[key] !== expected[key]);
    if (wrong.length) {
      return `ineffective APT configuration overrides: ${wrong.map((key) => configKeys[key]).join(", ")}`;
    }
    if (
      !Object.values(pathsFromConfig(values)).every((value) => /^\/[^"\\\r\n]+$/.test(value ?? ""))
    ) {
      return "APT source/list directories did not resolve to usable absolute paths";
    }
    return null;
  };
  const readConfig = async (aptConfig, attempt, route, expected) => {
    const args = ["shell", ...configQuery.flat()];
    // apt.conf.d loads after APT_CONFIG. Verify resolved directories and trust
    // options under both the root-side APT command and the Playwright dry-run.
    const users = expected && !deps.isRoot ? ["root", "runner"] : ["root"];
    let values;
    let outcome;
    for (const user of users) {
      const timeoutMs = within("acquire:configuration", 30_000);
      const spec =
        user === "root"
          ? { ...aptCommand("apt-config", args, aptConfig, timeoutMs), echo: false }
          : {
              command: "apt-config",
              args,
              env: commandEnv(aptConfig),
              timeoutMs,
              killGraceMs,
              echo: false,
            };
      outcome = await deps.run(spec);
      values = Object.fromEntries(
        [...(outcome.stdout ?? "").matchAll(/^(\w+)='([^'\n]*)';?$/gm)].map(([, key, value]) => [
          key,
          value,
        ]),
      );
      const note = configProblem(outcome, values, expected);
      if (note) {
        record("acquire:configuration", attempt, route, { ...outcome, failed: true, note });
        throw new StageError("acquire:configuration", note);
      }
    }
    record("acquire:configuration", attempt, route, { ...outcome, note: "effective" });
    return { ...pathsFromConfig(values), architecture: values.architecture };
  };

  const inspectSources = async () => {
    receipt.dependencies.configuration = { status: "inspecting" };
    const config = await readConfig(null, 0, "runner-default");
    receipt.dependencies.configuration = { status: "invalid", ...config };
    try {
      const identity = ubuntuIdentity(deps.readText("/etc/os-release"), config.architecture);
      if (!deps.readableKeyring(UBUNTU_KEYRING)) {
        throw new Error(`missing or unreadable Ubuntu archive keyring: ${UBUNTU_KEYRING}`);
      }
      const enabledParts =
        config.sourceParts === "/dev/null" ? [] : deps.listDir(config.sourceParts);
      const parts = enabledParts
        .filter((name) => SOURCE_PART.test(name))
        .map((name) => {
          const content = deps.readText(path.join(config.sourceParts, name));
          if (content === null)
            throw new Error(`APT source part disappeared during inspection: ${name}`);
          return { name, content };
        });
      const input = {
        sourcesList: deps.readText(config.sourcesList),
        sourcesName: path.basename(config.sourcesList),
        parts,
        mirrorList: deps.readText(RUNNER_MIRROR_LIST),
      };
      const official = ubuntuSources(input, identity);
      if (official.rewritten > 0 && !official.binary) {
        throw new Error(`no enabled Ubuntu binary stanza for the base suite ${identity.codename}`);
      }
      const status =
        official.rewritten === 0
          ? "ubuntu-sources-absent"
          : official.missingMirror
            ? "ubuntu-mirror-data-missing"
            : "ubuntu-sources-enabled";
      receipt.dependencies.configuration = {
        status,
        ...config,
        ...identity,
        keyring: UBUNTU_KEYRING,
        ubuntuStanzas: official.rewritten,
      };
      save();
      const recover = status !== "ubuntu-sources-enabled";
      return {
        identity,
        runner: recover ? null : ubuntuSources(input, identity, true),
        official: official.rewritten ? official : recoverySources(identity),
        recover,
      };
    } catch (error) {
      throw new StageError("acquire:configuration", error.message);
    }
  };

  const prepareRoute = async (inspection, attempt, route) => {
    const dir = deps.makeTempDir();
    const aptConfig = path.join(dir, "apt.conf");
    const lists = path.join(dir, "lists");
    deps.mkdir(path.join(lists, "partial"));
    const selected = route === "official-archive" ? inspection.official : inspection.runner;
    const sourcesList = path.join(dir, selected.sourcesName);
    const sourceParts = path.join(dir, "sources.list.d");
    deps.mkdir(sourceParts);
    deps.writeText(sourcesList, selected.sourcesList);
    for (const part of selected.parts) {
      deps.writeText(path.join(sourceParts, part.name), part.content);
    }
    if (route === "official-archive") {
      receipt.dependencies.officialRoute = {
        aptConfig,
        rewrittenStanzas: selected.rewritten,
        sources: Object.fromEntries(selected.parts.map((part) => [part.name, part.content])),
        sourcesList: selected.sourcesList,
      };
    }
    deps.writeText(
      aptConfig,
      [
        `Dir::Etc::SourceList "${sourcesList}";`,
        `Dir::Etc::SourceParts "${sourceParts}";`,
        `Dir::State::Lists "${lists}";`,
        "",
      ].join("\n"),
    );
    await readConfig(aptConfig, attempt, route, {
      sourcesList,
      sourceParts,
      lists,
      architecture: inspection.identity.arch,
    });
    return aptConfig;
  };

  // One bounded acquisition attempt. Throws StageError({transport:true}) for
  // failures that a different endpoint can plausibly fix.
  const acquire = async (attempt, route, aptConfig, { codename, arch }) => {
    const deadline = deps.now() + within("acquire", options.acquireTimeoutMs);
    const remaining = () => deadline - deps.now();
    const updateBudget = remaining();
    const update = aptGet(["update", "--error-on=any"], aptConfig, updateBudget);
    const updated = await deps.run(update);
    const output = `${updated.stdout ?? ""}\n${updated.tail ?? ""}`;
    const partial = PARTIAL_METADATA.test(output);
    // Ubuntu APT stores targets under URI-derived names; scope the check to
    // the native base-suite Packages target inside this attempt's fresh lists.
    // Resolute's optimized amd64v3 index still supplies native amd64 packages.
    const indexArchitecture = codename === "resolute" && arch === "amd64" ? "amd64(?:v3)?" : arch;
    const binaryIndex = new RegExp(
      `_dists_${codename}_(?:${[...COMPONENTS].join("|")})_binary-${indexArchitecture}_Packages(?:\\.(?:bz2|gz|lz4|lzma|xz|zst))?$`,
    );
    const noIndex =
      ok(updated) &&
      !partial &&
      !deps
        .listDir(path.join(path.dirname(aptConfig), "lists"))
        .some((name) => binaryIndex.test(name));
    const detail = partial
      ? "APT reported incomplete index acquisition"
      : noIndex
        ? `APT returned zero without a native Packages index for ${codename}/${arch}`
        : null;
    record("acquire:metadata", attempt, route, {
      ...updated,
      failed: Boolean(detail),
      tail: updated.tail || updated.stdout,
      note: detail,
    });
    if (noIndex) throw new StageError("acquire:metadata", detail);
    if (!ok(updated) || partial) {
      const timedOut = aptTimedOut(updated, updateBudget);
      throw new StageError(
        "acquire:metadata",
        timedOut
          ? "apt-get update reached the acquisition deadline"
          : partial
            ? `incomplete APT index acquisition (apt-get update exit ${updated.exitCode})`
            : `apt-get update exited ${updated.exitCode}`,
        { transport: timedOut || TRANSPORT_OUTPUT.test(output) },
      );
    }
    if (remaining() <= 0)
      throw new StageError("acquire", "acquisition deadline reached", { transport: true });
    const resolved = await dryRun(
      "acquire:resolve",
      attempt,
      route,
      aptConfig,
      Math.max(remaining(), 1000),
    );
    if (!resolved.parsed) {
      if (resolved.timedOut) {
        throw new StageError("acquire", "dependency resolution reached the acquisition deadline", {
          transport: true,
        });
      }
      throw new StageError("acquire:resolve", `dependency resolution failed: ${resolved.note}`);
    }
    if (resolved.parsed.satisfied) return [];
    const packages = resolved.parsed.packages;
    if (packages.includes("strace") && options.withStrace) {
      const resolutionBudget = remaining();
      if (resolutionBudget < 1000) {
        throw new StageError("acquire:resolve", "acquisition deadline reached", {
          transport: true,
        });
      }
      const resolution = await deps.run(
        aptGet(
          ["install", "--simulate", "--no-install-recommends", ...packages],
          aptConfig,
          resolutionBudget,
        ),
      );
      record("acquire:prerequisites", attempt, route, resolution);
      if (!ok(resolution)) {
        const timedOut = aptTimedOut(resolution, resolutionBudget);
        throw new StageError(
          "acquire:resolve",
          timedOut
            ? "Scaffold prerequisite resolution reached the acquisition deadline"
            : `Scaffold prerequisite resolution exited ${resolution.exitCode}`,
          { transport: timedOut },
        );
      }
    }
    if (remaining() <= 0)
      throw new StageError("acquire", "acquisition deadline reached", { transport: true });
    const download = aptGet(
      ["install", "-y", "--download-only", "--no-install-recommends", ...packages],
      aptConfig,
      remaining(),
    );
    const downloadBudget = remaining();
    const downloaded = await deps.run(download);
    record("acquire:download", attempt, route, downloaded);
    if (!ok(downloaded)) {
      const timedOut = aptTimedOut(downloaded, downloadBudget);
      throw new StageError(
        "acquire:download",
        timedOut
          ? "package download reached the acquisition deadline"
          : `apt-get install --download-only exited ${downloaded.exitCode}`,
        { transport: timedOut || TRANSPORT_OUTPUT.test(downloaded.tail ?? "") },
      );
    }
    return packages;
  };

  const onSignal = (signal) => {
    for (const child of activeChildren) killGroup(child, "SIGTERM");
    receipt.result = "cancelled";
    receipt.error = `received ${signal}`;
    try {
      save();
    } catch {
      // the receipt is best effort once the runner is cancelling
    }
    process.exit(signal === "SIGINT" ? 130 : 143);
  };
  if (options.handleSignals) {
    process.once("SIGTERM", onSignal);
    process.once("SIGINT", onSignal);
  }

  try {
    try {
      playwright = deps.playwright();
    } catch (error) {
      throw new StageError("identity", `cannot load the installed Playwright: ${error.message}`);
    }
    receipt.playwright = {
      version: playwright.coreVersion,
      testVersion: playwright.testVersion,
      playwrightVersion: playwright.playwrightVersion,
      lockVersions: playwright.lockVersions,
      hostPlatform: playwright.hostPlatform,
      officiallySupported: playwright.officiallySupported,
    };
    save();
    const versions = new Set([
      playwright.coreVersion,
      playwright.testVersion,
      playwright.playwrightVersion,
    ]);
    if (
      versions.size !== 1 ||
      playwright.lockVersions.length !== 1 ||
      !versions.has(playwright.lockVersions[0])
    ) {
      throw new StageError(
        "identity",
        `installed Playwright (${[...versions].join(", ")}) does not match the single locked version (${playwright.lockVersions.join(", ") || "none"})`,
      );
    }
    if (
      !playwright.officiallySupported ||
      // x64 only: the official retry route has no ports.ubuntu.com entry.
      !/^ubuntu\d+\.\d+-x64$/.test(playwright.hostPlatform)
    ) {
      throw new StageError(
        "identity",
        `unsupported host platform for this helper: ${playwright.hostPlatform}`,
      );
    }

    const probe = await dryRun("probe", 0, "current", null, within("probe", 60_000));
    if (probe.parsed?.satisfied) {
      receipt.dependencies.reused = true;
    } else {
      let packages;
      const inspection = await inspectSources();
      let route = inspection.recover ? "official-archive" : "runner-default";
      receipt.dependencies.route = route;
      let aptConfig = await prepareRoute(inspection, 1, route);
      try {
        packages = await acquire(1, route, aptConfig, inspection.identity);
      } catch (error) {
        if (!(error instanceof StageError) || !error.transport) throw error;
        receipt.firstTransportFailure = { attempt: 1, route, error: error.message };
        save();
        if (route === "official-archive") throw error;
        await waitForAptExit();
        route = "official-archive";
        receipt.dependencies.route = route;
        aptConfig = await prepareRoute(inspection, 2, route);
        try {
          packages = await acquire(2, route, aptConfig, inspection.identity);
        } catch (retryError) {
          if (retryError instanceof StageError && retryError.transport) {
            throw new StageError(
              retryError.stage,
              `${error.message}; retry: ${retryError.message}`,
            );
          }
          throw retryError;
        }
      }
      receipt.dependencies.route = route;
      receipt.dependencies.packages = packages;
      save();
      if (packages.length > 0) {
        const install = aptGet(
          ["install", "-y", "--no-download", "--no-install-recommends", ...packages],
          aptConfig,
          within("install", options.installTimeoutMs),
        );
        const installed = await deps.run(install);
        record("install", 1, route, installed);
        if (!ok(installed))
          throw new StageError(
            "install",
            `apt-get install --no-download exited ${installed.exitCode}`,
          );
      }
      const validated = await dryRun("validate", 1, route, aptConfig, within("validate", 60_000));
      if (!validated.parsed?.satisfied) {
        throw new StageError("validate", `system dependencies still incomplete: ${validated.note}`);
      }
    }

    if (options.withStrace) {
      const strace = await deps.run({
        command: "strace",
        args: ["--version"],
        env: commandEnv(),
        timeoutMs: within("validate", 5_000),
        killGraceMs,
      });
      record("validate:strace", 1, "local", strace);
      if (!ok(strace)) throw new StageError("validate:strace", "strace did not execute");
    }

    const browsers = await deps.run({
      command: deps.nodePath,
      args: [playwright.cli, "install", ...options.engines],
      env,
      timeoutMs: within("browsers", options.browserTimeoutMs),
      killGraceMs,
    });
    record("browsers", 1, "playwright-cdn", browsers);
    if (!ok(browsers)) {
      throw new StageError(
        "browsers",
        browsers.timedOut
          ? "browser download reached its deadline"
          : `playwright install exited ${browsers.exitCode}`,
      );
    }

    const executables = [];
    for (const engine of options.engines) {
      const list = playwright.executables(engine);
      if (list.length === 0) throw new StageError("verify", `no registry executable for ${engine}`);
      for (const executable of list) {
        const present = deps.exists(executable.path);
        executables.push({ engine, ...executable, present });
      }
    }
    receipt.executables = executables;
    save();
    const absent = executables.filter((executable) => !executable.present);
    if (absent.length > 0) {
      throw new StageError(
        "verify",
        `missing browser executables: ${absent.map((e) => e.path).join(", ")}`,
      );
    }

    for (const engine of options.engines) {
      const launched = await deps.run({
        command: deps.nodePath,
        args: ["-e", launchScript(playwright.coreDir, engine)],
        env,
        timeoutMs: within("launch", 60_000),
        killGraceMs,
      });
      record(`launch:${engine}`, 1, "local", launched);
      if (!ok(launched)) throw new StageError("launch", `${engine} did not launch`);
    }
    receipt.result = "success";
  } catch (error) {
    receipt.result = "failure";
    receipt.failedStage = error instanceof StageError ? error.stage : "internal";
    receipt.error = error.message;
  } finally {
    if (options.handleSignals) {
      process.removeListener("SIGTERM", onSignal);
      process.removeListener("SIGINT", onSignal);
    }
  }
  save();
  if (env.GITHUB_STEP_SUMMARY) {
    const rows = receipt.phases.map(
      (phase) =>
        `| ${phase.stage} | ${phase.attempt} | ${phase.route} | ${phase.exitCode ?? ""}${phase.timedOut ? " (deadline)" : phase.failed && phase.exitCode === 0 ? " (failed)" : ""} | ${(phase.durationMs / 1000).toFixed(1)}s |`,
    );
    try {
      deps.appendText(
        env.GITHUB_STEP_SUMMARY,
        [
          `### Playwright provisioning: ${options.label} — ${receipt.result}`,
          "",
          `Engines: ${options.engines.join(", ")}; Playwright ${receipt.playwright?.version ?? "unknown"}; ${receipt.runner.os ?? "unknown OS"}${receipt.failedStage ? `; failed stage: ${receipt.failedStage}` : ""}`,
          receipt.firstTransportFailure
            ? `\nFirst transport failure: ${receipt.firstTransportFailure.error}`
            : "",
          "",
          "| Stage | Attempt | Route | Exit | Duration |",
          "| --- | --- | --- | --- | --- |",
          ...rows,
          "",
        ].join("\n"),
      );
    } catch {
      // the JSON receipt is authoritative
    }
  }
  return { receipt, receiptPath, exitCode: receipt.result === "success" ? 0 : 1 };
}

async function main() {
  let options;
  try {
    options = parseArgs(process.argv.slice(2));
  } catch (error) {
    console.error(`install-playwright-linux: ${error.message}`);
    process.exit(2);
  }
  const { receipt, receiptPath, exitCode } = await provision({ ...options, handleSignals: true });
  console.log(`install-playwright-linux: ${receipt.result} (receipt ${receiptPath})`);
  if (exitCode !== 0)
    console.error(
      `::error::Playwright provisioning failed at ${receipt.failedStage}: ${receipt.error}`,
    );
  process.exit(exitCode);
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  await main();
}
