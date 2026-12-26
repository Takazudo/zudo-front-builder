// Loaded through NODE_OPTIONS by the Windows clean-room suite. The smoke
// script's policy probe shells out to `gh` once per GitHub API read; spawning
// a stub process for each call is what still pushed the first loaded test
// over the 5 s hang guard after the bash-side stubs were made cheap.
import childProcess from "node:child_process";
import { appendFileSync } from "node:fs";
import { syncBuiltinESMExports } from "node:module";

function ghArgs(command, args) {
  const cmd = String(command).replaceAll("\\", "/");
  if (cmd === "gh" || cmd.endsWith("/gh") || cmd.endsWith("/gh.cmd") || cmd.endsWith("/gh.exe")) {
    return args ?? [];
  }
  if (Array.isArray(args) && args[0] && String(args[0]).replaceAll("\\", "/").endsWith("/gh")) {
    return args.slice(1);
  }
  return null;
}

function respond(args) {
  if (process.env.STUB_LOG) {
    appendFileSync(process.env.STUB_LOG, `gh ${args.join(" ")}\n`);
  }
  const path = args[1] || "";
  if (path.includes("/commits/")) {
    return '{"sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}\n';
  }
  if (path.includes("/contents/packages/zfb/package.json")) {
    return `{"encoding":"base64","content":"${process.env.STUB_SDK_MANIFEST}"}\n`;
  }
  if (path.includes("/git/trees/")) {
    if (process.env.STUB_POLICY_FAILURE === "true") {
      const error = new Error("gh api tree failed");
      error.status = 1;
      throw error;
    }
    if (process.env.STUB_SUSPENDED === "true") {
      return '{"tree":[{"path":"packages/zfb-slugify/package.json","type":"blob"},{"path":"release/npm-publication-policy.json","type":"blob","mode":"100644","sha":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}]}\n';
    }
    return '{"tree":[{"path":"packages/zfb-slugify/package.json","type":"blob"}]}\n';
  }
  if (path.includes("/git/blobs/")) {
    return `{"encoding":"base64","content":"${process.env.STUB_POLICY_BLOB}"}\n`;
  }
  const error = new Error(`fake gh: unsupported invocation ${JSON.stringify(args)}`);
  error.status = 1;
  throw error;
}

const original = childProcess.execFileSync;
childProcess.execFileSync = function execFileSync(command, args, options) {
  const intercepted = ghArgs(command, args);
  if (!intercepted) return original.call(this, command, args, options);
  return respond(intercepted);
};
syncBuiltinESMExports();
