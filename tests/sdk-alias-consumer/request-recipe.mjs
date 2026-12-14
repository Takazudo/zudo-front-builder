import assert from "node:assert/strict";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";

const GUIDE = "build-with-zfb/deployment/ssr-and-cloudflare-bindings.mdx";
const ECHO_FENCE = 'tsx title="pages/api/echo.tsx"';
export const ECHO_ROUTE = "pages/api/echo.tsx";

// The documented first-parameter mistake, which `zfb check` must reject.
const BROKEN_ECHO = `export const prerender = false;

export default async function Echo(request: Request) {
  return new Response(request.method);
}
`;

export async function readEchoRecipe(root, parseFencedBlocks) {
  const fence = async (locale) => {
    const blocks = parseFencedBlocks(
      await readFile(join(root, "docs/src/content", locale, GUIDE), "utf8"),
    );
    const matches = blocks.filter(({ language }) => language === ECHO_FENCE);
    assert.equal(matches.length, 1, `${locale}/${GUIDE} needs exactly one ${ECHO_ROUTE} fence`);
    return matches[0].source;
  };
  const english = await fence("docs");
  assert.equal(await fence("docs-ja"), english, `${ECHO_ROUTE} fences differ between EN and JA`);
  return english;
}

export async function writeEchoRoute(consumer, source) {
  await mkdir(join(consumer, "pages/api"), { recursive: true });
  await writeFile(join(consumer, ECHO_ROUTE), `${source}\n`);
}

export async function writeBrokenEchoRoute(consumer) {
  await mkdir(join(consumer, "pages/api"), { recursive: true });
  await writeFile(join(consumer, ECHO_ROUTE), BROKEN_ECHO);
}

export function assertBrokenEchoFinding(output) {
  assert.match(output, /pages\/api\/echo\.tsx:3:\d+/);
  assert.match(output, /first parameter is annotated `Request`/);
  assert.match(output, /read `ctx\.request` from the second argument/);
}

async function expectJson(origin, path, init, expected) {
  const response = await fetch(origin + path, { ...init, signal: AbortSignal.timeout(10_000) });
  const text = await response.text();
  assert.equal(response.status, 200, `${init?.method ?? "GET"} ${path}: ${text.slice(0, 300)}`);
  assert.match(response.headers.get("content-type") ?? "", /^application\/json/u);
  assert.deepEqual(JSON.parse(text), expected);
}

export async function echoIsReady(origin) {
  const response = await fetch(origin + "/api/echo?name=ready", {
    signal: AbortSignal.timeout(5000),
  });
  const text = await response.text();
  let ready = false;
  try {
    ready = response.status === 200 && JSON.parse(text).name === "ready";
  } catch {}
  return {
    ok: ready,
    status: String(response.status),
    markers: ready ? ["echo"] : [],
    note: ready ? "echo endpoint ready" : text.slice(0, 300),
  };
}

export async function verifyEchoRecipe(origin) {
  await expectJson(
    origin,
    "/api/echo?name=%E5%A4%AA%E9%83%8E&q=a%2Bb+c",
    { headers: { "x-echo-tag": "alpha" } },
    { method: "GET", name: "太郎", q: "a+b c", tag: "alpha" },
  );
  await expectJson(
    origin,
    "/api/echo?name=%E8%8A%B1%E5%AD%90",
    {},
    { method: "GET", name: "花子", q: null, tag: null },
  );
  await expectJson(
    origin,
    "/api/echo?name=50%&q=%E0%A4",
    {},
    { method: "GET", name: "50%", q: "�", tag: null },
  );
  await expectJson(
    origin,
    "/api/echo",
    {
      method: "POST",
      body: "name=Alice+Bob&x=1&x=2",
      headers: { "content-type": "application/x-www-form-urlencoded; charset=UTF-8" },
    },
    {
      fields: [
        ["name", "Alice Bob"],
        ["x", "1"],
        ["x", "2"],
      ],
    },
  );
  const first = "こんにちは、世界 ✓\nline 2";
  await expectJson(
    origin,
    "/api/echo",
    { method: "POST", body: first, headers: { "x-echo-tag": "beta" } },
    { method: "POST", tag: "beta", body: first },
  );
  const second = JSON.stringify({ greeting: "やあ" });
  await expectJson(
    origin,
    "/api/echo",
    { method: "POST", body: second, headers: { "content-type": "application/json" } },
    { method: "POST", tag: null, body: second },
  );
  const rejected = await fetch(origin + "/api/echo", {
    method: "PUT",
    body: "x",
    signal: AbortSignal.timeout(10_000),
  });
  assert.equal(rejected.status, 405);
  assert.equal(rejected.headers.get("allow"), "GET, POST");
}
