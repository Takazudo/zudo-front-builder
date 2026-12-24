// Static server for one preserved build: node serve.mjs <port> <on|off>
import { createServer } from "node:http";
import { existsSync } from "node:fs";
import { readFile } from "node:fs/promises";
import { join, normalize } from "node:path";

const [port, name] = process.argv.slice(2);
const root = join(process.cwd(), "target", "html-minify-chromium", name);
if (!existsSync(join(root, "index.html"))) {
  console.error(`${root}/index.html is missing; run html_minify_build first`);
  process.exit(1);
}

createServer(async (req, res) => {
  const path = normalize(decodeURIComponent(new URL(req.url, "http://x").pathname));
  const file = join(root, path, path.endsWith("/") ? "index.html" : "");
  if (!file.startsWith(root)) {
    res.writeHead(403).end();
    return;
  }
  try {
    const body = await readFile(file);
    res.writeHead(200, { "content-type": "text/html; charset=utf-8" }).end(body);
  } catch {
    res.writeHead(404).end("not found");
  }
}).listen(Number(port), "127.0.0.1");
