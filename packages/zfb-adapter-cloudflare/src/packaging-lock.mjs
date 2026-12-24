// The lock that `zfb build` (crates/zfb/src/commands/cloudflare_lock.rs) and
// `zfb-adapter-cloudflare package` share over `.cloudflare/output`. Both sides
// must follow the same rule, so keep this file and the Rust module in step.
//
// The lock is a directory holding `owner.json` ({ pid, host, pidNamespace,
// tool, token }). A later run takes it over only when the owner is certainly
// gone: same host, same PID namespace, and the process no longer exists.
// Anything else (another machine or container, a live or reused PID, a
// missing or unreadable owner such as a lock left by zfb 10.1.0) stops with
// the lock path and how to remove it. A takeover is serialized by a second
// directory, `<lock>.takeover`, so two runs cannot both take the same lock.

import { randomBytes } from "node:crypto";
import { readlinkSync } from "node:fs";
import { lstat, mkdir, readdir, readFile, rename, rm, writeFile } from "node:fs/promises";
import { hostname } from "node:os";
import { join } from "node:path";

export const OWNER_FILE = "owner.json";
export const PRESERVED_MARKER = ".zfb-preserved";

// Linux only: two containers on one host can share a hostname but not a PID
// namespace, and a PID means nothing outside its namespace.
function pidNamespace() {
  try {
    return readlinkSync("/proc/self/ns/pid");
  } catch {
    return null;
  }
}

export function currentIdentity() {
  return { pid: process.pid, host: hostname(), pidNamespace: pidNamespace() };
}

/** "alive", "dead" or "unknown" for a process on this host. */
export function processState(pid) {
  if (!Number.isSafeInteger(pid) || pid <= 0) return "unknown";
  try {
    process.kill(pid, 0);
    return "alive";
  } catch (error) {
    if (error?.code === "ESRCH") return "dead";
    if (error?.code === "EPERM") return "alive";
    return "unknown";
  }
}

function sameHost(a, b) {
  return typeof a === "string" && typeof b === "string" && a.toLowerCase() === b.toLowerCase();
}

async function readOwner(dir) {
  try {
    const owner = JSON.parse(await readFile(join(dir, OWNER_FILE), "utf8"));
    if (
      owner &&
      Number.isSafeInteger(owner.pid) &&
      typeof owner.host === "string" &&
      typeof owner.token === "string"
    ) {
      return owner;
    }
  } catch {
    // Missing, partly written or not JSON: the owner is unknown.
  }
  return undefined;
}

/**
 * Whether the owner recorded in `dir` is certainly gone: "dead", or one of
 * "unknown", "elsewhere", "alive" with the owner (when readable).
 */
export async function ownerStatus(dir, self = currentIdentity()) {
  const owner = await readOwner(dir);
  if (!owner) return { state: "unknown" };
  if (!sameHost(owner.host, self.host) || (owner.pidNamespace ?? null) !== self.pidNamespace) {
    return { state: "elsewhere", owner };
  }
  const state = processState(owner.pid);
  return { state: state === "dead" ? "dead" : state === "alive" ? "alive" : "unknown", owner };
}

export function lockedMessage(lock, status) {
  const owner = status.owner;
  const removal = `If no zfb build or package is running, remove ${lock}`;
  switch (status.state) {
    case "alive":
      return `Cloudflare output is locked by ${owner.tool} (process ${owner.pid}) at ${lock}. Wait for it to finish. ${removal}.`;
    case "elsewhere":
      return `Cloudflare output is locked by ${owner.tool} (process ${owner.pid} on ${owner.host}, another machine or container) at ${lock}. ${removal}.`;
    default:
      return `Cloudflare output is locked at ${lock} by a run that is starting, by a process zfb cannot check, or by zfb 10.1.0 or earlier. ${removal}.`;
  }
}

async function writeOwner(dir, tool, self) {
  const token = randomBytes(16).toString("hex");
  const temporary = join(dir, `${OWNER_FILE}.${token}.tmp`);
  await writeFile(temporary, JSON.stringify({ ...self, tool, token }));
  await rename(temporary, join(dir, OWNER_FILE));
  return token;
}

// A lock this run created but could not record (a full disk, say) would
// block every later run as an unknown owner, so remove it before failing.
async function writeOwnerOrRemove(lock, tool, self) {
  try {
    return await writeOwner(lock, tool, self);
  } catch (error) {
    await rm(lock, { recursive: true, force: true });
    throw error;
  }
}

async function create(dir) {
  try {
    await mkdir(dir);
    return true;
  } catch (error) {
    if (error?.code === "EEXIST") return false;
    throw error;
  }
}

async function takeOver(lock, stale, tool, self) {
  const takeover = `${lock}.takeover`;
  if (!(await create(takeover))) {
    throw new Error(
      `Another run is taking over the stale Cloudflare lock at ${lock}. Try again. If no zfb build or package is running, remove ${takeover}.`,
    );
  }
  try {
    await writeOwner(takeover, tool, self);
    const current = await ownerStatus(lock, self);
    if (current.state !== "dead" || current.owner.token !== stale.owner.token) {
      throw new Error(lockedMessage(lock, current));
    }
    await rm(lock, { recursive: true, force: true });
    if (!(await create(lock))) {
      throw new Error(lockedMessage(lock, await ownerStatus(lock, self)));
    }
    return await writeOwnerOrRemove(lock, tool, self);
  } finally {
    await rm(takeover, { recursive: true, force: true });
  }
}

/**
 * Acquire the lock directory `lock` for `tool`, taking over a lock whose
 * owner is certainly gone. Returns `{ tookOver, release }`; `release` removes
 * the lock only while it still records this run.
 */
export async function acquirePackagingLock(lock, tool, self = currentIdentity()) {
  let token;
  let tookOver = false;
  if (await create(lock)) {
    token = await writeOwnerOrRemove(lock, tool, self);
  } else {
    const status = await ownerStatus(lock, self);
    if (status.state !== "dead") throw new Error(lockedMessage(lock, status));
    token = await takeOver(lock, status, tool, self);
    tookOver = true;
  }
  return {
    tookOver,
    async release() {
      const owner = await readOwner(lock);
      if (owner?.token === token) await rm(lock, { recursive: true, force: true });
    },
  };
}

async function exists(path) {
  try {
    await lstat(path);
    return true;
  } catch (error) {
    if (error?.code === "ENOENT") return false;
    throw error;
  }
}

/**
 * Clean up staging directories left by a run that died while holding the
 * lock. Call only while holding it: staging directories are created under the
 * lock, so any other one belongs to a dead holder.
 *
 * A run killed while publishing can leave `destination` missing with the
 * previous output only in a stage's `previous`; that copy is moved back to
 * `destination` first. A directory preserved as the only copy of a previous
 * output (it holds PRESERVED_MARKER) is otherwise kept. A directory that
 * cannot be restored or removed is reported in `warnings` and left in place,
 * so a cleanup failure never stops the run.
 */
export async function cleanStaleStages(parent, prefixes, destination) {
  const result = { removed: [], restored: [], warnings: [] };
  let entries;
  try {
    entries = await readdir(parent, { withFileTypes: true });
  } catch (error) {
    if (error?.code !== "ENOENT") {
      result.warnings.push(
        `could not read ${parent} to remove left-over staging directories: ${error.message}`,
      );
    }
    return result;
  }
  for (const entry of entries) {
    if (!entry.isDirectory() || !prefixes.some((prefix) => entry.name.startsWith(prefix))) continue;
    const dir = join(parent, entry.name);
    try {
      const previous = join(dir, "previous");
      let restored = false;
      if ((await exists(previous)) && !(await exists(destination))) {
        await rename(previous, destination);
        result.restored.push(destination);
        restored = true;
      }
      if (!restored && (await exists(join(dir, PRESERVED_MARKER)))) continue;
      await rm(dir, { recursive: true, force: true });
      result.removed.push(dir);
    } catch (error) {
      result.warnings.push(`left ${dir} in place: ${error.message}`);
    }
  }
  return result;
}
