#!/usr/bin/env node
// Start `zfb preview` for a packaged Cloudflare project, request one page and stop the server
// (#5200). Usage:
//   node scripts/cloudflare-preview-smoke.mjs --cwd <project> [--port 4329] [--path /]
//     [--expect "<html"] [--timeout-ms 180000]
// Exits 0 when the page answers 200 with a body that contains --expect, 1 otherwise.

import { spawn } from "node:child_process";
import { fileURLToPath } from "node:url";

export function parseArgs(argv) {
  const options = { cwd: "", port: 4329, path: "/", expect: "<html", timeoutMs: 180_000 };
  for (let index = 0; index < argv.length; index += 1) {
    const value = argv[index + 1];
    switch (argv[index]) {
      case "--cwd":
        options.cwd = value ?? "";
        break;
      case "--port":
        options.port = Number(value);
        break;
      case "--path":
        options.path = value ?? "/";
        break;
      case "--expect":
        options.expect = value ?? "";
        break;
      case "--timeout-ms":
        options.timeoutMs = Number(value);
        break;
      default:
        throw new Error(`unknown argument: ${argv[index]}`);
    }
    index += 1;
  }
  if (!options.cwd) throw new Error("--cwd is required");
  if (!Number.isInteger(options.port) || options.port <= 0)
    throw new Error("--port must be a port");
  if (!Number.isFinite(options.timeoutMs) || options.timeoutMs <= 0)
    throw new Error("--timeout-ms must be positive");
  if (!options.path.startsWith("/")) throw new Error("--path must start with /");
  return options;
}

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

async function main(argv) {
  const options = parseArgs(argv);
  const url = `http://localhost:${options.port}${options.path}`;
  const child = spawn("pnpm", ["exec", "zfb", "preview", "--port", String(options.port)], {
    cwd: options.cwd,
    detached: true,
    stdio: ["ignore", "inherit", "inherit"],
  });
  let exited = null;
  child.on("exit", (code, signal) => (exited = { code, signal }));
  const stop = async () => {
    if (exited) return;
    try {
      // oxlint-disable-next-line typescript/no-unsafe-unary-minus -- spawn succeeded, so pid is set
      process.kill(-child.pid, "SIGTERM");
    } catch {
      return;
    }
    for (let waited = 0; waited < 10_000 && !exited; waited += 200) await sleep(200);
    // oxlint-disable-next-line typescript/no-unsafe-unary-minus -- spawn succeeded, so pid is set
    if (!exited) process.kill(-child.pid, "SIGKILL");
  };

  const deadline = Date.now() + options.timeoutMs;
  let last = "no response";
  try {
    while (Date.now() < deadline) {
      if (exited)
        throw new Error(`zfb preview exited before answering (${JSON.stringify(exited)})`);
      try {
        const response = await fetch(url, { signal: AbortSignal.timeout(10_000) });
        const body = await response.text();
        if (response.status === 200 && body.includes(options.expect)) {
          console.log(`preview-smoke: GET ${options.path} -> 200 (${body.length} bytes)`);
          return 0;
        }
        last = `status ${response.status}, expected text ${body.includes(options.expect) ? "present" : "missing"}`;
      } catch (error) {
        last = String(error?.cause?.code ?? error);
      }
      await sleep(1000);
    }
    throw new Error(`no 200 from ${url} within ${options.timeoutMs} ms (last: ${last})`);
  } finally {
    await stop();
  }
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  main(process.argv.slice(2)).then(
    (code) => process.exit(code),
    (error) => {
      console.error(`preview-smoke: ${error.message}`);
      process.exit(1);
    },
  );
}
