// AUTO-LOADED by zfb-build's plugin runner (Phase B Sub 3 / issue #108,
// extended for the new `setup` hook in epic #253 / sub-issue #255, for
// the `previewMiddleware` hook + `"preview"` setup command in the
// Preview Parity epic #1541 / sub-issue #1542, for the
// `addVirtualModule` `watchFiles` option + forced `virtualLoad` reload
// in the Plugin Watch Hook epic #2166 / sub-issue #2167, and for global
// `console` redirection + directory `watchFiles` rejection in the
// Plugin Diagnostics & Hygiene epic #2368 / sub-issue #2373), and for
// the `watchDirectories` option (issue #4894).
// Do not edit unless you also update the Rust caller in
// `crates/zfb-build/src/plugin_runner.rs`.
//
// One long-lived Node subprocess that owns the user's plugin modules
// and dispatches lifecycle hooks. Communicates with the Rust parent
// over stdio with newline-delimited JSON messages.
//
// Protocol (one JSON object per stdin line):
//
//   { "id": <number>, "kind": "init", "plugins": [
//        { "module": "<file-url>", "name": "<display>", "options": {...} },
//        ...
//      ], "hookTimings"?: boolean }
//
//   { "id": <number>, "kind": "setup", "ctx": { "projectRoot", "scratchDir",
//        "command": "build" | "dev" | "preview", "config" } }
//        -- calls each plugin's `setup(ctx)`. ctx exposes
//           addAlias, addVirtualModule, injectRoute, addClientEntry. The host
//           accumulates raw registrations per plugin and replies
//           with `{ outputs: [{ plugin, registrations: [...] }] }`
//           so Rust can run conflict detection against canonical types.
//           Under `"preview"` (#1542) this same handler runs so
//           plugin-side state init happens, but the Rust caller
//           (`run_preview_setup`) never prefetches virtual modules or
//           translates the registries into V8 hooks — see that
//           function's doc comment for why.
//
//   { "id": <number>, "kind": "preBuild", "ctx": { "projectRoot",
//        "scratchDir", "outDir", "config" } }   -- runs preBuild on every plugin in order.
//        Never sent by the preview lifecycle (#1542 decision 3) —
//        `zfb preview` serves an already-built `dist/` and has no
//        `outDir` to (re)generate into.
//
//   { "id": <number>, "kind": "postBuild", "ctx": { ... } }
//
//   { "id": <number>, "kind": "devRegister", "ctx": {
//        "projectRoot", "scratchDir", "config" } }
//        -- calls each plugin's `devMiddleware(ctx)` and accumulates
//           registrations; reply contains the (path, handlerId) pairs.
//
//   { "id": <number>, "kind": "devInvoke", "handlerId": "<id>",
//        "request": {...} }
//        -- dispatches one HTTP request to a previously-registered
//           dev-middleware handler; reply contains the response.
//
//   { "id": <number>, "kind": "previewRegister", "ctx": {
//        "projectRoot", "scratchDir", "config" } }
//        -- #1542: calls each plugin's `previewMiddleware(ctx)` and
//           accumulates registrations; reply contains the (path,
//           handlerId) pairs. Distinct from `devRegister` — a plugin
//           declaring only `devMiddleware` gets NO registration here,
//           and vice versa (explicit per-mode opt-in, by design).
//
//   { "id": <number>, "kind": "previewInvoke", "handlerId": "<id>",
//        "request": {...} }
//        -- #1542: dispatches one HTTP request to a previously-
//           registered preview-middleware handler; reply contains the
//           response. Same wire shape as `devInvoke`.
//
//   { "id": <number>, "kind": "virtualLoad", "loaderId": "<id>",
//        "force"?: boolean }
//        -- invokes a virtual-module loader registered via setup's
//           addVirtualModule and returns the produced ESM source.
//           Loader output is cached after the first call so the same
//           specifier produces a byte-identical module on subsequent
//           imports, UNLESS the request carries `"force": true`
//           (#2167): that bypasses `virtualCache` and re-invokes the
//           loader, refreshing the memoised entry with the fresh
//           result. Meant for a loader whose `addVirtualModule`
//           registration also declared `{ watchFiles }` and needs a
//           re-read after one of those files changes on disk — wiring
//           an actual `zfb dev` watch that triggers this is a later
//           sub-issue; this host only implements the protocol.
//
//   { "id": <number>, "kind": "hookTimings" }
//        -- replies with `{ hooks: [{ plugin, hook, calls, ms }] }`: the
//           wall time spent inside each plugin's hooks so far, summed per
//           plugin and hook, in first-call order (`zfb build --timing`, #5199).
//           Empty unless `init` carried `"hookTimings": true`.
//
//   { "id": <number>, "kind": "shutdown" }
//
// Each command receives one reply on stdout, also newline-delimited:
//
//   { "id": <number>, "ok": true, "result": <opaque> }
//   { "id": <number>, "ok": false, "error": {
//        "plugin": "<name>", "hook": "<hook>", "message": "<text>" } }
//
// Logger calls (`ctx.logger.info|warn|error`) emit standalone messages
// with no `id` and no reply expected:
//
//   { "log": { "level": "info|warn|error", "plugin": "<name>",
//              "message": "<text>", "code"?: "plugin/class", "sourceId"?: "<id>",
//              "file"?: "<source>", "line"?: <1-based>, "byteColumn"?: <1-based UTF-8> } }
//
// An error reply (#5196) also carries `"expected": true` plus optional
// `file`, `line`, `byteColumn` and `cause` for an error branded with
// `Symbol.for("zfb.pluginUserError")`, and otherwise optional `stack`
// (the plugin's own frames) and `location` ({ file, line, column }) for a
// bug. `message` never contains the stack.
//
// When plugin code crashes the host (an uncaught exception, an unhandled
// rejection or `process.exit()`), the host writes one last envelope and
// exits; nothing follows it:
//
//   { "fatal": { "plugin": "<name>", "hook": "<hook>", "message": "<text>", ... } }
//
// All envelopes are line-delimited; the Rust side splits on `\n`. We
// take pains never to embed a literal newline in a payload (JSON
// stringification escapes them as `\n` inside strings). Each envelope
// also starts with a `\n`, so a partial line from a child process that
// inherited stdout cannot swallow it; the Rust side skips blank lines.

import { AsyncLocalStorage } from "node:async_hooks";
import { Console } from "node:console";
import { spawnSync } from "node:child_process";
import { statSync } from "node:fs";
import { isAbsolute } from "node:path";
import process from "node:process";
import readline from "node:readline";
import { Writable } from "node:stream";
import { fileURLToPath } from "node:url";

const { stdin, stdout, exit } = process;
// The protocol writes go through this captured function: plugin writes to
// `process.stdout` are turned into log envelopes below (#5196).
const writeProtocol = stdout.write.bind(stdout);
const initTraceEnabled = process.env.ZFB_PLUGIN_INIT_TRACE === "1";
const initTraceHostId = process.env.ZFB_PLUGIN_INIT_HOST_ID ?? "standalone";
const initTraceStart = performance.now();

// Only fixed phase names and module indexes go to stderr. In particular,
// never print the init request, module URL, options, or imported source.
function initTrace(id, phase) {
  if (!initTraceEnabled) return;
  process.stderr.write(
    `[zfb-plugin-init] host=${initTraceHostId} request=${id} role=child ` +
      `elapsed_ms=${Math.floor(performance.now() - initTraceStart)} phase=${phase}\n`,
  );
}

let plugins = []; // [{ module, name, options, mod }] after init.
const devHandlers = new Map(); // handlerId -> { plugin, handler }
// #1542: `previewMiddleware` gets its own handler map so its handler-id
// namespace never collides with `devMiddleware`'s (the two hooks also
// never run in the same process today — each `zfb` command spawns its
// own plugin host — but keeping the namespaces distinct costs nothing).
// The id *counter* itself is call-local (reset every register round) —
// see `registerMiddleware`'s `nextId` — so only the map needs to live
// at module scope.
const previewHandlers = new Map(); // handlerId -> { plugin, handler }

// `setup` hook state (#255). `virtualLoaders` is keyed by the same
// opaque loaderId the Rust side stores on each `VirtualModuleEntry`;
// `virtualCache` memoises the first invocation's result so a loader
// runs exactly once per build / per dev-host boot, matching the
// "loader runs exactly once" contract documented in the spec — amended
// in #2167 so a `virtualLoad` request carrying `force: true` bypasses
// this cache and refreshes the entry (see `handleVirtualLoad`).
const virtualLoaders = new Map(); // loaderId -> { plugin, loader }
const virtualCache = new Map(); // loaderId -> string (cached source)
let nextLoaderId = 0;
// #2167 codex review: serializes `virtualLoad` requests PER loaderId so
// two overlapping calls for the same loader (e.g. two forced reloads
// issued back-to-back as a watched file changes twice in quick
// succession) are always processed in receipt order. Without this, an
// earlier-started-but-later-resolving loader() call could overwrite
// `virtualCache` with a stale result after a newer call already landed
// the fresh one. Keyed by loaderId so unrelated virtual modules never
// block on each other. Holds the tail promise of each loader's queue;
// reset alongside `virtualLoaders`/`virtualCache` in `handleSetup`.
const virtualLoadQueues = new Map(); // loaderId -> Promise<void>, the queue tail

// Set once the host has reported a crash and is exiting: nothing may follow
// the `fatal` envelope (see `sendFatal`).
let fatalSent = false;

function send(envelope, callback) {
  if (fatalSent) return;
  // The leading newline ends any partial line a child process that inherited
  // our stdout left behind, so the envelope still parses on its own line
  // (#5196). The Rust reader skips blank lines.
  writeProtocol("\n" + JSON.stringify(envelope) + "\n", callback);
}

function sendOk(id, result) {
  send({ id, ok: true, result });
}

// Expected user errors carry this registered symbol (`PluginUserError` in
// `@takazudo/zfb/plugins`, or any error a plugin brands itself). A brand
// rather than `instanceof`, because a bundled plugin has its own class copy.
const USER_ERROR_BRAND = Symbol.for("zfb.pluginUserError");
const HOST_FILE = fileURLToPath(import.meta.url);

function safeString(value) {
  try {
    return String(value);
  } catch {
    return Object.prototype.toString.call(value);
  }
}

function isBranded(err) {
  try {
    return (
      err !== null &&
      (typeof err === "object" || typeof err === "function") &&
      err[USER_ERROR_BRAND] === true
    );
  } catch {
    return false;
  }
}

function positiveInt(value) {
  return Number.isInteger(value) && value > 0 && value <= 0xffffffff ? value : undefined;
}

// One stack frame of a plugin or of its dependencies. Frames of this host
// and of Node itself never point at code the user can change.
function isPluginFrame(line) {
  if (!/^\s+at /.test(line)) return false;
  return !line.includes(HOST_FILE) && !line.includes("plugin-host.mjs") && !/[( ]node:/.test(line);
}

function frameLocation(line) {
  const match = /\(?((?:file:\/\/)?[^()\s]+):(\d+):(\d+)\)?$/.exec(line.trim());
  if (!match) return undefined;
  let file = match[1];
  if (file.startsWith("file://")) {
    try {
      file = fileURLToPath(file);
    } catch {
      return undefined;
    }
  }
  if (!isAbsolute(file)) return undefined;
  return { file, line: Number(match[2]), column: Number(match[3]) };
}

function frameText(line) {
  return line.trim().replace(/file:\/\/[^()\s]+?(?=:\d+:\d+)/g, (url) => {
    try {
      return fileURLToPath(url);
    } catch {
      return url;
    }
  });
}

function describeCause(cause) {
  if (cause instanceof Error || (cause && typeof cause.message === "string")) {
    try {
      return `${cause.name ?? "Error"}: ${cause.message}`;
    } catch {
      return safeString(cause);
    }
  }
  return safeString(cause);
}

// The `error` object of a failed reply. A branded user error sends its
// message and location only. Anything else is a bug in the plugin: it sends
// the message, the plugin's own stack frames, and the first of them as the
// location (#5196).
function errorPayload(plugin, hook, err) {
  if (isBranded(err)) {
    const payload = { plugin, hook, message: safeString(err.message ?? ""), expected: true };
    if (typeof err.file === "string" && err.file.length > 0) payload.file = err.file;
    const line = positiveInt(err.line);
    if (line !== undefined) payload.line = line;
    const byteColumn = positiveInt(err.byteColumn);
    if (byteColumn !== undefined) payload.byteColumn = byteColumn;
    if (err.cause !== undefined) payload.cause = describeCause(err.cause);
    return payload;
  }
  let stack;
  try {
    stack = err && typeof err.stack === "string" ? err.stack : undefined;
  } catch {
    stack = undefined;
  }
  let message;
  const frames = [];
  if (stack) {
    const lines = stack.split("\n");
    const firstFrame = lines.findIndex((line) => /^\s+at /.test(line));
    const header = firstFrame === -1 ? lines : lines.slice(0, firstFrame);
    message = header.join("\n");
    if (firstFrame !== -1) {
      for (const line of lines.slice(firstFrame)) {
        if (isPluginFrame(line)) frames.push(line);
      }
    }
  }
  if (!message) {
    message = err && typeof err.message === "string" ? err.message : safeString(err);
  }
  const payload = { plugin, hook, message };
  if (frames.length > 0) {
    payload.stack = frames.map(frameText);
    const location = frameLocation(frames[0]);
    if (location !== undefined) payload.location = location;
  }
  return payload;
}

function sendErr(id, plugin, hook, err) {
  const reply = { id, ok: false, error: errorPayload(plugin, hook, err) };
  if (hook === "init" && initTraceEnabled) {
    initTrace(id, "reply_write_start");
    send(reply, () => initTrace(id, "reply_write_complete"));
  } else {
    send(reply);
  }
}

// #2373: attributes every `console.*` call made while a plugin's code is
// on the stack back to that plugin. The host processes hook calls and
// dev/preview requests concurrently, so a mutable "current plugin"
// variable would misattribute logs from overlapping calls — an
// AsyncLocalStorage context (entered by `runAsPlugin` below around
// every plugin module import, hook invocation, virtual-module loader,
// and per-request middleware handler) follows the actual async call
// chain instead. `getStore()` is undefined outside any such context
// (host bootstrap, the readline loop itself), hence the "plugin-host"
// fallback.
const pluginContext = new AsyncLocalStorage();

function currentPluginLabel() {
  return pluginContext.getStore()?.plugin ?? "plugin-host";
}

// The plugin code that ran last, for a crash whose async context is lost.
let lastPluginContext;

// Runs `fn` with `pluginName` attributed to any `console.*` call it (or
// anything it awaits) makes. `fn` may be sync or async; its return
// value (including a pending Promise) passes through unchanged. `hook`
// names the hook for a later crash report (#5196).
function runAsPlugin(pluginName, hook, fn) {
  const store = { plugin: pluginName, hook };
  lastPluginContext = store;
  if (!hookTimingsEnabled) return pluginContext.run(store, fn);
  const started = performance.now();
  let result;
  try {
    result = pluginContext.run(store, fn);
  } catch (err) {
    recordHookTime(pluginName, hook, started);
    throw err;
  }
  if (result !== null && typeof result?.then === "function") {
    return Promise.resolve(result).finally(() => recordHookTime(pluginName, hook, started));
  }
  recordHookTime(pluginName, hook, started);
  return result;
}

// Wall time inside each plugin's hooks, keyed by plugin and hook, for the
// `hookTimings` request. A hook that awaits includes the time it waited.
// Measured only when `init` asks for it (`zfb build --timing`).
let hookTimingsEnabled = false;
const hookTimes = new Map();

// The module is loaded under its config name; once it declares its own
// name, its load time is listed under that name like its other hooks.
// Two modules may declare the same name; their load times are added up.
function renameHookTimes(from, to) {
  const entry = hookTimes.get(JSON.stringify([from, "init"]));
  if (entry === undefined || from === to) return;
  hookTimes.delete(JSON.stringify([from, "init"]));
  const key = JSON.stringify([to, "init"]);
  const existing = hookTimes.get(key);
  if (existing === undefined) {
    entry.plugin = String(to);
    hookTimes.set(key, entry);
  } else {
    existing.calls += entry.calls;
    existing.ms += entry.ms;
  }
}

function recordHookTime(plugin, hook, started) {
  const key = JSON.stringify([plugin, hook]);
  let entry = hookTimes.get(key);
  if (entry === undefined) {
    entry = { plugin: String(plugin), hook, calls: 0, ms: 0 };
    hookTimes.set(key, entry);
  }
  entry.calls += 1;
  entry.ms += performance.now() - started;
}

// Backs the `Console` instance below: one `Writable` per stream side,
// forwarding every write as a `{log:...}` envelope through the same
// `send()` the rest of the host uses, instead of letting it hit the
// real stdout/stderr (stdout is the JSON-RPC channel to the Rust
// parent — a raw plugin `console.log` write there would corrupt the
// protocol; that hazard is the reason this redirection exists).
function makeEnvelopeStream(level) {
  return new Writable({
    write(chunk, _encoding, callback) {
      const text = chunk.toString();
      // `Console` always appends exactly one trailing "\n" per call;
      // strip only that one so a message ending in a blank line isn't
      // silently altered.
      const message = text.endsWith("\n") ? text.slice(0, -1) : text;
      send({ log: { level, plugin: currentPluginLabel(), message } });
      callback();
    },
  });
}

// Replaces the global `console` at host startup with a `Console`
// instance built over the envelope streams above. A stream-backed
// `Console` covers the FULL console API (`log`, `info`, `warn`,
// `error`, `dir`, `table`, `trace`, `assert`, `timeEnd`, ...) — every
// method funnels through `stdout`/`stderr` internally, so nothing needs
// patching method-by-method. `console.log`/`info`/`dir`/`table`/...
// write to the `stdout` stream (mapped to level "info"); `warn`/
// `error`/`trace`/`assert`/... write to `stderr` (mapped to "error").
globalThis.console = new Console({
  stdout: makeEnvelopeStream("info"),
  stderr: makeEnvelopeStream("error"),
});

// #5196: a raw `process.stdout.write` from a plugin would land in the
// middle of the protocol and corrupt the next reply. Send it as the same
// ZB006 `plugin-host:stdout` warning a complete stray line has always been.
process.stdout.write = function writePluginStdout(chunk, encoding, callback) {
  const done = typeof encoding === "function" ? encoding : callback;
  let text;
  if (typeof chunk === "string") {
    text = chunk;
  } else {
    try {
      text = Buffer.from(chunk).toString(typeof encoding === "string" ? encoding : "utf8");
    } catch {
      text = safeString(chunk);
    }
  }
  const message = text.endsWith("\n") ? text.slice(0, -1) : text;
  if (message.length > 0) {
    send({
      log: {
        level: "warn",
        plugin: currentPluginLabel(),
        message,
        code: "ZB006",
        sourceId: "plugin-host:stdout",
      },
    });
  }
  if (typeof done === "function") process.nextTick(done);
  return true;
};

// #5196: a crash outside a hook's promise (a late throw in a timer, an
// unhandled rejection, or `process.exit()` in plugin code) still names the
// plugin and the hook. The host sends one `fatal` envelope and exits; the
// Rust side uses it for every reply that will now never come.
function sendFatal(error, code) {
  if (fatalSent) return;
  fatalSent = true;
  writeProtocol("\n" + JSON.stringify({ fatal: error }) + "\n", () => exit(code));
}

function crashContext() {
  return pluginContext.getStore() ?? lastPluginContext ?? { plugin: "plugin-host", hook: "(none)" };
}

process.on("uncaughtException", (err) => {
  const { plugin, hook } = crashContext();
  sendFatal(errorPayload(plugin, hook, err), 1);
});
process.on("unhandledRejection", (reason) => {
  const { plugin, hook } = crashContext();
  sendFatal(errorPayload(plugin, hook, reason), 1);
});

process.exit = function exitFromPlugin(code) {
  const store = pluginContext.getStore();
  if (store === undefined) return exit(code);
  const call = new Error("process.exit");
  const payload = errorPayload(store.plugin, store.hook, call);
  payload.message =
    `the plugin called process.exit(${code === undefined ? "" : safeString(code)}); ` +
    "throw an error to stop the build instead";
  const exitCode = Number.isInteger(code) && code !== 0 ? code : 1;
  sendFatal(payload, exitCode);
  // Plugin code after the call must not keep running while the reply flushes.
  throw new Error("process.exit() was called by a plugin");
};

// #4894: validate and deep-copy `addVirtualModule`'s `watchDirectories`.
// Each root must exist as an absolute directory when `setup` runs; globs
// are root-relative and `/`-separated (Rust compiles them and reports
// syntax errors). The copy keeps a later mutation of the caller's objects
// from changing the registration, which is serialized after `setup` ends.
function validateWatchDirectories(value) {
  const prefix = "addVirtualModule: `options.watchDirectories`";
  if (!Array.isArray(value)) {
    throw new Error(`${prefix} must be an array of { path, include?, exclude? } objects`);
  }
  return value.map((entry) => {
    if (entry === null || typeof entry !== "object" || Array.isArray(entry)) {
      throw new Error(`${prefix} entries must be objects (got ${JSON.stringify(entry)})`);
    }
    const { path, include, exclude } = entry;
    if (typeof path !== "string" || path.length === 0) {
      throw new Error(`${prefix} entry \`path\` must be a non-empty string`);
    }
    if (!isAbsolute(path)) {
      throw new Error(
        `${prefix} entry \`path\` must be absolute (got ${JSON.stringify(path)}); ` +
          "zfb does not resolve watchDirectories against the project root",
      );
    }
    let rootStat;
    try {
      rootStat = statSync(path);
    } catch (err) {
      if (err?.code !== "ENOENT" && err?.code !== "ENOTDIR") throw err;
    }
    if (rootStat === undefined) {
      throw new Error(
        `${prefix} root ${JSON.stringify(path)} does not exist; create the directory before setup`,
      );
    }
    if (!rootStat.isDirectory()) {
      throw new Error(`${prefix} root ${JSON.stringify(path)} is not a directory`);
    }
    const copyPatterns = (patterns, key) => {
      if (!Array.isArray(patterns)) {
        throw new Error(`${prefix} entry \`${key}\` must be an array of glob strings`);
      }
      for (const pattern of patterns) {
        if (typeof pattern !== "string" || pattern.length === 0) {
          throw new Error(
            `${prefix} entry \`${key}\` must contain non-empty strings (got ${JSON.stringify(pattern)})`,
          );
        }
        if (pattern.startsWith("/")) {
          throw new Error(
            `${prefix} glob ${JSON.stringify(pattern)} is absolute; patterns are relative to the root`,
          );
        }
        if (/^[A-Za-z]:(\/|\\|$)/.test(pattern)) {
          throw new Error(
            `${prefix} glob ${JSON.stringify(pattern)} starts with a drive letter; patterns are relative to the root`,
          );
        }
        for (let i = 0; i < pattern.length; i++) {
          if (pattern[i] !== "\\") continue;
          // Mirrors ESCAPABLE in crates/zfb-build/src/plugin_watch_dirs.rs.
          if (i + 1 >= pattern.length || !"*?[]{}\\,!-^".includes(pattern[i + 1])) {
            throw new Error(
              `${prefix} glob ${JSON.stringify(pattern)} has a backslash that escapes no glob metacharacter; ` +
                "separate segments with `/`, and escape a literal metacharacter as `\\[` or `[[]`",
            );
          }
          i++;
        }
        const segments = pattern.split("/");
        if (segments.includes("..")) {
          throw new Error(`${prefix} glob ${JSON.stringify(pattern)} contains a \`..\` segment`);
        }
        if (segments.includes(".")) {
          throw new Error(
            `${prefix} glob ${JSON.stringify(pattern)} contains a \`.\` segment, which never matches`,
          );
        }
        if (segments.includes("")) {
          throw new Error(
            `${prefix} glob ${JSON.stringify(pattern)} has an empty segment (\`//\` or a trailing \`/\`), which never matches`,
          );
        }
      }
      return patterns.slice();
    };
    let includeCopy = null;
    if (include !== undefined) {
      includeCopy = copyPatterns(include, "include");
      for (const pattern of includeCopy) {
        if (pattern.split("/").includes(".git")) {
          throw new Error(
            `${prefix} glob ${JSON.stringify(pattern)} targets \`.git\`, whose files never refresh a loader`,
          );
        }
      }
      if (includeCopy.length === 0) {
        throw new Error(
          `${prefix} entry \`include\` must not be empty; omit it to match every file below the root`,
        );
      }
    }
    const excludeCopy = exclude === undefined ? [] : copyPatterns(exclude, "exclude");
    return { path, include: includeCopy, exclude: excludeCopy };
  });
}

function makeLogger(pluginName) {
  const log = (level, msg, diagnostic) => {
    // Only additive diagnostic fields cross this boundary. A metadata object
    // cannot override the owning plugin, log level, or message.
    const fields = {};
    for (const key of ["code", "sourceId", "file"]) {
      if (typeof diagnostic?.[key] === "string") fields[key] = diagnostic[key];
    }
    for (const key of ["line", "byteColumn"]) {
      const value = diagnostic?.[key];
      if (Number.isInteger(value) && value > 0 && value <= 0xffffffff) fields[key] = value;
    }
    send({ log: { level, plugin: pluginName, message: String(msg), ...fields } });
  };
  return {
    info(msg, diagnostic) {
      log("info", msg, diagnostic);
    },
    warn(msg, diagnostic) {
      log("warn", msg, diagnostic);
    },
    error(msg, diagnostic) {
      log("error", msg, diagnostic);
    },
  };
}

// #5196: an ESM SyntaxError from `import()` has no file or line. For a
// plain JS plugin file, `node --check` reports both (it parses only).
function syntaxErrorLocation(specifier, err) {
  if (!(err instanceof SyntaxError) || typeof specifier !== "string") return undefined;
  if (!specifier.startsWith("file:") || !/\.[cm]?js$/.test(specifier)) return undefined;
  let file;
  try {
    file = fileURLToPath(specifier);
  } catch {
    return undefined;
  }
  const check = spawnSync(process.execPath, ["--check", file], { encoding: "utf8" });
  if (check.status === 0 || typeof check.stderr !== "string") return undefined;
  const lines = check.stderr.split(/\r?\n/);
  const head = /^(.*):(\d+)$/.exec(lines[0] ?? "");
  if (!head || head[1] !== file) return undefined;
  const caret = (lines[2] ?? "").indexOf("^");
  return { file, line: Number(head[2]), column: caret === -1 ? 1 : caret + 1 };
}

const HOOK_NAMES = ["setup", "preBuild", "postBuild", "devMiddleware", "previewMiddleware"];

function editDistance(a, b) {
  const row = Array.from({ length: b.length + 1 }, (_, i) => i);
  for (let i = 1; i <= a.length; i++) {
    let prev = row[0];
    row[0] = i;
    for (let j = 1; j <= b.length; j++) {
      const next = row[j];
      row[j] = Math.min(row[j] + 1, row[j - 1] + 1, prev + (a[i - 1] === b[j - 1] ? 0 : 1));
      prev = next;
    }
  }
  return row[b.length];
}

// #5196: a misspelled hook would never run. Warn about a function whose
// name is close to a hook name; other helper methods stay quiet.
function warnUnknownHooks(pluginName, def) {
  for (const key of Object.keys(def)) {
    if (HOOK_NAMES.includes(key) || typeof def[key] !== "function") continue;
    const hook = HOOK_NAMES.find(
      (name) => name.toLowerCase() === key.toLowerCase() || editDistance(name, key) <= 2,
    );
    if (hook === undefined) continue;
    send({
      log: {
        level: "warn",
        plugin: pluginName,
        code: "ZB034",
        message: `\`${key}\` is not a plugin hook and is never called; did you mean \`${hook}\`?`,
      },
    });
  }
}

async function handleInit(id, msg) {
  // Load every plugin module up front. A failure on any one is fatal —
  // the build cannot run with a partially-initialised plugin set.
  plugins = [];
  hookTimingsEnabled = msg.hookTimings === true;
  for (const [index, entry] of (msg.plugins ?? []).entries()) {
    let mod;
    try {
      initTrace(id, `import_${index}_start`);
      mod = await runAsPlugin(entry.name ?? entry.module, "init", () => import(entry.module));
      initTrace(id, `import_${index}_end`);
    } catch (err) {
      initTrace(id, `import_${index}_failed`);
      const reply = {
        id,
        ok: false,
        error: errorPayload(entry.name ?? entry.module, "init", err),
      };
      const location = syntaxErrorLocation(entry.module, err);
      if (location !== undefined) reply.error.location = location;
      if (initTraceEnabled) {
        initTrace(id, "reply_write_start");
        send(reply, () => initTrace(id, "reply_write_complete"));
      } else {
        send(reply);
      }
      return;
    }
    const def = mod && mod.default;
    if (!def || typeof def !== "object") {
      sendErr(
        id,
        entry.name ?? entry.module,
        "init",
        new Error(
          `plugin module ${entry.module} must \`export default\` a ZfbPlugin object (got ${typeof def})`,
        ),
      );
      return;
    }
    warnUnknownHooks(def.name ?? entry.name ?? entry.module, def);
    if (def.name !== undefined) renameHookTimes(entry.name ?? entry.module, def.name);
    plugins.push({
      module: entry.module,
      // Prefer the plugin's self-declared name; fall back to the
      // user-config name; finally the module specifier itself.
      name: def.name ?? entry.name ?? entry.module,
      options: entry.options ?? {},
      mod: def,
    });
  }
  initTrace(id, "reply_write_start");
  send({ id, ok: true, result: { loaded: plugins.length } }, () =>
    initTrace(id, "reply_write_complete"),
  );
}

async function runBuildHook(id, hookName, ctx) {
  // Run sequentially so plugin order in zfb.config.ts is meaningful
  // (later plugins can rely on earlier ones having finished). One
  // throw aborts the whole hook with a PluginError-shaped payload.
  for (const p of plugins) {
    const fn = p.mod[hookName];
    if (typeof fn !== "function") continue;
    const hookCtx = {
      projectRoot: ctx.projectRoot,
      scratchDir: ctx.scratchDir,
      outDir: ctx.outDir,
      config: ctx.config,
      options: p.options,
      logger: makeLogger(p.name),
    };
    // Thread the routes manifest through when present (#262). The Rust
    // side omits the field on preBuild so `ctx.routes` is undefined there.
    if (ctx.routes !== undefined && ctx.routes !== null) {
      hookCtx.routes = ctx.routes;
    }
    try {
      await runAsPlugin(p.name, hookName, () => fn.call(p.mod, hookCtx));
    } catch (err) {
      sendErr(id, p.name, hookName, err);
      return;
    }
  }
  sendOk(id, { ran: plugins.length });
}

async function handleSetup(id, msg) {
  // Reset accumulated state so a config reload (future feature)
  // doesn't surface stale loaders / routes from the previous run.
  virtualLoaders.clear();
  virtualCache.clear();
  virtualLoadQueues.clear();
  nextLoaderId = 0;
  const command = msg.ctx && msg.ctx.command;
  if (command !== "build" && command !== "dev" && command !== "preview") {
    // #1542: "preview" joins "build"/"dev" as a valid setup command —
    // `run_preview_setup` (Rust) sends this same "setup" message kind
    // with ctx.command === "preview" so plugin-side state init runs;
    // it just never prefetches virtual modules or translates the
    // registries into V8 hooks afterward.
    sendErr(
      id,
      "(host)",
      "setup",
      new Error(
        `setup ctx.command must be "build", "dev", or "preview" (got ${JSON.stringify(command)})`,
      ),
    );
    return;
  }
  const outputs = [];
  for (const p of plugins) {
    const fn = p.mod.setup;
    if (typeof fn !== "function") {
      // Silent no-op for plugins without `setup`. Still emit an
      // empty entry so the Rust side can reason about declaration
      // order if it wants to (it doesn't today, but the wire shape
      // stays simpler and the cost is negligible).
      outputs.push({ plugin: p.name, registrations: [] });
      continue;
    }
    const registrations = [];
    // Closed surface: only the four declared methods. We deliberately
    // do NOT expose addRemarkPlugin / addRehypePlugin / addMarkdownVisitor —
    // markdown extension is closed in v1 (see big-plan §B1 rationale).
    const ctx = {
      command,
      projectRoot: msg.ctx.projectRoot,
      scratchDir: msg.ctx.scratchDir,
      config: msg.ctx.config,
      options: p.options,
      logger: makeLogger(p.name),
      addAlias(from, to) {
        if (typeof from !== "string" || from.length === 0) {
          throw new Error(
            `addAlias: \`from\` must be a non-empty string (got ${JSON.stringify(from)})`,
          );
        }
        if (typeof to !== "string" || to.length === 0) {
          throw new Error(
            `addAlias: \`to\` must be a non-empty string (got ${JSON.stringify(to)})`,
          );
        }
        registrations.push({ kind: "alias", from, to });
      },
      addVirtualModule(specifier, loader, options) {
        if (typeof specifier !== "string" || specifier.length === 0) {
          throw new Error(
            `addVirtualModule: \`specifier\` must be a non-empty string (got ${JSON.stringify(specifier)})`,
          );
        }
        if (typeof loader !== "function") {
          throw new Error(
            `addVirtualModule: \`loader\` must be a function returning a string or Promise<string> (got ${typeof loader})`,
          );
        }
        // #2167: optional third arg `{ watchFiles }` — extra filesystem
        // paths a `zfb dev` watcher should track on this loader's behalf,
        // for a loader whose output depends on files it reads directly
        // (e.g. via node:fs) rather than static ESM imports the dev
        // bundler would otherwise notice on its own. Absolute-only is
        // enforced HERE, host-side, mirroring `extraWatchPaths`'s
        // absolute-only rule (`crates/zfb/src/config.rs`'s
        // `validate_config`) — unlike `addAlias`/`injectRoute`/
        // `addClientEntry` paths, `watchFiles` entries are never resolved
        // against the project root downstream, so a relative entry would
        // have no defined base directory to resolve against.
        let watchFiles = [];
        let watchDirectories = [];
        if (options != null) {
          if (typeof options !== "object") {
            throw new Error(
              `addVirtualModule: \`options\` must be an object (got ${JSON.stringify(options)})`,
            );
          }
          if (options.watchFiles !== undefined) {
            if (!Array.isArray(options.watchFiles)) {
              throw new Error(
                `addVirtualModule: \`options.watchFiles\` must be an array of absolute path strings (got ${typeof options.watchFiles})`,
              );
            }
            for (const entry of options.watchFiles) {
              if (typeof entry !== "string" || entry.length === 0) {
                throw new Error(
                  `addVirtualModule: \`options.watchFiles\` entries must be non-empty strings (got ${JSON.stringify(entry)})`,
                );
              }
              if (!isAbsolute(entry)) {
                throw new Error(
                  `addVirtualModule: \`options.watchFiles\` entries must be absolute paths ` +
                    `(got ${JSON.stringify(entry)}); zfb does not resolve watchFiles against the project root`,
                );
              }
              // #2373: a directory entry is silently accepted but
              // permanently inert downstream — the Rust side registers
              // a NON-recursive file-parent watch and matches ownership
              // by exact path, so nothing under the directory is ever
              // watched. Reject it here rather than let it compile and
              // do nothing. A NOT-YET-EXISTING path is fine (watchFiles
              // may legitimately name a file that will be created
              // later), so this check only fires once the path exists.
              // One `statSync` rather than an `existsSync` + `statSync`
              // pair: a concurrent delete between the two would make the
              // second call throw ENOENT and abort plugin setup over a path
              // that is merely absent, which is valid.
              let entryStat;
              try {
                entryStat = statSync(entry);
              } catch (err) {
                if (err?.code !== "ENOENT") throw err;
              }
              if (entryStat?.isDirectory()) {
                throw new Error(
                  `addVirtualModule: \`options.watchFiles\` entries must be files ` +
                    `(got ${JSON.stringify(entry)}); directories are not watched recursively ` +
                    "(declare a directory with `watchDirectories` instead)",
                );
              }
            }
            // Copy rather than alias the caller's array (codex review,
            // #2167): the registration is only serialized at the end of
            // the whole `setup` round, so an aliased reference would let
            // a plugin that reuses/mutates the same array across
            // multiple `addVirtualModule` calls (or mutates it after
            // registering, bypassing the validation above) silently
            // corrupt an already-registered entry's watchFiles.
            watchFiles = options.watchFiles.slice();
          }
          if (options.watchDirectories !== undefined) {
            watchDirectories = validateWatchDirectories(options.watchDirectories);
          }
        }
        const loaderId = `v${nextLoaderId++}`;
        virtualLoaders.set(loaderId, { plugin: p.name, specifier, loader });
        registrations.push({
          kind: "virtualModule",
          specifier,
          loaderId,
          watchFiles,
          watchDirectories,
        });
      },
      injectRoute(pattern, entrypoint, opts) {
        if (typeof pattern !== "string" || !pattern.startsWith("/")) {
          throw new Error(
            `injectRoute: \`pattern\` must be a string starting with "/" (got ${JSON.stringify(pattern)})`,
          );
        }
        // Reject obvious malformed patterns up front so the routers
        // don't have to: consecutive slashes are almost always a typo,
        // and empty bracket segments ([] / [...]) are not valid in the
        // pages/ grammar.
        //
        // A preset may register "/" in both `zfb dev` and `zfb build`. The
        // downstream route resolver gives a matching user `pages/` route
        // precedence, including `pages/index` over an injected root. Without
        // a user index, the injected root is staged and rendered in either
        // mode. Dev request dispatch also leaves devMiddleware ahead of the
        // injected fallback for user-owned routes.
        if (pattern.includes("//")) {
          throw new Error(
            `injectRoute: \`pattern\` must not contain consecutive slashes (got ${JSON.stringify(pattern)})`,
          );
        }
        if (/\[\]|\[\.\.\.\]/.test(pattern)) {
          throw new Error(
            `injectRoute: \`pattern\` has an empty parameter segment (got ${JSON.stringify(pattern)})`,
          );
        }
        if (typeof entrypoint !== "string" || entrypoint.length === 0) {
          throw new Error(
            `injectRoute: \`entrypoint\` must be a non-empty string (got ${JSON.stringify(entrypoint)})`,
          );
        }
        // Optional third arg: `{ prerender?: boolean }` (#1193). The
        // prerender hint is build-only metadata (it controls whether the
        // overlay module inlines `export const prerender = …`); a dev
        // injectRoute may pass it harmlessly. Anything other than a
        // boolean (or absent) is rejected so a typo surfaces early.
        let prerender;
        if (opts != null) {
          if (typeof opts !== "object") {
            throw new Error(
              `injectRoute: \`opts\` must be an object (got ${JSON.stringify(opts)})`,
            );
          }
          if (opts.prerender !== undefined) {
            if (typeof opts.prerender !== "boolean") {
              throw new Error(
                `injectRoute: \`opts.prerender\` must be a boolean (got ${JSON.stringify(opts.prerender)})`,
              );
            }
            prerender = opts.prerender;
          }
        }
        registrations.push({ kind: "injectRoute", pattern, entrypoint, prerender });
      },
      addClientEntry(entrypoint) {
        if (typeof entrypoint !== "string" || entrypoint.length === 0) {
          throw new Error(
            `addClientEntry: \`entrypoint\` must be a non-empty string (got ${JSON.stringify(entrypoint)})`,
          );
        }
        // #1191 review [9]: enforce the `*.client.{ts,tsx,js,jsx}` convention
        // up front (the Rust accumulator re-validates via
        // `zfb_types::is_client_script_file` — these literals mirror
        // `crates/zfb-types/src/client_scripts.rs`, the contract's home).
        // Reject early so a preset author's typo surfaces here with the
        // entrypoint they wrote, not as an invented asset name downstream.
        const base = entrypoint.split(/[\\/]/).pop() ?? "";
        const isClientScript = ["ts", "tsx", "js", "jsx"].some((ext) => {
          const suffix = `.client.${ext}`;
          return base.endsWith(suffix) && base.length > suffix.length;
        });
        if (!isClientScript) {
          throw new Error(
            `addClientEntry: \`entrypoint\` must point to a *.client.{ts,tsx,js,jsx} file ` +
              `(the .client. infix is required and the stem before it must be non-empty); ` +
              `got ${JSON.stringify(entrypoint)}`,
          );
        }
        registrations.push({ kind: "addClientEntry", entrypoint });
      },
    };
    try {
      await runAsPlugin(p.name, "setup", () => fn.call(p.mod, ctx));
    } catch (err) {
      sendErr(id, p.name, "setup", err);
      return;
    }
    outputs.push({ plugin: p.name, registrations });
  }
  sendOk(id, { outputs });
}

async function handleVirtualLoad(id, msg) {
  const entry = virtualLoaders.get(msg.loaderId);
  if (!entry) {
    sendErr(
      id,
      "(unknown)",
      "setup",
      new Error(
        `virtualLoad: unknown loaderId ${JSON.stringify(msg.loaderId)} (was setup re-run?)`,
      ),
    );
    return;
  }
  // Serialize on the per-loaderId queue (codex review, #2167) so an
  // overlapping call for the SAME loader can never resolve out of
  // order and clobber `virtualCache` with a stale result. `.catch` on
  // the previous tail keeps one failed load from wedging the queue for
  // every subsequent request against this loaderId.
  const previous = virtualLoadQueues.get(msg.loaderId) ?? Promise.resolve();
  const next = previous.catch(() => {}).then(() => runVirtualLoad(id, msg, entry));
  virtualLoadQueues.set(msg.loaderId, next);
  await next;
}

function loaderHook(entry) {
  return `virtual module ${JSON.stringify(entry.specifier)}`;
}

async function runVirtualLoad(id, msg, entry) {
  // First-call wins: subsequent invocations return the memoised
  // source string verbatim. Matches the "loader runs exactly once
  // per build" contract from #255 and the cache check in the V8 host
  // (#260) / esbuild plugin (#261).
  //
  // #2167 amendment: `force: true` bypasses this cache-hit and falls
  // through to re-invoke the loader below, refreshing the memoised
  // entry with the fresh result. The "exactly once" contract now reads
  // "exactly once, unless a forced reload was explicitly requested".
  // Running inside the per-loaderId queue above guarantees this whole
  // check-then-refresh sequence never races another call for the same
  // loaderId.
  const force = msg.force === true;
  if (!force && virtualCache.has(msg.loaderId)) {
    sendOk(id, { source: virtualCache.get(msg.loaderId) });
    return;
  }
  let source;
  try {
    source = await runAsPlugin(entry.plugin, loaderHook(entry), () => entry.loader());
  } catch (err) {
    sendErr(id, entry.plugin, loaderHook(entry), err);
    return;
  }
  if (typeof source !== "string") {
    sendErr(
      id,
      entry.plugin,
      loaderHook(entry),
      new Error(`virtual module loader must return a string (got ${typeof source})`),
    );
    return;
  }
  virtualCache.set(msg.loaderId, source);
  sendOk(id, { source });
}

// Shared implementation behind `devRegister` / `previewRegister` (#1542).
// `hookName` selects which plugin-module method to call ("devMiddleware"
// or "previewMiddleware"); `handlers` / `idPrefix` isolate each hook's
// registration map and handler-id namespace so the two hooks never
// interfere with each other. A plugin declaring only `devMiddleware`
// produces zero registrations here when `hookName` is
// "previewMiddleware", and vice versa — the dispatch is per-hook, not a
// devMiddleware-reuse (per #1542's baked decision 1). The id counter
// (`nextId`) is call-local — reset every register round by construction,
// since it's declared inside this function — so it needs no module-level
// state of its own.
async function registerMiddleware(id, msg, { hookName, handlers, idPrefix }) {
  // Reset previous registrations so a config reload (future feature)
  // doesn't double-bind paths. The server expects exactly one handler
  // per (plugin, path); a plugin re-registering the same path
  // overwrites itself.
  handlers.clear();
  let nextId = 0;
  const registrations = [];
  for (const p of plugins) {
    const fn = p.mod[hookName];
    if (typeof fn !== "function") continue;
    const localPaths = new Map(); // path -> handlerId for THIS plugin
    const ctx = {
      projectRoot: msg.ctx.projectRoot,
      scratchDir: msg.ctx.scratchDir,
      config: msg.ctx.config,
      options: p.options,
      logger: makeLogger(p.name),
      register(path, handler) {
        if (typeof path !== "string" || !path.startsWith("/")) {
          throw new Error(
            `${hookName} register: path must be a string starting with "/" (got ${JSON.stringify(path)})`,
          );
        }
        if (typeof handler !== "function") {
          throw new Error(
            `${hookName} register: handler must be a function (got ${typeof handler})`,
          );
        }
        let handlerId = localPaths.get(path);
        if (handlerId === undefined) {
          handlerId = `${idPrefix}${nextId++}`;
          localPaths.set(path, handlerId);
          registrations.push({ path, handlerId, plugin: p.name });
        }
        handlers.set(handlerId, { plugin: p.name, handler });
      },
    };
    try {
      await runAsPlugin(p.name, hookName, () => fn.call(p.mod, ctx));
    } catch (err) {
      sendErr(id, p.name, hookName, err);
      return;
    }
  }
  sendOk(id, { registrations });
}

// Shared implementation behind `devInvoke` / `previewInvoke` (#1542).
// Looks the handler up in the hook-specific map so a `previewInvoke`
// can never accidentally dispatch into a `devMiddleware` handler (or
// vice versa) even if a handler id string were guessed.
async function invokeMiddleware(id, msg, { hookName, handlers }) {
  const entry = handlers.get(msg.handlerId);
  if (!entry) {
    sendErr(
      id,
      "(unknown)",
      hookName,
      new Error(`unknown handlerId ${JSON.stringify(msg.handlerId)}`),
    );
    return;
  }
  const { plugin, handler } = entry;
  let resp;
  try {
    resp = await runAsPlugin(plugin, hookName, () => handler(msg.request));
  } catch (err) {
    sendErr(id, plugin, hookName, err);
    return;
  }
  // Returning `undefined` means "I did not handle this request" — the
  // server falls through to its built-in routes. Encode as a
  // distinguished `passthrough: true` reply so the Rust side can
  // dispatch without an extra signal channel.
  if (resp === undefined || resp === null) {
    sendOk(id, { passthrough: true });
    return;
  }
  if (typeof resp.status !== "number") {
    sendErr(
      id,
      plugin,
      hookName,
      new Error(
        `${hookName} handler must return { status, ... } or undefined (got ${typeof resp})`,
      ),
    );
    return;
  }
  sendOk(id, {
    passthrough: false,
    status: resp.status,
    headers: resp.headers ?? {},
    body: typeof resp.body === "string" ? resp.body : "",
    bodyEncoding: resp.bodyEncoding === "base64" ? "base64" : "utf8",
  });
}

function handleDevRegister(id, msg) {
  return registerMiddleware(id, msg, {
    hookName: "devMiddleware",
    handlers: devHandlers,
    idPrefix: "h",
  });
}

function handleDevInvoke(id, msg) {
  return invokeMiddleware(id, msg, { hookName: "devMiddleware", handlers: devHandlers });
}

function handlePreviewRegister(id, msg) {
  return registerMiddleware(id, msg, {
    hookName: "previewMiddleware",
    handlers: previewHandlers,
    idPrefix: "p",
  });
}

function handlePreviewInvoke(id, msg) {
  return invokeMiddleware(id, msg, { hookName: "previewMiddleware", handlers: previewHandlers });
}

const rl = readline.createInterface({ input: stdin });
rl.on("line", (line) => {
  if (!line.trim()) return;
  let msg;
  try {
    msg = JSON.parse(line);
  } catch (err) {
    // Malformed input — fatal. The Rust side never lets a half-line
    // through, so this only fires on a programming error in the host.
    process.stderr.write(`[zfb-plugin-host] failed to parse line: ${err.message}\n`);
    exit(2);
    return;
  }
  // Each handler is async; return a promise but don't await — the
  // readline loop is sequential by line, but allowing concurrent
  // handler execution is fine because the protocol is request/reply
  // keyed by `id`.
  // A rejection lands in the unhandledRejection handler above, which
  // reports it as a fatal protocol message.
  switch (msg.kind) {
    case "init":
      initTrace(msg.id, "received");
      void handleInit(msg.id, msg);
      break;
    case "setup":
      void handleSetup(msg.id, msg);
      break;
    case "preBuild":
      void runBuildHook(msg.id, "preBuild", msg.ctx);
      break;
    case "postBuild":
      void runBuildHook(msg.id, "postBuild", msg.ctx);
      break;
    case "devRegister":
      void handleDevRegister(msg.id, msg);
      break;
    case "devInvoke":
      void handleDevInvoke(msg.id, msg);
      break;
    case "previewRegister":
      void handlePreviewRegister(msg.id, msg);
      break;
    case "previewInvoke":
      void handlePreviewInvoke(msg.id, msg);
      break;
    case "virtualLoad":
      void handleVirtualLoad(msg.id, msg);
      break;
    case "hookTimings":
      sendOk(msg.id, { hooks: [...hookTimes.values()] });
      break;
    case "shutdown":
      sendOk(msg.id, { bye: true });
      // Give the reply a tick to flush before exiting.
      setImmediate(() => exit(0));
      break;
    default:
      sendErr(
        msg.id ?? 0,
        "(host)",
        "(none)",
        new Error(`unknown kind ${JSON.stringify(msg.kind)}`),
      );
  }
});

rl.on("close", () => {
  // Parent closed our stdin — exit cleanly. (Matches the rl-on-shutdown
  // path so a kill-by-EOF is indistinguishable from a graceful one.)
  exit(0);
});
