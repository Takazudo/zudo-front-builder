import { spawn, spawnSync } from "node:child_process";
import { mkdir, mkdtemp, readdir, readFile, rm, stat, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import {
  acquirePackagingLock,
  currentIdentity,
  OWNER_FILE,
  PRESERVED_MARKER,
  cleanStaleStages,
  // @ts-expect-error The lock is shared with the plain-JS CLI.
} from "../packaging-lock.mjs";

const roots: string[] = [];
afterEach(async () => {
  await Promise.all(roots.splice(0).map((root) => rm(root, { recursive: true, force: true })));
});

async function scratch() {
  const root = await mkdtemp(join(tmpdir(), "zfb-lock-"));
  roots.push(root);
  return root;
}

function exitedPid(): number {
  const child = spawnSync(process.execPath, ["-e", ""]);
  expect(child.status).toBe(0);
  return child.pid as number;
}

async function writeLock(lock: string, owner: Record<string, unknown>) {
  await mkdir(lock);
  await writeFile(join(lock, OWNER_FILE), JSON.stringify(owner));
}

it("removes a lock it created when its owner cannot be written", async () => {
  const lock = join(await scratch(), ".zfb-packaging");
  // A BigInt cannot be serialized, standing in for a write that fails (a full disk).
  const self = { ...currentIdentity(), pidNamespace: 1n };
  await expect(
    acquirePackagingLock(lock, "zfb-adapter-cloudflare package", self),
  ).rejects.toThrow();
  await expect(stat(lock)).rejects.toMatchObject({ code: "ENOENT" });
  const held = await acquirePackagingLock(lock, "zfb-adapter-cloudflare package");
  await held.release();
});

describe("acquirePackagingLock", () => {
  it("creates the lock with its owner and removes it on release", async () => {
    const lock = join(await scratch(), ".zfb-packaging");
    const held = await acquirePackagingLock(lock, "test");
    const owner = JSON.parse(await readFile(join(lock, OWNER_FILE), "utf8"));
    expect(owner).toMatchObject({ pid: process.pid, tool: "test" });
    expect(held.tookOver).toBe(false);
    await held.release();
    await expect(stat(lock)).rejects.toMatchObject({ code: "ENOENT" });
  });

  it("takes over a lock whose owner process is gone", async () => {
    const lock = join(await scratch(), ".zfb-packaging");
    await writeLock(lock, {
      ...currentIdentity(),
      pid: exitedPid(),
      tool: "zfb build",
      token: "dead",
    });
    const held = await acquirePackagingLock(lock, "test");
    expect(held.tookOver).toBe(true);
    const owner = JSON.parse(await readFile(join(lock, OWNER_FILE), "utf8"));
    expect(owner.pid).toBe(process.pid);
    await held.release();
  });

  it("stops with the path and how to remove it when the owner is alive", async () => {
    const lock = join(await scratch(), ".zfb-packaging");
    await writeLock(lock, { ...currentIdentity(), tool: "zfb build", token: "live" });
    await expect(acquirePackagingLock(lock, "test")).rejects.toThrow(
      `locked by zfb build (process ${process.pid}) at ${lock}. Wait for it to finish. If no zfb build or package is running, remove ${lock}.`,
    );
  });

  it("never takes over a lock from another machine or container", async () => {
    const lock = join(await scratch(), ".zfb-packaging");
    const self = currentIdentity();
    await writeLock(lock, {
      ...self,
      host: `${self.host}-other`,
      pid: exitedPid(),
      tool: "zfb build",
      token: "x",
    });
    await expect(acquirePackagingLock(lock, "test")).rejects.toThrow(
      "another machine or container",
    );
    await rm(lock, { recursive: true });
    await writeLock(lock, {
      ...self,
      pidNamespace: "pid:[1]",
      pid: exitedPid(),
      tool: "zfb build",
      token: "x",
    });
    await expect(acquirePackagingLock(lock, "test")).rejects.toThrow(
      "another machine or container",
    );
  });

  it("never takes over a lock without a readable owner, such as one left by zfb 10.1.0", async () => {
    const lock = join(await scratch(), ".zfb-packaging");
    await mkdir(lock);
    await expect(acquirePackagingLock(lock, "test")).rejects.toThrow(
      `zfb 10.1.0 or earlier. If no zfb build or package is running, remove ${lock}.`,
    );
  });

  it("does not release a lock that another run has taken over since", async () => {
    const lock = join(await scratch(), ".zfb-packaging");
    const held = await acquirePackagingLock(lock, "test");
    await writeFile(
      join(lock, OWNER_FILE),
      JSON.stringify({ ...currentIdentity(), tool: "x", token: "other" }),
    );
    await held.release();
    await expect(stat(lock)).resolves.toBeTruthy();
  });

  it("lets exactly one of several concurrent runs take over a stale lock", async () => {
    const lock = join(await scratch(), ".zfb-packaging");
    await writeLock(lock, {
      ...currentIdentity(),
      pid: exitedPid(),
      tool: "zfb build",
      token: "dead",
    });
    const results = await Promise.allSettled(
      Array.from({ length: 8 }, () => acquirePackagingLock(lock, "test")),
    );
    const won = results.filter((result) => result.status === "fulfilled");
    expect(won).toHaveLength(1);
    for (const result of results) {
      if (result.status === "rejected") {
        expect(String(result.reason)).toMatch(/Cloudflare lock|Cloudflare output is locked/);
        expect(String(result.reason)).toContain("remove ");
      }
    }
  });

  it("lets exactly one of several concurrent processes take over a stale lock", async () => {
    const root = await scratch();
    const lock = join(root, ".zfb-packaging");
    await writeLock(lock, {
      ...currentIdentity(),
      pid: exitedPid(),
      tool: "zfb build",
      token: "dead",
    });
    const module = pathToFileURL(join(import.meta.dirname, "..", "packaging-lock.mjs")).href;
    // Every child holds its result until all have answered, so a winner
    // cannot exit early and leave a dead owner for a late starter.
    const script = `
      const { acquirePackagingLock } = await import(${JSON.stringify(module)});
      try {
        await acquirePackagingLock(${JSON.stringify(lock)}, "child");
        process.stdout.write("won\\n");
      } catch (error) {
        process.stdout.write("lost:" + error.message + "\\n");
      }
      process.stdin.resume();
      process.stdin.on("end", () => process.exit(0));`;
    const children = Array.from({ length: 6 }, () =>
      spawn(process.execPath, ["--input-type=module", "-e", script]),
    );
    const outputs = await Promise.all(
      children.map(
        (child) =>
          new Promise<string>((done, fail) => {
            let out = "";
            child.on("error", fail);
            child.stdout.on("data", (chunk) => {
              out += chunk;
              if (out.endsWith("\n")) done(out.trim());
            });
          }),
      ),
    );
    await Promise.all(
      children.map(
        (child) =>
          new Promise((done) => {
            child.on("close", done);
            child.stdin.end();
          }),
      ),
    );
    expect(outputs.filter((out) => out === "won")).toHaveLength(1);
    for (const out of outputs.filter((out) => out !== "won")) {
      expect(out).toMatch(/^lost:/);
      expect(out).toContain("remove ");
    }
  });
});

describe("cleanStaleStages", () => {
  it("removes left-over staging directories and keeps preserved ones", async () => {
    const parent = await scratch();
    await mkdir(join(parent, ".zfb-stage-dead"));
    await mkdir(join(parent, ".zfb-stage-kept"));
    await writeFile(join(parent, ".zfb-stage-kept", PRESERVED_MARKER), "");
    await mkdir(join(parent, "v1"));
    const result = await cleanStaleStages(parent, [".zfb-stage-"], join(parent, "v1"));
    expect((await readdir(parent)).sort()).toEqual([".zfb-stage-kept", "v1"]);
    expect(result.warnings).toEqual([]);
  });

  it("moves the only copy of the previous output back before removing its stage", async () => {
    const parent = await scratch();
    // Killed between moving v1 aside and moving the new output in.
    await mkdir(join(parent, ".zfb-stage-killed", "previous"), { recursive: true });
    await writeFile(join(parent, ".zfb-stage-killed", "previous", "marker"), "previous");
    // A preserved copy from zfb 10.1.0 carries no marker; it is restored the same way.
    const result = await cleanStaleStages(parent, [".zfb-stage-"], join(parent, "v1"));
    expect(await readFile(join(parent, "v1", "marker"), "utf8")).toBe("previous");
    expect((await readdir(parent)).sort()).toEqual(["v1"]);
    expect(result.restored).toEqual([join(parent, "v1")]);
  });

  it("restores a preserved copy too, and keeps a stale previous when the output exists", async () => {
    const parent = await scratch();
    await mkdir(join(parent, ".zfb-stage-kept", "previous"), { recursive: true });
    await writeFile(join(parent, ".zfb-stage-kept", PRESERVED_MARKER), "");
    await cleanStaleStages(parent, [".zfb-stage-"], join(parent, "v1"));
    expect((await readdir(parent)).sort()).toEqual(["v1"]);

    await mkdir(join(parent, ".zfb-stage-done", "previous"), { recursive: true });
    await writeFile(join(parent, ".zfb-stage-done", "previous", "marker"), "old");
    await writeFile(join(parent, "v1", "marker"), "new");
    await cleanStaleStages(parent, [".zfb-stage-"], join(parent, "v1"));
    expect(await readFile(join(parent, "v1", "marker"), "utf8")).toBe("new");
    expect((await readdir(parent)).sort()).toEqual(["v1"]);
  });

  it("warns and keeps a stage it cannot restore instead of failing", async () => {
    const parent = await scratch();
    await mkdir(join(parent, ".zfb-stage-killed", "previous"), { recursive: true });
    const unreachable = join(parent, "missing-parent", "v1");
    const result = await cleanStaleStages(parent, [".zfb-stage-"], unreachable);
    expect(result.warnings).toHaveLength(1);
    expect(result.warnings[0]).toContain(join(parent, ".zfb-stage-killed"));
    expect((await readdir(parent)).sort()).toEqual([".zfb-stage-killed"]);
  });
});
