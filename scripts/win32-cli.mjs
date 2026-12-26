// Resolve CLIs that Node cannot spawn by bare name on Windows (`pnpm`, `npm`,
// `gh` are `.cmd` shims or `.exe` files). `.cmd` files need `cmd.exe`; prefer a
// real `.exe` or a Node entry so callers never need `shell: true`.
import { execFileSync, spawnSync } from "node:child_process";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { delimiter, dirname, join } from "node:path";

function pathDirs(env = process.env) {
  return String(env.PATH ?? env.Path ?? "")
    .split(delimiter)
    .filter(Boolean);
}

/**
 * Walk PATH in directory order: in each directory try `name.exe`, then an
 * extensionless stub, then `name.cmd` / `name.bat`. Searching every `.exe`
 * first would skip a test stub and hit a later real `gh.exe` / `npm.exe`.
 */
function findWin32Cli(name, env = process.env) {
  for (const dir of pathDirs(env)) {
    const exe = join(dir, `${name}.exe`);
    if (existsSync(exe)) return { kind: "exe", path: exe };
    // Extensionless stubs (vitest PATH fixtures) must win over a later real
    // `.exe`. Node cannot spawn them directly; launch via bash or node.
    const bare = join(dir, name);
    if (existsSync(bare)) return { kind: "script", path: bare };
    for (const ext of [".cmd", ".bat"]) {
      const cmd = join(dir, `${name}${ext}`);
      if (existsSync(cmd)) return { kind: "cmd", path: cmd };
    }
  }
  return null;
}

function launchScript(scriptPath, args) {
  let shebang = "";
  try {
    shebang = readFileSync(scriptPath, "utf8").split(/\r?\n/, 1)[0] ?? "";
  } catch {
    shebang = "";
  }
  if (/\bnode\b/.test(shebang)) {
    return { command: process.execPath, args: [scriptPath, ...args] };
  }
  return { command: "bash", args: [bashPath(scriptPath), ...args] };
}

function quoteCmdArg(value) {
  const text = String(value);
  if (text.length > 0 && !/[\s"&<>|^()%!]/.test(text)) return text;
  return `"${text.replace(/"/g, '""')}"`;
}

function launchCmd(cmdPath, args, env) {
  const line = [cmdPath, ...args].map(quoteCmdArg).join(" ");
  return {
    command: env.ComSpec || "cmd.exe",
    args: ["/d", "/s", "/c", `"${line}"`],
    windowsVerbatimArguments: true,
  };
}

/**
 * Return `{ command, args }` that `spawnSync` / `execFileSync` can launch
 * without `shell: true`. On POSIX this is `{ command: name, args }`.
 */
export function cliLaunch(name, args = [], env = process.env) {
  if (process.platform !== "win32") return { command: name, args };

  if (name === "pnpm") {
    const execpath = env.npm_execpath;
    if (execpath && existsSync(execpath) && /\.(cjs|mjs|js)$/i.test(execpath)) {
      return { command: process.execPath, args: [execpath, ...args] };
    }
    const found = findWin32Cli("pnpm", env);
    if (found?.kind === "exe") return { command: found.path, args };
    if (found?.kind === "cmd") {
      const nested = join(dirname(found.path), "node_modules", "pnpm", "pnpm.exe");
      if (existsSync(nested)) return { command: nested, args };
      return launchCmd(found.path, args, env);
    }
    if (found?.kind === "script") return launchScript(found.path, args);
  }

  const found = findWin32Cli(name, env);
  if (found?.kind === "exe") return { command: found.path, args };
  if (found?.kind === "script") return launchScript(found.path, args);
  if (found?.kind === "cmd") return launchCmd(found.path, args, env);

  return { command: name, args };
}

export function spawnCli(name, args, options = {}) {
  const launch = cliLaunch(name, args, options.env ?? process.env);
  return spawnSync(launch.command, launch.args, {
    ...options,
    windowsVerbatimArguments: launch.windowsVerbatimArguments ?? options.windowsVerbatimArguments,
  });
}

export function execFileCli(name, args, options = {}) {
  const launch = cliLaunch(name, args, options.env ?? process.env);
  return execFileSync(launch.command, launch.args, {
    ...options,
    windowsVerbatimArguments: launch.windowsVerbatimArguments ?? options.windowsVerbatimArguments,
  });
}

let gnuTar;
function tarIsGnu() {
  if (gnuTar !== undefined) return gnuTar;
  const result = spawnSync("tar", ["--version"], { encoding: "utf8" });
  gnuTar = /GNU tar/i.test(`${result.stdout ?? ""}${result.stderr ?? ""}`);
  return gnuTar;
}

function tarPathArg(arg) {
  if (process.platform !== "win32") return arg;
  // Drive-letter paths: GNU tar treats `C:` as a remote host; `/` is accepted
  // by both GNU tar and bsdtar.
  if (/^[A-Za-z]:[\\/]/.test(arg) || arg.includes("\\")) return arg.replaceAll("\\", "/");
  return arg;
}

/** GNU tar on Windows treats `C:\...` as a remote host unless `--force-local`. */
export function tarArgs(args) {
  const converted = args.map(tarPathArg);
  if (process.platform === "win32" && tarIsGnu()) return ["--force-local", ...converted];
  return converted;
}

export function prependPath(dir, current = process.env.PATH) {
  return `${dir}${delimiter}${current ?? ""}`;
}

/** Git Bash treats `\` as an escape; fixture scripts should see POSIX paths. */
export function bashPath(filePath) {
  return String(filePath).replaceAll("\\", "/");
}

export function fixtureRel(root, cwd) {
  return cwd.slice(root.length + 1).replaceAll("\\", "/");
}

/** Node on Windows will not run an extensionless stub; add a `.cmd` shim. */
export function writeWin32CmdShim(binDir, name) {
  if (process.platform !== "win32") return;
  const stubFile = join(binDir, name);
  let shebang = "";
  try {
    shebang = readFileSync(stubFile, "utf8").split(/\r?\n/, 1)[0] ?? "";
  } catch {
    shebang = "";
  }
  const stub = bashPath(stubFile);
  const shim = /\bnode\b/.test(shebang)
    ? `@echo off\r\n"${process.execPath}" "${stub}" %*\r\n`
    : `@echo off\r\nbash "${stub}" %*\r\n`;
  writeFileSync(join(binDir, `${name}.cmd`), shim);
}
