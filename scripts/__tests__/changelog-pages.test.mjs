import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, beforeEach, describe, expect, it } from "vite-plus/test";
import { CHANGELOG_LANES as COORDINATOR_LANES } from "../release/coordinate-release.mjs";
import {
  CHANGELOG_LANES,
  ChangelogError,
  LANE_NAMES,
  PLACEHOLDER,
  UNCHANGED_BODY,
  createPages,
  main,
  pagePath,
  releaseNotes,
} from "../release/changelog-pages.mjs";

let root;

function laneDir(lane) {
  return join(root, "docs", "src", "content", "docs", "changelog", lane);
}

function writePage(lane, version, position, body = "Released: 2026-01-01\n\n- old (abc1234)\n") {
  writeFileSync(
    join(laneDir(lane), `v${version}.mdx`),
    `---\ntitle: 'v${version}'\nsidebar_position: ${position}\n---\n\n# v${version}\n\n${body}`,
  );
}

function fill(lane, version, body) {
  const path = pagePath(lane, version, root);
  writeFileSync(path, readFileSync(path, "utf8").replace(/Released:[\s\S]*$/, body));
}

beforeEach(() => {
  root = mkdtempSync(join(tmpdir(), "zfb-changelog-pages-"));
  for (const lane of LANE_NAMES) {
    mkdirSync(laneDir(lane), { recursive: true });
    writeFileSync(join(laneDir(lane), "index.mdx"), "---\ntitle: lane\nsidebar_position: 9\n---\n");
  }
  writePage("zfb", "1.0.0", 1);
  writePage("zfb", "1.1.0", 2);
});

afterEach(() => {
  rmSync(root, { recursive: true, force: true });
});

describe("lane list", () => {
  it("keeps the five lanes in their published order, shared with the release coordinator", () => {
    expect(LANE_NAMES).toEqual([
      "zfb",
      "zfb-runtime",
      "zfb-adapter-cloudflare",
      "create-zfb",
      "zfb-md-wasm",
    ]);
    expect(COORDINATOR_LANES).toEqual(LANE_NAMES);
    expect(CHANGELOG_LANES.map(({ heading }) => heading)).toEqual([
      "@takazudo/zfb",
      "@takazudo/zfb-runtime",
      "@takazudo/zfb-adapter-cloudflare",
      "create-zfb",
      "@takazudo/zfb-md-wasm",
    ]);
  });
});

describe("createPages", () => {
  it("writes pages only for the named lanes, with lane-local positions", () => {
    const created = createPages({
      version: "1.2.0",
      lanes: ["zfb-runtime", "zfb"],
      date: "2026-12-24",
      root,
    });
    expect(created.map(({ lane }) => lane)).toEqual(["zfb", "zfb-runtime"]);

    const zfb = readFileSync(pagePath("zfb", "1.2.0", root), "utf8");
    expect(zfb).toContain("title: 'v1.2.0'\nsidebar_position: 3\n---\n");
    expect(zfb).not.toContain("pagination_next");
    expect(zfb).toContain("# v1.2.0\n\nReleased: 2026-12-24\n");

    const runtime = readFileSync(pagePath("zfb-runtime", "1.2.0", root), "utf8");
    expect(runtime).toContain("sidebar_position: 1\npagination_next: null\n---\n");

    for (const lane of ["zfb-adapter-cloudflare", "create-zfb", "zfb-md-wasm"]) {
      expect(() => readFileSync(pagePath(lane, "1.2.0", root))).toThrow();
    }
  });

  it.each([
    ["no lane", { lanes: [] }, /at least one changed lane/],
    ["an unknown lane", { lanes: ["zfb-css"] }, /unknown lane zfb-css/],
    ["a lane twice", { lanes: ["zfb", "zfb"] }, /named twice/],
    ["a leading v", { version: "v1.2.0" }, /invalid version/],
    ["a bad date", { date: "24/12/2026" }, /invalid date/],
  ])("refuses %s and writes nothing", (_name, override, pattern) => {
    const args = { version: "1.2.0", lanes: ["zfb"], date: "2026-12-24", root, ...override };
    expect(() => createPages(args)).toThrow(pattern);
    expect(() => readFileSync(pagePath("zfb", "1.2.0", root))).toThrow();
  });

  it("refuses to overwrite an existing page, and writes none of the batch", () => {
    writePage("zfb", "1.2.0", 3);
    expect(() =>
      createPages({ version: "1.2.0", lanes: ["zfb", "create-zfb"], date: "2026-12-24", root }),
    ).toThrow(/already exists/);
    expect(() => readFileSync(pagePath("create-zfb", "1.2.0", root))).toThrow();
  });

  it("fails closed on a malformed sibling position", () => {
    writeFileSync(
      join(laneDir("zfb"), "v0.9.0.mdx"),
      "---\ntitle: x\nsidebar_position: 2.5\n---\n",
    );
    expect(() =>
      createPages({ version: "1.2.0", lanes: ["zfb"], date: "2026-12-24", root }),
    ).toThrow(/sidebar_position/);
  });
});

describe("releaseNotes", () => {
  it("prints all five headings and marks lanes without a page as unchanged", () => {
    createPages({ version: "1.2.0", lanes: ["zfb", "create-zfb"], date: "2026-12-24", root });
    fill("zfb", "1.2.0", "Released: 2026-12-24\n\n## Bug Fixes\n\n- fix a thing (abc1234)\n");
    fill("create-zfb", "1.2.0", "Released: 2026-12-24\n\n## Features\n\n- new flag (def5678)\n");

    expect(releaseNotes({ version: "1.2.0", root })).toBe(
      [
        "## @takazudo/zfb",
        "",
        "Released: 2026-12-24",
        "",
        "## Bug Fixes",
        "",
        "- fix a thing (abc1234)",
        "",
        "## @takazudo/zfb-runtime",
        "",
        UNCHANGED_BODY,
        "",
        "## @takazudo/zfb-adapter-cloudflare",
        "",
        UNCHANGED_BODY,
        "",
        "## create-zfb",
        "",
        "Released: 2026-12-24",
        "",
        "## Features",
        "",
        "- new flag (def5678)",
        "",
        "## @takazudo/zfb-md-wasm",
        "",
        UNCHANGED_BODY,
        "",
      ].join("\n"),
    );
  });

  it("refuses a version with no page at all", () => {
    expect(() => releaseNotes({ version: "1.2.0", root })).toThrow(/no changelog page/);
  });

  it("refuses a page that still holds the placeholder", () => {
    createPages({ version: "1.2.0", lanes: ["zfb"], date: "2026-12-24", root });
    expect(() => releaseNotes({ version: "1.2.0", root })).toThrow(PLACEHOLDER);
  });

  it("refuses a page without a Released line", () => {
    writeFileSync(pagePath("zfb", "1.2.0", root), "---\ntitle: x\nsidebar_position: 3\n---\n");
    expect(() => releaseNotes({ version: "1.2.0", root })).toThrow(/Released:/);
  });
});

describe("main", () => {
  function run(argv) {
    let out = "";
    main(argv, { root, stdout: { write: (chunk) => (out += chunk) } });
    return out;
  }

  it("creates pages and prints their repository paths", () => {
    expect(run(["create", "1.2.0", "zfb-md-wasm", "--date", "2026-12-24"])).toBe(
      "docs/src/content/docs/changelog/zfb-md-wasm/v1.2.0.mdx\n",
    );
  });

  it("prints the release notes", () => {
    expect(run(["notes", "1.1.0"])).toContain("## @takazudo/zfb\n\nReleased: 2026-01-01\n");
  });

  it.each([[[]], [["publish", "1.2.0"]], [["notes", "1.2.0", "zfb"]]])(
    "rejects %j with the usage line",
    (argv) => {
      expect(() => run(argv)).toThrow(ChangelogError);
      expect(() => run(argv)).toThrow(/usage/);
    },
  );
});
